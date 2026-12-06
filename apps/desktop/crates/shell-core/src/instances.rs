//! Running environments: an environment's head revision as a Docker Compose instance, on
//! olai-stack-host's runner ([`olai_stack_host::run`]), the one `trestle up` / `trestle down`
//! run on too. The app and the CLI share the instances (the store records them and their
//! slots), so either stops what the other started, and both mint the same secrets and make
//! keyrings by the same rule.
//!
//! What runs comes from Docker (`compose ps`), as `trestle ps` / `trestle health` report it;
//! the store only records what is wanted. [`Runner::changes`] follows Docker's events for
//! every instance, so the UI refreshes when a container starts, dies or changes health,
//! whoever started it.
//!
//! The runner adds the app's own parts: the views' keys ([`ServiceKeys`]), the work graph's
//! route check before a start ([`crate::workgraph_agents::check_routes`]), the service UIs
//! and the gateway roots the service directory binds, and how an agent reaches MLflow's AI
//! Gateway.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use futures::Stream;
use olai_stack_host::Host;
use olai_stack_host::run::StartOptions;
pub use olai_stack_host::run::{
    CurrentEnvironment, EnvironmentRun, InstanceChange, InstanceLabel, InstanceStatus,
    KEYCHAIN_SERVICE, LogEntry, ReconcileReport, RunError, START_TIMEOUT, SecretNeed, SecretNeeds,
    ServiceRow, WorkspaceRun,
};
use olai_stack_runtime::neon::NeonBinding;
use olai_stack_runtime::{
    ComposeEngine, DockerCli, EnvProvider, KeychainProvider, LogOptions, SecretProviders,
};
use olai_stack_state::{InstanceId, Store, VarValue};
use olai_stack_topology::projection::plan_result_for_manifest;
use serde::Serialize;

use crate::databricks;
use crate::keys::ServiceKeys;
use crate::models;
use crate::neon::{NeonEnvironments, NeonNeeds, NeonTarget, SecretSink, binding_of};
use crate::token_endpoint::TokenEndpoints;
use crate::vars;

type Result<T> = std::result::Result<T, RunError>;

/// The service UIs that open in a window of their own (they keep a cookie session,
/// which an iframe under the app's origin can't), by module, with their names.
pub const WINDOWED_UIS: &[(&str, &str)] = &[
    ("mlflow", "MLflow"),
    ("jaeger", "Jaeger"),
    ("marimo", "marimo"),
    ("omnigent", "Omnigent"),
];

/// A service UI of a running instance, to open in its own window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ServiceUi {
    pub module_id: String,
    pub name: String,
    /// On the instance's own host name, `http://<host label>.localhost:<port>/<base>/`,
    /// so two instances' cookies stay apart (cookies ignore ports).
    pub url: String,
}

/// How an agent on the laptop (Claude Code, Codex) reaches a running instance's MLflow
/// AI Gateway: what the MLflow tab's snippet is built from. It holds no credential:
/// the gateway's route drops whatever a client sends, and calls the upstream with the
/// environment's own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct AgentConnect {
    /// The plan's `MLFLOW_AI_GATEWAY_URL`, from the host: `http://localhost:<port>/ai-gateway`.
    pub gateway_url: String,
    /// The gateway's endpoints, by the model id clients ask for (`claude-opus-5-5`).
    pub models: Vec<String>,
    /// Its upstream: `keys`, `databricks` or `neon`.
    pub upstream: String,
    /// The Databricks profile its calls run as, under `databricks`.
    pub profile: Option<String>,
    /// The Neon branch whose gateway it calls, under `neon`.
    pub branch: Option<String>,
}

/// The client environment trestle renders into an instance's tree for callers on the host.
const CLIENT_HOST_ENV: &str = "client/host.env";
/// The variable in it naming MLflow's AI Gateway.
const MLFLOW_AI_GATEWAY_URL_VAR: &str = "MLFLOW_AI_GATEWAY_URL";

/// `name`'s value in a dotenv file's `text`.
fn dotenv_value(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        (key.trim() == name).then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// `name` as one DNS label: lowercase letters, digits and dashes.
fn dns_label(name: &str) -> String {
    let mapped: String = name
        .chars()
        .map(|c| match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => c,
            _ => '-',
        })
        .collect();
    let label = mapped.trim_matches('-');
    if label.is_empty() {
        "trestle".into()
    } else {
        label.chars().take(63).collect()
    }
}

/// Where one module of a running instance is reached: its gateway root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ServiceRoot {
    pub module_id: String,
    pub url: String,
}

impl olai_stack_host::run::ModuleKeys for ServiceKeys {
    fn module(&self, id: &str) -> String {
        ServiceKeys::module(self, id)
    }
}

/// The host as the app runs it: the views' keys, and no route carrying the apps token.
fn for_the_app(host: Host) -> Host {
    host.with_keys(Arc::new(|catalog, req| {
        Box::new(ServiceKeys::new(catalog, req))
    }))
    .with_start_check(Arc::new(|revision| {
        crate::workgraph_agents::check_routes(&revision.manifest().selection)
    }))
}

/// Starts, stops and reports instances: olai-stack-host's runner, with the app's parts.
pub struct Runner {
    host: Host,
}

impl Runner {
    /// On the `docker` on `PATH`, with secrets from the process environment and the keychain
    /// (as the CLI resolves them, and where Start mints them), the Databricks token endpoints,
    /// and Neon branches through `neon` when the Neon CLI is installed.
    pub fn docker(store: Arc<Store>, home: &Path, neon: Option<Arc<NeonEnvironments>>) -> Self {
        let providers = SecretProviders::new()
            .with(EnvProvider)
            .with(KeychainProvider::new(KEYCHAIN_SERVICE));
        let host = Host::new(store, Arc::new(DockerCli::new()))
            .with_home(home)
            .with_start_timeout(START_TIMEOUT)
            .with_secrets(Arc::new(KeychainProvider::new(KEYCHAIN_SERVICE)), providers);
        let host = match neon {
            Some(neon) => host.with_neon_environments(neon),
            None => host,
        };
        Runner {
            host: for_the_app(host),
        }
    }

    /// On `engine`, with no secret providers beyond the process environment and no host-port
    /// probe (tests).
    pub fn with_engine(
        store: Arc<Store>,
        engine: impl ComposeEngine + 'static,
        home: &Path,
    ) -> Self {
        let host = Host::new(store, Arc::new(engine))
            .with_home(home)
            .without_port_probe()
            .with_start_timeout(START_TIMEOUT);
        Runner {
            host: for_the_app(host),
        }
    }

    /// Serve the token endpoints of instances that use a Databricks profile from `endpoints`
    /// (tests: one on loopback).
    pub fn with_endpoints(self, endpoints: TokenEndpoints) -> Self {
        Runner {
            host: self.host.with_token_endpoints(endpoints),
        }
    }

    /// The token endpoints.
    pub fn endpoints(&self) -> Option<&TokenEndpoints> {
        Some(self.host.token_endpoints())
    }

