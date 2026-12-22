//! The local user always owns the desktop. Once a desktop share has been
//! authorized by the node, only its own worker observes Windows input activity.
//! Classify WM_INPUT by source metadata only. Never decode, store or send key data.
//! No buffering across a pause, even if the RDP connection was backlogged.
use std::mem::size_of;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, TrySendError},
    Arc,
};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use ironrdp_pdu::gcc::ChannelName;
use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler, StaticChannelFactory};
use ironrdp_svc::{SvcMessage, SvcProcessor, SvcServerProcessor};
use tokio::sync::watch;
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, WAIT_FAILED, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::{
            Input::{
                GetRawInputData, KeyboardAndMouse::GetAsyncKeyState, RegisterRawInputDevices,
                HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWKEYBOARD, RAWMOUSE,
                RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
            },
            WindowsAndMessaging::*,
        },
    },
};

use crate::{actions, input::Input, win, Gate};

const QUIET: Duration = Duration::from_secs(3);
const POINTER_INTERVAL: Duration = Duration::from_millis(67);
const WAKE: u32 = WM_APP + 31;

/// Sent immediately on priority changes and at most 15 times/second during
/// movement. No typed data, physical screen origins or local key state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Pointer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) input_issue: Option<crate::input::InputIssue>,
    pub epoch: u64,
    pub media_epoch: u64,
    pub paused: bool,
    pub remaining_ms: u32,
    pub x: Option<u16>,
    pub y: Option<u16>,
    pub width: u16,
    pub height: u16,
    pub visible: bool,
}

/// Odd epochs block all remote input. Each return of control starts a fresh
/// even epoch. Only the local activity loop can grant control.
#[derive(Default)]
pub(super) struct Priority {
    epoch: AtomicU64,
    confirmed: AtomicU64,
}

