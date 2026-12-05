//! The release an environment on Neon plans from: its pin (`[context.neon_release]`) and
//! that release's distribution manifest (`manifest.json`), which says what its Neon
//! Functions need and how they authenticate their callers. trestle plans such an
//! environment only with both: identity defaults to the branch's Neon Auth there, whose
//! audiences the manifest's functions declare, and a function that doesn't authenticate
//! its callers runs only from a release whose manifest says how it does.
//!
//! An environment that goes onto Neon is pinned to [`DEFAULT_VERSION`] of trestle's
//! default release repository, the release this app ships with (Configure → Neon
//! changes it). [`Releases`] fetches a
//! pinned release's manifest from its GitHub release through olai-stack-host's release
//! source, checked against the release's `SHA256SUMS`, and the draft keeps it, so its
//! revisions plan from it offline too.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use olai_stack_host::deploy::release::{
    GithubRelease, ReleaseSource, SUMS_FILE, parse_sums, verify,
};
use olai_stack_state::Draft;
use olai_stack_topology::distribution::{DISTRIBUTION_FILE, DistributionManifest};
use olai_stack_topology::neon_deploy::{DEFAULT_RELEASE_REPOSITORY, NeonRelease};
use olai_stack_topology::{Catalog, Selection};
use serde::Serialize;

/// The release an environment that goes onto Neon is pinned to: the one this app ships
/// with. The app and the environments are released together as `v<version>`, so this
/// is the app's own version, the root placeholder's (`build.rs`), and moves with each
/// release.
#[cfg(not(test))]
pub const DEFAULT_VERSION: &str = env!("LUMINESCENT_RELEASE");

/// In this crate's tests, the release their fixture holds
/// (`tests/fixtures/release-v0.0.8`), whatever version the app is at.
#[cfg(test)]
pub const DEFAULT_VERSION: &str = "0.0.8";

/// How long one fetch may take before it fails.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a failed fetch is remembered, so saving a draft as you edit doesn't wait on
/// the network every time while it is down.
const FAILURE_TTL: Duration = Duration::from_secs(30);

/// The release a new Neon environment is pinned to.
pub fn default_release() -> NeonRelease {
    NeonRelease {
        version: DEFAULT_VERSION.to_owned(),
        repository: None,
        web_origin: None,
    }
}

/// The repository `release` is of (`owner/name`).
pub fn repository(release: &NeonRelease) -> &str {
    release
        .repository
        .as_deref()
        .unwrap_or(DEFAULT_RELEASE_REPOSITORY)
}

/// Why a release's manifest isn't there: the message says which release, from where, and
/// what to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
#[error("{message}")]
pub struct ReleaseError {
    pub message: String,
}

impl ReleaseError {
    fn fetch(release: &NeonRelease, cause: impl std::fmt::Display) -> Self {
        ReleaseError {
            message: format!(
                "couldn't fetch release v{}'s manifest from github.com/{} ({cause}). An \
                 environment on Neon plans from its release: check your connection, or \
                 choose another release in Configure → Neon",
                release.version(),
                repository(release),
            ),
        }
    }
}

/// Whether `selection` runs partly on Neon: a module it lists is hosted by a Neon vendor,
/// configured so or by its own default (`neon-storage`). The rule trestle's planner
/// applies to default identity to Neon Auth.
pub fn on_neon(selection: &Selection, catalog: &Catalog) -> bool {
    selection
        .hosted
        .values()
        .any(|h| h.vendor.is_some_and(|v| v.is_neon()))
        || selection.modules.iter().any(|m| {
            catalog
                .get(m)
                .and_then(|m| m.provides().hosted_default.as_ref())
                .and_then(|h| h.vendor)
                .is_some_and(|v| v.is_neon())
        })
}

/// Where a release's assets come from, by release: its GitHub release, or (tests) a
/// fixture directory.
type SourceFor =
    dyn Fn(&NeonRelease) -> anyhow::Result<Box<dyn ReleaseSource>> + Send + Sync + 'static;

enum Cached {
    Manifest(String),
    Failed { error: ReleaseError, at: Instant },
}

/// Release manifests by (repository, version), fetched once: a release's assets never
/// change.
pub struct Releases {
    source: Box<SourceFor>,
    cache: Mutex<BTreeMap<(String, String), Cached>>,
}

impl Default for Releases {
    fn default() -> Self {
        Releases::new(|release| {
            Ok(Box::new(GithubRelease::new(
                repository(release),
                release.version(),
            )?))
        })
    }
}

impl Releases {
    /// Releases fetched from `source`.
    pub fn new(
        source: impl Fn(&NeonRelease) -> anyhow::Result<Box<dyn ReleaseSource>> + Send + Sync + 'static,
    ) -> Self {
        Releases {
            source: Box::new(source),
            cache: Mutex::new(BTreeMap::new()),
        }
    }