    /// Mint keys into `secrets`, and resolve the instances' secrets with `providers`, which
    /// must read what `secrets` writes (tests).
    pub fn with_secrets(self, secrets: Arc<dyn SecretSink>, providers: SecretProviders) -> Self {
        Runner {
            host: self.host.with_secrets(secrets, providers),
        }
    }

    /// Neon branches through `neon` (tests).
    pub fn with_neon(self, neon: Arc<NeonEnvironments>) -> Self {
        Runner {
            host: self.host.with_neon_environments(neon),
        }
    }

    /// The host the runner runs on.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The secrets the head revision of `env_id` declares that nothing sets yet
    /// ([`Host::missing_secrets`]).
    pub fn missing_secrets(&self, env_id: &str) -> Result<SecretNeeds> {
        self.host.missing_secrets(env_id)
    }

    /// What the environment's head revision needs of a Neon branch.
    pub fn neon_needs(&self, env_id: &str) -> Result<NeonNeeds> {
        self.host.neon_needs(env_id)
    }

    /// The URLs of the functions the instance's branch runs for it, by the key the views
    /// address them by (none when it isn't bound to one).
    pub async fn function_roots(&self, instance_id: &str) -> Result<Vec<ServiceRoot>> {
        Ok(self
            .host
            .function_roots(instance_id)
            .await?
            .into_iter()
            .map(|r| ServiceRoot {
                module_id: r.key,
                url: r.url,
            })
            .collect())
    }

    /// Before branch `branch_id` goes: unbind the workspace's stopped instances on it.
    pub async fn release_branch(&self, workspace_id: &str, branch_id: &str) -> Result<()> {
        self.host.release_branch(workspace_id, branch_id).await
    }

    /// The branch the environment's instances are bound to.
    pub fn branch_binding(&self, env_id: &str) -> Result<Option<NeonBinding>> {
        self.host.branch_binding(env_id)
    }

    /// Undo the instance's branch binding (its credentials revoked).
    pub async fn unbind(&self, instance_id: &str) -> Result<()> {
        self.host.unbind(instance_id).await
    }

    /// The instance's effective environment, as it launches (or launched) with it, secrets
    /// masked, as the view shows it: the host's [`Host::effective_env`], the one resolver a
    /// start launches through too.
    pub async fn effective_env(&self, instance_id: &str) -> Result<vars::EffectiveView> {
        let instance = self
            .host
            .store()
            .instance(&InstanceId(instance_id.to_owned()))?;
        let env = self.host.effective_env(instance_id).await?;
        vars::effective_view(self.host.store(), &instance, &env).map_err(|e| RunError::Other {
            message: e.to_string(),
        })
    }

    /// Start the environment's head revision ([`Host::start`]), stopping the workspace's
    /// other instances first with `one_at_a_time`, bound to `target` first when given.
    pub async fn start(
        &self,
        env_id: &str,
        one_at_a_time: bool,
        target: Option<&NeonTarget>,
    ) -> Result<InstanceStatus> {
        let started = self
            .host
            .start(
                env_id,
                StartOptions {
                    revision: None,
                    one_at_a_time,
                    bind: target.map(Into::into),
                },
            )
            .await?;
        for note in &started.notes {
            tracing::info!(env = %env_id, "{note}");
        }
        Ok(started.status)
    }

    /// Hand a rotated egress credential to the environment's running instances.
    pub async fn recreate_secret_server(&self, env_id: &str) -> Result<Vec<String>> {
        self.host.recreate_secret_server(env_id).await
    }

    /// Stop the environment's instances, then drop an idle mesh.
    pub async fn stop(&self, env_id: &str) -> Result<()> {
        self.host.stop(env_id).await
    }

    /// Stop one instance, then drop an idle mesh.
    pub async fn stop_instance(&self, instance_id: &str) -> Result<()> {
        self.host.stop_instance(instance_id).await
    }

    /// Drop the token endpoints of instances that no longer run.
    pub async fn prune_endpoints(&self) -> Result<()> {
        self.host.prune_endpoints().await
    }

