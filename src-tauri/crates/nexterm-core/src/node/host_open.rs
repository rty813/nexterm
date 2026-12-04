//! What a node opens besides TCP (design 6.1 / 8.3–8.5): a serial port, its own adb server, and a
//! pseudo terminal. Each becomes a byte stream the mux bridges to the controller; policy checks
//! happen in `host_link` before these run.

use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::proto::{Ctrl, OpenErr};
use crate::models::{EnvVar, SerialConfig};
use crate::net::BoxedStream;
use crate::pty::{PtyShell, PtySpec};
use crate::sink::{ControlMsg, OutputSink};

/// Buffer between a blocking device and the async stream.
const PIPE: usize = 64 * 1024;
/// The node's adb server.
const ADB_SERVER: (&str, u16) = ("127.0.0.1", 5037);

// ---------------------------------------------------------------------------------------------
// Serial

/// Opens `port` on this machine and bridges it with two threads (serial I/O is blocking). The
/// port stays open until the controller closes the stream or the port fails.
pub async fn open_serial(port: &str, cfg: &SerialConfig) -> Result<(BoxedStream, Value), OpenErr> {
    let (name, cfg) = (port.trim().to_string(), cfg.clone());
    let opened = {
        let (name, cfg) = (name.clone(), cfg.clone());
        tokio::task::spawn_blocking(move || crate::serial::open(&name, &cfg)).await
    };
    let port = match opened {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return Err(OpenErr::new(OpenErr::CONNECT_FAILED, format!("{e:#}"))),
        Err(e) => return Err(OpenErr::new(OpenErr::CONNECT_FAILED, e.to_string())),
    };
    let mut reader = port.try_clone().map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, format!("克隆串口读取句柄失败：{e}")))?;
    let mut writer = port;
    let (mine, theirs) = tokio::io::duplex(PIPE);
    let (mut rd, mut wr) = tokio::io::split(theirs);
    let closed = Arc::new(AtomicBool::new(false));
    let rt = tokio::runtime::Handle::current();

    // Port -> controller. A full window blocks here; the port's driver buffer takes the rest
    // (a serial line cannot be paused unless it uses flow control).
    {
        let closed = closed.clone();
        let rt = rt.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while !closed.load(Ordering::Acquire) {
                match reader.read(&mut buf) {
                    Ok(0) => {}
                    Ok(n) => {
                        if rt.block_on(wr.write_all(&buf[..n])).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
            }
            closed.store(true, Ordering::Release);
            let _ = rt.block_on(wr.shutdown());
        });
    }
    // Controller -> port.
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 4096];
        loop {
            match rt.block_on(rd.read(&mut buf)) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if writer.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            }
        }
        closed.store(true, Ordering::Release);
    });
    Ok((Box::new(mine), json!({ "port": name, "baudRate": cfg.baud_rate })))
}

/// `serial.list`: the serial ports present on this machine.
pub fn list_serial() -> Value {
    json!(crate::serial::list_ports())
}

// ---------------------------------------------------------------------------------------------
// ADB

/// adb on this machine: `NEXTERM_ADB`, `<data>/platform-tools`, the Android SDK, then PATH.
pub fn find_adb(data_dir: &Path) -> Option<PathBuf> {
    let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("NEXTERM_ADB") {
        candidates.push(PathBuf::from(p));
    }
    candidates.push(data_dir.join("platform-tools").join(exe));
    for var in ["ANDROID_SDK_ROOT", "ANDROID_HOME"] {
        if let Some(sdk) = std::env::var_os(var) {
            candidates.push(PathBuf::from(sdk).join("platform-tools").join(exe));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|d| d.join(exe)));
    }
    if cfg!(windows) {
        if let Some(local) = dirs::data_local_dir() {
            candidates.push(local.join("Android").join("Sdk").join("platform-tools").join(exe));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn dial_adb() -> std::io::Result<TcpStream> {
    tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(ADB_SERVER))
        .await
        .map_err(|_| std::io::Error::new(ErrorKind::TimedOut, "连接 adb server 超时"))?
}

/// A socket to this machine's adb server, starting the server first when nothing listens.
pub async fn open_adb(data_dir: &Path) -> Result<(BoxedStream, Value), OpenErr> {
    if let Ok(s) = dial_adb().await {
        let _ = s.set_nodelay(true);
        return Ok((Box::new(s), json!({ "started": false })));
    }
    let Some(adb) = find_adb(data_dir) else {
        return Err(OpenErr::new(
            OpenErr::NO_ADB,
            format!(
                "节点上没有运行 adb server，也没有找到 adb；请在节点上安装 Android platform-tools（加入 PATH，或放到 {}）",
                data_dir.join("platform-tools").display()
            ),
        ));
    };
    let started = {
        let adb = adb.clone();
        tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new(&adb);
            cmd.arg("start-server").stdin(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            cmd.output()
        })
        .await
    };
    match started {
        Ok(Ok(out)) if out.status.success() => {}
        Ok(Ok(out)) => {
            let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(OpenErr::new(OpenErr::CONNECT_FAILED, format!("adb start-server 失败：{msg}")));
        }
        Ok(Err(e)) => return Err(OpenErr::new(OpenErr::CONNECT_FAILED, format!("无法运行 {}：{e}", adb.display()))),
        Err(e) => return Err(OpenErr::new(OpenErr::CONNECT_FAILED, e.to_string())),
    }
    match dial_adb().await {
        Ok(s) => {
            let _ = s.set_nodelay(true);
            Ok((Box::new(s), json!({ "started": true })))
        }
        Err(e) => Err(OpenErr::new(OpenErr::CONNECT_FAILED, format!("adb server 已启动，但无法连接 127.0.0.1:5037：{e}"))),
    }
}

