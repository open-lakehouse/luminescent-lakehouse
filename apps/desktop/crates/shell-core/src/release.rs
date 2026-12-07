//! The app's product defaults for the host: the release this app ships with, the defaults of
//! olai-stack-host's release client ([`ReleaseDefaults`]), which plans an environment on Neon
//! from its release's distribution manifest (docs/desktop.md, "Neon branch"); and the Neon
//! project a workspace without one of its own uses ([`project_defaults`]).
//!
//! An environment that goes onto Neon is pinned to [`DEFAULT_VERSION`] of [`REPOSITORY`], the
//! release this app ships with (Configure → Neon changes it), its sign-in pages at
//! [`WEB_ORIGIN`]. The client, its fetch, cache and
//! checks are olai-stack-host's ([`olai_stack_host::release`]).

use std::sync::Arc;

use olai_stack_host::neon::ProjectDefaults;
use olai_stack_host::release::{ReleaseDefaults, Releases};

/// The release an environment that goes onto Neon is pinned to: the one this app ships with.
/// The app and the environments are released together as `v<version>`, so this is the app's
/// own version, the root placeholder's (`build.rs`), and moves with each release.
pub const DEFAULT_VERSION: &str = env!("LUMINESCENT_RELEASE");

/// The GitHub repository the app's releases are published from.
pub const REPOSITORY: &str = "open-lakehouse/luminescent-lakehouse";

/// The origin serving the release's Neon Auth pages (sign-in and consent, `apps/web`): the web
/// origin a pin without one names, which each environment's deploy repository needs.
pub const WEB_ORIGIN: &str = "https://luminescent-lakehouse.vercel.app";

/// What a release that can't be fetched says to do, in the app.
pub const HINT: &str = "choose another release in Configure → Neon";

/// The app's release defaults.
pub fn defaults() -> ReleaseDefaults {
    ReleaseDefaults {
        version: Some(DEFAULT_VERSION.to_owned()),
        repository: Some(REPOSITORY.to_owned()),
        web_origin: Some(WEB_ORIGIN.to_owned()),
        hint: Some(HINT.to_owned()),
    }
}

/// The app's releases: from GitHub, with [`defaults`].
pub fn releases() -> Arc<Releases> {
    Arc::new(Releases::github(defaults()))
}

/// The project the app lists when the workspace names none: the one `neon.ts`
/// deploys to.
pub const DEFAULT_PROJECT: &str = "cool-poetry-28343550";

/// Overrides [`DEFAULT_PROJECT`] (not a workspace's own project).
pub const PROJECT_VAR: &str = "LUMINESCENT_NEON_PROJECT";

/// Where a workspace without a project of its own (`trestle ws set-neon`) takes one from:
/// [`PROJECT_VAR`], else [`DEFAULT_PROJECT`].
pub fn project_defaults() -> ProjectDefaults {
    ProjectDefaults {
        env_var: Some(PROJECT_VAR.to_owned()),
        fallback: Some(DEFAULT_PROJECT.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workspace_without_a_project_takes_the_default() {
        use olai_stack_host::neon::ProjectSource;
        let dir = tempfile::tempdir().unwrap();
        let host = crate::test_support::builder_on(dir.path(), Default::default())
            .neon(
                Arc::new(olai_stack_runtime::neon::FakeNeon::new("p")),
                project_defaults(),
            )
            .build();
        let ws = host.store().create_workspace("local", false).unwrap();
        let (project, source) = host.neon_project(&ws.id.0).unwrap();
        if std::env::var(PROJECT_VAR).is_err() {
            assert_eq!(
                (project.as_str(), source),
                (DEFAULT_PROJECT, ProjectSource::Default)
            );
        }
    }

    #[test]
    fn the_app_ships_with_the_root_placeholder_s_release() {
        // DEFAULT_VERSION is build.rs's, from the root Cargo.toml, so the default moves with
        // every release and no one bumps it.
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../Cargo.toml");
        let doc: toml::Table = toml::from_str(&std::fs::read_to_string(root).unwrap()).unwrap();
        assert_eq!(doc["package"]["version"].as_str(), Some(DEFAULT_VERSION));
        assert_eq!(defaults().pin().unwrap().version, DEFAULT_VERSION);
    }

    #[test]
    fn the_app_s_pin_names_its_repository_and_web_origin() {
        let pin = defaults().pin().unwrap();
        assert_eq!(pin.repository.as_deref(), Some(REPOSITORY));
        assert_eq!(pin.web_origin.as_deref(), Some(WEB_ORIGIN));
        // A pin of its own wins over the app's.
        let own = olai_stack_topology::NeonRelease {
            web_origin: Some("https://auth.example.com".into()),
            ..pin
        };
        assert_eq!(
            defaults().resolve(&own).web_origin.as_deref(),
            Some("https://auth.example.com")
        );
    }
}
