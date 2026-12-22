//! RDP / VNC panes: the protocol runs here (IronRDP, vnc-rs), the pane only draws the
//! framebuffer it is sent (`frame.rs`) and returns keyboard and mouse input.
//!
//! One session per pane `instance_id`, like terminal connections. Connection state uses
//! the terminal's `terminal-state` event, so tabs show the same status dots, and the server
//! certificate (RDP) / jump host key prompts reuse the `host-key-prompt` round trip.

mod audio;
mod actions;
mod certs;
mod channel;
pub mod frame;
mod keyhook;
mod metrics;
pub mod mcp_keys;
pub mod mcp_view;
pub mod keymap;
pub(crate) mod console;
mod node;
#[cfg(all(test, windows))]
mod lab;
mod rdp;
mod vnc;

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use channel::ChannelSink;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::manager::TerminalSink;
use crate::models::{DesktopConfig, ProtocolType, SessionConfig};
use crate::net::BoxedStream;
use crate::ssh_conn::TunnelGuard;
use frame::FrameOut;

/// Input from the pane. Coordinates are remote desktop pixels.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum InputEvent {
    /// `code` is `KeyboardEvent.code`, `key` is `KeyboardEvent.key`.
    Key {
        code: String,
        #[serde(default)]
        key: String,
        down: bool,
    },
    /// Text committed by an input method (typed as Unicode characters).
    Text { text: String },
    Move { x: u16, y: u16 },
    /// `button` uses `MouseEvent.button` numbering: 0 left, 1 middle, 2 right, 3 back, 4 forward.
    Button { x: u16, y: u16, button: u8, down: bool },
    /// Wheel rotation in 1/120 notch units, positive = away from the user (up / right).
    Wheel {
        x: u16,
        y: u16,
        #[serde(default)]
        dx: i16,
        #[serde(default)]
        dy: i16,
    },
    /// The pane lost focus: lift every key and button still held.
    ReleaseAll,
    CtrlAltDel,
    /// VNC: local clipboard text for the server (RDP syncs the Windows clipboard itself).
    Clipboard { text: String },
}

/// A dynamic desktop target, in device pixels (100 = 96 DPI).
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct PaneSize {
    pub width: u16,
    pub height: u16,
    pub scale: u32,
}

impl PaneSize {
    fn bounded(self) -> Self {
        let (width, height) = clamp_size(u32::from(self.width), u32::from(self.height));
        Self { width, height, scale: self.scale.clamp(100, 500) }
    }
}

pub(crate) enum Control {
    Input(Vec<InputEvent>),
    /// Tag input to an authorised interval. Never replay a queued click after a pause.
    NodeInput { epoch: u64, events: Vec<InputEvent> },
    Tune(nexterm_core::node::desktop::Tuning),
    /// None cancels an outstanding debounce or fallback reconnect.
    Resize(Option<PaneSize>),
    /// MCP: have the server send what changed (`full`: the whole picture) even while the
    /// pane is behind or hidden (VNC only asks for updates while the pane keeps up; RDP
    /// pushes them anyway and ignores this).
    Refresh { full: bool },
    Close,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Priority {
    pub paused: bool,
    pub epoch: u64,
    pub media_epoch: u64,
    pub clipboard_sequence: u32,
}

impl Priority {
    fn suspended(&self) -> bool {
        self.media_epoch & 1 != 0
    }
}

/// Connection state of a desktop pane, as last reported by its session.
#[derive(Clone, Default)]
struct LiveState {
    volume: audio::PlaybackVolume,
    view_only: bool,
    actions: actions::Session,
    desktop_ctrl: Option<nexterm_core::node::stream::CtrlSender>,
    monitors: Option<nexterm_core::node::desktop::MonitorLayout>,
    status: String,
    error: Option<String>,
    /// Set while connected: a new id for every login, and a sender that is
    /// dropped (closing the linked terminal) when the login ends.
    login: Option<(uuid::Uuid, watch::Sender<()>)>,
}

impl LiveState {
    /// Only meaningful within this pane's current login and grant. A stale
    /// WebView IPC call or a multi-step action must never acquire a new turn.
    fn input_stamp(&self, priority: Priority) -> Option<String> {
        if self.view_only || priority.paused || priority.epoch == 0 {
            return None;
        }
        self.login.as_ref().map(|(id, _)| format!("{id}/{}", priority.epoch))
    }

