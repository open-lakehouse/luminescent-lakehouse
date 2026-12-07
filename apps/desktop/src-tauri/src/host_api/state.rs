//! The state store as the environment editor sees it: workspaces, drafts, releases,
//! commits, revisions, imports and exports. The `state-changed` event (the host's
//! `state_changes` feed) is [`crate::app::shell::watch_state`]'s.

use std::path::Path;

use olai_stack_host::Json;
use olai_stack_host::state::{
    EnvironmentDraft, Imported, ReleaseInfo, RevisionInfo, WorkspaceInfo, WorkspaceSnapshot,
};
use tauri::State;

use super::{HostResult, blocking, host};
use crate::AppState;

#[tauri::command]
#[specta::specta]
pub async fn workspaces(state: State<'_, AppState>) -> HostResult<Vec<WorkspaceInfo>> {
    blocking(&state, |h| h.workspaces()).await
}

/// A new workspace with one environment (`first_env`) on the baseline selection.
#[tauri::command]
#[specta::specta]
pub async fn create_workspace(
    state: State<'_, AppState>,
    name: String,
    mesh: bool,
    first_env: String,
) -> HostResult<WorkspaceInfo> {
    blocking(&state, move |h| h.create_workspace(&name, mesh, &first_env)).await
}

#[tauri::command]
#[specta::specta]
pub async fn workspace_snapshot(
    state: State<'_, AppState>,
    id: String,
) -> HostResult<WorkspaceSnapshot> {
    blocking(&state, move |h| h.workspace_snapshot(&id)).await
}

#[tauri::command]
#[specta::specta]
pub async fn create_environment(
    state: State<'_, AppState>,
    workspace: String,
    name: String,
    selection: Option<Json>,
) -> HostResult<EnvironmentDraft> {
    host(&state)?
        .create_environment(&workspace, &name, selection)
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn delete_environment(state: State<'_, AppState>, id: String) -> HostResult<()> {
    blocking(&state, move |h| h.delete_environment(&id).map(drop)).await
}

/// Replace the draft's selection if it is still at `expected`, the `draftVersion` the
/// editor loaded; returns the new version, a `conflict` when it was edited since.
/// Versions cross as `u32` (specta exports no `u64`; they count edits).
#[tauri::command]
#[specta::specta]
pub async fn set_selection(
    state: State<'_, AppState>,
    id: String,
    selection: Json,
    expected: u32,
) -> HostResult<u32> {
    let version = host(&state)?
        .set_selection(&id, selection, expected.into())
        .await?;
    u32::try_from(version).map_err(|_| olai_stack_host::Error::Store {
        message: format!("draft version {version} is out of range"),
    })
}

#[tauri::command]
#[specta::specta]
pub async fn rename_environment(
    state: State<'_, AppState>,
    id: String,
    name: String,
) -> HostResult<()> {
    blocking(&state, move |h| h.rename_environment(&id, &name)).await
}

/// The release the draft pins (`null`: none, it runs nothing on Neon yet).
#[tauri::command]
#[specta::specta]
pub async fn draft_release(
    state: State<'_, AppState>,
    id: String,
) -> HostResult<Option<ReleaseInfo>> {
    blocking(&state, move |h| h.draft_release(&id)).await
}

/// Pin the draft's Neon Functions to release `version` and fetch its manifest
/// (Configure → Neon); a `release` error, and nothing written, when it can't be fetched.
#[tauri::command]
#[specta::specta]
pub async fn set_release(
    state: State<'_, AppState>,
    id: String,
    version: String,
) -> HostResult<EnvironmentDraft> {
    host(&state)?.set_release(&id, &version).await
}

#[tauri::command]
#[specta::specta]
pub async fn revisions(state: State<'_, AppState>, id: String) -> HostResult<Vec<RevisionInfo>> {
    blocking(&state, move |h| h.revisions(&id)).await
}

#[tauri::command]
#[specta::specta]
pub async fn revision(
    state: State<'_, AppState>,
    id: String,
    number: u32,
) -> HostResult<Option<RevisionInfo>> {
    blocking(&state, move |h| h.revision(&id, number)).await
}

#[tauri::command]
#[specta::specta]
pub async fn commit(
    state: State<'_, AppState>,
    id: String,
    message: Option<String>,
) -> HostResult<RevisionInfo> {
    host(&state)?.commit(&id, message.as_deref()).await
}

/// Import a workspace directory (`trestle-workspace.toml`) as a new workspace, or an
/// environment directory (`env.toml`) as a new environment of `workspace`, named `name`
/// or after the directory.
#[tauri::command]
#[specta::specta]
pub async fn import(
    state: State<'_, AppState>,
    dir: String,
    workspace: Option<String>,
    name: Option<String>,
) -> HostResult<Imported> {
    host(&state)?
        .import(Path::new(&dir), workspace.as_deref(), name.as_deref())
        .await
}

/// Export the workspace's head revisions to `<parent>/<workspace>`; returns that path.
#[tauri::command]
#[specta::specta]
pub async fn export_workspace(
    state: State<'_, AppState>,
    id: String,
    parent: String,
) -> HostResult<String> {
    blocking(&state, move |h| {
        h.export_workspace(&id, Path::new(&parent))
            .map(|dir| dir.display().to_string())
    })
    .await
}

/// Export a revision to `<parent>/<environment>-r<number>`; returns that path.
#[tauri::command]
#[specta::specta]
pub async fn export_revision(
    state: State<'_, AppState>,
    id: String,
    number: u32,
    parent: String,
) -> HostResult<String> {
    blocking(&state, move |h| {
        h.export_revision(&id, number, Path::new(&parent))
            .map(|dir| dir.display().to_string())
    })
    .await
}
