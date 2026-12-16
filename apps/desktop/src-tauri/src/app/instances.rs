//! The app's side of running environments: which instance is the current environment
//! (its services bound in the directory the proxy resolves, `environment-changed` telling
//! the UI), the launch's reconcile and the event watch, Stop on quit, the app's settings
//! (quit policy, one at a time, Neon targets), and the service UIs that open in a window of
//! their own or embedded in the main one. The host's own operations (start, stop, logs, …)
//! are [`crate::host_api`]'s commands, which call [`started`] and [`stopped`] here.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use olai_stack_host::Error as RunError;
use olai_stack_host::neon::NeonTarget;
use olai_stack_host::run::{CurrentEnvironment, InstanceChange, ReconcileReport};
use olai_stack_host::services::CurrentDirectory;
use serde::{Deserialize, Serialize};
use shell_core::instances::{Runner, ServiceUi};
use shell_core::settings::{QuitPolicy, Settings, SettingsFile};
use tauri::webview::{PageLoadEvent, PageLoadPayload, WebviewBuilder};
use tauri::{
    AppHandle, LogicalPosition, LogicalSize, Manager, Rect, State, WebviewUrl,
    WebviewWindowBuilder, WindowEvent,
};
use tauri_specta::Event;

use crate::{AppState, EnvironmentChanged};

/// How long to wait before following Docker's events again after the stream ended
/// (the daemon stopped, or wasn't up yet).
const EVENTS_RETRY: Duration = Duration::from_secs(5);

/// A container of an instance changed (any process's instance); the Run view
/// refreshes that workspace.
#[derive(Clone, Debug, Serialize, specta::Type, Event)]
#[serde(rename_all = "camelCase")]
pub struct InstanceChanged {
    pub change: InstanceChange,
}

/// An instance's service UI window closed: by hand, for its embed (Show here), or as
/// the instance stopped. The UI's pane shows it in place again.
#[derive(Clone, Debug, Serialize, specta::Type, Event)]
#[serde(rename_all = "camelCase")]
pub struct ServiceWindowClosed {
    pub instance: String,
    pub module: String,
}

/// The launch's reconcile finished ([`reconciled`] has its report).
#[derive(Clone, Debug, Serialize, specta::Type, Event)]
#[serde(rename_all = "camelCase")]
pub struct Reconciled {
    pub report: ReconcileReport,
}

/// The app's settings.
pub type SharedSettings = Arc<SettingsFile>;

/// Instances started from the app in this session: what Stop on quit stops.
pub type Started = Mutex<BTreeSet<String>>;

/// The service UIs open, in their own window or embedded in the main one, by webview
/// label (`svc-…` for a window, `emb-…` for an embed): the instance each shows.
pub type ServiceWindows = Mutex<std::collections::BTreeMap<String, String>>;

/// The page each service UI (by webview label) was asked to load, and whether its last
/// navigation finished. A page WebKit refuses (App Transport Security, a host that
/// doesn't answer) never finishes, so a blank embed shows as not loaded.
pub type Pages = Mutex<std::collections::BTreeMap<String, Page>>;

/// A service UI's page: see [`Pages`].
#[derive(Clone, Debug)]
pub struct Page {
    /// What it was asked to load. A webview whose navigation was refused has no URL
    /// of its own (wry's `url()` panics then), so this is what it reports until it loads.
    pub requested: String,
    pub loaded: bool,
}

/// Note that `label` is about to load `url`.
fn requested(state: &AppState, label: &str, url: &tauri::Url) {
    state.pages.lock().expect("pages lock").insert(
        label.to_owned(),
        Page {
            requested: url.to_string(),
            loaded: false,
        },
    );
}

/// The runner, or why there is none (the shared state didn't open).
pub type SharedRunner = Result<Arc<Runner>, RunError>;

/// The current environment, if any.
pub type Current = Mutex<Option<CurrentEnvironment>>;

fn announce(app: &AppHandle, current: Option<CurrentEnvironment>) {
    let _ = EnvironmentChanged::of(current).emit(app);
}

/// Remember the current instance (or that there is none) for the next launch.
fn remember(app: &AppHandle, instance: Option<String>) {
    let settings = app.state::<SharedSettings>();
    if let Err(e) = settings.update(|s| s.last_instance = instance) {
        eprintln!("{e}");
    }
}

