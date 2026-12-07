//! The desktop shell's logic, kept free of Tauri so it builds and tests with plain
//! `cargo test`. `src-tauri` is a thin layer of commands and events over it.
//!
//! - [`agent`]: agent sessions on an instance's Omnigent, folded into chat messages.
//! - [`state`]: trestle's shared state store, as the environment editor sees it:
//!   `olai-stack-host`'s, on the editor's [`Host`] ([`open_state`]).
//! - [`instances`]: running environments, on `olai-stack-host`'s runner, as `trestle up` /
//!   `down` run them.
//! - [`neon`]: a Neon branch's functions as the current environment.
//! - [`planner`]: the editor's planner, `olai-stack-host`'s: the same code the in-browser
//!   wasm planner runs.
//! - [`release`]: the release this app ships with, the release client's defaults.
//! - [`query`]: what the query engine and the UI exchange, and where it finds Unity Catalog.
//! - [`toolchain`], [`databricks`], [`token_endpoint`]: `olai-stack-host`'s doctor (Docker,
//!   Compose, the daemon, the Neon and Databricks CLIs, `kubectl`, `helm`, `kind`, `PATH`),
//!   the Databricks CLI's profiles and the tokens it mints, and those tokens for an
//!   instance's containers as the Databricks SDK's metadata service.
//! - [`secrets`]: `olai-stack-host`'s minted secrets and keyrings, which a start makes per
//!   environment in the keychain.
//! - [`models`]: an environment's Models choice (provider keys, a Databricks profile, the
//!   Neon AI Gateway of its branch), `olai-stack-host`'s, answering with the app's revisions.
//! - [`gateway`]: a branch's Neon AI Gateway: its plan, region and credit problems, its models.
//! - [`factory`]: the reference factory, an in-process service.
//! - [`services`]: `olai-stack-host`'s service directory and the proxy behind the UI's
//!   `fetch`: the keys the views address services by (an API, else a module id), the current
//!   environment's services, and the app's variables that bind them by hand.
//! - [`settings`]: the app's own settings (quit policy, switch mode).
//! - [`vars`]: the variable editors' writes (workspace, environment, draft, this machine's,
//!   an instance's), and an instance's effective environment as the view shows it:
//!   `olai-stack-host`'s.

pub mod agent;
pub mod external;
pub mod factory;
pub mod gateway;
pub mod instances;
pub mod models;
pub mod neon;
pub mod query;
pub mod release;
pub mod services;
pub mod settings;
pub mod workgraph_agents;

use std::path::Path;
use std::sync::Arc;

pub use olai_stack_host::run::secrets;
pub use olai_stack_host::{Host, Json, planner, state, vars};
pub use olai_stack_host::{databricks, token_endpoint, toolchain};
use olai_stack_runtime::{DockerCli, EnvProvider, KeychainProvider, SecretProviders};

/// The editor's host: the store the `trestle` CLI uses (`$TRESTLE_HOME`, else the platform
/// data dir), or the one under `home` (tests, a separate demo home), with this app's releases
/// ([`release::defaults`]) and the keychain, where the variable editors keep secrets as
/// `trestle var set --secret` does.
pub fn open_state(home: Option<&Path>) -> Result<Host, state::StateError> {
    let store = state::open_store(home)?;
    let providers = SecretProviders::new()
        .with(EnvProvider)
        .with(KeychainProvider::new(instances::KEYCHAIN_SERVICE));
    Ok(Host::new(store, Arc::new(DockerCli::new()))
        .with_secrets(
            Arc::new(KeychainProvider::new(instances::KEYCHAIN_SERVICE)),
            providers,
        )
        .with_releases(release::releases()))
}

/// The editor's host over a fresh store under a temp dir, fetching olai-stack-host's fixture
/// release, with an in-memory keychain (tests).
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Arc;

    use olai_stack_host::testing::{MemoryProvider, MemorySecrets, release_fixture};
    use olai_stack_runtime::{FakeEngine, SecretProviders};

    use super::*;

    pub(crate) fn temp_state() -> (tempfile::TempDir, Host, Arc<MemorySecrets>) {
        let dir = tempfile::tempdir().unwrap();
        let host = state_at(dir.path());
        let keychain = Arc::new(MemorySecrets::default());
        let host = host.with_secrets(
            keychain.clone(),
            SecretProviders::new().with(MemoryProvider(keychain.clone())),
        );
        (dir, host, keychain)
    }

    /// The directory the host's database is in (`TRESTLE_HOME`), where instances render.
    pub(crate) fn home(host: &Host) -> std::path::PathBuf {
        host.store().path().parent().unwrap().to_path_buf()
    }

    /// Set environment `id`'s draft selection at its current version.
    pub(crate) fn set_selection(host: &Host, id: &str, selection: Json) -> u64 {
        let expected = host
            .store()
            .environment(&olai_stack_state::EnvironmentId(id.to_owned()))
            .unwrap()
            .draft_version;
        host.set_selection_if(id, selection, expected).unwrap()
    }

    /// The editor's host over the store under `home`, without a keychain.
    pub(crate) fn state_at(home: &Path) -> Host {
        Host::new(
            state::open_store(Some(home)).unwrap(),
            Arc::new(FakeEngine::default()),
        )
        .with_releases(Arc::new(release_fixture()))
    }
}