impl Priority {
    pub fn new(control: bool) -> Self {
        Self {
            epoch: AtomicU64::new(u64::from(control)),
            ..Default::default()
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    pub fn paused(&self) -> bool {
        self.epoch() & 1 != 0
    }

    pub fn accepts(&self, epoch: u64) -> bool {
        epoch & 1 == 0 && epoch == self.epoch()
    }

    fn pause(&self) {
        self.epoch.fetch_or(1, Ordering::AcqRel);
    }

    // Changing monitor invalidates the input coordinates even when the new
    // monitor has exactly the same dimensions. Require a fresh in-order ACK
    // even if a physical activity pause is already in progress.
    pub(super) fn new_projection(&self) {
        let mut value = self.epoch();
        loop {
            let next = value.wrapping_add(1 + (value & 1));
            match self
                .epoch
                .compare_exchange_weak(value, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(actual) => value = actual,
            }
        }
    }

    fn confirm(&self, value: u64) {
        if value & 1 != 0 && value == self.epoch() {
            self.confirmed.store(value, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(super) fn grant_for_action_test(&self) {
        self.confirm(self.epoch());
        self.allow_if_confirmed();
    }

    fn allow_if_confirmed(&self) {
        let epoch = self.epoch();
        if epoch & 1 != 0 && self.confirmed.load(Ordering::Acquire) == epoch {
            let _ = self.epoch.compare_exchange(
                epoch,
                epoch.wrapping_add(1),
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

/// Acknowledgements use the same ordered RDP stream as the previous input.
/// An out-of-band ACK could overtake a delayed click in the transport.
pub(super) struct Factory(pub Arc<Gate>);

impl StaticChannelFactory for Factory {
    fn attach(&self, acceptor: &mut ironrdp_acceptor::Acceptor) {
        acceptor.attach_static_channel(Barrier(self.0.clone()));
    }
}

struct Barrier(Arc<Gate>);
impl std::fmt::Debug for Barrier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DesktopPriority")
    }
}
ironrdp_core::impl_as_any!(Barrier);
impl SvcServerProcessor for Barrier {}
impl SvcProcessor for Barrier {
    fn channel_name(&self) -> ChannelName {
        ChannelName::from_static(b"nxlocal\0")
    }
    fn process(&mut self, data: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        if let Ok(bytes) = data.try_into() {
            self.0.priority.confirm(u64::from_le_bytes(bytes));
        }
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct QuietPeriod {
    last: Option<Instant>,
}

impl QuietPeriod {
    /// A click on the consent dialog may precede worker startup. Only
    /// sample the last activity timestamp before any remote input is allowed.
    /// During the session, rely on device notifications, so our own input
    /// cannot keep postponing the viewer's turn.
    fn from_desktop() -> Self {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let now = Instant::now();
        let mut info = LASTINPUTINFO {
            cbSize: size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: the buffer is local and has its Win32 size initialised.
        let age = unsafe {
            if GetLastInputInfo(&mut info).as_bool() {
                Duration::from_millis(u64::from(GetTickCount().wrapping_sub(info.dwTime)))
            } else {
                Duration::ZERO
            }
        };
        Self {
            last: if age < QUIET {
                now.checked_sub(age)
            } else {
                None
            },
        }
    }

    fn activity(&mut self, now: Instant, priority: &Priority, input: &mut Input) {
        let was_paused = priority.paused();
        priority.pause();
        if !was_paused {
            input.release_all();
        }
        self.last = Some(now);
    }

    fn remaining(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |last| {
            QUIET.saturating_sub(now.saturating_duration_since(last))
        })
    }

    fn advance(&mut self, now: Instant, held: bool, gate: &Gate) {
        if held {
            self.last = Some(now);
        }
        // The ordered input barrier may beat the very first display ACK.
        // Advertise control only once the corresponding projection exists,
        // just as the input and action handlers require for actual delivery.
        if self.remaining(now).is_zero() && gate.priority.paused() {
            let surface = gate.surface();
            if surface.view.is_some() && surface.media_epoch & 1 == 0 {
                gate.priority.allow_if_confirmed();
            }
        }
    }
}

enum Remote {
    Key(KeyboardEvent),
    Mouse(MouseEvent),
}

struct Work {
    epoch: u64,
    viewport: u64,
    event: Remote,
}

impl Work {
    fn dispatch(self, gate: &Gate, input: &mut Input) {
        if gate.priority.accepts(self.epoch)
            && self.viewport == gate.projection_epoch.load(Ordering::Acquire)
        {
            match self.event {
                Remote::Key(event) => input.keyboard(event),
                Remote::Mouse(event) => input.mouse(event),
            }
        }
    }
}

struct Worker {
    tx: mpsc::SyncSender<Work>,
    stop: Arc<AtomicBool>,
    overloaded: Arc<AtomicBool>,
    thread: u32,
    task: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn wake(&self) {
        if self.thread == 0 {
            return;
        }
        // SAFETY: private thread message, no pointers or user data. The
        // periodic wait also bounds shutdown time if its queue is full.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.wake();
        if let Some(task) = self.task.take() {
            let _ = task.join();
        }
    }
}

/// The same thread owns the raw-activity notifications and sends permitted
/// remote input. A physical action can pre-empt a long burst of remote keys.
pub(super) struct Dispatcher {
    gate: Arc<Gate>,
    worker: Option<Worker>,
    view_only: bool,
}

impl Dispatcher {
    pub fn start(
        gate: Arc<Gate>,
        view_only: bool,
        pointer: Option<watch::Sender<Pointer>>,
        actions: Option<actions::Host>,
    ) -> Result<Self> {
        let mut dispatcher = Self {
            gate: gate.clone(),
            worker: None,
            view_only,
        };
        let Some(out) = pointer else {
            ensure!(view_only, "缺少现场优先状态通道，无法启动远程控制");
            return Ok(dispatcher);
        };
        let (ready, thread) = mpsc::sync_channel(1);
        // Keep a bounded queue, large enough for a paste. Ordinary human
        // activity takes precedence over every single item in it.
        let (tx, rx) = mpsc::sync_channel(8192);
        let stop = Arc::new(AtomicBool::new(false));
        let overloaded = Arc::new(AtomicBool::new(false));
        let closed = stop.clone();
        let overflow = overloaded.clone();
        let task = std::thread::Builder::new()
            .name("node-desktop-priority".into())
            .spawn(move || {
                if gate.synthetic {
                    // This path creates no Windows input objects and can
                    // never execute the injector, regardless of permission.
                    #[cfg(any(test, feature = "test-pattern"))]
                    if ready.send(Ok(0)).is_ok() {
                        pattern(gate, view_only, out, closed, rx, actions);
                    }
                    return;
                }
                let init = || -> Result<_> {
                    let dpi = win::PhysicalPixels::enter()?;
                    // A message-only window creates a queue even for view-only
                    // sessions. Those never register for local input.
                    let window = ActivityWindow::new(!view_only)?;
                    Ok((dpi, window))
                };
                let (_dpi, _window) = match init() {
                    Ok(pair) => pair,
                    Err(err) => {
                        let _ = ready.send(Err(format!("无法启用现场操作优先：{err:#}")));
                        return;
                    }
                };
                // SAFETY: the queue has already been created on this thread.
                if ready.send(Ok(unsafe { GetCurrentThreadId() })).is_err() {
                    return;
                }
                run(gate, view_only, out, closed, overflow, rx, actions);
            })?;
        let tid = thread
            .recv()
            .context("桌面输入线程未就绪")?
            .map_err(anyhow::Error::msg)?;
        dispatcher.worker = Some(Worker {
            tx,
            stop,
            overloaded,
            thread: tid,
            task: Some(task),
        });
        Ok(dispatcher)
    }

    fn submit(&self, event: Remote) {
        let Some(w) = &self.worker else { return };
        if self.view_only
            || !self.gate.started.load(Ordering::Acquire)
            || !self.gate.authenticated.load(Ordering::Acquire)
        {
            return;
        }
        let epoch = self.gate.priority.epoch();
        if epoch & 1 != 0 {
            return;
        }
        let viewport = self.gate.projection_epoch.load(Ordering::Acquire);
        if let Err(TrySendError::Full(_)) = w.tx.try_send(Work {
            epoch,
            viewport,
            event,
        }) {
            // A dropped release is unsafe: revoke this whole burst, release
            // held input in the worker and require a new barrier.
            w.overloaded.store(true, Ordering::Release);
        }
        if !self.gate.synthetic {
            w.wake();
        }
    }
}

impl RdpServerInputHandler for Dispatcher {
    fn keyboard(&mut self, event: KeyboardEvent) {
        self.submit(Remote::Key(event));
    }
    fn mouse(&mut self, event: MouseEvent) {
        self.submit(Remote::Mouse(event));
    }
}

struct ActivityWindow {
    hwnd: HWND,
    subscribed: bool,
}

impl ActivityWindow {
    fn new(observe: bool) -> Result<Self> {
        // SAFETY: message-only window on this dedicated worker thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Nexterm Node"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )?
        };
        let mut this = Self {
            hwnd,
            subscribed: false,
        };
        if observe {
            ensure!(crate::input::marker() != 0, "无法初始化远程输入来源标记");
            this.subscribe(true)?;
            this.subscribed = true;
        }
        Ok(this)
    }
    fn subscribe(&self, enable: bool) -> Result<()> {
        // Generic Desktop page: mouse and keyboard. No NOLEGACY, suppression,
        // low-level hooks or key decoding. Windows can report SendInput via
        // WM_INPUT as well. The registration belongs only to this worker.
        let devices = [2, 6].map(|usage| RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: usage,
            dwFlags: if enable {
                RIDEV_INPUTSINK
            } else {
                RIDEV_REMOVE
            },
            hwndTarget: if enable { self.hwnd } else { HWND::default() },
        });
        unsafe {
            RegisterRawInputDevices(&devices, size_of::<RAWINPUTDEVICE>() as u32)?;
        }
        Ok(())
    }
}

impl Drop for ActivityWindow {
    fn drop(&mut self) {
        if self.subscribed {
            let _ = self.subscribe(false);
        }
        // SAFETY: only the creating thread owns this window.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// Do not assume that a missing device handle means "injected". Precision
// touchpads can have no handle. Unknown/malformed messages count as local.
fn from_worker(raw: &RAWINPUT, copied: u32, tag: u32) -> bool {
    if tag == 0 || raw.header.dwSize != copied || copied as usize > size_of::<RAWINPUT>() {
        return false;
    }
    let body = (copied as usize).saturating_sub(size_of::<RAWINPUTHEADER>());
    // SAFETY: the header identifies the union variant. Read only the
    // injection tag, never a scan code, character, movement or button.
    unsafe {
        match raw.header.dwType {
            t if t == RIM_TYPEMOUSE.0 && body >= size_of::<RAWMOUSE>() => {
                raw.data.mouse.ulExtraInformation == tag
            }
            t if t == RIM_TYPEKEYBOARD.0 && body >= size_of::<RAWKEYBOARD>() => {
                raw.data.keyboard.ExtraInformation == tag
            }
            _ => false,
        }
    }
}

fn is_local_notification(param: LPARAM) -> bool {
    let mut raw = RAWINPUT::default();
    let mut bytes = size_of::<RAWINPUT>() as u32;
    // SAFETY: WM_INPUT has not been dispatched yet. GetRawInputData copies
    // at most the supplied size to an aligned, initialized stack buffer.
    let copied = unsafe {
        GetRawInputData(
            HRAWINPUT(param.0 as *mut _),
            RID_INPUT,
            Some(std::ptr::addr_of_mut!(raw).cast()),
            &mut bytes,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    let tag = crate::input::marker();
    !from_worker(&raw, copied, tag)
}

fn held_locally() -> bool {
    // Only while paused, after releasing remote presses. Reduce to a single
    // yes/no: a held button, modifier or non-repeating key is still activity.
    // No character, key identity or time series is stored or transmitted.
    (1..=0xfe).any(|vk| unsafe { GetAsyncKeyState(vk) } < 0)
}

fn snapshot(gate: &Gate, view_only: bool, remaining: Duration) -> Pointer {
    let surface = gate.surface();
    let media_epoch = surface.media_epoch;
    let epoch = if view_only {
        media_epoch
    } else {
        gate.priority.epoch()
    };
    let mut p = Pointer {
        epoch,
        media_epoch,
        paused: epoch & 1 != 0,
        ..Default::default()
    };
    if media_epoch & 1 != 0 {
        return p;
    }
    p.remaining_ms = remaining.as_millis().min(3000) as u32;
    let Some(projection) = surface.view else {
        return p;
    };
    drop(surface);
    p.width = projection.view.width;
    p.height = projection.view.height;
    if gate.synthetic || (!view_only && !p.paused) {
        return p;
    }
    let mut cursor = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: only the authorised desktop is sampled. The returned shared
    // cursor handle is never dereferenced or closed.
    if unsafe { GetCursorInfo(&mut cursor) }.is_ok() && cursor.flags == CURSOR_SHOWING {
        if let Some((x, y)) = projection.projected(cursor.ptScreenPos.x, cursor.ptScreenPos.y) {
            p.x = Some(x);
            p.y = Some(y);
            p.visible = true;
        }
    }
    p
}

fn run(
    gate: Arc<Gate>,
    view_only: bool,
    out: watch::Sender<Pointer>,
    stop: Arc<AtomicBool>,
    overloaded: Arc<AtomicBool>,
    rx: mpsc::Receiver<Work>,
    actions: Option<actions::Host>,
) {
    let mut input = Input::new(gate.clone(), view_only);
    let mut actions = actions::Handler::new(actions, view_only);
    let mut quiet = if view_only {
        QuietPeriod::default()
    } else {
        QuietPeriod::from_desktop()
    };
    let mut last = None::<Pointer>;
    let mut due = Instant::now();
    let mut next_hold_check = due;
    let mut current_surface = gate.projection_epoch.load(Ordering::Acquire);
    while !stop.load(Ordering::Acquire) && !out.is_closed() {
        let mut msg = MSG::default();
        let mut activity = overloaded.swap(false, Ordering::AcqRel);
        // Pump all pending physical activity before each queued remote input.
        // Classify before dispatch. The STATIC window handles cleanup.
        let mut pumped = 0;
        while pumped < 128 && unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                return;
            }
            if msg.message == WM_INPUT && !view_only {
                activity |= is_local_notification(msg.lParam);
            }
            if msg.message != WAKE {
                unsafe {
                    DispatchMessageW(&msg);
                }
            }
            pumped += 1;
        }
        let now = Instant::now();
        if activity && !view_only {
            quiet.activity(now, &gate.priority, &mut input);
            if !actions.local_activity() {
                break;
            }
            next_hold_check = now + Duration::from_millis(100);
        }
        let surface = gate.projection_epoch.load(Ordering::Acquire);
        if surface != current_surface {
            input.release_all();
            current_surface = surface;
        }
        if gate.started.load(Ordering::Acquire) && gate.authenticated.load(Ordering::Acquire) {
            if now >= due || (!view_only && last.is_none_or(|p| p.epoch != gate.priority.epoch())) {
                gate.observe_desktop();
            }
            let media_epoch = gate.surface().media_epoch;
            if last.map_or(0, |p| p.media_epoch) != media_epoch {
                if !actions.local_activity() {
                    break;
                }
                if media_epoch & 1 == 0 && !view_only {
                    // The user may still be completing an unlock gesture.
                    input.release_all();
                    quiet = QuietPeriod::from_desktop();
                }
                due = now;
            }
            if media_epoch & 1 == 0
                && gate.priority.paused()
                && !view_only
                && now >= next_hold_check
                && pumped < 128
            {
                if gate.allowed() {
                    quiet.advance(now, held_locally(), &gate);
                }
                next_hold_check = now + Duration::from_millis(50);
            }
            if now >= due || (!view_only && last.is_none_or(|p| p.epoch != gate.priority.epoch())) {
                let mut p = snapshot(&gate, view_only, quiet.remaining(now));
                if !p.paused && !view_only && p.width > 0 {
                    p.input_issue = input.issue(now);
                }
                // Quantise the countdown, so a stationary cursor does not add
                // a full stream of control packets to a narrow uplink.
                p.remaining_ms = p.remaining_ms.div_ceil(250) * 250;
                if last != Some(p) {
                    out.send_replace(p);
                    last = Some(p);
                }
                due = now + POINTER_INTERVAL;
            }
        }
        if pumped == 128 {
            continue;
        }
        if !view_only
            && unsafe { PeekMessageW(&mut msg, None, WM_INPUT, WM_INPUT, PM_NOREMOVE) }.as_bool()
        {
            continue;
        }
        if !actions.poll(&gate, now) {
            break;
        }
        if let Ok(work) = rx.try_recv() {
            work.dispatch(&gate, &mut input);
            continue;
        }
        // SAFETY: no kernel handles are borrowed. A timeout checks the
        // countdown, cursor and cancellation even if no message arrives.
        if unsafe { MsgWaitForMultipleObjectsEx(None, 20, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            break;
        }
    }
    gate.priority.pause();
}

/// A synthetic local user takes the mouse on each valid remote left press.
/// It uses the real SVC and transport but cannot read or change Windows input.
#[cfg(any(test, feature = "test-pattern"))]
fn pattern(
    gate: Arc<Gate>,
    view_only: bool,
    out: watch::Sender<Pointer>,
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Work>,
    actions: Option<actions::Host>,
) {
    use ironrdp_server::MouseButton;
    let mut last = None::<Pointer>;
    let mut quiet = QuietPeriod::default();
    let mut no_input = Input::new(gate.clone(), true);
    let mut actions = actions::Handler::new(actions, view_only);
    while !stop.load(Ordering::Acquire) && !out.is_closed() {
        let work = rx.recv_timeout(Duration::from_millis(12));
        if !gate.started.load(Ordering::Acquire) || !gate.authenticated.load(Ordering::Acquire) {
            continue;
        }
        let active = gate.allowed();
        if !active && !actions.local_activity() {
            break;
        }
        let now = Instant::now();
        if let Ok(Work {
            epoch,
            event:
                Remote::Mouse(MouseEvent::Button {
                    button: MouseButton::Left,
                    pressed: true,
                    ..
                }),
            ..
        }) = work
        {
            if active && !view_only && gate.priority.accepts(epoch) && gate.presented() {
                quiet.activity(now, &gate.priority, &mut no_input);
                if !actions.local_activity() {
                    break;
                }
            }
        }
        if active && !view_only {
            quiet.advance(now, false, &gate);
        }
        if !actions.poll(&gate, now) {
            break;
        }
        let mut p = snapshot(&gate, view_only, quiet.remaining(now));
        if p.paused && p.width > 0 && p.height > 0 {
            p.visible = true;
            p.x = Some(p.width / 3);
            p.y = Some(p.height / 4);
        }
        p.remaining_ms = p.remaining_ms.div_ceil(250) * 250;
        if last != Some(p) {
            out.send_replace(p);
            last = Some(p);
        }
    }
}

/// Opt-in Windows smoke test. Only available in the local test-pattern build.
/// Run from the dedicated example to give the raw-input window its own
/// process and message queue, just like the shipped per-share worker.
#[cfg(feature = "test-pattern")]
pub fn verify_input_origin() -> Result<()> {
    // Required for this explicit local smoke check only. A zero relative
    // displacement cannot move the pointer, click, scroll, or type.
    ensure!(
        win::interactive(),
        "The test needs an unlocked Windows desktop"
    );
    let _dpi = win::PhysicalPixels::enter()?;
    let window = ActivityWindow::new(true)?;
    use windows::Win32::UI::Input::GetRegisteredRawInputDevices;
    let mut list = [RAWINPUTDEVICE::default(); 8];
    let mut count = list.len() as u32;
    let n = unsafe {
        GetRegisteredRawInputDevices(
            Some(list.as_mut_ptr()),
            &mut count,
            size_of::<RAWINPUTDEVICE>() as u32,
        )
    };
    ensure!(n <= list.len() as u32, "Could not query registration");
    let registered = list[..n as usize]
        .iter()
        .filter(|d| {
            d.hwndTarget == window.hwnd && d.usUsagePage == 1 && d.dwFlags.contains(RIDEV_INPUTSINK)
        })
        .count();
    eprintln!("worker registration: {registered} of {n} devices");
    ensure!(
        registered == 2,
        "Local mouse and keyboard must remain registered"
    );
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    crate::input::send_no_motion_for_test()?;
    let start = Instant::now();
    let mut notifications = 0;
    while start.elapsed() < Duration::from_millis(900) {
        if unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            let own = msg.message == WM_INPUT && !is_local_notification(msg.lParam);
            if msg.message == WM_INPUT {
                notifications += 1;
            }
            unsafe {
                DispatchMessageW(&msg);
            }
            if own {
                eprintln!("Tagged zero-motion WM_INPUT returned and excluded from local activity");
                return Ok(());
            }
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    anyhow::bail!("No tagged zero-motion notification ({notifications} raw messages)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_server::MouseButton;
    use std::sync::atomic::AtomicUsize;

    fn gate(control: bool) -> Arc<Gate> {
        let g = Arc::new(Gate {
            priority: Priority::new(control),
            authenticated: AtomicBool::new(true),
            started: AtomicBool::new(true),
            synthetic: true,
            projection_epoch: Default::default(),
            viewport: Default::default(),
        });
        g.set_viewport(Some(
            win::Geometry::test_pattern().projection(Default::default(), true),
        ));
        g
    }

    #[test]
    fn an_early_input_barrier_waits_for_the_first_visible_projection() {
        let g = gate(true);
        let view = g.surface().view.unwrap();
        g.set_viewport(None);
        let mut quiet = QuietPeriod::default();
        let mut channel = Barrier(g.clone());
        channel.process(&1_u64.to_le_bytes()).unwrap();
        let now = Instant::now();
        quiet.advance(now, false, &g);
        assert!(g.priority.paused());
        assert_eq!(snapshot(&g, false, Duration::ZERO).width, 0);
        assert!(g.present(g.capture_cycle().unwrap(), view));
        quiet.advance(now, false, &g);
        assert!(g.priority.accepts(2));
        let pointer = snapshot(&g, false, Duration::ZERO);
        assert!(!pointer.paused && pointer.width == view.view.width);
    }

    #[test]
    fn lock_revokes_input_and_needs_both_new_pixels_and_a_post_unlock_ack() {
        for control in [true, false] {
            let g = gate(control);
            let view = g.surface().view.unwrap();
            let (available, rx) = watch::channel(true);
            g.surface().availability = Some(rx);
            let cycle = g.capture_cycle().unwrap();
            g.priority.grant_for_action_test();
            let original = g.priority.epoch();
            assert!(g.priority.accepts(original) && g.allowed());
            available.send_replace(false);
            assert_eq!(g.media_epoch(), None);
            assert_eq!(g.capture_cycle(), None);
            assert!(!g.presented() && !g.priority.accepts(original));
            let locked = snapshot(&g, !control, QUIET);
            assert!(locked.paused && !locked.visible && locked.remaining_ms == 0);
            assert_eq!(locked.media_epoch, 1);
            assert!(!g.present(cycle, view));
            available.send_replace(true);
            let fresh = g.capture_cycle().unwrap();
            assert_ne!(cycle, fresh);
            assert!(!g.allowed() && !g.present(cycle, view));
            g.priority.confirm(g.priority.epoch());
            // A second lock may race an outstanding first-frame acknowledgement.
            available.send_replace(false);
            assert!(!g.present(fresh, view));
            assert_eq!(snapshot(&g, !control, QUIET).media_epoch, 3);
            available.send_replace(true);
            let second = g.capture_cycle().unwrap();
            assert!(!g.present(fresh, view));
            assert!(g.present(second, view));
            assert_eq!(g.media_epoch(), Some(4));
            assert!(g.presented() && g.allowed());
            g.priority.allow_if_confirmed();
            let restoring = snapshot(&g, !control, Duration::ZERO);
            assert_eq!(restoring.media_epoch, 4);
            assert_eq!(restoring.paused, control);
            assert!(!g.priority.accepts(original));
            if control {
                g.priority.grant_for_action_test();
                assert!(g.priority.accepts(g.priority.epoch()));
                assert_ne!(original, g.priority.epoch());
            }
        }
    }

    #[test]
    fn held_drag_and_quiet_time_both_take_precedence_over_the_network_ack() {
        let g = gate(true);
        let start = Instant::now();
        let ms = |m| start + Duration::from_millis(m);
        let mut q = QuietPeriod::default();
        let mut ch = Barrier(g.clone());
        let mut input = Input::new(g.clone(), true);
        assert!(g.priority.paused());
        q.advance(start, false, &g);
        assert!(!g.priority.accepts(1));
        ch.process(&1_u64.to_le_bytes()).unwrap();
        q.advance(start, false, &g);
        assert!(g.priority.accepts(2));
        q.activity(ms(10), &g.priority, &mut input);
        assert!(!g.priority.accepts(2));
        ch.process(&3_u64.to_le_bytes()).unwrap();
        q.advance(ms(3500), true, &g);
        assert!(g.priority.paused());
        q.activity(ms(7000), &g.priority, &mut input);
        for at in [7001, 7321, 9999] {
            q.advance(ms(at), false, &g);
            assert!(g.priority.paused());
        }
        q.advance(ms(10000), false, &g);
        assert!(g.priority.accepts(4));
        assert!(!g.priority.accepts(2));
    }

    #[test]
    fn expired_timer_or_unmatched_ack_never_reopens_a_backlogged_connection() {
        let g = gate(true);
        let mut channel = Barrier(g.clone());
        let mut q = QuietPeriod::default();
        let start = Instant::now();
        let later = start + Duration::from_secs(8);
        let mut no_input = Input::new(g.clone(), true);
        q.activity(start, &g.priority, &mut no_input);
        for bad in [
            vec![],
            vec![1, 0],
            vec![1; 9],
            0_u64.to_le_bytes().to_vec(),
            3_u64.to_le_bytes().to_vec(),
        ] {
            channel.process(&bad).unwrap();
            q.advance(later, false, &g);
            assert!(g.priority.paused());
        }
        channel.process(&1_u64.to_le_bytes()).unwrap();
        q.advance(later, false, &g);
        assert!(g.priority.accepts(2));
        q.activity(later, &g.priority, &mut no_input);
        channel.process(&1_u64.to_le_bytes()).unwrap();
        q.advance(later + QUIET, false, &g);
        assert!(g.priority.paused());
    }

    #[test]
    fn local_interruption_releases_remote_input_once_and_discards_old_queue() {
        static EVENTS: AtomicUsize = AtomicUsize::new(0);
        let gate = gate(false);
        let mut input = Input::simulated(gate.clone(), |items| {
            EVENTS.fetch_add(items.len(), Ordering::Relaxed);
            true
        });
        let mut quiet = QuietPeriod::default();
        let t = Instant::now();
        let key = || {
            Remote::Key(KeyboardEvent::Pressed {
                code: 0x1d,
                extended: false,
                extended1: false,
            })
        };
        let drag = || {
            Remote::Mouse(MouseEvent::ButtonRel {
                x: 0,
                y: 0,
                button: MouseButton::Left,
                pressed: true,
            })
        };
        let task = |epoch, event| Work {
            epoch,
            event,
            viewport: 1,
        };
        task(0, key()).dispatch(&gate, &mut input);
        task(0, drag()).dispatch(&gate, &mut input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 3);
        quiet.activity(t, &gate.priority, &mut input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 5);
        quiet.activity(t, &gate.priority, &mut input);
        task(0, drag()).dispatch(&gate, &mut input);
        task(1, key()).dispatch(&gate, &mut input);
        gate.priority.confirm(1);
        quiet.advance(t + QUIET, false, &gate);
        task(0, drag()).dispatch(&gate, &mut input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 5);
        task(2, key()).dispatch(&gate, &mut input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 6);
        gate.set_viewport(None);
        gate.set_viewport(Some(
            win::Geometry::test_pattern().projection(Default::default(), true),
        ));
        task(2, drag()).dispatch(&gate, &mut input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 6);
        drop(input);
        assert_eq!(EVENTS.load(Ordering::Relaxed), 7);
    }

    #[test]
    fn dispatch_maps_real_absolute_moves_drags_and_wheels_to_a_memory_sink() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
            MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
        };
        static SENT: std::sync::Mutex<Vec<(i32, i32, u32, u32)>> = std::sync::Mutex::new(Vec::new());
        let g = gate(true);
        let mut input = Input::simulated(g.clone(), |items| {
            for item in items {
                // Only the synthetic mouse dispatcher can call this sink.
                let m = unsafe { item.Anonymous.mi };
                SENT.lock().unwrap().push((m.dx, m.dy, m.dwFlags.0, m.mouseData));
            }
            true
        });
        let work = |event| Work {
            epoch: 2,
            viewport: g.projection_epoch.load(Ordering::Acquire),
            event: Remote::Mouse(event),
        };
        work(MouseEvent::Move { x: 20, y: 24 }).dispatch(&g, &mut input);
        assert!(SENT.lock().unwrap().is_empty());
        g.priority.grant_for_action_test();
        let button = |pressed| MouseEvent::Button { x: 900, y: 540, button: MouseButton::Left, pressed };
        for event in [
            MouseEvent::Move { x: 1, y: 0 },
            button(true),
            MouseEvent::Move { x: 1919, y: 1079 },
            button(false),
            MouseEvent::VerticalScroll { value: 120 },
        ] {
            work(event).dispatch(&g, &mut input);
        }
        let mut quiet = QuietPeriod::default();
        quiet.activity(Instant::now(), &g.priority, &mut input);
        work(button(true)).dispatch(&g, &mut input);
        let sent = SENT.lock().unwrap();
        let moves = (MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE).0;
        assert_eq!(sent.len(), 7);
        assert_eq!(sent[0].2, moves);
        assert_eq!(sent[0].0 * 1920 / 65536, 1);
        assert_eq!(sent[1].0 * 1920 / 65536, 900);
        assert_eq!(sent[1].1 * 1080 / 65536, 540);
        assert_eq!(sent[2].2, MOUSEEVENTF_LEFTDOWN.0);
        assert_eq!(sent[3].0 * 1920 / 65536, 1919);
        assert_eq!(sent[3].1 * 1080 / 65536, 1079);
        assert_eq!(sent[5].2, MOUSEEVENTF_LEFTUP.0);
        assert_eq!(sent[6], (0, 0, MOUSEEVENTF_WHEEL.0, 120));
    }

    #[test]
    fn raw_input_ignores_only_our_tag_and_still_prioritizes_the_next_device_event() {
        let tag = crate::input::marker();
        assert_ne!(tag, 0);
        let mut event = RAWINPUT::default();
        let mouse = size_of::<RAWINPUT>() as u32;
        event.header.dwType = RIM_TYPEMOUSE.0;
        event.header.dwSize = mouse;
        // An untagged touchpad can have a NULL hDevice, just like SendInput.
        assert!(!from_worker(&event, mouse, tag));
        event.data.mouse.ulExtraInformation = tag;
        assert!(from_worker(&event, mouse, tag));
        assert!(!from_worker(&event, mouse - 1, tag));
        assert!(!from_worker(&event, u32::MAX, tag));
        event.data.mouse.ulExtraInformation = tag ^ 1;
        assert!(!from_worker(&event, mouse, tag));
        let kb = (size_of::<RAWINPUTHEADER>() + size_of::<RAWKEYBOARD>()) as u32;
        event.header.dwType = RIM_TYPEKEYBOARD.0;
        event.header.dwSize = kb;
        event.data.keyboard.ExtraInformation = tag;
        assert!(from_worker(&event, kb, tag));
        event.data.keyboard.ExtraInformation = 0;
        assert!(!from_worker(&event, kb, tag));
        event.header.dwType = 99;
        assert!(!from_worker(&event, kb, tag));
        event.header.dwType = RIM_TYPEKEYBOARD.0;
        event.header.dwSize = kb - 1;
        event.data.keyboard.ExtraInformation = tag;
        assert!(!from_worker(&event, kb - 1, tag));
    }

    #[test]
    fn switching_identically_sized_monitors_needs_a_new_ack_even_during_a_pause() {
        let g = gate(true);
        let p = &g.priority;
        p.confirm(1);
        p.allow_if_confirmed();
        assert!(p.accepts(2));
        p.new_projection();
        assert!(p.paused());
        assert!(!p.accepts(2));
        p.confirm(3);
        p.new_projection();
        p.allow_if_confirmed();
        assert!(p.paused());
        p.confirm(5);
        p.allow_if_confirmed();
        assert!(p.accepts(6));
    }

    #[test]
    fn no_raw_input_data_is_sent_in_the_pointer_notice() {
        let g = gate(true);
        let p = snapshot(&g, false, QUIET);
        assert_eq!((p.width, p.height), (1920, 1080));
        assert!(p.paused && !p.visible);
        assert_eq!((p.x, p.y), (None, None));
        g.set_viewport(None);
        let p = snapshot(&g, false, Duration::ZERO);
        assert_eq!(p.width, 0);
        assert_eq!(p.remaining_ms, 0);
        assert!(p.paused);
    }

    #[test]
    #[ignore = "explicit Windows smoke: register, then unregister activity notifications without reading input data"]
    fn activity_window_can_register_and_release_its_private_worker_queue() -> Result<()> {
        std::thread::spawn(|| -> Result<()> {
            let _window = ActivityWindow::new(true)?;
            Ok(())
        })
        .join()
        .unwrap()
    }
}