    /// Every instance's container changes from now on ([`Host::changes`]).
    pub async fn changes(&self) -> Result<impl Stream<Item = InstanceChange> + Send + 'static> {
        self.host.changes().await
    }

    /// Match what Docker runs against the store, as at launch ([`Host::reconcile`]).
    pub async fn reconcile(&self) -> Result<ReconcileReport> {
        self.host.reconcile().await
    }

    /// The instance's logs: the last `tail` lines of each service, then, with `follow`, what
    /// they log from now on.
    pub async fn logs(
        &self,
        instance_id: &str,
        tail: Option<u32>,
        follow: bool,
    ) -> Result<impl Stream<Item = std::result::Result<LogEntry, String>> + Send + 'static> {
        let opts = LogOptions {
            follow,
            tail,
            services: Vec::new(),
        };
        self.host.logs(instance_id, opts).await
    }

    /// The id of the environment's workspace.
    pub fn workspace_of(&self, env_id: &str) -> Result<String> {
        self.host.workspace_of(env_id)
    }

    /// Whether the instance's project runs in Docker.
    pub async fn is_running(&self, instance_id: &str) -> Result<bool> {
        self.host.is_running(instance_id).await
    }

    /// The workspace's environments, each with its instances and their containers.
    pub async fn workspace(&self, workspace_id: &str) -> Result<WorkspaceRun> {
        self.host.workspace(workspace_id).await
    }

    /// The instance, as the current environment.
    pub fn describe(&self, instance_id: &str) -> Result<CurrentEnvironment> {
        self.host.describe(instance_id)
    }

    /// What the instance's gateway exposes, by the key the views address each module by
    /// ([`ServiceKeys`]): each module's root on the
    /// gateway listener (surface) that serves it, `http://localhost:<port>/`, under the
    /// base path its service serves itself at (headwaters' `/lineage`, so its UI's links
    /// resolve behind the gateway). The services' clients send their own paths under
    /// that root, as they do to a Neon Function's URL, where the service is at the root.
    pub fn bindings(&self, instance_id: &str) -> Result<Vec<ServiceRoot>> {
        let (manifest, catalog) = self.host.placed_manifest(instance_id)?;
        let plan = match manifest.plan(&catalog) {
            Ok(plan) => plan,
            Err(e) => {
                tracing::warn!(instance = %instance_id, "the instance's revision doesn't plan: {e}");
                return Ok(Vec::new());
            }
        };
        let Some(origin) = plan.gateway_url() else {
            return Ok(Vec::new());
        };
        let dto = plan_result_for_manifest(&manifest, &catalog).map_err(|e| RunError::Other {
            message: e.to_string(),
        })?;
        let origin = reqwest::Url::parse(&origin).map_err(|e| RunError::Other {
            message: format!("gateway URL `{origin}`: {e}"),
        })?;
        let keys = ServiceKeys::new(&catalog, &plan.neon_requirements());
        let mut roots = BTreeMap::new();
        for surface in dto.graph.nodes.iter().flat_map(|n| &n.surfaces) {
            for exposed in &surface.exposes {
                let base = plan
                    .services
                    .iter()
                    .find(|(id, _)| id.as_str() == exposed.module)
                    .and_then(|(_, specs)| specs.iter().find(|s| !s.base_path.is_empty()))
                    .map_or("", |s| s.base_path.trim_end_matches('/'));
                let mut url = origin.clone();
                url.set_path(&format!("{base}/"));
                url.set_query(None);
                let _ = url.set_port(Some(surface.host_port));
                roots.entry(keys.module(&exposed.module)).or_insert(url);
            }
        }
        Ok(roots
            .into_iter()
            .map(|(module_id, url)| ServiceRoot {
                module_id,
                url: url.to_string(),
            })
            .collect())
    }

    /// The instance's service UIs that open in their own window ([`WINDOWED_UIS`]), at
    /// their gateway roots on the instance's own host name.
    pub fn service_uis(&self, instance_id: &str) -> Result<Vec<ServiceUi>> {
        let label = dns_label(
            &self
                .host
                .instances()
                .placement(&InstanceId(instance_id.to_owned()))?
                .host_label,
        );
        let roots = self.bindings(instance_id)?;
        let mut uis = Vec::new();
        for (module, name) in WINDOWED_UIS {
            let Some(root) = roots.iter().find(|r| r.module_id == *module) else {
                continue;
            };
            let mut url = reqwest::Url::parse(&root.url).map_err(|e| RunError::Other {
                message: format!("`{}`: {e}", root.url),
            })?;
            url.set_host(Some(&format!("{label}.localhost")))
                .map_err(|e| RunError::Other {
                    message: e.to_string(),
                })?;
            uis.push(ServiceUi {
                module_id: (*module).to_owned(),
                name: (*name).to_owned(),
                url: url.to_string(),
            });
        }
        Ok(uis)
    }

    /// How an agent on the laptop reaches the instance's MLflow AI Gateway, once its
    /// tree is rendered (`None` without MLflow): the snippet on the MLflow tab.
    pub fn connect_agent(&self, instance_id: &str) -> Result<Option<AgentConnect>> {
        let instance = self
            .host
            .store()
            .instance(&InstanceId(instance_id.to_owned()))?;
        let file = self
            .host
            .instances()
            .dir(&instance.id)
            .join(CLIENT_HOST_ENV);
        let Some(gateway_url) = std::fs::read_to_string(file)
            .ok()
            .and_then(|text| dotenv_value(&text, MLFLOW_AI_GATEWAY_URL_VAR))
            .filter(|url| !url.is_empty())
        else {
            return Ok(None);
        };
        let (plan, _) = self
            .host
            .revision_plan(&instance.environment.0, instance.revision)?;
        let Some(mlflow) = plan
            .bindings
            .get(&olai_stack_topology::ModuleId(models::MLFLOW.to_owned()))
        else {
            return Ok(None);
        };
        let upstream = mlflow
            .knobs
            .get(models::UPSTREAM_KNOB)
            .unwrap_or("keys")
            .to_owned();
        // The seed names each endpoint after the model id, without Databricks' prefix.
        let models = models::model_ids(mlflow.knobs.get(models::MLFLOW_MODELS_KNOB).unwrap_or(""))
            .into_iter()
            .map(|id| {
                id.strip_prefix("databricks-")
                    .map(str::to_owned)
                    .unwrap_or(id)
            })
            .collect();
        let env = self.host.store().environment(&instance.environment)?;
        let workspace = self.host.store().workspace_by_id(&env.workspace)?;
        let profile = [&env.vars, &workspace.vars].iter().find_map(|vars| {
            match vars.get(databricks::PROFILE_VAR) {
                Some(VarValue::Literal(p)) if !p.trim().is_empty() => Some(p.trim().to_owned()),
                _ => None,
            }
        });
        Ok(Some(AgentConnect {
            gateway_url: gateway_url.trim_end_matches('/').to_owned(),
            models,
            profile: (upstream == "databricks").then_some(profile).flatten(),
            branch: (upstream == "neon")
                .then(|| binding_of(&instance).map(|b| b.branch_name))
                .flatten(),
            upstream,
        }))
    }
}

#[cfg(test)]
mod tests {
    use olai_stack_runtime::{FakeCall, FakeEngine, Health};
    use olai_stack_topology::manifest::EnvManifest;

    use super::*;
    use crate::state::SharedState;

    #[test]
    fn a_databricks_cli_failure_reaches_the_ui_as_a_databricks_error() {
        let cli = olai_stack_host::testing::FakeCli::default();
        let err = RunError::from(databricks::list_profiles(&cli).unwrap_err());
        let RunError::Databricks { message } = &err else {
            panic!("expected a Databricks error: {err:?}");
        };
        assert!(message.contains("isn't installed"), "{message}");
        assert_eq!(serde_json::to_value(&err).unwrap()["kind"], "databricks");
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        state: SharedState,
        engine: FakeEngine,
        runner: Runner,
        dev: String,
        workspace: String,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let state = SharedState::open(Some(dir.path())).unwrap();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state.workspace(&ws.id).unwrap().environments.remove(0).id;
        let engine = FakeEngine::new();
        let runner = Runner::with_engine(state.store(), engine.clone(), state.home());
        Fixture {
            _dir: dir,
            state,
            engine,
            runner,
            dev,
            workspace: ws.id,
        }
    }

    /// A keychain in memory that the runtime also resolves `keychain` secrets from.
    #[derive(Clone, Default)]
    struct Keychain(Arc<olai_stack_host::testing::MemorySecrets>);

    impl olai_stack_runtime::SecretProvider for Keychain {
        fn name(&self) -> &str {
            "keychain"
        }
        fn get(
            &self,
            key: &str,
        ) -> std::result::Result<olai_stack_runtime::SecretValue, olai_stack_runtime::SecretError>
        {
            self.0
                .values
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .map(olai_stack_runtime::SecretValue::new)
                .ok_or_else(|| olai_stack_runtime::SecretError::Missing {
                    provider: "keychain".into(),
                    key: key.into(),
                })
        }
    }

    /// The fixture with a keychain in memory.
    fn keychain_fixture() -> (Fixture, Keychain) {
        let f = fixture();
        let keychain = Keychain::default();
        let runner = Runner::with_engine(f.state.store(), f.engine.clone(), f.state.home())
            .with_secrets(
                keychain.0.clone(),
                SecretProviders::new().with(keychain.clone()),
            );
        (Fixture { runner, ..f }, keychain)
    }

    /// Replace the environment's Unity Catalog with `implementation`, in a container.
    fn run_unity_catalog(f: &Fixture, implementation: &str) {
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        modules.retain(|m| !m.as_str().is_some_and(|m| m.starts_with("unity-catalog")));
        modules.push(implementation.into());
        f.state.set_selection(&f.dev, selection).unwrap();
    }

    /// The environment passed to the last `up`.
    fn last_up(engine: &FakeEngine) -> (std::path::PathBuf, BTreeMap<String, String>) {
        engine
            .calls()
            .into_iter()
            .rev()
            .find_map(|c| match c {
                FakeCall::Up { dir, env, .. } => Some((dir, env)),
                _ => None,
            })
            .expect("an up")
    }