    fn transition(&mut self, status: &str, message: &Option<String>) {
        if status != "connected" {
            self.login = None;
            self.actions = Default::default();
            self.desktop_ctrl = None;
            self.monitors = None;
        } else if self.login.is_none() {
            self.login = Some((uuid::Uuid::new_v4(), watch::channel(()).0));
        }
        self.status = status.into();
        self.error = if status == "error" { message.clone() } else { None };
    }
}

/// Ties a PowerShell tab to one RDP login and one remote host. The tab ends
/// when either changes; it is never restored or reconnected on its own.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct RdpTerminalLink {
    pub pane: String,
    pub connection: uuid::Uuid,
    pub console: uuid::Uuid,
}

impl RdpTerminalLink {
    /// The session id of the tab (`utils/rdpTerminal.ts`).
    pub fn session_id(&self) -> String {
        format!("{RDP_CONSOLE_PREFIX}{}", self.console)
    }

    /// The tab's session must be the one made for this link: never a local
    /// or node PowerShell under the same name.
    pub fn validate(&self, session: &SessionConfig) -> Result<(), String> {
        if session.protocol != ProtocolType::Powershell || session.node.is_some() || session.id != self.session_id() {
            return Err("关联终端与当前 RDP 会话不匹配".into());
        }
        Ok(())
    }
}

pub const RDP_CONSOLE_PREFIX: &str = "rdp-console:";

/// What a linked terminal tab needs from its RDP pane.
pub struct RdpParent {
    pub link: RdpTerminalLink,
    /// Changes or closes when the login ends.
    pub closed: watch::Receiver<()>,
    pub(crate) projection: console::Projection,
}

/// A desktop pane for MCP (`list_panes`, `request_control`).
#[derive(Debug, Clone)]
pub struct DesktopStatus {
    pub label: String,
    /// "rdp" | "vnc"
    pub protocol: &'static str,
    pub target: String,
    /// "connecting" | "connected" | "error" | "disconnected"
    pub status: String,
    pub error: Option<String>,
    /// VNC / Node view-only session: input is ignored.
    pub view_only: bool,
    pub(crate) input_stamp: Option<String>,
    pub width: u32,
    pub height: u32,
}

/// What a protocol task works with.
pub(crate) struct SessionCtx {
    /// Tauri allocates a new frame channel for each connection attempt.
    channel_id: u32,
    metrics: Arc<metrics::Metrics>,
    priority: watch::Sender<Priority>,
    console: console::Projection,
    pub instance_id: String,
    pub session: SessionConfig,
    pub desktop: DesktopConfig,
    pub frames: Arc<FrameOut>,
    pub sink: Arc<dyn TerminalSink>,
    /// Requested desktop size (device pixels) and scale.
    pub width: u16,
    pub height: u16,
    pub scale: u32,
    /// Set once the pane closed or reconnected: this session's last words would land on
    /// the new connection's status, so it stays quiet.
    pub superseded: Arc<AtomicBool>,
    live: Arc<Mutex<LiveState>>,
}

impl SessionCtx {
    fn metrics(&self) -> &Arc<metrics::Metrics> {
        &self.metrics
    }

    fn local_priority(&self) -> watch::Receiver<Priority> {
        self.priority.subscribe()
    }

    pub fn state(&self, status: &str, message: Option<String>) {
        if !self.superseded.load(Ordering::SeqCst) {
            {
                let mut live = lock(&self.live);
                live.transition(status, &message);
            }
            self.sink.emit_state(&self.instance_id, status, message);
        }
    }
}

