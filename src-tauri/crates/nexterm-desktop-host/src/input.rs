//! Translate RDP input to the current user's physical virtual desktop.
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent, RdpServerInputHandler};
use windows::Win32::{Foundation::POINT, UI::Input::KeyboardAndMouse::*};

use crate::{win, Gate};

pub(crate) struct Input {
    gate: Arc<Gate>,
    view_only: bool,
    send: fn(&[INPUT]) -> bool,
    keys: Vec<(u16, KEYBD_EVENT_FLAGS)>,
    buttons: Vec<MouseButton>,
    feedback: Feedback,
}

/// Report a reason only after an actual interaction. Never send process names,
/// window metadata, key values or a record of which control was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum InputIssue {
    HigherPrivilege,
    Rejected,
}

#[derive(Default)]
struct Feedback {
    issue: Option<(InputIssue, Instant)>,
    last_check: Option<Instant>,
}

impl Feedback {
    fn observe(&mut self, now: Instant, success: bool, higher: impl FnOnce() -> bool) {
        // Do not query the OS for every repeat or every blocked pointer move.
        if self.last_check.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_millis(250)) {
            return;
        }
        self.last_check = Some(now);
        let issue = if higher() {
            Some(InputIssue::HigherPrivilege)
        } else if !success {
            Some(InputIssue::Rejected)
        } else {
            None
        };
        if let Some(reason) = issue {
            self.issue = Some((reason, now));
        }
    }

    fn current(&self, now: Instant) -> Option<InputIssue> {
        self.issue.filter(|&(_, at)| now.saturating_duration_since(at) < Duration::from_secs(3)).map(|(reason, _)| reason)
    }
}

// RAWMOUSE and RAWKEYBOARD preserve at most 32 bits of extra information.
// Use one nonzero value per temporary worker, also for release and cleanup.
pub(super) fn marker() -> u32 {
    static MARKER: OnceLock<u32> = OnceLock::new();
    *MARKER.get_or_init(|| {
        use ring::rand::{SecureRandom, SystemRandom};
        let mut bytes = [0; 4];
        if SystemRandom::new().fill(&mut bytes).is_ok() {
            u32::from_le_bytes(bytes).max(1)
        } else {
            0 // Fail closed. The control worker won't start without a tag.
        }
    })
}

fn inject(events: &[INPUT]) -> bool {
    // SAFETY: INPUT is a POD union. Its discriminant matches the initialized
    // member at every construction site below. The buffer outlives SendInput.
    let count = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    count as usize == events.len()
}

#[cfg(feature = "test-pattern")]
pub(super) fn send_no_motion_for_test() -> anyhow::Result<()> {
    anyhow::ensure!(
        win::interactive(),
        "The test requires an unlocked Windows desktop"
    );
    let event = relative(0, 0);
    if !inject(&[event]) {
        anyhow::bail!(
            "SendInput did not accept zero motion: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}

fn key(code: u16, flags: KEYBD_EVENT_FLAGS, down: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wScan: code,
                dwExtraInfo: marker() as usize,
                dwFlags: if down { flags } else { flags | KEYEVENTF_KEYUP },
                ..Default::default()
            },
        },
    }
}