/// Make `instance_id` the current environment: bind its gateway's services and the
/// functions of the Neon branch it runs on.
async fn make_current(
    app: &AppHandle,
    runner: &Runner,
    directory: &CurrentDirectory,
    current: &Current,
    instance_id: &str,
) -> Result<CurrentEnvironment, RunError> {
    let roots = runner
        .host()
        .service_roots(instance_id, &olai_stack_topology::Vantage::Host)?;
    let functions = runner.host().function_roots(instance_id).await?;
    let described = runner.host().instance(instance_id)?;
    directory
        .set_instance(&roots, &functions)
        .map_err(|e| RunError::Other {
            message: e.to_string(),
        })?;
    *current.lock().expect("current lock") = Some(described.clone());
    remember(app, Some(instance_id.to_owned()));
    announce(app, Some(described.clone()));
    Ok(described)
}

/// Follow Docker's events for every instance, for as long as the app runs, and
/// emit `instance-changed` for each; resume after the stream ends.
pub fn watch_instances(app: AppHandle, runner: &SharedRunner) {
    let Ok(runner) = runner.clone() else { return };
    tauri::async_runtime::spawn(async move {
        loop {
            if let Ok(changes) = runner.host().changes().await {
                let mut changes = Box::pin(changes);
                while let Some(change) = changes.next().await {
                    // An instance the CLI stopped: its token endpoint goes too.
                    if matches!(change.action.as_str(), "die" | "destroy") {
                        let _ = runner.host().prune_endpoints().await;
                    }
                    let _ = InstanceChanged { change }.emit(&app);
                }
            }
            tokio::time::sleep(EVENTS_RETRY).await;
        }
    });
}

/// At launch: match Docker against the store, then make the last current instance
/// current again if it still runs.
pub fn reconcile_at_launch(app: AppHandle, runner: &SharedRunner) {
    let Ok(runner) = runner.clone() else { return };
    tauri::async_runtime::spawn(async move {
        let report = match runner.host().reconcile().await {
            Ok(report) => report,
            Err(RunError::Unavailable { .. }) => ReconcileReport::default(),
            Err(e) => {
                eprintln!("reconcile: {e}");
                ReconcileReport::default()
            }
        };
        let state = app.state::<AppState>();
        *state.reconciled.lock().expect("reconciled lock") = Some(report.clone());
        let last = app.state::<SharedSettings>().get().last_instance;
        if let Some(last) = last {
            let none_yet = state.current.lock().expect("current lock").is_none();
            if none_yet && runner.host().is_running(&last).await.unwrap_or(false) {
                let _ = make_current(&app, &runner, &state.directory, &state.current, &last).await;
            }
        }
        let _ = Reconciled { report }.emit(&app);
    });
}

/// With Stop on quit: stop the instances started in this session, then exit. Returns
/// whether it took over the exit (the caller then prevents it).
pub fn stop_on_quit(app: &AppHandle) -> bool {
    let state = app.state::<AppState>();
    if app.state::<SharedSettings>().get().quit != QuitPolicy::Stop {
        return false;
    }
    let started: Vec<String> = std::mem::take(&mut *state.started.lock().expect("started lock"))
        .into_iter()
        .collect();
    let Ok(runner) = state.runner.clone() else {
        return false;
    };
    if started.is_empty() {
        return false;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for id in started {
            if runner.host().is_running(&id).await.unwrap_or(true)
                && let Err(e) = runner.host().stop_instance(&id).await
            {
                eprintln!("stopping {id} on quit: {e}");
            }
        }
        app.exit(0);
    });
    true
}

/// Make a running instance the current environment.
#[tauri::command]
#[specta::specta]
pub async fn use_instance(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
) -> Result<CurrentEnvironment, RunError> {
    let runner = state.runner.clone()?;
    make_current(&app, &runner, &state.directory, &state.current, &instance).await
}

/// The current environment, if any, with the key the UI remounts on: what
/// `environment-changed` carries, so the UI never builds a key itself.
#[tauri::command]
#[specta::specta]
pub fn current_environment(state: State<'_, AppState>) -> EnvironmentChanged {
    EnvironmentChanged::of(state.current.lock().expect("current lock").clone())
}

/// What the launch's reconcile found, once it ran (`reconciled` says when).
#[tauri::command]
#[specta::specta]
pub fn reconciled(state: State<'_, AppState>) -> Option<ReconcileReport> {
    state.reconciled.lock().expect("reconciled lock").clone()
}

