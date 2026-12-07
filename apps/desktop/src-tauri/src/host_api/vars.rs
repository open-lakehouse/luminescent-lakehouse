//! The variable editors: the var sets (workspace, environment, draft, this machine's, an
//! instance's), secrets in the keychain, and an instance's effective environment.

use olai_stack_host::vars::{EffectiveView, SecretRoute, VarInput, VarTarget, VarsView};
use tauri::State;

use super::{HostResult, blocking, host};
use crate::AppState;

/// The environment's var sets (workspace, environment, draft, this machine's, the head
/// revision's), and `instance`'s overrides: literals' values, secrets' references only.
#[tauri::command]
#[specta::specta]
pub async fn vars(
    state: State<'_, AppState>,
    environment: String,
    instance: Option<String>,
) -> HostResult<VarsView> {
    blocking(&state, move |h| h.vars(&environment, instance.as_deref())).await
}

/// Set each of `vars` in `target`, in one write: a secret's value goes to the keychain
/// (where `trestle var set --secret` puts it), the var set holds its reference. Returns
/// where they went (a secret on a team's environment stays on this machine).
#[tauri::command]
#[specta::specta]
pub async fn set_vars(
    state: State<'_, AppState>,
    target: VarTarget,
    vars: Vec<(String, VarInput)>,
) -> HostResult<VarTarget> {
    blocking(&state, move |h| h.set_vars(target, vars, SecretRoute::Auto)).await
}

/// Unset each of `keys` in `target` (a secret's keychain entry too, once nothing refers to
/// it). Returns the keys that weren't set.
#[tauri::command]
#[specta::specta]
pub async fn unset_vars(
    state: State<'_, AppState>,
    target: VarTarget,
    keys: Vec<String>,
) -> HostResult<Vec<String>> {
    blocking(&state, move |h| h.unset_vars(&target, &keys)).await
}

/// The instance's effective environment from the host's vantage, secrets masked: what it
/// launches with, each variable's layer and the layers it shadows. It resolves as a launch
/// does (the instance's Neon branch is asked over the Neon CLI).
#[tauri::command]
#[specta::specta]
pub async fn effective_view(
    state: State<'_, AppState>,
    instance: String,
) -> HostResult<EffectiveView> {
    host(&state)?.effective_view(&instance).await
}
