//! The shared state the app and the `trestle` CLI both work on: trestle's
//! `olai-stack-state` store (`$TRESTLE_HOME/state.db`), seen the way the embedded
//! environment editor needs it.
//!
//! The editor edits an environment's draft selection and commits revisions; the
//! store also holds what the editor doesn't show (vars, sources, instances), which
//! these calls leave as they are. Selections cross the boundary as the editor's
//! JSON `Selection` (the same serde shape as `olai_stack_topology::plan::Selection`).
//!
//! The store's API is synchronous; callers off the UI thread (Tauri commands run it
//! on a blocking thread). [`SharedState::watch`] reports changes, the app's own
//! writes included, so the UI reloads after a CLI write within one poll interval.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::Json;
use crate::release::{self, Releases};
use futures::{Stream, StreamExt};
use olai_stack_state::{
    Draft, ENV_FILE, EnvironmentId, Error as StoreError, Store, WorkspaceId, read_env_dir,
};
use olai_stack_topology::manifest::EnvManifest;
use olai_stack_topology::neon_deploy::NeonRelease;
use olai_stack_topology::{
    Catalog, PlanCtx, Selection, WORKSPACE_FILE, baseline_catalog, baseline_selection,
};
use serde::Serialize;

/// How often the watcher checks the store for changes from other processes.
pub const WATCH_INTERVAL: Duration = Duration::from_millis(300);

/// A workspace in the picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub id: String,
    pub name: String,
    pub mesh: bool,
    pub environments: u32,
}

/// A workspace with its environments' drafts, what the editor loads.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSnapshot {
    pub id: String,
    pub name: String,
    pub mesh: bool,
    /// By name, as `trestle ws show` lists them.
    pub environments: Vec<EnvironmentDraft>,
}

/// An environment and its draft selection.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentDraft {
    pub id: String,
    pub name: String,
    /// The newest revision, if any was committed.
    pub head: Option<u32>,
    /// The draft's `Selection`, as JSON.
    pub selection: Json,
    /// How many times its draft was edited, as read with it: what
    /// [`SharedState::set_selection_if`] checks so it doesn't overwrite an edit made
    /// since (by the CLI, another window, a colleague). A JS number: it counts edits.
    #[cfg_attr(feature = "specta", specta(type = u32))]
    pub draft_version: u64,
    /// The release its Neon Functions come from, when it pins one (an environment on
    /// Neon does).
    pub release: Option<ReleaseInfo>,
}

/// The release a draft pins (`[context.neon_release]`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    /// Without a leading `v`.
    pub version: String,
    /// The GitHub repository (`owner/name`) whose release it is.
    pub repository: String,
    /// The draft holds the release's manifest, so it plans from it (else the release
    /// couldn't be fetched yet).
    pub fetched: bool,
}

impl ReleaseInfo {
    fn of(draft: &Draft) -> Option<Self> {
        let pin = draft.manifest.context.neon_release.as_ref()?;
        let fetched = draft
            .parsed_release_manifest()
            .ok()
            .flatten()
            .is_some_and(|m| m.version() == pin.version());
        Some(ReleaseInfo {
            version: pin.version().to_owned(),
            repository: release::repository(pin).to_owned(),
            fetched,
        })
    }
}

impl From<olai_stack_state::Environment> for EnvironmentDraft {
    fn from(env: olai_stack_state::Environment) -> Self {
        EnvironmentDraft {
            release: ReleaseInfo::of(&env.draft),
            selection: selection_json(&env.draft.manifest.selection),
            id: env.id.0,
            name: env.name,
            head: env.head,
            draft_version: env.draft_version,
        }
    }
}

/// A committed revision.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct RevisionInfo {
    pub number: u32,
    /// The store's digest (of manifest, module manifests and vars).
    pub digest: String,
    /// The revision's `Selection`, as JSON.
    pub selection: Json,
    pub manifest_toml: String,
    /// Why it was committed, if the committer said.
    pub message: Option<String>,
    /// When it was committed (RFC 3339, UTC).
    pub created_at: String,
}

/// What [`SharedState::import`] made of a directory.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Imported {
    /// A workspace directory (`trestle-workspace.toml`): a new workspace, each member
    /// an environment at revision 1.
    Workspace { workspace: WorkspaceInfo },
    /// An environment directory (`env.toml`): a new environment of the workspace, at
    /// revision 1.
    Environment {
        workspace_id: String,
        environment: EnvironmentDraft,
    },
}

/// Why a state call failed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum StateError {
    #[error("{message}")]
    NotFound { message: String },
    #[error("{message}")]
    Duplicate { message: String },
    /// A name, a selection or a draft that doesn't plan.
    #[error("{message}")]
    Invalid { message: String },
    /// Committing a draft that equals its head revision.
    #[error("nothing to commit: the draft is the same as revision {head}")]
    NoChanges { head: u32 },
    /// The draft was edited since it was read (by the CLI, another window, a
    /// colleague): nothing was written. Reload and edit again.
    #[error("{message}")]
    Conflict { message: String },
    #[error("{message}")]
    Store { message: String },
    /// The release an environment on Neon plans from couldn't be fetched.
    #[error("{message}")]
    Release { message: String },
}