/// `adb.pair`: wireless debugging pairing runs the adb program (not a server command).
pub async fn adb_pair(data_dir: &Path, args: &Value) -> Result<Value, String> {
    let host = args.get("host").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let port = args.get("port").and_then(Value::as_u64).unwrap_or(0);
    let code = args.get("code").and_then(Value::as_str).unwrap_or("").trim().to_string();
    if host.is_empty() || port == 0 || port > 65535 || code.is_empty() {
        return Err("配对需要地址、端口和配对码".into());
    }
    let adb = find_adb(data_dir).ok_or("节点上没有找到 adb")?;
    let out = tokio::task::spawn_blocking(move || {
        let mut cmd = std::process::Command::new(&adb);
        cmd.arg("pair").arg(format!("{host}:{port}")).arg(&code).stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.output()
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("无法运行 adb：{e}"))?;
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string();
    if out.status.success() && !text.to_ascii_lowercase().contains("fail") {
        Ok(json!({ "message": text }))
    } else {
        Err(if text.is_empty() { "配对失败".into() } else { text })
    }
}

// ---------------------------------------------------------------------------------------------
// Pseudo terminal

/// The shells a `pty` OPEN may start on this machine (`shell.list`).
pub fn list_shells() -> Value {
    // "default": the node's usual shell, whatever its system (what a controller sends for a
    // custom pane without a command).
    let mut shells: Vec<&str> = vec!["default"];
    if cfg!(windows) {
        shells.extend(["powershell", "cmd"]);
        if which("wsl.exe").is_some() {
            shells.push("wsl");
        }
        if crate::git_bash::find().is_some() {
            shells.push("gitbash");
        }
    } else {
        shells.push("bash");
    }
    shells.push("custom");
    json!({ "shells": shells, "os": std::env::consts::OS })
}

fn which(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file())
}

/// The pty program for a `pty` OPEN's shell name.
pub fn pty_shell(shell: &str, command: Option<&str>) -> Result<PtyShell, OpenErr> {
    let unsupported = |name: &str| OpenErr::new(OpenErr::UNSUPPORTED, format!("节点（{}）不支持 {name}", std::env::consts::OS));
    Ok(match shell {
        "custom" => PtyShell::Custom(command.map(str::to_string)),
        "default" if cfg!(windows) => PtyShell::Powershell,
        "default" => PtyShell::Default,
        "powershell" if cfg!(windows) => PtyShell::Powershell,
        "cmd" if cfg!(windows) => PtyShell::Cmd,
        "wsl" if cfg!(windows) => PtyShell::Wsl,
        "gitbash" if cfg!(windows) => PtyShell::GitBash,
        "bash" if !cfg!(windows) => PtyShell::Default,
        "bash" => PtyShell::GitBash,
        other => return Err(unsupported(other)),
    })
}

/// Pty output -> the stream; the end of the program ends the stream.
struct PipeSink {
    out: mpsc::Sender<Vec<u8>>,
}

impl OutputSink for PipeSink {
    fn emit_output(&self, _instance_id: &str, data: &[u8]) {
        // Called from the pty's reader thread: blocking here is the backpressure.
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = self.out.try_send(data.to_vec());
        } else {
            let _ = self.out.blocking_send(data.to_vec());
        }
    }

    fn emit_state(&self, _instance_id: &str, status: &str, _message: Option<String>) {
        if status == "disconnected" || status == "error" {
            // An empty chunk tells the pump the program ended.
            if tokio::runtime::Handle::try_current().is_ok() {
                let _ = self.out.try_send(Vec::new());
            } else {
                let _ = self.out.blocking_send(Vec::new());
            }
        }
    }
}

pub struct PtyRequest {
    pub shell: PtyShell,
    pub cwd: Option<String>,
    pub startup_command: Option<String>,
    pub env: Vec<EnvVar>,
    pub cols: u16,
    pub rows: u16,
    pub instance: String,
}