    /// Releases read from `dir`, a release's assets (tests, and an offline mirror).
    pub fn from_dir(dir: impl Into<std::path::PathBuf>) -> Arc<Self> {
        let dir = dir.into();
        Arc::new(Releases::new(move |_| {
            Ok(Box::new(olai_stack_host::deploy::DirRelease(dir.clone())))
        }))
    }

    fn key(release: &NeonRelease) -> (String, String) {
        (repository(release).to_owned(), release.version().to_owned())
    }

    /// The text of `release`'s `manifest.json`, fetched on first use. Blocking: it runs
    /// the fetch on a thread of its own, so it may be called from any context (the
    /// store's calls run on blocking threads).
    pub fn manifest(&self, release: &NeonRelease) -> Result<String, ReleaseError> {
        let key = Self::key(release);
        match self.cache.lock().unwrap().get(&key) {
            Some(Cached::Manifest(text)) => return Ok(text.clone()),
            Some(Cached::Failed { error, at }) if at.elapsed() < FAILURE_TTL => {
                return Err(error.clone());
            }
            _ => {}
        }
        let fetched = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|e| ReleaseError::fetch(release, e))?;
                    rt.block_on(self.fetch(release))
                })
                .join()
                .unwrap_or_else(|_| Err(ReleaseError::fetch(release, "the fetch panicked")))
        });
        let entry = match &fetched {
            Ok(text) => Cached::Manifest(text.clone()),
            Err(error) => Cached::Failed {
                error: error.clone(),
                at: Instant::now(),
            },
        };
        self.cache.lock().unwrap().insert(key, entry);
        fetched
    }

    /// Fetch `release`'s manifest, checked against its `SHA256SUMS` and its pin.
    async fn fetch(&self, release: &NeonRelease) -> Result<String, ReleaseError> {
        let fail = |e: anyhow::Error| ReleaseError::fetch(release, format!("{e:#}"));
        let source = (self.source)(release).map_err(fail)?;
        let get = async {
            let sums = source.get(SUMS_FILE).await?;
            let sums = parse_sums(std::str::from_utf8(&sums)?)?;
            let bytes = source.get(DISTRIBUTION_FILE).await?;
            verify(DISTRIBUTION_FILE, &bytes, &sums, None)?;
            anyhow::Ok(String::from_utf8(bytes)?)
        };
        let text = tokio::time::timeout(FETCH_TIMEOUT, get)
            .await
            .map_err(|_| fail(anyhow::anyhow!("timed out after {FETCH_TIMEOUT:?}")))?
            .map_err(fail)?;
        let manifest = DistributionManifest::from_json(&text).map_err(|e| ReleaseError {
            message: format!(
                "release v{}'s manifest.json isn't one trestle reads: {e}",
                release.version()
            ),
        })?;
        if manifest.version() != release.version() {
            return Err(ReleaseError {
                message: format!(
                    "release v{}'s manifest.json is v{}'s",
                    release.version(),
                    manifest.version()
                ),
            });
        }
        Ok(text)
    }

    /// Give `draft` the release it plans from, if it runs on Neon: pin
    /// [`default_release`] when it pins none, and fetch the pinned release's manifest when
    /// the draft doesn't hold it. Whether the draft changed; a fetch that fails leaves the
    /// manifest out and is the error (the pin is kept).
    pub fn attach(&self, draft: &mut Draft, catalog: &Catalog) -> AttachResult {
        if !on_neon(&draft.manifest.selection, catalog) {
            return AttachResult::default();
        }
        let ctx = &mut draft.manifest.context;
        let pinned = ctx.neon_release.is_none();
        let release = ctx.neon_release.get_or_insert_with(default_release).clone();
        let held = draft
            .parsed_release_manifest()
            .ok()
            .flatten()
            .is_some_and(|m| m.version() == release.version());
        if held {
            return AttachResult {
                changed: pinned,
                error: None,
            };
        }
        match self.manifest(&release) {
            Ok(text) => {
                draft.release_manifest = Some(text);
                AttachResult {
                    changed: true,
                    error: None,
                }
            }
            Err(error) => {
                // Another release's manifest doesn't plan this pin.
                let dropped = draft.release_manifest.take().is_some();
                AttachResult {
                    changed: pinned || dropped,
                    error: Some(error),
                }
            }
        }
    }

    /// Pin `draft` to `version` of `release`'s repository and fetch its manifest. The
    /// draft is unchanged when the fetch fails.
    pub fn set(&self, draft: &mut Draft, release: NeonRelease) -> Result<(), ReleaseError> {
        let text = self.manifest(&release)?;
        draft.manifest.context.neon_release = Some(release);
        draft.release_manifest = Some(text);
        Ok(())
    }
}

/// What [`Releases::attach`] did.
#[derive(Debug, Default)]
#[must_use]
pub struct AttachResult {
    /// The draft changed: save it.
    pub changed: bool,
    /// Its release's manifest couldn't be fetched: it doesn't plan until it is.
    pub error: Option<ReleaseError>,
}

