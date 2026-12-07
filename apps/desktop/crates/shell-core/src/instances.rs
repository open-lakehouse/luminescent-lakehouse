//! Running environments, as the app runs them: one olai-stack-host [`Host`], built with the
//! app's seams ([`Runner::builder`]). The app and the `trestle` CLI share the store, its
//! instances and their slots, so either stops what the other started, and both mint the same
//! secrets and make keyrings by the same rule.
//!
//! The commands call the host's operations directly ([`Runner::host`]). The runner adds only
//! the app's own parts, through the host's seams:
//!
//! - the work graph's route check before a start
//!   ([`crate::workgraph_agents::check_routes`], the host's `StartCheck`);
//! - which service UIs open in a window of their own ([`WINDOWED_UIS`], the host's
//!   `ServiceUiFilter`), and their names ([`Runner::windowed_uis`]);
//! - the release this app ships with and the Neon project it defaults to ([`crate::release`]).

use std::path::Path;
use std::sync::Arc;

use olai_stack_host::{Host, HostBuilder, Result};
use olai_stack_runtime::neon::NeonCli;
use olai_stack_runtime::{
    ComposeEngine, DockerCli, EnvProvider, KeychainProvider, SecretProviders,
};
use olai_stack_state::Store;
use serde::Serialize;

pub use olai_stack_host::run::{KEYCHAIN_SERVICE, START_TIMEOUT};

/// The service UIs that open in a window of their own (they keep a cookie session,
/// which an iframe under the app's origin can't), by service key, with their names.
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

/// The app's host (see the [module docs](self)).
#[derive(Clone)]
pub struct Runner {
    host: Host,
}

impl Runner {
    /// A host over `store` and `engine` with the app's seams: the route check, the windowed
    /// UIs, its releases and the start timeout. The caller adds the machine's parts (secrets,
    /// Neon) and builds it.
    pub fn builder(store: impl Into<Arc<Store>>, engine: Arc<dyn ComposeEngine>) -> HostBuilder {
        Host::builder(store, engine)
            .start_check(Arc::new(|revision| {
                crate::workgraph_agents::check_routes(&revision.manifest().selection)
            }))
            .service_uis(Arc::new(|key| WINDOWED_UIS.iter().any(|(k, _)| *k == key)))
            .releases(crate::release::releases())
            .start_timeout(START_TIMEOUT)
    }

    /// The app's host on this machine: the store the `trestle` CLI uses (`$TRESTLE_HOME`, else
    /// the platform data dir), or the one under `home` (a separate demo home); the `docker` on
    /// `PATH`; secrets from the process environment and the keychain, where Start mints them
    /// and the variable editors keep them, as the CLI does; and Neon branches through the Neon
    /// CLI when it is installed, a workspace without a project taking the app's default.
    pub fn open(home: Option<&Path>) -> Result<Runner> {
        let store = olai_stack_host::state::open_store(home)?;
        let providers = SecretProviders::new()
            .with(EnvProvider)
            .with(KeychainProvider::new(KEYCHAIN_SERVICE));
        let mut builder = Self::builder(store, Arc::new(DockerCli::new()))
            .secrets(Arc::new(KeychainProvider::new(KEYCHAIN_SERVICE)), providers);
        match NeonCli::new() {
            Ok(cli) => builder = builder.neon(Arc::new(cli), crate::release::project_defaults()),
            Err(e) => tracing::info!("no Neon binding: {e}"),
        }
        Ok(Runner::new(builder.build()))
    }

    /// The runner over `host`, built with [`builder`](Self::builder) (tests, a fake engine).
    pub fn new(host: Host) -> Self {
        Runner { host }
    }