impl From<release::ReleaseError> for StateError {
    fn from(e: release::ReleaseError) -> Self {
        StateError::Release { message: e.message }
    }
}

impl From<StoreError> for StateError {
    fn from(e: StoreError) -> Self {
        let message = e.to_string();
        match e {
            StoreError::NotFound { .. } => StateError::NotFound { message },
            StoreError::Duplicate { .. } => StateError::Duplicate { message },
            StoreError::Conflict { .. } => StateError::Conflict { message },
            StoreError::InvalidName(_) | StoreError::Manifest(_) | StoreError::Export(_) => {
                StateError::Invalid { message }
            }
            _ => StateError::Store { message },
        }
    }
}

type Result<T> = std::result::Result<T, StateError>;

fn invalid(message: impl Into<String>) -> StateError {
    StateError::Invalid {
        message: message.into(),
    }
}

fn selection_from(value: Json) -> Result<Selection> {
    serde_json::from_value(value.0).map_err(|e| invalid(format!("not a selection: {e}")))
}

fn selection_json(selection: &Selection) -> Json {
    Json(serde_json::to_value(selection).expect("a Selection serializes"))
}

/// The baseline catalog plus the draft's own module manifests, as the CLI plans.
fn catalog_for(draft: &Draft) -> Result<Catalog> {
    let mut catalog = baseline_catalog();
    for (path, text) in &draft.modules {
        let custom = Catalog::from_manifests([text.as_str()])
            .map_err(|e| invalid(format!("module manifest `{path}`: {e}")))?;
        catalog = catalog.merge(custom);
    }
    Ok(catalog)
}

/// That `draft` plans (what `trestle env create` and `env commit` check), from the
/// release it holds.
pub(crate) fn validate(draft: &Draft) -> Result<()> {
    let catalog = catalog_for(draft)?;
    let ctx = draft.plan_ctx().map_err(|e| invalid(e.to_string()))?;
    catalog
        .plan(&draft.manifest.selection, &ctx)
        .map(drop)
        .map_err(|e| invalid(e.to_string()))
}

/// Give `draft` its release ([`Releases::attach`]) and check that it plans. A release
/// that can't be fetched is the error, when the draft doesn't plan without it.
fn attach_and_validate(releases: &Releases, draft: &mut Draft) -> Result<()> {
    let catalog = catalog_for(draft)?;
    let attached = releases.attach(draft, &catalog);
    match (validate(draft), attached.error) {
        (Ok(()), _) => Ok(()),
        (Err(_), Some(fetch)) => Err(fetch.into()),
        (Err(e), None) => Err(e),
    }
}

/// The shared state store.
pub struct SharedState {
    store: Arc<Store>,
    path: PathBuf,
    releases: Arc<Releases>,
}

impl SharedState {
    /// The store the `trestle` CLI uses (`$TRESTLE_HOME`, else the platform data dir),
    /// or the one under `home` (tests, a separate demo home).
    pub fn open(home: Option<&Path>) -> Result<Self> {
        let store = match home {
            Some(home) => {
                std::fs::create_dir_all(home).map_err(|e| StateError::Store {
                    message: format!("creating {}: {e}", home.display()),
                })?;
                Store::open(&home.join(olai_stack_state::DB_FILE))?
            }
            None => Store::open_default()?,
        };
        let path = store.path().to_owned();
        Ok(SharedState {
            store: Arc::new(store),
            path,
            releases: default_releases(),
        })
    }

    /// The same, fetching releases from `releases`.
    pub fn with_releases(self, releases: Arc<Releases>) -> Self {
        SharedState { releases, ..self }
    }

    /// Where releases' manifests come from.
    pub fn releases(&self) -> &Arc<Releases> {
        &self.releases
    }

    /// Where the database is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `TRESTLE_HOME`: the directory the database is in, where instances render too.
    pub fn home(&self) -> &Path {
        self.path.parent().unwrap_or(Path::new("."))
    }

    /// The store itself, for the runtime (`instances`).
    pub fn store(&self) -> Arc<Store> {
        Arc::clone(&self.store)
    }

    pub fn workspaces(&self) -> Result<Vec<WorkspaceInfo>> {
        self.store
            .workspaces()?
            .into_iter()
            .map(|ws| {
                let environments = self.store.environments(&ws.id)?.len() as u32;
                Ok(WorkspaceInfo {
                    id: ws.id.0,
                    name: ws.name,
                    mesh: ws.mesh,
                    environments,
                })
            })
            .collect()
    }

