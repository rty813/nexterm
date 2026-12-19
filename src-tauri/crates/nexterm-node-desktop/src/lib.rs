//! An authorized desktop takes one child of the same interactive Node executable.
//! Only inherited pipes connect it to the parent. Desktop failures do not bring
//! down other streams. No Windows service, port, saved credentials or global IPC.
#![cfg(windows)]

use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use nexterm_core::net::BoxedStream;
use nexterm_core::node::desktop::{
    DesktopInfo, DesktopRequest, MonitorLayout, Quality, Stats, Tuning,
};
use nexterm_core::node::mux::OpenContext;
use nexterm_core::node::proto::{Ctrl, OpenErr};
use nexterm_core::node::stream::CtrlSender;
use nexterm_desktop_host as host;
pub use nexterm_desktop_host::high_integrity;
use serde::{de::DeserializeOwned, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

const WORKER: &str = "--nexterm-desktop-worker";
const DATA: u8 = 1;
const SETTINGS: u8 = 2;
const STATS: u8 = 3;
const READY: u8 = 4;
const FAILED: u8 = 5;
const POINTER: u8 = 6;
const SELECT_MONITOR: u8 = 7;
const MONITORS: u8 = 8;
const ACTION: u8 = 9;
const ACTION_STATE: u8 = 10;
const BUFFER: usize = 16 * 1024;
const PIPE: usize = 32 * 1024;

async fn send(out: &mut (impl AsyncWrite + Unpin), kind: u8, payload: &[u8]) -> Result<()> {
    ensure!(payload.len() <= BUFFER, "桌面消息过长");
    let mut packet = Vec::with_capacity(payload.len() + 3);
    packet.push(kind);
    packet.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    packet.extend_from_slice(payload);
    out.write_all(&packet).await?;
    out.flush().await?;
    Ok(())
}

async fn json(out: &mut (impl AsyncWrite + Unpin), kind: u8, val: &impl Serialize) -> Result<()> {
    send(out, kind, &serde_json::to_vec(val)?).await
}

async fn receive(input: &mut (impl AsyncRead + Unpin)) -> Result<(u8, Vec<u8>)> {
    let kind = input.read_u8().await?;
    let size = input.read_u16_le().await? as usize;
    ensure!(size <= BUFFER, "桌面消息过长");
    let mut bytes = vec![0; size];
    input.read_exact(&mut bytes).await?;
    Ok((kind, bytes))
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("无效的桌面消息"))
}

fn tuning(t: Tuning) -> host::Tuning {
    host::Tuning {
        quality: match t.quality {
            Quality::Auto => host::Quality::Auto,
            Quality::Speed => host::Quality::Smooth,
            Quality::Quality => host::Quality::Sharp,
            Quality::Text => host::Quality::Text,
            Quality::Custom => host::Quality::Custom,
        },
        max_fps: t.max_fps,
        max_kbps: t.bandwidth_kbps,
    }
}

fn options(
    request: DesktopRequest,
) -> (
    host::Options,
    watch::Sender<host::Tuning>,
    watch::Receiver<host::Stats>,
) {
    let (stats, rx) = watch::channel(host::Stats::default());
    let init = tuning(request.tuning);
    let (tx, updates) = watch::channel(init);
    let options = host::Options {
        initial_monitor: request.initial_monitor,
        view_only: request.access.view_only,
        clipboard: request.access.clipboard && !request.access.view_only,
        clipboard_files: request.access.clipboard_files
            && request.access.clipboard
            && !request.access.view_only,
        audio: request.access.audio,
        max_fps: init.max_fps,
        max_kbps: init.max_kbps,
        quality: init.quality,
        hardware: request.hardware_encoding,
        stats: Some(stats),
        pointer: None,
        tuning: Some(updates),
        monitors: None,
        selection: None,
    };
    (options, tx, rx)
}

fn info(request: DesktopRequest, server: &host::Prepared) -> DesktopInfo {
    DesktopInfo {
        local_priority: true,
        access: request.access,
        fingerprint: server.fingerprint.clone(),
        username: server.username.clone(),
        password: server.password.clone(),
    }
}