struct Entry {
    channel_id: u32,
    priority: watch::Sender<Priority>,
    console: console::Projection,
    tx: mpsc::UnboundedSender<Control>,
    frames: Arc<FrameOut>,
    superseded: Arc<AtomicBool>,
    task: tauri::async_runtime::JoinHandle<()>,
    label: String,
    protocol: &'static str,
    target: String,
    node_desktop: bool,
    live: Arc<Mutex<LiveState>>,
    /// Latest dynamic target. Withhold it while another controller holds the pane.
    resize: PaneResize,
}

#[derive(Default)]
struct PaneResize {
    target: Option<PaneSize>,
    held: bool,
}

impl PaneResize {
    fn update(&mut self, size: Option<PaneSize>, hold: bool, tx: &mpsc::UnboundedSender<Control>) {
        let old = self.target.filter(|_| !self.held);
        self.target = size.map(PaneSize::bounded);
        self.held = hold;
        let next = self.target.filter(|_| !hold);
        if old != next {
            let _ = tx.send(Control::Resize(next));
        }
    }
}

impl Entry {
    fn status(&self) -> DesktopStatus {
        let live = lock(&self.live).clone();
        let (width, height) = self.frames.size();
        let priority = *self.priority.borrow();
        DesktopStatus {
            input_stamp: live.input_stamp(priority),
            label: self.label.clone(),
            protocol: self.protocol,
            target: self.target.clone(),
            status: live.status,
            error: live.error,
            view_only: live.view_only || (self.node_desktop && (priority.paused || !self.frames.painted())),
            width,
            height,
        }
    }
}

#[derive(Default)]
pub struct DesktopManager {
    sessions: Mutex<HashMap<String, Entry>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Desktop size a pane asks for: even width (RDP requires it), 200..=8192.
pub(crate) fn clamp_size(width: u32, height: u32) -> (u16, u16) {
    let w = (width.clamp(200, 8192) & !1) as u16;
    let h = height.clamp(200, 8192) as u16;
    (w, h)
}

impl DesktopManager {
    /// The console of a connected RDP pane.
    pub(crate) fn console(&self, pane: &str) -> Option<console::Projection> {
        lock(&self.sessions)
            .get(pane)
            .filter(|e| e.protocol == "rdp" && !e.node_desktop && lock(&e.live).login.is_some())
            .map(|e| e.console.clone())
    }

    /// The current login and host of an RDP pane, for a new linked tab.
    pub fn terminal_parent(&self, pane: &str) -> Result<RdpParent, String> {
        let sessions = lock(&self.sessions);
        let entry = sessions.get(pane).filter(|e| e.protocol == "rdp").ok_or("找不到 RDP 窗格")?;
        if entry.node_desktop {
            return Err("请使用节点自身的 PowerShell 会话".into());
        }
        let live = lock(&entry.live);
        let (connection, login) = live.login.as_ref().ok_or("RDP 尚未连接或已断开")?;
        Ok(RdpParent {
            link: RdpTerminalLink { pane: pane.into(), connection: *connection, console: entry.console.instance()? },
            closed: login.subscribe(),
            projection: entry.console.clone(),
        })
    }