    /// A new workspace, with one environment `first_env` on the baseline selection
    /// (an empty workspace is nothing the editor can show).
    pub fn create_workspace(
        &self,
        name: &str,
        mesh: bool,
        first_env: &str,
    ) -> Result<WorkspaceInfo> {
        let ws = self.store.create_workspace(name, mesh)?;
        self.create_environment(&ws.id.0, first_env, None)?;
        Ok(WorkspaceInfo {
            id: ws.id.0,
            name: ws.name,
            mesh: ws.mesh,
            environments: 1,
        })
    }

    pub fn workspace(&self, id: &str) -> Result<WorkspaceSnapshot> {
        let ws = self.store.workspace_by_id(&WorkspaceId(id.to_owned()))?;
        let mut environments: Vec<EnvironmentDraft> = self
            .store
            .environments(&ws.id)?
            .into_iter()
            .map(EnvironmentDraft::from)
            .collect();
        environments.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(WorkspaceSnapshot {
            id: ws.id.0,
            name: ws.name,
            mesh: ws.mesh,
            environments,
        })
    }

    /// A new environment in `workspace`, its draft on `selection` (the baseline when
    /// `None`), as `trestle env create` makes one. Refused if it doesn't plan.
    pub fn create_environment(
        &self,
        workspace: &str,
        name: &str,
        selection: Option<Json>,
    ) -> Result<EnvironmentDraft> {
        let selection = match selection {
            Some(value) => selection_from(value)?,
            None => baseline_selection(),
        };
        let mut draft = Draft::new(EnvManifest::new(selection, PlanCtx::default()));
        attach_and_validate(&self.releases, &mut draft)?;
        let env = self
            .store
            .create_environment(&WorkspaceId(workspace.to_owned()), name, draft)?;
        Ok(env.into())
    }

    pub fn delete_environment(&self, id: &str) -> Result<()> {
        Ok(self
            .store
            .delete_environment(&EnvironmentId(id.to_owned()))?)
    }

    /// Replace the draft's selection, keeping its context, module manifests and vars,
    /// if the draft is still at `expected` (the [`EnvironmentDraft::draft_version`] the
    /// editor loaded it at). Returns the new version; [`StateError::Conflict`] when it
    /// was edited since, and nothing is written. Not validated: the editor saves as you
    /// edit, and may pass through selections that don't plan yet; a commit checks.
    pub fn set_selection_if(&self, id: &str, selection: Json, expected: u64) -> Result<u64> {
        let selection = selection_from(selection)?;
        let id = EnvironmentId(id.to_owned());
        // The draft read here may be newer than `expected`; then the write is refused,
        // so nothing of it is kept unseen.
        let mut draft = self.store.environment(&id)?.draft;
        draft.manifest.selection = selection;
        // A selection that goes onto Neon gets its release; one that can't be fetched yet
        // is fetched again at commit, which says why.
        let catalog = catalog_for(&draft)?;
        if let Some(e) = self.releases.attach(&mut draft, &catalog).error {
            tracing::warn!(env = %id.0, "{e}");
        }
        Ok(self.store.update_draft_if(&id, &draft, expected)?)
    }

    /// The release the draft pins, if it pins one.
    pub fn release(&self, id: &str) -> Result<Option<ReleaseInfo>> {
        let env = self.store.environment(&EnvironmentId(id.to_owned()))?;
        Ok(ReleaseInfo::of(&env.draft))
    }

    /// Pin the draft's Neon Functions to release `version` (of its repository, or the
    /// default one) and fetch its manifest, as `trestle env set-release`. Nothing is
    /// written when it can't be fetched.
    pub fn set_release(&self, id: &str, version: &str) -> Result<EnvironmentDraft> {
        let version = version.trim().trim_start_matches('v');
        if version.is_empty() {
            return Err(invalid("a release has a version"));
        }
        let id = EnvironmentId(id.to_owned());
        let env = self.store.environment(&id)?;
        let mut draft = env.draft;
        let release = NeonRelease {
            version: version.to_owned(),
            ..draft
                .manifest
                .context
                .neon_release
                .clone()
                .unwrap_or_else(release::default_release)
        };
        self.releases.set(&mut draft, release)?;
        self.store.update_draft_if(&id, &draft, env.draft_version)?;
        Ok(self.store.environment(&id)?.into())
    }

    /// [`set_selection_if`](Self::set_selection_if) at the draft's current version.
    #[cfg(test)]
    pub(crate) fn set_selection(&self, id: &str, selection: Json) -> Result<u64> {
        let expected = self
            .store
            .environment(&EnvironmentId(id.to_owned()))?
            .draft_version;
        self.set_selection_if(id, selection, expected)
    }

    /// Rename an environment (its manifest's `env_name` too), as `trestle env rename`.
    pub fn rename_environment(&self, id: &str, name: &str) -> Result<()> {
        Ok(self
            .store
            .rename_environment(&EnvironmentId(id.to_owned()), name)?)
    }

