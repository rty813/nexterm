//! The node's relay connection (relay `server.js`, "Remote nodes"): register or come online with
//! the identity key, then act as the host of the node's room: one [`super::host_link`] per client.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::{self, Message};

use super::host::{host_log, Inner, RelayState};
use super::id::NodeId;
use crate::relay_link::{self, Ws, R_DATA, R_JOIN, R_KICK, R_LEAVE};

const BACKOFF_MIN: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// After a 4000 (another socket took our ID) or an auth failure, wait this long.
const BACKOFF_CONFLICT: Duration = Duration::from_secs(120);
/// A connection that stayed up this long resets the backoff.
const STABLE: Duration = Duration::from_secs(30);
const CHALLENGE_TIMEOUT: Duration = Duration::from_secs(15);
/// The relay pings every 25 s; silence this long means the link is dead.
const READ_TIMEOUT: Duration = Duration::from_secs(70);

/// Why a relay connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    /// No relay configured or the URL is invalid.
    Config(String),
    /// HTTP 401: the relay wants a different HOST_TOKEN.
    Token,
    /// HTTP 404 when coming online: the relay does not know our ID (registry lost).
    UnknownId,
    /// Close 4000: another connection took over this node ID.
    Replaced,
    /// Close 4001: the relay refused our identity (ID bound to another key, bad signature).
    AuthFailed(String),
    /// Close 4002 or a transport error: try again.
    Transient(String),
}

impl std::fmt::Display for RelayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RelayError::Config(m) => f.write_str(m),
            RelayError::Token => f.write_str("中继拒绝了令牌（HOST_TOKEN 不对）"),
            RelayError::UnknownId => f.write_str("中继不认识此节点 ID"),
            RelayError::Replaced => f.write_str("另一个进程用同一个节点 ID 连上了中继"),
            RelayError::AuthFailed(m) => write!(f, "中继拒绝了节点身份：{m}"),
            RelayError::Transient(m) => f.write_str(m),
        }
    }
}

fn ws_url(relay: &str) -> Result<String, RelayError> {
    if relay.trim().is_empty() {
        return Err(RelayError::Config("未配置中继地址".into()));
    }
    relay_link::relay_urls(relay)
        .map(|(ws, _)| ws)
        .ok_or_else(|| RelayError::Config(format!("中继地址无效：{relay}（应以 https:// 或 http:// 开头）")))
}

fn close_error(code: u16, reason: &str) -> RelayError {
    match code {
        4000 => RelayError::Replaced,
        4001 => RelayError::AuthFailed(reason.to_string()),
        4002 => RelayError::Transient("中继认证超时".into()),
        _ if reason.is_empty() => RelayError::Transient("中继关闭了连接".into()),
        _ => RelayError::Transient(format!("中继关闭了连接：{reason}")),
    }
}

async fn connect(url: &str) -> Result<Ws, RelayError> {
    match tokio::time::timeout(Duration::from_secs(15), tokio_tungstenite::connect_async(url)).await {
        Err(_) => Err(RelayError::Transient("连接中继超时".into())),
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(tungstenite::Error::Http(resp))) => match resp.status().as_u16() {
            401 => Err(RelayError::Token),
            404 => Err(RelayError::UnknownId),
            s => Err(RelayError::Transient(format!("中继返回 HTTP {s}"))),
        },
        Ok(Err(e)) => Err(RelayError::Transient(format!("无法连接中继：{e}"))),
    }
}