    /// Like [`Self::terminal_parent`], but only if both still match `link`.
    pub(crate) fn linked_parent(&self, link: &RdpTerminalLink) -> Result<RdpParent, String> {
        let parent = self.terminal_parent(&link.pane)?;
        if &parent.link != link {
            return Err("RDP 或 PowerShell 已重新连接，请从远程桌面重新关联".into());
        }
        Ok(parent)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn connect(
        &self,
        instance_id: String,
        session: SessionConfig,
        width: u32,
        height: u32,
        scale: u32,
        initial_volume: u8,
        window: tauri::WebviewWindow,
        channel: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
        shared_buffers: bool,
        sink: Arc<dyn TerminalSink>,
    ) -> Result<()> {
        if !session.protocol.is_desktop() {
            anyhow::bail!("不是远程桌面会话");
        }
        let node_desktop = session.node_desktop();
        if node_desktop {
            node::request(&session)?;
        } else if session.host.trim().is_empty() {
            anyhow::bail!("未设置主机地址");
        }
        self.disconnect(&instance_id);
        let desktop = session.desktop.clone().unwrap_or_default();
        if session.protocol == ProtocolType::Vnc {
            metrics::settings(&desktop).validate()?;
        }
        // Start an ordinary RDP login at the pane's actual size, including for
        // legacy fixed-size profiles. Shared desktops negotiate their own size.
        let (width, height) = clamp_size(width, height);
        let channel_id = channel.id();
        let frames = Arc::new(FrameOut::new(Box::new(ChannelSink::new(window, channel, shared_buffers))));
        let (tx, rx) = mpsc::unbounded_channel();
        let protocol = session.protocol.clone();
        let superseded = Arc::new(AtomicBool::new(false));
        let is_rdp = protocol == ProtocolType::Rdp;
        let label = session.label.clone();
        let target = if node_desktop {
            format!("node:{}", session.node.as_deref().unwrap_or_default())
        } else {
            format!("{}:{}", session.host.trim(), session.port)
        };
        let volume = audio::PlaybackVolume::default();
        volume.set_local(initial_volume);
        let live = Arc::new(Mutex::new(LiveState {
            volume,
            status: "connecting".into(),
            view_only: node_desktop || (!is_rdp && desktop.view_only),
            ..Default::default()
        }));
        let console = console::Projection::default();
        let priority = watch::channel(Priority { paused: node_desktop, ..Default::default() }).0;
        let mut ctx = SessionCtx {
            channel_id,
            metrics: Default::default(),
            priority: priority.clone(),
            console: console.clone(),
            instance_id: instance_id.clone(),
            session,
            desktop,
            frames: Arc::clone(&frames),
            sink,
            width,
            height,
            scale: scale.clamp(100, 500),
            superseded: Arc::clone(&superseded),
            live: Arc::clone(&live),
        };
        keyhook::retarget(&instance_id, &tx, node_desktop.then(|| priority.subscribe()));
        let task = tauri::async_runtime::spawn(async move {
            ctx.state("connecting", None);
            let report = metrics::reporter(&ctx);
            let session: BoxFuture<'_, Result<()>> = match protocol {
                ProtocolType::Rdp => Box::pin(rdp::run(&mut ctx, rx)),
                _ => Box::pin(vnc::run(&ctx, rx)),
            };
            let result = tokio::select! {
                result = session => result,
                _ = report, if !node_desktop => unreachable!("metrics reporter never completes"),
            };
            ctx.console.stop();
            match result {
                Ok(()) => ctx.state("disconnected", None),
                Err(err) => ctx.state("error", Some(format!("{err:#}"))),
            }
            ctx.frames.finish();
        });
        let entry = Entry {
            channel_id,
            priority,
            console,
            tx,
            frames,
            superseded,
            task,
            label,
            protocol: if is_rdp { "rdp" } else { "vnc" },
            target,
            node_desktop,
            live,
            resize: PaneResize::default(),
        };
        lock(&self.sessions).insert(instance_id, entry);
        Ok(())
    }

    pub fn input(&self, instance_id: &str, events: Vec<InputEvent>) {
        let _ = self.input_at(instance_id, events, None);
    }

    pub(crate) fn input_at(&self, instance_id: &str, events: Vec<InputEvent>, stamp: Option<&str>) -> bool {
        let sessions = lock(&self.sessions);
        let Some(e) = sessions.get(instance_id) else { return false };
        let live = lock(&e.live);
        if live.view_only {
            return false;
        }
        if !e.node_desktop {
            return stamp.is_none() && e.tx.send(Control::Input(events)).is_ok();
        }
        let state = *e.priority.borrow();
        let release = events.iter().all(|ev| matches!(ev, InputEvent::ReleaseAll));
        if state.paused || (!release && (!e.frames.painted() || stamp.is_none()))
            || (stamp.is_some() && stamp != live.input_stamp(state).as_deref()) {
            return false;
        }
        e.tx.send(Control::NodeInput { epoch: state.epoch, events }).is_ok()
    }