fn pointer(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwExtraInfo: marker() as usize,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn button_event(button: MouseButton, down: bool) -> Option<INPUT> {
    let (data, press, release) = match button {
        MouseButton::Left => (0, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (0, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (0, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        MouseButton::X1 => (1, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP),
        MouseButton::X2 => (2, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP),
        _ => return None,
    };
    Some(pointer(0, 0, data, if down { press } else { release }))
}

fn normalize(pos: u16, length: u16) -> i32 {
    // SendInput maps [0, 65536) to [0, length). Aim at each pixel's center,
    // clamping odd-size bitmap padding to the real edge of the desktop.
    (((u64::from(pos.min(length - 1)) * 2 + 1) * 32768) / u64::from(length)) as i32
}

fn absolute(gate: &Gate, x: u16, y: u16) -> Option<INPUT> {
    let view = gate.surface().view?;
    let desktop = if gate.synthetic {
        view.desktop
    } else {
        win::Geometry::current().ok()?
    };
    absolute_at(view, desktop, x, y)
}

fn absolute_at(view: win::Projection, size: win::Geometry, x: u16, y: u16) -> Option<INPUT> {
    // Ignore stale coordinates from the previous projection after a resize.
    // The caller still releases buttons that had already been pressed.
    if size != view.desktop || x >= view.view.width || y >= view.view.height {
        return None;
    }
    let (x, y) = view.physical(x, y);
    let x = u16::try_from(i64::from(view.source.x) - i64::from(size.x) + i64::from(x)).ok()?;
    let y = u16::try_from(i64::from(view.source.y) - i64::from(size.y) + i64::from(y)).ok()?;
    if x >= size.width || y >= size.height {
        return None;
    }
    Some(pointer(
        normalize(x, size.width),
        normalize(y, size.height),
        0,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    ))
}

fn relative(dx: i32, dy: i32) -> INPUT {
    pointer(dx, dy, 0, MOUSEEVENTF_MOVE)
}

fn held<T: PartialEq>(values: &mut Vec<T>, value: T, down: bool) {
    if !down {
        values.retain(|item| *item != value);
    } else if !values.contains(&value) {
        values.push(value);
    }
}

impl Input {
    #[cfg(test)]
    pub(super) fn simulated(gate: Arc<Gate>, send: fn(&[INPUT]) -> bool) -> Self {
        assert!(gate.synthetic);
        Self {
            view_only: false,
            send,
            feedback: Feedback::default(),
            gate,
            keys: Vec::new(),
            buttons: Vec::new(),
        }
    }

    pub fn new(gate: Arc<Gate>, view_only: bool) -> Self {
        Self {
            view_only: view_only || gate.synthetic,
            gate,
            send: inject,
            feedback: Feedback::default(),
            keys: Vec::new(),
            buttons: Vec::new(),
        }
    }

    fn enabled(&self) -> bool {
        !self.view_only
            && !self.gate.priority.paused()
            && self.gate.started.load(std::sync::atomic::Ordering::Acquire)
            && self.gate.allowed()
    }

    pub(super) fn issue(&self, now: Instant) -> Option<InputIssue> {
        self.feedback.current(now)
    }

    fn send_checked(&mut self, events: &[INPUT], check: bool, point: Option<POINT>) -> bool {
        let success = (self.send)(events);
        if (check || !success) && !self.gate.synthetic {
            self.feedback.observe(Instant::now(), success, || crate::integrity::higher_target(point));
        }
        success
    }

    fn press(&mut self, position: INPUT, button: MouseButton, down: bool, point: Option<POINT>) {
        if let Some(event) = button_event(button, down) {
            if self.send_checked(&[position, event], down, point) {
                held(&mut self.buttons, button, down);
            }
        }
    }
}

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        if !self.enabled() {
            return;
        }
        let (code, flags, down) = match event {
            KeyboardEvent::Pressed { code, extended, .. }
            | KeyboardEvent::Released { code, extended, .. } => {
                let flags = if extended {
                    KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY
                } else {
                    KEYEVENTF_SCANCODE
                };
                (
                    u16::from(code),
                    flags,
                    matches!(event, KeyboardEvent::Pressed { .. }),
                )
            }
            KeyboardEvent::UnicodePressed(unit) => (unit, KEYEVENTF_UNICODE, true),
            KeyboardEvent::UnicodeReleased(unit) => (unit, KEYEVENTF_UNICODE, false),
            // Mirroring a live desktop: don't toggle the local user's lock
            // keys just because a viewer connected or changed focus.
            KeyboardEvent::Synchronize(_) => return,
        };
        // While a new projection is in flight permit releases of held keys,
        // but never deliver a new press into a screen the user hasn't seen.
        if !self.gate.presented() && (down || !self.keys.contains(&(code, flags))) {
            return;
        }
        if self.send_checked(&[key(code, flags, down)], down, None) && flags != KEYEVENTF_UNICODE {
            held(&mut self.keys, (code, flags), down);
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        if !self.enabled() {
            return;
        }
        if !self.gate.presented() {
            match event {
                MouseEvent::Button {
                    button,
                    pressed: false,
                    ..
                }
                | MouseEvent::ButtonRel {
                    button,
                    pressed: false,
                    ..
                } => self.release(button),
                _ => {}
            }
            return;
        }
        match event {
            MouseEvent::Move { x, y } => {
                if let Some(pos) = absolute(&self.gate, x, y) {
                    self.send_checked(&[pos], false, None);
                }
            }
            MouseEvent::Button {
                x,
                y,
                button,
                pressed,
            } => {
                if let Some(pos) = absolute(&self.gate, x, y) {
                    let point = self.gate.surface().view.map(|view| {
                        let (x, y) = view.physical(x, y);
                        POINT { x: view.source.x + i32::from(x), y: view.source.y + i32::from(y) }
                    });
                    self.press(pos, button, pressed, point);
                } else if !pressed {
                    self.release(button);
                }
            }
            MouseEvent::ButtonRel {
                x,
                y,
                button,
                pressed,
            } => self.press(relative(x, y), button, pressed, None),
            MouseEvent::RelMove { x, y } => {
                self.send_checked(&[relative(x, y)], false, None);
            }
            MouseEvent::VerticalScroll { value } => {
                self.send_checked(&[pointer(0, 0, i32::from(value) as u32, MOUSEEVENTF_WHEEL)], false, None);
            }
            MouseEvent::HorizontalScroll { value } => {
                self.send_checked(&[pointer(0, 0, i32::from(value) as u32, MOUSEEVENTF_HWHEEL)], false, None);
            }
            MouseEvent::Scroll { x, y } => {
                if x != 0 {
                    self.send_checked(&[pointer(0, 0, x as u32, MOUSEEVENTF_HWHEEL)], false, None);
                }
                if y != 0 {
                    self.send_checked(&[pointer(0, 0, y as u32, MOUSEEVENTF_WHEEL)], false, None);
                }
            }
            _ => {}
        }
    }
}

impl Input {
    fn release(&mut self, button: MouseButton) {
        if self.buttons.contains(&button) {
            if let Some(up) = button_event(button, false) {
                if (self.send)(&[up]) {
                    held(&mut self.buttons, button, false);
                }
            }
        }
    }
}

impl Input {
    pub(super) fn release_all(&mut self) {
        self.feedback = Feedback::default();
        if self.keys.is_empty() && self.buttons.is_empty() {
            return;
        }
        if self.view_only || !self.gate.synthetic && !win::interactive() {
            return;
        }
        // On a torn-down stream there is no peer left to send key-up.
        for (code, flags) in self.keys.drain(..).rev() {
            (self.send)(&[key(code, flags, false)]);
        }
        for button in self.buttons.drain(..) {
            if let Some(up) = button_event(button, false) {
                (self.send)(&[up]);
            }
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_input_only_suggests_admin_for_a_verified_higher_target() {
        let now = Instant::now();
        let mut feedback = Feedback::default();
        feedback.observe(now, false, || false);
        assert_eq!(feedback.current(now), Some(InputIssue::Rejected));
        feedback.observe(now, true, || panic!("repeat must not requery"));
        let later = now + Duration::from_millis(260);
        // A successful SendInput return doesn't guarantee delivery by the target.
        feedback.observe(later, true, || true);
        assert_eq!(feedback.current(later), Some(InputIssue::HigherPrivilege));
        assert_eq!(feedback.current(later + Duration::from_secs(3)), None);
        feedback.observe(later + Duration::from_secs(4), true, || false);
        assert_eq!(feedback.current(later + Duration::from_secs(4)), None);
    }

    #[test]
    fn every_input_including_releases_is_tagged() {
        let marker = marker() as usize;
        assert_ne!(marker, 0);
        for down in [true, false] {
            let button = button_event(MouseButton::Left, down).unwrap();
            let scan = key(0x1d, KEYEVENTF_SCANCODE, down);
            let text = key(0x4e00, KEYEVENTF_UNICODE, down);
            unsafe {
                assert_eq!(scan.Anonymous.ki.dwExtraInfo, marker);
                assert_eq!(text.Anonymous.ki.dwExtraInfo, marker);
                assert_eq!(button.Anonymous.mi.dwExtraInfo, marker);
                assert_eq!(relative(0, 0).Anonymous.mi.dwExtraInfo, marker);
                assert_eq!(
                    pointer(1, 2, 120, MOUSEEVENTF_WHEEL)
                        .Anonymous
                        .mi
                        .dwExtraInfo,
                    marker
                );
            }
        }
    }

    #[test]
    fn input_is_gated_and_disconnect_releases_only_successful_presses() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        static SENT: AtomicUsize = AtomicUsize::new(0);
        let gate = Arc::new(Gate {
            projection_epoch: Default::default(),
            priority: Default::default(),
            authenticated: AtomicBool::new(true),
            started: AtomicBool::new(true),
            synthetic: true,
            viewport: Default::default(),
        });
        let mut input = Input::new(gate.clone(), true);
        input.send = |items| {
            SENT.fetch_add(items.len(), Ordering::Relaxed);
            true
        };
        let exercise = |handler: &mut Input| {
            handler.keyboard(KeyboardEvent::Pressed {
                code: 0x1d,
                extended: true,
                extended1: false,
            });
            handler.mouse(MouseEvent::ButtonRel {
                x: 2,
                y: 1,
                button: MouseButton::Left,
                pressed: true,
            });
        };
        exercise(&mut input);
        assert_eq!(SENT.load(Ordering::Relaxed), 0);
        input.view_only = false; // simulated input sink only
        gate.authenticated.store(false, Ordering::Release);
        exercise(&mut input);
        assert_eq!(SENT.load(Ordering::Relaxed), 0);
        gate.authenticated.store(true, Ordering::Release);
        exercise(&mut input);
        assert_eq!(SENT.load(Ordering::Relaxed), 0);
        let view = win::Geometry::test_pattern().projection(Default::default(), true);
        gate.set_viewport(Some(view));
        exercise(&mut input);
        assert_eq!(SENT.load(Ordering::Relaxed), 3);
        gate.set_viewport(None);
        exercise(&mut input);
        assert_eq!(SENT.load(Ordering::Relaxed), 3);
        input.keyboard(KeyboardEvent::Released {
            code: 0x1d,
            extended: true,
            extended1: false,
        });
        input.mouse(MouseEvent::ButtonRel {
            x: 100,
            y: 100,
            button: MouseButton::Left,
            pressed: false,
        });
        assert_eq!(SENT.load(Ordering::Relaxed), 5);
        gate.set_viewport(Some(view));
        exercise(&mut input);
        drop(input);
        assert_eq!(SENT.load(Ordering::Relaxed), 10);
    }

    #[test]
    fn ultrawide_clicks_preserve_physical_edges_and_reject_stale_coordinates() {
        let desktop = win::Geometry {
            x: -2560,
            y: -540,
            width: 6400,
            height: 1080,
        };
        for max_kbps in [0, 256, 512] {
            let view = desktop.projection(
                crate::Tuning {
                    max_kbps,
                    ..Default::default()
                },
                true,
            );
            let (w, h) = (view.view.width, view.view.height);
            let click = |x, y| {
                let event = absolute_at(view, desktop, x, y).unwrap();
                // Inspect the event only. No mouse input reaches Windows.
                let mi = unsafe { event.Anonymous.mi };
                assert!(mi
                    .dwFlags
                    .contains(MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_ABSOLUTE));
                (
                    desktop.x + mi.dx * 6400 / 65536,
                    desktop.y + mi.dy * 1080 / 65536,
                )
            };
            assert_eq!(click(0, 0), (-2560, -540));
            assert_eq!(click(w - 1, h - 1), (3839, 539));
            // The primary monitor starts 40% across this virtual desktop.
            // Mixed monitor scale factors must not be applied a second time.
            let edge = w * 2 / 5;
            assert!(click(edge - 1, h / 2).0 < 0 && click(edge + 1, h / 2).0 > 0);
            assert!(absolute_at(view, desktop, w, 0).is_none());
            assert!(absolute_at(view, desktop, 0, h).is_none());
            assert!(absolute_at(view, win::Geometry { x: 0, ..desktop }, 0, 0).is_none());
        }
    }

    #[test]
    fn selected_side_screen_maps_to_the_correct_part_of_the_virtual_desktop() {
        let desktop = win::Geometry {
            x: -3840,
            y: -500,
            width: 11520,
            height: 2660,
        };
        for x0 in [-3840, 0, 3840] {
            let area = win::Geometry {
                x: x0,
                y: if x0 == 0 { 0 } else { -500 },
                width: 3840,
                height: 2160,
            };
            let p = area
                .projection(
                    crate::Tuning {
                        max_kbps: 256,
                        ..Default::default()
                    },
                    true,
                )
                .on_desktop(desktop);
            for (x, y, tx, ty) in [(0, 0, x0, area.y), (959, 539, x0 + 3839, area.y + 2159)] {
                let ev = absolute_at(p, desktop, x, y).unwrap();
                let m = unsafe { ev.Anonymous.mi };
                assert_eq!(m.dwExtraInfo, marker() as usize);
                assert_eq!(desktop.x + m.dx * 11520 / 65536, tx);
                assert_eq!(desktop.y + m.dy * 2660 / 65536, ty);
                assert_eq!(p.projected(tx, ty), Some((x, y)));
            }
            assert_eq!(p.projected(x0 - 1, area.y), None);
            assert!(absolute_at(p, win::Geometry { x: 0, ..desktop }, 20, 20).is_none());
        }
    }

    #[test]
    fn pointer_round_trips_every_pixel() {
        for width in [1, 1366, 1920, 2560, 3840, 5120, 8192] {
            for x in 0..width {
                let raw = normalize(x, width);
                assert_eq!(raw * i32::from(width) / 65536, i32::from(x));
            }
            assert_eq!(normalize(width + 1, width), normalize(width - 1, width));
        }
    }

    #[test]
    fn autorepeat_needs_only_one_release() {
        let mut pressed = Vec::new();
        held(&mut pressed, 1, true);
        held(&mut pressed, 1, true);
        held(&mut pressed, 2, true);
        assert_eq!(pressed, [1, 2]);
        held(&mut pressed, 1, false);
        assert_eq!(pressed, [2]);
    }
}