    /// The environment's revisions, newest first.
    pub fn revisions(&self, id: &str) -> Result<Vec<RevisionInfo>> {
        let mut revisions: Vec<RevisionInfo> = self
            .store
            .revisions(&EnvironmentId(id.to_owned()))?
            .iter()
            .map(revision_info)
            .collect();
        revisions.reverse();
        Ok(revisions)
    }

    /// One revision, `None` if the environment has no such number.
    pub fn revision(&self, id: &str, number: u32) -> Result<Option<RevisionInfo>> {
        match self.store.revision(&EnvironmentId(id.to_owned()), number) {
            Ok(revision) => Ok(Some(revision_info(&revision))),
            Err(StoreError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Commit the draft as the next revision. Refused if it doesn't plan, or if it
    /// is the same as the head revision (as `trestle env commit` refuses).
    pub fn commit(&self, id: &str) -> Result<RevisionInfo> {
        self.commit_with(id, None)
    }

    /// [`commit`](Self::commit), recording `message` as why (`trestle env commit -m`).
    pub fn commit_with(&self, id: &str, message: Option<&str>) -> Result<RevisionInfo> {
        let env_id = EnvironmentId(id.to_owned());
        let mut env = self.store.environment(&env_id)?;
        let before = env.draft.clone();
        attach_and_validate(&self.releases, &mut env.draft)?;
        if env.draft != before {
            self.store
                .update_draft_if(&env_id, &env.draft, env.draft_version)?;
        }
        if let Some(head) = env.head {
            let revision = self.store.revision(&env_id, head)?;
            if revision.manifest() == &env.draft.manifest
                && revision.modules() == &env.draft.modules
                && revision.vars() == &env.draft.vars
                && revision.release_manifest_json() == env.draft.release_manifest.as_deref()
            {
                return Err(StateError::NoChanges { head });
            }
        }
        let message = message.map(str::trim).filter(|m| !m.is_empty());
        Ok(revision_info(
            &self.store.commit_draft_with(&env_id, message)?,
        ))
    }

    /// Import directory `dir`, as `trestle ws import` / `env import` read it:
    ///
    /// - with a `trestle-workspace.toml`, as a new workspace (slots and `secrets.env`
    ///   aren't imported: the store leases slots and holds secret references only);
    /// - with an `env.toml`, as a new environment of `workspace`, named `name` or else
    ///   after the directory. It must plan, and is committed as revision 1.
    ///
    /// All or nothing: a failed import leaves nothing behind.
    pub fn import(
        &self,
        dir: &Path,
        workspace: Option<&str>,
        name: Option<&str>,
    ) -> Result<Imported> {
        if dir.join(WORKSPACE_FILE).is_file() {
            let ws = self.store.import_workspace(dir)?;
            let environments = self.store.environments(&ws.id)?.len() as u32;
            return Ok(Imported::Workspace {
                workspace: WorkspaceInfo {
                    id: ws.id.0,
                    name: ws.name,
                    mesh: ws.mesh,
                    environments,
                },
            });
        }
        if !dir.join(ENV_FILE).is_file() {
            return Err(invalid(format!(
                "{} holds neither a {WORKSPACE_FILE} nor an {ENV_FILE}",
                dir.display()
            )));
        }
        let workspace =
            workspace.ok_or_else(|| invalid("an environment is imported into a workspace"))?;
        let name = match name {
            Some(name) => name.to_owned(),
            None => dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| invalid(format!("{} has no name to use", dir.display())))?
                .to_owned(),
        };
        let mut draft = read_env_dir(dir)?;
        attach_and_validate(&self.releases, &mut draft)?;
        let env =
            self.store
                .create_environment(&WorkspaceId(workspace.to_owned()), &name, draft)?;
        if let Err(e) = self.store.commit_draft(&env.id) {
            let _ = self.store.delete_environment(&env.id);
            return Err(e.into());
        }
        let env = self.store.environment(&env.id)?;
        Ok(Imported::Environment {
            workspace_id: workspace.to_owned(),
            environment: env.into(),
        })
    }

    /// Export the workspace's head revisions as a workspace directory, `<parent>/<name>`,
    /// as `trestle ws export` writes one. Returns the directory. Refused if it exists, or
    /// if an environment has no revision.
    pub fn export_workspace(&self, id: &str, parent: &Path) -> Result<PathBuf> {
        let ws_id = WorkspaceId(id.to_owned());
        let ws = self.store.workspace_by_id(&ws_id)?;
        let dir = fresh_dir(parent, &ws.name)?;
        self.store.export_workspace(&ws_id, &dir).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&dir);
        })?;
        Ok(dir)
    }

    /// Export revision `number` of environment `id` as an environment directory,
    /// `<parent>/<env>-r<number>`. Returns the directory. Refused if it exists.
    pub fn export_revision(&self, id: &str, number: u32, parent: &Path) -> Result<PathBuf> {
        let env_id = EnvironmentId(id.to_owned());
        let env = self.store.environment(&env_id)?;
        // Before creating the directory: a missing revision leaves nothing behind.
        self.store.revision(&env_id, number)?;
        let dir = fresh_dir(parent, &format!("{}-r{number}", env.name))?;
        self.store
            .export_revision(&env_id, number, &dir)
            .inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&dir);
            })?;
        Ok(dir)
    }

    /// The release the draft of environment `env_name` pins, and the manifest text it
    /// holds for it; of the workspace whose member's compose project `project_name` is
    /// (`<workspace>-<env>`, as the editor plans it), when given. What the editor's
    /// plans of that environment plan from.
    pub fn draft_release(
        &self,
        project_name: Option<&str>,
        env_name: &str,
    ) -> Option<(NeonRelease, Option<String>)> {
        for ws in self.store.workspaces().ok()? {
            if project_name.is_some_and(|p| p != format!("{}-{env_name}", ws.name)) {
                continue;
            }
            let Ok(envs) = self.store.environments(&ws.id) else {
                continue;
            };
            if let Some(env) = envs.into_iter().find(|e| e.name == env_name) {
                let pin = env.draft.manifest.context.neon_release.clone()?;
                return Some((pin, env.draft.release_manifest));
            }
        }
        None
    }

    /// One item per change to the store (any process's, ours included), checked every
    /// `interval`. Ends if the store can't be read.
    pub fn watch(&self, interval: Duration) -> Result<impl Stream<Item = ()> + Send + 'static> {
        let watcher = self.store.watcher()?;
        Ok(watcher
            .changes(interval)
            .take_while(|r| futures::future::ready(r.is_ok()))
            .map(drop))
    }
}

