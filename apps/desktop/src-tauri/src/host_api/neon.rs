//! Neon branches: the projects and branches an environment's target picks from, and the
//! branches trestle made. Which branch an environment targets is the app's (its settings,
//! `neon_target_set`); a deleted branch drops out of the targets that named it.

use olai_stack_host::neon::{BranchChoice, NeonBranch, NeonBranches, NeonProject, NeonTarget};
use tauri::State;

use super::{HostResult, host};
use crate::AppState;
use crate::app::instances::SharedSettings;

/// Every project of the organizations the Neon CLI is signed in to: what an environment's
/// target can point at.
#[tauri::command]
#[specta::specta]
pub async fn neon_projects(state: State<'_, AppState>) -> HostResult<Vec<NeonProject>> {
    host(&state)?.neon_projects().await
}

/// The workspace's Neon project (`trestle ws set-neon`, else the default) and its
/// branches, or `project`'s.
#[tauri::command]
#[specta::specta]
pub async fn neon_branches(
    state: State<'_, AppState>,
    workspace: String,
    project: Option<String>,
) -> HostResult<NeonBranches> {
    host(&state)?
        .neon_branches(&workspace, project.as_deref())
        .await
}

/// Make a branch now (in `project`, else the workspace's, from its parent), owned by
/// trestle and expiring after `ttl_hours`: an environment's target can then point at it.
#[tauri::command]
#[specta::specta]
pub async fn create_neon_branch(
    state: State<'_, AppState>,
    workspace: String,
    project: Option<String>,
    name: String,
    ttl_hours: Option<u32>,
) -> HostResult<NeonBranch> {
    host(&state)?
        .create_neon_branch(&workspace, project.as_deref(), &name, ttl_hours)
        .await
}

/// Delete a branch trestle created, once no running instance is on it (the stopped ones
/// are unbound first, their storage credentials revoked). Environments whose target named
/// it forget it.
#[tauri::command]
#[specta::specta]
pub async fn delete_neon_branch(
    state: State<'_, AppState>,
    settings: State<'_, SharedSettings>,
    workspace: String,
    branch: String,
) -> HostResult<NeonBranch> {
    let deleted = host(&state)?
        .delete_neon_branch(&workspace, &branch)
        .await?;
    // Environments that pointed at it point nowhere now (on the workspace's project).
    let gone = |t: &NeonTarget| {
        t.project.is_none()
            && matches!(&t.branch, BranchChoice::Existing { branch } if *branch == deleted.name || *branch == deleted.id)
    };
    if let Err(e) = settings.update(|s| s.neon_targets.retain(|_, t| !gone(t))) {
        eprintln!("{e}");
    }
    Ok(deleted)
}

/// Reset a branch trestle created to its parent's data.
#[tauri::command]
#[specta::specta]
pub async fn reset_neon_branch(
    state: State<'_, AppState>,
    workspace: String,
    branch: String,
) -> HostResult<()> {
    host(&state)?.reset_neon_branch(&workspace, &branch).await
}
