//! RDP pane: IronRDP's connector and session state machines driven over our own stream
//! (direct, proxy or SSH jump host), modelled on `ironrdp-client`'s event loop.
//!
//! - Security: TLS with optional NLA and certificate pinning (`certs.rs`). Only an explicit
//!   per-host selection uses Standard RDP Security and manual sign-in instead.
//! - Picture: decoded into IronRDP's RGBA image, changed rectangles copied to `FrameOut`.
//! - Ordinary RDP follows the pane over Display Control. Shared desktops keep their native layout.
//! - Clipboard: IronRDP's Windows backend syncs the system clipboard (text, images and,
//!   unless turned off, files and folders in both directions).
//! - Audio: played locally through WASAPI (`ironrdp-rdpsnd-native`) when asked for, on the
//!   dynamic audio channels or the static rdpsnd/rdpdr pair.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use ironrdp_cliprdr::backend::ClipboardMessage;
use ironrdp_connector::connection_activation::ConnectionActivationState;
use ironrdp_connector::sspi::generator::NetworkRequest;
use ironrdp_connector::{ConnectionResult, ConnectorResult, Credentials, DesktopSize, ServerName};
use ironrdp_core::WriteBuf;
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_egfx::client::GraphicsPipelineClient;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_pdu::rdp::capability_sets::{client_codecs_capabilities, MajorPlatformType};
use ironrdp_pdu::rdp::client_info::{CompressionType, TimezoneInfo};
use ironrdp_rdpsnd::client::{RdpsndDvcState, DVC_CHANNEL_NAME, LOSSY_DVC_CHANNEL_NAME};
use ironrdp_session::image::DecodedImage;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_tokio::{single_sequence_step_read, split_tokio_framed, FramedWrite as _, TokioFramed};
use smallvec::SmallVec;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;

use crate::models::{DesktopConfig, SessionConfig};

use super::console::Launch;
use super::frame::{Rect, Region};
use super::{certs, keymap, Control, InputEvent, PaneSize, Priority, SessionCtx, SyncStream};

mod clipboard;
mod graphics;
mod priority;

type Upgraded = TokioFramed<SyncStream>;

/// Kerberos needs a KDC round trip; without a KDC configured CredSSP stays on NTLM and
/// never calls this.
struct NoNetwork;

impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(&mut self, _request: &NetworkRequest) -> ConnectorResult<Vec<u8>> {
        Err(ironrdp_connector::general_err!("Kerberos (KDC) is not supported"))
    }
}

/// The whole error chain: IronRDP's own `Display` only names the category ("CredSSP"),
/// the actual reason (sspi's error and NTSTATUS) is in `source()`.
fn chain(err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut next = err.source();
    while let Some(e) = next {
        let text = e.to_string();
        if !parts.iter().any(|p| p.contains(&text)) {
            parts.push(text);
        }
        next = e.source();
    }
    parts.join(": ")
}

/// A plain-language hint for the failures people actually hit, matched on the error text
/// (NTSTATUS / SSPI codes as sspi prints them, or connector wording).
pub(crate) fn hint(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    Some(if has(&["0xc000006d", "0xc000006a", "0xc0000064", "logondenied", "0x8009030c", "logon failure"]) {
        "用户名或密码错误。使用 Microsoft 账户登录的电脑请填写账户邮箱和账户密码（不是 PIN）；域账户可写成 域\\用户名"
    } else if has(&["0xc0000072"]) {
        "该账户已被禁用"
    } else if has(&["0xc000006f", "0xc0000070"]) {
        "该账户当前不允许在这台电脑上登录（登录时间或工作站限制）"
    } else if has(&["0xc0000071", "0xc0000224"]) {
        "账户密码已过期或需要修改，请先在本机登录修改密码"
    } else if has(&["0xc0000234"]) {
        "账户已被锁定"
    } else if has(&["0xc0000413", "0xc0000015b", "0xc000015b"]) {
        "该账户没有远程桌面登录权限（需要在远程桌面用户组中）"
    } else if has(&["0x80090302"]) {
        "远程电脑不接受这种身份验证方式。Microsoft 账户请写成 MicrosoftAccount\\邮箱；仍然不行可以在会话设置里关闭 NLA"
    } else if has(&["hybrid_required", "hybridrequired", "requires enhanced rdp security with credssp"]) {
        "服务器要求网络级别身份验证 (NLA)，请在会话设置里开启"
    } else if has(&["requires enhanced rdp security with tls or credssp"]) {
        "服务器要求 TLS，请在会话设置里选择 TLS 或 TLS + NLA"
    } else if has(&["ssl_not_allowed", "only supports standard rdp security", "server selected standard_rdp_security"]) {
        "服务器选择了旧版 Standard RDP Security。请先确认服务器身份和网络安全，再到此会话的安全模式中手动选择该选项"
    } else if has(&["clientnewlicenserequest"]) && has(&["rsa public key modulus is shorter"]) {
        "服务器提供的 RDP 授权证书密钥过短，请联系管理员更新服务端或授权证书"
    } else if has(&["credssp"]) {
        "网络级别身份验证 (NLA) 失败。请检查用户名、密码和域；仍然不行可以在会话设置里关闭 NLA，改用远程电脑自己的登录界面"
    } else {
        return None;
    })
}

fn friendly<E: std::error::Error>(err: E) -> anyhow::Error {
    let text = chain(&err);
    match hint(&text) {
        Some(h) => anyhow!("{h}\n{text}"),
        None => anyhow!("{text}"),
    }
}

pub(super) async fn run(ctx: &mut SessionCtx, rx: UnboundedReceiver<Control>) -> Result<()> {
    let share = if ctx.session.node_desktop() {
        Some(super::node::open(ctx).await?)
    } else {
        None
    };
    run_with(ctx, rx, share).await
}

pub(super) async fn run_with(ctx: &SessionCtx, mut rx: UnboundedReceiver<Control>, mut share: Option<super::node::Share>) -> Result<()> {
    let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<priority::ClipboardEvent>();
    #[cfg(windows)]
    let clipboard: Option<clipboard::Backends> = if ctx.desktop.clipboard {
        let priority = ctx.session.node_desktop().then(|| ctx.local_priority());
        match clip::start(clip_tx.clone(), ctx.desktop.clipboard_files, priority) {
            Ok(c) => {
                let c = std::sync::Mutex::new(c);
                Some(std::sync::Arc::new(move || super::lock(&c).factory.build_cliprdr_backend()))
            }
            Err(err) => {
                eprintln!("[rdp] clipboard unavailable: {err:#}");
                None
            }
        }
    } else {
        None
    };
    #[cfg(not(windows))]
    let clipboard: Option<clipboard::Backends> = None;
    drop(clip_tx);

    let mut requested = PaneSize {
        width: ctx.width,
        height: ctx.height,
        scale: if ctx.session.node_desktop() { 0 } else { ctx.scale },
    };
    // A Microsoft account typed as a bare e-mail: NTLM needs it as `MicrosoftAccount\e-mail`
    // (mstsc gets there through Negotiate). Tried as typed first, so AD users who log on with
    // their UPN (alice@corp.example) keep working.
    let mut ms_account = false;
    loop {
        let (stream, _jump, pin, mut events, credentials) = if ctx.session.node_desktop() {
            let share = share.take().context("节点桌面通道已结束，请重新连接")?;
            (share.stream, None, Some(share.fingerprint), Some(share.events), Some(share.credentials))
        } else {
            let (stream, guard) = super::open_stream(ctx).await?;
            (stream, guard, None, None, None)
        };
        // A new login starts without a console.
        ctx.console.stop();
        let channels = Channels {
            clipboard: clipboard.clone(),
            console: &ctx.console,
            metrics: ctx.metrics(),
            volume: super::lock(&ctx.live).volume.new_login(),
        };
        let size = DesktopSize { width: requested.width, height: requested.height };
        let mut connector = build_connector(&ctx.session, &ctx.desktop, size, requested.scale, ms_account, channels);
        if let Some(credentials) = credentials {
            connector.config.credentials = credentials;
            connector.config.autologon = true;
        }
        let (result, framed) = match boxed(connect(ctx, stream, connector, pin.as_deref())).await {
            Ok(ok) => ok,
            Err(err) if !ms_account && may_be_ms_account(ctx, &format!("{err:#}")) => {
                ms_account = true;
                continue;
            }
            Err(err) => return Err(err),
        };
        ctx.state("connected", None);
        let active = boxed(active(ctx, framed, result, &mut rx, &mut clip_rx));
        let flow = if let Some(ev) = events.as_mut() {
            ev.connected(ctx);
            tokio::select! {
                result = active => result?,
                _ = ev.forward(ctx) => return Ok(()),
            }
        } else {
            active.await?
        };
        match flow {
            Flow::Closed => return Ok(()),
            // The server could not resize in place (no display control): log on again
            // at the new size, as mstsc does.
            Flow::Reconnect(size) => {
                requested = size;
                ctx.state("connecting", None);
            }
        }
    }
}

