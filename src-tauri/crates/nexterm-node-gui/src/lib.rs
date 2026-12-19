//! `nexterm-node-gui`: the remote node with a window and a tray icon (design 9.5, as a separate
//! program next to the `nexterm-node` command line). It shares the data directory, identity and
//! node ID with `nexterm-node`; [`node_ctl`] decides whether this process hosts the node or
//! watches a running `nexterm-node run` through its control endpoint.

pub mod node_ctl;
pub mod prefs;
pub mod toast;
#[cfg(windows)]
mod elevation;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nexterm_core::node::control::Request;
use nexterm_core::node::host::{ApprovalHook, ApprovalRequest, DeviceSummary, HostStatus, RelayState};
use nexterm_core::node::host_store::{default_data_dir, NodeConfig};
use nexterm_core::node::id::NodeId;
use serde::Serialize;
use serde_json::Value;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent, Wry};
use tauri_plugin_clipboard_manager::ClipboardExt;

use node_ctl::{Controller, Snapshot};
use prefs::Prefs;

/// How often the window's state is refreshed (and the `node-state` event sent when it changed).
const REFRESH: Duration = Duration::from_millis(1000);
/// A device that was away this long gets a "connected" toast again.
const TOAST_QUIET: Duration = Duration::from_secs(10 * 60);