    /// This only changes local playback. It works in view-only mode, too.
    pub fn volume(&self, id: &str, volume: u8) -> Result<(), String> {
        if volume > 100 {
            return Err("音量超出范围".into());
        }
        let sessions = lock(&self.sessions);
        let entry = sessions.get(id).ok_or("桌面已关闭")?;
        if entry.protocol != "rdp" {
            return Err("此会话不支持音频".into());
        }
        lock(&entry.live).volume.set_local(volume);
        Ok(())
    }

    pub fn select_monitor(&self, id: &str, revision: u32, monitor_id: u32) -> Result<(), String> {
        use nexterm_core::node::{desktop::MonitorChoice, proto::Ctrl};
        let sessions = lock(&self.sessions);
        let entry = sessions.get(id).ok_or("桌面已关闭")?;
        let live = lock(&entry.live);
        if !entry.node_desktop || live.status != "connected" {
            return Err("节点桌面尚未连接".into());
        }
        let layout = live.monitors.as_ref().ok_or("节点尚未报告显示器布局")?;
        if layout.revision != revision || !layout.includes(monitor_id) {
            return Err("显示器布局已更改，请重新选择".into());
        }
        if layout.selected == monitor_id {
            return Ok(());
        }
        let ctrl = live.desktop_ctrl.as_ref().ok_or("节点桌面已断开")?;
        ctrl.send(&Ctrl::DesktopMonitor { choice: MonitorChoice { revision, monitor_id } })
            .map_err(|e| e.to_string())
    }

    pub fn tune(&self, id: &str, tuning: nexterm_core::node::desktop::Tuning) -> Result<(), String> {
        tuning.validate().map_err(|e| e.to_string())?;
        let sessions = lock(&self.sessions);
        let entry = sessions.get(id).ok_or("桌面已关闭")?;
        if entry.protocol == "vnc" {
            if lock(&entry.live).status != "connected" {
                return Err("VNC 尚未连接".into());
            }
            return entry.tx.send(Control::Tune(tuning)).map_err(|_| "VNC 已断开".into());
        }
        if !entry.node_desktop {
            return Err("普通 RDP 的画质预设需要重新连接才能生效".into());
        }
        let ctrl = lock(&entry.live).desktop_ctrl.clone().ok_or("节点桌面尚未连接")?;
        ctrl.send(&nexterm_core::node::proto::Ctrl::DesktopQuality { tuning }).map_err(|e| e.to_string())
    }

    /// Switch to local scaling with None, or follow a requested device-pixel size.
    pub fn resize(&self, instance_id: &str, size: Option<PaneSize>, hold: bool) {
        if let Some(e) = lock(&self.sessions).get_mut(instance_id) {
            if !e.node_desktop && !(e.protocol == "vnc" && lock(&e.live).view_only) {
                e.resize.update(size, hold, &e.tx);
            }
        }
    }

    /// An MCP agent took the pane: stop taking the user's Windows keys for it and lift
    /// whatever the user still held.
    pub fn agent_took(&self, instance_id: &str) {
        keyhook::release(instance_id);
        if let Some(e) = lock(&self.sessions).get_mut(instance_id) {
            e.resize.update(e.resize.target, true, &e.tx);
        }
        self.input(instance_id, vec![InputEvent::ReleaseAll]);
    }

    /// The agent gave the pane back (or was paused): lift what it held and follow the
    /// pane's size again.
    pub fn agent_left(&self, instance_id: &str) {
        let mut sessions = lock(&self.sessions);
        let Some(e) = sessions.get_mut(instance_id) else {
            return;
        };
        let _ = e.tx.send(Control::Input(vec![InputEvent::ReleaseAll]));
        e.resize.update(e.resize.target, false, &e.tx);
    }