async fn worker(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    prepare: impl FnOnce(host::Options) -> Result<host::Prepared>,
) -> Result<()> {
    let mut input = input;
    let (kind, first) = receive(&mut input).await?;
    ensure!(kind == SETTINGS, "桌面工作进程缺少授权范围");
    let request: DesktopRequest = parse(&first)?;
    request.tuning.validate()?;
    let (mut opts, tuning_tx, mut stats) = options(request);
    let (pointer_tx, mut cursor) = watch::channel(host::Pointer::default());
    opts.pointer = Some(pointer_tx);
    let (choose, choices) = watch::channel(host::MonitorChoice::default());
    let (layouts, mut latest) = watch::channel(host::MonitorLayout::default());
    opts.selection = Some(choices);
    opts.monitors = Some(layouts);
    let mut server = match prepare(opts) {
        Ok(s) => s,
        Err(err) => {
            send(&mut output, FAILED, err.to_string().as_bytes()).await?;
            return Ok(());
        }
    };
    let (actions, mut action_states) = match server.actions() {
        Some(host::ActionChannel { requests, states }) => (Some(requests), Some(states)),
        None => (None, None),
    };
    json(&mut output, READY, &info(request, &server)).await?;
    let (inside, transport) = tokio::io::duplex(PIPE);
    let (mut rx, mut tx) = tokio::io::split(transport);
    let down = async {
        loop {
            let (kind, buf) = receive(&mut input).await?;
            match kind {
                DATA => tx.write_all(&buf).await?,
                SETTINGS => {
                    let t: Tuning = parse(&buf)?;
                    t.validate()?;
                    tuning_tx.send_replace(tuning(t));
                }
                SELECT_MONITOR => {
                    let choice: host::MonitorChoice = parse(&buf)?;
                    choose.send_replace(choice);
                }
                ACTION => {
                    let tx = actions.as_ref().context("当前共享为仅查看")?;
                    let req: host::ActionRequest = parse(&buf)?;
                    tx.try_send(req)
                        .map_err(|_| anyhow::anyhow!("桌面操作过于频繁"))?;
                }
                _ => bail!("无效的桌面命令"),
            }
        }
    };
    let up = async {
        let mut buf = vec![0; BUFFER];
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            // Write an already-queued action receipt before video or EOF.
            if let Some(state) = action_states.as_mut().and_then(|rx| rx.try_recv().ok()) {
                json(&mut output, ACTION_STATE, &state).await?;
                continue;
            }
            tokio::select! {
                n = rx.read(&mut buf) => {
                    let n = n?;
                    if n == 0 { return Ok(()); }
                    send(&mut output, DATA, &buf[..n]).await?;
                }
                _ = tick.tick() => {
                    let snapshot = stats.borrow_and_update().clone();
                    json(&mut output, STATS, &snapshot).await?;
                }
                changed = latest.changed() => {
                    if changed.is_err() { return Ok(()); }
                    let layout = latest.borrow_and_update().clone();
                    json(&mut output, MONITORS, &layout).await?;
                }
                state = async {
                    match &mut action_states {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let Some(state) = state else { return Ok(()) };
                    json(&mut output, ACTION_STATE, &state).await?;
                }
                changed = cursor.changed() => {
                    if changed.is_err() { return Ok(()); }
                    let state = *cursor.borrow_and_update();
                    json(&mut output, POINTER, &state).await?;
                }
            }
        }
    };
    let (cancel, shutdown) = tokio::sync::oneshot::channel();
    let run = server.serve_until(inside, shutdown);
    tokio::pin!(run);
    let result = tokio::select! {
        outcome = &mut run => return outcome,
        result = down => result,
        result = up => result,
    };
    let _ = cancel.send(());
    run.await?;
    result
}

/// Call before parsing CLI arguments or starting a Tauri single-instance app.
pub fn worker_entry() -> Option<std::process::ExitCode> {
    entry(host::prepare)
}

#[cfg(feature = "test-pattern")]
pub fn pattern_entry() -> Option<std::process::ExitCode> {
    entry(host::prepare_test_pattern)
}

fn entry(prepare: fn(host::Options) -> Result<host::Prepared>) -> Option<std::process::ExitCode> {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(WORKER)) {
        return None;
    }
    use std::process::ExitCode;
    use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
    if ![STD_INPUT_HANDLE, STD_OUTPUT_HANDLE].iter().all(|&h| {
        // SAFETY: The handles are borrowed from this process and never closed here.
        unsafe { GetFileType(GetStdHandle(h)) == FILE_TYPE_PIPE }
    }) {
        return Some(ExitCode::FAILURE);
    }
    let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        return Some(ExitCode::FAILURE);
    };
    let result =
        rt.block_on(async { worker(tokio::io::stdin(), tokio::io::stdout(), prepare).await });
    // A pending blocking stdin read should not hold the process alive after RDP closes.
    rt.shutdown_timeout(Duration::from_millis(300));
    Some(if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

type OpenResult = Result<(BoxedStream, DesktopInfo), OpenErr>;
type Opening = std::pin::Pin<Box<dyn std::future::Future<Output = OpenResult> + Send>>;

pub fn open(request: DesktopRequest, ctx: OpenContext) -> Opening {
    Box::pin(async move {
        let exe = std::env::current_exe()
            .map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, e.to_string()))?;
        spawn(exe, request, ctx)
            .await
            .map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, format!("启动桌面共享失败：{e:#}")))
    })
}

