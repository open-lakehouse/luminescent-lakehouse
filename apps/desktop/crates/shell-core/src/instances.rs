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
    //! The app's own seams on the host: the work graph's route check, the windowed UIs and
    //! the Databricks error a command maps for the UI. What the host itself does when it
    //! starts an environment (binding, the gateway, slots, the effective view) is
    //! olai-stack-host's to test, and it does.

    use std::collections::BTreeMap;

    use olai_stack_host::databricks;
    use olai_stack_host::run::{InstanceStatus, StartOptions};
    use olai_stack_host::testing::MemorySecrets;
    use olai_stack_host::{Error as RunError, Json};
    use olai_stack_runtime::{FakeCall, FakeEngine};

    use super::*;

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
        keychain: Arc<MemorySecrets>,
        dev: String,
        workspace: String,
    }

    impl Fixture {
        /// Start the environment's head as the app's Start does.
        async fn start(&self) -> olai_stack_host::Result<InstanceStatus> {
            let started = self
                .runner
                .host()
                .start(&self.dev, StartOptions::default())
                .await?;
            Ok(started.status)
        }

        /// The environment's draft selection.
        fn selection(&self) -> Json {
            self.state
                .workspace_snapshot(&self.workspace)
                .unwrap()
                .environments[0]
                .selection
                .clone()
        }
    }

    /// Workspace `local` with environment `dev` on the app's host over a fake engine, with a
    /// keychain in memory the runtime also resolves secrets from.
    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let engine = FakeEngine::new();
        let (builder, keychain) = crate::test_support::with_keychain(
            crate::test_support::builder_on(dir.path(), engine.clone()),
        );
        let runner = Runner::new(builder.build());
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
            keychain,
            dev,
            workspace: ws.id,
        }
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

    /// The environment's draft with one egress route to `upstream`, its credential from
    /// `secret`, consumed by Unity Catalog, committed.
    async fn route_to(f: &Fixture, upstream: &str, secret: &str) {
        let mut selection = f.selection();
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

    /// The work graph's route check runs before a start: a route carrying the apps' token
    /// is refused, and nothing runs.
    #[tokio::test]
    async fn start_refuses_a_route_carrying_the_apps_token() {
        let f = fixture();
        route_to(&f, "https://tickets.example", "FACTORY_MCP_APP_TOKENS").await;
        let refused = f.start().await.unwrap_err();
        assert!(
            matches!(&refused, RunError::Invalid { message } if message.contains("approve its own plan")),
            "{refused:?}"
        );
        assert!(f.engine.calls().is_empty(), "nothing ran");
    }

    /// A route's key, stored as the work graph stores it, reaches the launch environment,
    /// which only `secret-server` references, and no file of the instance's directory.
    #[tokio::test]
    async fn a_route_key_stays_out_of_the_instance_directory() {
        use crate::workgraph_agents::WorkgraphState;
        let f = fixture();
        route_to(&f, "https://tickets.example", "TICKETS_API_KEY").await;
        let key =
            "olk_0123456789abcdef_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        f.state
            .store_route_key(&f.dev, "TICKETS_API_KEY", key)
            .unwrap();
        // In the keychain the editor's host and the runner share.
        assert!(f.keychain.values.lock().unwrap().values().any(|v| v == key));
        f.start().await.unwrap();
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

    /// The UIs that open in a window of their own are the app's ([`WINDOWED_UIS`]), in its
    /// order, with its names, on the instance's own host name; the data UIs run in the shell.
    #[tokio::test]
    async fn the_windowed_uis_are_the_app_s_with_their_names() {
        let f = fixture();
        let mut selection = f.selection();
        let modules = selection.0["modules"].as_array_mut().unwrap();
        for m in ["mlflow", "jaeger", "omnigent"] {
            if !modules.iter().any(|x| x == m) {
                modules.push(m.into());
            }
        }
        crate::test_support::set_selection(&f.state, &f.dev, selection).await;
        f.state.commit(&f.dev, None).await.unwrap();
        let started = f.start().await.unwrap();
        let uis = f.runner.windowed_uis(&started.id).unwrap();
        let named: Vec<(&str, &str)> = uis
            .iter()
            .map(|u| (u.module_id.as_str(), u.name.as_str()))
            .collect();
        assert_eq!(
            named,
            [
                ("mlflow", "MLflow"),
                ("jaeger", "Jaeger"),
                ("omnigent", "Omnigent")
            ]
        );
        let url = |key: &str| &uis.iter().find(|u| u.module_id == key).unwrap().url;
        assert_eq!(url("mlflow"), "http://local-dev-r1.localhost:9080/mlflow/");
        assert_eq!(
            url("omnigent"),
            "http://local-dev-r1.localhost:9080/omnigent/"
        );
        assert!(
            url("jaeger").starts_with("http://local-dev-r1.localhost:"),
            "{uis:?}"
        );
        assert!(
            uis.iter().all(|u| u.module_id != "unity-catalog"),
            "the data UIs run in the shell"
        );
    }
}
