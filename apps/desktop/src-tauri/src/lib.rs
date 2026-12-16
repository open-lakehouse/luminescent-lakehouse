//! The Tauri layer of the desktop shell: window, commands and events over `shell-core`.
//!
//! Kept thin on purpose: anything testable without a webview lives in `shell-core`.

mod app;
mod host_api;
mod mcp_app;

use std::sync::Arc;
use std::time::Duration;

use app::{agent, instances, query, services, shell, workgraph_agents};
use host_api::{machine, models, neon, planner, state, vars};
use olai_stack_host::run::{CurrentEnvironment, ReconcileReport};
use olai_stack_host::services::{CurrentDirectory, Proxy, ServiceTokens, StaticDirectory};
use olai_stack_host::toolchain;
use serde::Serialize;
use shell_core::factory;
use shell_core::settings::SettingsFile;
use tauri::webview::PageLoadEvent;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use tauri_specta::{Builder, Event, collect_commands, collect_events};

/// How long a `--smoke` run may take before it counts as failed.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(90);
/// With `LUMINESCENT_SMOKE_DOCKER=start|resume` the smoke test also runs environments on
/// Docker (pulling images on a first run), so it gets longer.
const SMOKE_DOCKER_TIMEOUT: Duration = Duration::from_secs(900);
const SMOKE_DOCKER_VAR: &str = "LUMINESCENT_SMOKE_DOCKER";
/// With `LUMINESCENT_SMOKE_NEON=<branch>` the smoke test also starts an environment on that
/// Neon branch and checks its views show the branch's data (`just desktop-demo-seed`). Its
/// gateway runs on Docker, so it gets as long as the Docker phase.
const SMOKE_NEON_VAR: &str = "LUMINESCENT_SMOKE_NEON";
/// Knob overrides for the Docker smoke's environment, `module.knob=value,…` (e.g. a
/// local image when the registry can't be reached).
const SMOKE_KNOBS_VAR: &str = "LUMINESCENT_SMOKE_KNOBS";
/// The Unity Catalog implementation the Docker smoke runs: `unity-catalog-oss` (the
/// default) or `unity-catalog-rs`, which needs a keychain for its key.
const SMOKE_UC_VAR: &str = "LUMINESCENT_SMOKE_UC";
/// With `1`, the Docker smoke's second revision adds headwaters and checks the
/// Lineage view against it.
const SMOKE_LINEAGE_VAR: &str = "LUMINESCENT_SMOKE_LINEAGE";
/// `1`: the smoke checks the service UIs' webviews. Every run embeds a probe page
/// (`LUMINESCENT_SMOKE_PROBE`, `instances::smoke_embed_probe`) and checks it loaded where
/// its area is; the Docker smoke also adds MLflow to dev and checks its embed in dev's tab.
const SMOKE_UIS_VAR: &str = "LUMINESCENT_SMOKE_UIS";
/// Binds services to fixed URLs, for development and the smoke test, ahead of what the
/// current environment binds: `key=url[,key=url…]` (`StaticDirectory::parse`).
const SERVICES_VAR: &str = "LUMINESCENT_SERVICES";
/// Bearer tokens for remote services, until the shell signs in with Neon Auth:
/// `key=token[,key=token…]` (`ServiceTokens::parse`), e.g. a service account's `olk_` API
/// key for `unity-catalog` (docs/desktop.md).
const TOKENS_VAR: &str = "LUMINESCENT_SERVICE_TOKENS";
/// Where the app's settings live, instead of its data directory.
const SETTINGS_DIR_VAR: &str = "LUMINESCENT_SETTINGS_DIR";