struct TrayItems {
    copy_id: MenuItem<Wry>,
    code: MenuItem<Wry>,
    stop_share: MenuItem<Wry>,
    show: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

struct AppState {
    ctl: Arc<Controller>,
    #[cfg(windows)]
    run_level: Option<elevation::RunLevel>,
    prefs: Mutex<Prefs>,
    last: Mutex<Option<Snapshot>>,
    /// Device (or peer) -> when it was last connected, for the "connected" toast.
    seen: Mutex<HashMap<String, Instant>>,
    tray: Mutex<Option<TrayItems>>,
    quitting: AtomicBool,
}

type R<T> = Result<T, String>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Pure helpers (tested)

/// Tray tooltip: `Nexterm Node – 2 个连接`, or the relay state when nobody is connected.
pub fn tray_tooltip(snap: Option<&Snapshot>, en: bool) -> String {
    let Some(status) = snap.and_then(|s| s.status.as_ref()) else {
        return "Nexterm Node".into();
    };
    let n = status.sessions.len();
    if status.sessions.iter().flat_map(|s| &s.streams).any(|s| s.kind == "desktop") {
        return if en { "Nexterm Node – Sharing desktop" } else { "Nexterm Node – 正在共享桌面" }.into();
    }
    let tail = if n > 0 {
        if en {
            format!("{n} connection{}", if n == 1 { "" } else { "s" })
        } else {
            format!("{n} 个连接")
        }
    } else {
        match (&status.relay_state, en) {
            (RelayState::Online, false) => "在线".into(),
            (RelayState::Online, true) => "online".into(),
            (_, false) => "离线".into(),
            (_, true) => "offline".into(),
        }
    };
    format!("Nexterm Node – {tail}")
}

/// Sessions in `now` that were not in `before`: (key for the quiet period, label for the toast).
pub fn new_sessions(before: Option<&HostStatus>, now: &HostStatus) -> Vec<(String, String)> {
    let old: Vec<u64> = before.map(|b| b.sessions.iter().map(|s| s.id).collect()).unwrap_or_default();
    now.sessions
        .iter()
        .filter(|s| !old.contains(&s.id))
        .map(|s| {
            let key = s.device.clone().unwrap_or_else(|| format!("peer:{}", s.peer));
            let who = if s.device_name.is_empty() { s.peer.clone() } else { s.device_name.clone() };
            (key, who)
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// State refresh

fn display_id(snap: &Snapshot) -> Option<String> {
    let id = snap.status.as_ref()?.node_id.as_deref()?;
    NodeId::parse(id).ok().map(|i| i.display())
}

fn shared_desktop(snap: &Snapshot) -> Option<&str> {
    snap.status.as_ref()?.sessions.iter().flat_map(|s| &s.streams)
        .find(|s| s.kind == "desktop").map(|s| s.key.as_str())
}

fn tray_code(snap: &Snapshot) -> Option<&str> {
    let st = snap.status.as_ref()?;
    if st.pending.iter().any(|r| r.desktop.is_some())
        || shared_desktop(snap).is_some()
    {
        return None;
    }
    snap.code.as_deref()
}

fn update_tray(app: &AppHandle, snap: &Snapshot) {
    let en = lock(&app.state::<AppState>().prefs).english();
    #[cfg(windows)]
    if app.state::<AppState>().run_level == Some(elevation::RunLevel::Administrator) {
        if let Some(window) = app.get_webview_window("main") {
            let title = match (snap.mode, en) {
                ("host", true) => "Nexterm Node · Administrator",
                ("host", false) => "Nexterm Node · 管理员",
                _ => "Nexterm Node",
            };
            let _ = window.set_title(title);
        }
    }
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_tooltip(Some(tray_tooltip(Some(snap), en)));
    }
    if let Some(items) = &*lock(&app.state::<AppState>().tray) {
        let code = match (tray_code(snap), en) {
            (Some(c), false) => format!("一次性密码：{c}（点击复制）"),
            (Some(c), true) => format!("One-time password: {c} (click to copy)"),
            (None, false) => "一次性密码：不可用".into(),
            (None, true) => "One-time password: unavailable".into(),
        };
        let _ = items.code.set_text(code);
        let _ = items.code.set_enabled(tray_code(snap).is_some());
        let _ = items.stop_share.set_enabled(shared_desktop(snap).is_some());
        let _ = items.stop_share.set_text(if en { "Stop desktop sharing" } else { "停止共享桌面" });
        let id = display_id(snap);
        let _ = items.copy_id.set_text(match (&id, en) {
            (Some(id), false) => format!("复制 ID {id}"),
            (Some(id), true) => format!("Copy ID {id}"),
            (None, false) => "复制 ID".into(),
            (None, true) => "Copy ID".into(),
        });
        let _ = items.copy_id.set_enabled(id.is_some());
        let _ = items.show.set_text(if en { "Show window" } else { "显示窗口" });
        let _ = items.quit.set_text(if en { "Quit Nexterm Node" } else { "退出 Nexterm Node" });
    }
}

fn toast_new_devices(app: &AppHandle, before: Option<&Snapshot>, snap: &Snapshot) {
    let Some(now) = &snap.status else { return };
    let sharing = |s: &HostStatus| s.sessions.iter().flat_map(|session| &session.streams).any(|stream| stream.kind == "desktop");
    let active = sharing(now);
    if active != before.and_then(|b| b.status.as_ref()).is_some_and(sharing) {
        let en = lock(&app.state::<AppState>().prefs).english();
        let (title, body) = match (active, en) {
            (true, true) => ("Sharing desktop", "You can stop sharing in Nexterm Node."),
            (false, true) => ("Desktop sharing ended", "The desktop connection was closed."),
            (true, false) => ("正在共享桌面", "可随时通过 Nexterm Node 停止共享。"),
            (false, false) => ("已停止共享桌面", "本次桌面连接已关闭。"),
        };
        let _ = app.run_on_main_thread(move || toast::show(title, body));
    }
    let fresh = new_sessions(before.and_then(|b| b.status.as_ref()), now);
    if fresh.is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    let en = lock(&state.prefs).english();
    let mut seen = lock(&state.seen);
    for (key, who) in fresh {
        let quiet = seen.get(&key).is_none_or(|t| t.elapsed() >= TOAST_QUIET);
        seen.insert(key, Instant::now());
        if quiet {
            let (title, body) = if en {
                ("Device connected".to_string(), format!("{who} connected to this node"))
            } else {
                ("设备已连接".to_string(), format!("{who} 连接了本节点"))
            };
            let _ = app.run_on_main_thread(move || toast::show(&title, &body));
        }
    }
    // Devices still connected stay "recent".
    for s in &now.sessions {
        seen.insert(s.device.clone().unwrap_or_else(|| format!("peer:{}", s.peer)), Instant::now());
    }
}

/// Connections that started waiting for confirmation since the last snapshot.
pub fn new_pending(before: Option<&Snapshot>, now: &Snapshot) -> Vec<ApprovalRequest> {
    let old: Vec<u64> = before
        .and_then(|b| b.status.as_ref())
        .map(|s| s.pending.iter().map(|r| r.id).collect())
        .unwrap_or_default();
    now.status.as_ref().map(|s| s.pending.iter().filter(|r| !old.contains(&r.id)).cloned().collect()).unwrap_or_default()
}

/// "新连接需要确认": the dialog lives in the window (from the snapshot's `pending`), so bring the
/// window up and toast, whether this process hosts the node or watches `nexterm-node run`.
fn ask_new_pending(app: &AppHandle, before: Option<&Snapshot>, snap: &Snapshot) {
    let fresh = new_pending(before, snap);
    if fresh.is_empty() {
        return;
    }
    show_window(app);
    let en = lock(&app.state::<AppState>().prefs).english();
    for req in fresh {
        let who = if req.device_name.is_empty() { req.peer.clone() } else { req.device_name.clone() };
        let (title, body) = if let Some(access) = req.desktop {
            let title = if en { "Allow desktop sharing?" } else { "是否允许共享桌面？" };
            (title.to_string(), format!("{who} · {}", access.label(en)))
        } else if en {
            ("Allow this connection?".to_string(), format!("{who} wants to connect"))
        } else {
            ("是否允许连接？".to_string(), format!("{who} 请求连接本节点"))
        };
        let _ = app.run_on_main_thread(move || toast::show(&title, &body));
    }
}

/// Reads the state; emits `node-state`, updates the tray and toasts when it changed.
async fn push(app: &AppHandle) -> Snapshot {
    let state = app.state::<AppState>();
    let snap = state.ctl.snapshot().await;
    if state.quitting.load(Ordering::Acquire) {
        return snap;
    }
    let before = lock(&state.last).replace(snap.clone());
    if before.as_ref() != Some(&snap) {
        let _ = app.emit("node-state", &snap);
        update_tray(app, &snap);
        if before.is_some() {
            toast_new_devices(app, before.as_ref(), &snap);
        }
        ask_new_pending(app, before.as_ref(), &snap);
    }
    snap
}

/// The hosted node tells about a connection waiting for confirmation: refresh now instead of at
/// the next tick, so the dialog and the toast appear right away.
fn approval_hook(app: AppHandle) -> ApprovalHook {
    Arc::new(move |_req: ApprovalRequest| {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            push(&app).await;
        });
    })
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn quit(app: &AppHandle) {
    let state = app.state::<AppState>();
    if state.quitting.swap(true, Ordering::SeqCst) {
        return;
    }
    let ctl = state.ctl.clone();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        ctl.shutdown().await;
        app.exit(0);
    });
}

