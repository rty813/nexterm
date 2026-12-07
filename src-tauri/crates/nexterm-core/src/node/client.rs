//! Controller side of a node link (design 4.4 / 7): over the relay (`WS
//! /ws?role=client&node=<id>`) or directly on the LAN ([`NodeClient::dial_direct`], wire format
//! in [`super::direct`]). Either way it runs the password or trusted-device handshake of
//! [`super::auth`] in the clear, then carries `remote_crypto::Session` sealed `proto` frames
//! between the transport and a [`Mux::controller`].
//!
//! The transport is only a byte pipe: [`handshake`] works over a pair of channels
//! ([`RelayEvent`] in, payloads out), so tests run it against an in-process node.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::auth::{self, AuthError, DevController, PwController, RejectReason, SystemRng};
use super::devices::{DeviceId, DeviceKey};
use super::direct::{self as frame, Probe};
use super::id::{NodeId, PUBLIC_KEY_LEN};
use super::mux::{ControlEvent, ControlEvents, FrameRx, FrameTx, Mux, MuxConfig};
use super::proto::Hello;
use crate::remote_crypto::Session;

/// How the controller proves itself to the node.
#[derive(Clone)]
pub enum Auth {
    /// One-time (6 characters) or permanent (8 or more) password, as the user typed it.
    Password(String),
    /// A device the node trusted earlier (`device.trust`).
    Device { id: DeviceId, key: DeviceKey },
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Auth::Password(_) => f.write_str("Auth::Password(..)"),
            Auth::Device { .. } => f.write_str("Auth::Device(..)"),
        }
    }
}

/// Called when the node says the connection waits for its owner's confirmation (AUTH_PENDING),
/// with the seconds left; the UI shows "等待对方确认…".
#[derive(Clone)]
pub struct OnWaiting(pub Arc<dyn Fn(u32) + Send + Sync>);

impl fmt::Debug for OnWaiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OnWaiting")
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// The mux settings; `lost_message` is replaced with "节点 <id> 连接中断".
    pub mux: MuxConfig,
    /// The whole handshake (relay join excluded) up to HELLO; the node kicks after 10 s. While
    /// the node sends AUTH_PENDING the wait for HELLO is extended to what it announces.
    pub handshake_timeout: Duration,
    /// Connecting the WebSocket to the relay.
    pub connect_timeout: Duration,
    pub on_waiting: Option<OnWaiting>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            mux: MuxConfig::default(),
            handshake_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(15),
            on_waiting: None,
        }
    }
}

/// What the relay side of the link delivers to the controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayEvent {
    /// `{"t":"host-up"}`: the node (re)connected to the relay.
    HostUp,
    /// `{"t":"host-down"}`: the node is not connected to the relay.
    HostDown,
    /// A binary payload from the node.
    Data(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientError {
    /// The relay could not be reached or refused us; the message is for the user.
    Relay(String),
    /// A direct (LAN) connection failed; the message is for the user.
    Direct(String),
    /// The node is not connected to the relay (its 3-3-4 display ID).
    Offline(String),
    /// The handshake failed (wrong password, unknown device, identity changed, ...).
    Auth(AuthError),
    /// The node did not finish the handshake in time.
    Timeout,
    /// The link broke or the node sent something unexpected.
    Link(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Relay(m) | ClientError::Direct(m) | ClientError::Link(m) => f.write_str(m),
            ClientError::Offline(id) => write!(f, "节点 {id} 不在线"),
            ClientError::Auth(e) => f.write_str(&auth_message(e)),
            ClientError::Timeout => f.write_str("节点握手超时"),
        }
    }
}

impl std::error::Error for ClientError {}

/// A user-facing message for a failed handshake, with the wait time when the node gave one.
pub fn auth_message(e: &AuthError) -> String {
    match e {
        AuthError::Rejected { reason, retry_after_secs } if *reason != RejectReason::Locked && *retry_after_secs > 0 => {
            format!("{}，请 {} 秒后再试", reason.message(), retry_after_secs)
        }
        other => other.to_string(),
    }
}

/// The relay's answer to the WebSocket upgrade as a message for the user.
pub fn http_error_message(status: u16) -> String {
    match status {
        404 => "节点 ID 不存在".into(),
        429 => "连接过于频繁，请稍后再试".into(),
        401 | 403 => "中继拒绝了连接".into(),
        s => format!("中继返回 HTTP {s}"),
    }
}