/// The instance's service UIs with a session of their own (MLflow, Jaeger, marimo,
/// Omnigent), on its own host name: embedded in the main window, or in their own.
#[tauri::command]
#[specta::specta]
pub fn windowed_uis(
    state: State<'_, AppState>,
    instance: String,
) -> Result<Vec<ServiceUi>, RunError> {
    state.runner.clone()?.windowed_uis(&instance)
}

/// Open (or focus) the window of one service UI of the instance: a top-level webview
/// on `<host label>.localhost`, which keeps the UI's cookie session apart from other
/// instances'. It is a page of the service, not of the app: a remote origin, which
/// no capability lists under `remote`, so it gets no IPC access. A UI shows in one
/// place at a time: its embed, if any, closes (this is the embed's Pop out).
#[tauri::command]
#[specta::specta]
pub fn open_service_window(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
    module: String,
) -> Result<(), RunError> {
    let runner = state.runner.clone()?;
    let ui = service_ui(&runner, &instance, &module)?;
    close_webview(&app, &state, &embed_label(&instance, &module));
    let label = window_label(&instance, &module);
    if let Some(window) = app.get_webview_window(&label) {
        let _ = window.unminimize();
        return window.set_focus().map_err(other);
    }
    let title = match runner.host().instance(&instance)? {
        CurrentEnvironment::Instance {
            workspace,
            environment,
            revision,
            ..
        } => format!("{} · {workspace}/{environment} #{revision}", ui.name),
    };
    let url = ui.url.parse().map_err(other)?;
    requested(&state, &label, &url);
    let window = WebviewWindowBuilder::new(&app, &label, WebviewUrl::External(url))
        .on_page_load(|window, payload| track_load(window.app_handle(), window.label(), &payload))
        .title(title)
        .inner_size(1280.0, 860.0)
        .build()
        .map_err(other)?;
    // However it closes, forget it and tell the UI, whose pane would otherwise still
    // say it's open in its own window (#369).
    let closed = ServiceWindowClosed {
        instance: instance.clone(),
        module,
    };
    let (handle, window_label) = (app.clone(), label.clone());
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed) {
            let state = handle.state::<AppState>();
            state
                .windows
                .lock()
                .expect("windows lock")
                .remove(&window_label);
            state
                .pages
                .lock()
                .expect("pages lock")
                .remove(&window_label);
            let _ = closed.clone().emit(&handle);
        }
    });
    state
        .windows
        .lock()
        .expect("windows lock")
        .insert(label, instance);
    Ok(())
}

/// Where an embedded service UI sits in the main window: a rectangle of the main
/// webview's page, in whole CSS pixels (the window's logical pixels). The page doesn't
/// start at the window's top on macOS (see [`PageOrigin`]), so the host moves it there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct EmbedBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl EmbedBounds {
    /// The bounds as a rectangle of the window's content view, where a child webview's
    /// frame is, for a page starting at `origin` in it; or `None` for an empty area
    /// (nothing to show: a collapsed or not yet laid out tab).
    fn visible(self, origin: PageOrigin) -> Option<Rect> {
        (self.width > 0 && self.height > 0).then(|| Rect {
            position: LogicalPosition::new(
                f64::from(self.x) + origin.x,
                f64::from(self.y) + origin.y,
            )
            .into(),
            size: LogicalSize::new(self.width, self.height).into(),
        })
    }

    /// A logical rectangle of the content view, rounded to whole pixels: the reverse
    /// of [`visible`](Self::visible) from `origin`.
    fn of(position: LogicalPosition<f64>, size: LogicalSize<f64>, origin: PageOrigin) -> Self {
        EmbedBounds {
            x: (position.x - origin.x).round() as i32,
            y: (position.y - origin.y).round() as i32,
            width: size.width.round() as u32,
            height: size.height.round() as u32,
        }
    }
}

/// Where the main webview's page starts in the window's content view, in logical
/// pixels: what a child webview's frame (relative to the content view) adds to the
/// page's CSS pixels. On macOS tauri gives the window a full-size content view
/// (`TitleBarStyle::Visible`): the main webview fills it, title bar included, and
/// WebKit starts the page below the title bar, at the webview's safe area. So the
/// page's top is the title bar's height down (32 px on macOS 26), and an embed placed
/// at the page's coordinates sat that much too high, over its header (#366). Elsewhere
/// the page starts where the main webview does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PageOrigin {
    x: f64,
    y: f64,
}

