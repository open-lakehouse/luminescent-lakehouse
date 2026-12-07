//! Running environments: start, stop, logs and status, on the `docker` the doctor finds,
//! shared with the `trestle` CLI. A start makes its instance the app's current environment,
//! and a stop of the current one clears it ([`crate::app::instances`]).

use futures::StreamExt;
use futures::future::{AbortHandle, Abortable};
use olai_stack_host::models::AgentConnect;
use olai_stack_host::neon::{BranchChoice, NeonNeeds, NeonTarget};
use olai_stack_host::run::{InstanceStatus, LogEntry, SecretNeeds, StartOptions, WorkspaceRun};
use olai_stack_runtime::LogOptions;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State};

use super::{HostResult, blocking, host};
use crate::AppState;
use crate::app::instances::{self as current, SharedSettings};

/// At most this many log lines go in one message on the channel.
const LOG_BATCH: usize = 500;

/// One message on an instance's log channel.
#[derive(Clone, Debug, Serialize, specta::Type)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LogMessage {
    Lines {
        lines: Vec<LogEntry>,
    },
    /// The containers stopped logging (they exited, or `follow` was off).
    End,
    Error {
        message: String,
    },
}

/// The workspace's environments with their instances and containers.
#[tauri::command]
#[specta::specta]
pub async fn workspace_run(
    state: State<'_, AppState>,
    workspace: String,
) -> HostResult<WorkspaceRun> {
    host(&state)?.workspace_run(&workspace).await
}

/// Start the environment's head revision, wait for it to be healthy, and make it the
/// current environment. One at a time when the workspace is set so (the app's settings);
/// on its Neon target, if it has one (`neon_target_set`), as `trestle up --neon-branch`
/// binds it. A target asking for a new branch becomes the branch made for it, so the next
/// Start reuses that.
#[tauri::command]
#[specta::specta]
pub async fn start(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: State<'_, SharedSettings>,
    environment: String,
) -> HostResult<InstanceStatus> {
    let runner = state.runner.clone()?;
    let host = runner.host();
    let workspace = host.workspace_of(&environment)?;
    let saved = settings.get();
    let one_at_a_time = saved.one_at_a_time.contains(&workspace);
    let target = saved.neon_targets.get(&environment).cloned();
    let opts = StartOptions {
        one_at_a_time,
        bind: target.clone(),
        ..StartOptions::default()
    };
    let started = host.start(&environment, opts).await?;
    for note in &started.notes {
        tracing::info!(env = %environment, "{note}");
    }
    let status = started.status;
    if let (Some(target), Some(bound)) = (&target, &status.branch)
        && matches!(target.branch, BranchChoice::New { .. })
        && let Err(e) = settings.update(|s| {
            s.neon_targets.insert(
                environment.clone(),
                NeonTarget {
                    project: target.project.clone(),
                    branch: BranchChoice::Existing {
                        branch: bound.name.clone(),
                    },
                },
            );
        })
    {
        eprintln!("{e}");
    }
    current::started(&app, &state, &runner, &status.id, one_at_a_time).await?;
    Ok(status)
}

/// Stop the environment's instances (data volumes kept). If the current environment was
/// one of them, there is none any more.
#[tauri::command]
#[specta::specta]
pub async fn stop_environment(
    app: AppHandle,
    state: State<'_, AppState>,
    environment: String,
) -> HostResult<()> {
    let runner = state.runner.clone()?;
    runner.host().stop_environment(&environment).await?;
    current::stopped(&app, &state, &runner, |c| c.is_instance_of(&environment)).await;
    Ok(())
}

/// Stop one instance (data volumes kept), e.g. one of two revisions running side by side.
/// If it was the current environment, there is none any more.
#[tauri::command]
#[specta::specta]
pub async fn stop_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
) -> HostResult<()> {
    let runner = state.runner.clone()?;
    runner.host().stop_instance(&instance).await?;
    current::stopped(&app, &state, &runner, |c| {
        c.key() == format!("instance:{instance}")
    })
    .await;
    Ok(())
}

/// Stream an instance's logs to `on_lines`: the last `tail` lines per service, then (with
/// `follow`) new ones as they come, in batches. Stops at the end, or on [`logs_stop`] with
/// the same `stream_id`.
#[tauri::command]
#[specta::specta]
pub async fn logs(
    state: State<'_, AppState>,
    stream_id: u32,
    instance: String,
    tail: Option<u32>,
    follow: bool,
    on_lines: Channel<LogMessage>,
) -> HostResult<()> {
    let opts = LogOptions {
        follow,
        tail,
        services: Vec::new(),
    };
    let lines = host(&state)?.logs(&instance, opts).await?;
    let (handle, registration) = AbortHandle::new_pair();
    let streams = state.logs.clone();
    streams.lock().expect("logs lock").insert(stream_id, handle);
    tauri::async_runtime::spawn(async move {
        let pump = async {
            let mut batches = Box::pin(lines.ready_chunks(LOG_BATCH));
            while let Some(batch) = batches.next().await {
                let mut lines = Vec::with_capacity(batch.len());
                for line in batch {
                    match line {
                        Ok(line) => lines.push(line),
                        Err(message) => {
                            let _ = on_lines.send(LogMessage::Error { message });
                            return;
                        }
                    }
                }
                // The webview is gone (or reloaded): stop reading.
                if on_lines.send(LogMessage::Lines { lines }).is_err() {
                    return;
                }
            }
            let _ = on_lines.send(LogMessage::End);
        };
        let _ = Abortable::new(pump, registration).await;
        streams.lock().expect("logs lock").remove(&stream_id);
    });
    Ok(())
}

/// Stop streaming the logs of `stream_id` (the viewer closed): [`logs`]'s other half.
#[tauri::command]
#[specta::specta]
pub fn logs_stop(state: State<'_, AppState>, stream_id: u32) {
    if let Some(handle) = state.logs.lock().expect("logs lock").remove(&stream_id) {
        handle.abort();
    }
}

/// The secrets the environment's head revision declares that nothing sets: what a Start
/// would fail on (`required`), and what it would leave out (`optional`).
#[tauri::command]
#[specta::specta]
pub async fn missing_secrets(
    state: State<'_, AppState>,
    environment: String,
) -> HostResult<SecretNeeds> {
    blocking(&state, move |h| h.missing_secrets(&environment)).await
}

/// What the environment's head revision needs of a Neon branch: whether Start asks for one.
#[tauri::command]
#[specta::specta]
pub async fn neon_needs(state: State<'_, AppState>, environment: String) -> HostResult<NeonNeeds> {
    blocking(&state, move |h| h.neon_needs(&environment)).await
}

/// How an agent on the laptop reaches the instance's MLflow AI Gateway (`None` without
/// MLflow, or before its tree is rendered): the MLflow tab's snippet.
#[tauri::command]
#[specta::specta]
pub async fn connect_agent(
    state: State<'_, AppState>,
    instance: String,
) -> HostResult<Option<AgentConnect>> {
    blocking(&state, move |h| h.connect_agent(&instance)).await
}