/// A text frame from the relay (`{"t":"host-up"}` / `{"t":"host-down"}`); others are ignored.
pub fn parse_relay_text(text: &str) -> Option<RelayEvent> {
    let v: Value = serde_json::from_str(text).ok()?;
    match v.get("t")?.as_str()? {
        "host-up" => Some(RelayEvent::HostUp),
        "host-down" => Some(RelayEvent::HostDown),
        _ => None,
    }
}

/// `wss://relay/ws?role=client&node=<id>` for a relay base address.
pub fn client_url(relay_url: &str, node_id: &NodeId) -> Result<String, ClientError> {
    let (ws, _) = crate::relay_link::relay_urls(relay_url).ok_or_else(|| ClientError::Relay("中继地址无效".into()))?;
    Ok(format!("{ws}?role=client&node={}", node_id.as_str()))
}

/// The mux error for a node: "节点 123 456 7890 连接中断".
pub fn lost_message(node_id: &NodeId) -> String {
    format!("节点 {} 连接中断", node_id.display())
}

/// A live link to a node.
pub struct Connected {
    pub mux: Mux,
    /// Control events after HELLO (TRUST, ...). Ends when the link dies.
    pub events: ControlEvents,
    pub hello: Hello,
    /// The node's identity key, proven in the handshake; pin it.
    pub identity_pub: [u8; PUBLIC_KEY_LEN],
}

pub struct NodeClient;

impl NodeClient {
    /// Join the node's room on the relay and authenticate. `pinned` is the identity saved
    /// from an earlier connection (required for [`Auth::Device`]). `_host_token` is unused:
    /// clients need no token on the relay.
    pub async fn connect(
        relay_url: &str,
        _host_token: &str,
        node_id: &NodeId,
        auth: Auth,
        pinned: Option<[u8; PUBLIC_KEY_LEN]>,
        cfg: ClientConfig,
    ) -> Result<Connected, ClientError> {
        let url = client_url(relay_url, node_id)?;
        let ws = match tokio::time::timeout(cfg.connect_timeout, tokio_tungstenite::connect_async(url.as_str())).await {
            Ok(Ok((ws, _))) => ws,
            Ok(Err(e)) => return Err(ClientError::Relay(describe_ws_error(&e))),
            Err(_) => return Err(ClientError::Relay("连接中继超时".into())),
        };
        let (out_tx, out_rx) = mpsc::channel(256);
        let (ev_tx, ev_rx) = mpsc::channel(256);
        tokio::spawn(ws_bridge(ws, out_rx, ev_tx));
        handshake(out_tx, ev_rx, node_id, auth, pinned, cfg).await
    }

    /// Opens a direct (LAN) connection to `address` (`host[:port]`) and reads the node's PROBE,
    /// without authenticating. Finish with [`DirectLink::login`].
    pub async fn dial_direct(address: &str, timeout: Duration) -> Result<DirectLink, ClientError> {
        let (host, port) = frame::parse_address(address).map_err(ClientError::Direct)?;
        let target = frame::format_address(&host, port);
        let step = async {
            let mut tcp = TcpStream::connect((host.as_str(), port))
                .await
                .map_err(|e| ClientError::Direct(describe_dial_error(&target, &e)))?;
            let _ = tcp.set_nodelay(true);
            tcp.write_all(frame::MAGIC).await.map_err(|e| ClientError::Direct(format!("连接 {target} 失败：{e}")))?;
            let probe = match frame::read_frame(&mut tcp).await {
                Ok(Some(p)) => Probe::decode(&p).map_err(|e| ClientError::Direct(format!("{target}：{e}")))?,
                Ok(None) | Err(_) => return Err(ClientError::Direct(format!("{target} 不是 Nexterm 节点，或节点没有开启局域网直连"))),
            };
            Ok(DirectLink { tcp, probe, target: target.clone() })
        };
        tokio::time::timeout(timeout, step)
            .await
            .unwrap_or_else(|_| Err(ClientError::Direct(format!("连接 {target} 超时"))))
    }

