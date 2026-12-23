//! The Node is the RDP server. The authenticated OPEN returns a single-use
//! identity for that stream. Never route this connection through a TCP target,
//! a saved credential, the user's RDP certificate database or a proxy.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use nexterm_core::node::desktop::{
    Access, DesktopInfo, DesktopRequest, MonitorLayout, Pointer, Stats, Tuning,
};
use nexterm_core::node::id::NodeId;
use nexterm_core::node::proto::{Ctrl, OpenRequest};
use nexterm_core::node::stream::CtrlSender;
use tokio::sync::mpsc::UnboundedReceiver;

use super::{certs, lock, SessionConfig, SessionCtx, SyncIo, SyncStream};
use crate::node_manager::{self, NodeOpened};

pub(super) struct Share {
    pub stream: SyncStream,
    pub fingerprint: String,
    pub credentials: ironrdp_connector::Credentials,
    pub events: Events,
}

pub(super) struct Events {
    ctrl: CtrlSender,
    rx: UnboundedReceiver<Ctrl>,
    access: Access,
}

pub(super) fn request(s: &SessionConfig) -> Result<(&str, DesktopRequest)> {
    let node = node_manager::session_node(s).context("请选择要共享桌面的远程节点")?;
    ensure!(
        NodeId::parse(node).is_ok() || node_manager::direct_endpoint(node).is_some(),
        "请输入有效的节点 ID 或 IP 地址"
    );
    let d = s
        .desktop
        .as_ref()
        .filter(|_| s.node_desktop())
        .context("不是节点桌面会话")?;
    let tuning = Tuning {
        quality: d.quality,
        max_fps: d.max_fps,
        bandwidth_kbps: d.bandwidth_kbps,
    };
    tuning.validate()?;
    Ok((
        node,
        DesktopRequest {
            initial_monitor: d.initial_monitor,
            local_priority: true,
            access: Access {
                view_only: d.view_only,
                clipboard: d.clipboard && !d.view_only,
                clipboard_files: d.clipboard && d.clipboard_files && !d.view_only,
                audio: d.audio == "local",
            },
            hardware_encoding: d.hardware_encoding,
            tuning,
        },
    ))
}

pub(super) async fn open(ctx: &mut SessionCtx) -> Result<Share> {
    let (node, req) = request(&ctx.session)?;
    let manager = node_manager::route(node)?;
    let opened = manager
        .open(
            node,
            OpenRequest::Desktop { request: req },
            Duration::from_secs(50),
            "节点桌面",
        )
        .await?;
    attach(ctx, opened)
}

pub(super) fn attach(ctx: &mut SessionCtx, opened: NodeOpened) -> Result<Share> {
    // The saved session keeps the IP the user entered. Only this live copy
    // uses the authenticated ID to build the RDP server name.
    ctx.session.node = Some(opened.id.as_str().to_string());
    let NodeOpened {
        ctrl,
        ctrl_rx,
        info,
        stream,
        ..
    } = opened;
    let info: DesktopInfo = serde_json::from_value(info)
        .map_err(|_| anyhow::anyhow!("节点桌面握手失败，请升级两端 Nexterm"))?;
    apply(ctx, &info)?;
    Ok(Share {
        stream: SyncIo::new(stream),
        fingerprint: info.fingerprint,
        credentials: ironrdp_connector::Credentials::UsernamePassword {
            username: info.username,
            password: info.password,
        },
        events: Events {
            ctrl,
            rx: ctrl_rx.context("缺少桌面控制通道")?,
            access: info.access,
        },
    })
}