    /// The fixture with Neon: project `p`, whose default branch `main` runs the
    /// `unitycatalog`, `headwaters` and `authz` functions.
    fn neon_fixture() -> (Fixture, Arc<olai_stack_runtime::neon::FakeNeon>) {
        neon_fixture_with(Some("p"))
    }

    /// [`neon_fixture`], the workspaces' project defaulting to `env_project`.
    fn neon_fixture_with(
        env_project: Option<&str>,
    ) -> (Fixture, Arc<olai_stack_runtime::neon::FakeNeon>) {
        let f = fixture();
        let fake = Arc::new(olai_stack_runtime::neon::FakeNeon::new("p"));
        fake.deploy_function("main", "unitycatalog");
        fake.deploy_function("main", "headwaters");
        fake.deploy_function("main", "authz");
        let neon = Arc::new(NeonEnvironments::new(
            f.state.store(),
            fake.clone(),
            Arc::new(olai_stack_host::testing::MemorySecrets::default()),
            crate::neon::ProjectDefaults {
                env_var: None,
                fallback: Some(
                    env_project
                        .unwrap_or(crate::neon::DEFAULT_PROJECT)
                        .to_owned(),
                ),
            },
        ));
        let runner =
            Runner::with_engine(f.state.store(), f.engine.clone(), f.state.home()).with_neon(neon);
        (Fixture { runner, ..f }, fake)
    }

    /// `modules`, each of `functions` hosted as a Neon Function. With a Unity Catalog
    /// function comes olai-pdp's (`authz`), which the release's `unitycatalog` requires.
    fn on_neon(modules: &[&str], functions: &[&str]) -> crate::Json {
        let uc = functions.iter().any(|m| m.starts_with("unity-catalog"));
        let mut modules = modules.to_vec();
        let mut functions = functions.to_vec();
        if uc {
            modules.push("olai-pdp");
            functions.push("olai-pdp");
        }
        let hosted: serde_json::Map<String, serde_json::Value> = functions
            .iter()
            .map(|m| {
                (
                    (*m).to_owned(),
                    serde_json::json!({ "vendor": "neon-function", "connection": { "kind": "function" } }),
                )
            })
            .collect();
        serde_json::json!({ "modules": modules, "hosted": hosted }).into()
    }

    #[tokio::test]
    async fn a_draft_from_before_the_unity_catalog_split_still_plans() {
        // `unity-catalog` as a Neon Function, in a draft stored before trestle split it into
        // `unity-catalog-oss` and `-rs` (a manifest older than version 6): it reads as
        // `unity-catalog-rs`, still hosted. A current draft's `unity-catalog` is a module
        // of that name, which trestle no longer migrates.
        let (f, _) = neon_fixture();
        let store = f.state.store();
        let id = olai_stack_state::EnvironmentId(f.dev.clone());
        let mut draft = store.environment(&id).unwrap().draft;
        let mut stored = draft.manifest.clone();
        stored.version = 5;
        stored.selection =
            serde_json::from_value(on_neon(&["unity-catalog"], &["unity-catalog"]).0).unwrap();
        // Read back as the store reads a stored draft.
        draft.manifest = EnvManifest::from_toml(&stored.to_toml().unwrap()).unwrap();
        store.update_draft(&id, &draft).unwrap();
        f.state.commit(&f.dev).unwrap();
        let needs = f.runner.neon_needs(&f.dev).unwrap();
        assert_eq!(needs.functions, ["olai-pdp", "unity-catalog"]);
        let started = f
            .runner
            .start(
                &f.dev,
                false,
                Some(&NeonTarget {
                    project: None,
                    branch: crate::neon::BranchChoice::Existing {
                        branch: "main".into(),
                    },
                }),
            )
            .await
            .unwrap();
        let roots = f.runner.function_roots(&started.id).await.unwrap();
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert_eq!(roots[1].module_id, "unity-catalog");
    }

    #[tokio::test]
    async fn either_unity_catalog_is_bound_as_unity_catalog() {
        for implementation in ["unity-catalog-oss", "unity-catalog-rs"] {
            let (f, _keychain) = keychain_fixture();
            run_unity_catalog(&f, implementation);
            f.state.commit(&f.dev).unwrap();
            f.engine
                .script("local_dev_r1", [("unitycatalog", Health::Healthy)]);
            let started = f.runner.start(&f.dev, false, None).await.unwrap();
            assert_eq!(
                started.services[0].module.as_deref(),
                Some("unity-catalog"),
                "{implementation}"
            );
            let bindings = f.runner.bindings(&started.id).unwrap();
            assert!(
                bindings.iter().any(|b| b.module_id == "unity-catalog"),
                "{implementation}: {bindings:?}"
            );
            assert!(
                bindings.iter().all(|b| b.module_id != implementation),
                "{implementation}: {bindings:?}"
            );
        }
    }

    // A function-hosted unity-catalog-rs needs none either: the Neon tests start one
    // on a runner without a keychain.