/// A local test can explicitly install this provider. It never touches the
/// interactive desktop, even if a test sends keyboard or mouse events.
#[cfg(feature = "test-pattern")]
pub fn open_pattern(request: DesktopRequest, ctx: OpenContext) -> Opening {
    open_pattern_with_availability(request, ctx, None)
}

/// Local integration fixture only. The receiver cannot be supplied by a
/// peer and never affects an interactive worker.
#[cfg(feature = "test-pattern")]
pub fn open_pattern_with_availability(
    request: DesktopRequest,
    ctx: OpenContext,
    availability: Option<watch::Receiver<bool>>,
) -> Opening {
    open_fixture(request, ctx, availability, false)
}

#[cfg(feature = "test-pattern")]
pub fn open_wide_pattern(request: DesktopRequest, ctx: OpenContext) -> Opening {
    open_fixture(request, ctx, None, true)
}

#[cfg(feature = "test-pattern")]
fn open_fixture(
    request: DesktopRequest,
    ctx: OpenContext,
    availability: Option<watch::Receiver<bool>>,
    wide: bool,
) -> Opening {
    Box::pin(async move {
        let run = async {
            if let Some(dir) =
                std::env::var_os("NEXTERM_PATTERN_DIR").filter(|_| availability.is_none() && !wide)
            {
                let fixture = std::path::PathBuf::from(dir).join("node-pattern.exe");
                return spawn(fixture, request, ctx).await;
            }
            let (mut input, down) = tokio::io::duplex(PIPE);
            let (up, mut output) = tokio::io::duplex(PIPE);
            tokio::spawn(async move {
                let _ = worker(down, up, move |options| {
                    let mut pattern = if wide {
                        host::prepare_wide_pattern(options)?
                    } else {
                        host::prepare_test_pattern(options)?
                    };
                    if let Some(availability) = availability {
                        pattern.set_pattern_availability(availability);
                    }
                    Ok(pattern)
                })
                .await;
            });
            json(&mut input, SETTINGS, &request).await?;
            let (kind, buf) = receive(&mut output).await?;
            ensure!(kind == READY, "synthetic worker failed to start");
            let info = parse(&buf)?;
            let (client, local) = tokio::io::duplex(PIPE);
            tokio::spawn(async move {
                tokio::select! {
                    _ = closed(&ctx.ctrl) => (),
                    _ = forward(local, &mut input, &mut output, &ctx.ctrl, ctx.ctrl_rx) => (),
                }
            });
            Ok::<_, anyhow::Error>((Box::new(client) as BoxedStream, info))
        };
        run.await
            .map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, e.to_string()))
    })
}

async fn spawn(
    exe: std::path::PathBuf,
    request: DesktopRequest,
    ctx: OpenContext,
) -> Result<(BoxedStream, DesktopInfo)> {
    let mut child = Command::new(exe)
        .arg(WORKER)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW: no additional console over the shared desktop
        .kill_on_drop(true)
        .spawn()
        .context("无法创建桌面工作进程")?;
    let mut input = child.stdin.take().context("工作进程输入不可用")?;
    let mut output = child.stdout.take().context("工作进程输出不可用")?;
    json(&mut input, SETTINGS, &request).await?;
    let (kind, buf) = receive(&mut output).await.context("桌面工作进程未就绪")?;
    if kind == FAILED {
        bail!("{}", String::from_utf8_lossy(&buf));
    }
    ensure!(kind == READY, "桌面工作进程返回无效应答");
    let info = parse(&buf)?;
    let (client, local) = tokio::io::duplex(PIPE);
    let OpenContext { ctrl, ctrl_rx, .. } = ctx;
    tokio::spawn(async move {
        let result = tokio::select! {
            _ = closed(&ctrl) => Ok(()),
            result = forward(local, &mut input, &mut output, &ctrl, ctrl_rx) => result,
        };
        // Closing the input pipe asks the worker to release held buttons and
        // keys. Bound the grace period so a stuck graphics driver cannot leak it.
        drop(input);
        drop(output);
        if result.is_err() && !ctrl.is_closed() {
            ctrl.abort("本机桌面共享已停止");
        }
        if tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    });
    Ok((Box::new(client), info))
}