    /// [`NodeClient::dial_direct`] and [`DirectLink::login`] in one step.
    pub async fn connect_direct(
        address: &str,
        auth: Auth,
        pinned: Option<[u8; PUBLIC_KEY_LEN]>,
        cfg: ClientConfig,
    ) -> Result<(Probe, Connected), ClientError> {
        let link = Self::dial_direct(address, cfg.connect_timeout).await?;
        let probe = link.probe;
        Ok((probe, link.login(auth, pinned, cfg).await?))
    }
}

/// A direct connection to a node that announced itself and waits for the handshake.
pub struct DirectLink {
    tcp: TcpStream,
    /// What the node said about itself (unauthenticated; the handshake proves it).
    pub probe: Probe,
    target: String,
}

impl DirectLink {
    /// `host:port` as dialed.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Authenticates over the connection with the ID the node announced. With `pinned`, a node
    /// that announced a different identity is refused before the handshake (a device login would
    /// fail its signature check anyway; a password login must not even start).
    pub async fn login(self, auth: Auth, pinned: Option<[u8; PUBLIC_KEY_LEN]>, cfg: ClientConfig) -> Result<Connected, ClientError> {
        if pinned.is_some_and(|p| p != self.probe.identity_pub) {
            return Err(ClientError::Auth(AuthError::IdentityChanged { got: self.probe.identity_pub }));
        }
        let (out_tx, out_rx) = mpsc::channel(256);
        let (ev_tx, ev_rx) = mpsc::channel(256);
        tokio::spawn(tcp_bridge(self.tcp, out_rx, ev_tx));
        handshake(out_tx, ev_rx, &self.probe.node_id, auth, pinned, cfg).await
    }
}

fn describe_dial_error(target: &str, e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::ConnectionRefused => format!("{target} 拒绝了连接（节点没有开启局域网直连，或端口不对）"),
        ErrorKind::TimedOut => format!("连接 {target} 超时"),
        _ => format!("无法连接 {target}：{e}"),
    }
}

/// Moves payloads between a direct TCP connection and the channels until either side ends.
async fn tcp_bridge(tcp: TcpStream, mut out_rx: mpsc::Receiver<Vec<u8>>, ev_tx: mpsc::Sender<RelayEvent>) {
    let (mut read, write) = tcp.into_split();
    let writer = async move {
        let mut w = tokio::io::BufWriter::new(write);
        while let Some(f) = out_rx.recv().await {
            if frame::write_frame(&mut w, &f).await.is_err() {
                return;
            }
            while let Ok(more) = out_rx.try_recv() {
                if frame::write_frame(&mut w, &more).await.is_err() {
                    return;
                }
            }
            if w.flush().await.is_err() {
                return;
            }
        }
        let _ = w.shutdown().await;
    };
    let reader = async move {
        while let Ok(Some(f)) = frame::read_frame(&mut read).await {
            if ev_tx.send(RelayEvent::Data(f)).await.is_err() {
                return;
            }
        }
    };
    // Either direction ending ends the link (the mux notices the closed channels).
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
}

fn describe_ws_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error;
    match e {
        Error::Http(resp) => http_error_message(resp.status().as_u16()),
        other => format!("无法连接到中继：{other}"),
    }
}

/// Moves payloads between the WebSocket and the channels until either side ends.
async fn ws_bridge(ws: crate::relay_link::Ws, mut out_rx: mpsc::Receiver<Vec<u8>>, ev_tx: mpsc::Sender<RelayEvent>) {
    let (mut sink, mut stream) = ws.split();
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    ping.tick().await;
    loop {
        tokio::select! {
            out = out_rx.recv() => match out {
                Some(frame) => {
                    if sink.send(Message::Binary(frame.into())).await.is_err() {
                        return;
                    }
                }
                None => {
                    let _ = sink.close().await;
                    return;
                }
            },
            _ = ping.tick() => {
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    return;
                }
            }
            // The relay pings every 25 s; silence means the link is dead.
            msg = tokio::time::timeout(Duration::from_secs(70), stream.next()) => {
                let ev = match msg {
                    Ok(Some(Ok(Message::Binary(b)))) => Some(RelayEvent::Data(b.to_vec())),
                    Ok(Some(Ok(Message::Text(t)))) => parse_relay_text(t.as_str()),
                    Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) | Err(_) => return,
                    Ok(Some(Ok(_))) => None,
                };
                if let Some(ev) = ev {
                    if ev_tx.send(ev).await.is_err() {
                        let _ = sink.close().await;
                        return;
                    }
                }
            }
        }
    }
}

