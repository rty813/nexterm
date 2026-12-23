//! Loopback compatibility and bandwidth checks. No wall-clock perf assertions
//! in CI. The ignored tests exercise the production RDP client, not a decoder stub.

mod rdp_test;
mod vnc_test;
#[cfg(nexterm_webview_lab)]
mod webview_test;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use super::frame::{FrameOut, FrameSink, MSG_BATCH};
use super::{
    lock, node, rdp, Control, DesktopConfig, InputEvent, ProtocolType, SessionConfig, SessionCtx,
};
use crate::manager::{HostKeyDecision, HostKeyPrompt, TerminalSink};

#[derive(Default)]
struct Probe {
    pin: Option<String>,
    events: Mutex<Vec<Value>>,
    pointers: Mutex<Vec<Value>>,
    monitors: Mutex<Vec<Value>>,
    surfaces: Mutex<Vec<u64>>,
    sequence: AtomicU32,
    batches: AtomicU32,
}

impl TerminalSink for Probe {
    fn emit_output(&self, _: &str, _: &[u8]) {}
    fn emit_state(&self, _: &str, status: &str, _: Option<String>) {
        eprintln!("desktop: {status}");
    }
    fn emit_event(&self, name: &str, payload: Value) {
        if name == "node-desktop-stats" {
            lock(&self.events).push(payload);
        } else if name == "node-desktop-monitors" {
            lock(&self.monitors).push(payload);
        } else if name == "node-desktop-pointer" {
            lock(&self.pointers).push(payload);
        }
    }
    fn confirm_host_key(
        &self,
        _: &str,
        prompt: HostKeyPrompt,
    ) -> oneshot::Receiver<HostKeyDecision> {
        let (tx, rx) = oneshot::channel();
        assert_eq!(self.pin.as_deref(), Some(prompt.fingerprint.as_str()));
        let _ = tx.send(HostKeyDecision::AcceptOnce);
        rx
    }
}

struct FrameProbe(Arc<Probe>);
impl FrameSink for FrameProbe {
    fn send(&self, frame: Vec<u8>) -> bool {
        if frame[0] == super::frame::MSG_RESIZE && frame.len() == 13 {
            lock(&self.0.surfaces).push(u64::from_le_bytes(frame[5..13].try_into().unwrap()));
        }
        if frame[0] == MSG_BATCH {
            self.0.sequence.store(
                u32::from_le_bytes(frame[1..5].try_into().unwrap()),
                Ordering::Relaxed,
            );
            self.0.batches.fetch_add(1, Ordering::Relaxed);
        }
        true
    }
}

fn context(s: SessionConfig, probe: Arc<Probe>) -> SessionCtx {
    let desktop = s.desktop.clone().unwrap();
    SessionCtx {
        channel_id: 42,
        metrics: Default::default(),
        priority: tokio::sync::watch::channel(super::Priority::default()).0,
        console: Default::default(),
        instance_id: "rdp-node-test".into(),
        session: s,
        desktop,
        frames: Arc::new(FrameOut::new(Box::new(FrameProbe(probe.clone())))),
        sink: probe,
        width: 1280,
        height: 720,
        scale: 100,
        superseded: Default::default(),
        live: Default::default(),
    }
}