/// The releases a store fetches from: their GitHub releases; in tests, the v0.0.8
/// fixture, so no test reaches the network.
fn default_releases() -> Arc<Releases> {
    #[cfg(test)]
    return crate::release::tests::fixture_releases();
    #[cfg(not(test))]
    Arc::new(Releases::default())
}

/// `<parent>/<name>`, which mustn't exist yet: an export never writes over files.
fn fresh_dir(parent: &Path, name: &str) -> Result<PathBuf> {
    if !parent.is_dir() {
        return Err(invalid(format!("{} is not a directory", parent.display())));
    }
    let dir = parent.join(name);
    if dir.exists() {
        return Err(StateError::Duplicate {
            message: format!("{} already exists", dir.display()),
        });
    }
    std::fs::create_dir(&dir).map_err(|e| StateError::Store {
        message: format!("creating {}: {e}", dir.display()),
    })?;
    Ok(dir)
}

pub(crate) fn revision_info(revision: &olai_stack_state::Revision) -> RevisionInfo {
    RevisionInfo {
        number: revision.number(),
        digest: revision.digest().to_owned(),
        selection: selection_json(&revision.manifest().selection),
        manifest_toml: revision.manifest_toml().to_owned(),
        message: revision.message().map(str::to_owned),
        created_at: chrono::DateTime::<chrono::Utc>::from(revision.created_at())
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn temp_state() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::tempdir().unwrap();
        let state = SharedState::open(Some(dir.path())).unwrap();
        (dir, state)
    }

    fn modules(selection: &Value) -> Vec<String> {
        selection["modules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_new_workspace_has_a_baseline_environment() {
        let (_dir, state) = temp_state();
        assert!(state.workspaces().unwrap().is_empty());
        let ws = state.create_workspace("local", false, "dev").unwrap();
        assert_eq!(state.workspaces().unwrap(), vec![ws.clone()]);

        let snapshot = state.workspace(&ws.id).unwrap();
        assert_eq!(snapshot.name, "local");
        assert_eq!(snapshot.environments.len(), 1);
        let dev = &snapshot.environments[0];
        assert_eq!((dev.name.as_str(), dev.head), ("dev", None));
        assert_eq!(
            dev.selection,
            selection_json(&baseline_selection()),
            "the draft starts on the baseline, like `trestle env create`"
        );
    }

    #[test]
    fn duplicates_and_bad_names_are_typed_errors() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        assert!(matches!(
            state.create_environment(&ws.id, "dev", None),
            Err(StateError::Duplicate { .. })
        ));
        assert!(matches!(
            state.create_environment(&ws.id, "not a name!", None),
            Err(StateError::Invalid { .. })
        ));
        assert!(matches!(
            state.workspace("no-such-id"),
            Err(StateError::NotFound { .. })
        ));
    }

    #[test]
    fn selection_edits_commit_as_revisions() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);

        let first = state.commit(&dev.id).unwrap();
        assert_eq!(first.number, 1);
        assert!(
            first.manifest_toml.contains("[selection]"),
            "{}",
            first.manifest_toml
        );
        assert_eq!(
            state.commit(&dev.id),
            Err(StateError::NoChanges { head: 1 }),
            "an unchanged draft doesn't commit"
        );

        // Drop a module the baseline selects, as the editor would.
        let mut selection = dev.selection.0.clone();
        let dropped = modules(&selection).pop().unwrap();
        selection["modules"]
            .as_array_mut()
            .unwrap()
            .retain(|m| m.as_str() != Some(&dropped));
        state
            .set_selection(&dev.id, Json(selection.clone()))
            .unwrap();
        assert_eq!(
            state.workspace(&ws.id).unwrap().environments[0].selection.0,
            selection
        );

        let second = state.commit(&dev.id).unwrap();
        assert_eq!(second.number, 2);
        assert!(!modules(&second.selection.0).contains(&dropped));
        assert_eq!(
            state.workspace(&ws.id).unwrap().environments[0].head,
            Some(2)
        );

        let numbers: Vec<u32> = state
            .revisions(&dev.id)
            .unwrap()
            .iter()
            .map(|r| r.number)
            .collect();
        assert_eq!(numbers, [2, 1], "newest first");
        assert_eq!(state.revision(&dev.id, 1).unwrap(), Some(first));
        assert_eq!(state.revision(&dev.id, 9).unwrap(), None);
    }

    #[test]
    fn a_selection_saved_over_a_stale_draft_version_is_refused() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        let mut mine = dev.selection.0.clone();
        let dropped = modules(&mine).pop().unwrap();
        mine["modules"]
            .as_array_mut()
            .unwrap()
            .retain(|m| m.as_str() != Some(&dropped));

        // Someone else (the CLI, a colleague) edits the draft after the editor loaded it.
        let mut theirs = dev.selection.0.clone();
        theirs["modules"].as_array_mut().unwrap().clear();
        let edited = state
            .set_selection_if(&dev.id, Json(theirs.clone()), dev.draft_version)
            .unwrap();
        assert_eq!(edited, dev.draft_version + 1);

        assert!(matches!(
            state.set_selection_if(&dev.id, Json(mine.clone()), dev.draft_version),
            Err(StateError::Conflict { .. })
        ));
        let now = state.workspace(&ws.id).unwrap().environments.remove(0);
        assert_eq!(now.selection.0, theirs, "their edit is kept");
        assert_eq!(now.draft_version, edited);

        // Reloaded, the edit goes through.
        assert_eq!(
            state
                .set_selection_if(&dev.id, Json(mine.clone()), now.draft_version)
                .unwrap(),
            edited + 1
        );
    }

    #[test]
    fn environments_rename_and_commits_keep_their_message() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        state.rename_environment(&dev.id, "staging").unwrap();
        let renamed = state.workspace(&ws.id).unwrap().environments.remove(0);
        assert_eq!(
            (renamed.id.as_str(), renamed.name.as_str()),
            (dev.id.as_str(), "staging")
        );

        let first = state.commit_with(&dev.id, Some("  first cut\n")).unwrap();
        assert_eq!(first.message.as_deref(), Some("first cut"));
        assert!(
            chrono::DateTime::parse_from_rfc3339(&first.created_at).is_ok(),
            "{}",
            first.created_at
        );
        assert_eq!(state.revisions(&dev.id).unwrap()[0].message, first.message);
        assert!(
            first.manifest_toml.contains("env_name = \"staging\""),
            "{}",
            first.manifest_toml
        );
    }

    /// `modules`, each of `functions` hosted as a Neon Function.
    fn hosted_as_functions(modules: &[&str], functions: &[&str]) -> Value {
        let hosted: serde_json::Map<String, Value> = functions
            .iter()
            .map(|m| {
                (
                    (*m).to_owned(),
                    serde_json::json!({ "vendor": "neon-function", "connection": { "kind": "function" } }),
                )
            })
            .collect();
        serde_json::json!({ "modules": modules, "hosted": hosted })
    }

    /// The catalog's modules that can run as a Neon Function, and their slugs.
    fn function_modules() -> Vec<(String, String)> {
        crate::planner::catalog().0["modules"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| {
                Some((
                    m["id"].as_str()?.to_owned(),
                    m["function"].as_str()?.to_owned(),
                ))
            })
            .collect()
    }

    #[test]
    fn every_module_the_desktop_hosts_as_a_function_plans_from_its_release() {
        // trestle refuses a Neon Function that doesn't authenticate its callers unless a
        // release's manifest says how it does (#525): every module the editor offers to
        // host as one plans from the pinned release, and those that authenticate their
        // callers themselves (olai-pdp's token) plan without one too.
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let functions = function_modules();
        for wanted in ["unity-catalog-rs", "headwaters", "olai-pdp"] {
            assert!(
                functions.iter().any(|(m, _)| m == wanted),
                "{wanted} in {functions:?}"
            );
        }
        for (module, slug) in &functions {
            // The release's `unitycatalog` requires its `authz`.
            let mut hosted = vec![module.as_str()];
            if slug == "unitycatalog" {
                hosted.push("olai-pdp");
            }
            let selection = hosted_as_functions(&hosted, &hosted);
            let unreleased = Draft::new(EnvManifest::new(
                serde_json::from_value(selection.clone()).unwrap(),
                PlanCtx::default(),
            ));
            match (module.as_str(), validate(&unreleased)) {
                ("olai-pdp", result) => assert!(result.is_ok(), "{result:?}"),
                (_, Err(StateError::Invalid { message })) => assert!(
                    message.contains("without authenticating its callers"),
                    "{module}: {message}"
                ),
                (_, other) => panic!("{module} plans without a release: {other:?}"),
            }
            let env = state
                .create_environment(&ws.id, &format!("fn-{slug}"), Some(selection.into()))
                .unwrap_or_else(|e| panic!("{module}: {e}"));
            assert_eq!(
                env.release,
                Some(ReleaseInfo {
                    version: release::DEFAULT_VERSION.into(),
                    repository: "open-lakehouse/luminescent-lakehouse".into(),
                    fetched: true,
                }),
                "{module}"
            );
            state.commit(&env.id).unwrap();
        }
    }

    #[test]
    fn identity_on_neon_signs_in_with_neon_auth_from_the_release() {
        // On Neon, identity defaults to the branch's Neon Auth (#514), whose audiences are
        // the release's functions'.
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let mut selection = hosted_as_functions(&["headwaters"], &["headwaters"]);
        selection["platform"] = serde_json::json!({ "identity": true });
        let env = state
            .create_environment(&ws.id, "signed", Some(selection.into()))
            .unwrap();
        let draft = state
            .store
            .environment(&EnvironmentId(env.id.clone()))
            .unwrap()
            .draft;
        let plan = catalog_for(&draft)
            .unwrap()
            .plan(&draft.manifest.selection, &draft.plan_ctx().unwrap())
            .unwrap();
        assert!(
            plan.graph
                .nodes
                .iter()
                .any(|m| m.id().as_str() == "neon-auth"),
            "{:?}",
            plan.graph
        );
    }

    #[test]
    fn a_neon_environment_whose_release_can_t_be_fetched_says_so() {
        let (_dir, state) = temp_state();
        let state = state.with_releases(crate::release::tests::offline_releases());
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let selection = hosted_as_functions(&["headwaters"], &["headwaters"]);
        let err = state
            .create_environment(&ws.id, "offline", Some(selection.clone().into()))
            .unwrap_err();
        let StateError::Release { message } = &err else {
            panic!("{err:?}");
        };
        assert!(
            message.contains("couldn't fetch release v0.0.8"),
            "{message}"
        );
        // An edit is saved, pinned, and the commit says why it doesn't plan.
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        state.set_selection(&dev.id, selection.into()).unwrap();
        let read = state.workspace(&ws.id).unwrap().environments.remove(0);
        assert_eq!(
            read.release.map(|r| (r.version, r.fetched)),
            Some((release::DEFAULT_VERSION.into(), false))
        );
        assert!(matches!(
            state.commit(&dev.id),
            Err(StateError::Release { .. })
        ));
    }

    #[test]
    fn a_draft_is_pinned_to_another_release_only_once_it_is_fetched() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let selection = hosted_as_functions(&["headwaters"], &["headwaters"]);
        let env = state
            .create_environment(&ws.id, "pinned", Some(selection.into()))
            .unwrap();
        // The fixture holds v0.0.8 only.
        let err = state.set_release(&env.id, "0.0.7").unwrap_err();
        assert!(matches!(err, StateError::Release { .. }), "{err:?}");
        let set = state.set_release(&env.id, "v0.0.8").unwrap();
        assert_eq!(set.release.unwrap().version, "0.0.8");
    }

    #[test]
    fn a_new_release_manifest_is_a_change_to_commit() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let selection = hosted_as_functions(&["headwaters"], &["headwaters"]);
        let env = state
            .create_environment(&ws.id, "rel", Some(selection.into()))
            .unwrap();
        state.commit(&env.id).unwrap();
        let id = EnvironmentId(env.id.clone());
        let mut draft = state.store.environment(&id).unwrap().draft;
        let text = draft.release_manifest.take().unwrap();
        // The same release, another manifest text (as a re-fetch keeping fields).
        draft.release_manifest = Some(format!("{text}\n"));
        state.store.update_draft(&id, &draft).unwrap();
        assert_eq!(state.commit(&env.id).unwrap().number, 2);
        let revision = state.store.revision(&id, 2).unwrap();
        assert!(revision.release_manifest().is_some());
    }

    #[test]
    fn a_draft_with_gateway_sign_in_reads_as_the_identity_feature() {
        // A draft stored before platform features (manifest version 6) asked the gateway
        // for sign-in; olai-stack-topology 0.0.24 reads it as the identity feature, which
        // the editor's Platform section shows.
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        let id = EnvironmentId(dev.id.clone());
        let mut draft = state.store.environment(&id).unwrap().draft;
        let toml = draft.manifest.to_toml().unwrap();
        let version = format!("version = {}", draft.manifest.version);
        assert!(toml.contains(&version), "{toml}");
        let legacy = format!(
            "{}\n[selection.gateway]\nauth = true\n",
            toml.replace(&version, "version = 6")
        );
        draft.manifest = EnvManifest::from_toml(&legacy).unwrap();
        state.store.update_draft(&id, &draft).unwrap();
        let read = state.workspace(&ws.id).unwrap().environments.remove(0);
        assert_eq!(
            read.selection.0["platform"]["identity"],
            Value::Bool(true),
            "{:?}",
            read.selection
        );
    }

    #[test]
    fn a_draft_that_does_not_plan_does_not_commit() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        let mut selection = dev.selection.0.clone();
        selection["modules"] = serde_json::json!(["no-such-module"]);
        state.set_selection(&dev.id, Json(selection)).unwrap();
        assert!(matches!(
            state.commit(&dev.id),
            Err(StateError::Invalid { .. })
        ));
        assert!(matches!(
            state.set_selection(&dev.id, Json(serde_json::json!({ "modules": 7 }))),
            Err(StateError::Invalid { .. })
        ));
    }

    #[test]
    fn deleting_an_environment() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let staging = state.create_environment(&ws.id, "staging", None).unwrap();
        state.delete_environment(&staging.id).unwrap();
        let names: Vec<String> = state
            .workspace(&ws.id)
            .unwrap()
            .environments
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["dev"]);
    }

    #[tokio::test]
    async fn another_process_writing_is_seen() {
        let (dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let mut changes = Box::pin(state.watch(Duration::from_millis(20)).unwrap());

        // A second connection to the same file, as the CLI would be.
        let cli = SharedState::open(Some(dir.path())).unwrap();
        cli.create_environment(&ws.id, "staging", None).unwrap();

        tokio::time::timeout(Duration::from_secs(5), changes.next())
            .await
            .expect("a change within 5s")
            .expect("the stream is still open");
        let names: Vec<String> = state
            .workspace(&ws.id)
            .unwrap()
            .environments
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(names, ["dev", "staging"]);
    }

    #[test]
    fn a_workspace_round_trips_through_its_directory() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        state.commit(&dev.id).unwrap();

        let out = tempfile::tempdir().unwrap();
        let written = state.export_workspace(&ws.id, out.path()).unwrap();
        assert_eq!(written, out.path().join("local"));
        assert!(written.join(WORKSPACE_FILE).is_file());
        assert!(written.join("dev").join(ENV_FILE).is_file());
        assert!(
            matches!(
                state.export_workspace(&ws.id, out.path()),
                Err(StateError::Duplicate { .. })
            ),
            "an export never writes over a directory"
        );

        // The same name is taken in this store: import into another one.
        let (_other_dir, other) = temp_state();
        let Imported::Workspace { workspace } = other.import(&written, None, None).unwrap() else {
            panic!("a workspace directory imports as a workspace");
        };
        assert_eq!(
            (workspace.name.as_str(), workspace.environments),
            ("local", 1)
        );
        let imported = other
            .workspace(&workspace.id)
            .unwrap()
            .environments
            .remove(0);
        assert_eq!(imported.head, Some(1));
        assert_eq!(imported.selection, dev.selection);

        assert!(matches!(
            state.import(&written, None, None),
            Err(StateError::Duplicate { .. })
        ));
        assert_eq!(state.workspaces().unwrap().len(), 1, "nothing left behind");
    }

    #[test]
    fn an_exported_revision_imports_as_an_environment() {
        let (_dir, state) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0);
        assert!(matches!(
            state.export_revision(&dev.id, 1, Path::new("/")),
            Err(StateError::NotFound { .. })
        ));
        state.commit(&dev.id).unwrap();

        let out = tempfile::tempdir().unwrap();
        let written = state.export_revision(&dev.id, 1, out.path()).unwrap();
        assert_eq!(written, out.path().join("dev-r1"));

        let Imported::Environment { environment, .. } =
            state.import(&written, Some(&ws.id), Some("copy")).unwrap()
        else {
            panic!("an environment directory imports as an environment");
        };
        assert_eq!(
            (environment.name.as_str(), environment.head),
            ("copy", Some(1))
        );
        assert_eq!(environment.selection, dev.selection);

        // Named after the directory without a name.
        let Imported::Environment { environment, .. } =
            state.import(&written, Some(&ws.id), None).unwrap()
        else {
            panic!("an environment");
        };
        assert_eq!(environment.name, "dev-r1");
        assert!(matches!(
            state.import(&written, Some(&ws.id), None),
            Err(StateError::Duplicate { .. })
        ));
        assert!(matches!(
            state.import(&written, None, None),
            Err(StateError::Invalid { .. })
        ));
    }

    #[test]
    fn a_directory_without_a_manifest_is_refused() {
        let (_dir, state) = temp_state();
        let empty = tempfile::tempdir().unwrap();
        assert!(matches!(
            state.import(empty.path(), None, None),
            Err(StateError::Invalid { .. })
        ));
        assert!(state.workspaces().unwrap().is_empty());
    }
}