/// The next handshake payload, or the reason there is none.
async fn next_payload(rx: &mut mpsc::Receiver<RelayEvent>, node_id: &NodeId) -> Result<Vec<u8>, ClientError> {
    loop {
        match rx.recv().await {
            Some(RelayEvent::Data(d)) => return Ok(d),
            Some(RelayEvent::HostDown) => return Err(ClientError::Offline(node_id.display())),
            Some(RelayEvent::HostUp) => {}
            None => return Err(ClientError::Link("与节点的连接已断开".into())),
        }
    }
}

/// Authenticate over an already joined relay channel, then start the mux and wait for
/// the node's HELLO. `tx` carries payloads to the node, `rx` what the relay delivers.
pub async fn handshake(
    tx: mpsc::Sender<Vec<u8>>,
    mut rx: mpsc::Receiver<RelayEvent>,
    node_id: &NodeId,
    auth: Auth,
    pinned: Option<[u8; PUBLIC_KEY_LEN]>,
    cfg: ClientConfig,
) -> Result<Connected, ClientError> {
    // PBKDF2 for the password takes a while; it is not part of the node's 10 s.
    let pw = match &auth {
        Auth::Password(p) => {
            let (p, id) = (p.clone(), *node_id);
            let started = tokio::task::spawn_blocking(move || PwController::start(&p, &id, pinned, &mut SystemRng))
                .await
                .map_err(|e| ClientError::Link(e.to_string()))?;
            Some(started.map_err(ClientError::Link)?)
        }
        Auth::Device { .. } => None,
    };
    let deadline = tokio::time::Instant::now() + cfg.handshake_timeout;
    let link_gone = || ClientError::Link("与节点的连接已断开".into());
    let auth_step = async {
        match (auth, pw) {
            (Auth::Password(_), Some((ctl, hello))) => {
                tx.send(hello).await.map_err(|_| link_gone())?;
                let reply = next_payload(&mut rx, node_id).await?;
                let out = ctl.on_reply(&reply).map_err(ClientError::Auth)?;
                tx.send(out.done).await.map_err(|_| link_gone())?;
                Ok((out.session, out.identity_pub))
            }
            (Auth::Device { id, key }, _) => {
                let pinned = pinned.ok_or_else(|| ClientError::Link("缺少节点身份，请用密码重新连接".into()))?;
                let (ctl, hello) = DevController::start(&id, &key, &pinned, &mut SystemRng);
                tx.send(hello).await.map_err(|_| link_gone())?;
                let accept = next_payload(&mut rx, node_id).await?;
                Ok((ctl.on_accept(&accept).map_err(ClientError::Auth)?, pinned))
            }
            (Auth::Password(_), None) => unreachable!("password handshake started above"),
        }
    };
    let (session, identity_pub) =
        tokio::time::timeout_at(deadline, auth_step).await.unwrap_or(Err(ClientError::Timeout))?;

    let (mux_out_tx, mux_out_rx) = mpsc::channel::<Vec<u8>>(64);
    let (mux_in_tx, mux_in_rx) = mpsc::channel::<Vec<u8>>(64);
    let mux_cfg = MuxConfig { lost_message: lost_message(node_id), ..cfg.mux.clone() };
    let (mux, mut events) = Mux::controller(mux_out_tx as FrameTx, mux_in_rx as FrameRx, mux_cfg);
    let (note_tx, mut note_rx) = mpsc::unbounded_channel::<Note>();
    tokio::spawn(pump(session, tx, rx, mux.clone(), mux_out_rx, mux_in_tx, node_id.display(), note_tx));
    // The node may still refuse after PW_DONE: its AUTH_REJECT arrives in the clear and the
    // pump closes the mux with that reason. While its owner decides, AUTH_PENDING extends the wait.
    let mut deadline = deadline;
    let mut told = false;
    let result = loop {
        tokio::select! {
            ev = events.recv() => match ev {
                Some(ControlEvent::Hello(h)) => break Ok(h),
                Some(_) => {}
                None => {
                    // The pump sends the refusal before closing the mux; prefer its plain reason.
                    let mut rejected = None;
                    while let Ok(n) = note_rx.try_recv() {
                        if let Note::Rejected(e) = n {
                            rejected = Some(e);
                        }
                    }
                    break Err(match rejected {
                        Some(e) => ClientError::Auth(e),
                        None => ClientError::Link(mux.error().unwrap_or_else(|| lost_message(node_id))),
                    });
                }
            },
            Some(note) = note_rx.recv() => match note {
                Note::Rejected(e) => break Err(ClientError::Auth(e)),
                Note::Pending(left) => {
                    deadline = deadline.max(tokio::time::Instant::now() + Duration::from_secs(u64::from(left) + PENDING_GRACE));
                    if !told {
                        told = true;
                        if let Some(cb) = &cfg.on_waiting {
                            (cb.0)(left);
                        }
                    }
                }
            },
            _ = tokio::time::sleep_until(deadline) => break Err(ClientError::Timeout),
        }
    };
    match result {
        Ok(hello) => Ok(Connected { mux, events, hello, identity_pub }),
        Err(e) => {
            mux.close(if e == ClientError::Timeout { "握手超时" } else { "握手失败" });
            Err(e)
        }
    }
}