/// Shared state behind the commands.
pub struct AppState {
    proxy: Proxy,
    inflight: services::Inflight,
    /// Log streams, by the UI's stream id, so the viewer can stop one.
    logs: services::Inflight,
    /// Started with `--smoke`: the UI runs its smoke checks and reports back.
    smoke: bool,
    /// The app's host (shell-core's `Runner`): trestle's shared state store
    /// (`$TRESTLE_HOME/state.db`, shared with the CLI), instances on Docker, Neon branches.
    runner: instances::SharedRunner,
    /// What the proxy resolves modules against: bound by hand, then the current
    /// environment's.
    directory: Arc<CurrentDirectory>,
    /// The current environment (a running instance or a Neon branch), if any.
    current: instances::Current,
    /// What the launch's reconcile found, once it ran.
    reconciled: std::sync::Mutex<Option<ReconcileReport>>,
    /// Instances started from the app in this session.
    started: instances::Started,
    /// The service UIs open, in windows or embedded.
    windows: instances::ServiceWindows,
    /// The pages they were asked to load, and whether each finished loading.
    pages: instances::Pages,
    /// The query engines of the instances queried, and the queries running (none
    /// without the `query` feature).
    query: query::QueryHost,
    /// The agent sessions on the instances' Omnigent: its client and the open
    /// subscriptions.
    agent: shell_core::agent::Agents,
}

/// The current environment changed (a started or chosen instance, a Neon branch, or
/// none after a stop); the UI rebinds its services, clears its query cache and remounts on `key`.
#[derive(Clone, Debug, Serialize, specta::Type, Event)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentChanged {
    pub key: String,
    pub current: Option<CurrentEnvironment>,
}

impl EnvironmentChanged {
    /// `current` with its key: one per instance or branch, `none` without one.
    pub fn of(current: Option<CurrentEnvironment>) -> Self {
        EnvironmentChanged {
            key: current
                .as_ref()
                .map_or_else(|| "none".into(), CurrentEnvironment::key),
            current,
        }
    }
}

/// The commands and events, for both the app and the bindings export.
pub fn specta_builder() -> Builder<tauri::Wry> {
    Builder::<tauri::Wry>::new()
        .commands(collect_commands![
            // The Host API's operations (docs/environment-host.md, "Host API").
            machine::doctor,
            machine::databricks_profiles,
            state::workspaces,
            state::create_workspace,
            state::workspace_snapshot,
            state::create_environment,
            state::delete_environment,
            state::set_selection,
            state::rename_environment,
            state::draft_release,
            state::set_release,
            state::revisions,
            state::revision,
            state::commit,
            state::import,
            state::export_workspace,
            state::export_revision,
            planner::catalog,
            planner::plan,
            planner::bundle,
            vars::vars,
            vars::set_vars,
            vars::unset_vars,
            vars::effective_view,
            host_api::run::workspace_run,
            host_api::run::start,
            host_api::run::stop_environment,
            host_api::run::stop_instance,
            host_api::run::logs,
            host_api::run::logs_stop,
            host_api::run::missing_secrets,
            host_api::run::neon_needs,
            host_api::run::connect_agent,
            neon::neon_projects,
            neon::neon_branches,
            neon::create_neon_branch,
            neon::delete_neon_branch,
            neon::reset_neon_branch,
            models::models,
            models::set_models,
            models::models_neon_gateway,
            // The app's own.
            shell::state_location,
            shell::pick_directory,
            shell::open_external,
            shell::smoke_report,
            services::list_services,
            services::service_fetch,
            services::service_fetch_cancel,
            instances::use_instance,
            instances::current_environment,
            instances::reconciled,
            instances::neon_target_set,
            instances::settings_get,
            instances::settings_set_quit,
            instances::settings_set_one_at_a_time,
            instances::windowed_uis,
            instances::open_service_window,
            instances::service_embeds_supported,
            instances::host_labels_resolve,
            instances::embed_service_ui,
            instances::service_embed,
            instances::service_window,
            instances::smoke_embed_cookies,
            instances::smoke_embed_probe,
            instances::smoke_resize_main,
            instances::smoke_close_service_window,
            workgraph_agents::agents_get,
            workgraph_agents::agents_enable,
            workgraph_agents::agents_disable,
            workgraph_agents::agents_rotate,
            workgraph_agents::agents_set_key,
            query::query_run,
            query::query_cancel,
            agent::agent_status,
            agent::session_create,
            agent::session_send,
            agent::session_interrupt,
            agent::session_subscribe,
            agent::session_unsubscribe,
        ])
        .events(collect_events![
            EnvironmentChanged,
            shell::StateChanged,
            instances::InstanceChanged,
            instances::ServiceWindowClosed,
            instances::Reconciled
        ])
}