/// Starts the program in a pseudo terminal on this machine. CTRL resize from the controller
/// resizes it; the controller closing the stream closes the terminal.
pub fn open_pty(req: PtyRequest, ctrl_rx: mpsc::UnboundedReceiver<Ctrl>) -> Result<(BoxedStream, Value), OpenErr> {
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    let sink = Arc::new(PipeSink { out: out_tx });
    let spec = PtySpec {
        instance_id: req.instance,
        shell: req.shell,
        cols: req.cols,
        rows: req.rows,
        term: String::new(),
        // Blank keeps the node's current folder; None starts in the home folder.
        working_dir: req.cwd.filter(|c| !c.trim().is_empty()),
        startup_command: req.startup_command.filter(|s| !s.trim().is_empty()),
        env: Vec::new(),
        session_env: req.env,
    };
    let handle = crate::pty::spawn_pty(spec, sink).map_err(|e| OpenErr::new(OpenErr::CONNECT_FAILED, format!("{e:#}")))?;
    let (mine, theirs): (DuplexStream, DuplexStream) = tokio::io::duplex(PIPE);
    let (mut rd, mut wr) = tokio::io::split(theirs);
    tokio::spawn(async move {
        while let Some(chunk) = out_rx.recv().await {
            if chunk.is_empty() || wr.write_all(&chunk).await.is_err() {
                break;
            }
        }
        let _ = wr.shutdown().await;
    });
    tokio::spawn(async move {
        let mut buf = vec![0u8; 16 * 1024];
        let mut ctrl_rx = Some(ctrl_rx);
        loop {
            tokio::select! {
                r = rd.read(&mut buf) => match r {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if handle.send(ControlMsg::Write(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                },
                c = async { ctrl_rx.as_mut().unwrap().recv().await }, if ctrl_rx.is_some() => match c {
                    Some(Ctrl::Resize { cols, rows }) => {
                        let _ = handle.send(ControlMsg::Resize(cols, rows));
                    }
                    Some(_) => {}
                    None => ctrl_rx = None,
                },
            }
        }
        let _ = handle.send(ControlMsg::Close);
    });
    Ok((Box::new(mine), json!({ "os": std::env::consts::OS })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shells_by_platform() {
        assert!(matches!(pty_shell("custom", Some("echo hi")), Ok(PtyShell::Custom(Some(_)))));
        if cfg!(windows) {
            assert_eq!(pty_shell("powershell", None).unwrap(), PtyShell::Powershell);
            assert_eq!(pty_shell("cmd", None).unwrap(), PtyShell::Cmd);
            assert_eq!(pty_shell("bash", None).unwrap(), PtyShell::GitBash);
            assert_eq!(pty_shell("default", None).unwrap(), PtyShell::Powershell);
        } else {
            assert!(pty_shell("powershell", None).is_err());
            assert_eq!(pty_shell("bash", None).unwrap(), PtyShell::Default);
            assert_eq!(pty_shell("default", None).unwrap(), PtyShell::Default);
        }
        assert!(pty_shell("zsh-nope", None).is_err());
        let v = list_shells();
        let shells = v["shells"].as_array().unwrap();
        assert!(shells.iter().any(|s| s == "custom"));
        assert!(shells.iter().any(|s| s == "default"));
    }

    #[test]
    fn find_adb_in_data_dir() {
        let dir = std::env::temp_dir().join(format!("nexterm-adb-{}", std::process::id()));
        let tools = dir.join("platform-tools");
        std::fs::create_dir_all(&tools).unwrap();
        let exe = tools.join(if cfg!(windows) { "adb.exe" } else { "adb" });
        std::fs::write(&exe, b"").unwrap();
        // NEXTERM_ADB may point elsewhere on a dev machine; the data dir copy must at least be found.
        let found = find_adb(&dir).unwrap();
        assert!(found == exe || std::env::var_os("NEXTERM_ADB").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn serial_open_error_is_reported() {
        let cfg = SerialConfig::default();
        let e = open_serial("NO_SUCH_PORT_9", &cfg).await.err().unwrap();
        assert_eq!(e.code, OpenErr::CONNECT_FAILED);
        assert!(e.message.contains("NO_SUCH_PORT_9"), "{}", e.message);
    }

    #[tokio::test]
    async fn pty_runs_a_command_and_ends() {
        let cmd = if cfg!(windows) { "cmd.exe /c echo nexterm-pty-ok" } else { "sh -c 'echo nexterm-pty-ok'" };
        let (_ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let req = PtyRequest {
            shell: PtyShell::Custom(Some(cmd.into())),
            cwd: Some(String::new()),
            startup_command: None,
            env: Vec::new(),
            cols: 80,
            rows: 24,
            instance: "t".into(),
        };
        let (mut s, _) = open_pty(req, ctrl_rx).unwrap();
        let mut all = Vec::new();
        let read = async {
            let mut buf = [0u8; 4096];
            loop {
                match s.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        // ConPTY asks for the cursor position first (the controller's xterm.js answers).
                        if buf[..n].windows(4).any(|w| w == b"[6n") {
                            s.write_all(b"[1;1R").await.unwrap();
                        }
                        all.extend_from_slice(&buf[..n]);
                        if String::from_utf8_lossy(&all).contains("nexterm-pty-ok") {
                            break;
                        }
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(20), read).await.unwrap();
        assert!(String::from_utf8_lossy(&all).contains("nexterm-pty-ok"), "{}", String::from_utf8_lossy(&all));
    }
}