// ---------------------------------------------------------------------------------------------
// Commands

#[tauri::command]
async fn get_state(app: AppHandle) -> Snapshot {
    push(&app).await
}

/// First run: returns the node ID (3-3-4) once registered. `direct` is the LAN port, `None`: off.
#[tauri::command]
async fn setup_node(
    app: AppHandle,
    state: State<'_, AppState>,
    relay: String,
    token: String,
    name: String,
    direct: Option<u16>,
) -> R<String> {
    let res = state.ctl.setup(&relay, &token, &name, direct).await;
    push(&app).await;
    res
}

async fn exec(app: &AppHandle, req: Request) -> R<Value> {
    let res = app.state::<AppState>().ctl.command(req).await;
    push(app).await;
    res
}

#[tauri::command]
async fn rotate_code(app: AppHandle) -> R<Option<String>> {
    let v = exec(&app, Request::new("code_new")).await?;
    Ok(v.get("code").and_then(Value::as_str).map(str::to_string))
}

#[tauri::command]
async fn set_password(app: AppHandle, password: String, revoke_devices: bool) -> R<()> {
    nexterm_core::node::password::validate_permanent(&password)?;
    exec(&app, Request { password: Some(password), flag: revoke_devices, ..Request::new("password_set") }).await.map(|_| ())
}