/// Put the login shell's `PATH` ahead of the inherited one. Launched from the Finder, the app
/// has launchd's minimal `PATH`, without Homebrew, OrbStack or Docker Desktop.
fn adopt_login_shell_path() {
    let Some(login) = toolchain::login_shell_path() else {
        return;
    };
    let current = std::env::var("PATH").unwrap_or_default();
    // SAFETY: called first thing in `run`, before Tauri or any other thread starts.
    unsafe { std::env::set_var("PATH", toolchain::merge_path(&login, &current)) };
}

/// The stub directory (nothing is bound before instances exist, #18), unless
/// `LUMINESCENT_SERVICES` binds modules by hand. `LUMINESCENT_SERVICE_TOKENS` holds
/// the bearer tokens of remote ones. Also whether the reference factory runs in-process:
/// unless `factory` is bound by hand (docs/desktop.md, "Factory").
fn service_directory() -> (Arc<CurrentDirectory>, bool) {
    let overrides = match std::env::var(SERVICES_VAR) {
        Ok(spec) if !spec.trim().is_empty() => StaticDirectory::parse(&spec).unwrap_or_else(|e| {
            eprintln!("ignoring {SERVICES_VAR}: {e}");
            StaticDirectory::default()
        }),
        _ => StaticDirectory::default(),
    };
    let tokens = match std::env::var(TOKENS_VAR) {
        Ok(spec) if !spec.trim().is_empty() => ServiceTokens::parse(&spec).unwrap_or_else(|e| {
            eprintln!("ignoring {TOKENS_VAR}: {e}");
            ServiceTokens::default()
        }),
        _ => ServiceTokens::default(),
    };
    let in_process = factory::in_process(&overrides);
    (
        Arc::new(CurrentDirectory::new(overrides).with_tokens(tokens)),
        in_process,
    )
}

/// The proxy over `directory`, with the reference factory in-process when `factory` says so.
/// A factory that fails to build is left unbound (the Factory app says so).
fn service_proxy(directory: Arc<CurrentDirectory>, factory: bool) -> Proxy {
    let proxy = Proxy::new(directory);
    if !factory {
        return proxy;
    }
    match tauri::async_runtime::block_on(factory::reference()) {
        Ok(router) => proxy.with_in_process(factory::FACTORY, router),
        Err(e) => {
            eprintln!("the in-process factory is unavailable: {e}");
            proxy
        }
    }
}

