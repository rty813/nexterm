//! Tauri actions are bound to a live node desktop and one input turn.
//! Positive replies are matched to a single pending request on that login.
use std::time::Duration;

use nexterm_core::node::{
    desktop::{ActionRequest, ActionState, DesktopAction},
    proto::Ctrl,
};
use tokio::sync::watch;

use super::{lock, DesktopManager, LiveState, Priority};

#[derive(Clone, Default)]
pub(super) struct Session {
    pub(super) supported: bool,
    pub(super) privacy: bool,
    last_request: u64,
    waiting: Option<watch::Sender<Option<ActionState>>>,
}

impl Session {
    pub(super) fn receive(&mut self, state: ActionState) -> bool {
        if state.id == 0 {
            self.supported = true;
        } else if self.last_request != state.id || self.waiting.is_none() {
            return false;
        }
        let changed = self.privacy != state.privacy || state.id == 0;
        self.privacy = state.privacy;
        if state.id > 0 {
            if let Some(sender) = self.waiting.take() {
                let _ = sender.send(Some(state));
            }
        }
        changed
    }
}

impl LiveState {
    pub(super) fn begin_action(
        &mut self,
        priority: Priority,
        stamp: &str,
        action: DesktopAction,
        confirmed: bool,
    ) -> Result<(ActionRequest, watch::Receiver<Option<ActionState>>), String> {
        if self.status != "connected" || self.input_stamp(priority).as_deref() != Some(stamp) {
            return Err("请先取回桌面控制权".into());
        }
        if !self.actions.supported {
            return Err("此节点不支持该操作".into());
        }
        if action == DesktopAction::Restart && !confirmed {
            return Err("请先确认重启".into());
        }
        if self
            .actions
            .waiting
            .as_ref()
            .is_some_and(|tx| !tx.is_closed())
        {
            return Err("正在等待上一次操作完成".into());
        }
        self.actions.last_request = self
            .actions
            .last_request
            .checked_add(1)
            .ok_or("请重新连接桌面")?;
        let (tx, rx) = watch::channel(None);
        self.actions.waiting = Some(tx);
        Ok((
            ActionRequest {
                id: self.actions.last_request,
                epoch: priority.epoch,
                action,
                confirmed,
            },
            rx,
        ))
    }
}

pub(super) async fn wait_for_reply(
    mut rx: watch::Receiver<Option<ActionState>>,
) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(10), rx.changed())
        .await
        .map_err(|_| "节点未响应，请检查桌面状态")?
        .map_err(|_| "节点桌面已断开")?;
    let state = rx.borrow_and_update().clone().ok_or("节点未确认操作")?;
    state.error.map_or(Ok(()), Err)
}

impl DesktopManager {
    pub(crate) async fn node_action(
        &self,
        id: &str,
        action: DesktopAction,
        stamp: &str,
        confirmed: bool,
    ) -> Result<(), String> {
        let rx = {
            let sessions = lock(&self.sessions);
            let e = sessions.get(id).ok_or("桌面已关闭")?;
            if !e.node_desktop || !e.frames.painted() {
                return Err("节点桌面尚未就绪".into());
            }
            let mut live = lock(&e.live);
            let (request, rx) =
                live.begin_action(*e.priority.borrow(), stamp, action, confirmed)?;
            let ctrl = live.desktop_ctrl.as_ref().ok_or("节点桌面已断开")?;
            ctrl.send(&Ctrl::DesktopAction { request })
                .map_err(|e| e.to_string())?;
            rx
        };
        wait_for_reply(rx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TURN: Priority = Priority {
        clipboard_sequence: 0,
        media_epoch: 0,
        epoch: 2,
        paused: false,
    };
    fn state(id: u64, privacy: bool) -> ActionState {
        ActionState {
            id,
            privacy,
            error: None,
        }
    }

    #[tokio::test]
    async fn control_requires_support_live_turn_and_confirmed_restart() {
        let mut live = LiveState::default();
        live.transition("connected", &None);
        let stamp = live.input_stamp(TURN).unwrap();
        assert!(live
            .begin_action(TURN, &stamp, DesktopAction::Lock, false)
            .is_err());
        assert!(live.actions.receive(state(0, false)));
        for priority in [
            Priority {
                epoch: 3,
                paused: true,
                ..TURN
            },
            Priority {
                epoch: 4,
                paused: false,
                ..TURN
            },
        ] {
            assert!(live
                .begin_action(priority, &stamp, DesktopAction::PrivacyOn, false)
                .is_err());
        }
        live.view_only = true;
        assert!(live
            .begin_action(TURN, &stamp, DesktopAction::Lock, false)
            .is_err());
        live.view_only = false;
        assert!(live
            .begin_action(TURN, &stamp, DesktopAction::Restart, false)
            .is_err());
        let (req, ack) = live
            .begin_action(TURN, &stamp, DesktopAction::Restart, true)
            .unwrap();
        assert_eq!(req.epoch, TURN.epoch);
        assert!(req.confirmed);
        let mut error = state(req.id, false);
        error.error = Some("declined".to_owned());
        live.actions.receive(error);
        assert_eq!(wait_for_reply(ack).await.unwrap_err(), "declined");
    }

    #[tokio::test]
    async fn replies_are_per_login_and_local_takeover_clears_privacy() {
        let mut live = LiveState::default();
        live.transition("connected", &None);
        live.actions.receive(state(0, false));
        let stamp = live.input_stamp(TURN).unwrap();
        let (request, ack) = live
            .begin_action(TURN, &stamp, DesktopAction::PrivacyOn, false)
            .unwrap();
        assert!(live
            .begin_action(TURN, &stamp, DesktopAction::PrivacyOn, false)
            .is_err());
        assert!(!live.actions.receive(state(request.id + 1, true)));
        assert!(!live.actions.privacy);
        assert!(live.actions.receive(state(request.id, true)));
        assert!(live.actions.privacy);
        wait_for_reply(ack).await.unwrap();
        assert!(live.actions.receive(state(0, false)));
        assert!(!live.actions.privacy);
        assert!(!live.actions.receive(state(request.id, true)));
        let (_, ack) = live
            .begin_action(TURN, &stamp, DesktopAction::PrivacyOn, false)
            .unwrap();
        live.transition("disconnected", &None);
        assert!(wait_for_reply(ack).await.is_err());
        live.transition("connected", &None);
        live.actions.receive(state(0, false));
        assert!(live
            .begin_action(TURN, &stamp, DesktopAction::Lock, false)
            .is_err());
    }
}