/// NLA failed for an e-mail style user name with no domain: worth one more try as a
/// Microsoft account.
fn may_be_ms_account(ctx: &SessionCtx, error: &str) -> bool {
    let user = ctx.session.username.trim();
    ctx.desktop.nla && !ctx.desktop.uses_standard_rdp_security()
        && error.contains("CredSSP")
        && ctx.desktop.domain.trim().is_empty()
        && !user.contains('\\')
        && user.contains('@')
}

struct Channels<'a> {
    volume: super::audio::PlaybackVolume,
    clipboard: Option<clipboard::Backends>,
    console: &'a super::console::Projection,
    metrics: &'a std::sync::Arc<super::metrics::Metrics>,
}

fn build_connector(
    s: &SessionConfig,
    d: &DesktopConfig,
    desktop_size: DesktopSize,
    scale: u32,
    ms_account: bool,
    channels: Channels<'_>,
) -> ironrdp_connector::ClientConnector {
    let Channels { clipboard, console, metrics, volume } = channels;
    let profile = graphics::Profile::from_desktop(d);
    if !d.node_desktop {
        metrics.set_codec("");
    }
    let color_depth = if d.color_depth == 16 { 16 } else { 32 };
    let codecs = client_codecs_capabilities(&[]).unwrap_or_default();
    let local_audio = d.audio == "local";
    let client_name: String = std::env::var("COMPUTERNAME")
        .unwrap_or_else(|_| "NEXTERM".into())
        .chars()
        .take(15)
        .collect();
    let standard = d.uses_standard_rdp_security();
    // IronRDP includes the configured credentials in Client Info even without AUTOLOGON.
    // Standard RDP cannot authenticate the server, so leave sign-in to the remote screen.
    let (username, mut domain) = if standard { (String::new(), None) } else { split_user(&s.username, &d.domain) };
    if !standard && ms_account && domain.is_none() {
        domain = Some("MicrosoftAccount".to_string());
    }
    #[allow(deprecated)] // Config literals still require enable_audio_playback.
    let config = ironrdp_connector::Config {
        credentials: Credentials::UsernamePassword {
            username,
            password: if standard { String::new() } else { s.password.clone().unwrap_or_default() },
        },
        domain,
        enable_tls: !standard,
        enable_credssp: !standard && d.nla,
        enable_standard_rdp_security: standard,
        rdp_version: ironrdp_pdu::gcc::RdpVersion::V5_PLUS,
        keyboard_type: ironrdp_pdu::gcc::KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size,
        monitor_layout: None,
        desktop_scale_factor: scale,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        connection_type: profile.network,
        remote_application_mode: false,
        rail_support_level: ironrdp_pdu::rdp::capability_sets::RailSupportLevel::empty(),
        enable_audio_capture: false,
        support_dyn_vc_gfx_protocol: color_depth == 32,
        bitmap: Some(ironrdp_connector::BitmapConfig {
            lossy_compression: profile.lossy_bitmap, color_depth, codecs, drawing_orders: false,
        }),
        client_build: 0,
        client_name,
        client_dir: "C:\\Windows\\System32\\mstscax.dll".into(),
        platform: MajorPlatformType::WINDOWS,
        hardware_id: None,
        license_cache: None,
        enable_server_pointer: true,
        autologon: !standard && (d.nla || !s.password.as_deref().unwrap_or_default().is_empty()),
        enable_audio_playback: local_audio,
        audio_playback_mode: None,
        redirect_multiple_audio_devices: false,
        request_data: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        compression_type: Some(CompressionType::K64),
        performance_flags: profile.effects,
        timezone_info: TimezoneInfo::default(),
        dynamic_time_zone: None,
        alternate_shell: String::new(),
        work_dir: String::new(),
    };
    let mut drdynvc = ironrdp_dvc::DrdynvcClient::new().with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new())));
    if !d.node_desktop {
        drdynvc = console.register(drdynvc);
    }
    if color_depth == 32 {
        // A Node monitor switch can reset graphics to identical dimensions.
        // Keep the callback for that signal even when Node reports its own rate.
        let report = Some(metrics.clone());
        let node = d.node_desktop;
        drdynvc = drdynvc.with_dynamic_channel_factory(ironrdp_egfx::CHANNEL_NAME, move || {
            if node {
                graphics::node_pipeline(report.clone())
            } else {
                graphics::pipeline(profile.prefer_420, report.clone())
            }
        });
    }
    if local_audio {
        // The two playback DVCs share the formats negotiated on the reliable channel.
        // Factories, because the server closes and reopens them (e.g. on a device change).
        let start = std::time::Instant::now();
        let audio = RdpsndDvcState::new(super::audio::playback(volume.clone()))
            .with_clock(Box::new(move || start.elapsed()));
        let lossy = audio.clone();
        drdynvc = drdynvc
            .with_dynamic_channel_factory(DVC_CHANNEL_NAME, move || audio.channel())
            .with_dynamic_channel_factory(LOSSY_DVC_CHANNEL_NAME, move || lossy.lossy_channel());
    }
    let client_addr: SocketAddr = ([0, 0, 0, 0], 0).into();
    let mut connector = ironrdp_connector::ClientConnector::new(config, client_addr).with_static_channel(drdynvc);
    if standard {
        connector = connector.with_rc4_encryption();
    }
    // RDPDR must be paired with rdpsnd. Advertise no formats when playback is
    // off. No local devices are shared. The memory volume is opt-in at runtime.
    if d.node_desktop {
        connector.attach_static_channel(super::node::PriorityChannel);
    } else {
        let computer_name = connector.config.client_name.clone();
        connector.attach_static_channel(console.redirector(computer_name));
    }
    let audio: Box<dyn ironrdp_rdpsnd::client::RdpsndClientHandler> = if local_audio {
        super::audio::playback(volume)
    } else {
        Box::new(ironrdp_rdpsnd::client::NoopRdpsndBackend)
    };
    connector.attach_static_channel(ironrdp_rdpsnd::client::Rdpsnd::new(audio));
    if let Some(backends) = clipboard {
        connector.attach_static_channel(clipboard::Clipboard::new(backends));
    }
    connector
}

/// `DOMAIN\user` and `user@domain` in the user name win over the separate domain field.
fn split_user(user: &str, domain: &str) -> (String, Option<String>) {
    let user = user.trim();
    if let Some((d, u)) = user.split_once('\\') {
        return (u.to_string(), Some(d.to_string()).filter(|d| !d.is_empty()));
    }
    let domain = domain.trim();
    (user.to_string(), Some(domain.to_string()).filter(|d| !d.is_empty()))
}