impl PageOrigin {
    fn of_main(app: &AppHandle) -> Result<Self, RunError> {
        let main = app
            .get_webview(MAIN_WINDOW)
            .ok_or_else(|| RunError::Other {
                message: "the main window is gone".into(),
            })?;
        let scale = main.window().scale_factor().map_err(other)?;
        let at = main
            .bounds()
            .map_err(other)?
            .position
            .to_logical::<f64>(scale);
        let (left, top) = safe_area(&main);
        Ok(PageOrigin {
            x: at.x + left,
            y: at.y + top,
        })
    }
}

/// The main webview's safe area insets, left and top: where WebKit starts its page
/// under a full-size content view's title bar.
#[cfg(target_os = "macos")]
fn safe_area(main: &tauri::Webview) -> (f64, f64) {
    let (tx, rx) = std::sync::mpsc::channel();
    // On the main thread (a sync command) this runs right away; otherwise the event
    // loop runs it soon, as nothing here holds the main thread.
    let sent = main.with_webview(move |webview| {
        let view = webview.inner().cast::<objc2::runtime::AnyObject>();
        // SAFETY: `inner()` is the live WKWebView (an NSView), on the main thread, and
        // `safeAreaInsets` (macOS 11+) takes nothing and returns an NSEdgeInsets.
        let insets: objc2_foundation::NSEdgeInsets =
            unsafe { objc2::msg_send![&*view, safeAreaInsets] };
        let _ = tx.send((insets.left, insets.top));
    });
    match sent {
        Ok(()) => rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default(),
        Err(_) => (0.0, 0.0),
    }
}

#[cfg(not(target_os = "macos"))]
fn safe_area(_main: &tauri::Webview) -> (f64, f64) {
    (0.0, 0.0)
}

/// Whether service UIs can show inside the main window. Not on Linux: there tauri packs
/// a child webview into the window's `gtk::Box` beside the main one, where neither its
/// position nor its size can be set, so the UIs open in their own window instead.
#[tauri::command]
#[specta::specta]
pub fn service_embeds_supported() -> bool {
    EMBEDS_SUPPORTED
}

const EMBEDS_SUPPORTED: bool = !cfg!(target_os = "linux");

/// The host name [`host_labels_resolve`] looks up: a `<host label>.localhost` like the
/// service UIs' (`http://<host label>.localhost:<gateway port>/`), of no instance.
const LABEL_CHECK_HOST: &str = "luminescent-label-check.localhost";

/// Whether this machine resolves a `<host label>.localhost` name to the loopback
/// address, which every service UI's URL needs. macOS 26 does; macOS 15 doesn't, so
/// there the UIs can't load, in an embed or a window (#404). The smoke run skips its
/// probe embed where it doesn't. Off the main thread: it's a name lookup.
#[tauri::command]
#[specta::specta]
pub async fn host_labels_resolve() -> bool {
    tauri::async_runtime::spawn_blocking(|| resolves_to_loopback(LABEL_CHECK_HOST))
        .await
        .unwrap_or(false)
}

/// Whether `host` resolves, to a loopback address among others.
fn resolves_to_loopback(host: &str) -> bool {
    use std::net::ToSocketAddrs;
    (host, 0)
        .to_socket_addrs()
        .is_ok_and(|mut addrs| addrs.any(|a| a.ip().is_loopback()))
}

/// Show one service UI of the instance inside the main window, over `bounds` (the
/// tab's area), or hide it (`None`: the tab closed, or an overlay covers it). The
/// embed is a child webview of the main window: like the UI's own window, a
/// top-level page on `<host label>.localhost` (not a frame, so its cookies work),
/// a remote origin with no IPC access. Created on first use, then moved, shown and
/// hidden; a UI shows in one place at a time, so its window, if open, closes.
#[tauri::command]
#[specta::specta]
pub fn embed_service_ui(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
    module: String,
    bounds: Option<EmbedBounds>,
) -> Result<(), RunError> {
    place_embed(
        &app,
        &state,
        &embed_label(&instance, &module),
        bounds,
        || {
            let runner = state.runner.clone()?;
            let ui = service_ui(&runner, &instance, &module)?;
            close_webview(&app, &state, &window_label(&instance, &module));
            Ok((ui.url.parse().map_err(other)?, Some(instance.clone())))
        },
    )
}

