//! The shell's own commands: where the store is, the native folder picker, links in the
//! system browser, the `state-changed` event, and the end of a `--smoke` run.

use futures::StreamExt;
use olai_stack_host::Error as HostError;
use olai_stack_host::state::WATCH_INTERVAL;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, State, WebviewWindow};
use tauri_specta::Event;

use crate::AppState;
use crate::app::instances::SharedRunner;

/// The shared state store changed (any process's write, the app's own included).
#[derive(Clone, Debug, Serialize, specta::Type, Event)]
pub struct StateChanged;

/// Emit `state-changed` whenever the store changes (the host's `state_changes` feed).
pub fn watch_state(app: AppHandle, runner: &SharedRunner) {
    let Ok(runner) = runner else { return };
    let changes = match runner.host().state_changes(WATCH_INTERVAL) {
        Ok(changes) => changes,
        Err(e) => {
            eprintln!("not watching the state store: {e}");
            return;
        }
    };
    tauri::async_runtime::spawn(async move {
        let mut changes = Box::pin(changes);
        while changes.next().await.is_some() {
            let _ = StateChanged.emit(&app);
        }
    });
}

/// Where the store is, for the UI to show (`$TRESTLE_HOME/state.db`).
#[tauri::command]
#[specta::specta]
pub fn state_location(state: State<'_, AppState>) -> Result<String, HostError> {
    Ok(state
        .runner
        .clone()?
        .host()
        .store()
        .path()
        .display()
        .to_string())
}

/// Ask for a directory with the native picker (a sheet on the window); `None` when
/// cancelled. The import and export commands take its path.
#[tauri::command]
#[specta::specta]
pub async fn pick_directory(window: WebviewWindow, title: String) -> Option<String> {
    rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_parent(&window)
        .pick_folder()
        .await
        .map(|dir| dir.path().display().to_string())
}

/// Open `url` in the system's browser: an MCP App's link (`ui/open-link`). Web links
/// only ([`shell_core::external::external_url`]).
#[tauri::command]
#[specta::specta]
pub fn open_external(url: String) -> Result<(), String> {
    let url = shell_core::external::external_url(&url)?;
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(target_os = "windows") {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    command
        .arg(url.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|mut child| {
            // Reap it: `open` and friends hand the URL over and exit.
            std::thread::spawn(move || child.wait());
        })
        .map_err(|e| format!("couldn't open the browser: {e}"))
}

/// What the in-app smoke test (`--smoke`) found.
#[derive(Debug, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SmokeReport {
    pub passed: Vec<String>,
    pub failures: Vec<String>,
}

/// End a `--smoke` run: print the report and exit 0 (all passed) or 1.
#[tauri::command]
#[specta::specta]
pub fn smoke_report(
    app: AppHandle,
    state: State<'_, AppState>,
    report: SmokeReport,
) -> Result<(), String> {
    if !state.smoke {
        return Err("not running with --smoke".into());
    }
    for check in &report.passed {
        println!("smoke: ok   {check}");
    }
    for failure in &report.failures {
        eprintln!("smoke: FAIL {failure}");
    }
    let code = i32::from(!report.failures.is_empty() || report.passed.is_empty());
    println!("smoke: {}", if code == 0 { "passed" } else { "failed" });
    app.exit(code);
    Ok(())
}
