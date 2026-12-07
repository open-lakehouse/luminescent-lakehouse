//! An environment's Models choice: provider keys, a Databricks profile, or the Neon AI
//! Gateway of its branch. The branch is the environment's Neon target (the app's settings),
//! else the one an instance of it is bound to.

use olai_stack_host::models::{ModelsApplied, ModelsChoice, ModelsInfo};
use olai_stack_host::neon::gateway::NeonGateway;
use tauri::State;

use super::{HostResult, blocking, host};
use crate::AppState;
use crate::app::instances::SharedSettings;

/// The environment's Models choice.
#[tauri::command]
#[specta::specta]
pub async fn models(state: State<'_, AppState>, id: String) -> HostResult<ModelsInfo> {
    blocking(&state, move |h| h.models(&id)).await
}

/// Choose the environment's Models: its variables, and the `upstream` knob, committed when
/// the draft is the head apart from it.
#[tauri::command]
#[specta::specta]
pub async fn set_models(
    state: State<'_, AppState>,
    settings: State<'_, SharedSettings>,
    id: String,
    choice: ModelsChoice,
) -> HostResult<ModelsApplied> {
    let target = settings.get().neon_targets.get(&id).cloned();
    blocking(&state, move |h| h.set_models(&id, &choice, target.as_ref())).await
}

/// The Neon AI Gateway of the environment's branch, for its Models choice: the branch an
/// instance is bound to, else its target's (a branch still to be made reads as the one it
/// would be made from). Its plan, region and credit problems, and the models it serves,
/// listed with a credential revoked again at once.
#[tauri::command]
#[specta::specta]
pub async fn models_neon_gateway(
    state: State<'_, AppState>,
    settings: State<'_, SharedSettings>,
    environment: String,
) -> HostResult<NeonGateway> {
    let target = settings.get().neon_targets.get(&environment).cloned();
    host(&state)?
        .models_neon_gateway(&environment, target.as_ref())
        .await
}
