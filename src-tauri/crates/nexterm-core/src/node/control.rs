//! Local control endpoint of a running node (design 9.2), shared by `nexterm-node run` and
//! `nexterm-node-gui`: 127.0.0.1 on a random port, a random
//! bearer token, both written to `<data>/node-control.json`. One JSON line per request and per
//! reply over a TCP connection:
//!
//! ```text
//! -> {"token": "...", "cmd": "status" | "code" | ..., "arg": "...", "flag": true, "password": "..."}
//! <- {"ok": true, "data": ...} | {"ok": false, "error": "..."}
//! ```

use std::path::Path;
use std::time::Duration;

use super::host::{parse_device_id, NodeHost};
use super::host_store::{read_secret, write_secret, CONTROL_FILE};

const PURPOSE_CONTROL: &[u8] = b"Nexterm/node.control/v1";
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub token: String,
    pub cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arg: Option<String>,
    #[serde(default)]
    pub flag: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<super::desktop::Access>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

impl Request {
    pub fn new(cmd: &str) -> Self {
        Request { cmd: cmd.into(), ..Default::default() }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Endpoint {
    port: u16,
    token: String,
    pid: u32,
}

/// Runs one command against a host (the running node, or an offline one for some commands).
pub fn dispatch(host: &NodeHost, req: &Request) -> Result<Value, String> {
    let arg = || req.arg.as_deref().unwrap_or("").trim().to_string();
    match req.cmd.as_str() {
        "status" => Ok(serde_json::to_value(host.status()).expect("status")),
        "id" => Ok(json!({ "id": host.node_id().map(|i| i.as_str().to_string()) })),
        "id_reset" => {
            host.reset_identity()?;
            Ok(json!({}))
        }
        "code" => Ok(json!({ "id": host.node_id().map(|i| i.as_str().to_string()), "code": host.one_time_code() })),
        "code_new" => Ok(json!({ "id": host.node_id().map(|i| i.as_str().to_string()), "code": host.rotate_one_time() })),
        "password_set" => {
            let pw = req.password.as_deref().ok_or("缺少密码")?;
            host.set_permanent_password(pw, req.flag)?;
            Ok(json!({}))
        }
        "password_clear" => {
            host.clear_permanent_password()?;
            Ok(json!({}))
        }
        "devices" => Ok(serde_json::to_value(host.devices()).expect("devices")),
        "revoke" => {
            let id = parse_device_id(&arg())?;
            if host.revoke_device(&id)? {
                Ok(json!({}))
            } else {
                Err(format!("没有信任设备 {}", arg()))
            }
        }
        "revoke_all" => Ok(json!({ "count": host.revoke_all_devices()? })),
        "kill" => host.kill(&arg()).map(|m| json!({ "message": m })),
        "pending" => Ok(serde_json::to_value(host.pending_approvals()).expect("pending")),
        "approve_desktop" => {
            let id: u64 = arg().parse().map_err(|_| format!("无效的请求编号：{}", arg()))?;
            let access = req.desktop.ok_or("缺少桌面授权范围")?;
            let expiry = req.expires_at.ok_or("缺少桌面授权有效期")?;
            if host.approve_desktop(id, access, expiry) {
                Ok(json!({}))
            } else {
                Err("桌面申请的权限不匹配或请求已过期，请重新确认".into())
            }
        }
        "approve" | "deny" => {
            let id: u64 = arg().parse().map_err(|_| format!("无效的请求编号：{}", arg()))?;
            if host.answer_approval(id, req.cmd == "approve") {
                Ok(json!({}))
            } else {
                Err(format!("没有等待确认的连接 {id}（可能已超时，桌面请求请用新版 Node 单独确认）"))
            }
        }
        other => Err(format!("未知命令：{other}")),
    }
}

/// Starts the endpoint and writes `node-control.json`. The returned task serves until aborted.
pub async fn serve(host: NodeHost, dir: &Path) -> Result<tokio::task::JoinHandle<()>, String> {
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| format!("无法打开本机控制端口：{e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let raw: [u8; 24] = crate::remote_crypto::random();
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let ep = Endpoint { port, token: token.clone(), pid: std::process::id() };
    write_secret(&dir.join(CONTROL_FILE), PURPOSE_CONTROL, &serde_json::to_vec_pretty(&ep).expect("endpoint"))
        .map_err(|e| format!("写入 {CONTROL_FILE} 失败：{e}"))?;
    Ok(tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let host = host.clone();
            let token = token.clone();
            tokio::spawn(async move {
                let _ = handle(stream, &host, &token).await;
            });
        }
    }))
}

async fn handle(stream: TcpStream, host: &NodeHost, token: &str) -> std::io::Result<()> {
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = tokio::time::timeout(Duration::from_secs(30), lines.next_line()).await.ok().transpose()? .flatten() {
        let reply = match serde_json::from_str::<Request>(&line) {
            Err(e) => Reply { ok: false, data: None, error: Some(format!("请求格式无效：{e}")) },
            Ok(req) if !constant_eq(req.token.as_bytes(), token.as_bytes()) => {
                Reply { ok: false, data: None, error: Some("控制令牌无效".into()) }
            }
            Ok(req) => match dispatch(host, &req) {
                Ok(data) => Reply { ok: true, data: Some(data), error: None },
                Err(e) => Reply { ok: false, data: None, error: Some(e) },
            },
        };
        let mut out = serde_json::to_vec(&reply).expect("reply");
        out.push(b'\n');
        w.write_all(&out).await?;
    }
    Ok(())
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn remove_endpoint(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(CONTROL_FILE));
}

/// Why a control call could not be made.
#[derive(Debug)]
pub enum CallError {
    /// No running node (no endpoint file, or nothing listening).
    NotRunning,
    /// The node answered with an error, or the exchange failed.
    Failed(String),
}

/// Sends one request to the running node of `dir`.
pub async fn call(dir: &Path, mut req: Request) -> Result<Value, CallError> {
    let text = match read_secret(&dir.join(CONTROL_FILE), PURPOSE_CONTROL) {
        Ok(Some(t)) => t,
        Ok(None) => return Err(CallError::NotRunning),
        Err(e) => return Err(CallError::Failed(e)),
    };
    let ep: Endpoint = serde_json::from_slice(&text).map_err(|_| CallError::Failed(format!("{CONTROL_FILE} 格式无效")))?;
    let stream = match tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(("127.0.0.1", ep.port))).await {
        Ok(Ok(s)) => s,
        _ => return Err(CallError::NotRunning),
    };
    req.token = ep.token;
    let (r, mut w) = stream.into_split();
    let mut line = serde_json::to_vec(&req).expect("request");
    line.push(b'\n');
    w.write_all(&line).await.map_err(|e| CallError::Failed(e.to_string()))?;
    let mut lines = BufReader::new(r).lines();
    let reply = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
        .await
        .map_err(|_| CallError::Failed("节点没有响应".into()))?
        .map_err(|e| CallError::Failed(e.to_string()))?
        .ok_or_else(|| CallError::Failed("节点关闭了连接".into()))?;
    let reply: Reply = serde_json::from_str(&reply).map_err(|e| CallError::Failed(format!("节点回复格式无效：{e}")))?;
    if reply.ok {
        Ok(reply.data.unwrap_or(Value::Null))
    } else {
        Err(CallError::Failed(reply.error.unwrap_or_default()))
    }
}