/// Move, show or hide the embed labelled `label`, or create it over `bounds` from
/// what `create` gives: the URL it loads, and the instance it belongs to (`None`
/// for the smoke's probe, which no instance owns).
fn place_embed(
    app: &AppHandle,
    state: &AppState,
    label: &str,
    bounds: Option<EmbedBounds>,
    create: impl FnOnce() -> Result<(tauri::Url, Option<String>), RunError>,
) -> Result<(), RunError> {
    if !EMBEDS_SUPPORTED {
        return Err(RunError::Other {
            message: "service UIs open in their own window on this platform".into(),
        });
    }
    let existing = app.get_webview(label);
    let shown = bounds.filter(|b| b.width > 0 && b.height > 0);
    let rect = match shown {
        Some(b) => b.visible(PageOrigin::of_main(app)?),
        None => None,
    };
    let Some(rect) = rect else {
        if let Some(webview) = existing {
            webview.hide().map_err(other)?;
        }
        return Ok(());
    };
    if let Some(webview) = existing {
        webview.set_bounds(rect).map_err(other)?;
        return webview.show().map_err(other);
    }
    let (url, instance) = create()?;
    let main = app.get_window(MAIN_WINDOW).ok_or_else(|| RunError::Other {
        message: "the main window is gone".into(),
    })?;
    requested(state, label, &url);
    let builder =
        WebviewBuilder::new(label, WebviewUrl::External(url)).on_page_load(|webview, payload| {
            track_load(webview.app_handle(), webview.label(), &payload)
        });
    main.add_child(builder, rect.position, rect.size)
        .map_err(other)?;
    if let Some(instance) = instance {
        state
            .windows
            .lock()
            .expect("windows lock")
            .insert(label.to_owned(), instance);
    }
    Ok(())
}

/// Note whether the service UI labelled `label` has finished loading its page: a
/// navigation starting clears it, its finishing sets it.
fn track_load(app: &AppHandle, label: &str, payload: &PageLoadPayload<'_>) {
    let state = app.state::<AppState>();
    if let Some(page) = state.pages.lock().expect("pages lock").get_mut(label) {
        page.loaded = payload.event() == PageLoadEvent::Finished;
    }
}

/// An embedded service UI as the host placed it: what it loaded, where, and whether
/// its page finished loading (a page WebKit refuses never does: the embed is blank).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceEmbed {
    pub url: String,
    /// Where it is over the main webview's page, in its CSS pixels.
    pub bounds: EmbedBounds,
    pub loaded: bool,
    /// The native frames, in the window's content view: the embed's and the main
    /// webview's. The smoke checks the embed against the page's area from these, with
    /// the page's own viewport, so a wrong [`PageOrigin`] shows (`bounds` would match
    /// the area whatever the origin, being computed back from it).
    pub frame: EmbedBounds,
    pub main_frame: EmbedBounds,
}

/// The instance's embedded `module` UI, if one exists (shown or hidden): for the
/// smoke run, which checks the real webview against the tab's area.
#[tauri::command]
#[specta::specta]
pub fn service_embed(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
    module: String,
) -> Result<Option<ServiceEmbed>, RunError> {
    let label = embed_label(&instance, &module);
    let Some(webview) = app.get_webview(&label) else {
        return Ok(None);
    };
    let scale = webview.window().scale_factor().map_err(other)?;
    let frame = |rect: Rect, origin| {
        EmbedBounds::of(
            rect.position.to_logical::<f64>(scale),
            rect.size.to_logical::<f64>(scale),
            origin,
        )
    };
    let rect = webview.bounds().map_err(other)?;
    let main = app
        .get_webview(MAIN_WINDOW)
        .ok_or_else(|| RunError::Other {
            message: "the main window is gone".into(),
        })?;
    let main_rect = main.bounds().map_err(other)?;
    let origin = PageOrigin::of_main(&app)?;
    let page = state.pages.lock().expect("pages lock").get(&label).cloned();
    let loaded = page.as_ref().is_some_and(|p| p.loaded);
    // Only a loaded page's own URL (where it redirected to): a refused one has none.
    let url = match page {
        Some(page) if !page.loaded => page.requested,
        _ => webview.url().map_err(other)?.to_string(),
    };
    Ok(Some(ServiceEmbed {
        url,
        bounds: frame(rect, origin),
        loaded,
        frame: frame(rect, PageOrigin::default()),
        main_frame: frame(main_rect, PageOrigin::default()),
    }))
}

/// Close the instance's `module` window, as its close button does. Only under
/// `--smoke`.
#[tauri::command]
#[specta::specta]
pub fn smoke_close_service_window(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
    module: String,
) -> Result<(), RunError> {
    if !state.smoke {
        return Err(RunError::Other {
            message: "not running with --smoke".into(),
        });
    }
    let window = app
        .get_webview_window(&window_label(&instance, &module))
        .ok_or_else(|| RunError::Other {
            message: format!("no {module} window"),
        })?;
    window.close().map_err(other)
}