#[cfg(test)]
pub(crate) mod tests {
    use olai_stack_topology::manifest::EnvManifest;
    use olai_stack_topology::{PlanCtx, baseline_catalog};

    use super::*;

    /// The v0.0.8 release's `manifest.json` and `SHA256SUMS`, as GitHub serves them.
    pub(crate) fn fixture_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/release-v0.0.8")
    }

    /// Releases read from [`fixture_dir`].
    pub(crate) fn fixture_releases() -> Arc<Releases> {
        Releases::from_dir(fixture_dir())
    }

    #[test]
    fn the_app_ships_with_the_root_placeholder_s_release() {
        // What DEFAULT_VERSION is outside these tests: build.rs's, from the root
        // Cargo.toml, so the default moves with every release and no one bumps it.
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../Cargo.toml");
        let doc: toml::Table = toml::from_str(&std::fs::read_to_string(root).unwrap()).unwrap();
        assert_eq!(
            doc["package"]["version"].as_str(),
            Some(env!("LUMINESCENT_RELEASE"))
        );
    }

    /// Releases that can't be fetched.
    pub(crate) fn offline_releases() -> Arc<Releases> {
        Arc::new(Releases::new(|_| anyhow::bail!("offline")))
    }

    fn draft(selection: serde_json::Value) -> Draft {
        Draft::new(EnvManifest::new(
            serde_json::from_value(selection).unwrap(),
            PlanCtx::default(),
        ))
    }

    fn uc_on_neon() -> Draft {
        draft(serde_json::json!({
            "modules": ["unity-catalog-rs"],
            "hosted": { "unity-catalog-rs": { "vendor": "neon-function", "connection": { "kind": "function" } } }
        }))
    }

    #[test]
    fn a_release_s_manifest_is_fetched_checked_and_kept() {
        let releases = fixture_releases();
        let text = releases.manifest(&default_release()).unwrap();
        assert_eq!(
            DistributionManifest::from_json(&text).unwrap().version(),
            DEFAULT_VERSION
        );
        // `v0.0.8` names the same release.
        let v = NeonRelease {
            version: format!("v{DEFAULT_VERSION}"),
            ..default_release()
        };
        assert_eq!(releases.manifest(&v).unwrap(), text);
    }

    #[test]
    fn a_manifest_that_doesn_t_match_its_sums_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let text = std::fs::read_to_string(fixture_dir().join("manifest.json")).unwrap();
        std::fs::write(
            dir.path().join("manifest.json"),
            text.replace("0.0.8", "0.0.9"),
        )
        .unwrap();
        std::fs::copy(
            fixture_dir().join("SHA256SUMS"),
            dir.path().join("SHA256SUMS"),
        )
        .unwrap();
        let err = Releases::from_dir(dir.path())
            .manifest(&default_release())
            .unwrap_err();
        assert!(err.message.contains("doesn't match SHA256SUMS"), "{err}");
    }

    #[test]
    fn a_release_that_can_t_be_fetched_says_which_and_what_to_do() {
        let err = offline_releases().manifest(&default_release()).unwrap_err();
        assert!(
            err.message.contains(
                "couldn't fetch release v0.0.8's manifest from github.com/open-lakehouse/luminescent-lakehouse (offline)"
            ),
            "{err}"
        );
        assert!(err.message.contains("Configure → Neon"), "{err}");
    }

    #[test]
    fn a_draft_on_neon_is_pinned_and_holds_its_release() {
        let catalog = baseline_catalog();
        let mut d = uc_on_neon();
        let done = fixture_releases().attach(&mut d, &catalog);
        assert!(done.changed && done.error.is_none(), "{done:?}");
        assert_eq!(d.manifest.context.neon_release, Some(default_release()));
        assert!(d.parsed_release_manifest().unwrap().is_some());
        // Attaching again changes nothing.
        assert!(!fixture_releases().attach(&mut d, &catalog).changed);
    }

    #[test]
    fn a_local_draft_gets_no_release() {
        let mut d = draft(serde_json::json!({ "modules": ["unity-catalog-rs"] }));
        let done = fixture_releases().attach(&mut d, &baseline_catalog());
        assert!(!done.changed);
        assert_eq!(d.manifest.context.neon_release, None);
        assert_eq!(d.release_manifest, None);
    }

    #[test]
    fn offline_a_draft_is_still_pinned_and_says_why_it_has_no_manifest() {
        let mut d = uc_on_neon();
        let done = offline_releases().attach(&mut d, &baseline_catalog());
        assert!(done.changed);
        assert!(done.error.is_some());
        assert_eq!(d.manifest.context.neon_release, Some(default_release()));
        assert_eq!(d.release_manifest, None);
    }

    #[test]
    fn setting_a_release_that_can_t_be_fetched_changes_nothing() {
        let mut d = uc_on_neon();
        let before = d.clone();
        let other = NeonRelease {
            version: "0.0.1".into(),
            ..default_release()
        };
        assert!(offline_releases().set(&mut d, other).is_err());
        assert_eq!(d, before);
    }
}
