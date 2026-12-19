//! Only the input thread may execute desktop actions. It processes physical
//! input first and owns the windows for as long as a privacy request is active.
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::{privacy::Curtain, Gate};

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Action {
    PrivacyOn,
    PrivacyOff,
    Lock,
    Restart,
}

#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionRequest {
    id: u64,
    epoch: u64,
    action: Action,
    #[serde(default)]
    confirmed: bool,
}

#[derive(Clone, Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionState {
    pub id: u64,
    pub privacy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'static str>,
}

pub struct ActionChannel {
    pub requests: mpsc::Sender<ActionRequest>,
    pub states: mpsc::Receiver<ActionState>,
}

pub(super) struct Host {
    requests: mpsc::Receiver<ActionRequest>,
    states: mpsc::Sender<ActionState>,
}

pub(super) fn channel() -> (Host, ActionChannel) {
    let (requests, rx) = mpsc::channel(4);
    let (tx, states) = mpsc::channel(8);
    (
        Host {
            requests: rx,
            states: tx,
        },
        ActionChannel { requests, states },
    )
}

enum Screen {
    Windows(Curtain),
    #[cfg(any(test, feature = "test-pattern"))]
    Test,
}

pub(super) struct Handler {
    channel: Option<Host>,
    screen: Option<Screen>,
    check_at: Instant,
    last_id: u64,
    restarting: Option<(u64, std::process::Child)>,
}

impl Handler {
    pub(super) fn new(channel: Option<Host>, view_only: bool) -> Self {
        let session = Self {
            channel: channel.filter(|_| !view_only),
            screen: None,
            check_at: Instant::now(),
            last_id: 0,
            restarting: None,
        };
        // Advertise support only on the approved control stream. A client
        // connected to an older Node will simply never receive this event.
        session.report(0, None);
        session
    }

    fn report(&self, id: u64, error: Option<&'static str>) -> bool {
        self.channel.as_ref().is_none_or(|tx| {
            tx.states
                .try_send(ActionState {
                    id,
                    privacy: self.screen.is_some(),
                    error,
                })
                .is_ok()
        })
    }

    /// Tear down the curtains before publishing the new local ownership.
    /// This also works during backpressure and while the viewer is offline.
    pub(super) fn local_activity(&mut self) -> bool {
        self.screen.take().is_none() || self.report(0, None)
    }

    pub(super) fn poll(&mut self, gate: &Gate, now: Instant) -> bool {
        let Some(host) = &mut self.channel else {
            return true;
        };
        if host.states.is_closed() || host.requests.is_closed() {
            return false;
        }
        if self.screen.is_some() && now >= self.check_at {
            self.check_at = now + Duration::from_millis(250);
            if !gate.allowed() {
                return self.local_activity();
            }
            let covered = match self.screen.as_mut() {
                Some(Screen::Windows(curtain)) => curtain.refresh().is_ok(),
                #[cfg(any(test, feature = "test-pattern"))]
                Some(Screen::Test) => true,
                None => true,
            };
            if !gate.allowed() {
                return self.local_activity();
            }
            if !covered {
                self.screen = None;
                self.report(0, Some("隐私模式已中断"));
                // Do not silently continue after a display/driver failure.
                return false;
            }
        }
        // Never block the thread that owns raw input and the curtains while
        // Windows waits for another application to save its documents.
        if let Some((id, child)) = self.restarting.as_mut() {
            let id = *id;
            let error = match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(status)) if status.success() => None,
                _ => Some("Windows 未接受重启请求"),
            };
            self.restarting = None;
            return self.report(id, error);
        }
        let Ok(request) = host.requests.try_recv() else {
            return true;
        };
        let id = request.id;
        let error = self.perform(gate, request).err();
        self.restarting.is_some() || self.report(id, error)
    }

    fn perform(&mut self, gate: &Gate, request: ActionRequest) -> Result<(), &'static str> {
        if request.id <= self.last_id {
            return Err("重复的桌面操作");
        }
        self.last_id = request.id;
        if request.epoch == 0
            || !gate.priority.accepts(request.epoch)
            || !gate.started.load(Ordering::Acquire)
            || !gate.presented()
            || !gate.allowed()
        {
            return Err("远程控制已暂停");
        }
        if matches!(request.action, Action::Restart) && !request.confirmed {
            return Err("请先确认重启");
        }
        // A synthetic worker cannot open windows or call a system action.
        if gate.synthetic {
            #[cfg(any(test, feature = "test-pattern"))]
            {
                match request.action {
                    Action::PrivacyOn => self.screen = Some(Screen::Test),
                    Action::PrivacyOff => self.screen = None,
                    Action::Lock | Action::Restart => return Err("模拟桌面不支持系统操作"),
                }
                return Ok(());
            }
            #[cfg(not(any(test, feature = "test-pattern")))]
            return Err("不支持此操作");
        }

        match request.action {
            Action::PrivacyOn if self.screen.is_none() => {
                let curtain = Curtain::show().map_err(|_| "此电脑无法开启隐私模式")?;
                self.screen = Some(Screen::Windows(curtain));
            }
            Action::PrivacyOn => {}
            Action::PrivacyOff => self.screen = None,
            Action::Lock => {
                // SAFETY: no pointers; lock the current interactive session only.
                unsafe { windows::Win32::System::Shutdown::LockWorkStation() }
                    .map_err(|_| "Windows 未接受锁定请求")?;
            }
            Action::Restart => {
                let child = restart().map_err(|_| "Windows 未接受重启请求")?;
                self.restarting = Some((request.id, child));
            }
        }
        Ok(())
    }
}

