//! Where an environment's models come from: its **Models** choice (docs/ai-gateway.md),
//! olai-stack-host's [`olai_stack_host::models`]: provider keys, a Databricks profile of the
//! CLI, or the Neon AI Gateway of the environment's branch, as two literal variables and the
//! `upstream` knob of `mlflow` (else `omnigent`).
//!
//! The app adds only its own revision type: a choice that commits answers with the
//! revision's [`RevisionInfo`], as the editor's other commits do.

use olai_stack_host::Host;
use olai_stack_host::models as host_models;
pub use olai_stack_host::models::{
    AgentConnect, MLFLOW, MLFLOW_MODELS_KNOB, ModelsChoice, ModelsInfo, NEON_SEEDED_MODELS,
    OMNIGENT, UPSTREAM_KNOB, UpstreamKnob, model_ids,
};
use olai_stack_state::EnvironmentId;
use serde::Serialize;

use crate::state::{RevisionInfo, StateError};

/// What [`set_models`] did.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ModelsApplied {
    /// The revision it committed, if the knob changed and the draft was otherwise
    /// the head.
    pub committed: Option<RevisionInfo>,
    /// The draft has the knob, but other changes too: commit it before the next Start
    /// picks the choice up (its variables apply at once).
    pub needs_commit: bool,
}

type Result<T> = std::result::Result<T, StateError>;

/// Environment `id`'s Models.
pub fn models(host: &Host, id: &str) -> Result<ModelsInfo> {
    Ok(host_models::info(host.store(), id)?)
}

/// The model ids environment `id` asks the Neon AI Gateway for.
pub fn neon_seeded_models(host: &Host, id: &str) -> Result<Vec<String>> {
    Ok(host_models::neon_seeded_models(host.store(), id)?)
}

/// Choose environment `id`'s Models, and commit the draft when the `upstream` knob is all it
/// changes from the head. The Neon AI Gateway needs `on_branch`: the environment has a Neon
/// branch (its target, or an instance bound to one).
pub fn set_models(
    host: &Host,
    id: &str,
    choice: &ModelsChoice,
    on_branch: bool,
) -> Result<ModelsApplied> {
    let applied = host_models::set(host.store(), id, choice, on_branch)?;
    let committed = match applied.committed {
        Some(n) => Some(RevisionInfo::from(
            &host.store().revision(&EnvironmentId(id.to_owned()), n)?,
        )),
        None => None,
    };
    Ok(ModelsApplied {
        committed,
        needs_commit: applied.needs_commit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Json;
    use crate::test_support::temp_state;

    /// The wrapper answers with the app's revision type; the rules are olai-stack-host's,
    /// and tested there.
    #[test]
    fn a_choice_that_commits_answers_with_the_revision() {
        let (_dir, state, _) = temp_state();
        let ws = state.create_workspace("local", false, "dev").unwrap();
        let env = state
            .workspace_snapshot(&ws.id)
            .unwrap()
            .environments
            .remove(0);
        let mut selection: Json = env.selection.clone();
        selection.0["modules"]
            .as_array_mut()
            .unwrap()
            .push("mlflow".into());
        state
            .set_selection_if(&env.id, selection, env.draft_version)
            .unwrap();
        state.commit(&env.id).unwrap();

        let applied = set_models(
            &state,
            &env.id,
            &ModelsChoice::DatabricksProfile {
                profile: "work".into(),
                host: "https://dbc-1.cloud.databricks.com/".into(),
            },
            false,
        )
        .unwrap();
        let committed = applied.committed.expect("committed");
        assert_eq!(committed.number, 2);
        assert_eq!(
            committed.message.as_deref(),
            Some("Models: Databricks profile work")
        );
        assert!(models(&state, &env.id).unwrap().chosen);
        assert!(matches!(
            set_models(&state, &env.id, &ModelsChoice::NeonAiGateway, false),
            Err(StateError::Invalid { message }) if message.contains("Neon branch")
        ));
        assert!(matches!(
            models(&state, "no-such-env"),
            Err(StateError::NotFound { .. })
        ));
    }
}