async fn connect(
    ctx: &SessionCtx,
    stream: SyncStream,
    mut connector: ironrdp_connector::ClientConnector,
    node_pin: Option<&str>,
) -> Result<(ConnectionResult, Upgraded)> {
    let host = ctx.session.host.trim().to_string();
    let mut framed = TokioFramed::new(stream);
    let should_upgrade = tokio::time::timeout(Duration::from_secs(30), boxed(ironrdp_tokio::connect_begin(&mut framed, &mut connector)))
        .await
        .map_err(|_| anyhow!("RDP 协商超时"))?
        .map_err(friendly)?;
    let (initial, leftover) = framed.into_inner();
    // connect_begin rejects a protocol the client didn't request. Only PROTOCOL_RDP
    // continues on the same stream. IronRDP then handles the RDP security exchange.
    let (stream, server_public_key) = if connector.config.enable_standard_rdp_security {
        (initial, Vec::new())
    } else {
        let (tls, cert) = boxed(ironrdp_tls::upgrade(initial, &host)).await.context("TLS 握手失败")?;
        use x509_cert::der::Encode as _;
        let der = cert.to_der().context("无法读取服务器证书")?;
        if ctx.session.node_desktop() {
            super::node::verify(node_pin, &der)?;
        } else {
            let verify: super::BoxFuture<'_, Result<()>> = Box::pin(certs::verify(ctx, &der));
            verify.await?;
        }
        let key = ironrdp_tls::extract_tls_server_public_key(&cert)
            .ok_or_else(|| anyhow!("无法读取服务器证书的公钥"))?
            .to_owned();
        (SyncStream::new(Box::new(tls)), key)
    };
    let upgraded = ironrdp_tokio::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = TokioFramed::new_with_leftover(stream, leftover);
    let finalize = finalize_login(upgraded, connector, &mut framed, ServerName::new(host), server_public_key);
    let result = tokio::time::timeout(Duration::from_secs(60), boxed(finalize))
        .await
        .map_err(|_| anyhow!("RDP 登录超时"))?
        .map_err(friendly)?;
    Ok((result, framed))
}

// IronRDP 0.14's connect_finalize wraps an async multitransport callback whose future
// rustc cannot prove Send. Drive its public steps separately for our single TCP stream.
async fn finalize_login(
    _: ironrdp_tokio::Upgraded,
    mut connector: ironrdp_connector::ClientConnector,
    framed: &mut Upgraded,
    host: ServerName,
    server_public_key: Vec<u8>,
) -> ConnectorResult<ConnectionResult> {
    use ironrdp_connector::credssp::{CredsspAuth, CredsspSequence};
    let mut buf = WriteBuf::new();
    if connector.should_perform_credssp() {
        let (sequence, request) = CredsspSequence::init_for_connector(
            &connector, host, server_public_key, CredsspAuth::Ntlm,
        )?;
        let sequence = boxed(ironrdp_tokio::perform_credssp_with_context(
            framed, &mut NoNetwork, &mut buf, sequence, request,
        )).await?;
        connector.complete_credssp(sequence)?;
    }
    loop {
        if connector.should_perform_multitransport() {
            let abort = ironrdp_pdu::rdp::multitransport::MultitransportResponsePdu::E_ABORT;
            boxed(ironrdp_tokio::complete_multitransport(
                &mut connector, framed, ironrdp_connector::MultitransportResult::Failure(abort),
            )).await?;
        } else {
            boxed(ironrdp_tokio::single_sequence_step(framed, &mut connector, &mut buf)).await?;
        }
        if let Some(outcome) = connector.state.take_outcome() {
            return outcome.into_connected();
        }
    }
}

/// See `super::open_stream`: boxing pins the `Send` proof to each call.
fn boxed<'a, T>(f: impl std::future::Future<Output = T> + Send + 'a) -> super::BoxFuture<'a, T> {
    Box::pin(f)
}

enum Flow {
    Closed,
    Reconnect(PaneSize),
}

/// A pane size waiting to be applied (resizing is debounced).
#[derive(Debug, Clone, Copy)]
struct PendingResize {
    target: PaneSize,
    at: Instant,
    attempts: u8,
}

const RESIZE_DEBOUNCE: Duration = Duration::from_millis(400);

impl PendingResize {
    /// A new pane size replaces any retry. An input handoff cancels the
    /// request until control returns. A shared Node never accepts resizes.
    fn request(size: Option<PaneSize>, node: bool, now: Instant) -> Option<Self> {
        let target = size.filter(|_| !node)?;
        Some(Self { target, at: now + RESIZE_DEBOUNCE, attempts: 0 })
    }

    fn retry(self, now: Instant) -> Option<Self> {
        (self.attempts < 5).then(|| Self {
            at: now + Duration::from_secs(1),
            attempts: self.attempts + 1,
            ..self
        })
    }
}

/// Never completes for `None`.
async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

fn paint_deadline(framed: bool, first: bool, start: Instant, now: Instant) -> Instant {
    if framed {
        start
    } else if first {
        (now + Duration::from_millis(100)).min(start + Duration::from_millis(750))
    } else {
        start + Duration::from_millis(16)
    }
}

/// Pane or launch input, as fast-path PDUs.
fn send_input(
    stage: &mut ActiveStage,
    image: &mut DecodedImage,
    db: &mut Database,
    events: Vec<InputEvent>,
) -> Result<Vec<ActiveStageOutput>> {
    let fast = to_fast_path(db, events);
    if fast.is_empty() {
        return Ok(Vec::new());
    }
    stage.process_fastpath_input(image, &fast).map_err(friendly)
}

