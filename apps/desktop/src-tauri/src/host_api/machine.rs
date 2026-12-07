//! The machine: the doctor and the Databricks CLI's profiles.

use olai_stack_host::databricks::DatabricksProfile;
use olai_stack_host::toolchain::{self, DoctorReport, HostSystem};
use tauri::State;

use super::{HostResult, host};
use crate::AppState;

/// Probe Docker, Compose, the daemon and the Neon and Databricks CLIs, and list the
/// running instances whose Databricks profile can't mint tokens. Without the shared
/// state (no host), the machine's tools alone.
#[tauri::command]
#[specta::specta]
pub async fn doctor(state: State<'_, AppState>) -> HostResult<DoctorReport> {
    match host(&state) {
        Ok(host) => Ok(host.doctor().await),
        Err(_) => tauri::async_runtime::spawn_blocking(|| toolchain::doctor(&HostSystem))
            .await
            .map_err(|e| olai_stack_host::Error::Other {
                message: e.to_string(),
            }),
    }
}

/// The Databricks CLI's profiles, for an environment's Models choice.
#[tauri::command]
#[specta::specta]
pub async fn databricks_profiles(state: State<'_, AppState>) -> HostResult<Vec<DatabricksProfile>> {
    host(&state)?.databricks_profiles().await
}