pub(super) fn apply(ctx: &mut SessionCtx, info: &DesktopInfo) -> Result<()> {
    let (node, req) = request(&ctx.session)?;
    let access = info.access;
    ensure!(
        access.view_only || info.local_priority,
        "请升级目标电脑的 Nexterm Node 以支持现场操作优先"
    );
    ensure!(
        (!req.access.view_only || access.view_only)
            && (!access.clipboard || (req.access.clipboard && !access.view_only))
            && (!access.clipboard_files || (access.clipboard && req.access.clipboard_files))
            && (!access.audio || req.access.audio),
        "节点桌面权限与请求不符"
    );
    ensure!(
        !info.username.is_empty() && !info.password.is_empty() && !info.fingerprint.is_empty(),
        "节点桌面身份信息不完整"
    );
    let hostname = format!(
        "node-{}.nexterm.invalid",
        NodeId::parse(node)
            .map_err(|e| anyhow::anyhow!(e))?
            .as_str()
    );
    // This copy belongs to the live protocol task only, never the saved pane.
    let session = &mut ctx.session;
    session.host = hostname;
    session.username.clear();
    session.password = None;
    session.port = 0;
    session.credential_id = None;
    session.proxy = None;
    session.proxy_profile_id = None;
    session.jump_host = None;
    session.via = None;
    let d = &mut ctx.desktop;
    d.domain.clear();
    d.nla = false;
    d.clipboard = access.clipboard;
    d.clipboard_files = access.clipboard_files;
    d.audio = if access.audio { "local" } else { "off" }.into();
    d.view_only = access.view_only;
    d.color_depth = 32;
    d.resize = "fixed".into();
    lock(&ctx.live).view_only = access.view_only;
    ctx.priority.send_replace(super::Priority {
        paused: !access.view_only,
        ..Default::default()
    });
    Ok(())
}

pub(super) fn verify(pin: Option<&str>, der: &[u8]) -> Result<()> {
    ensure!(
        pin.is_some_and(|expected| expected == certs::fingerprint(der)),
        "节点桌面 TLS 证书与本次加密通道不匹配"
    );
    Ok(())
}

impl Events {
    fn emit(&self, ctx: &SessionCtx, stats: &Stats) {
        if ctx.superseded.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut value = serde_json::to_value(stats).unwrap_or_default();
        value["instanceId"] = ctx.instance_id.clone().into();
        value["channelId"] = ctx.channel_id.into();
        value["viewOnly"] = self.access.view_only.into();
        value["clipboard"] = self.access.clipboard.into();
        value["clipboardFiles"] = self.access.clipboard_files.into();
        value["audio"] = self.access.audio.into();
        {
            let live = lock(&ctx.live);
            value["actions"] = live.actions.supported.into();
            value["privacy"] = live.actions.privacy.into();
        }
        ctx.sink.emit_event("node-desktop-stats", value);
    }

    pub(super) fn connected(&self, ctx: &SessionCtx) {
        lock(&ctx.live).desktop_ctrl = Some(self.ctrl.clone());
        self.pointer(
            ctx,
            Pointer {
                paused: !self.access.view_only,
                ..Default::default()
            },
        );
        self.emit(ctx, &Stats::default());
    }

    fn pointer(&self, ctx: &SessionCtx, mut p: Pointer) {
        if ctx.superseded.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let previous = *ctx.priority.borrow();
        let mut next = super::Priority {
            paused: p.media_epoch & 1 != 0 || (p.paused && !self.access.view_only),
            epoch: p.epoch,
            media_epoch: p.media_epoch,
            clipboard_sequence: previous.clipboard_sequence,
        };
        if next.media_epoch < previous.media_epoch
            || next.epoch < previous.epoch
            || (next.epoch == previous.epoch && previous != next)
        {
            return;
        }
        if previous != next {
            #[cfg(windows)]
            if self.access.clipboard
                && next.media_epoch != previous.media_epoch
                && !next.suspended()
            {
                next.clipboard_sequence = nexterm_clipboard::sequence();
            }
            ctx.priority.send_replace(next);
            if next.media_epoch != previous.media_epoch {
                lock(&ctx.live).volume.set_media_epoch(next.media_epoch);
                ctx.frames.set_media_epoch(next.media_epoch);
            }
            if next.paused || next.media_epoch != previous.media_epoch {
                super::keyhook::release(&ctx.instance_id);
                crate::mcp_desktop::forget(&ctx.instance_id);
            }
        }
        p.paused = next.paused;
        p.remaining_ms = if p.paused && !next.suspended() {
            p.remaining_ms.min(3000)
        } else {
            0
        };
        if next.suspended()
            || !p.visible
            || p.x.is_none_or(|x| x >= p.width)
            || p.y.is_none_or(|y| y >= p.height)
        {
            p.x = None;
            p.y = None;
            p.visible = false;
        }
        let mut value = serde_json::to_value(p).unwrap_or_default();
        value["channelId"] = ctx.channel_id.into();
        value["suspended"] = next.suspended().into();
        value["instanceId"] = ctx.instance_id.clone().into();
        value["inputStamp"] = lock(&ctx.live).input_stamp(next).into();
        ctx.sink.emit_event("node-desktop-pointer", value);
    }