async fn active(
    ctx: &SessionCtx,
    framed: Upgraded,
    result: ConnectionResult,
    rx: &mut UnboundedReceiver<Control>,
    clip_rx: &mut UnboundedReceiver<priority::ClipboardEvent>,
) -> Result<Flow> {
    let mut console_out = ctx.console.new_outbox();
    let (mut reader, mut writer) = split_tokio_framed(framed);
    let size = result.desktop_size;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.width, size.height);
    ctx.frames.resize(u32::from(size.width), u32::from(size.height));
    let activation_factory = result.activation_factory;
    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();
    // Servers often send a repaint as many narrow bitmap strips. Collect damage against
    // the decoded image, not a separate RGBA copy / IPC message for each incoming PDU.
    let mut damage = Region::default();
    let mut first_paint = true;
    let mut paint_started = Instant::now();
    let mut image_size = (image.width(), image.height());
    let paint_timer = tokio::time::sleep(Duration::ZERO);
    tokio::pin!(paint_timer);
    let mut input = Database::new();
    let node = ctx.session.node_desktop();
    let mut priority = ctx.local_priority();
    if node && priority.borrow().epoch != 0 {
        // A pause could already have arrived during RDP activation.
        priority.mark_changed();
    }
    let mut release_after_reset = false;
    let mut pending: Option<PendingResize> = None;
    let mut timeouts = tokio::time::interval(Duration::from_secs(5));
    // Startup drive and console (`console.rs`).
    let mut announced = false;
    let mut launch = Launch::default();

    loop {
        let resize_at = pending.as_ref().map(|p| p.at);
        let launch_at = launch.due();
        // The launch holds back the picture and the user's input; the damage
        // collected meanwhile is painted as soon as it ends.
        let hidden = launch.hides_desktop();
        let mut launch_input = false;
        // EGFX EndFrame already supplies the paint boundary. Racing a
        // zero-duration Sleep against the next ready PDU can discard whole
        // pictures on a busy stream, even with no renderer backpressure.
        let mut complete_picture = false;
        // A geometry reset invalidates every pointer destination. Release any
        // held keys or buttons before processing input for the new surface.
        if std::mem::take(&mut release_after_reset) {
            for out in send_input(&mut stage, &mut image, &mut input, vec![InputEvent::ReleaseAll])? {
                if let ActiveStageOutput::ResponseFrame(frame) = out {
                    boxed(writer.write_all(&frame)).await.context("RDP 释放输入失败")?;
                }
            }
        }
        // Never let a backlog of input delay a pending change of ownership.
        let poll_input = !node || !priority.has_changed().unwrap_or(true);
        let outputs: Vec<ActiveStageOutput> = tokio::select! {
            change = priority.changed(), if node => {
                change.context("节点桌面控制状态已关闭")?;
                let state = *priority.borrow_and_update();
                priority::handoff(&mut stage, &mut image, &mut input, state, ctx.desktop.view_only)?
            }
            frame = boxed(reader.read_pdu()) => {
                let (action, payload) = frame.context("RDP 连接已断开")?;
                // Without the transport timestamp IronRDP reports zero measured bandwidth.
                let outputs = stage.process(&mut image, action, &payload, reader.last_read_at()).map_err(friendly)?;
                if !node && outputs.iter().any(|o| matches!(o, ActiveStageOutput::GraphicsUpdate(_))) {
                    if action == ironrdp_pdu::Action::FastPath {
                        if let Some(name) = graphics::fast_path_label(&payload) {
                            ctx.metrics().set_codec(name);
                        }
                    } else if !stage.get_dvc::<GraphicsPipelineClient>().is_some_and(|g| g.processor().is_active()) {
                        ctx.metrics().set_codec("RDP Graphics");
                    }
                }
                outputs
            }
            _ = &mut paint_timer, if !damage.is_empty() && !hidden => {
                let stride = usize::from(image.width()) * 4;
                if node {
                    ctx.frames.present_node(damage.take(), image.data(), stride);
                } else {
                    ctx.frames.present(damage.take(), image.data(), stride);
                }
                first_paint = false;
                continue;
            }
            control = rx.recv(), if poll_input => match control {
                None | Some(Control::Close) => {
                    if let Ok(outs) = stage.graceful_shutdown() {
                        for out in outs {
                            if let ActiveStageOutput::ResponseFrame(frame) = out {
                                let _ = boxed(writer.write_all(&frame)).await;
                            }
                        }
                    }
                    return Ok(Flow::Closed);
                }
                // Never let a user key or click land in the Run dialog.
                Some(Control::Input(events)) => {
                    if hidden || node && !priority::release_only(&events) {
                        Vec::new()
                    } else {
                        send_input(&mut stage, &mut image, &mut input, events)?
                    }
                }
                Some(Control::NodeInput { epoch, events }) => {
                    if !node || hidden || ctx.desktop.view_only || !priority::current(&priority, epoch) {
                        Vec::new()
                    } else if !ctx.frames.painted() {
                        send_input(&mut stage, &mut image, &mut input, vec![InputEvent::ReleaseAll])?
                    } else {
                        send_input(&mut stage, &mut image, &mut input, events)?
                    }
                }
                // Ordinary RDP presets are negotiated at login. Node sends
                // live tuning over a separate control channel.
                Some(Control::Tune(_)) => Vec::new(),
                // The server pushes every change; the framebuffer is always current.
                Some(Control::Refresh { .. }) => Vec::new(),
                Some(Control::Resize(size)) => {
                    pending = PendingResize::request(size, node, Instant::now());
                    Vec::new()
                }
            },
            Some(event) = clip_rx.recv() => clipboard_message(&mut stage, event.into_message(&priority)),
            _ = ctx.console.changed() => {
                if ctx.console.take_launch() {
                    launch.start(Instant::now());
                } else if !ctx.console.awaiting_host() {
                    // Stopped, or a host connected (perhaps started by hand).
                    launch.cancel();
                }
                ctx.console.update_drive(&mut stage, &mut announced)
            }
            Some(message) = console_out.recv() => ctx.console.flush(&mut stage, message),
            _ = sleep_until(launch_at) => {
                let keys = launch.step(Instant::now(), ctx.console.awaiting_host());
                launch_input = !keys.is_empty();
                send_input(&mut stage, &mut image, &mut input, keys)?
            }
            _ = sleep_until(resize_at), if rx.is_empty() => {
                let p = pending.take().expect("pending resize");
                let PaneSize { width, height, scale } = p.target;
                let (w, h) = ironrdp_displaycontrol::pdu::MonitorLayoutEntry::adjust_display_size(u32::from(width), u32::from(height));
                if (w, h) == ctx.frames.size() {
                    Vec::new()
                } else {
                    match stage.encode_resize(w, h, Some(scale), None) {
                        Some(frame) => vec![ActiveStageOutput::ResponseFrame(frame.map_err(friendly)?)],
                        // Display control not open yet: try again shortly; servers
                        // without it get a new logon at the new size.
                        None => {
                            pending = p.retry(Instant::now());
                            if pending.is_none() {
                                return Ok(Flow::Reconnect(PaneSize { width: w as u16, height: h as u16, scale }));
                            }
                            Vec::new()
                        }
                    }
                }
            }
            _ = timeouts.tick() => {
                ctx.console.expire();
                // Expires file locks and stalled file transfers.
                match stage.get_svc_processor_mut::<clipboard::Clipboard>() {
                    Some(clip) => match clip.channel.drive_timeouts().map(|m| clipboard_frame(&stage, m)) {
                        Ok(Ok(frame)) if !frame.is_empty() => vec![ActiveStageOutput::ResponseFrame(frame)],
                        Ok(Err(err)) => {
                            eprintln!("[rdp] clipboard: {}", chain(&err));
                            Vec::new()
                        }
                        _ => Vec::new(),
                    },
                    None => Vec::new(),
                }
            }
        };

        // RDPEGFX can reset the output without a DeactivateAll. Mouse coordinates and
        // the IPC framebuffer must use the new dimensions too, not the original handshake.
        let reset = ctx.metrics().take_reset();
        if image_size != (image.width(), image.height()) || (node && reset) {
            image_size = (image.width(), image.height());
            damage.clear();
            first_paint = true;
            release_after_reset = ctx.desktop.node_desktop;
            ctx.frames.resize(u32::from(image_size.0), u32::from(image_size.1));
        }
        for out in outputs {
            match out {
                ActiveStageOutput::ResponseFrame(frame) => {
                    if !frame.is_empty() {
                        boxed(writer.write_all(&frame)).await.context("RDP 写入失败")?;
                    }
                }
                ActiveStageOutput::GraphicsUpdate(r) => {
                    let rect = Rect::new(
                        u32::from(r.left),
                        u32::from(r.top),
                        u32::from(r.right.saturating_sub(r.left)) + 1,
                        u32::from(r.bottom.saturating_sub(r.top)) + 1,
                    );
                    let now = Instant::now();
                    if damage.is_empty() {
                        paint_started = now;
                    }
                    // EGFX output is already frame-complete. Legacy bitmap PDUs have no
                    // such boundary: on a new surface allow a burst to finish, but never
                    // block input or wait forever for a server that paints sparsely.
                    let framed = stage.get_dvc::<GraphicsPipelineClient>().is_some_and(|g| g.processor().is_active());
                    if node && framed && !hidden {
                        complete_picture = true;
                    } else {
                        paint_timer.as_mut().reset(paint_deadline(framed, first_paint, paint_started, now));
                    }
                    damage.add(rect);
                }
                ActiveStageOutput::PointerDefault => ctx.frames.cursor_default(),
                ActiveStageOutput::PointerHidden => ctx.frames.cursor_hidden(),
                ActiveStageOutput::PointerPosition { .. } => {}
                ActiveStageOutput::PointerBitmap(p) => ctx.frames.cursor(
                    u32::from(p.hotspot_x),
                    u32::from(p.hotspot_y),
                    u32::from(p.width),
                    u32::from(p.height),
                    &p.bitmap_data,
                ),
                ActiveStageOutput::DeactivateAll => {
                    // Deactivation-reactivation (e.g. after a resize): new desktop size.
                    let mut activation = activation_factory.create();
                    let mut buf = WriteBuf::new();
                    loop {
                        let written = boxed(single_sequence_step_read(&mut reader, &mut activation, &mut buf))
                            .await
                            .map_err(friendly)?;
                        if written.size().is_some() {
                            boxed(writer.write_all(buf.filled())).await.context("RDP 写入失败")?;
                        }
                        if let ConnectionActivationState::Finalized {
                            desktop_size,
                            share_id,
                            static_channel_chunk_size,
                            enable_server_pointer,
                            pointer_software_rendering,
                            ..
                        } = activation.connection_activation_state()
                        {
                            damage.clear(); // old coordinates / pixels no longer apply
                            image = DecodedImage::new(PixelFormat::RgbA32, desktop_size.width, desktop_size.height);
                            image_size = (desktop_size.width, desktop_size.height);
                            first_paint = true;
                            ctx.frames.resize(u32::from(image_size.0), u32::from(image_size.1));
                            if !stage.reactivate(
                                activation.io_channel_id(),
                                activation.user_channel_id(),
                                share_id,
                                enable_server_pointer,
                                pointer_software_rendering,
                                static_channel_chunk_size,
                            ) {
                                return Err(anyhow!("服务器重新激活会话时给出了无效的通道参数"));
                            }
                            // Fullscreen and resolution changes reactivate the RDP
                            // output. A hidden cursor from the old activation can
                            // remain stuck if the server omits a redundant update.
                            ctx.frames.cursor_default();
                            release_after_reset = ctx.desktop.node_desktop;
                            break;
                        }
                    }
                }
                ActiveStageOutput::Terminate(reason) => {
                    return Err(anyhow!("远程会话已结束：{reason}"));
                }
                _ => {}
            }
        }
        // Emit protocol responses before submitting pixels. Keep the existing
        // two-batch renderer limit and the bitmap timer for incomplete updates.
        if complete_picture && !damage.is_empty() {
            ctx.frames.present_node(damage.take(), image.data(), usize::from(image.width()) * 4);
            first_paint = false;
        }
        if launch_input && launch.sent(Instant::now()) {
            ctx.console.launch_finished();
        }
    }
}