/// Resize the main window to `width`×`height` logical pixels, so the smoke checks that
/// an embed follows it. Only under `--smoke`.
#[tauri::command]
#[specta::specta]
pub fn smoke_resize_main(
    app: AppHandle,
    state: State<'_, AppState>,
    width: u32,
    height: u32,
) -> Result<(), RunError> {
    if !state.smoke {
        return Err(RunError::Other {
            message: "not running with --smoke".into(),
        });
    }
    let main = app.get_window(MAIN_WINDOW).ok_or_else(|| RunError::Other {
        message: "the main window is gone".into(),
    })?;
    main.set_size(LogicalSize::new(width, height))
        .map_err(other)
}

/// The probe page the smoke embeds where no instance runs (`scripts/smoke.sh` serves
/// it, on a host label of its own): `http://ll-smoke-probe.localhost:<port>/probe`.
const SMOKE_PROBE_VAR: &str = "LUMINESCENT_SMOKE_PROBE";

/// The instance and module [`service_embed`] finds the smoke's probe embed under.
pub const SMOKE_PROBE: (&str, &str) = ("smoke/probe", "probe");

/// The smoke run's probe embed: like [`embed_service_ui`], through the same code
/// path, but of the page `LUMINESCENT_SMOKE_PROBE` names, so the embed's placement and
/// load (App Transport Security on a plain-http `.localhost` host label) are checked
/// without a running instance. `close` removes it. Only under `--smoke`.
#[tauri::command]
#[specta::specta]
pub fn smoke_embed_probe(
    app: AppHandle,
    state: State<'_, AppState>,
    bounds: Option<EmbedBounds>,
    close: bool,
) -> Result<(), RunError> {
    if !state.smoke {
        return Err(RunError::Other {
            message: "not running with --smoke".into(),
        });
    }
    let label = embed_label(SMOKE_PROBE.0, SMOKE_PROBE.1);
    if close {
        if let Some(webview) = app.get_webview(&label) {
            webview.close().map_err(other)?;
        }
        state.pages.lock().expect("pages lock").remove(&label);
        return Ok(());
    }
    place_embed(&app, &state, &label, bounds, || {
        let url = std::env::var(SMOKE_PROBE_VAR).map_err(|_| RunError::Other {
            message: format!("{SMOKE_PROBE_VAR} is unset (run through just desktop-smoke)"),
        })?;
        Ok((url.parse().map_err(other)?, None))
    })
}

/// Whether the instance's `module` UI is open in its own window: for the smoke run,
/// which checks the window fallback where the host can't embed.
#[tauri::command]
#[specta::specta]
pub fn service_window(app: AppHandle, instance: String, module: String) -> bool {
    is_open(&app, &window_label(&instance, &module))
}

/// The cookies an embedded UI's page holds, by name: on its own host label, and
/// on another label at the same port (which must see none of them).
#[derive(Clone, Debug, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct EmbedCookies {
    pub own: Vec<String>,
    pub other_label: Vec<String>,
}

/// The smoke run's cookie probe of the instance's embedded `module` UI: with `set`,
/// its page first sets `ll_smoke_probe` from script. Then the cookie names its URL
/// has, and those of the same URL on another host label. Only under `--smoke`.
#[tauri::command]
#[specta::specta]
pub async fn smoke_embed_cookies(
    app: AppHandle,
    state: State<'_, AppState>,
    instance: String,
    module: String,
    set: bool,
) -> Result<EmbedCookies, RunError> {
    if !state.smoke {
        return Err(RunError::Other {
            message: "not running with --smoke".into(),
        });
    }
    let webview = app
        .get_webview(&embed_label(&instance, &module))
        .ok_or_else(|| RunError::Other {
            message: format!("no embedded {module} UI"),
        })?;
    if set {
        webview
            .eval("document.cookie = 'll_smoke_probe=1; path=/; max-age=3600'")
            .map_err(other)?;
    }
    let url = webview.url().map_err(other)?;
    let mut elsewhere = url.clone();
    elsewhere
        .set_host(Some("ll-smoke-other.localhost"))
        .map_err(other)?;
    let names = |url| -> Result<Vec<String>, RunError> {
        Ok(webview
            .cookies_for_url(url)
            .map_err(other)?
            .iter()
            .map(|c| c.name().to_owned())
            .collect())
    };
    Ok(EmbedCookies {
        own: names(url)?,
        other_label: names(elsewhere)?,
    })
}