fn session() -> SessionConfig {
    SessionConfig {
        protocol: ProtocolType::Rdp,
        host: "127.0.0.1".into(),
        username: "rdptest".into(),
        desktop: Some(DesktopConfig {
            nla: false,
            clipboard: false,
            clipboard_files: false,
            audio: "off".into(),
            resize: "fixed".into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn rdp_and_vnc_dial_the_shared_proxy_and_do_not_retry_directly() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let storage = crate::storage::Storage::new(dir.path().to_owned()).unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = target.local_addr().unwrap().port();
    let data = serde_json::json!([{
        "id": "shared", "name": "Office",
        "proxy": { "kind": "http", "host": "127.0.0.1", "port": proxy.local_addr().unwrap().port() }
    }]);
    let sealed = crate::local_secrets::Kind::ProxyProfiles.protect(data).unwrap();
    crate::local_secrets::write_atomic(&dir.path().join("proxy_profiles.json"), &sealed).unwrap();

    for (protocol, accepted) in [(ProtocolType::Rdp, true), (ProtocolType::Vnc, false)] {
        let mut s = session();
        s.protocol = protocol;
        s.port = port;
        s.proxy_profile_id = Some("shared".into());
        storage.resolve_session(&mut s).unwrap();
        let ctx = context(s, Arc::new(Probe::default()));
        let fake_proxy = async {
            let (mut stream, _) = proxy.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
                assert!(request.len() < 4096);
            }
            assert!(request.starts_with(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n").as_bytes()));
            if accepted {
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\nproxy").await.unwrap();
            } else {
                stream.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await.unwrap();
            }
        };
        let (result, ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(super::open_stream(&ctx), fake_proxy)
        }).await.unwrap();
        if accepted {
            let (mut stream, _) = result.unwrap();
            let mut bytes = [0; 5];
            stream.read_exact(&mut bytes).await.unwrap();
            assert_eq!(&bytes, b"proxy");
        } else {
            let err = result.err().expect("a rejected CONNECT must not fall back to direct");
            assert!(format!("{err:#}").contains("502"));
        }
        assert!(timeout(Duration::from_millis(100), target.accept()).await.is_err());
    }
}

async fn wait_frame(frames: &FrameOut, probe: &Probe) {
    timeout(Duration::from_secs(15), async {
        loop {
            frames.ack(probe.sequence.load(Ordering::Relaxed));
            if probe.batches.load(Ordering::Relaxed) >= 2 {
                if let Some(img) = frames.snapshot(None) {
                    if img
                        .rgba
                        .chunks_exact(4)
                        .any(|p| p[0] != p[1] || p[1] != p[2])
                    {
                        return;
                    }
                }
            }
            sleep(Duration::from_millis(16)).await;
        }
    })
    .await
    .expect("no complete, non-blank desktop");
}

#[test]
fn node_pins_never_fall_back_to_user_trust() {
    let pin = super::certs::fingerprint(b"local certificate");
    assert!(node::verify(Some(&pin), b"local certificate").is_ok());
    assert!(node::verify(Some(&pin), b"another certificate").is_err());
    assert!(node::verify(None, b"local certificate").is_err());
}

#[test]
fn legacy_node_can_only_grant_view_access() {
    use nexterm_core::node::desktop::{Access, DesktopInfo};
    let mut s = session();
    s.node = Some("1234567890".into());
    s.host.clear();
    s.desktop.as_mut().unwrap().node_desktop = true;
    let mut ctx = context(s, Arc::new(Probe::default()));
    let mut info = DesktopInfo {
        local_priority: false,
        username: "ephemeral".into(),
        password: "test".into(),
        fingerprint: "fixture".into(),
        access: Access {
            view_only: false,
            clipboard: false,
            clipboard_files: false,
            audio: false,
        },
    };
    assert!(node::apply(&mut ctx, &info).is_err());
    info.access.view_only = true;
    assert!(node::apply(&mut ctx, &info).is_ok());
    assert!(lock(&ctx.live).view_only);
}

#[test]
fn node_clipboard_files_intersect_both_ends_and_refuse_overgrant() {
    use nexterm_core::node::desktop::DesktopInfo;
    let mut s = session();
    s.node = Some("1234567890".into());
    s.host.clear();
    let d = s.desktop.as_mut().unwrap();
    d.node_desktop = true;
    d.clipboard = true;
    d.clipboard_files = true;
    d.view_only = false;
    let access = node::request(&s).unwrap().1.access;
    assert!(access.clipboard_files);
    let mut info = DesktopInfo {
        local_priority: true,
        username: "ephemeral".into(),
        password: "test".into(),
        fingerprint: "fixture".into(),
        access,
    };
    let apply = |s, info: &DesktopInfo| {
        let mut ctx = context(s, Arc::new(Probe::default()));
        node::apply(&mut ctx, info).map(|_| ctx.desktop)
    };
    assert!(apply(s.clone(), &info).unwrap().clipboard_files);
    info.access.clipboard = false;
    assert!(apply(s.clone(), &info).is_err());
    info.access = access;
    for (view, clip, files) in [(true, true, true), (false, false, true), (false, true, false)] {
        let d = s.desktop.as_mut().unwrap();
        d.view_only = view;
        d.clipboard = clip;
        d.clipboard_files = files;
        assert!(!node::request(&s).unwrap().1.access.clipboard_files);
        assert!(apply(s.clone(), &info).is_err());
    }
    info.access.clipboard_files = false;
    let d = apply(s, &info).unwrap();
    assert!(d.clipboard && !d.clipboard_files);
}

#[test]
fn desktop_needs_a_painted_frame_after_each_resize() {
    let probe = Arc::new(Probe::default());
    let out = FrameOut::new(Box::new(FrameProbe(probe.clone())));
    let rect = super::frame::Rect::new(0, 0, 2, 1);
    out.resize(2, 1);
    out.ack(0);
    assert!(!out.painted());
    out.present(vec![rect], &[42; 8], 8);
    let first = probe.sequence.load(Ordering::Relaxed);
    assert!(!out.painted());
    out.ack(first);
    assert!(out.painted());
    out.resize(2, 1);
    out.ack(first);
    assert!(!out.painted());
    out.present(vec![rect], &[17; 8], 8);
    out.ack(first);
    assert!(!out.painted());
    out.ack(probe.sequence.load(Ordering::Relaxed));
    assert!(out.painted());
}

#[test]
fn node_request_uses_no_dial_target_and_checks_limits() {
    let mut s = session();
    assert!(node::request(&s).is_err());
    s.desktop.as_mut().unwrap().node_desktop = true;
    assert!(node::request(&s).is_err());
    s.node = Some("1234567890".into());
    s.host.clear();
    s.port = 0;
    let d = s.desktop.as_mut().unwrap();
    d.view_only = true;
    d.clipboard = true;
    assert!(!node::request(&s).unwrap().1.access.clipboard);
    s.desktop.as_mut().unwrap().bandwidth_kbps = 12;
    assert!(node::request(&s).is_err());
    let old: DesktopConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(old, DesktopConfig::default());
    assert!(!old.node_desktop);
    for enabled in [true, false] {
        let s: SessionConfig = serde_json::from_value(serde_json::json!({
            "id": "test", "label": "test", "protocol": "rdp",
            "desktop": { "nodeDesktop": enabled },
        }))
        .unwrap();
        let d = s.desktop.unwrap();
        assert_eq!(d.audio, "local");
        assert!(d.clipboard && d.clipboard_files);
        assert_eq!(d.nla, !enabled);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "build the loopback-only Glasshouse fixture; see docs/node-desktop.zh-CN.md"]
async fn glasshouse_v011_pattern() -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let bin =
        std::env::var_os("NEXTERM_GLASSHOUSE_FIXTURE").expect("set NEXTERM_GLASSHOUSE_FIXTURE");
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let password = uuid::Uuid::new_v4().to_string();
    let mut child = tokio::process::Command::new(bin)
        .arg(port.to_string())
        .env("GLASSHOUSE_SYNTHETIC_PASS", &password)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = timeout(Duration::from_secs(12), async {
        let mut pin = None;
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some(v) = line.strip_prefix("FINGERPRINT ") {
                pin = Some(v.to_owned());
            }
            if line.contains("Listening") {
                return pin;
            }
        }
        None
    })
    .await?
    .expect("fixture failed to start");
    let probe = Arc::new(Probe {
        pin: Some(ready),
        ..Default::default()
    });
    let mut s = session();
    s.port = port;
    s.password = Some(password);
    let mut ctx = context(s, probe.clone());
    let frames = ctx.frames.clone();
    let (tx, rx) = mpsc::unbounded_channel();
    let stats = super::metrics::reporter(&ctx);
    let run = async {
        tokio::select! {
            outcome=rdp::run(&mut ctx, rx)=>outcome,
            _=stats=>unreachable!(),
        }
    };
    let check = async {
        wait_frame(&frames, &probe).await;
        assert_eq!(frames.size(), (1280, 720));
        tx.send(Control::Input(vec![
            InputEvent::Move { x: 245, y: 162 },
            InputEvent::Key {
                code: "KeyK".into(),
                key: "k".into(),
                down: true,
            },
            InputEvent::ReleaseAll,
        ]))
        .unwrap();
        let (mut mouse, mut key) = (false, false);
        while let Some(line) = lines.next_line().await? {
            mouse |= line.starts_with("MOUSE ") && line.contains("245") && line.contains("162");
            key |= line.starts_with("KEY ");
            if mouse && key {
                break;
            }
        }
        anyhow::ensure!(mouse && key, "input missing on synthetic backend");
        timeout(Duration::from_secs(8), async {
            loop {
                frames.ack(probe.sequence.load(Ordering::Relaxed));
                if let Some(stat) = lock(&probe.events).iter().find(|e| {
                    e["protocol"] == "rdp"
                        && e["codec"].as_str().is_some_and(|v| !v.is_empty())
                        && e["kbps"].as_u64().unwrap_or_default() > 0
                        && e["fps"].as_u64().unwrap_or_default() > 0
                }) {
                    eprintln!("RDP_METRICS {stat}");
                    break;
                }
                sleep(Duration::from_millis(16)).await;
            }
        })
        .await
        .context("waiting for ordinary RDP video statistics")?;
        tx.send(Control::Close).unwrap();
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(30), async {
        tokio::try_join!(run, check)
    })
    .await??;
    child.stdin.take().unwrap().write_all(b"stop\n").await?;
    assert!(timeout(Duration::from_secs(5), child.wait())
        .await??
        .success());
    Ok(())
}

use nexterm_core::node::{
    desktop::{Quality, Tuning},
    host::{DirectState, NodeHost, RelayState},
    host_store::{NodeConfig, NodeStore},
    policy::DesktopMode,
    proto::{Ctrl, OpenRequest},
};
use std::sync::atomic::AtomicU64;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// Emulate a bottleneck with a 40 ms propagation delay in each direction.
/// Chunks are serialized at the requested decimal kbps. Propagation of earlier
/// chunks overlaps with serialization of later ones, like a real network.
async fn pipe(
    mut r: tokio::net::tcp::OwnedReadHalf,
    mut w: tokio::net::tcp::OwnedWriteHalf,
    kbps: Arc<AtomicU32>,
    sent: Arc<AtomicU64>,
) -> std::io::Result<()> {
    let (tx, mut queue) = mpsc::channel::<(Instant, Vec<u8>)>(64);
    let read = async move {
        let mut free = Instant::now();
        let mut buf = [0u8; 2048];
        loop {
            let n = r.read(&mut buf).await?;
            if n == 0 {
                return Ok(());
            }
            let cap = kbps.load(Ordering::Relaxed);
            let seconds = n as f64 * 8.0 / (1000.0 * f64::from(cap));
            free = Instant::now().max(free) + Duration::from_secs_f64(seconds);
            if tx
                .send((free + Duration::from_millis(40), buf[..n].to_vec()))
                .await
                .is_err()
            {
                return Ok(());
            }
        }
    };
    let write = async move {
        while let Some((delivery, buf)) = queue.recv().await {
            tokio::time::sleep_until(delivery).await;
            w.write_all(&buf).await?;
            sent.fetch_add(buf.len() as u64, Ordering::Relaxed);
        }
        w.shutdown().await
    };
    tokio::try_join!(read, write)?;
    Ok(())
}

async fn limited(
    addr: String,
    kbps: Arc<AtomicU32>,
    sent: Arc<AtomicU64>,
    returned: Arc<AtomicU64>,
) -> Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?.to_string();
    tokio::spawn(async move {
        let (controller, _) = listener.accept().await?;
        let node = TcpStream::connect(addr).await?;
        controller.set_nodelay(true)?;
        node.set_nodelay(true)?;
        let (cr, cw) = controller.into_split();
        let (nr, nw) = node.into_split();
        tokio::select! {
            result = pipe(cr, nw, kbps.clone(), returned) => result,
            result = pipe(nr, cw, kbps.clone(), sent) => result,
        }
    });
    Ok(address)
}

async fn run_relay(
    tmp: &std::path::Path,
    config: &mut NodeConfig,
) -> Result<tokio::process::Child> {
    let port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    config.relay = format!("http://127.0.0.1:{port}");
    config.token = uuid::Uuid::new_v4().to_string();
    let mut relay = tokio::process::Command::new("node.exe")
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../relay/server.js"))
        .env("PORT", port.to_string())
        .env("HOST", "127.0.0.1")
        .env("HOST_TOKEN", &config.token)
        .env("DATA_DIR", tmp.join("relay"))
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .spawn()?;
    timeout(Duration::from_secs(5), async {
        while TcpStream::connect(("127.0.0.1", port)).await.is_err() {
            anyhow::ensure!(relay.try_wait()?.is_none(), "local relay stopped");
            sleep(Duration::from_millis(40)).await;
        }
        Ok::<(), anyhow::Error>(())
    })
    .await??;
    Ok(relay)
}

#[derive(Clone, Copy)]
enum Link {
    Direct,
    DirectControl,
    Relay,
    Fixed(u32),
    Recover,
    Handoff,
    Monitors(bool),
    Restore(u32),
    Suspend(bool),
}

/// Synthetic worker only. Use the same request, acknowledgement and login
/// state as the UI. Never issue lock/restart from the integration tests.
async fn pattern_privacy(ctx: &SessionCtx, on: bool, stale: bool) -> Result<()> {
    use nexterm_core::node::desktop::DesktopAction;
    let action = if on { DesktopAction::PrivacyOn } else { DesktopAction::PrivacyOff };
    let rx = {
        let priority = *ctx.priority.borrow();
        let mut live = lock(&ctx.live);
        let stamp = live.input_stamp(priority).context("control not ready")?;
        let (mut request, rx) = live.begin_action(priority, &stamp, action, false)
            .map_err(anyhow::Error::msg)?;
        if stale {
            request.epoch -= 2;
        }
        live.desktop_ctrl.as_ref().unwrap().send(&Ctrl::DesktopAction { request })?;
        rx
    };
    let result = super::actions::wait_for_reply(rx).await;
    if stale {
        assert_eq!(result.unwrap_err(), "远程控制已暂停");
    } else {
        result.map_err(anyhow::Error::msg)?;
    }
    assert_eq!(lock(&ctx.live).actions.privacy, on && !stale);
    Ok(())
}

/// A real Node password handshake and authenticated multiplexed connection.
/// The only test double is the display and input backend inside the worker.
async fn desktop_run(link: Link, seconds: u64, hardware: bool) -> Result<()> {
    desktop_run_inner(link, seconds, hardware, None).await
}

#[cfg(nexterm_webview_lab)]
async fn webview_run(frames: Arc<FrameOut>, seconds: u64, quality: Quality) -> Result<()> {
    desktop_run_inner(Link::Direct, seconds, true, Some((Some(frames), quality))).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "3440x1440 continuously moving synthetic source, no WebView"]
async fn node_ultrawide_loopback() -> Result<()> {
    let quality = match std::env::var("NEXTERM_WEBVIEW_QUALITY").as_deref() {
        Ok("quality") => Quality::Quality,
        Ok("speed") => Quality::Speed,
        _ => Quality::Auto,
    };
    desktop_run_inner(Link::Direct, 8, true, Some((None, quality))).await
}

async fn desktop_run_inner(
    link: Link,
    seconds: u64,
    hardware: bool,
    wide: Option<(Option<Arc<FrameOut>>, Quality)>,
) -> Result<()> {
    let relay = matches!(link, Link::Relay);
    let exercise_monitors = matches!(link, Link::Monitors(_));
    let restore = if let Link::Restore(id) = link { Some(id) } else { None };
    let lan = matches!(link, Link::DirectControl);
    let exercise_priority = lan || wide.is_some() || matches!(link, Link::Handoff | Link::Monitors(true) | Link::Suspend(true));
    let kbps = match link {
        Link::Fixed(v) => v,
        Link::Recover => 256,
        Link::Handoff => 2000,
        Link::Direct | Link::DirectControl | Link::Relay | Link::Monitors(_) | Link::Restore(_) | Link::Suspend(_) => 0,
    };
    let dir = tempfile::tempdir()?;
    let mut config = NodeConfig::default();
    config.auth.require_confirm = false;
    let exercise_ip = matches!(link, Link::Direct | Link::DirectControl);
    config.auth.trust_with_one_time = exercise_ip;
    config.default_policy.desktop = if exercise_priority {
        DesktopMode::Control
    } else {
        DesktopMode::View
    };
    config.default_policy.pty = false;
    config.default_policy.adb = false;
    config.default_policy.tcp = nexterm_core::node::policy::TcpMode::Off;
    config.default_policy.serial = nexterm_core::node::policy::SerialRule::Off;
    config.direct.enabled = !relay;
    config.direct.bind = "127.0.0.1".into();
    config.direct.port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    let mut server = if relay {
        Some(run_relay(dir.path(), &mut config).await?)
    } else {
        None
    };
    let store = NodeStore::new(dir.path().join("node"));
    store.ensure_dir().map_err(anyhow::Error::msg)?;
    store.save_config(&config).map_err(anyhow::Error::msg)?;
    let host = NodeHost::open(store).map_err(anyhow::Error::msg)?;
    // The provider is a function pointer. Only this serial fixture claims
    // the in-process receiver, never the regular worker or a network peer.
    let (availability, available) = tokio::sync::watch::channel(true);
    if wide.is_some() {
        host.install_desktop(nexterm_node_desktop::open_wide_pattern);
    } else if matches!(link, Link::Suspend(_)) {
        static NEXT: Mutex<Option<tokio::sync::watch::Receiver<bool>>> = Mutex::new(None);
        assert!(lock(&NEXT).replace(available).is_none());
        host.install_desktop(|req, ctx| {
            let rx = lock(&NEXT).take().expect("unexpected second desktop login");
            nexterm_node_desktop::open_pattern_with_availability(req, ctx, Some(rx))
        });
    } else {
        host.install_desktop(nexterm_node_desktop::open_pattern);
    }
    let (consent_tx, mut approval) = mpsc::unbounded_channel();
    host.set_approval(Some(Arc::new(move |req| {
        let _ = consent_tx.send(req);
    })));
    let h = host.clone();
    let runner = tokio::spawn(async move { h.run().await });
    let address = timeout(Duration::from_secs(12), async {
        loop {
            let st = host.status();
            if let DirectState::Listening { addr, .. } = st.direct {
                break addr;
            }
            if st.relay_state == RelayState::Online {
                break st.node_id.unwrap();
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let sent = Arc::new(AtomicU64::default());
    let returned = Arc::new(AtomicU64::default());
    let cap = Arc::new(AtomicU32::new(kbps));
    let address = if kbps > 0 {
        limited(address, cap.clone(), sent.clone(), returned.clone()).await?
    } else {
        address
    };
    std::fs::create_dir(dir.path().join("client"))?;
    let manager = crate::node_manager::NodeManager::new(
        dir.path().join("client"),
        Box::new(|_| {}),
        Box::new(String::new),
    );
    if exercise_ip {
        let error = manager.open_tcp(&address, "127.0.0.1", 3389, None, Duration::from_secs(1))
            .await.err().expect("no authenticated node for this IP");
        assert!(error.to_string().starts_with(crate::node_manager::AUTH_REQUIRED));
    }
    let login = manager
        .connect_password(
            &address,
            &host.one_time_code().unwrap(),
            exercise_ip,
            Some(&config.relay),
            None,
        )
        .await?;
    let manager = if exercise_ip {
        assert!(login.node.trusted);
        // Reopen the saved route in a fresh manager, with no live link. It
        // must use the pinned identity and the exact IP and port saved in
        // the session even if a fallback relay exists.
        assert_eq!(login.node.direct, address);
        crate::node_manager::NodeManager::new(
            dir.path().join("client"),
            Box::new(|_| {}),
            Box::new(|| panic!("a direct-IP session must not consult the relay")),
        )
    } else {
        manager
    };
    let mut s = session();
    s.host.clear();
    s.port = 0;
    s.node = Some(if exercise_ip { address.clone() } else { login.node.id.clone() });
    let d = s.desktop.as_mut().unwrap();
    d.node_desktop = true;
    d.clipboard = true;
    d.audio = "local".into();
    d.hardware_encoding = hardware;
    if let Some((_, quality)) = &wide {
        d.quality = *quality;
    }
    d.view_only = false;
    if exercise_priority && !lan && wide.is_none() {
        // Isolate authority changes from bandwidth-driven surface resets.
        // An input arriving during a pending resize must be discarded.
        d.quality = Quality::Text;
        d.max_fps = 12;
    }
    let smooth =
        matches!(link, Link::Fixed(_)) && std::env::var_os("NEXTERM_BENCH_SMOOTH").is_some();
    if smooth {
        d.quality = Quality::Speed;
        d.bandwidth_kbps = kbps;
    }
    let mut s: SessionConfig = serde_json::from_value(serde_json::to_value(s)?)?;
    s.desktop.as_mut().unwrap().initial_monitor = restore;
    let (node_id, req) = node::request(&s)?;
    if exercise_ip {
        assert_eq!(node_id, address);
    }
    // Count both directions over exactly the same interval, starting at
    // desktop OPEN. Exclude the earlier Node authentication handshake.
    let start_bytes = sent.load(Ordering::Relaxed);
    let start_return = returned.load(Ordering::Relaxed);
    let before = Instant::now();
    let opening = manager.open(
        node_id,
        OpenRequest::Desktop { request: req },
        Duration::from_secs(45),
        "desktop",
    );
    // require_confirm is off on this temporary node. No approval hook or
    // pending item may fire, for either viewing or controlling this stream.
    let opened = timeout(Duration::from_secs(14), opening).await??;
    assert!(matches!(
        approval.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(host.pending_approvals().is_empty());
    eprintln!("POLICY authenticated desktop opened with no prompt or pending approval");
    let probe = Arc::new(Probe::default());
    let mut ctx = context(s, probe.clone());
    if let Some((Some(frames), _)) = &wide {
        ctx.frames = frames.clone();
    }
    let share = node::attach(&mut ctx, opened)?;
    assert_eq!(ctx.session.node.as_deref(), Some(login.node.id.as_str()));
    if exercise_ip {
        eprintln!("DIRECT IP session saved, authenticated and reopened with a trusted device");
    }
    assert_eq!(ctx.desktop.view_only, !exercise_priority);
    assert!(!ctx.desktop.clipboard && ctx.desktop.audio == "off");
    assert!(ctx.session.password.is_none() && ctx.session.credential_id.is_none());
    let node_id = ctx.session.node.clone().unwrap();
    let timings = Arc::new(Mutex::new(Vec::new()));
    let probes = timings.clone();
    let rpc = manager.clone();
    let ping = tokio::spawn(async move {
        loop {
            sleep(Duration::from_secs(2)).await;
            let start = Instant::now();
            if rpc.rpc(&node_id, "node.info", Value::Null).await.is_err() {
                break;
            }
            lock(&probes).push(start.elapsed().as_millis() as u64);
        }
    });
    let frames = ctx.frames.clone();
    let (tx, rx) = mpsc::unbounded_channel();
    let ctx = Arc::new(ctx);
    let live = ctx.clone();
    let protocol = tokio::spawn(async move { rdp::run_with(&live, rx, Some(share)).await });
    let rdp = async { protocol.await? };
    let check = async {
        if let Some((canvas, quality)) = &wide {
            let mut timeline = Vec::new();
            let mut sizes = Vec::new();
            let mut grants = Vec::new();
            let mut previous = 0;
            let mut first = None;
            let mut poll = tokio::time::interval(Duration::from_millis(2));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                poll.tick().await;
                if canvas.is_none() {
                    let seq = probe.sequence.load(Ordering::Relaxed);
                    if seq != previous {
                        frames.ack(seq);
                        previous = seq;
                    }
                }
                let elapsed = before.elapsed().as_millis() as u64;
                let version = frames.version();
                let state = *ctx.priority.borrow();
                if frames.painted() && !state.paused && lock(&ctx.live).input_stamp(state).is_some()
                    && grants.last().is_none_or(|&(_, epoch)| epoch != state.epoch)
                {
                    grants.push((elapsed, state.epoch));
                }
                if frames.painted() && timeline.last().is_none_or(|&(_, v)| v != version) {
                    first.get_or_insert(elapsed);
                    timeline.push((elapsed, version));
                    let size = frames.size();
                    if sizes.last().is_none_or(|&(_, prev)| prev != size) {
                        sizes.push((elapsed, size));
                    }
                }
                if first.is_some_and(|t| elapsed >= t + seconds * 1000) {
                    break;
                }
                anyhow::ensure!(elapsed < (seconds + 16) * 1000, "no canvas ACK");
            }
            let stats = lock(&probe.events).clone();
            eprintln!("WIDE {}", serde_json::json!({
                "webview":canvas.is_some(),"quality":quality,"sizes":sizes,"updates":timeline,
                "stats":stats,"nodeInfoMs":&*lock(&timings),"grants":grants
            }));
            anyhow::ensure!(timeline.len() > 2, "no moving picture");
            anyhow::ensure!(stats.iter().any(|s| s["viewOnly"] == false &&
                s["codec"].as_str().is_some_and(|c| c.contains("264"))), "H.264 unavailable");
            let ready = *ctx.priority.borrow();
            anyhow::ensure!(grants.len() >= sizes.len() && !ready.paused, "missing fresh input grant after a resize");
            // Only the synthetic dispatcher is installed. It acknowledges a
            // valid click with a simulated local takeover and has no OS sink.
            tx.send(Control::NodeInput { epoch: ready.epoch, events: vec![InputEvent::Button {
                x: 45, y: 82, button: 0, down: true,
            }] })?;
            timeout(Duration::from_secs(3), async {
                while !ctx.priority.borrow().paused {
                    sleep(Duration::from_millis(5)).await;
                }
            }).await.context("input failed on the final projection")?;
            tx.send(Control::Close).unwrap();
            return Ok::<_, anyhow::Error>(());
        }
        if lan {
            // Feed back the same WebView ACK and grant as a real pane. The
            // synthetic worker turns an accepted press into a local takeover.
            let pane = &ctx.instance_id;
            let manager = super::DesktopManager::default();
            lock(&manager.sessions).insert(pane.clone(), super::Entry {
                channel_id: ctx.channel_id,
                priority: ctx.priority.clone(),
                console: ctx.console.clone(),
                tx: tx.clone(),
                frames: frames.clone(),
                superseded: ctx.superseded.clone(),
                task: tauri::async_runtime::spawn(async {}),
                label: String::new(),
                protocol: "rdp",
                target: "fixture".into(),
                node_desktop: true,
                live: ctx.live.clone(),
                resize: Default::default(),
            });
            let input = |stamp: Option<&str>| {
                let events = serde_json::from_value(serde_json::json!([
                    {"type":"move", "x":456, "y":234},
                    {"type":"button", "button":0, "x":456, "y":234, "down":true},
                    {"type":"button", "button":0, "x":456, "y":234, "down":false}
                ])).unwrap();
                manager.input_at(pane, events, stamp)
            };
            let mut old = None;
            let mut first = None;
            let mut arrivals = Vec::new();
            let mut previous_seq = 0;
            let mut paused = false;
            let mut resumed = false;
            let mut press_at = None;
            let mut delay = None;
            let mut poll = tokio::time::interval(Duration::from_millis(2));
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                poll.tick().await;
                let elapsed = before.elapsed().as_millis() as u64;
                let seq = probe.sequence.load(Ordering::Relaxed);
                if seq != previous_seq {
                    if previous_seq == 0 {
                        manager.ack(pane, ctx.channel_id + 1, seq);
                        assert!(!frames.painted());
                        assert!(!input(None));
                    }
                    manager.ack(pane, ctx.channel_id, seq);
                    previous_seq = seq;
                    arrivals.push(elapsed);
                    first.get_or_insert(elapsed);
                }
                let last = lock(&probe.pointers).last().cloned().unwrap_or_default();
                if last.is_object() {
                    assert_eq!(last["channelId"], ctx.channel_id);
                }
                if let Some(stamp) = last["inputStamp"].as_str() {
                    if old.is_none() && frames.painted() && last["width"] == 1920 && elapsed > first.unwrap_or(elapsed) + 850 {
                        assert!(!input(None));
                        assert!(!input(Some("previous-login/2")));
                        assert!(input(Some(stamp)));
                        old = Some(stamp.to_owned());
                        press_at = Some(elapsed);
                    } else if paused && frames.painted() && !resumed {
                        assert_ne!(old.as_deref(), Some(stamp));
                        assert!(!input(old.as_deref()));
                        assert!(manager.input_at(pane, vec![InputEvent::Move { x: 5, y: 6 }], Some(stamp)));
                        resumed = true;
                    }
                } else if old.is_some() && last["paused"] == true && !paused {
                    paused = true;
                    delay = Some(elapsed - press_at.unwrap());
                    assert!(!input(old.as_deref()));
                }
                if resumed && elapsed >= first.unwrap_or(elapsed) + seconds * 1000 {
                    break;
                }
                anyhow::ensure!(elapsed < seconds * 1000 + 24_000, "direct-IP input timeout: pause={paused} resume={resumed}");
            }
            assert!(arrivals.len() > 2);
            let stats = lock(&probe.events).clone();
            assert!(stats.iter().any(|s| s["channelId"] == ctx.channel_id && s["viewOnly"] == false
                && s["codec"].as_str().is_some_and(|name| name.contains("264"))));
            eprintln!("LAN_CONTROL {}", serde_json::json!({
                "arrivalsMs": arrivals, "inputHandoffMs": delay, "stats":stats, "resumed":resumed,
            }));
            tx.send(Control::Close).unwrap();
            return Ok::<_, anyhow::Error>(());
        }
        if let Link::Suspend(control) = link {
            let mut original_login = None;
            let mut old_epoch = 0;
            for cycle in 0..=2_u64 {
                let ready = timeout(Duration::from_secs(14), async {
                    loop {
                        frames.ack(probe.sequence.load(Ordering::Relaxed));
                        let state = *ctx.priority.borrow();
                        let actions_ready = !control || lock(&ctx.live).actions.supported;
                        if frames.painted() && actions_ready && !state.paused
                            && state.media_epoch == 2 * cycle
                            && (!control || state.epoch > old_epoch)
                        {
                            break state;
                        }
                        sleep(Duration::from_millis(10)).await;
                    }
                }).await.context("fresh picture or control did not resume")?;
                let login = lock(&ctx.live).login.as_ref().unwrap().0;
                assert_eq!(*original_login.get_or_insert(login), login);
                assert_eq!(lock(&ctx.live).input_stamp(ready).is_some(), control);
                let picture = frames.snapshot(None).context("no fresh picture")?;
                assert!(picture.rgba.chunks_exact(4).any(|p| p[0] != p[1] || p[1] != p[2]));
                if cycle > 0 {
                    assert!(!lock(&ctx.live).actions.privacy);
                    assert!(ready.epoch > old_epoch);
                    if control {
                        // The fixture turns any accepted press into a handoff.
                        // A delayed pre-lock click must never start one here.
                        tx.send(Control::NodeInput { epoch: old_epoch, events: vec![InputEvent::Button {
                            x: 50, y: 30, button: 0, down: true,
                        }] }).unwrap();
                        sleep(Duration::from_millis(150)).await;
                        assert_eq!(*ctx.priority.borrow(), ready);
                        pattern_privacy(&ctx, true, true).await?;
                    }
                    eprintln!("RESUME control={control} cycle={cycle} input={} size={:?}", ready.epoch, frames.size());
                }
                if cycle == 2 {
                    break;
                }
                if control {
                    pattern_privacy(&ctx, true, false).await?;
                }
                old_epoch = ready.epoch;
                let old_surface = frames.generation();
                availability.send(false)?;
                timeout(Duration::from_secs(5), async {
                    loop {
                        if ctx.priority.borrow().suspended() && frames.snapshot(None).is_none()
                            && !lock(&ctx.live).actions.privacy { break; }
                        sleep(Duration::from_millis(10)).await;
                    }
                }).await.context("desktop did not suspend")?;
                let paused = *ctx.priority.borrow();
                assert!(paused.paused && paused.epoch > old_epoch);
                assert!(lock(&ctx.live).input_stamp(paused).is_none());
                assert!(frames.generation() > old_surface);
                let held_at = frames.issued();
                frames.ack(held_at);
                sleep(Duration::from_millis(350)).await;
                assert_eq!(frames.issued(), held_at);
                assert!(!frames.painted());
                assert!(frames.snapshot(None).is_none());
                assert!(lock(&probe.pointers).iter().any(|p|
                    p["suspended"] == true && p["mediaEpoch"] == 2 * cycle + 1
                    && p["visible"] == false && p["inputStamp"].is_null()));
                assert_eq!(host.status().sessions.iter().flat_map(|s| &s.streams)
                    .filter(|s| s.kind == "desktop").count(), 1);
                availability.send(true)?;
            }
            assert_eq!(*lock(&probe.surfaces), [1, 2, 3, 4]);
            assert!(host.pending_approvals().is_empty());
            tx.send(Control::Close).unwrap();
            return Ok::<_, anyhow::Error>(());
        }
        let mut wire = vec![(0u64, 0u64, 0u64)];
        let mut change_ms = None;
        let mut first_ms = None;
        let mut samples = Vec::new();
        let mut sizes = Vec::new();
        let mut tick = tokio::time::interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut deadline = before + Duration::from_secs(20);
        let mut last = None;
        let mut max_gap = 0;
        let mut prev = 0;
        let mut tuning_step = 0;
        let mut monitor_step = 0;
        let mut previous_surface = None;
        let mut last_input = None;
        let mut last_switch_ms = 0;
        let mut ownership = Vec::new();
        let mut clicks = 0;
        let mut submitted = [0u64; 2];
        let mut stale_sent = false;
        let mut resumed_at = None;
        loop {
            tick.tick().await;
            let now = before.elapsed().as_millis() as u64;
            if kbps > 0 && now >= wire.len() as u64 * 1000 {
                wire.push((
                    now,
                    sent.load(Ordering::Relaxed) - start_bytes,
                    returned.load(Ordering::Relaxed) - start_return,
                ));
            }
            if matches!(link, Link::Recover) && change_ms.is_none() && now >= 16_000 {
                cap.store(5000, Ordering::Relaxed);
                change_ms = Some(now);
            }
            let seq = probe.sequence.load(Ordering::Relaxed);
            if seq != prev {
                frames.ack(seq);
                let size = frames.size();
                if sizes.last().is_none_or(|&(_, old)| old != size) {
                    sizes.push((now, size));
                }
                if first_ms.is_none() {
                    first_ms = Some(now);
                    deadline = Instant::now() + Duration::from_secs(seconds);
                    eprintln!("first frame: {now} ms {:?}", frames.size());
                }
                if let Some(t) = last {
                    max_gap = max_gap.max(now - t);
                }
                last = Some(now);
                samples.push(now);
                prev = seq;
            }
            if let Some(id) = restore {
                let selected = if id == 3 { 3 } else { 1 };
                if !samples.is_empty() {
                    assert_eq!(sizes[0].1, (640, 1080), "first update exposed all screens");
                }
                let layout = lock(&ctx.live).monitors.clone();
                if let Some(layout) = layout.filter(|_| frames.painted()) {
                    assert_eq!((layout.revision, layout.selected), (1, selected));
                    let pixel = frames.snapshot(Some(super::frame::Rect::new(24, 24, 1, 1))).unwrap().rgba;
                    let correct = if selected == 3 {
                        pixel[0] > 160 && pixel[1] < 80 && pixel[2] < 80
                    } else {
                        pixel[1] > 160 && pixel[0] < 80 && pixel[2] < 80
                    };
                    if correct {
                        eprintln!("RESTORE requested={id} actual={selected} first frame=640x1080 revision=1");
                        tx.send(Control::Close).unwrap();
                        return Ok::<_, anyhow::Error>(());
                    }
                }
                anyhow::ensure!(Instant::now() < deadline, "missing preferred display");
                continue;
            }
            if exercise_monitors {
                let state = *ctx.priority.borrow();
                let layout = lock(&ctx.live).monitors.clone();
                let screen = [0_u32, 3, 1, 2, 0][monitor_step];
                let expected = if screen == 0 {
                    (1920, 1080)
                } else {
                    (640, 1080)
                };
                if let Some(l) = layout.filter(|l| l.revision as usize == monitor_step + 1) {
                    assert_eq!(l.selected, screen);
                    assert_eq!(
                        l.monitors.iter().map(|m| m.id).collect::<Vec<_>>(),
                        [3, 1, 2]
                    );
                    assert_eq!(l.monitors.iter().find(|m| m.primary).unwrap().id, 1);
                    let ready = if exercise_priority {
                        !state.paused && state.epoch == 2 + monitor_step as u64 * 2
                    } else {
                        !state.paused && state.epoch == 0
                    };
                    if ready
                        && frames.painted()
                        && frames.size() == expected
                        && now >= last_switch_ms + 400
                    {
                        let pixel = frames
                            .snapshot(Some(super::frame::Rect::new(24, 24, 1, 1)))
                            .unwrap()
                            .rgba;
                        let match_screen = match screen {
                            3 => pixel[0] > 160 && pixel[1] < 80 && pixel[2] < 80,
                            1 => pixel[1] > 160 && pixel[0] < 80 && pixel[2] < 80,
                            2 => pixel[2] > 160 && pixel[0] < 80 && pixel[1] < 80,
                            _ => true,
                        };
                        if !match_screen {
                            assert!(Instant::now() < deadline, "monitor pixels never arrived");
                            continue;
                        }
                        let generation = frames.generation();
                        assert_ne!(
                            previous_surface,
                            Some(generation),
                            "monitor changed without a fresh paint barrier"
                        );
                        previous_surface = Some(generation);
                        let current = lock(&ctx.live).input_stamp(state);
                        if exercise_priority {
                            assert!(current.is_some());
                            assert_ne!(last_input, current);
                            last_input = current;
                        } else {
                            assert!(current.is_none());
                        }
                        eprintln!("DISPLAY checked selected={} revision={} frame={}x{} elapsed={} ms input_epoch={} view_only={} generation={generation}",screen,l.revision,expected.0,expected.1,now-last_switch_ms,state.epoch,!exercise_priority);
                        if monitor_step == 4 {
                            break;
                        }
                        let ctrl = lock(&ctx.live).desktop_ctrl.clone().unwrap();
                        let choose = |revision, monitor_id| Ctrl::DesktopMonitor {
                            choice: nexterm_core::node::desktop::MonitorChoice {
                                revision,
                                monitor_id,
                            },
                        };
                        // Unknown IDs and stale requests must not be applied.
                        ctrl.send(&choose(l.revision, 9999))?;
                        ctrl.send(&choose(l.revision - 1, 3))?;
                        monitor_step += 1;
                        ctrl.send(&choose(l.revision, [0, 3, 1, 2, 0][monitor_step]))?;
                        last_switch_ms = now;
                    }
                }
            } else if exercise_priority {
                let state = *ctx.priority.borrow();
                if ownership
                    .last()
                    .is_none_or(|&(_, epoch, _)| epoch != state.epoch)
                {
                    ownership.push((now, state.epoch, state.paused));
                    eprintln!(
                        "HANDOFF {now} ms epoch={} paused={}",
                        state.epoch, state.paused
                    );
                }
                let click = |epoch| Control::NodeInput {
                    epoch,
                    events: vec![InputEvent::Button {
                        x: 100,
                        y: 90,
                        button: 0,
                        down: true,
                    }],
                };
                if state.epoch == 2
                    && !state.paused
                    && frames.painted()
                    && clicks == 0
                    && now > first_ms.unwrap_or(now) + 500
                {
                    pattern_privacy(&ctx, true, false).await?;
                    pattern_privacy(&ctx, false, false).await?;
                    pattern_privacy(&ctx, true, false).await?;
                    tx.send(click(2)).unwrap();
                    submitted[0] = before.elapsed().as_millis() as u64;
                    clicks = 1;
                }
                if state.epoch == 3 && state.paused && !stale_sent {
                    tx.send(click(2)).unwrap();
                    tx.send(click(3)).unwrap();
                    stale_sent = true;
                }
                if state.epoch == 4 && !state.paused && clicks == 1 {
                    let at = *resumed_at.get_or_insert(now);
                    if at == now {
                        assert!(!lock(&ctx.live).actions.privacy);
                        pattern_privacy(&ctx, true, true).await?;
                        eprintln!("PRIVACY verified on > off > on, local dismissal and stale control rejection");
                        tx.send(click(2)).unwrap();
                    } else if now - at >= 600 && frames.painted() {
                        eprintln!("HANDOFF fresh press at {now} ms, size {:?}", frames.size());
                        tx.send(click(4)).unwrap();
                        submitted[1] = now;
                        clicks = 2;
                    }
                }
                if state.epoch >= 6 && !state.paused {
                    break;
                }
            }
            if kbps == 0
                && !exercise_monitors
                && first_ms.is_some()
                && (tuning_step == 0
                    || (tuning_step == 1 && frames.size() == (960, 540) && frames.painted()))
            {
                let ctrl = lock(&ctx.live).desktop_ctrl.clone().unwrap();
                let (quality, bandwidth_kbps) = if tuning_step == 0 {
                    (Quality::Speed, 256)
                } else {
                    (Quality::Text, 1200)
                };
                ctrl.send(&Ctrl::DesktopQuality {
                    tuning: Tuning {
                        quality,
                        max_fps: 12,
                        bandwidth_kbps,
                    },
                })?;
                tuning_step += 1;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        let stats = lock(&probe.events).clone();
        if exercise_monitors {
            assert_eq!(monitor_step, 4, "monitor switch did not finish");
            assert!(lock(&probe.monitors)
                .iter()
                .any(|e| e["revision"] == 5 && e["selected"] == 0));
            assert_eq!(frames.size(), (1920, 1080));
            assert!(sizes.iter().any(|e| e.1 == (640, 1080)));
            assert!(!lock(&probe.pointers)
                .iter()
                .any(|p| p["remainingMs"].as_u64().unwrap_or_default() > 0));
            eprintln!(
                "DISPLAY verified all > 3 > 1 > 2 > all without reconnecting, no false local pause"
            );
            tx.send(Control::Close).unwrap();
            return Ok::<_, anyhow::Error>(());
        }
        if exercise_priority {
            assert!(stats.iter().any(|s| s["actions"] == true && s["privacy"] == true));
            assert_eq!(stats.last().unwrap()["privacy"], false);
            let events = lock(&probe.pointers);
            let stamp = |epoch| {
                events
                    .iter()
                    .find(|e| e["epoch"] == epoch)
                    .and_then(|e| e["inputStamp"].as_str())
                    .map(str::to_owned)
            };
            assert!(events
                .iter()
                .all(|e| e["paused"] != true || e["inputStamp"].is_null()));
            let stamps = [stamp(2_u64), stamp(4), stamp(6)];
            assert!(stamps.iter().all(Option::is_some));
            assert_ne!(stamps[0], stamps[1]);
            assert_ne!(stamps[1], stamps[2]);
            assert!(events.iter().any(|e| e["visible"] == true
                && e["x"] == 640
                && e["y"] == 270
                && e["width"] == 1920
                && e["height"] == 1080
                && e["paused"] == true
                && e["remainingMs"] == 3000));
            let sequence = ownership
                .iter()
                .map(|&(_, epoch, paused)| (epoch, paused))
                .collect::<Vec<_>>();
            assert_eq!(
                sequence,
                [
                    (0, true),
                    (1, true),
                    (2, false),
                    (3, true),
                    (4, false),
                    (5, true),
                    (6, false)
                ]
            );
            assert_eq!(clicks, 2);
            assert!(stale_sent);
            // Both the pause and resume messages can be delayed by different
            // amounts. A local interruption cannot start before our trigger.
            // The state-machine test covers the exact 2999/3000 ms boundary.
            assert!(ownership[4].0 - submitted[0] >= 3000 && ownership[6].0 - submitted[1] >= 3000);
            eprintln!(
                "HANDOFF response windows {} ms, {} ms",
                ownership[4].0 - submitted[0],
                ownership[6].0 - submitted[1]
            );
            assert!(ownership[5].0 - ownership[4].0 >= 600, "old click replayed");
            let during = samples
                .iter()
                .filter(|&&ms| ms > ownership[3].0 && ms < ownership[4].0)
                .count();
            assert!(during > 1, "desktop stopped during local activity");
            eprintln!("PRIORITY verified two interruptions, {during} video updates in first pause, no replay");
        }
        let ms = before.elapsed().as_millis() as u64;
        let bytes = sent.load(Ordering::Relaxed) - start_bytes;
        let back = returned.load(Ordering::Relaxed) - start_return;
        if kbps > 0 && ms > wire.last().unwrap().0 {
            wire.push((ms, bytes, back));
        }
        let data = serde_json::json!({
            "limitKbps":kbps, "relay":relay, "hardware":hardware, "elapsedMs":ms, "firstFrameMs":first_ms,
            "batches":samples.len(), "largestGapMsIncludingIdle":max_gap,
            "limitedLinkKbps":if kbps == 0 { None } else { Some(bytes * 8 / ms.max(1)) },
            "returnLinkKbps":if kbps == 0 { None } else { Some(back * 8 / ms.max(1)) },
            "wire":wire, "recoveryMs":change_ms,
            "arrivalsMs":samples, "stats":stats, "nodeInfoMs":&*lock(&timings),
            "sizes":sizes, "smooth":smooth
        });
        eprintln!("MEASURE {data}");
        assert!(!sizes.is_empty());
        assert!(sizes
            .iter()
            .all(|(_, size)| matches!(size, (1920, 1080) | (1280, 720) | (960, 540))));
        if smooth && kbps <= 650 {
            assert_eq!(
                frames.size(),
                if kbps <= 300 { (960, 540) } else { (1280, 720) }
            );
        } else if kbps == 0 {
            assert_eq!(frames.size(), (1920, 1080));
            assert_eq!(tuning_step, 2);
            assert_eq!(
                sizes.iter().map(|&(_, size)| size).collect::<Vec<_>>(),
                [(1920, 1080), (960, 540), (1920, 1080)]
            );
        } else if let Some(changed) = change_ms {
            assert!(sizes.iter().any(|&(at, (_, h))| at < changed && h < 1080));
            assert_eq!(frames.size(), (1920, 1080));
        }
        if matches!(link, Link::Fixed(_)) {
            // The shaper is on both directions, not just the video encoder.
            assert!(bytes * 8 <= u64::from(kbps) * ms + 16_384);
            assert!(back * 8 <= u64::from(kbps) * ms + 16_384);
        }
        assert!(samples.len() >= 2);
        let snapshot = frames.snapshot(None).unwrap();
        assert!(snapshot
            .rgba
            .chunks_exact(4)
            .any(|px| px[0] != px[1] || px[1] != px[2]));
        assert!(stats.iter().any(|s| s["viewOnly"] == !exercise_priority
            && s["clipboard"] == false
            && s["audio"] == false));
        assert!(stats.iter().any(|s| s["codec"]
            .as_str()
            .is_some_and(|c| c.contains("264") || c.contains("AVC"))));
        if kbps > 0 && seconds >= 12 {
            assert!(
                lock(&timings).len() >= 2,
                "other traffic stalled on this node link"
            );
        }
        if tuning_step > 0 {
            assert!(stats
                .iter()
                .any(|s| s["targetKbps"].as_u64().is_some_and(|x| x > 0 && x <= 1200)));
        }
        tx.send(Control::Close).unwrap();
        Ok::<_, anyhow::Error>(())
    };
    let result = timeout(Duration::from_secs(seconds + 55), async {
        tokio::try_join!(rdp, check)
    })
    .await;
    ping.abort();
    result??;
    timeout(Duration::from_secs(4), async {
        while host.status().sessions.iter().any(|s| !s.streams.is_empty()) {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    host.shutdown();
    timeout(Duration::from_secs(5), runner).await??;
    if let Some(ref mut child) = server {
        child.kill().await?;
    }
    Ok(())
}

/// The built CLI hosts a temporary, loopback-only node with all other
/// capabilities disabled. No input, clipboard, audio or persistence of pixels.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in local read-only smoke, requires an unlocked Windows desktop and NEXTERM_WORKER_DIR"]
async fn node_packaged_view_only() -> Result<()> {
    use nexterm_core::node::control::{self, Request};
    use nexterm_core::node::host::ApprovalRequest;
    use std::process::Stdio;

    let exe = std::path::PathBuf::from(std::env::var_os("NEXTERM_WORKER_DIR").unwrap())
        .join("nexterm-node.exe");
    let tmp = tempfile::tempdir()?;
    let store = NodeStore::new(tmp.path().join("test-host"));
    store.ensure_dir().map_err(anyhow::Error::msg)?;
    let mut cfg = NodeConfig::default();
    cfg.auth.require_confirm = false;
    cfg.auth.trust_with_one_time = false;
    cfg.default_policy.desktop = DesktopMode::View;
    cfg.default_policy.pty = false;
    cfg.default_policy.adb = false;
    cfg.default_policy.tcp = nexterm_core::node::policy::TcpMode::Off;
    cfg.default_policy.serial = nexterm_core::node::policy::SerialRule::Off;
    cfg.direct.bind = "127.0.0.1".into();
    cfg.direct.enabled = true;
    cfg.direct.port = TcpListener::bind("127.0.0.1:0").await?.local_addr()?.port();
    store.save_config(&cfg).map_err(anyhow::Error::msg)?;
    let mut child = tokio::process::Command::new(exe)
        .arg("--data-dir")
        .arg(store.dir())
        .arg("run")
        .stdin(Stdio::null())
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .spawn()?;
    let addr = format!("127.0.0.1:{}", cfg.direct.port);
    let code = timeout(Duration::from_secs(15), async {
        loop {
            if let Ok(state) = control::call(store.dir(), Request::new("status")).await {
                if state["direct"]["addr"] == addr {
                    let msg = control::call(store.dir(), Request::new("code"))
                        .await
                        .unwrap();
                    break msg["code"].as_str().unwrap().to_owned();
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let mgr = crate::node_manager::NodeManager::new(
        tmp.path().to_owned(),
        Box::new(|_| {}),
        Box::new(String::new),
    );
    let login = mgr
        .connect_password(&addr, &code, false, None, None)
        .await?;
    let mut s = session();
    s.host.clear();
    s.node = Some(login.node.id);
    let d = s.desktop.as_mut().unwrap();
    d.node_desktop = true;
    d.view_only = true;
    let (id, request) = node::request(&s)?;
    let open = mgr.open(
        id,
        OpenRequest::Desktop { request },
        Duration::from_secs(45),
        "desktop",
    );
    let opened = timeout(Duration::from_secs(15), open).await??;
    let pending: Vec<ApprovalRequest> = serde_json::from_value(
        control::call(store.dir(), Request::new("pending"))
            .await
            .unwrap(),
    )?;
    assert!(pending.is_empty());
    eprintln!("POLICY packaged node opened read-only share without a desktop approval");
    let probe = Arc::new(Probe::default());
    let mut ctx = context(s, probe.clone());
    let share = node::attach(&mut ctx, opened)?;
    let frames = ctx.frames.clone();
    let (tx, rx) = mpsc::unbounded_channel();
    let check = async {
        loop {
            frames.ack(probe.sequence.load(Ordering::Relaxed));
            let codec = lock(&probe.events)
                .last()
                .and_then(|s| s["codec"].as_str())
                .unwrap_or("")
                .to_string();
            if frames.painted() && !codec.is_empty() {
                let (w, h) = frames.size();
                anyhow::ensure!(w > 0 && h > 0);
                // Only validate bounds and grant. Never print a user's cursor
                // coordinates, the desktop image or any interactive activity.
                let valid_pointer = lock(&probe.pointers).iter().any(|p| {
                    p["width"] == w
                        && p["height"] == h
                        && p["inputStamp"].is_null()
                        && p["paused"] == false
                        && (if p["visible"] == true {
                            p["x"].as_u64().is_some_and(|x| x < u64::from(w))
                                && p["y"].as_u64().is_some_and(|y| y < u64::from(h))
                        } else {
                            p["x"].is_null() && p["y"].is_null()
                        })
                });
                if !valid_pointer {
                    sleep(Duration::from_millis(16)).await;
                    continue;
                }
                let monitors = lock(&probe.monitors).last().cloned();
                let Some(monitors) = monitors else {
                    sleep(Duration::from_millis(16)).await;
                    continue;
                };
                assert_eq!(monitors["selected"], 0);
                assert_eq!(monitors["revision"], 1);
                let list = monitors["monitors"].as_array().unwrap();
                assert!(!list.is_empty());
                eprintln!("Read-only monitor layout verified, {} displays", list.len());
                eprintln!("Read-only pointer geometry verified, no input grant");
                eprintln!("Read-only local share rendered {w} x {h}, codec {codec}");
                break;
            }
            sleep(Duration::from_millis(16)).await;
        }
        tx.send(Control::Close).unwrap();
        Ok::<(), anyhow::Error>(())
    };
    timeout(Duration::from_secs(30), async {
        tokio::try_join!(rdp::run_with(&ctx, rx, Some(share)), check)
    })
    .await??;
    timeout(Duration::from_secs(5), async {
        loop {
            let status = control::call(store.dir(), Request::new("status"))
                .await
                .unwrap();
            if status["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|s| s["streams"].as_array().unwrap().is_empty())
            {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    mgr.remove(ctx.session.node.as_deref().unwrap())?;
    sleep(Duration::from_millis(700)).await;
    child.kill().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "synthetic Windows desktop transitions on a real Node/RDP loopback"]
async fn node_suspend_resume_roundtrip() -> Result<()> {
    for control in [true, false] {
        desktop_run(Link::Suspend(control), 20, false).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "synthetic input backend, two ordered RDP local-priority handoffs"]
async fn node_priority_roundtrip() -> Result<()> {
    desktop_run(Link::Handoff, 15, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "IP login through DesktopManager and synthetic input, automatic quality, no OS control"]
async fn node_lan_control_and_cadence() -> Result<()> {
    desktop_run(Link::DirectControl, 7, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Windows MF loopback test"]
async fn node_pattern_direct() -> Result<()> {
    desktop_run(Link::Direct, 8, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires node.exe + relay dependencies"]
async fn node_pattern_relay_software() -> Result<()> {
    desktop_run(Link::Relay, 8, false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts at 256 kbps, then restores 5 Mbps without reconnecting"]
async fn node_bandwidth_recovery() -> Result<()> {
    desktop_run(Link::Recover, 54, true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "five capped Node connections, 80ms RTT, 36s each"]
async fn node_bandwidth_matrix() -> Result<()> {
    let seconds = std::env::var("NEXTERM_BENCH_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(36u64)
        .clamp(5, 120);
    let caps =
        std::env::var("NEXTERM_BENCH_KBPS").unwrap_or_else(|_| "256,512,1000,2000,5000".into());
    for cap in caps.split(',') {
        let cap = cap.parse::<u32>()?;
        anyhow::ensure!((64..=100_000).contains(&cap), "invalid simulated bandwidth");
        desktop_run(Link::Fixed(cap), seconds, true).await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "Node monitor selection on three synthetic displays, no system input"]
async fn node_monitors_roundtrip() -> Result<()> {
    for control in [false, true] {
        timeout(
            Duration::from_secs(38),
            desktop_run(Link::Monitors(control), 22, true),
        )
        .await??;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "checks single-display opening frames against a synthetic three-screen Node"]
async fn node_monitors_restore_before_first_frame() -> Result<()> {
    for screen in [3, 99] {
        timeout(Duration::from_secs(30), desktop_run(Link::Restore(screen), 12, true)).await??;
    }
    Ok(())
}