pub fn run() {
    adopt_login_shell_path();
    let smoke = std::env::args().any(|arg| arg == "--smoke");
    let builder = specta_builder();
    let runner = instances::open_runner();
    let (directory, in_process_factory) = service_directory();
    let proxy = service_proxy(directory.clone(), in_process_factory);
    if let Err(e) = &runner {
        eprintln!("the shared state store is unavailable: {e}");
    }

    tauri::Builder::default()
        .manage(AppState {
            proxy,
            directory,
            current: Default::default(),
            reconciled: Default::default(),
            started: Default::default(),
            windows: Default::default(),
            pages: Default::default(),
            query: Default::default(),
            agent: Default::default(),
            inflight: Default::default(),
            logs: Default::default(),
            smoke,
            runner: runner.clone(),
        })
        .invoke_handler(builder.invoke_handler())
        // The MCP Apps sandbox proxy, on an origin of its own (src/mcp_app.rs).
        .register_asynchronous_uri_scheme_protocol(mcp_app::SCHEME, {
            let origins = mcp_app::parent_origins();
            move |_ctx, request, responder| {
                responder.respond(mcp_app::respond(&request, &origins, smoke));
            }
        })
        .setup(move |app| {
            builder.mount_events(app);
            // LUMINESCENT_SETTINGS_DIR keeps a smoke run off the user's settings.
            let settings_dir = match std::env::var_os(SETTINGS_DIR_VAR) {
                Some(dir) => dir.into(),
                None => app.path().app_data_dir()?,
            };
            app.manage::<instances::SharedSettings>(Arc::new(SettingsFile::load(&settings_dir)));
            shell::watch_state(app.handle().clone(), &runner);
            instances::watch_instances(app.handle().clone(), &runner);
            instances::reconcile_at_launch(app.handle().clone(), &runner);
            // The window is built here rather than in tauri.conf.json, so a smoke run can
            // flag itself to the UI before any script runs.
            let mut window =
                WebviewWindowBuilder::new(app, instances::MAIN_WINDOW, WebviewUrl::default())
                    // A (re)load starts with no tab open: no embedded service UI either.
                    .on_page_load(|window, payload| {
                        if payload.event() == PageLoadEvent::Started {
                            instances::close_embeds(window.app_handle());
                        }
                    })
                    .title("Luminescent Lakehouse")
                    .inner_size(1280.0, 820.0)
                    .min_inner_size(900.0, 600.0);
            if smoke {
                // `start` runs revisions side by side and leaves them running; `resume`
                // (a second launch) reconciles and stops them (scripts/smoke.sh runs both).
                let docker_phase = std::env::var(SMOKE_DOCKER_VAR)
                    .ok()
                    .filter(|p| p == "start" || p == "resume");
                let docker = docker_phase.is_some();
                let knobs = std::env::var(SMOKE_KNOBS_VAR).unwrap_or_default();
                let lineage = std::env::var(SMOKE_LINEAGE_VAR).is_ok_and(|v| v == "1");
                let uis = std::env::var(SMOKE_UIS_VAR).is_ok_and(|v| v == "1");
                let uc = std::env::var(SMOKE_UC_VAR)
                    .ok()
                    .filter(|m| !m.trim().is_empty());
                let neon = std::env::var(SMOKE_NEON_VAR)
                    .ok()
                    .filter(|b| !b.trim().is_empty());
                window = window.initialization_script(format!(
                    "window.__LL_SMOKE__ = true; window.__LL_SMOKE_DOCKER__ = {}; \
                     window.__LL_SMOKE_KNOBS__ = {}; window.__LL_SMOKE_LINEAGE__ = {lineage}; \
                     window.__LL_SMOKE_UIS__ = {uis}; \
                     window.__LL_SMOKE_NEON__ = {}; window.__LL_SMOKE_UC__ = {};",
                    serde_json::to_string(&docker_phase).expect("a string serializes"),
                    serde_json::to_string(&knobs).expect("a string serializes"),
                    serde_json::to_string(&neon).expect("a string serializes"),
                    serde_json::to_string(&uc).expect("a string serializes"),
                ));
                let timeout = if docker || neon.is_some() {
                    SMOKE_DOCKER_TIMEOUT
                } else {
                    SMOKE_TIMEOUT
                };
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(timeout);
                    eprintln!("smoke: FAIL no report within {}s", timeout.as_secs());
                    handle.exit(2);
                });
            }
            window.build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the desktop shell")
        .run(|app, event| {
            // Stop on quit: the exit waits for the stops (the second request goes through).
            if let tauri::RunEvent::ExitRequested { api, .. } = event
                && instances::stop_on_quit(app)
            {
                api.prevent_exit();
            }
        });
}

#[cfg(test)]
mod tests {
    /// Regenerates `src/host/bindings.ts`. CI runs the tests and fails if it changed.
    #[test]
    fn export_bindings() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/host/bindings.ts");
        super::specta_builder()
            .export(
                specta_typescript::Typescript::default()
                    .header("// Generated by src-tauri's `export_bindings` test; do not edit."),
                path,
            )
            .expect("export the TypeScript bindings");
    }
}