#[tauri::command]
async fn clear_password(app: AppHandle) -> R<()> {
    exec(&app, Request::new("password_clear")).await.map(|_| ())
}

#[tauri::command]
async fn list_devices(state: State<'_, AppState>) -> R<Vec<DeviceSummary>> {
    state.ctl.devices().await
}

#[tauri::command]
async fn revoke_device(app: AppHandle, id: String) -> R<()> {
    exec(&app, Request { arg: Some(id), ..Request::new("revoke") }).await.map(|_| ())
}

#[tauri::command]
async fn revoke_all_devices(app: AppHandle) -> R<u64> {
    let v = exec(&app, Request::new("revoke_all")).await?;
    Ok(v.get("count").and_then(Value::as_u64).unwrap_or(0))
}

/// `target`: `<session>` or `<session>/<stream>` (as in the status), or a device ID.
#[tauri::command]
async fn kick(app: AppHandle, target: String) -> R<String> {
    let v = exec(&app, Request { arg: Some(target), ..Request::new("kill") }).await?;
    Ok(v.get("message").and_then(Value::as_str).unwrap_or_default().to_string())
}

#[tauri::command]
async fn reset_id(app: AppHandle) -> R<()> {
    exec(&app, Request::new("id_reset")).await.map(|_| ())
}

/// Saves `node.toml`; returns the rules the node ignores.
#[tauri::command]
async fn save_config(app: AppHandle, state: State<'_, AppState>, config: NodeConfig) -> R<Vec<String>> {
    let res = state.ctl.save_config(config).await;
    push(&app).await;
    res
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrefsView {
    #[serde(flatten)]
    prefs: Prefs,
    autostart: bool,
    #[cfg(windows)]
    run_level: Option<elevation::RunLevel>,
}

#[tauri::command]
fn get_prefs(state: State<'_, AppState>) -> PrefsView {
    PrefsView {
        prefs: lock(&state.prefs).clone(),
        autostart: prefs::autostart_enabled(),
        #[cfg(windows)]
        run_level: state.run_level,
    }
}

#[tauri::command]
fn save_prefs(app: AppHandle, state: State<'_, AppState>, prefs: Prefs, autostart: bool) -> R<()> {
    if autostart != prefs::autostart_enabled() {
        prefs::set_autostart(autostart)?;
    }
    prefs::save(state.ctl.dir(), &prefs)?;
    *lock(&state.prefs) = prefs.clone();
    if let Some(snap) = lock(&state.last).clone() {
        update_tray(&app, &snap);
    }
    Ok(())
}

/// The window's language (tray menu and toasts follow it).
#[tauri::command]
fn set_language(app: AppHandle, state: State<'_, AppState>, language: String) {
    let changed = {
        let mut p = lock(&state.prefs);
        let changed = p.language != language;
        p.language = language;
        if changed {
            let _ = prefs::save(state.ctl.dir(), &p);
        }
        changed
    };
    if changed {
        if let Some(snap) = lock(&state.last).clone() {
            update_tray(&app, &snap);
        }
    }
}

/// Answers a connection waiting for confirmation (hosted here or by `nexterm-node run`).
#[tauri::command]
async fn answer_approval(
    app: AppHandle,
    id: u64,
    allow: bool,
    desktop: Option<nexterm_core::node::desktop::Access>,
    expires_at: Option<u64>,
) -> R<()> {
    let cmd = if !allow { "deny" } else if desktop.is_some() { "approve_desktop" } else { "approve" };
    let req = Request { arg: Some(id.to_string()), desktop, expires_at, ..Request::new(cmd) };
    exec(&app, req).await.map(|_| ())
}

/// The newest `lines` lines of `node_audit.log`.
#[tauri::command]
async fn audit_log(state: State<'_, AppState>, lines: Option<usize>) -> R<Vec<String>> {
    let dir = state.ctl.dir().to_path_buf();
    let n = lines.unwrap_or(300).min(5000);
    tauri::async_runtime::spawn_blocking(move || node_ctl::audit_tail(&dir, n)).await.map_err(|e| e.to_string())
}

#[tauri::command]
fn quit_app(app: AppHandle) {
    quit(&app);
}

// ---------------------------------------------------------------------------------------------

fn data_dir_arg() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    args.find(|a| a == "--data-dir")?;
    args.next().map(PathBuf::from)
}