    fn emit_monitors(&self, ctx: &SessionCtx, layout: &MonitorLayout) {
        if ctx.superseded.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut value = serde_json::to_value(layout).unwrap_or_default();
        value["channelId"] = ctx.channel_id.into();
        value["instanceId"] = ctx.instance_id.clone().into();
        ctx.sink.emit_event("node-desktop-monitors", value);
    }

    pub(super) async fn forward(&mut self, ctx: &SessionCtx) {
        let mut last_monitors: Option<MonitorLayout> = None;
        let mut last_stats = Stats::default();
        let mut last_pointer = None;
        while let Some(event) = self.rx.recv().await {
            match event {
                Ctrl::DesktopActionState { state } if !self.access.view_only => {
                    if lock(&ctx.live).actions.receive(state) {
                        self.emit(ctx, &last_stats);
                    }
                }
                Ctrl::DesktopMonitors { layout } => {
                    if !layout.valid()
                        || last_monitors
                            .as_ref()
                            .is_some_and(|last| last.revision >= layout.revision)
                    {
                        continue;
                    }
                    if last_monitors.is_some() {
                        crate::mcp_desktop::forget(&ctx.instance_id);
                    }
                    lock(&ctx.live).monitors = Some(layout.clone());
                    self.emit_monitors(ctx, &layout);
                    last_monitors = Some(layout);
                }
                Ctrl::DesktopStats { stats } => {
                    self.emit(ctx, &stats);
                    last_stats = stats;
                    if let Some(layout) = &last_monitors {
                        self.emit_monitors(ctx, layout);
                    }
                    // A new WebView listener may have missed the last edge.
                    // Repeat locally without spending any more network bytes.
                    if let Some(p) = last_pointer {
                        self.pointer(ctx, p);
                    }
                }
                Ctrl::DesktopPointer { pointer } => {
                    self.pointer(ctx, pointer);
                    last_pointer = Some(pointer);
                }
                _ => {}
            }
        }
        // The byte stream owns the RDP disconnect reason.
        std::future::pending::<()>().await
    }
}

/// In-order barrier. This is emitted through the RDP writer *after* releases,
/// so packets already in TCP, the mux, worker pipes and the RDP decoder have
/// all been consumed before the host may grant control again.
#[derive(Debug)]
pub(super) struct PriorityChannel;

ironrdp_core::impl_as_any!(PriorityChannel);
impl ironrdp_svc::SvcClientProcessor for PriorityChannel {}
impl ironrdp_svc::SvcProcessor for PriorityChannel {
    fn channel_name(&self) -> ironrdp_pdu::gcc::ChannelName {
        ironrdp_pdu::gcc::ChannelName::from_static(b"nxlocal\0")
    }
    fn process(&mut self, _: &[u8]) -> ironrdp_pdu::PduResult<Vec<ironrdp_svc::SvcMessage>> {
        Ok(Vec::new())
    }
}

pub(super) fn priority_ack(stage: &ironrdp_session::ActiveStage, epoch: u64) -> Result<Vec<u8>> {
    let message = ironrdp_svc::SvcMessage::from(epoch.to_le_bytes().to_vec());
    Ok(stage.process_svc_processor_messages::<PriorityChannel>(vec![message].into())?)
}
