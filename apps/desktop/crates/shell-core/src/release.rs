//! The release this app ships with: the product defaults of olai-stack-host's release
//! client ([`ReleaseDefaults`]), which plans an environment on Neon from its release's
//! distribution manifest (docs/desktop.md, "Neon branch").
//!
//! An environment that goes onto Neon is pinned to [`DEFAULT_VERSION`] of [`REPOSITORY`], the
//! release this app ships with (Configure → Neon changes it). The client, its fetch, cache and
//! checks are olai-stack-host's ([`olai_stack_host::release`]).

use std::sync::Arc;

use olai_stack_host::release::{ReleaseDefaults, Releases};

/// The release an environment that goes onto Neon is pinned to: the one this app ships with.
/// The app and the environments are released together as `v<version>`, so this is the app's
/// own version, the root placeholder's (`build.rs`), and moves with each release.
pub const DEFAULT_VERSION: &str = env!("LUMINESCENT_RELEASE");

/// The GitHub repository the app's releases are published from.
pub const REPOSITORY: &str = "open-lakehouse/luminescent-lakehouse";

/// What a release that can't be fetched says to do, in the app.
pub const HINT: &str = "choose another release in Configure → Neon";

/// The app's release defaults.
pub fn defaults() -> ReleaseDefaults {
    ReleaseDefaults {
        version: Some(DEFAULT_VERSION.to_owned()),
        repository: Some(REPOSITORY.to_owned()),
        hint: Some(HINT.to_owned()),
    }
}

/// The app's releases: from GitHub, with [`defaults`].
pub fn releases() -> Arc<Releases> {
    Arc::new(Releases::github(defaults()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_ships_with_the_root_placeholder_s_release() {
        // DEFAULT_VERSION is build.rs's, from the root Cargo.toml, so the default moves with
        // every release and no one bumps it.
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../Cargo.toml");
        let doc: toml::Table = toml::from_str(&std::fs::read_to_string(root).unwrap()).unwrap();
        assert_eq!(doc["package"]["version"].as_str(), Some(DEFAULT_VERSION));
        assert_eq!(defaults().pin().unwrap().version, DEFAULT_VERSION);
    }
}
