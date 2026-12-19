//! Only the authenticated session's desktop policy can grant access.
//! The node owner's require_confirm setting controls the additional local
//! prompt. A remote client cannot set or override that choice.

use std::{sync::Arc, time::Duration};

use serde_json::Value;
use tokio::time::{interval, sleep};

use super::{
    desktop::DesktopRequest,
    devices::device_id_hex,
    host::{host_log, unix_ms, ApprovalRequest, Inner},
    mux::OpenContext,
    proto::OpenErr,
};
use crate::net::BoxedStream;

struct Pending<'a>(&'a Inner, u64);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.remove_approval(self.1);
    }
}

fn gone() -> OpenErr {
    OpenErr::new(OpenErr::DENIED, "桌面请求已取消")
}

pub(super) async fn open(
    inner: &Arc<Inner>,
    sid: u64,
    mut request: DesktopRequest,
    ctx: OpenContext,
) -> Result<(BoxedStream, Value), OpenErr> {
    let provider = inner
        .desktop
        .get()
        .ok_or_else(|| OpenErr::new(OpenErr::UNSUPPORTED, "节点不支持桌面共享"))?;
    let wait = inner.approval_timeout();
    let approval = {
        let st = inner.lock();
        let s = st.sessions.get(&sid).ok_or_else(gone)?;
        request.access = st.policy_for(s).desktop_access(request.access)?;
        if !request.access.view_only && !request.local_priority {
            return Err(OpenErr::new(
                OpenErr::UNSUPPORTED,
                "请升级 Nexterm 控制端以支持现场操作优先",
            ));
        }
        // Take the same snapshot for the permission intersection and the
        // owner's confirmation setting. Trusted sign-in exemptions apply
        // only to login, not to new shares when confirmation is enabled.
        st.cfg.auth.require_confirm.then(|| ApprovalRequest {
            id: 0,
            desktop: Some(request.access),
            auth: s.auth,
            device: s.device.as_ref().map(device_id_hex),
            device_name: s.device_name.clone(),
            peer: s.peer.clone(),
            expires_at: unix_ms() + wait.as_millis() as u64,
        })
    };
    let ctrl = ctx.ctrl.clone();
    let cancelled = async {
        let mut tick = interval(Duration::from_millis(150));
        loop {
            tick.tick().await;
            if ctrl.is_closed() {
                return;
            }
        }
    };
    tokio::pin!(cancelled);
    let prompted = approval.is_some();
    if let Some(approval) = approval {
        let (approval, answer) = inner.add_approval(approval);
        let pending = Pending(inner, approval.id);
        host_log(&format!(
            "{} 请求{}，请在节点端确认 [{}]",
            approval.peer,
            request.access.label(false),
            approval.id
        ));
        if let Some(hook) = inner.approval() {
            hook(approval);
        }
        tokio::select! {
            biased;
            _ = &mut cancelled => return Err(gone()),
            _ = sleep(wait) => return Err(OpenErr::new(OpenErr::TIMEOUT, "节点端未及时确认桌面共享")),
            ok = answer => {
                if ok != Ok(true) {
                    return Err(OpenErr::new(OpenErr::DENIED, "节点端拒绝了桌面共享"));
                }
            }
        }
        drop(pending);
    }
    // Refuse a stale reservation if the owner tightened the policy before
    // the worker started. No input or visual capture occurs while pending.
    {
        let st = inner.lock();
        let session = st.sessions.get(&sid).ok_or_else(gone)?;
        if st.cfg.auth.require_confirm != prompted
            || st.policy_for(session).desktop_access(request.access)? != request.access
            || ctrl.is_closed()
        {
            return Err(gone());
        }
    }
    let stream_id = ctx.stream;
    let (stream, info) = tokio::select! {
        biased;
        _ = &mut cancelled => return Err(gone()),
        _ = sleep(Duration::from_secs(12)) => return Err(OpenErr::new(OpenErr::TIMEOUT, "节点桌面服务启动超时")),
        result = provider(request, ctx) => result?,
    };
    if info.access != request.access || ctrl.is_closed() {
        return Err(gone());
    }
    let mut st = inner.lock();
    if ctrl.is_closed() || st.cfg.auth.require_confirm != prompted {
        return Err(gone());
    }
    let s = st.sessions.get_mut(&sid).ok_or_else(gone)?;
    let entry = s.streams.get_mut(&stream_id).ok_or_else(gone)?;
    entry.pending_desktop = false;
    entry.since = unix_ms();
    host_log(&format!(
        "已开始{}（{}） [{} / {}]",
        request.access.label(false),
        if prompted {
            "现场确认"
        } else {
            "按节点设置免确认"
        },
        sid,
        stream_id
    ));
    Ok((
        stream,
        serde_json::to_value(info)
            .map_err(|_| OpenErr::new(OpenErr::PROTOCOL, "桌面握手响应无效"))?,
    ))
}