async fn closed(ctrl: &CtrlSender) {
    while !ctrl.is_closed() {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn forward(
    stream: DuplexStream,
    input: &mut (impl AsyncWrite + Unpin),
    output: &mut (impl AsyncRead + Unpin),
    ctrl: &CtrlSender,
    mut events: mpsc::UnboundedReceiver<Ctrl>,
) -> Result<()> {
    let (mut rx, mut tx) = tokio::io::split(stream);
    let down = async {
        let mut buf = vec![0; BUFFER];
        loop {
            tokio::select! {
                n = rx.read(&mut buf) => {
                    let n = n?;
                    if n == 0 { return Ok(()); }
                    send(input, DATA, &buf[..n]).await?;
                }
                msg = events.recv() => match msg {
                    Some(Ctrl::DesktopMonitor { choice }) => {
                        json(input, SELECT_MONITOR, &choice).await?;
                    }
                    Some(Ctrl::DesktopAction { request }) => {
                        json(input, ACTION, &request).await?;
                    }
                    Some(Ctrl::DesktopQuality { tuning }) => {
                        tuning.validate()?;
                        json(input, SETTINGS, &tuning).await?;
                    }
                    None => return Ok(()),
                    _ => {}
                }
            }
        }
    };
    let up = async {
        loop {
            let (kind, buf) = receive(output).await?;
            match kind {
                DATA => tx.write_all(&buf).await?,
                STATS => ctrl.send(&Ctrl::DesktopStats {
                    stats: parse::<Stats>(&buf)?,
                })?,
                POINTER => ctrl.send(&Ctrl::DesktopPointer {
                    pointer: parse(&buf)?,
                })?,
                ACTION_STATE => ctrl.send(&Ctrl::DesktopActionState {
                    state: parse(&buf)?,
                })?,
                MONITORS => {
                    let layout = parse::<MonitorLayout>(&buf)?;
                    ensure!(layout.valid(), "无效的显示器布局");
                    ctrl.send(&Ctrl::DesktopMonitors { layout })?;
                }
                _ => bail!("无效的桌面应答"),
            }
        }
    };
    tokio::select! {
        r = up => r,
        r = down => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexterm_core::node::desktop::Access;
    use tokio::time::timeout;

    #[tokio::test]
    async fn private_packets_are_bounded_and_binary_safe() {
        let (mut reader, mut writer) = tokio::io::duplex(BUFFER + 16);
        let bytes: Vec<_> = (0..=255).cycle().take(BUFFER).collect();
        send(&mut writer, DATA, &bytes).await.unwrap();
        assert_eq!(receive(&mut reader).await.unwrap(), (DATA, bytes));
        assert!(send(&mut writer, DATA, &[0; BUFFER + 1]).await.is_err());
        writer.write_all(&[DATA, 255, 255]).await.unwrap();
        assert!(receive(&mut reader).await.is_err());
    }

    /// Handshake only, never asks the worker to capture or control the desktop.
    /// Verifies actual inherited handles for both Windows GUI and console targets.
    #[tokio::test]
    #[ignore = "requires both built Node executables in NEXTERM_WORKER_DIR and an unlocked desktop"]
    async fn packaged_workers_start_and_stop_with_their_parent_pipe() -> Result<()> {
        let dir = std::path::PathBuf::from(
            std::env::var_os("NEXTERM_WORKER_DIR").expect("NEXTERM_WORKER_DIR"),
        );
        let request = DesktopRequest {
            initial_monitor: None,
            local_priority: true,
            access: Access {
                view_only: true,
                clipboard: false,
                clipboard_files: false,
                audio: false,
            },
            tuning: Tuning::default(),
            hardware_encoding: true,
        };
        for bin in ["nexterm-node.exe", "nexterm-node-gui.exe"] {
            let mut worker = Command::new(dir.join(bin))
                .arg(WORKER)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .creation_flags(0x08000000)
                .kill_on_drop(true)
                .spawn()?;
            let mut stdin = worker.stdin.take().unwrap();
            let mut stdout = worker.stdout.take().unwrap();
            json(&mut stdin, SETTINGS, &request).await?;
            let (kind, bytes) = timeout(Duration::from_secs(8), receive(&mut stdout)).await??;
            if kind == FAILED {
                bail!("{}: {}", bin, String::from_utf8_lossy(&bytes));
            }
            ensure!(kind == READY, "worker not ready");
            let info: DesktopInfo = parse(&bytes)?;
            assert_eq!(info.access, request.access);
            assert_eq!(info.fingerprint.len(), 95);
            ensure!(!info.password.is_empty(), "worker login missing");
            drop(stdin);
            timeout(Duration::from_secs(4), worker.wait()).await??;
            eprintln!("{bin}: private worker handshake, cancellation and exit verified");
        }
        Ok(())
    }
}