    /// Ask the server for new pixels now (see [`Control::Refresh`]).
    pub fn refresh(&self, instance_id: &str, full: bool) {
        if let Some(e) = lock(&self.sessions).get(instance_id) {
            let _ = e.tx.send(Control::Refresh { full });
        }
    }

    pub fn frames(&self, instance_id: &str) -> Option<Arc<FrameOut>> {
        lock(&self.sessions).get(instance_id).map(|e| Arc::clone(&e.frames))
    }

    pub fn status(&self, instance_id: &str) -> Option<DesktopStatus> {
        lock(&self.sessions).get(instance_id).map(Entry::status)
    }

    pub fn statuses(&self) -> Vec<(String, DesktopStatus)> {
        lock(&self.sessions).iter().map(|(id, e)| (id.clone(), e.status())).collect()
    }

    /// Windows key combinations (Win+X, Alt+Tab, ...) go to this pane's session while `on`
    /// and its window (`hwnd`) is in front; see `keyhook.rs`.
    pub fn capture_keys(&self, instance_id: &str, hwnd: isize, on: bool) {
        if !on {
            keyhook::release(instance_id);
            return;
        }
        let sessions = lock(&self.sessions);
        if let Some(e) = sessions.get(instance_id)
            .filter(|e| !lock(&e.live).view_only && (!e.node_desktop || (!e.priority.borrow().paused && e.frames.painted()))) {
            keyhook::capture(instance_id, hwnd, e.tx.clone(), e.node_desktop.then(|| e.priority.subscribe()));
        }
    }

    fn channel_frames(&self, instance_id: &str, channel_id: u32) -> Option<Arc<FrameOut>> {
        // A freshly reconnected pane can reuse both its ID and its batch numbers.
        lock(&self.sessions).get(instance_id)
            .filter(|e| e.channel_id == channel_id && !e.superseded.load(Ordering::Acquire)
                && lock(&e.live).status == "connected")
            .map(|e| Arc::clone(&e.frames))
    }

    pub(crate) fn webview_frames(&self, instance_id: &str, channel_id: u32, owner: &str) -> Option<Arc<FrameOut>> {
        self.channel_frames(instance_id, channel_id).filter(|frames| frames.owned_by(owner))
    }

    #[cfg(all(test, windows))]
    fn ack(&self, instance_id: &str, channel_id: u32, seq: u32) {
        if let Some(f) = self.channel_frames(instance_id, channel_id) {
            f.ack(seq);
        }
    }

    /// Ask the session to sign off, and stop it for good shortly after.
    pub fn disconnect(&self, instance_id: &str) {
        keyhook::release(instance_id);
        let Some(entry) = lock(&self.sessions).remove(instance_id) else {
            return;
        };
        entry.superseded.store(true, Ordering::SeqCst);
        let desktop_ctrl = {
            let mut live = lock(&entry.live);
            live.login = None;
            live.actions = Default::default();
            live.desktop_ctrl.take()
        };
        entry.console.stop();
        if entry.node_desktop {
            // Drop queued desktop data and input. The worker will release
            // held keys and buttons, even if no RDP logoff can be delivered.
            if let Some(ctrl) = desktop_ctrl {
                ctrl.abort("已停止共享桌面");
            }
            entry.task.abort();
            return;
        }
        let _ = entry.tx.send(Control::Close);
        let task = entry.task;
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            task.abort();
        });
    }

    pub fn disconnect_all(&self) {
        let ids: Vec<String> = lock(&self.sessions).keys().cloned().collect();
        for id in ids {
            self.disconnect(&id);
        }
    }
}

/// A byte stream made `Sync` (IronRDP and vnc-rs require it; SSH channels, proxy pipes and
/// TLS streams are only `Send`). Access is always through `&mut`, so the mutex is never
/// actually locked.
pub(crate) struct SyncIo<T>(Mutex<T>);