/// IronRDP types its clipboard messages after its own channel, ours is registered as the wrapper.
fn clipboard_frame(
    stage: &ActiveStage,
    messages: ironrdp_cliprdr::CliprdrSvcMessages<ironrdp_cliprdr::Client>,
) -> ironrdp_session::SessionResult<Vec<u8>> {
    let messages: Vec<ironrdp_svc::SvcMessage> = messages.into();
    stage.process_svc_processor_messages::<clipboard::Clipboard>(messages.into())
}

/// One message from the clipboard thread. A clipboard operation that fails (the channel not
/// ready yet, a server that did not negotiate file streams, ...) is logged; the session goes on.
fn clipboard_message(stage: &mut ActiveStage, message: ClipboardMessage) -> Vec<ActiveStageOutput> {
    let Some(clipboard) = stage.get_svc_processor_mut::<clipboard::Clipboard>() else {
        return Vec::new();
    };
    let clip = &mut clipboard.channel;
    let messages = match message {
        ClipboardMessage::SendInitiateCopy(formats) => clip.initiate_copy(&formats),
        ClipboardMessage::SendInitiateFileCopy(files) => clip.initiate_file_copy(files),
        ClipboardMessage::SendFormatData(response) => clip.submit_format_data(response),
        ClipboardMessage::SendInitiatePaste(format) => {
            let sent = clip.initiate_paste(format);
            if sent.is_err() {
                clipboard.fail_paste();
            }
            sent
        }
        ClipboardMessage::SendFileContentsRequest(request) => clip.request_file_contents(request),
        ClipboardMessage::SendFileContentsResponse(response) => clip.submit_file_contents(response),
        ClipboardMessage::Error(err) => {
            eprintln!("[rdp] clipboard: {err}");
            return Vec::new();
        }
        #[allow(unreachable_patterns)]
        _ => return Vec::new(),
    };
    let frame = messages
        .map_err(|e| chain(&e))
        .and_then(|messages| clipboard_frame(stage, messages).map_err(|e| chain(&e)));
    match frame {
        Ok(frame) if !frame.is_empty() => vec![ActiveStageOutput::ResponseFrame(frame)],
        Ok(_) => Vec::new(),
        Err(err) => {
            eprintln!("[rdp] clipboard: {err}");
            Vec::new()
        }
    }
}

fn mouse_button(button: u8) -> Option<MouseButton> {
    Some(match button {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        2 => MouseButton::Right,
        3 => MouseButton::X1,
        4 => MouseButton::X2,
        _ => return None,
    })
}

/// Pane input as fast-path events; `Database` tracks what is held so releases are exact.
fn to_fast_path(db: &mut Database, events: Vec<InputEvent>) -> SmallVec<[FastPathInputEvent; 2]> {
    let mut ops: Vec<Operation> = Vec::new();
    let mut out: SmallVec<[FastPathInputEvent; 2]> = SmallVec::new();
    for event in events {
        match event {
            InputEvent::Key { code, down, .. } => {
                if let Some((extended, sc)) = keymap::scancode(&code) {
                    let scan = Scancode::from_u8(extended, sc);
                    // Database turns a repeated press into break + make. That's useful for
                    // text keys, but a held Shift would become repeated Sticky Keys taps.
                    let modifier = matches!((extended, sc), (_, 0x1D | 0x38) | (false, 0x2A | 0x36) | (true, 0x5B | 0x5C));
                    out.extend(db.apply(ops.drain(..)));
                    if !down || !modifier || !db.is_key_pressed(scan) {
                        out.extend(db.apply([if down { Operation::KeyPressed(scan) } else { Operation::KeyReleased(scan) }]));
                    }
                }
            }
            InputEvent::Text { text } => {
                for c in text.chars() {
                    ops.push(Operation::UnicodeKeyPressed(c));
                    ops.push(Operation::UnicodeKeyReleased(c));
                }
            }
            InputEvent::Move { x, y } => ops.push(Operation::MouseMove(MousePosition { x, y })),
            InputEvent::Button { x, y, button, down } => {
                ops.push(Operation::MouseMove(MousePosition { x, y }));
                if let Some(b) = mouse_button(button) {
                    ops.push(if down { Operation::MouseButtonPressed(b) } else { Operation::MouseButtonReleased(b) });
                }
            }
            InputEvent::Wheel { x, y, dx, dy } => {
                ops.push(Operation::MouseMove(MousePosition { x, y }));
                if dy != 0 {
                    ops.push(Operation::WheelRotations(WheelRotations { is_vertical: true, rotation_units: dy.clamp(-255, 255) }));
                }
                if dx != 0 {
                    ops.push(Operation::WheelRotations(WheelRotations { is_vertical: false, rotation_units: dx.clamp(-255, 255) }));
                }
            }
            InputEvent::ReleaseAll => {
                out.extend(db.apply(ops.drain(..)));
                out.extend(db.release_all());
            }
            InputEvent::CtrlAltDel => {
                let ctrl = Scancode::from_u8(false, 0x1D);
                let alt = Scancode::from_u8(false, 0x38);
                let del = Scancode::from_u8(true, 0x53);
                ops.extend([
                    Operation::KeyPressed(ctrl),
                    Operation::KeyPressed(alt),
                    Operation::KeyPressed(del),
                    Operation::KeyReleased(del),
                    Operation::KeyReleased(alt),
                    Operation::KeyReleased(ctrl),
                ]);
            }
            // RDP shares the system clipboard through CLIPRDR instead.
            InputEvent::Clipboard { .. } => {}
        }
    }
    out.extend(db.apply(ops));
    out
}

#[cfg(windows)]
mod clip {
    use super::*;
    use ironrdp_cliprdr::backend::ClipboardMessageProxy;
    use nexterm_clipboard::{Clipboard, Node, NodeAccess};

    #[derive(Debug, Clone)]
    struct Proxy(UnboundedSender<priority::ClipboardEvent>, Option<tokio::sync::watch::Receiver<Priority>>);

    impl ClipboardMessageProxy for Proxy {
        fn send_clipboard_message(&self, message: ClipboardMessage) {
            let _ = self.0.send(priority::ClipboardEvent::new(message, self.1.as_ref()));
        }
    }

