//! The editor's planner, natively: the same planner the in-browser wasm one runs, with an
//! environment on Neon planned from its release.

use std::collections::BTreeMap;

use olai_stack_host::Json;
use tauri::State;

use super::{HostResult, host};
use crate::AppState;

/// The editor's `Planner.catalog()`.
#[tauri::command]
#[specta::specta]
pub async fn catalog() -> Json {
    tauri::async_runtime::spawn_blocking(olai_stack_host::planner::catalog)
        .await
        .expect("the catalog projection doesn't panic")
}

/// The editor's `Planner.plan()`. Without the shared state, it plans without a release
/// lookup.
#[tauri::command]
#[specta::specta]
pub async fn plan(
    state: State<'_, AppState>,
    selection: Json,
    target: Option<String>,
    context: Option<Json>,
) -> HostResult<Json> {
    match host(&state) {
        Ok(host) => host.plan(selection, target.as_deref(), context).await,
        Err(_) => {
            without_host(move || {
                olai_stack_host::planner::plan(selection, target.as_deref(), context, None)
            })
            .await
        }
    }
}

/// The editor's `Planner.bundle()`, as [`plan`] plans.
#[tauri::command]
#[specta::specta]
pub async fn bundle(
    state: State<'_, AppState>,
    selection: Json,
    target: Option<String>,
    credentials: BTreeMap<String, String>,
    context: Option<Json>,
) -> HostResult<Json> {
    match host(&state) {
        Ok(host) => {
            host.bundle(selection, target.as_deref(), credentials, context)
                .await
        }
        Err(_) => {
            without_host(move || {
                olai_stack_host::planner::bundle(
                    selection,
                    target.as_deref(),
                    credentials,
                    context,
                    None,
                )
            })
            .await
        }
    }
}

/// Plan with no host (no shared state), off the async runtime's worker threads.
async fn without_host(f: impl FnOnce() -> HostResult<Json> + Send + 'static) -> HostResult<Json> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| olai_stack_host::Error::Other {
            message: e.to_string(),
        })?
}