    /// Every file under the state directory (the database, the instances' trees).
    fn state_files(f: &Fixture) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        let mut dirs = vec![f.state.home().to_path_buf()];
        while let Some(d) = dirs.pop() {
            for entry in std::fs::read_dir(d).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path)
                } else {
                    files.push(path)
                }
            }
        }
        files
    }

    #[tokio::test]
    async fn start_on_a_branch_binds_it_and_its_functions() {
        let (f, _) = neon_fixture();
        f.state
            .set_selection(
                &f.dev,
                on_neon(
                    &["unity-catalog-rs", "headwaters"],
                    &["unity-catalog-rs", "headwaters"],
                ),
            )
            .unwrap();
        f.state.commit(&f.dev).unwrap();
        let choice = NeonTarget {
            project: None,
            branch: crate::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        };
        let started = f.runner.start(&f.dev, false, Some(&choice)).await.unwrap();
        let branch = started.branch.clone().unwrap();
        assert_eq!(branch.name, "main");
        assert_eq!(
            branch.functions,
            ["olai-pdp", "headwaters", "unity-catalog"]
        );
        // Nothing of the functions runs locally.
        let Some(FakeCall::Up { dir, .. }) = f.engine.calls().into_iter().next() else {
            panic!("no up");
        };
        let compose = std::fs::read_to_string(dir.join("compose.yaml")).unwrap();
        assert!(!compose.contains("unitycatalog:"), "{compose}");
        // The views reach the functions at their URLs.
        let roots = f.runner.function_roots(&started.id).await.unwrap();
        assert_eq!(
            roots,
            [
                ServiceRoot {
                    module_id: "headwaters".into(),
                    url: "https://br-main-headwaters.compute.fake.neon.tech/".into()
                },
                ServiceRoot {
                    module_id: "olai-pdp".into(),
                    url: "https://br-main-authz.compute.fake.neon.tech/".into()
                },
                ServiceRoot {
                    module_id: "unity-catalog".into(),
                    url: "https://br-main-unitycatalog.compute.fake.neon.tech/".into()
                },
            ]
        );
        // The gateway fronts them too: each has its root there, headwaters under the base
        // path its container serves at (the gateway cuts it on the way to the function).
        let gateway = f.runner.bindings(&started.id).unwrap();
        let at = |key: &str| {
            gateway
                .iter()
                .find(|r| r.module_id == key)
                .map(|r| r.url.clone())
                .unwrap_or_else(|| panic!("{key} not on the gateway: {gateway:?}"))
        };
        assert!(
            at("unity-catalog").starts_with("http://localhost:"),
            "{gateway:?}"
        );
        assert!(at("headwaters").ends_with("/lineage/"), "{gateway:?}");
        // The envoy config routes to the functions over TLS.
        let envoy = std::fs::read_to_string(dir.join("modules/envoy/envoy.yaml")).unwrap();
        assert!(
            envoy.contains("sni: br-main-unitycatalog.compute.fake.neon.tech"),
            "{envoy}"
        );
        // It stays bound: the next start needs no branch.
        f.runner.stop(&f.dev).await.unwrap();
        let again = f.runner.start(&f.dev, false, None).await.unwrap();
        assert_eq!(again.id, started.id);
        assert_eq!(again.branch.map(|b| b.name).as_deref(), Some("main"));
        // Unbinding a stopped instance drops it.
        f.runner.stop(&f.dev).await.unwrap();
        f.runner.unbind(&started.id).await.unwrap();
        assert!(matches!(
            f.runner.start(&f.dev, false, None).await,
            Err(RunError::NeedsBranch { .. })
        ));
    }

    #[tokio::test]
    async fn an_environment_s_own_project_wins_over_the_workspace_s() {
        // The workspaces default to `DEFAULT_PROJECT`, which FakeNeon doesn't know.
        let (f, _) = neon_fixture_with(None);
        f.state
            .set_selection(
                &f.dev,
                on_neon(&["unity-catalog-rs"], &["unity-catalog-rs"]),
            )
            .unwrap();
        f.state.commit(&f.dev).unwrap();
        let main = |project: Option<&str>| NeonTarget {
            project: project.map(Into::into),
            branch: crate::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        };
        assert!(
            f.runner
                .start(&f.dev, false, Some(&main(None)))
                .await
                .is_err()
        );
        let started = f
            .runner
            .start(&f.dev, false, Some(&main(Some("p"))))
            .await
            .unwrap();
        assert_eq!(started.branch.unwrap().name, "main");
        let roots = f.runner.function_roots(&started.id).await.unwrap();
        assert!(
            roots.iter().any(|r| r.module_id == "unity-catalog"),
            "{roots:?}"
        );
    }

    #[tokio::test]
    async fn a_branch_without_the_functions_is_refused() {
        let (f, _) = neon_fixture();
        f.state
            .set_selection(
                &f.dev,
                on_neon(&["unity-catalog-rs"], &["unity-catalog-rs"]),
            )
            .unwrap();
        f.state.commit(&f.dev).unwrap();
        let choice = NeonTarget {
            project: None,
            branch: crate::neon::BranchChoice::Existing {
                branch: "nope".into(),
            },
        };
        assert!(matches!(
            f.runner.start(&f.dev, false, Some(&choice)).await,
            Err(RunError::Neon { .. })
        ));
        assert!(f.engine.calls().is_empty());
    }

    /// The environment's draft with one egress route to `upstream`, its credential from
    /// `secret`, consumed by Unity Catalog.
    fn route_to(f: &Fixture, upstream: &str, secret: &str) {
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let consumer = selection.0["modules"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|m| m.as_str().filter(|m| m.starts_with("unity-catalog")))
            .unwrap()
            .to_owned();
        selection.0["egress"] = serde_json::json!({ "routes": [{
            "name": "tickets",
            "upstream": upstream,
            "path": "/",
            "consumers": [consumer],
            "credential": { "kind": "bearer", "secret": secret },
        }]});
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
    }

    #[tokio::test]
    async fn start_refuses_a_route_carrying_the_apps_token() {
        let f = fixture();
        route_to(&f, "https://tickets.example", "FACTORY_MCP_APP_TOKENS");
        let refused = f.runner.start(&f.dev, false, None).await.unwrap_err();
        assert!(
            matches!(&refused, RunError::Other { message } if message.contains("approve its own plan")),
            "{refused:?}"
        );
        assert!(f.engine.calls().is_empty(), "nothing ran");
    }

    /// A route's key reaches the launch environment, which only `secret-server`
    /// references, and no file of the instance's directory.
    #[tokio::test]
    async fn a_route_key_stays_out_of_the_instance_directory() {
        let (f, keychain) = keychain_fixture();
        route_to(&f, "https://tickets.example", "TICKETS_API_KEY");
        let key =
            "olk_0123456789abcdef_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        f.state
            .store_route_key(&f.dev, "TICKETS_API_KEY", key, keychain.0.as_ref())
            .unwrap();
        f.runner.start(&f.dev, false, None).await.unwrap();
        let (dir, launch) = last_up(&f.engine);
        assert_eq!(launch.get("TICKETS_API_KEY").map(String::as_str), Some(key));
        let mut files = vec![dir.clone()];
        let mut seen = 0;
        while let Some(path) = files.pop() {
            if path.is_dir() {
                files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
                continue;
            }
            seen += 1;
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            assert!(!text.contains(key), "{} holds the key", path.display());
            if text.contains("TICKETS_API_KEY") {
                // Only the egress gateway's module (the secret server's config and
                // service) names it.
                assert!(
                    path.components().any(|c| c.as_os_str() == "egress-gateway"),
                    "{} names the key's variable",
                    path.display()
                );
            }
        }
        assert!(seen > 0, "the instance was rendered");
    }

    #[tokio::test]
    async fn each_container_names_the_module_it_belongs_to() {
        let f = fixture();
        f.state.commit(&f.dev).unwrap();
        // Compose names a service after its spec, not its module: Unity Catalog's is
        // `unitycatalog`.
        f.engine.script(
            "local_dev_r1",
            [
                ("unitycatalog", Health::Healthy),
                ("not-in-the-plan", Health::Healthy),
            ],
        );
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        let modules: Vec<(&str, Option<&str>)> = started
            .services
            .iter()
            .map(|s| (s.service.as_str(), s.module.as_deref()))
            .collect();
        assert_eq!(
            modules,
            [
                ("unitycatalog", Some("unity-catalog")),
                ("not-in-the-plan", None)
            ]
        );
    }

    #[tokio::test]
    async fn a_running_instance_binds_each_service_at_its_own_root_on_the_gateway() {
        let f = fixture();
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        if !modules.iter().any(|m| m == "headwaters") {
            modules.push("headwaters".into());
        }
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        let bindings = f.runner.bindings(&started.id).unwrap();
        let uc = bindings
            .iter()
            .find(|b| b.module_id == "unity-catalog")
            .unwrap_or_else(|| panic!("unity-catalog in {bindings:?}"));
        assert_eq!(
            uc.url, "http://localhost:9080/",
            "the gateway root, no prefix"
        );
        // headwaters serves itself under /lineage behind the gateway: that's its root.
        let headwaters = bindings
            .iter()
            .find(|b| b.module_id == "headwaters")
            .unwrap_or_else(|| panic!("headwaters in {bindings:?}"));
        assert_eq!(headwaters.url, "http://localhost:9080/lineage/");
        // RustFS has its own (S3) listener.
        let rustfs = bindings.iter().find(|b| b.module_id == "rustfs");
        assert!(
            rustfs.is_some_and(|b| b.url.starts_with("http://localhost:") && b.url != uc.url),
            "{bindings:?}"
        );
    }

    /// The Agent app's two services: Omnigent under its base path, and `uc-mcp`, which
    /// has none, at the gateway root, where the UI's `/uc-mcp/mcp` lands on the endpoint.
    #[tokio::test]
    async fn the_agent_services_are_bound_where_the_agent_app_reaches_them() {
        let (f, _keychain) = keychain_fixture();
        run_unity_catalog(&f, "unity-catalog-rs");
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        for module in ["mlflow", "omnigent", "uc-mcp"] {
            if !modules.iter().any(|m| m == module) {
                modules.push(module.into());
            }
        }
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        let bindings = f.runner.bindings(&started.id).unwrap();
        let at = |key: &str| {
            bindings
                .iter()
                .find(|b| b.module_id == key)
                .map(|b| b.url.clone())
                .unwrap_or_else(|| panic!("{key} not bound: {bindings:?}"))
        };
        assert_eq!(at("omnigent"), "http://localhost:9080/omnigent/");
        let uc_mcp = reqwest::Url::parse(&at("uc-mcp")).unwrap();
        assert_eq!(uc_mcp.as_str(), "http://localhost:9080/");
        assert_eq!(
            crate::services::join_under(&uc_mcp, "/uc-mcp/mcp")
                .unwrap()
                .as_str(),
            "http://localhost:9080/uc-mcp/mcp"
        );

        // Omnigent runs single-user, where it trusts only a loopback `Origin` for uploads
        // (a prompt) and WebSockets unless told otherwise: its UI's origin, on the host
        // label, must be on the allowlist the stack gives it (`*.localhost` on the port).
        let ui = f
            .runner
            .service_uis(&started.id)
            .unwrap()
            .into_iter()
            .find(|ui| ui.module_id == "omnigent")
            .expect("an Omnigent UI");
        let ui = reqwest::Url::parse(&ui.url).unwrap();
        assert!(ui.host_str().unwrap().ends_with(".localhost"), "{ui}");
        let Some(FakeCall::Up { dir, .. }) = f.engine.calls().into_iter().next() else {
            panic!("no up");
        };
        let fragment = std::fs::read_to_string(dir.join("modules/omnigent/compose.yaml")).unwrap();
        let allowed = fragment
            .lines()
            .find_map(|l| l.trim().strip_prefix("OMNIGENT_WS_ALLOWED_ORIGINS:"))
            .unwrap_or_else(|| panic!("no origin allowlist: {fragment}"))
            .trim()
            .trim_matches('"');
        let port = ui.port_or_known_default().unwrap();
        assert_eq!(allowed, format!("http://*.localhost:{port}"), "{fragment}");
    }

    #[tokio::test]
    async fn service_uis_open_on_the_instance_s_own_host_name() {
        let (f, _keychain) = keychain_fixture();
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        for m in ["mlflow", "jaeger"] {
            if !modules.iter().any(|x| x == m) {
                modules.push(m.into());
            }
        }
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        let uis = f.runner.service_uis(&started.id).unwrap();
        let mlflow = uis
            .iter()
            .find(|u| u.module_id == "mlflow")
            .unwrap_or_else(|| panic!("mlflow in {uis:?}"));
        assert_eq!(mlflow.name, "MLflow");
        assert_eq!(mlflow.url, "http://local-dev-r1.localhost:9080/mlflow/");
        let jaeger = uis.iter().find(|u| u.module_id == "jaeger");
        assert!(
            jaeger.is_some_and(|j| j.url.starts_with("http://local-dev-r1.localhost:")),
            "{uis:?}"
        );
        assert!(
            uis.iter().all(|u| u.module_id != "unity-catalog"),
            "the data UIs run in the shell"
        );
    }

    /// Neon (project `p`, branch `main` with its AI Gateway on) and a keychain in memory
    /// that both the bindings write and the runtime reads.
    fn gateway_fixture() -> (Fixture, Arc<olai_stack_runtime::neon::FakeNeon>, Keychain) {
        let f = fixture();
        let fake = Arc::new(olai_stack_runtime::neon::FakeNeon::new("p"));
        fake.set_ai_gateway("main", true);
        let keychain = Keychain::default();
        let providers = SecretProviders::new().with(keychain.clone());
        let neon = Arc::new(NeonEnvironments::new(
            f.state.store(),
            fake.clone(),
            keychain.0.clone(),
            crate::neon::ProjectDefaults {
                env_var: None,
                fallback: Some("p".into()),
            },
        ));
        let runner = Runner::with_engine(f.state.store(), f.engine.clone(), f.state.home())
            .with_secrets(keychain.0.clone(), providers.clone())
            .with_neon(neon);
        (Fixture { runner, ..f }, fake, keychain)
    }

    /// The baseline plus `extra`, MLflow's models from the Neon AI Gateway, committed.
    fn commit_on_the_gateway(f: &Fixture, extra: &[&str]) {
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        modules.push("mlflow".into());
        if extra.contains(&"neon-storage") {
            // One object store per environment.
            modules.retain(|m| m != "rustfs");
        }
        for m in extra {
            modules.push((*m).into());
        }
        selection.0["knob_overrides"]["mlflow"]["upstream"] = "neon".into();
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
    }

    fn main_branch() -> NeonTarget {
        NeonTarget {
            project: None,
            branch: crate::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        }
    }

    #[tokio::test]
    async fn the_gateway_is_bound_with_the_branch_and_reaches_only_the_launch() {
        let (f, fake, keychain) = gateway_fixture();
        commit_on_the_gateway(&f, &[]);
        // The gateway's token comes from a branch: no Start without one.
        assert!(f.runner.neon_needs(&f.dev).unwrap().needed);
        assert!(matches!(
            f.runner.start(&f.dev, false, None).await,
            Err(RunError::NeedsBranch { .. })
        ));
        let started = f
            .runner
            .start(&f.dev, false, Some(&main_branch()))
            .await
            .unwrap();
        let instance = f
            .state
            .store()
            .instance(&InstanceId(started.id.clone()))
            .unwrap();
        let binding = binding_of(&instance).unwrap();
        let credential = binding
            .ai_gateway_credential
            .clone()
            .expect("a gateway credential");
        assert_eq!(
            fake.credentials("main"),
            std::slice::from_ref(&credential.token_id)
        );
        let token = keychain
            .0
            .values
            .lock()
            .unwrap()
            .get(&credential.secret.key)
            .cloned();
        let token = token.expect("the token in the keychain");
        assert!(token.starts_with("nt_fake_"), "{token}");
        // The launch gets the branch's gateway…
        let (dir, env) = last_up(&f.engine);
        assert_eq!(env.get("NEON_AI_GATEWAY_TOKEN"), Some(&token));
        assert!(
            env.get("NEON_AI_GATEWAY_BASE_URL")
                .is_some_and(|u| u.ends_with(".aws.neon.tech")),
            "{env:?}"
        );
        // …and neither SQLite nor the instance directory holds the token.
        let db = std::fs::read(f.state.home().join(olai_stack_state::DB_FILE)).unwrap();
        assert!(!String::from_utf8_lossy(&db).contains(&token));
        for entry in walk(&dir) {
            let text = std::fs::read(&entry).unwrap_or_default();
            assert!(
                !String::from_utf8_lossy(&text).contains(&token),
                "{} holds the token",
                entry.display()
            );
        }
        // Unbinding revokes it and forgets the token.
        f.runner.stop(&f.dev).await.unwrap();
        f.runner.unbind(&started.id).await.unwrap();
        assert!(fake.credentials("main").is_empty());
        assert!(
            keychain
                .0
                .values
                .lock()
                .unwrap()
                .get(&credential.secret.key)
                .is_none()
        );
    }

    #[tokio::test]
    async fn an_instance_bound_before_the_gateway_gets_its_credential_at_start() {
        let (f, fake, _keychain) = gateway_fixture();
        commit_on_the_gateway(&f, &[]);
        let started = f
            .runner
            .start(&f.dev, false, Some(&main_branch()))
            .await
            .unwrap();
        // As if it were bound by a desktop (or trestle) that didn't know the gateway.
        let store = f.state.store();
        let id = InstanceId(started.id.clone());
        let mut binding = binding_of(&store.instance(&id).unwrap()).unwrap();
        let old = binding.ai_gateway_credential.take().unwrap();
        olai_stack_runtime::neon::NeonControl::revoke_credential(
            fake.as_ref(),
            "p",
            &binding.branch,
            &old.token_id,
        )
        .await
        .unwrap();
        let config = serde_json::to_value(&binding).unwrap();
        store
            .set_sources(
                &id,
                &[
                    olai_stack_state::SourceBinding::new(olai_stack_runtime::neon::NEON_SOURCE)
                        .with_config(config),
                ],
            )
            .unwrap();
        f.runner.stop(&f.dev).await.unwrap();
        // Started again, with no target and with one.
        for target in [None, Some(main_branch())] {
            f.runner
                .start(&f.dev, false, target.as_ref())
                .await
                .unwrap();
            let binding = binding_of(&store.instance(&id).unwrap()).unwrap();
            let credential = binding.ai_gateway_credential.unwrap();
            assert_eq!(fake.credentials("main"), [credential.token_id]);
            f.runner.stop(&f.dev).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_branch_without_the_gateway_leaves_no_credential_behind() {
        let (f, fake, keychain) = gateway_fixture();
        fake.set_ai_gateway("main", false);
        commit_on_the_gateway(&f, &["neon-storage"]);
        let err = f
            .runner
            .start(&f.dev, false, Some(&main_branch()))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no AI Gateway"), "{err}");
        // The storage credential minted first is revoked again, its secret forgotten.
        use olai_stack_runtime::neon::NeonCall;
        let calls = fake.calls();
        assert!(
            calls
                .iter()
                .any(|c| matches!(c, NeonCall::CreateCredential(..)))
                && calls
                    .iter()
                    .any(|c| matches!(c, NeonCall::RevokeCredential(..))),
            "{calls:?}"
        );
        assert!(fake.credentials("main").is_empty());
        assert!(
            keychain
                .0
                .values
                .lock()
                .unwrap()
                .keys()
                .all(|k| !k.starts_with("neon/")),
            "{:?}",
            keychain.0.values.lock().unwrap().keys().collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn an_agent_connects_to_the_instance_s_mlflow_gateway() {
        let (f, _fake, _keychain) = gateway_fixture();
        commit_on_the_gateway(&f, &[]);
        let started = f
            .runner
            .start(&f.dev, false, Some(&main_branch()))
            .await
            .unwrap();
        let connect = f
            .runner
            .connect_agent(&started.id)
            .unwrap()
            .expect("MLflow runs");
        assert_eq!(connect.gateway_url, "http://localhost:9080/ai-gateway");
        assert_eq!(connect.upstream, "neon");
        assert_eq!(connect.branch.as_deref(), Some("main"));
        assert_eq!(connect.profile, None);
        assert_eq!(connect.models, crate::models::NEON_SEEDED_MODELS);

        // A Databricks profile's endpoints drop the serving endpoints' prefix.
        let (f, _keychain) = keychain_fixture();
        let mut selection = f.state.workspace(&f.workspace).unwrap().environments[0]
            .selection
            .clone();
        selection.0["modules"]
            .as_array_mut()
            .unwrap()
            .push("mlflow".into());
        f.state.set_selection(&f.dev, selection).unwrap();
        f.state.commit(&f.dev).unwrap();
        f.state
            .set_models(
                &f.dev,
                &crate::models::ModelsChoice::DatabricksProfile {
                    profile: "work".into(),
                    host: "https://dbc-1.cloud.databricks.com".into(),
                },
                false,
            )
            .unwrap();
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        let connect = f.runner.connect_agent(&started.id).unwrap().unwrap();
        assert_eq!(connect.upstream, "databricks");
        assert_eq!(connect.profile.as_deref(), Some("work"));
        assert_eq!(
            connect.models,
            ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );

        // Without MLflow there is no gateway to connect to.
        let f = fixture();
        f.state.commit(&f.dev).unwrap();
        let started = f.runner.start(&f.dev, false, None).await.unwrap();
        assert_eq!(f.runner.connect_agent(&started.id).unwrap(), None);
    }

    /// The view and the launch go through one resolver (`Instances::effective_env`): what
    /// the view shows is what the instance launched with, layer by layer, and the editors'
    /// secrets reach the launch and no file.
    #[tokio::test]
    async fn the_view_shows_what_the_launch_gets_and_no_editor_secret_reaches_a_file() {
        use crate::vars::{VarInput, VarTarget};
        let (f, _fake, keychain) = gateway_fixture();
        let sink: &dyn SecretSink = keychain.0.as_ref();
        let set = |target: VarTarget, key: &str, input: VarInput| {
            f.state.set_var(target, key, input, Some(sink)).unwrap();
        };
        let ws = || VarTarget::Workspace {
            workspace: f.workspace.clone(),
        };
        let env = || VarTarget::Environment {
            environment: f.dev.clone(),
        };
        let draft = || VarTarget::Draft {
            environment: f.dev.clone(),
        };
        let local = || VarTarget::Local {
            environment: f.dev.clone(),
        };
        let secrets = [
            ("WS_SECRET", "ws-s3cret-value-1"),
            ("ENV_SECRET", "env-s3cret-value-2"),
            ("DRAFT_SECRET", "draft-s3cret-value-3"),
            ("LOCAL_SECRET", "local-s3cret-value-4"),
            ("INSTANCE_SECRET", "instance-s3cret-value-5"),
        ];
        let secret = |i: usize| VarInput::Secret(secrets[i].1.into());
        set(ws(), secrets[0].0, secret(0));
        set(env(), secrets[1].0, secret(1));
        set(draft(), secrets[2].0, secret(2));
        set(local(), secrets[3].0, secret(3));
        for (target, value) in [(ws(), "ws"), (env(), "env"), (local(), "local")] {
            set(target, "SHARED", VarInput::Literal(value.into()));
        }
        set(local(), "LOCAL_ONLY", VarInput::Literal("one".into()));
        // The draft's vars go into revision 1.
        commit_on_the_gateway(&f, &[]);
        let started = f
            .runner
            .start(&f.dev, false, Some(&main_branch()))
            .await
            .unwrap();
        let instance = || VarTarget::Instance {
            instance: started.id.clone(),
        };
        set(instance(), secrets[4].0, secret(4));
        set(instance(), "SHARED", VarInput::Literal("instance".into()));
        f.runner.stop(&f.dev).await.unwrap();
        f.runner.start(&f.dev, false, None).await.unwrap();

        let view = f.runner.effective_env(&started.id).await.unwrap();
        let (dir, launch) = last_up(&f.engine);
        assert_eq!(view.instance, started.id);
        for e in &view.entries {
            let launched = launch
                .get(&e.key)
                .unwrap_or_else(|| panic!("{} is in the view, not the launch", e.key));
            if e.secret {
                assert_eq!(e.value, olai_stack_runtime::MASK, "{}", e.key);
            } else {
                assert_eq!(&e.value, launched, "{}", e.key);
            }
        }
        let entry = |key: &str| {
            view.entries
                .iter()
                .find(|e| e.key == key)
                .unwrap_or_else(|| panic!("{key} not in the view"))
        };
        // Each editor secret reached the launch with its value, shown by reference.
        for (key, value) in secrets {
            assert_eq!(launch.get(key).map(String::as_str), Some(value), "{key}");
            let e = entry(key);
            assert!(e.secret);
            assert!(
                e.reference
                    .as_deref()
                    .is_some_and(|r| r.starts_with("keychain:")),
                "{e:?}"
            );
        }
        assert_eq!(entry("DRAFT_SECRET").layer.name, "revision vars");
        assert_eq!(entry("LOCAL_SECRET").layer.name, "local vars");
        // The instance's override wins, and the view says what it shadows.
        let shared = entry("SHARED");
        assert_eq!(shared.value, "instance");
        assert_eq!(shared.layer.name, "instance overrides");
        let shadowed: Vec<&str> = shared.shadowed.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(
            shadowed,
            ["workspace vars", "environment vars", "local vars"]
        );
        // The branch's keys come from the branch.
        for key in ["DATABASE_URL", "PGHOST", "NEON_AI_GATEWAY_TOKEN"] {
            let e = entry(key);
            assert_eq!(e.layer.name, "source:neon", "{key}");
            assert_eq!(e.layer.label, "Neon branch main", "{key}");
        }
        assert!(
            view.dotenv.contains("# Neon branch main\nPGHOST="),
            "{}",
            view.dotenv
        );
        // No secret value is in a file: not SQLite (with its journal), not the tree.
        let mut files = state_files(&f);
        files.extend(walk(&dir));
        for file in files {
            let bytes = std::fs::read(&file).unwrap_or_default();
            for (key, value) in secrets {
                assert!(
                    !bytes.windows(value.len()).any(|w| w == value.as_bytes()),
                    "{key}'s value is in {}",
                    file.display()
                );
            }
        }
        for (_, value) in secrets {
            assert!(!view.dotenv.contains(value));
            assert!(!format!("{view:?}").contains(value));
        }
        // An edit reaches both at the next start.
        set(local(), "LOCAL_ONLY", VarInput::Literal("two".into()));
        f.runner.stop(&f.dev).await.unwrap();
        f.runner.start(&f.dev, false, None).await.unwrap();
        let view = f.runner.effective_env(&started.id).await.unwrap();
        let launched = last_up(&f.engine).1;
        let value = view.entries.iter().find(|e| e.key == "LOCAL_ONLY").unwrap();
        assert_eq!(value.value, "two");
        assert_eq!(launched.get("LOCAL_ONLY").map(String::as_str), Some("two"));
    }

    /// The app's view of an instance the CLI made, printed as `{key: {value, secret, layer,
    /// shadowed}}` for the parity check with `trestle env show --effective --json`
    /// (docs/desktop.md, "Effective environment" has the steps). `TRESTLE_PARITY_OVERRIDE`
    /// (`KEY=VALUE`) sets an instance override first.
    #[tokio::test]
    #[ignore = "by hand: needs TRESTLE_PARITY_HOME, TRESTLE_PARITY_INSTANCE and TRESTLE_FAKE_KEYCHAIN"]
    async fn print_the_effective_view_for_the_cli_parity_check() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is unset"));
        let state = SharedState::open(Some(Path::new(&var("TRESTLE_PARITY_HOME")))).unwrap();
        let secrets: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(var("TRESTLE_FAKE_KEYCHAIN")).unwrap())
                .unwrap();
        let keychain = Keychain::default();
        keychain.0.values.lock().unwrap().extend(secrets);
        let runner = Runner::with_engine(state.store(), FakeEngine::new(), state.home())
            .with_secrets(
                keychain.0.clone(),
                SecretProviders::new().with(keychain.clone()),
            );
        let instance = var("TRESTLE_PARITY_INSTANCE");
        // The CLI sets no override: `KEY=VALUE` here sets one, as the editor would.
        if let Ok(over) = std::env::var("TRESTLE_PARITY_OVERRIDE") {
            let (key, value) = over.split_once('=').expect("KEY=VALUE");
            let target = crate::vars::VarTarget::Instance {
                instance: instance.clone(),
            };
            let input = crate::vars::VarInput::Literal(value.into());
            state.set_var(target, key, input, None).unwrap();
        }
        let view = runner.effective_env(&instance).await.unwrap();
        let out: BTreeMap<&str, serde_json::Value> = view
            .entries
            .iter()
            .map(|e| {
                let shadowed: Vec<&str> = e.shadowed.iter().map(|l| l.name.as_str()).collect();
                (
                    e.key.as_str(),
                    serde_json::json!({
                        "value": e.value, "secret": e.secret, "layer": e.layer.name, "shadowed": shadowed,
                    }),
                )
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
    }

    #[test]
    fn dotenv_values_read_as_trestle_renders_them() {
        let text = "# Client environment\nMLFLOW_AI_GATEWAY_URL=http://localhost:9080/ai-gateway\nX=\"y\"\n";
        assert_eq!(
            dotenv_value(text, "MLFLOW_AI_GATEWAY_URL").as_deref(),
            Some("http://localhost:9080/ai-gateway")
        );
        assert_eq!(dotenv_value(text, "X").as_deref(), Some("y"));
        assert_eq!(dotenv_value(text, "MLFLOW"), None);
    }

    /// Every file under `dir`.
    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    #[test]
    fn host_labels_are_dns_labels() {
        assert_eq!(dns_label("local-dev-r1"), "local-dev-r1");
        assert_eq!(dns_label("My_WS-dev-r2"), "my-ws-dev-r2");
        assert_eq!(dns_label("--"), "trestle");
    }
}
