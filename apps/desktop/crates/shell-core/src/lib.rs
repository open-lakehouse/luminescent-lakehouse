//! The desktop shell's own logic, kept free of Tauri so it builds and tests with plain
//! `cargo test`. Everything generic (the state store, the planner, vars, the runner, Neon,
//! Models, the service directory and proxy, the doctor) is olai-stack-host's `Host`, which the
//! commands call directly; this crate holds only the product:
//!
//! - [`instances`]: the app's [`Host`](olai_stack_host::Host), built with the app's seams (the
//!   route check, the windowed service UIs), and those UIs' names.
//! - [`agent`]: agent sessions on an instance's Omnigent, folded into chat messages.
//! - [`workgraph_agents`]: the work graph's agents, their keys and egress routes, and the
//!   route check a start runs.
//! - [`factory`]: the reference factory, an in-process service.
//! - [`query`]: what the query engine and the UI exchange, and where it finds Unity Catalog.
//! - [`release`]: the release this app ships with and the Neon project it defaults to.
//! - [`settings`]: the app's own settings (quit policy, switch mode, Neon targets).
//! - [`external`]: which URLs open in the system browser.

pub mod agent;
pub mod external;
pub mod factory;
pub mod instances;
pub mod query;
pub mod release;
pub mod settings;
pub mod workgraph_agents;

/// The app's host over a store under a temp dir and a fake engine, fetching
/// olai-stack-host's fixture release (tests).
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::sync::Arc;

    use olai_stack_host::testing::{MemoryProvider, MemorySecrets, release_fixture};
    use olai_stack_host::{Host, HostBuilder, Json};
    use olai_stack_runtime::{FakeEngine, SecretProviders};

    use crate::instances::Runner;

    /// The app's builder over the store under `home`, on `engine`, with the fixture release
    /// and no host-port probe.
    pub(crate) fn builder_on(home: &Path, engine: FakeEngine) -> HostBuilder {
        let store = olai_stack_host::state::open_store(Some(home)).unwrap();
        Runner::builder(store, Arc::new(engine))
            .releases(Arc::new(release_fixture()))
            .without_port_probe()
    }

    /// [`builder_on`] with an in-memory keychain the runtime also resolves secrets from.
    pub(crate) fn with_keychain(builder: HostBuilder) -> (HostBuilder, Arc<MemorySecrets>) {
        let keychain = Arc::new(MemorySecrets::default());
        let builder = builder.secrets(
            keychain.clone(),
            SecretProviders::new().with(MemoryProvider(keychain.clone())),
        );
        (builder, keychain)
    }

    pub(crate) fn temp_state() -> (tempfile::TempDir, Host, Arc<MemorySecrets>) {
        let dir = tempfile::tempdir().unwrap();
        let (builder, keychain) = with_keychain(builder_on(dir.path(), FakeEngine::default()));
        (dir, builder.build(), keychain)
    }

    /// The directory the host's database is in (`TRESTLE_HOME`), where instances render.
    pub(crate) fn home(host: &Host) -> std::path::PathBuf {
        host.store().path().parent().unwrap().to_path_buf()
    }

    /// Set environment `id`'s draft selection at its current version.
    pub(crate) async fn set_selection(host: &Host, id: &str, selection: Json) -> u64 {
        let expected = host
            .store()
            .environment(&olai_stack_state::EnvironmentId(id.to_owned()))
            .unwrap()
            .draft_version;
        host.set_selection(id, selection, expected).await.unwrap()
    }
}