/// Connects and answers the challenge. `register`: send `pub=` (first run, or the relay lost us).
/// `ask_id`: send our ID as `id=` (the relay keeps it when free). Returns the socket after
/// `ready` and the ID the relay confirmed.
async fn authenticate(inner: &Inner, register: bool, ask_id: bool) -> Result<(Ws, NodeId), RelayError> {
    let (url, identity, id) = {
        let st = inner.lock();
        (ws_url(&st.cfg.relay)?, st.identity.clone(), st.node_id.filter(|_| ask_id))
    };
    let token = inner.lock().cfg.token.clone();
    let mut q = format!("{url}?role=node");
    if register {
        q.push_str(&format!("&pub={}", identity.public_key_b64url()));
    }
    if let Some(id) = id {
        q.push_str(&format!("&id={}", id.as_str()));
    } else if !register {
        return Err(RelayError::UnknownId);
    }
    if !token.is_empty() {
        q.push_str(&format!("&token={}", relay_link::percent_encode(&token)));
    }
    let mut ws = connect(&q).await?;
    let step = async {
        let mut challenged = false;
        loop {
            let msg = ws.next().await.ok_or_else(|| RelayError::Transient("中继关闭了连接".into()))?;
            let msg = msg.map_err(|e| RelayError::Transient(e.to_string()))?;
            let text = match msg {
                Message::Text(t) => t.to_string(),
                Message::Close(f) => {
                    let (code, reason) = f.map(|f| (u16::from(f.code), f.reason.to_string())).unwrap_or((1000, String::new()));
                    return Err(close_error(code, &reason));
                }
                _ => continue,
            };
            let v: Value = serde_json::from_str(&text).map_err(|_| RelayError::Transient("中继消息格式无效".into()))?;
            match v.get("t").and_then(Value::as_str) {
                Some("challenge") if !challenged => {
                    challenged = true;
                    let nonce = v.get("nonce").and_then(Value::as_str).unwrap_or("");
                    let sig = identity.relay_signature_b64url(nonce).map_err(RelayError::Transient)?;
                    let mut auth = serde_json::json!({ "t": "auth", "sig": sig });
                    if register {
                        auth["pub"] = Value::String(identity.public_key_b64url());
                    }
                    ws.send(Message::Text(auth.to_string().into())).await.map_err(|e| RelayError::Transient(e.to_string()))?;
                }
                Some("ready") if challenged => {
                    let id = v.get("id").and_then(Value::as_str).unwrap_or("");
                    return NodeId::parse(id).map_err(|e| RelayError::Transient(format!("中继返回的节点 ID 无效：{e}")));
                }
                _ => {}
            }
        }
    };
    let id = tokio::time::timeout(CHALLENGE_TIMEOUT, step)
        .await
        .map_err(|_| RelayError::Transient("中继认证超时".into()))??;
    Ok((ws, id))
}

/// Stores the confirmed ID. A different ID than before invalidates the permanent password
/// (its verifier is salted with the ID).
fn adopt_id(inner: &Inner, id: NodeId) -> Result<(), String> {
    let old = inner.lock().node_id;
    if old == Some(id) {
        return Ok(());
    }
    inner.store.save_node_id(Some(&id))?;
    let had_permanent = {
        let mut st = inner.lock();
        st.node_id = Some(id);
        st.otp_changed();
        st.permanent.take().is_some()
    };
    if had_permanent {
        inner.store.save_permanent(None)?;
        host_log("节点 ID 变了，原来的永久密码已失效，请重新设置");
    }
    host_log(&format!("节点 ID：{}", id.display()));
    Ok(())
}

/// Online by ID, or register when there is none yet or the relay lost it. An ID the node derived
/// itself (direct-only so far) is asked for at registration; when another node holds it on this
/// relay, the relay assigns a new one.
async fn come_online(inner: &Inner) -> Result<(Ws, NodeId), RelayError> {
    let (has_id, derived) = {
        let st = inner.lock();
        let derived = NodeId::from_public_key(&st.identity.public_key());
        (st.node_id.is_some(), st.node_id == Some(derived))
    };
    let res = if has_id { authenticate(inner, false, true).await } else { authenticate(inner, true, true).await };
    let res = match res {
        Err(RelayError::UnknownId) => authenticate(inner, true, true).await,
        other => other,
    };
    let (ws, id) = match res {
        Err(RelayError::AuthFailed(why)) if derived => {
            host_log(&format!("中继不接受本机生成的节点 ID（{why}），改由中继分配"));
            authenticate(inner, true, false).await?
        }
        other => other?,
    };
    adopt_id(inner, id).map_err(RelayError::Config)?;
    Ok((ws, id))
}

/// Registers (or comes online) once and disconnects; returns the node ID (`init`).
pub(super) async fn register_once(inner: &Inner) -> Result<NodeId, RelayError> {
    let (mut ws, id) = come_online(inner).await?;
    let _ = ws.close(None).await;
    Ok(id)
}