/// The main window's label.
pub const MAIN_WINDOW: &str = "main";

/// Close every embedded service UI: the main page (re)loaded, so no tab shows one.
pub fn close_embeds(app: &AppHandle) {
    let state = app.state::<AppState>();
    let embeds: Vec<String> = {
        let windows = state.windows.lock().expect("windows lock");
        windows
            .keys()
            .filter(|l| l.starts_with(EMBED_PREFIX))
            .cloned()
            .collect()
    };
    for label in embeds {
        close_webview(app, &state, &label);
    }
}

/// The instance's UI of `module`.
fn service_ui(runner: &Runner, instance: &str, module: &str) -> Result<ServiceUi, RunError> {
    runner
        .windowed_uis(instance)?
        .into_iter()
        .find(|u| u.module_id == module)
        .ok_or_else(|| RunError::Other {
            message: format!("the instance has no {module} UI"),
        })
}

/// Close the service UI labelled `label`, a window or an embed, if it is open.
fn close_webview(app: &AppHandle, state: &AppState, label: &str) {
    if label.starts_with(EMBED_PREFIX) {
        if let Some(webview) = app.get_webview(label) {
            let _ = webview.close();
        }
    } else if let Some(window) = app.get_webview_window(label) {
        let _ = window.close();
    }
    state.windows.lock().expect("windows lock").remove(label);
    state.pages.lock().expect("pages lock").remove(label);
}

/// Whether the service UI labelled `label` is still open (a window can be closed by
/// hand).
fn is_open(app: &AppHandle, label: &str) -> bool {
    if label.starts_with(EMBED_PREFIX) {
        app.get_webview(label).is_some()
    } else {
        app.get_webview_window(label).is_some()
    }
}

fn other(e: impl std::fmt::Display) -> RunError {
    RunError::Other {
        message: e.to_string(),
    }
}

const WINDOW_PREFIX: &str = "svc-";

const EMBED_PREFIX: &str = "emb-";

/// `svc-<instance>-<module>`, in the characters a window label allows.
fn window_label(instance: &str, module: &str) -> String {
    ui_label(WINDOW_PREFIX, instance, module)
}

/// `emb-<instance>-<module>`, the label of the UI's embed.
fn embed_label(instance: &str, module: &str) -> String {
    ui_label(EMBED_PREFIX, instance, module)
}

fn ui_label(prefix: &str, instance: &str, module: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect()
    };
    format!("{prefix}{}-{}", clean(instance), clean(module))
}

/// Close the service windows and embeds of instances that no longer run (after a
/// stop, or a one-at-a-time start).
async fn close_stopped_windows(app: &AppHandle, runner: &Runner) {
    forget_stopped_engines(app, runner).await;
    let open: Vec<(String, String)> = {
        let state = app.state::<AppState>();
        let windows = state.windows.lock().expect("windows lock");
        windows
            .iter()
            .map(|(l, i)| (l.clone(), i.clone()))
            .collect()
    };
    for (label, instance) in open {
        let running = runner.host().is_running(&instance).await.unwrap_or(true);
        if !running || !is_open(app, &label) {
            close_webview(app, &app.state::<AppState>(), &label);
        }
    }
}

/// Drop the query engines of instances that no longer run (one stopped, or the
/// one-at-a-time switch stopped it).
async fn forget_stopped_engines(app: &AppHandle, runner: &Runner) {
    let _ = runner.host().prune_endpoints().await;
    let mut stopped = BTreeSet::new();
    for id in app.state::<AppState>().query.instances() {
        if !runner.host().is_running(&id).await.unwrap_or(true) {
            stopped.insert(id);
        }
    }
    if !stopped.is_empty() {
        app.state::<AppState>()
            .query
            .forget(|id| !stopped.contains(id));
    }
}

#[tauri::command]
#[specta::specta]
pub fn settings_get(settings: State<'_, SharedSettings>) -> Settings {
    settings.get()
}

/// Keep the app's instances running on quit, or stop them.
#[tauri::command]
#[specta::specta]
pub fn settings_set_quit(
    settings: State<'_, SharedSettings>,
    quit: QuitPolicy,
) -> Result<Settings, String> {
    settings.update(|s| s.quit = quit)
}