/// Use the OS utility in the system directory, with constant arguments and
/// no shell. A positive timeout implies forced closure on Windows. Zero
/// and no /f allow applications to block a restart when work is unsaved.
const RESTART_ARGS: [&str; 3] = ["/r", "/t", "0"];

fn restart() -> anyhow::Result<std::process::Child> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt, process::CommandExt};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use windows::Win32::System::{
        SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
    };
    let mut directory = [0u16; 512];
    // SAFETY: a caller-owned writable buffer, checked for truncation.
    let len = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    anyhow::ensure!(len > 0 && len < directory.len());
    let system = PathBuf::from(OsString::from_wide(&directory[..len]));
    anyhow::ensure!(system.is_absolute());
    let child = Command::new(system.join("shutdown.exe"))
        .args(RESTART_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()?;
    Ok(child)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{priority::Priority, win::Geometry};

    fn session() -> (Gate, Handler, ActionChannel) {
        let gate = Gate {
            projection_epoch: Default::default(),
            priority: Priority::new(true),
            authenticated: true.into(),
            started: true.into(),
            synthetic: true,
            viewport: Default::default(),
        };
        gate.set_viewport(Some(
            Geometry::test_pattern().projection(Default::default(), true),
        ));
        let (host, channel) = channel();
        let session = Handler::new(Some(host), false);
        (gate, session, channel)
    }

    fn request(id: u64, epoch: u64, action: Action) -> ActionRequest {
        ActionRequest {
            id,
            epoch,
            action,
            confirmed: false,
        }
    }

    #[test]
    fn view_only_has_no_control_channel() {
        let (host, mut channel) = channel();
        let mut s = Handler::new(Some(host), true);
        assert!(s.local_activity());
        assert!(channel.requests.is_closed());
        assert!(channel.states.try_recv().is_err());
    }

    #[test]
    fn no_actions_without_login_fresh_frame_and_current_turn() {
        let (gate, mut session, mut channel) = session();
        let capabilities = channel.states.try_recv().unwrap();
        assert!(!capabilities.privacy && capabilities.id == 0);
        for (id, epoch) in [(0, 0), (1, 0), (2, 1), (3, 2)] {
            assert!(session
                .perform(&gate, request(id, epoch, Action::PrivacyOn))
                .is_err());
        }
        gate.priority.grant_for_action_test();
        gate.authenticated.store(false, Ordering::Release);
        assert!(session
            .perform(&gate, request(4, 2, Action::PrivacyOn))
            .is_err());
        gate.authenticated.store(true, Ordering::Release);
        let saved = gate.surface().view.take();
        assert!(session
            .perform(&gate, request(5, 2, Action::PrivacyOn))
            .is_err());
        gate.set_viewport(saved);
        gate.started.store(false, Ordering::Release);
        assert!(session
            .perform(&gate, request(6, 2, Action::PrivacyOn))
            .is_err());
        gate.started.store(true, Ordering::Release);
        assert!(session
            .perform(&gate, request(6, 2, Action::PrivacyOn))
            .is_err());
        session
            .perform(&gate, request(7, 2, Action::PrivacyOn))
            .unwrap();
        assert!(session.screen.is_some());
        session
            .perform(&gate, request(8, 2, Action::PrivacyOff))
            .unwrap();
        assert!(session.screen.is_none());
    }

    #[test]
    fn local_dismissal_preempts_a_queued_toggle_and_invalidates_old_epoch() {
        let (gate, mut session, mut channel) = session();
        let _ = channel.states.try_recv().unwrap();
        gate.priority.grant_for_action_test();
        for id in 1..=2 {
            channel
                .requests
                .try_send(request(id, 2, Action::PrivacyOn))
                .unwrap();
        }
        assert!(session.poll(&gate, Instant::now()));
        assert!(channel.states.try_recv().unwrap().privacy);
        gate.priority.new_projection();
        assert!(session.local_activity());
        let dismissed = channel.states.try_recv().unwrap();
        assert_eq!((dismissed.id, dismissed.privacy), (0, false));
        gate.priority.grant_for_action_test();
        assert!(session.poll(&gate, Instant::now()));
        let stale = channel.states.try_recv().unwrap();
        assert_eq!((stale.id, stale.privacy), (2, false));
        assert!(stale.error.is_some());
        drop(channel);
        assert!(!session.poll(&gate, Instant::now()));
    }

    #[test]
    fn restart_needs_confirmation_and_pattern_never_calls_windows() {
        let (gate, mut session, _channel) = session();
        gate.priority.grant_for_action_test();
        assert_eq!(
            session.perform(&gate, request(1, 2, Action::Restart)),
            Err("请先确认重启")
        );
        for (id, action) in [(2, Action::Lock), (3, Action::Restart)] {
            let mut cmd = request(id, 2, action);
            cmd.confirmed = true;
            assert_eq!(session.perform(&gate, cmd), Err("模拟桌面不支持系统操作"));
        }
        assert_eq!(RESTART_ARGS, ["/r", "/t", "0"]);
    }
}