/// Serves the room until the socket ends.
async fn serve_room(inner: &Arc<Inner>, ws: Ws) -> RelayError {
    let (mut sink, mut stream) = ws.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = async move {
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;
        loop {
            tokio::select! {
                frame = out_rx.recv() => {
                    let Some(frame) = frame else { return RelayError::Transient("中继连接已关闭".into()) };
                    if let Err(e) = sink.send(Message::Binary(frame.into())).await {
                        return RelayError::Transient(e.to_string());
                    }
                }
                _ = ping.tick() => {
                    if let Err(e) = sink.send(Message::Ping(Vec::new().into())).await {
                        return RelayError::Transient(e.to_string());
                    }
                }
            }
        }
    };
    let mut clients: HashMap<u32, mpsc::UnboundedSender<Vec<u8>>> = HashMap::new();
    let reader = async {
        loop {
            let next = match tokio::time::timeout(READ_TIMEOUT, stream.next()).await {
                Err(_) => return RelayError::Transient("中继没有响应".into()),
                Ok(None) => return RelayError::Transient("中继关闭了连接".into()),
                Ok(Some(Err(e))) => return RelayError::Transient(e.to_string()),
                Ok(Some(Ok(m))) => m,
            };
            let data = match next {
                Message::Binary(b) => b,
                Message::Close(f) => {
                    let (code, reason) = f.map(|f| (u16::from(f.code), f.reason.to_string())).unwrap_or((1000, String::new()));
                    return close_error(code, &reason);
                }
                _ => continue,
            };
            if data.len() < 5 {
                continue;
            }
            let kind = data[0];
            let client = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
            match kind {
                R_JOIN => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    clients.insert(client, tx);
                    let (link_tx, mut link_rx) = mpsc::unbounded_channel::<Vec<u8>>();
                    let out = out_tx.clone();
                    // Payloads from the link become R_DATA for this client.
                    let fwd = tokio::spawn(async move {
                        while let Some(p) = link_rx.recv().await {
                            if out.send(relay_link::envelope(R_DATA, client, &p)).is_err() {
                                return;
                            }
                        }
                    });
                    let inner = inner.clone();
                    let out = out_tx.clone();
                    tokio::spawn(async move {
                        let end = super::host_link::serve(inner, &format!("relay#{client}"), rx, link_tx).await;
                        let _ = fwd.await;
                        if end.kick {
                            let _ = out.send(relay_link::envelope(R_KICK, client, &[]));
                        }
                    });
                }
                R_LEAVE => {
                    clients.remove(&client);
                }
                R_DATA => {
                    if let Some(tx) = clients.get(&client) {
                        let _ = tx.send(data[5..].to_vec());
                    }
                }
                _ => {}
            }
        }
    };
    let err = tokio::select! {
        e = writer => e,
        e = reader => e,
    };
    // Every link ends with the room: dropping the senders closes their transports, and each
    // link task then cleans up its session.
    drop(clients);
    err
}

/// The relay loop of [`super::host::NodeHost::run`].
pub(super) async fn run(inner: Arc<Inner>) {
    let mut shutdown = inner.shutdown.subscribe();
    let mut reconnect = inner.reconnect.subscribe();
    let mut backoff = BACKOFF_MIN;
    loop {
        if *shutdown.borrow() {
            break;
        }
        reconnect.borrow_and_update();
        // No relay (a LAN-only node): nothing to retry until the settings change.
        if inner.lock().cfg.relay.trim().is_empty() {
            inner.lock().relay = RelayState::Idle;
            tokio::select! {
                _ = shutdown.wait_for(|s| *s) => break,
                _ = reconnect.changed() => continue,
            }
        }
        inner.lock().relay = RelayState::Connecting;
        let started = tokio::time::Instant::now();
        let attempt = async {
            let (ws, id) = come_online(&inner).await?;
            inner.lock().relay = RelayState::Online;
            host_log(&format!("已上线，节点 ID {}", id.display()));
            Err::<(), _>(serve_room(&inner, ws).await)
        };
        let res = tokio::select! {
            r = attempt => r,
            _ = shutdown.wait_for(|s| *s) => break,
            _ = reconnect.changed() => {
                host_log("中继设置或身份已更改，重新连接");
                backoff = BACKOFF_MIN;
                continue;
            }
        };
        let err = res.err().unwrap_or_else(|| RelayError::Transient("中继连接已关闭".into()));
        if started.elapsed() >= STABLE {
            backoff = BACKOFF_MIN;
        }
        let wait = match &err {
            RelayError::Replaced | RelayError::AuthFailed(_) | RelayError::Token | RelayError::Config(_) => {
                BACKOFF_CONFLICT
            }
            _ => backoff,
        };
        host_log(&format!("中继连接断开：{err}；{} 秒后重试", wait.as_secs()));
        inner.lock().relay = RelayState::Offline { error: err.to_string() };
        backoff = (backoff * 2).min(BACKOFF_MAX);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shutdown.wait_for(|s| *s) => break,
            _ = reconnect.changed() => backoff = BACKOFF_MIN,
        }
    }
    inner.lock().relay = RelayState::Idle;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_codes() {
        assert_eq!(close_error(4000, "replaced by another host"), RelayError::Replaced);
        assert_eq!(close_error(4001, "id taken"), RelayError::AuthFailed("id taken".into()));
        assert!(matches!(close_error(4002, ""), RelayError::Transient(_)));
        assert!(matches!(close_error(1006, ""), RelayError::Transient(_)));
    }

    #[test]
    fn urls() {
        assert_eq!(ws_url("https://r.example/"), Ok("wss://r.example/ws".into()));
        assert!(matches!(ws_url(""), Err(RelayError::Config(_))));
        assert!(matches!(ws_url("r.example"), Err(RelayError::Config(_))));
    }
}