/// Start the workspace's environments one at a time, or side by side.
#[tauri::command]
#[specta::specta]
pub fn settings_set_one_at_a_time(
    settings: State<'_, SharedSettings>,
    workspace: String,
    on: bool,
) -> Result<Settings, String> {
    settings.update(|s| {
        if on {
            s.one_at_a_time.insert(workspace);
        } else {
            s.one_at_a_time.remove(&workspace);
        }
    })
}

/// Set (or clear) where an environment runs on Neon: what its next Start binds.
#[tauri::command]
#[specta::specta]
pub fn neon_target_set(
    settings: State<'_, SharedSettings>,
    environment: String,
    target: Option<NeonTarget>,
) -> Result<Settings, String> {
    settings.update(|s| match target {
        Some(target) => {
            s.neon_targets.insert(environment, target);
        }
        None => {
            s.neon_targets.remove(&environment);
        }
    })
}

/// The app's host on this machine (shell-core's [`Runner::open`]), or why there is none.
pub fn open_runner() -> SharedRunner {
    Runner::open(None).map(Arc::new)
}

/// After a host start: the session started `instance` (Stop on quit stops it), and it is the
/// current environment. A one-at-a-time start stopped the others: their windows close.
pub async fn started(
    app: &AppHandle,
    state: &AppState,
    runner: &Runner,
    instance: &str,
    one_at_a_time: bool,
) -> Result<(), RunError> {
    state
        .started
        .lock()
        .expect("started lock")
        .insert(instance.to_owned());
    make_current(app, runner, &state.directory, &state.current, instance).await?;
    if one_at_a_time {
        close_stopped_windows(app, runner).await;
    }
    Ok(())
}

/// After a host stop: close the windows of what no longer runs, and if `was_current` says
/// the current environment was stopped, there is none any more.
pub async fn stopped(
    app: &AppHandle,
    state: &AppState,
    runner: &Runner,
    was_current: impl Fn(&CurrentEnvironment) -> bool,
) {
    close_stopped_windows(app, runner).await;
    let cleared = {
        let mut current = state.current.lock().expect("current lock");
        if current.as_ref().is_some_and(&was_current) {
            *current = None;
            true
        } else {
            false
        }
    };
    if cleared {
        state.directory.clear();
        remember(app, None);
        announce(app, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localhost_resolves_to_loopback() {
        assert!(resolves_to_loopback("localhost"));
        assert!(resolves_to_loopback("127.0.0.1"));
        assert!(!resolves_to_loopback("luminescent-label-check.invalid"));
    }

    fn bounds(x: i32, y: i32, width: u32, height: u32) -> EmbedBounds {
        EmbedBounds {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn embed_bounds_are_a_logical_rectangle() {
        let rect = bounds(240, 73, 901, 600)
            .visible(PageOrigin::default())
            .expect("visible");
        assert_eq!(rect.position, LogicalPosition::new(240.0, 73.0).into());
        assert_eq!(rect.size, LogicalSize::new(901, 600).into());
    }

    #[test]
    fn a_page_below_the_title_bar_moves_the_embed_down_by_it() {
        // macOS 26: the main webview fills the full-size content view, and its page
        // starts below the 32 px title bar.
        let below = PageOrigin { x: 0.0, y: 32.0 };
        let rect = bounds(240, 73, 901, 600).visible(below).expect("visible");
        assert_eq!(rect.position, LogicalPosition::new(240.0, 105.0).into());
        assert_eq!(rect.size, LogicalSize::new(901, 600).into());
        // And back: the frame, over the page, is where it was asked for.
        let back = EmbedBounds::of(
            LogicalPosition::new(240.0, 105.0),
            LogicalSize::new(901.0, 600.0),
            below,
        );
        assert_eq!(back, bounds(240, 73, 901, 600));
    }

    #[test]
    fn an_empty_area_shows_nothing() {
        assert!(
            bounds(0, 0, 0, 600)
                .visible(PageOrigin::default())
                .is_none()
        );
        assert!(
            bounds(0, 0, 800, 0)
                .visible(PageOrigin::default())
                .is_none()
        );
    }

    #[test]
    fn a_ui_has_a_window_label_and_an_embed_label() {
        assert_eq!(
            window_label("local/dev#3", "mlflow"),
            "svc-local-dev-3-mlflow"
        );
        assert_eq!(
            embed_label("local/dev#3", "mlflow"),
            "emb-local-dev-3-mlflow"
        );
    }
}