/// Extra seconds over what AUTH_PENDING announces before the controller gives up itself.
const PENDING_GRACE: u64 = 10;

/// What the pump tells [`handshake`] while it waits for HELLO.
enum Note {
    /// AUTH_PENDING: the node's owner decides, with the seconds left.
    Pending(u32),
    /// AUTH_REJECT after the handshake (declined, not confirmed in time).
    Rejected(AuthError),
}

#[allow(clippy::too_many_arguments)]
async fn pump(
    mut session: Session,
    tx: mpsc::Sender<Vec<u8>>,
    mut rx: mpsc::Receiver<RelayEvent>,
    mux: Mux,
    mut mux_out_rx: mpsc::Receiver<Vec<u8>>,
    mux_in_tx: mpsc::Sender<Vec<u8>>,
    display_id: String,
    notes: mpsc::UnboundedSender<Note>,
) {
    loop {
        tokio::select! {
            out = mux_out_rx.recv() => match out {
                Some(plain) => {
                    if tx.send(session.seal(&plain)).await.is_err() {
                        mux.close("与节点的连接已断开");
                        return;
                    }
                }
                None => return,
            },
            ev = rx.recv() => match ev {
                Some(RelayEvent::Data(frame)) => match session.open(&frame) {
                    Some(plain) => {
                        if mux_in_tx.send(plain).await.is_err() {
                            return;
                        }
                    }
                    None => {
                        if let Some(left) = auth::parse_pending(&frame) {
                            mux.touch();
                            let _ = notes.send(Note::Pending(left));
                            continue;
                        }
                        let rejected = auth::parse_reject(&frame);
                        let why = rejected.as_ref().map(auth_message).unwrap_or_else(|| "数据校验失败".into());
                        if let Some(e) = rejected {
                            let _ = notes.send(Note::Rejected(e));
                        }
                        mux.close(&why);
                        return;
                    }
                },
                Some(RelayEvent::HostDown) => {
                    mux.close(&format!("节点 {display_id} 不在线"));
                    return;
                }
                Some(RelayEvent::HostUp) => {}
                None => {
                    mux.close("与节点的连接已断开");
                    return;
                }
            },
            _ = mux.closed() => return,
        }
    }
}

/// Ask the node to trust this computer (only after a password login). Returns the device
/// ID and key to store for later [`Auth::Device`] logins.
pub async fn request_trust(mux: &Mux, name: &str, os: &str) -> Result<(DeviceId, DeviceKey), String> {
    let data = mux.rpc("device.trust", json!({ "name": name, "os": os })).await.map_err(|e| e.to_string())?;
    parse_trust(&data)
}

fn parse_trust(data: &Value) -> Result<(DeviceId, DeviceKey), String> {
    fn field<const N: usize>(data: &Value, key: &str) -> Option<[u8; N]> {
        let s = data.get(key)?.as_str()?;
        URL_SAFE_NO_PAD.decode(s.trim_end_matches('=')).ok()?.try_into().ok()
    }
    let id = field(data, "deviceId").ok_or("节点返回的设备信息无效")?;
    let key = field(data, "deviceKey").ok_or("节点返回的设备信息无效")?;
    Ok((id, key))
}

/// This computer's OS name for `device.trust`.
pub fn os_name() -> &'static str {
    std::env::consts::OS
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