pub(crate) type SyncStream = SyncIo<BoxedStream>;

impl<T> SyncIo<T> {
    pub fn new(inner: T) -> Self {
        Self(Mutex::new(inner))
    }
}

impl<T: Unpin> SyncIo<T> {
    fn inner(self: Pin<&mut Self>) -> Pin<&mut T> {
        let stream = self.get_mut().0.get_mut().unwrap_or_else(|e| e.into_inner());
        Pin::new(stream)
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for SyncIo<T> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        self.inner().poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for SyncIo<T> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.inner().poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.inner().poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        self.inner().poll_shutdown(cx)
    }
}

/// Connect to the session's host: through the saved SSH session it goes through (`via.rs`),
/// through its SSH jump host when one is enabled, else directly, through its remote node or
/// its SOCKS / HTTP proxy. The tunnel guard keeps the SSH connection in use.
///
/// Boxed as `dyn Future + Send`: rustc cannot otherwise prove the spawned session future
/// `Send` through these borrowing async calls ("Send is not general enough").
pub(crate) fn open_stream(ctx: &SessionCtx) -> BoxFuture<'_, Result<(SyncStream, Option<TunnelGuard>)>> {
    Box::pin(async move {
        let s = &ctx.session;
        if let Some(via) = s.via_session() {
            let link = crate::via::connect(&ctx.instance_id, via, &ctx.sink).await?;
            let stream = link
                .open(s.host.trim(), s.port)
                .await
                .with_context(|| format!("无法连接到 {}:{}", s.host.trim(), s.port))?;
            return Ok((ctx.metrics().stream(stream), Some(TunnelGuard::via(link))));
        }
        let proxy = s.proxy.as_ref().filter(|p| crate::net::is_enabled(p));
        anyhow::ensure!(s.proxy_profile_id.is_none() || proxy.is_some(), "会话引用的代理配置不可用。连接已取消。");
        let with_proxy_context = |e: anyhow::Error| {
            match proxy {
                Some(p) => e.context(format!("无法通过代理 {}:{} 建立连接", p.host, p.port)),
                None => e,
            }
        };
        let jump = s.jump_host.as_ref().filter(|j| j.enabled && !j.host.trim().is_empty());
        if let Some(jump) = jump {
            let tunnel: BoxFuture<'_, _> = Box::pin(crate::ssh_conn::jump_tunnel(&ctx.instance_id, s, jump, &ctx.sink));
            let (stream, guard) = tunnel.await.map_err(with_proxy_context)?;
            return Ok((ctx.metrics().stream(stream), Some(guard)));
        }
        let connect: BoxFuture<'_, _> = match crate::node_manager::session_node(s) {
            // Through a remote node: its machine dials the desktop.
            Some(node) => {
                let node = node.to_string();
                Box::pin(async move {
                    crate::node_manager::route(&node)?.open_tcp(&node, s.host.trim(), s.port, proxy, Duration::from_secs(20)).await
                })
            }
            None => Box::pin(async {
                let tcp = crate::net::connect_tcp(s.host.trim(), s.port, proxy, Duration::from_secs(20)).await?;
                Ok(Box::new(tcp) as BoxedStream)
            }),
        };
        let stream = connect.await
            .with_context(|| format!("无法连接到 {}:{}", s.host.trim(), s.port))
            .map_err(with_proxy_context)?;
        Ok((ctx.metrics().stream(stream), None))
    })
}

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_target_is_cancelled_when_held_and_only_the_latest_choice_survives() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut pane = PaneResize::default();
        let a = PaneSize { width: 1281, height: 720, scale: 125 };
        let b = PaneSize { width: 1440, height: 900, scale: 150 };
        pane.update(Some(a), false, &tx);
        assert!(matches!(rx.try_recv(), Ok(Control::Resize(Some(PaneSize { width: 1280, .. })))));
        pane.update(Some(a), false, &tx);
        assert!(rx.is_empty());
        pane.update(pane.target, true, &tx);
        assert!(matches!(rx.try_recv(), Ok(Control::Resize(None))));
        pane.update(Some(b), true, &tx);
        assert!(rx.is_empty());
        pane.update(pane.target, false, &tx);
        assert!(matches!(rx.try_recv(), Ok(Control::Resize(Some(size))) if size == b));
        pane.update(None, false, &tx);
        assert!(matches!(rx.try_recv(), Ok(Control::Resize(None))));
        pane.update(Some(b), true, &tx);
        pane.update(None, true, &tx);
        pane.update(pane.target, false, &tx);
        assert!(rx.is_empty(), "a local mode selected during a hold must not resize on return");
    }

    #[test]
    fn stale_ipc_calls_cannot_obtain_a_new_turn_or_login() {
        let mut live = LiveState::default();
        let running = Priority { epoch: 2, paused: false, ..Default::default() };
        assert!(live.input_stamp(running).is_none());
        live.transition("connected",&None);
        let first = live.input_stamp(running).unwrap();
        assert!(live.input_stamp(Priority { epoch: 3, paused: true, ..running }).is_none());
        assert_ne!(first, live.input_stamp(Priority {epoch:4,..running}).unwrap());
        live.transition("connecting",&None);
        live.transition("connected",&None);
        assert_ne!(first, live.input_stamp(running).unwrap());
        live.view_only=true;
        assert!(live.input_stamp(running).is_none());
    }

    #[test]
    fn terminal_lifetime_follows_the_actual_login() {
        let mut live = LiveState::default();
        live.transition("connected", &None);
        let (generation, tx) = live.login.as_ref().unwrap();
        let previous = *generation;
        let watcher = tx.subscribe();
        live.transition("connected", &None);
        assert!(watcher.has_changed().is_ok());
        live.transition("connecting", &None);
        assert!(watcher.has_changed().is_err());
        live.transition("connected", &None);
        assert_ne!(live.login.as_ref().unwrap().0, previous);
        let watcher = live.login.as_ref().unwrap().1.subscribe();
        live.transition("error", &None);
        assert!(watcher.has_changed().is_err());
    }

    #[test]
    fn linked_powershell_rejects_local_and_node_substitution() {
        let link = RdpTerminalLink {
            pane: "r".into(),
            connection: uuid::Uuid::new_v4(),
            console: uuid::Uuid::new_v4(),
        };
        let mut session = SessionConfig { protocol: ProtocolType::Powershell, ..Default::default() };
        assert!(link.validate(&session).is_err());
        session.id = link.session_id();
        session.node = Some("9234567890".into());
        assert!(link.validate(&session).is_err());
        session.node = None;
        assert!(link.validate(&session).is_ok());
        session.protocol = ProtocolType::Cmd;
        assert!(link.validate(&session).is_err());
    }

    #[test]
    fn input_events_parse_from_the_page() {
        let events: Vec<InputEvent> = serde_json::from_str(
            r#"[{"type":"key","code":"KeyA","key":"a","down":true},
                {"type":"wheel","x":1,"y":2,"dy":-120},
                {"type":"button","x":3,"y":4,"button":2,"down":false},
                {"type":"releaseAll"},{"type":"ctrlAltDel"},{"type":"text","text":"中"}]"#,
        )
        .unwrap();
        assert_eq!(events.len(), 6);
        assert!(matches!(&events[0], InputEvent::Key { code, down: true, .. } if code == "KeyA"));
        assert!(matches!(events[1], InputEvent::Wheel { dx: 0, dy: -120, .. }));
        assert!(matches!(events[2], InputEvent::Button { button: 2, down: false, .. }));
    }

    #[test]
    fn requested_sizes_are_even_and_bounded() {
        assert_eq!(clamp_size(1281, 721), (1280, 721));
        assert_eq!(clamp_size(10, 10), (200, 200));
        assert_eq!(clamp_size(20000, 9000), (8192, 8192));
    }
}
