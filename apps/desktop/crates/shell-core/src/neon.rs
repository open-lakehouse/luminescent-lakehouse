//! Neon as where an environment runs (#72): olai-stack-host's Neon binding
//! ([`olai_stack_host::neon`]), with the app's defaults. A workspace with no project of its
//! own (`trestle ws set-neon`) takes [`PROJECT_VAR`], else [`DEFAULT_PROJECT`]
//! ([`project_defaults`]). The views address a function by the key of the module it runs
//! ([`ServiceKeys`]).

pub use olai_stack_host::neon::*;

use crate::keys::ServiceKeys;

/// The project the app lists when the workspace names none: the one `neon.ts`
/// deploys to.
pub const DEFAULT_PROJECT: &str = "cool-poetry-28343550";

/// Overrides [`DEFAULT_PROJECT`] (not a workspace's own project).
pub const PROJECT_VAR: &str = "LUMINESCENT_NEON_PROJECT";

/// Where a workspace without a project takes one from: [`PROJECT_VAR`], else
/// [`DEFAULT_PROJECT`].
pub fn project_defaults() -> ProjectDefaults {
    ProjectDefaults {
        env_var: Some(PROJECT_VAR.to_owned()),
        fallback: Some(DEFAULT_PROJECT.to_owned()),
    }
}

impl FunctionKeys for ServiceKeys {
    fn function(&self, slug: &str) -> String {
        ServiceKeys::function(self, slug)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use olai_stack_runtime::neon::FakeNeon;
    use olai_stack_state::Store;

    use super::*;

    #[test]
    fn a_workspace_without_a_project_takes_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join(olai_stack_state::DB_FILE)).unwrap());
        let ws = store.create_workspace("local", false).unwrap();
        let neon = NeonEnvironments::new(
            store,
            Arc::new(FakeNeon::new("p")),
            Arc::new(olai_stack_host::testing::MemorySecrets::default()),
            project_defaults(),
        );
        let (project, source) = neon.project(&ws.id.0).unwrap();
        if std::env::var(PROJECT_VAR).is_err() {
            assert_eq!(
                (project.as_str(), source),
                (DEFAULT_PROJECT, ProjectSource::Default)
            );
        }
    }

    #[test]
    fn needs_name_functions_by_their_module_s_key() {
        use olai_stack_topology::{
            FunctionRequirement, ModuleId, NeonRequirements, baseline_catalog,
        };

        let req = NeonRequirements {
            functions: vec![FunctionRequirement {
                module: ModuleId("unity-catalog-rs".into()),
                slug: "unitycatalog".into(),
                url_var: None,
                env: Default::default(),
                secrets: Vec::new(),
            }],
            ..NeonRequirements::default()
        };
        let keys = ServiceKeys::new(&baseline_catalog(), &req);
        assert_eq!(NeonNeeds::of(&req, &keys).functions, ["unity-catalog"]);
    }
}