    pub fn start(
        tx: UnboundedSender<priority::ClipboardEvent>,
        files: bool,
        priority: Option<tokio::sync::watch::Receiver<Priority>>,
    ) -> Result<Clipboard> {
        let proxy = Proxy(tx, priority.clone());
        match priority {
            Some(rx) => Ok(Clipboard::node(Node::controller(files, move || {
                let current = *rx.borrow();
                (!current.suspended()).then_some(NodeAccess {
                    media_epoch: current.media_epoch,
                    clipboard_sequence: current.clipboard_sequence,
                    control_epoch: (!current.paused).then_some(current.epoch),
                })
            }, move |message| proxy.send_clipboard_message(message)))),
            None => Clipboard::rdp(proxy, files),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_resolution_is_live_cancellable_and_never_negotiated_on_node() {
        let now = Instant::now();
        let size = PaneSize { width: 1440, height: 900, scale: 150 };
        let mut pending = PendingResize::request(Some(size), false, now).unwrap();
        assert_eq!(pending.at, now + RESIZE_DEBOUNCE);
        for n in 1..=5 {
            pending = pending.retry(pending.at).unwrap();
            assert_eq!(pending.attempts, n);
            assert_eq!(pending.target, size);
        }
        assert!(pending.retry(pending.at).is_none());
        assert!(PendingResize::request(None, false, now).is_none());
        assert!(PendingResize::request(Some(size), true, now).is_none());
        let new = PendingResize::request(Some(size), false, now).unwrap();
        assert_eq!(new.attempts, 0);
    }

    #[tokio::test]
    async fn console_launcher_encodes_one_ordered_unicode_pair_per_frame() {
        use ironrdp_pdu::input::fast_path::{FastPathInput, KeyboardFlags};
        use FastPathInputEvent::{KeyboardEvent as Key, UnicodeKeyboardEvent as Unicode};

        let mut stage = ActiveStageBuilder {
            static_channels: Default::default(),
            user_channel_id: 1001,
            io_channel_id: 1003,
            message_channel_id: None,
            share_id: 1,
            compression_type: None,
            enable_server_pointer: true,
            pointer_software_rendering: false,
        }.build();
        let mut image = DecodedImage::new(PixelFormat::RgbA32, 64, 64);
        let mut db = Database::new();
        let mut launch = Launch::default();
        let started = Instant::now();
        launch.start(started);
        let mut received = Vec::new();
        let mut previous_sent: Option<Instant> = None;
        let mut submitted = false;
        while let Some(due) = launch.due() {
            tokio::time::sleep_until(due).await;
            let keys = launch.step(Instant::now(), true);
            if keys.is_empty() {
                continue;
            }
            let outputs = send_input(&mut stage, &mut image, &mut db, keys).unwrap();
            let [ActiveStageOutput::ResponseFrame(bytes)] = &outputs[..] else { panic!("one keyboard frame") };
            let packet: FastPathInput = ironrdp_core::decode(bytes).unwrap();
            assert!(!submitted, "no input after Enter");
            match packet.input_events() {
                [Key(_, 0x5b), Key(_, 0x13), Key(_, 0x13), Key(_, 0x5b)] => assert!(previous_sent.is_none()),
                [Unicode(down, ch), Unicode(up, released)] => {
                    assert!(down.is_empty());
                    assert_eq!(*up, KeyboardFlags::RELEASE);
                    assert_eq!(ch, released);
                    assert!(Instant::now() - previous_sent.expect("Win+R first") >= Duration::from_millis(8));
                    received.push(*ch);
                }
                [Key(_, 0x1c), Key(_, 0x1c)] => {
                    assert_eq!(String::from_utf16(&received).unwrap(), super::super::console::launch_command());
                    eprintln!("Submitted {} characters after {:?}", received.len(), started.elapsed());
                    submitted = true;
                }
                _ => panic!("expected Win+R, single Unicode pairs, then Enter"),
            }
            let sent = Instant::now();
            assert_eq!(launch.sent(sent), submitted);
            previous_sent = Some(sent);
        }
        assert!(submitted && !launch.hides_desktop());
        assert!(db.release_all().is_empty(), "no modifier or Unicode key stays held");
    }

    fn connector_with_volume(
        desktop: &DesktopConfig,
        volume: super::super::audio::PlaybackVolume,
    ) -> ironrdp_connector::ClientConnector {
        build_connector(
            &SessionConfig::default(),
            desktop,
            DesktopSize { width: 1024, height: 768 },
            100,
            false,
            Channels { clipboard: None, console: &Default::default(), metrics: &Default::default(), volume },
        )
    }

    fn connector_for(desktop: &DesktopConfig) -> ironrdp_connector::ClientConnector {
        connector_with_volume(desktop, Default::default())
    }

    fn audio_connector(mode: &str) -> ironrdp_connector::ClientConnector {
        connector_for(&DesktopConfig { audio: mode.to_owned(), ..DesktopConfig::default() })
    }

    #[test]
    fn standard_rdp_is_explicit_and_never_a_tls_fallback() {
        use ironrdp_connector::Sequence;
        use ironrdp_pdu::{nego::{ConnectionConfirm, ConnectionRequest, ResponseFlags, SecurityProtocol as Protocol}, x224::X224};
        let confirm = ironrdp_core::encode_vec(&X224(ConnectionConfirm::Response {
            flags: ResponseFlags::empty(), protocol: Protocol::empty(),
        })).unwrap();
        let nla = Protocol::SSL | Protocol::HYBRID | Protocol::HYBRID_EX;
        for (profile, expected) in [
            (r#"{}"#, nla),
            (r#"{"nla":false}"#, Protocol::SSL),
            (r#"{"nodeDesktop":true,"nla":false,"standardRdpSecurity":true}"#, Protocol::SSL),
            (r#"{"standardRdpSecurity":true}"#, Protocol::empty()),
        ] {
            let desktop = serde_json::from_str(profile).unwrap();
            let mut client = connector_for(&desktop);
            let mut buf = WriteBuf::new();
            client.step_no_input(&mut buf).unwrap();
            let request: X224<ConnectionRequest> = ironrdp_core::decode(buf.filled()).unwrap();
            assert_eq!(request.0.protocol, expected, "{profile}");
            buf.clear();
            let result = client.step(&confirm, None, &mut buf);
            if expected.is_standard_rdp_security() {
                result.unwrap();
                client.mark_security_upgrade_as_done();
                assert!(!client.should_perform_credssp());
            } else {
                let error = chain(&result.unwrap_err());
                assert!(error.contains("server selected STANDARD_RDP_SECURITY"), "{error}");
                assert!(hint(&error).unwrap().contains("Standard RDP Security"));
            }
        }
    }

    #[test]
    fn standard_rdp_leaves_saved_credentials_out_of_the_handshake() {
        let session = SessionConfig {
            username: "alice".into(), password: Some("saved".into()), ..Default::default()
        };
        let desktop = DesktopConfig {
            standard_rdp_security: true, domain: "corp".into(), ..Default::default()
        };
        let client = build_connector(
            &session, &desktop, DesktopSize { width: 1024, height: 768 }, 100, false,
            Channels { clipboard: None, console: &Default::default(), metrics: &Default::default(), volume: Default::default() },
        );
        assert!(!client.config.autologon && client.config.domain.is_none());
        assert!(matches!(client.config.credentials, Credentials::UsernamePassword { username, password }
            if username.is_empty() && password.is_empty()));
    }

    /// xrdp 0.9 and gateways like it declare a 512-bit licensing key whose modulus has 511
    /// significant bits (issue #40). Shorter keys stay refused, also when zeros pad them to 64 bytes.
    #[test]
    fn legacy_security_accepts_511_bit_keys_but_not_shorter_ones() {
        use ironrdp_connector::{LicenseExchangeSequence, LicenseRng, Sequence};
        use ironrdp_pdu::mcs::{SendDataIndication, SendDataRequest};
        use ironrdp_pdu::rdp::server_license::{cert::CertificateType, LicensePdu};
        use ironrdp_pdu::x224::X224;

        #[derive(Debug)]
        struct Fixed;
        impl LicenseRng for Fixed {
            fn fill_secrets(&self, random: &mut [u8; 32], premaster: &mut [u8; 48]) {
                random.fill(1);
                *premaster = std::array::from_fn(|i| i as u8);
            }
        }
        #[derive(Debug)]
        struct NoCache;
        impl ironrdp_connector::LicenseCache for NoCache {
            fn get_license(&self, _: ironrdp_pdu::rdp::server_license::LicenseInformation) -> ConnectorResult<Option<Vec<u8>>> {
                Ok(None)
            }
            fn store_license(&self, _: ironrdp_pdu::rdp::server_license::LicenseInformation) -> ConnectorResult<()> {
                Ok(())
            }
        }
        // The Server License Request of xrdp 0.9.24 (`g_lic1` in libxrdp/xrdp_sec.c).
        let request = include_bytes!("rdp/xrdp_license_request.pdu");
        let answer = |user_data: Vec<u8>| {
            let input = ironrdp_core::encode_vec(&X224(SendDataIndication {
                initiator_id: 1002, channel_id: 1003, user_data: user_data.into(),
            })).unwrap();
            let mut licensing = LicenseExchangeSequence::new(1003, String::new(), None, [0; 4], std::sync::Arc::new(NoCache));
            licensing.rng = std::sync::Arc::new(Fixed);
            let mut out = WriteBuf::new();
            licensing.step(&input, None, &mut out).map_err(|e| chain(&e))?;
            let sent: X224<SendDataRequest<'_>> = ironrdp_core::decode(out.filled()).unwrap();
            match ironrdp_core::decode(&sent.0.user_data).unwrap() {
                LicensePdu::ClientNewLicenseRequest(pdu) => Ok::<_, String>(pdu.encrypted_premaster_secret),
                other => panic!("unexpected answer {other:?}"),
            }
        };

        // Both ciphertexts are message^e mod n, computed outside this code. Licensing adds the padding itself.
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex(&answer(request.to_vec()).unwrap()), concat!(
            "b0a582a76bc64197fb26f81a139b26669d0c95da8ad0e80207c5224b0f22cb1c",
            "ca70842616f5dd54ffd6a50d14d974cf20f24d2d1fcec613fdfca4cffa53fe44",
            "0000000000000000",
        ));
        let with_key = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut pdu: LicensePdu = ironrdp_core::decode(request).unwrap();
            let LicensePdu::ServerLicenseRequest(license) = &mut pdu else { panic!() };
            let CertificateType::Proprietary(cert) = &mut license.server_certificate.as_mut().unwrap().certificate else { panic!() };
            edit(&mut cert.public_key.modulus);
            let key = cert.public_key.clone();
            (ironrdp_core::encode_vec(&pdu).unwrap(), key)
        };
        // The Security Exchange encrypts the client random with the same kind of key.
        let random: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(hex(&with_key(&|_| ()).1.encrypt_client_random(&random).unwrap()), concat!(
            "2de9aa4a7b7406a260712aa1b6e1cca456cefbab49093fe9001a3c0493099ed1",
            "f3674484fcbb4256f8be90e96ecb65710f654578524699b45569f1cb7b97655d",
        ));

        // The width stays 64 bytes; only the top byte, and so the number of significant bits, changes.
        for (top, accepted) in [(0xff, true), (0x7f, true), (0x3f, false), (0, false)] {
            let (pdu, key) = with_key(&|modulus| {
                modulus[..63].fill(0xff);
                modulus[63] = top;
            });
            assert_eq!(key.encrypt_client_random(&random).is_ok(), accepted, "{top:#x}");
            match answer(pdu) {
                Ok(_) => assert!(accepted, "{top:#x}"),
                Err(error) => {
                    assert!(!accepted, "{error}");
                    assert!(hint(&error).unwrap().contains("授权证书"), "{error}");
                }
            }
        }
    }

    #[test]
    fn profile_controls_server_preferences_without_touching_depth_or_node_negotiation() {
        use ironrdp_pdu::gcc::ConnectionType;
        use ironrdp_pdu::rdp::client_info::PerformanceFlags as Flags;
        use nexterm_core::node::desktop::Quality;
        for (quality, network, lossy, reduced, smooth) in [
            (Quality::Auto, ConnectionType::Autodetect, true, false, true),
            (Quality::Custom, ConnectionType::Autodetect, true, false, true),
            (Quality::Speed, ConnectionType::BroadbandLow, true, true, false),
            (Quality::Quality, ConnectionType::Lan, false, false, true),
            (Quality::Text, ConnectionType::Wan, false, true, true),
        ] {
            let desktop = DesktopConfig { quality, color_depth: 16, ..Default::default() };
            let mut client = connector_for(&desktop);
            assert!(client.get_static_channel_processor::<super::super::node::PriorityChannel>().is_none());
            assert_eq!(client.config.connection_type, network);
            let bitmap = client.config.bitmap.as_ref().unwrap();
            assert_eq!(bitmap.color_depth, 16);
            assert_eq!(bitmap.lossy_compression, lossy);
            assert_eq!(client.config.desktop_size.width, 1024);
            assert_eq!(client.config.desktop_size.height, 768);
            assert_eq!(client.config.performance_flags.contains(Flags::DISABLE_WALLPAPER | Flags::DISABLE_FULLWINDOWDRAG), reduced);
            assert_eq!(client.config.performance_flags.contains(Flags::ENABLE_FONT_SMOOTHING), smooth);

            let shared = DesktopConfig { quality, node_desktop: true, color_depth: 32, ..Default::default() };
            let mut client = connector_for(&shared);
            assert!(client.get_static_channel_processor::<super::super::node::PriorityChannel>().is_some());
            assert!(client.get_static_channel_processor::<ironrdp_rdpdr::Rdpdr>().is_none());
            assert_eq!(client.config.connection_type, ConnectionType::Lan);
            assert_eq!(client.config.performance_flags, Flags::default() - Flags::DISABLE_FULLWINDOWDRAG);
            assert!(client.config.bitmap.as_ref().unwrap().lossy_compression);
            assert!(!graphics::Profile::from_desktop(&shared).prefer_420);
        }
    }

    #[test]
    fn gfx_channel_matches_the_advertised_color_depth() {
        for (color_depth, gfx) in [(32, true), (16, false)] {
            let desktop = DesktopConfig { color_depth, ..DesktopConfig::default() };
            let mut client = connector_for(&desktop);
            assert_eq!(client.config.support_dyn_vc_gfx_protocol, gfx);
            assert_eq!(client.get_static_channel_processor::<ironrdp_dvc::DrdynvcClient>().unwrap()
                .has_registered_dvc::<GraphicsPipelineClient>(), gfx);
        }
    }

    #[test]
    fn gfx_resize_and_two_separate_strips_are_committed_at_end_frame() {
        use ironrdp_dvc::DvcProcessor as _;
        use ironrdp_egfx::pdu::*;
        use ironrdp_pdu::geometry::ExclusiveRectangle;
        let metrics = std::sync::Arc::new(super::super::metrics::Metrics::default());
        let mut gfx = graphics::pipeline(false, Some(metrics.clone()));
        let send = |gfx: &mut GraphicsPipelineClient, pdu| {
            let raw = ironrdp_core::encode_vec(&pdu).unwrap();
            gfx.process(1, &ironrdp_graphics::zgfx::wrap_uncompressed(&raw)).unwrap()
        };
        gfx.start(1).unwrap();
        send(&mut gfx, GfxPdu::CapabilitiesConfirm(CapabilitiesConfirmPdu::from_typed(&CapabilitySet::V8 { flags: CapabilitiesV8Flags::SMALL_CACHE })));
        send(&mut gfx, GfxPdu::ResetGraphics(ResetGraphicsPdu { width: 64, height: 128, monitors: vec![] }));
        assert!(metrics.codec().is_empty(), "negotiation does not establish a codec");
        assert!(metrics.take_reset());
        assert!(!metrics.take_reset());
        send(&mut gfx, GfxPdu::ResetGraphics(ResetGraphicsPdu { width: 64, height: 128, monitors: vec![] }));
        assert!(metrics.take_reset(), "same-sized monitor switch must still invalidate input");
        let mut image = DecodedImage::new(ironrdp_graphics::image_processing::PixelFormat::RgbA32, 32, 32);
        let drain = |gfx: &mut GraphicsPipelineClient, image: &mut DecodedImage|
            ironrdp_session::composite_graphics_pipeline(gfx, image).unwrap();
        assert!(drain(&mut gfx, &mut image).reset);
        assert_eq!((image.width(), image.height()), (64, 128));
        send(&mut gfx, GfxPdu::CreateSurface(CreateSurfacePdu { surface_id: 1, width: 64, height: 128, pixel_format: PixelFormat::XRgb }));
        send(&mut gfx, GfxPdu::MapSurfaceToOutput(MapSurfaceToOutputPdu { surface_id: 1, output_origin_x: 0, output_origin_y: 0 }));
        send(&mut gfx, GfxPdu::StartFrame(StartFramePdu { frame_id: 1, timestamp: Timestamp { hours: 0, minutes: 0, seconds: 0, milliseconds: 0 } }));
        for top in [0, 64] {
            send(&mut gfx, GfxPdu::SolidFill(SolidFillPdu {
                surface_id: 1, fill_pixel: Color { r: 100, g: 50, b: 25, xa: 255 },
                rectangles: vec![ExclusiveRectangle { left: 0, top, right: 64, bottom: top + 64 }],
            }));
            assert!(drain(&mut gfx, &mut image).region.is_none(), "don't expose half a desktop");
        }
        assert_eq!(send(&mut gfx, GfxPdu::EndFrame(EndFramePdu { frame_id: 1 })).len(), 1, "frame acknowledgement");
        assert!(drain(&mut gfx, &mut image).region.is_some());
        assert_eq!(metrics.codec(), "RDPGFX SolidFill");
        for px in image.data().chunks_exact(4) { assert_eq!(&px[..3], &[100, 50, 25]); }
        gfx.close(1);
        assert!(metrics.codec().is_empty());
    }

    #[test]
    fn legacy_repaint_is_bounded_and_framed_damage_never_waits_for_more_tiles() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(paint_deadline(false, true, start, start + ms(60)), start + ms(160));
        assert_eq!(paint_deadline(false, true, start, start + ms(740)), start + ms(750));
        assert_eq!(paint_deadline(false, false, start, start + ms(8)), start + ms(16));
        assert_eq!(paint_deadline(true, true, start, start), start);
    }

    #[test]
    fn redirection_is_available_without_turning_on_audio_playback() {
        for (mode, enabled) in [("local", true), ("off", false), ("remote", false)] {
            let mut client = audio_connector(mode);
            assert_eq!(client.config.audio_playback_mode() == ironrdp_connector::AudioPlaybackMode::Client, enabled);
            assert!(client.get_static_channel_processor::<ironrdp_rdpsnd::client::Rdpsnd>().is_some());
            assert!(client.get_static_channel_processor::<ironrdp_rdpdr::Rdpdr>().unwrap().drive_hotplug_available());
        }
    }

    #[test]
    fn audio_volume_pdus_reach_playout_without_unmuting_the_pane() {
        use ironrdp_rdpsnd::pdu::{
            AudioFormat, ServerAudioFormatPdu, ServerAudioOutputPdu, Version, VolumePdu, WaveFormat,
        };
        use ironrdp_svc::SvcProcessor as _;
        for node_desktop in [false, true] {
            let pane = super::super::audio::PlaybackVolume::default();
            pane.set_local(0);
            let volume = pane.new_login();
            let config = DesktopConfig { node_desktop, audio: "local".into(), ..Default::default() };
            let mut client = connector_with_volume(&config, volume.clone());
            let sound = client.get_static_channel_processor_mut::<ironrdp_rdpsnd::client::Rdpsnd>().unwrap();
            let formats = ServerAudioOutputPdu::AudioFormat(ServerAudioFormatPdu {
                version: Version::V8,
                formats: vec![AudioFormat {
                    format: WaveFormat::PCM, n_channels: 2, n_samples_per_sec: 44100,
                    n_avg_bytes_per_sec: 176400, n_block_align: 4, bits_per_sample: 16, data: None,
                }],
            });
            sound.process(&ironrdp_core::encode_vec(&formats).unwrap()).unwrap();
            let mut training = vec![6, 0x23, 0xfc, 3, 0xda, 0x89, 0, 4];
            training.resize(1024, 0);
            sound.process(&training).unwrap();
            let mut update = |left, right| {
                let pdu = ServerAudioOutputPdu::Volume(VolumePdu { volume_left: left, volume_right: right });
                sound.process(&ironrdp_core::encode_vec(&pdu).unwrap()).unwrap();
            };
            let playout = || {
                let mut pcm = [20_000i16, -20_000];
                volume.apply(&mut pcm, 2);
                pcm
            };
            assert_eq!(playout(), [0, 0]);
            update(u16::MAX, 0);
            assert_eq!(playout(), [0, 0]);
            pane.set_local(50);
            assert_eq!(playout(), [10_000, 0]);
            update(0, 0);
            assert_eq!(playout(), [0, 0]);
            update(u16::MAX, u16::MAX);
            assert_eq!(playout(), [10_000, -10_000]);
        }
    }

    #[test]
    fn audio_training_echoes_the_size_of_the_whole_packet() {
        use ironrdp_rdpsnd::pdu::{AudioFormat, ServerAudioFormatPdu, ServerAudioOutputPdu, Version, WaveFormat};
        use ironrdp_svc::SvcProcessor as _;

        let mut client = audio_connector("local");
        let sound = client.get_static_channel_processor_mut::<ironrdp_rdpsnd::client::Rdpsnd>().unwrap();
        let formats = ServerAudioOutputPdu::AudioFormat(ServerAudioFormatPdu {
            version: Version::V8,
            formats: vec![AudioFormat {
                format: WaveFormat::PCM, n_channels: 2, n_samples_per_sec: 44100,
                n_avg_bytes_per_sec: 176400, n_block_align: 4, bits_per_sample: 16, data: None,
            }],
        });
        sound.process(&ironrdp_core::encode_vec(&formats).unwrap()).unwrap();

        // MS-RDPEA 4.1.3: a 1024-byte probe including 8 header bytes.
        let mut training = vec![6, 0x23, 0xfc, 3, 0xda, 0x89, 0, 4];
        training.resize(1024, 0);
        let replies = sound.process(&training).unwrap();
        assert_eq!(replies.len(), 1);
        let confirm = replies[0].encode_unframed_pdu().unwrap();
        assert_eq!(confirm[0], 6);
        assert_eq!(&confirm[4..], &training[4..8], "echo the timestamp and wPackSize, not 1016");
    }

    #[test]
    fn credssp_failures_get_a_hint() {
        let wrong = "CredSSP: InternalError: logon failed; status is 0xC000006D";
        assert!(hint(wrong).unwrap().contains("密码错误"));
        assert!(hint("CredSSP").unwrap().contains("NLA"));
        assert!(hint("server only supports Standard RDP Security").unwrap().contains("安全模式"));
        assert!(hint("[ClientNewLicenseRequest] IO error: RSA public key modulus is shorter than 511 bits")
            .unwrap().contains("授权证书"));
        assert!(hint("read frame: connection reset").is_none());
        assert!(hint("CredSSP: InvalidToken: x; status is NSTATUS code 0x80090302").unwrap().contains("MicrosoftAccount"));
    }

    #[test]
    fn user_names_carry_their_domain() {
        assert_eq!(split_user("CORP\\alice", "other"), ("alice".into(), Some("CORP".into())));
        assert_eq!(split_user("alice", " CORP "), ("alice".into(), Some("CORP".into())));
        assert_eq!(split_user("alice@corp.example", ""), ("alice@corp.example".into(), None));
        assert_eq!(split_user("bob", ""), ("bob".into(), None));
    }

    #[test]
    fn modifier_repeat_is_not_a_series_of_taps() {
        let key = |code: &str, down| InputEvent::Key { code: code.into(), key: String::new(), down };
        for code in ["ShiftLeft", "ShiftRight", "ControlRight", "AltLeft", "MetaLeft"] {
            let mut db = Database::new();
            let mut events = vec![key(code, true); 8];
            events.push(key(code, false));
            assert_eq!(to_fast_path(&mut db, events).len(), 2, "{code}: exactly one make and one break");
            assert!(db.release_all().is_empty());
            assert_eq!(to_fast_path(&mut db, vec![key(code, true), InputEvent::ReleaseAll]).len(), 2);
        }
        let mut db = Database::new();
        assert_eq!(to_fast_path(&mut db, vec![key("KeyA", true); 2]).len(), 3, "text still repeats");
    }

    #[test]
    fn keys_buttons_and_releases_become_fast_path_events() {
        let mut db = Database::new();
        let events = to_fast_path(
            &mut db,
            vec![
                InputEvent::Key { code: "KeyA".into(), key: "a".into(), down: true },
                InputEvent::Button { x: 5, y: 6, button: 0, down: true },
                InputEvent::Key { code: "Unidentified".into(), key: String::new(), down: true },
            ],
        );
        // key down, mouse move, button down
        assert_eq!(events.len(), 3);
        assert!(db.is_key_pressed(Scancode::from_u8(false, 0x1E)));
        let released = to_fast_path(&mut db, vec![InputEvent::ReleaseAll]);
        assert_eq!(released.len(), 2, "the key and the button are lifted");
        assert!(!db.is_key_pressed(Scancode::from_u8(false, 0x1E)));
        let sas = to_fast_path(&mut db, vec![InputEvent::CtrlAltDel]);
        assert_eq!(sas.len(), 6);
    }
}