pub fn run() {
    // Let the old GUI exit before Tauri's single-instance plugin opens the window.
    #[cfg(windows)]
    if let Err(code) = elevation::before_start() {
        std::process::exit(code);
    }
    let minimized = std::env::args_os().any(|a| a == prefs::MINIMIZED_ARG);
    let dir = data_dir_arg().unwrap_or_else(default_data_dir);
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_window(app)))
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(tauri_plugin_window_state::StateFlags::SIZE | tauri_plugin_window_state::StateFlags::POSITION)
                .build(),
        )
        .setup(move |app| {
            let _ = std::fs::create_dir_all(&dir);
            toast::init(&dir);
            let prefs = prefs::load(&dir);
            app.manage(AppState {
                ctl: Controller::new(dir.clone()),
                #[cfg(windows)]
                run_level: elevation::run_level(),
                prefs: Mutex::new(prefs.clone()),
                last: Mutex::new(None),
                seen: Mutex::new(HashMap::new()),
                tray: Mutex::new(None),
                quitting: AtomicBool::new(false),
            });
            app.state::<AppState>().ctl.set_approval(Some(approval_hook(app.handle().clone())));

            let en = prefs.english();
            let show = MenuItem::with_id(app, "show", if en { "Show window" } else { "显示窗口" }, true, None::<&str>)?;
            let copy_id = MenuItem::with_id(app, "copy_id", if en { "Copy ID" } else { "复制 ID" }, false, None::<&str>)?;
            let code = MenuItem::with_id(app, "code", if en { "One-time password" } else { "一次性密码" }, false, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", if en { "Quit Nexterm Node" } else { "退出 Nexterm Node" }, true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let stop_share = MenuItem::with_id(app, "stop_share", if en { "Stop desktop sharing" } else { "停止共享桌面" }, false, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show, &copy_id, &code, &stop_share, &sep, &quit_item])?;
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip("Nexterm Node")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let snap = lock(&app.state::<AppState>().last).clone();
                    match event.id.as_ref() {
                        "show" => show_window(app),
                        "stop_share" => {
                            if let Some(target) = snap.as_ref().and_then(shared_desktop).map(str::to_owned) {
                                let app = app.clone();
                                tauri::async_runtime::spawn(async move {
                                    if kick(app.clone(), target).await.is_err() { show_window(&app); }
                                });
                            }
                        }
                        "copy_id" => {
                            if let Some(id) = snap.as_ref().and_then(display_id) {
                                let _ = app.clipboard().write_text(id.replace(' ', ""));
                            }
                        }
                        "code" => {
                            if let Some(c) = snap.as_ref().and_then(tray_code) {
                                let _ = app.clipboard().write_text(c.to_owned());
                            }
                        }
                        "quit" => quit(app),
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                        show_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            *lock(&app.state::<AppState>().tray) = Some(TrayItems { copy_id, code, stop_share, show, quit: quit_item });

            if !minimized {
                show_window(app.handle());
            }
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let ctl = handle.state::<AppState>().ctl.clone();
                if let Err(e) = ctl.start().await {
                    eprintln!("[node-gui] {e}");
                }
                while !handle.state::<AppState>().quitting.load(Ordering::Acquire) {
                    push(&handle).await;
                    tokio::time::sleep(REFRESH).await;
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                if lock(&state.prefs).close_to_tray && !state.quitting.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    api.prevent_close();
                    quit(app);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_state,
            setup_node,
            rotate_code,
            set_password,
            clear_password,
            list_devices,
            revoke_device,
            revoke_all_devices,
            kick,
            reset_id,
            save_config,
            get_prefs,
            #[cfg(windows)]
            elevation::restart_as_admin,
            save_prefs,
            set_language,
            answer_approval,
            audit_log,
            quit_app
        ])
        .run(tauri::generate_context!())
        .expect("error while running Nexterm Node");
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexterm_core::node::host::{AuthKind, DirectState, SessionStatus};

    fn status(sessions: Vec<SessionStatus>, relay: RelayState) -> HostStatus {
        HostStatus {
            node_id: Some("1234567890".into()),
            name: "n".into(),
            relay: "https://r".into(),
            relay_state: relay,
            direct: DirectState::Disabled,
            one_time_enabled: true,
            permanent_set: false,
            trusted_devices: 0,
            sessions,
            recent_failures: vec![],
            recent_failure_count: 0,
            pending: vec![],
        }
    }

    fn session(id: u64, device: Option<&str>, name: &str, peer: &str) -> SessionStatus {
        SessionStatus {
            id,
            auth: AuthKind::OneTime,
            device: device.map(String::from),
            device_name: name.into(),
            peer: peer.into(),
            since: 0,
            rtt_ms: None,
            streams: vec![],
        }
    }

    fn snap(st: HostStatus) -> Snapshot {
        Snapshot { mode: "host", data_dir: String::new(), status: Some(st), code: None, config: None, error: None }
    }

    #[test]
    fn tooltip() {
        assert_eq!(tray_tooltip(None, false), "Nexterm Node");
        assert_eq!(tray_tooltip(Some(&snap(status(vec![], RelayState::Online))), false), "Nexterm Node – 在线");
        assert_eq!(tray_tooltip(Some(&snap(status(vec![], RelayState::Connecting))), true), "Nexterm Node – offline");
        let two = status(vec![session(1, None, "", "a"), session(2, None, "", "b")], RelayState::Online);
        assert_eq!(tray_tooltip(Some(&snap(two.clone())), false), "Nexterm Node – 2 个连接");
        assert_eq!(tray_tooltip(Some(&snap(two)), true), "Nexterm Node – 2 connections");
        let one = status(vec![session(1, None, "", "a")], RelayState::Online);
        assert_eq!(tray_tooltip(Some(&snap(one)), true), "Nexterm Node – 1 connection");
    }

    #[test]
    fn new_session_detection() {
        let before = status(vec![session(1, None, "", "peer-1")], RelayState::Online);
        let now = status(
            vec![session(1, None, "", "peer-1"), session(2, Some("abcd"), "lab-pc", "peer-2"), session(3, None, "", "peer-3")],
            RelayState::Online,
        );
        assert_eq!(
            new_sessions(Some(&before), &now),
            vec![("abcd".to_string(), "lab-pc".to_string()), ("peer:peer-3".to_string(), "peer-3".to_string())]
        );
        assert_eq!(new_sessions(None, &before).len(), 1);
        assert!(new_sessions(Some(&now), &now).is_empty());
    }

    #[test]
    fn new_pending_detection() {
        use nexterm_core::node::host::ApprovalRequest;
        let req = |id: u64| ApprovalRequest {
            desktop: None,
            id,
            auth: AuthKind::OneTime,
            device: None,
            device_name: String::new(),
            peer: format!("peer-{id}"),
            expires_at: 0,
        };
        let with = |ids: &[u64]| {
            let mut st = status(vec![], RelayState::Online);
            st.pending = ids.iter().map(|&i| req(i)).collect();
            snap(st)
        };
        let ids = |v: Vec<ApprovalRequest>| v.into_iter().map(|r| r.id).collect::<Vec<_>>();
        assert_eq!(ids(new_pending(None, &with(&[1]))), vec![1]);
        assert_eq!(ids(new_pending(Some(&with(&[1])), &with(&[1, 2]))), vec![2]);
        assert!(new_pending(Some(&with(&[1, 2])), &with(&[2])).is_empty());
    }
}