    /// The host: what the commands call.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The instance's service UIs that open in their own window ([`WINDOWED_UIS`], in that
    /// order), with their names, at their gateway roots on the instance's own host name
    /// ([`Host::service_uis`]).
    pub fn windowed_uis(&self, instance_id: &str) -> Result<Vec<ServiceUi>> {
        let uis = self.host.service_uis(instance_id)?;
        Ok(WINDOWED_UIS
            .iter()
            .filter_map(|(key, name)| {
                let ui = uis.iter().find(|ui| ui.key == *key)?;
                Some(ServiceUi {
                    module_id: (*key).to_owned(),
                    name: (*name).to_owned(),
                    url: ui.url.clone(),
                })
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::workgraph_agents::WorkgraphState;
    use olai_stack_host::databricks;
    use olai_stack_host::neon::{NeonTarget, binding_of};
    use olai_stack_host::run::{InstanceStatus, StartOptions};
    use olai_stack_host::{Error as RunError, Json};
    use olai_stack_runtime::{FakeCall, FakeEngine, Health};
    use olai_stack_topology::Vantage;
    use olai_stack_topology::manifest::EnvManifest;

    use super::*;
    use olai_stack_state::InstanceId;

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
        /// The runner's host (the same one, cloned).
        state: Host,
        engine: FakeEngine,
        runner: Runner,
        dev: String,
        workspace: String,
    }

    impl Fixture {
        /// Start the environment's head as the app's Start does.
        async fn start(
            &self,
            env: &str,
            one_at_a_time: bool,
            target: Option<&NeonTarget>,
        ) -> olai_stack_host::Result<InstanceStatus> {
            let opts = StartOptions {
                one_at_a_time,
                bind: target.cloned(),
                ..StartOptions::default()
            };
            Ok(self.runner.host().start(env, opts).await?.status)
        }
    }

    /// Workspace `local` with environment `dev` on the app's host over a fake engine, built
    /// with `extra` (a keychain, Neon).
    fn fixture_with(extra: impl FnOnce(HostBuilder) -> HostBuilder) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let engine = FakeEngine::new();
        let builder = crate::test_support::builder_on(dir.path(), engine.clone());
        let runner = Runner::new(extra(builder).build());
        let state = runner.host().clone();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let dev = state
            .workspace_snapshot(&ws.id)
            .unwrap()
            .environments
            .remove(0)
            .id;
        Fixture {
            _dir: dir,
            state,
            engine,
            runner,
            dev,
            workspace: ws.id,
        }
    }

    fn fixture() -> Fixture {
        fixture_with(|b| b)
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
        let keychain = Keychain::default();
        let k = keychain.clone();
        let f =
            fixture_with(move |b| b.secrets(k.0.clone(), SecretProviders::new().with(k.clone())));
        (f, keychain)
    }

    /// Replace the environment's Unity Catalog with `implementation`, in a container.
    async fn run_unity_catalog(f: &Fixture, implementation: &str) {
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        modules.retain(|m| !m.as_str().is_some_and(|m| m.starts_with("unity-catalog")));
        modules.push(implementation.into());
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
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
        let fake = Arc::new(olai_stack_runtime::neon::FakeNeon::new("p"));
        fake.deploy_function("main", "unitycatalog");
        fake.deploy_function("main", "headwaters");
        fake.deploy_function("main", "authz");
        let defaults = olai_stack_host::neon::ProjectDefaults {
            env_var: None,
            fallback: Some(
                env_project
                    .unwrap_or(crate::release::DEFAULT_PROJECT)
                    .to_owned(),
            ),
        };
        let control = fake.clone();
        let f = fixture_with(move |b| {
            let sink = Arc::new(olai_stack_host::testing::MemorySecrets::default());
            b.secrets(
                sink.clone(),
                SecretProviders::new().with(olai_stack_host::testing::MemoryProvider(sink)),
            )
            .neon(control, defaults)
        });
        (f, fake)
    }

    /// `modules`, each of `functions` hosted as a Neon Function. With a Unity Catalog
    /// function comes olai-pdp's (`authz`), which the release's `unitycatalog` requires.
    fn on_neon(modules: &[&str], functions: &[&str]) -> Json {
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
        f.state.commit(&f.dev, None).await.unwrap();
        let needs = f.runner.host().neon_needs(&f.dev).unwrap();
        assert_eq!(needs.functions, ["olai-pdp", "unity-catalog"]);
        let started = f
            .start(
                &f.dev,
                false,
                Some(&NeonTarget {
                    project: None,
                    branch: olai_stack_host::neon::BranchChoice::Existing {
                        branch: "main".into(),
                    },
                }),
            )
            .await
            .unwrap();
        let roots = f.runner.host().function_roots(&started.id).await.unwrap();
        assert_eq!(roots.len(), 2, "{roots:?}");
        assert_eq!(roots[1].key, "unity-catalog");
    }

    #[tokio::test]
    async fn either_unity_catalog_is_bound_as_unity_catalog() {
        for implementation in ["unity-catalog-oss", "unity-catalog-rs"] {
            let (f, _keychain) = keychain_fixture();
            run_unity_catalog(&f, implementation).await;
            f.state.commit(&f.dev, None).await.unwrap();
            f.engine
                .script("local_dev_r1", [("unitycatalog", Health::Healthy)]);
            let started = f.start(&f.dev, false, None).await.unwrap();
            assert_eq!(
                started.services[0].module.as_deref(),
                Some("unity-catalog"),
                "{implementation}"
            );
            let bindings = f
                .runner
                .host()
                .service_roots(&started.id, &Vantage::Host)
                .unwrap();
            assert!(
                bindings.iter().any(|b| b.key == "unity-catalog"),
                "{implementation}: {bindings:?}"
            );
            assert!(
                bindings.iter().all(|b| b.key != implementation),
                "{implementation}: {bindings:?}"
            );
        }
    }

    // A function-hosted unity-catalog-rs needs none either: the Neon tests start one
    // on a runner without a keychain.

    /// Every file under the state directory (the database, the instances' trees).
    fn state_files(f: &Fixture) -> Vec<std::path::PathBuf> {
        let mut files = Vec::new();
        let mut dirs = vec![crate::test_support::home(&f.state)];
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
        crate::test_support::set_selection(
            &f.state,
            &f.dev,
            on_neon(
                &["unity-catalog-rs", "headwaters"],
                &["unity-catalog-rs", "headwaters"],
            ),
        )
        .await;
        f.state.commit(&f.dev, None).await.unwrap();
        let choice = NeonTarget {
            project: None,
            branch: olai_stack_host::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        };
        let started = f.start(&f.dev, false, Some(&choice)).await.unwrap();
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
        let roots = f.runner.host().function_roots(&started.id).await.unwrap();
        assert_eq!(
            roots,
            [
                olai_stack_host::services::ServiceRoot {
                    key: "headwaters".into(),
                    url: "https://br-main-headwaters.compute.fake.neon.tech/".into()
                },
                olai_stack_host::services::ServiceRoot {
                    key: "olai-pdp".into(),
                    url: "https://br-main-authz.compute.fake.neon.tech/".into()
                },
                olai_stack_host::services::ServiceRoot {
                    key: "unity-catalog".into(),
                    url: "https://br-main-unitycatalog.compute.fake.neon.tech/".into()
                },
            ]
        );
        // The gateway fronts them too: each has its root there, headwaters under the base
        // path its container serves at (the gateway cuts it on the way to the function).
        let gateway = f
            .runner
            .host()
            .service_roots(&started.id, &Vantage::Host)
            .unwrap();
        let at = |key: &str| {
            gateway
                .iter()
                .find(|r| r.key == key)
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
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        let again = f.start(&f.dev, false, None).await.unwrap();
        assert_eq!(again.id, started.id);
        assert_eq!(again.branch.map(|b| b.name).as_deref(), Some("main"));
        // Unbinding a stopped instance drops it.
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        f.runner.host().unbind(&started.id).await.unwrap();
        assert!(matches!(
            f.start(&f.dev, false, None).await,
            Err(RunError::NeedsBranch { .. })
        ));
    }

    #[tokio::test]
    async fn an_environment_s_own_project_wins_over_the_workspace_s() {
        // The workspaces default to `DEFAULT_PROJECT`, which FakeNeon doesn't know.
        let (f, _) = neon_fixture_with(None);
        crate::test_support::set_selection(
            &f.state,
            &f.dev,
            on_neon(&["unity-catalog-rs"], &["unity-catalog-rs"]),
        )
        .await;
        f.state.commit(&f.dev, None).await.unwrap();
        let main = |project: Option<&str>| NeonTarget {
            project: project.map(Into::into),
            branch: olai_stack_host::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        };
        assert!(f.start(&f.dev, false, Some(&main(None))).await.is_err());
        let started = f
            .start(&f.dev, false, Some(&main(Some("p"))))
            .await
            .unwrap();
        assert_eq!(started.branch.unwrap().name, "main");
        let roots = f.runner.host().function_roots(&started.id).await.unwrap();
        assert!(roots.iter().any(|r| r.key == "unity-catalog"), "{roots:?}");
    }

    #[tokio::test]
    async fn a_branch_without_the_functions_is_refused() {
        let (f, _) = neon_fixture();
        crate::test_support::set_selection(
            &f.state,
            &f.dev,
            on_neon(&["unity-catalog-rs"], &["unity-catalog-rs"]),
        )
        .await;
        f.state.commit(&f.dev, None).await.unwrap();
        let choice = NeonTarget {
            project: None,
            branch: olai_stack_host::neon::BranchChoice::Existing {
                branch: "nope".into(),
            },
        };
        assert!(matches!(
            f.start(&f.dev, false, Some(&choice)).await,
            Err(RunError::Neon { .. })
        ));
        assert!(f.engine.calls().is_empty());
    }

    /// The environment's draft with one egress route to `upstream`, its credential from
    /// `secret`, consumed by Unity Catalog.
    async fn route_to(f: &Fixture, upstream: &str, secret: &str) {
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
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
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
    }

    #[tokio::test]
    async fn start_refuses_a_route_carrying_the_apps_token() {
        let f = fixture();
        route_to(&f, "https://tickets.example", "FACTORY_MCP_APP_TOKENS").await;
        let refused = f.start(&f.dev, false, None).await.unwrap_err();
        assert!(
            matches!(&refused, RunError::Invalid { message } if message.contains("approve its own plan")),
            "{refused:?}"
        );
        assert!(f.engine.calls().is_empty(), "nothing ran");
    }

    /// A route's key reaches the launch environment, which only `secret-server`
    /// references, and no file of the instance's directory.
    #[tokio::test]
    async fn a_route_key_stays_out_of_the_instance_directory() {
        let (f, keychain) = keychain_fixture();
        route_to(&f, "https://tickets.example", "TICKETS_API_KEY").await;
        let key =
            "olk_0123456789abcdef_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        f.state
            .store_route_key(&f.dev, "TICKETS_API_KEY", key)
            .unwrap();
        // In the keychain the editor's host and the runner share.
        assert!(keychain.0.values.lock().unwrap().values().any(|v| v == key));
        f.start(&f.dev, false, None).await.unwrap();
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
        f.state.commit(&f.dev, None).await.unwrap();
        // Compose names a service after its spec, not its module: Unity Catalog's is
        // `unitycatalog`.
        f.engine.script(
            "local_dev_r1",
            [
                ("unitycatalog", Health::Healthy),
                ("not-in-the-plan", Health::Healthy),
            ],
        );
        let started = f.start(&f.dev, false, None).await.unwrap();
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

    /// The smoke test's second revision: headwaters added and started next to #1, on its
    /// own slot, binds its own services there.
    #[tokio::test]
    async fn a_second_revision_binds_its_own_services_on_its_own_slot() {
        let f = fixture();
        f.state.commit(&f.dev, None).await.unwrap();
        let first = f.start(&f.dev, false, None).await.unwrap();
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        if !modules.iter().any(|m| m == "headwaters") {
            modules.push("headwaters".into());
        }
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        let second = f.start(&f.dev, false, None).await.unwrap();
        assert_ne!(first.id, second.id);
        let bindings = f
            .runner
            .host()
            .service_roots(&second.id, &Vantage::Host)
            .unwrap();
        let at = |key: &str| {
            bindings
                .iter()
                .find(|b| b.key == key)
                .map(|b| b.url.clone())
                .unwrap_or_else(|| panic!("no {key} in {bindings:?} (slot {:?})", second.slot))
        };
        assert_eq!(at("unity-catalog"), "http://localhost:10080/");
        assert_eq!(at("headwaters"), "http://localhost:10080/lineage/");
    }

    #[tokio::test]
    async fn a_running_instance_binds_each_service_at_its_own_root_on_the_gateway() {
        let f = fixture();
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        if !modules.iter().any(|m| m == "headwaters") {
            modules.push("headwaters".into());
        }
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        let started = f.start(&f.dev, false, None).await.unwrap();
        let bindings = f
            .runner
            .host()
            .service_roots(&started.id, &Vantage::Host)
            .unwrap();
        let uc = bindings
            .iter()
            .find(|b| b.key == "unity-catalog")
            .unwrap_or_else(|| panic!("unity-catalog in {bindings:?}"));
        assert_eq!(
            uc.url, "http://localhost:9080/",
            "the gateway root, no prefix"
        );
        // headwaters serves itself under /lineage behind the gateway: that's its root.
        let headwaters = bindings
            .iter()
            .find(|b| b.key == "headwaters")
            .unwrap_or_else(|| panic!("headwaters in {bindings:?}"));
        assert_eq!(headwaters.url, "http://localhost:9080/lineage/");
        // RustFS has its own (S3) listener.
        let rustfs = bindings.iter().find(|b| b.key == "rustfs");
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
        run_unity_catalog(&f, "unity-catalog-rs").await;
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        for module in ["mlflow", "omnigent", "uc-mcp"] {
            if !modules.iter().any(|m| m == module) {
                modules.push(module.into());
            }
        }
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        let started = f.start(&f.dev, false, None).await.unwrap();
        let bindings = f
            .runner
            .host()
            .service_roots(&started.id, &Vantage::Host)
            .unwrap();
        let at = |key: &str| {
            bindings
                .iter()
                .find(|b| b.key == key)
                .map(|b| b.url.clone())
                .unwrap_or_else(|| panic!("{key} not bound: {bindings:?}"))
        };
        assert_eq!(at("omnigent"), "http://localhost:9080/omnigent/");
        let uc_mcp = reqwest::Url::parse(&at("uc-mcp")).unwrap();
        assert_eq!(uc_mcp.as_str(), "http://localhost:9080/");
        assert_eq!(
            olai_stack_host::services::join_under(&uc_mcp, "/uc-mcp/mcp")
                .unwrap()
                .as_str(),
            "http://localhost:9080/uc-mcp/mcp"
        );

        // Omnigent runs single-user, where it trusts only a loopback `Origin` for uploads
        // (a prompt) and WebSockets unless told otherwise: its UI's origin, on the host
        // label, must be on the allowlist the stack gives it (`*.localhost` on the port).
        let ui = f
            .runner
            .windowed_uis(&started.id)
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
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        for m in ["mlflow", "jaeger"] {
            if !modules.iter().any(|x| x == m) {
                modules.push(m.into());
            }
        }
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        let started = f.start(&f.dev, false, None).await.unwrap();
        let uis = f.runner.windowed_uis(&started.id).unwrap();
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
        let fake = Arc::new(olai_stack_runtime::neon::FakeNeon::new("p"));
        fake.set_ai_gateway("main", true);
        let keychain = Keychain::default();
        let (k, control) = (keychain.clone(), fake.clone());
        let f = fixture_with(move |b| {
            b.secrets(k.0.clone(), SecretProviders::new().with(k.clone()))
                .neon(
                    control,
                    olai_stack_host::neon::ProjectDefaults {
                        env_var: None,
                        fallback: Some("p".into()),
                    },
                )
        });
        (f, fake, keychain)
    }

    /// The baseline plus `extra`, MLflow's models from the Neon AI Gateway, committed.
    async fn commit_on_the_gateway(f: &Fixture, extra: &[&str]) {
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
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
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
    }

    fn main_branch() -> NeonTarget {
        NeonTarget {
            project: None,
            branch: olai_stack_host::neon::BranchChoice::Existing {
                branch: "main".into(),
            },
        }
    }

    #[tokio::test]
    async fn the_gateway_is_bound_with_the_branch_and_reaches_only_the_launch() {
        let (f, fake, keychain) = gateway_fixture();
        commit_on_the_gateway(&f, &[]).await;
        // The gateway's token comes from a branch: no Start without one.
        assert!(f.runner.host().neon_needs(&f.dev).unwrap().needed);
        assert!(matches!(
            f.start(&f.dev, false, None).await,
            Err(RunError::NeedsBranch { .. })
        ));
        let started = f.start(&f.dev, false, Some(&main_branch())).await.unwrap();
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
        let db = std::fs::read(crate::test_support::home(&f.state).join(olai_stack_state::DB_FILE))
            .unwrap();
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
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        f.runner.host().unbind(&started.id).await.unwrap();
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
        commit_on_the_gateway(&f, &[]).await;
        let started = f.start(&f.dev, false, Some(&main_branch())).await.unwrap();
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
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        // Started again, with no target and with one.
        for target in [None, Some(main_branch())] {
            f.start(&f.dev, false, target.as_ref()).await.unwrap();
            let binding = binding_of(&store.instance(&id).unwrap()).unwrap();
            let credential = binding.ai_gateway_credential.unwrap();
            assert_eq!(fake.credentials("main"), [credential.token_id]);
            f.runner.host().stop_environment(&f.dev).await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_branch_without_the_gateway_leaves_no_credential_behind() {
        let (f, fake, keychain) = gateway_fixture();
        fake.set_ai_gateway("main", false);
        commit_on_the_gateway(&f, &["neon-storage"]).await;
        let err = f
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
        commit_on_the_gateway(&f, &[]).await;
        let started = f.start(&f.dev, false, Some(&main_branch())).await.unwrap();
        let connect = f
            .runner
            .host()
            .connect_agent(&started.id)
            .unwrap()
            .expect("MLflow runs");
        assert_eq!(connect.gateway_url, "http://localhost:9080/ai-gateway");
        assert_eq!(connect.upstream, "neon");
        assert_eq!(connect.branch.as_deref(), Some("main"));
        assert_eq!(connect.profile, None);
        assert_eq!(connect.models, olai_stack_host::models::NEON_SEEDED_MODELS);

        // A Databricks profile's endpoints drop the serving endpoints' prefix.
        let (f, _keychain) = keychain_fixture();
        let mut selection = f
            .state
            .workspace_snapshot(&f.workspace)
            .unwrap()
            .environments[0]
            .selection
            .clone();
        selection.0["modules"]
            .as_array_mut()
            .unwrap()
            .push("mlflow".into());
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        f.state
            .set_models(
                &f.dev,
                &olai_stack_host::models::ModelsChoice::DatabricksProfile {
                    profile: "work".into(),
                    host: "https://dbc-1.cloud.databricks.com".into(),
                },
                None,
            )
            .unwrap();
        let started = f.start(&f.dev, false, None).await.unwrap();
        let connect = f.runner.host().connect_agent(&started.id).unwrap().unwrap();
        assert_eq!(connect.upstream, "databricks");
        assert_eq!(connect.profile.as_deref(), Some("work"));
        assert_eq!(
            connect.models,
            ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
        );

        // Without MLflow there is no gateway to connect to.
        let f = fixture();
        f.state.commit(&f.dev, None).await.unwrap();
        let started = f.start(&f.dev, false, None).await.unwrap();
        assert_eq!(f.runner.host().connect_agent(&started.id).unwrap(), None);
    }

    /// The view and the launch go through one resolver (`Instances::effective_env`): what
    /// the view shows is what the instance launched with, layer by layer, and the editors'
    /// secrets reach the launch and no file.
    #[tokio::test]
    async fn the_view_shows_what_the_launch_gets_and_no_editor_secret_reaches_a_file() {
        use olai_stack_host::vars::{VarInput, VarTarget};
        let (f, _fake, _keychain) = gateway_fixture();
        let set = |target: VarTarget, key: &str, input: VarInput| {
            f.state
                .set_vars(target, vec![(key.to_owned(), input)], Default::default())
                .unwrap();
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
        commit_on_the_gateway(&f, &[]).await;
        let started = f.start(&f.dev, false, Some(&main_branch())).await.unwrap();
        let instance = || VarTarget::Instance {
            instance: started.id.clone(),
        };
        set(instance(), secrets[4].0, secret(4));
        set(instance(), "SHARED", VarInput::Literal("instance".into()));
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        f.start(&f.dev, false, None).await.unwrap();

        let view = f.runner.host().effective_view(&started.id).await.unwrap();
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
        f.runner.host().stop_environment(&f.dev).await.unwrap();
        f.start(&f.dev, false, None).await.unwrap();
        let view = f.runner.host().effective_view(&started.id).await.unwrap();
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
        let secrets: BTreeMap<String, String> =
            serde_json::from_str(&std::fs::read_to_string(var("TRESTLE_FAKE_KEYCHAIN")).unwrap())
                .unwrap();
        let keychain = Keychain::default();
        keychain.0.values.lock().unwrap().extend(secrets);
        let home = var("TRESTLE_PARITY_HOME");
        let builder = crate::test_support::builder_on(Path::new(&home), FakeEngine::new()).secrets(
            keychain.0.clone(),
            SecretProviders::new().with(keychain.clone()),
        );
        let state = builder.build();
        let instance = var("TRESTLE_PARITY_INSTANCE");
        // The CLI sets no override: `KEY=VALUE` here sets one, as the editor would.
        if let Ok(over) = std::env::var("TRESTLE_PARITY_OVERRIDE") {
            let (key, value) = over.split_once('=').expect("KEY=VALUE");
            let target = olai_stack_host::vars::VarTarget::Instance {
                instance: instance.clone(),
            };
            let input = olai_stack_host::vars::VarInput::Literal(value.into());
            state
                .set_vars(target, vec![(key.to_owned(), input)], Default::default())
                .unwrap();
        }
        let view = state.effective_view(&instance).await.unwrap();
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
}
