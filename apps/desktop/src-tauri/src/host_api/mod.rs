//! The commands for the host's own operations: one command per operation of
//! olai-stack-host's Host API (docs/environment-host.md, "Host API"), named after it, taking
//! and returning the host's types (so `src/host/bindings.ts` is generated from them) and
//! failing with its error (`HostError`). Each is a thin call into the app's [`Host`]. Where a
//! host operation changes what the app shows (a start makes the instance current, a stop
//! clears it), the command tells the app's side ([`crate::app`]) afterwards.
//!
//! The app's own commands (agents, the work graph, query, settings, service windows, the
//! service proxy) are in [`crate::app`].

pub mod machine;
pub mod models;
pub mod neon;
pub mod planner;
pub mod run;
pub mod state;
pub mod vars;

use olai_stack_host::{Error as HostError, Host};
use tauri::State;

use crate::AppState;

/// A host operation's result.
pub type HostResult<T> = Result<T, HostError>;

/// The app's host, or why there is none (the shared state didn't open).
pub(crate) fn host(state: &State<'_, AppState>) -> HostResult<Host> {
    Ok(state.runner.clone()?.host().clone())
}

/// Run `f`, a host operation that only touches the store (SQLite blocks), off the async
/// runtime's worker threads.
pub(crate) async fn blocking<T: Send + 'static>(
    state: &State<'_, AppState>,
    f: impl FnOnce(&Host) -> HostResult<T> + Send + 'static,
) -> HostResult<T> {
    let host = host(state)?;
    tauri::async_runtime::spawn_blocking(move || f(&host))
        .await
        .map_err(|e| HostError::Other {
            message: e.to_string(),
        })?
}
