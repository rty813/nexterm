//! One multiplexed link between a controller and a node over the relay (design doc
//! 6.2 / 7).
//!
//! The link runs over an abstract frame transport: a pair of tokio channels carrying
//! already-decrypted frames (`proto.rs` format). The caller seals / opens them with
//! `remote_crypto::Session` and moves them over the relay; tests connect two ends with
//! [`memory_link`].
//!
//! - Stream ids are allocated by the controller: odd and increasing from 1 (0 is the
//!   control channel, even ids are reserved).
//! - Flow control: every stream starts with a [`MuxConfig::window`] (256 KB) send
//!   window. The receiver returns CREDIT once the reader has consumed
//!   [`MuxConfig::credit_threshold`] (64 KB) or has drained its buffer. Across the link
//!   at most [`MuxConfig::link_inflight_cap`] (4 MB) of sent-but-uncredited bytes are
//!   allowed, which keeps our backlog at the relay well below its 8 MB client limit.
//! - Scheduling: small control frames (OPEN*, CREDIT, RPC, PING, ...) go first. A
//!   desktop link favors short interactive messages between fair round-robin turns.
//!   Per-stream frames (DATA, CTRL, EOF, CLOSE) keep their order.
//! - When the link dies every stream, pending OPEN and RPC fails with
//!   [`MuxConfig::lost_message`].

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::sync::{mpsc, oneshot, watch, Notify};

use super::proto::{
    self, Ctrl, Hello, Kind, OpenErr, OpenOk, OpenRequest, RpcRequest, RpcResponse, Trust,
    CONTROL_STREAM, MAX_DATA,
};
use super::stream::{CtrlSender, NodeStream};
use crate::net::BoxedStream;

/// Sending half of a frame transport (plaintext frames).
pub type FrameTx = mpsc::Sender<Vec<u8>>;
/// Receiving half of a frame transport. `None` from `recv` means the link is gone.
pub type FrameRx = mpsc::Receiver<Vec<u8>>;

/// Two connected in-memory transports, for tests and in-process links.
pub fn memory_link(capacity: usize) -> ((FrameTx, FrameRx), (FrameTx, FrameRx)) {
    let (a_tx, b_rx) = mpsc::channel(capacity);
    let (b_tx, a_rx) = mpsc::channel(capacity);
    ((a_tx, a_rx), (b_tx, b_rx))
}

#[derive(Debug, Clone)]
pub struct MuxConfig {
    /// Initial per-stream send window.
    pub window: u32,
    /// The receiver returns CREDIT after this many consumed bytes (or when drained).
    pub credit_threshold: u32,
    /// Sent-but-uncredited bytes allowed across all streams.
    pub link_inflight_cap: usize,
    /// Largest DATA payload we send (at most [`MAX_DATA`]).
    pub max_frame: usize,
    /// How long [`Mux::open`] waits for OPEN_OK / OPEN_ERR.
    pub open_timeout: Duration,
    /// Default timeout of [`Mux::rpc`].
    pub rpc_timeout: Duration,
    /// `(interval, timeout)`: send a PING every `interval`; fail the link when nothing
    /// was received for `timeout`.
    pub keepalive: Option<(Duration, Duration)>,
    /// First part of the error every stream gets when the link dies, e.g.
    /// "节点 123 456 7890 连接中断".
    pub lost_message: String,
}

impl Default for MuxConfig {
    fn default() -> Self {
        MuxConfig {
            window: 256 * 1024,
            credit_threshold: 64 * 1024,
            link_inflight_cap: 4 * 1024 * 1024,
            max_frame: MAX_DATA,
            open_timeout: Duration::from_secs(60),
            rpc_timeout: Duration::from_secs(15),
            keepalive: Some((Duration::from_secs(15), Duration::from_secs(30))),
            lost_message: "节点连接中断".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Controller,
    Node,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxError {
    /// The link died; the full message for the user.
    LinkLost(String),
    /// The node refused or failed the OPEN.
    Open(OpenErr),
    /// What timed out ("打开流", "RPC", "PING").
    Timeout(&'static str),
    /// RPC_RES with `ok: false`.
    Rpc(String),
    StreamClosed,
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MuxError::LinkLost(m) => write!(f, "{}", m),
            MuxError::Open(e) => write!(f, "{}", e),
            MuxError::Timeout(what) => write!(f, "{}超时", what),
            MuxError::Rpc(e) => write!(f, "{}", e),
            MuxError::StreamClosed => write!(f, "流已关闭"),
        }
    }
}

impl std::error::Error for MuxError {}

impl From<MuxError> for io::Error {
    fn from(e: MuxError) -> io::Error {
        let kind = match e {
            MuxError::LinkLost(_) => io::ErrorKind::ConnectionAborted,
            MuxError::Open(_) => io::ErrorKind::ConnectionRefused,
            MuxError::Timeout(_) => io::ErrorKind::TimedOut,
            MuxError::Rpc(_) => io::ErrorKind::Other,
            MuxError::StreamClosed => io::ErrorKind::BrokenPipe,
        };
        io::Error::new(kind, e.to_string())
    }
}

/// Control-channel messages the mux does not handle itself; delivered to the owner.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlEvent {
    Hello(Hello),
    Trust(Trust),
}

/// Receives [`ControlEvent`]s; ends when the link dies.
pub type ControlEvents = mpsc::UnboundedReceiver<ControlEvent>;

/// What an [`OpenHandler`] gets besides the request: the stream id and its CTRL channel.
pub struct OpenContext {
    pub stream: u32,
    /// CTRL messages from the controller (resize).
    pub ctrl_rx: mpsc::UnboundedReceiver<Ctrl>,
    /// Sends CTRL to the controller. Messages sent before the stream is open are queued.
    pub ctrl: CtrlSender,
}

/// A successful open on the node: the local byte stream the logical stream is bridged to.
pub struct Opened {
    pub stream: BoxedStream,
    /// Sent back in OPEN_OK.
    pub info: Value,
    /// Resolves after the local stream reached EOF; `Some(code)` is sent as
    /// `CTRL exit` before the EOF (pty processes).
    pub exit: Option<BoxFuture<'static, Option<i32>>>,
}

/// Node side: opens what an OPEN asks for (policy checks belong here too).
pub trait OpenHandler: Send + Sync + 'static {
    fn open(&self, req: OpenRequest, ctx: OpenContext) -> BoxFuture<'static, Result<Opened, OpenErr>>;
}

/// Answers RPC requests (`node.info`, `serial.list`, ...). The error string is shown to
/// the user.
pub trait RpcHandler: Send + Sync + 'static {
    fn call(&self, op: String, args: Value) -> BoxFuture<'static, Result<Value, String>>;
}

/// Counters, mainly for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MuxStats {
    pub streams: usize,
    /// Sent-but-uncredited bytes across the link now.
    pub link_inflight: usize,
    /// Highest `link_inflight` seen.
    pub peak_link_inflight: usize,
    /// Highest per-stream in-flight count seen on any stream.
    pub peak_stream_inflight: u32,
}

// ---- shared state ----

enum Phase {
    /// Controller: OPEN sent, waiting for OPEN_OK / OPEN_ERR.
    Opening(Option<oneshot::Sender<Result<OpenOk, OpenErr>>>),
    /// Node: OPEN handed to the handler. `cancelled` after the controller gave up.
    Pending { cancelled: bool },
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Traffic {
    Interactive,
    Normal,
    Desktop,
    File,
}

impl Traffic {
    fn for_request(req: &OpenRequest) -> Self {
        match req {
            OpenRequest::Desktop { .. } => Self::Desktop,
            OpenRequest::Pty { .. } | OpenRequest::Serial { .. } => Self::Interactive,
            OpenRequest::Files { .. } => Self::File,
            _ => Self::Normal,
        }
    }
}

struct StreamState {
    traffic: Traffic,
    /// State rather than history. Keep one pending pointer notice per
    /// desktop, independent of buffered video, never before OPEN_OK.
    pointer: Option<Vec<u8>>,
    // A soft limit inside (and independent of) the negotiated CREDIT window.
    // Transmission of a whole IDR need not occupy all available TCP buffers.
    desktop_budget: u32,
    phase: Phase,
    /// A [`NodeStream`] for this id exists.
    handle_live: bool,
    /// The [`NodeStream`] was dropped; incoming data is discarded.
    handle_dropped: bool,
    send_window: u32,
    /// In-flight bytes were returned to the link (stream closed).
    released: bool,
    outbox: VecDeque<(Kind, Vec<u8>)>,
    in_rr: bool,
    eof_sent: bool,
    close_queued: bool,
    write_waker: Option<Waker>,
    recv: VecDeque<Vec<u8>>,
    recv_off: usize,
    recv_buffered: usize,
    /// Bytes the peer may still send before more CREDIT.
    recv_allowed: u32,
    /// Consumed but not yet credited.
    unacked: u32,
    eof_received: bool,
    peer_closed: Option<String>,
    read_waker: Option<Waker>,
    ctrl_tx: mpsc::UnboundedSender<Ctrl>,
}

impl StreamState {
    fn new(phase: Phase, window: u32, ctrl_tx: mpsc::UnboundedSender<Ctrl>, request: &OpenRequest) -> Self {
        StreamState {
            traffic: Traffic::for_request(request),
            pointer: None,
            // Until the first frame is acknowledged we don't know the route.
            // A large IDR must not delay the first RPC by several seconds on
            // a 256 kbps uplink. Two chunks overlap delivery and credit.
            desktop_budget: 16 * 1024,
            phase,
            handle_live: false,
            handle_dropped: false,
            send_window: window,
            released: false,
            outbox: VecDeque::new(),
            in_rr: false,
            eof_sent: false,
            close_queued: false,
            write_waker: None,
            recv: VecDeque::new(),
            recv_off: 0,
            recv_buffered: 0,
            recv_allowed: window,
            unacked: 0,
            eof_received: false,
            peer_closed: None,
            read_waker: None,
            ctrl_tx,
        }
    }

    fn wake_all(&mut self) {
        if let Some(w) = self.read_waker.take() {
            w.wake();
        }
        if let Some(w) = self.write_waker.take() {
            w.wake();
        }
    }
}

struct Inner {
    window: u32,
    fast_turn: bool,
    desktop_id: Option<u32>,
    streams: HashMap<u32, StreamState>,
    rr: VecDeque<u32>,
    prio: VecDeque<Vec<u8>>,
    link_inflight: usize,
    peak_link_inflight: usize,
    peak_stream_inflight: u32,
    link_waiters: Vec<Waker>,
    next_id: u32,
    last_peer_id: u32,
    dead: Option<String>,
    rpc_pending: HashMap<u64, oneshot::Sender<RpcResponse>>,
    next_rid: u64,
    pings: HashMap<u64, (Instant, Option<oneshot::Sender<Duration>>)>,
    last_rtt: Option<Duration>,
    last_rx: Instant,
    events: Option<mpsc::UnboundedSender<ControlEvent>>,
}

impl Inner {
    fn queue_out(&mut self, id: u32, kind: Kind, frame: Vec<u8>) {
        let Some(st) = self.streams.get_mut(&id) else { return };
        st.outbox.push_back((kind, frame));
        if matches!(st.phase, Phase::Open) && !st.in_rr {
            st.in_rr = true;
            self.rr.push_back(id);
        }
    }

    fn wake_link_waiters(&mut self) {
        for w in self.link_waiters.drain(..) {
            w.wake();
        }
    }

    /// Return a closed stream's in-flight bytes to the link.
    fn release(&mut self, id: u32) {
        let window = self.window;
        let Some(st) = self.streams.get_mut(&id) else { return };
        if st.released {
            return;
        }
        st.released = true;
        st.pointer = None;
        st.outbox.clear();
        let outstanding = (window - st.send_window) as usize;
        self.link_inflight -= outstanding;
        if outstanding > 0 {
            self.wake_link_waiters();
        }
    }

    fn remove(&mut self, id: u32) {
        self.release(id);
        if self.desktop_id == Some(id) {
            self.desktop_id = None;
            for other in self.streams.values_mut() {
                if let Some(w) = other.write_waker.take() {
                    w.wake();
                }
            }
        }
        if let Some(mut st) = self.streams.remove(&id) {
            st.wake_all();
        }
    }

    /// Alternate a preferred small interaction with an ordinary fair turn.
    /// Never change order inside an encrypted RDP (or any other) stream.
    fn next_frame(&mut self) -> Option<Vec<u8>> {
        if let Some(f) = self.prio.pop_front() {
            return Some(f);
        }
        if let Some(frame) = self.desktop_id.and_then(|id| self.streams.get_mut(&id)).and_then(|st| st.pointer.take()) {
            return Some(frame);
        }
        if self.desktop_id.is_some() && self.rr.len() > 1 {
            if self.fast_turn {
                let fast = self.rr.iter().position(|id| self.streams.get(id).is_some_and(|s| {
                    s.outbox.front().is_some_and(|(kind, bytes)| {
                        *kind != Kind::Data || (s.traffic != Traffic::File && bytes.len() <= 1500)
                            || s.traffic == Traffic::Interactive
                    })
                }));
                if let Some(i) = fast {
                    if let Some(id) = self.rr.remove(i) {
                        self.rr.push_front(id);
                    }
                }
            }
            self.fast_turn = !self.fast_turn;
        }
        while let Some(id) = self.rr.pop_front() {
            let Some(st) = self.streams.get_mut(&id) else { continue };
            let Some((kind, frame)) = st.outbox.pop_front() else {
                st.in_rr = false;
                continue;
            };
            if st.outbox.is_empty() {
                st.in_rr = false;
            } else {
                self.rr.push_back(id);
            }
            if kind == Kind::Close {
                // CLOSE is always the last frame of a stream.
                self.remove(id);
            }
            return Some(frame);
        }
        None
    }
}

pub(super) struct Shared {
    cfg: MuxConfig,
    role: Role,
    open_handler: Option<Arc<dyn OpenHandler>>,
    rpc_handler: Option<Arc<dyn RpcHandler>>,
    inner: Mutex<Inner>,
    out: Notify,
    dead_tx: watch::Sender<Option<String>>,
}

fn io_err(kind: io::ErrorKind, msg: &str) -> io::Error {
    io::Error::new(kind, msg.to_string())
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lost(&self) -> MuxError {
        MuxError::LinkLost(self.lock().dead.clone().unwrap_or_else(|| self.cfg.lost_message.clone()))
    }

    fn push_prio(&self, frame: Vec<u8>) -> Result<(), MuxError> {
        {
            let mut g = self.lock();
            if let Some(d) = &g.dead {
                return Err(MuxError::LinkLost(d.clone()));
            }
            g.prio.push_back(frame);
        }
        self.out.notify_one();
        Ok(())
    }

    /// Kill the link: every stream, pending OPEN, RPC and PING fails.
    pub(super) fn fail(&self, reason: &str) {
        let msg = format!("{}（{}）", self.cfg.lost_message, reason);
        {
            let mut g = self.lock();
            if g.dead.is_some() {
                return;
            }
            g.dead = Some(msg.clone());
            // Pending opens resolve through their dropped reply senders.
            g.streams.retain(|_, st| matches!(st.phase, Phase::Open));
            for st in g.streams.values_mut() {
                st.outbox.clear();
                st.wake_all();
            }
            g.rr.clear();
            g.prio.clear();
            g.rpc_pending.clear();
            g.pings.clear();
            g.events = None;
            g.wake_link_waiters();
        }
        self.dead_tx.send_replace(Some(msg));
        self.out.notify_one();
    }

    // ---- NodeStream operations ----

    pub(super) fn mark_handle(&self, id: u32) {
        if let Some(st) = self.lock().streams.get_mut(&id) {
            st.handle_live = true;
        }
    }

    pub(super) fn poll_read(&self, id: u32, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let threshold = self.cfg.credit_threshold;
        let mut g = self.lock();
        let inner = &mut *g;
        let Some(st) = inner.streams.get_mut(&id) else {
            return match &inner.dead {
                Some(d) => Poll::Ready(Err(io_err(io::ErrorKind::ConnectionAborted, d))),
                None => Poll::Ready(Ok(())),
            };
        };
        // After an abrupt close, buffered desktop input and screen data no
        // longer belong to an active share. Other streams can drain as usual.
        if st.traffic == Traffic::Desktop {
            if let Some(msg) = st.peer_closed.as_ref().or(inner.dead.as_ref()) {
                return Poll::Ready(Err(io_err(io::ErrorKind::ConnectionAborted, msg)));
            }
        }
        if st.recv_buffered > 0 {
            let mut n = 0;
            while buf.remaining() > 0 {
                let Some(front) = st.recv.front() else { break };
                let avail = &front[st.recv_off..];
                let k = avail.len().min(buf.remaining());
                buf.put_slice(&avail[..k]);
                st.recv_off += k;
                n += k;
                if st.recv_off == front.len() {
                    st.recv.pop_front();
                    st.recv_off = 0;
                }
            }
            st.recv_buffered -= n;
            st.unacked += n as u32;
            let can_credit = st.peer_closed.is_none() && inner.dead.is_none();
            let threshold = if st.traffic == Traffic::Desktop { threshold.min(4 * 1024) } else { threshold };
            if can_credit && (st.unacked >= threshold || (st.recv_buffered == 0 && st.unacked > 0)) {
                let c = st.unacked;
                st.unacked = 0;
                st.recv_allowed += c;
                inner.prio.push_back(proto::encode(Kind::Credit, id, &proto::encode_credit(c)));
                drop(g);
                self.out.notify_one();
            }
            return Poll::Ready(Ok(()));
        }
        if st.eof_received {
            return Poll::Ready(Ok(()));
        }
        if let Some(m) = &st.peer_closed {
            return Poll::Ready(Err(io_err(io::ErrorKind::ConnectionReset, m)));
        }
        if let Some(d) = &inner.dead {
            return Poll::Ready(Err(io_err(io::ErrorKind::ConnectionAborted, d)));
        }
        st.read_waker = Some(cx.waker().clone());
        Poll::Pending
    }

    pub(super) fn poll_write(&self, id: u32, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let mut g = self.lock();
        let inner = &mut *g;
        if let Some(d) = &inner.dead {
            return Poll::Ready(Err(io_err(io::ErrorKind::ConnectionAborted, d)));
        }
        let Some(st) = inner.streams.get_mut(&id) else {
            return Poll::Ready(Err(io_err(io::ErrorKind::NotConnected, "流已关闭")));
        };
        if let Some(m) = &st.peer_closed {
            return Poll::Ready(Err(io_err(io::ErrorKind::BrokenPipe, m)));
        }
        if st.eof_sent || st.close_queued {
            return Poll::Ready(Err(io_err(io::ErrorKind::BrokenPipe, "流已关闭写入")));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let link_room = self.cfg.link_inflight_cap.saturating_sub(inner.link_inflight);
        let (chunk, soft_window) = match st.traffic {
            Traffic::Desktop => (8192.min(st.desktop_budget as usize / 2), st.desktop_budget),
            Traffic::File if inner.desktop_id.is_some() => (8192, 64 * 1024),
            _ => (self.cfg.max_frame, self.cfg.window),
        };
        let room = soft_window.min(self.cfg.window).saturating_sub(self.cfg.window - st.send_window);
        let n = buf.len().min(self.cfg.max_frame).min(chunk).min(room as usize).min(link_room);
        if n == 0 {
            if room == 0 {
                st.write_waker = Some(cx.waker().clone());
            } else {
                inner.link_waiters.push(cx.waker().clone());
            }
            return Poll::Pending;
        }
        st.send_window -= n as u32;
        let stream_inflight = self.cfg.window - st.send_window;
        inner.peak_stream_inflight = inner.peak_stream_inflight.max(stream_inflight);
        inner.link_inflight += n;
        inner.peak_link_inflight = inner.peak_link_inflight.max(inner.link_inflight);
        inner.queue_out(id, Kind::Data, proto::encode(Kind::Data, id, &buf[..n]));
        drop(g);
        self.out.notify_one();
        Poll::Ready(Ok(n))
    }

    pub(super) fn shutdown(&self, id: u32) -> io::Result<()> {
        let mut g = self.lock();
        if let Some(d) = &g.dead {
            return Err(io_err(io::ErrorKind::ConnectionAborted, d));
        }
        let Some(st) = g.streams.get_mut(&id) else { return Ok(()) };
        if st.peer_closed.is_some() || st.eof_sent || st.close_queued {
            return Ok(());
        }
        st.eof_sent = true;
        g.queue_out(id, Kind::Eof, proto::encode(Kind::Eof, id, &[]));
        drop(g);
        self.out.notify_one();
        Ok(())
    }

    /// The NodeStream was dropped: CLOSE after whatever is still queued.
    pub(super) fn drop_stream(&self, id: u32) {
        let mut g = self.lock();
        if g.dead.is_some() {
            g.streams.remove(&id);
            return;
        }
        let Some(st) = g.streams.get_mut(&id) else { return };
        st.handle_live = false;
        st.handle_dropped = true;
        st.recv.clear();
        st.recv_buffered = 0;
        if st.peer_closed.is_some() {
            g.remove(id);
            return;
        }
        if st.close_queued {
            return;
        }
        st.close_queued = true;
        g.queue_out(id, Kind::Close, proto::encode(Kind::Close, id, &[]));
        drop(g);
        self.out.notify_one();
    }

    /// Close immediately with a message, discarding queued data.
    pub(super) fn abort(&self, id: u32, message: &str) {
        let mut g = self.lock();
        if g.dead.is_some() {
            return;
        }
        let Some(st) = g.streams.get(&id) else { return };
        let notify_peer = st.peer_closed.is_none();
        g.remove(id);
        if notify_peer {
            g.prio.push_back(proto::encode(Kind::Close, id, &proto::encode_close(Some(message))));
        }
        drop(g);
        self.out.notify_one();
    }

    pub(super) fn closed(&self, id: u32) -> bool {
        let g = self.lock();
        g.dead.is_some() || g.streams.get(&id).is_none_or(|s| s.peer_closed.is_some() || s.close_queued)
    }

    pub(super) fn send_ctrl(&self, id: u32, ctrl: &Ctrl) -> Result<(), MuxError> {
        let mut g = self.lock();
        if let Some(d) = &g.dead {
            return Err(MuxError::LinkLost(d.clone()));
        }
        let Some(st) = g.streams.get_mut(&id) else { return Err(MuxError::StreamClosed) };
        if st.peer_closed.is_some() || st.close_queued {
            return Err(MuxError::StreamClosed);
        }
        if matches!(ctrl, Ctrl::DesktopPointer { .. }) && st.traffic == Traffic::Desktop {
            st.pointer = Some(proto::encode_json(Kind::Ctrl, id, ctrl));
            drop(g);
            self.out.notify_one();
            return Ok(());
        }
        if let Ctrl::DesktopStats { stats } = ctrl {
            if stats.target_kbps > 0 && st.traffic == Traffic::Desktop {
                // About one bandwidth-delay product plus a small scheduling margin.
                // A congested sample must not grow the queue without a bound.
                let horizon = stats.rtt_ms.clamp(48, 180) + 60;
                let ceiling = if stats.rtt_ms == 0 { 16 * 1024 } else { 192 * 1024 };
                st.desktop_budget = (stats.target_kbps.saturating_mul(horizon) / 8).clamp(8 * 1024, ceiling);
                if let Some(w) = st.write_waker.take() { w.wake(); }
            }
        }
        g.queue_out(id, Kind::Ctrl, proto::encode_json(Kind::Ctrl, id, ctrl));
        drop(g);
        self.out.notify_one();
        Ok(())
    }

    // ---- incoming frames ----

    fn on_frame(self: &Arc<Self>, raw: Vec<u8>) -> Result<(), String> {
        let frame = proto::decode(raw).map_err(|e| e.to_string())?;
        let id = frame.stream;
        let payload = frame.payload;
        let mut g = self.lock();
        if g.dead.is_some() {
            return Ok(());
        }
        g.last_rx = Instant::now();
        match frame.kind {
            Kind::Hello | Kind::Trust => {
                let ev = match frame.kind {
                    Kind::Hello => ControlEvent::Hello(proto::parse_json(frame.kind, &payload).map_err(|e| e.to_string())?),
                    _ => ControlEvent::Trust(proto::parse_json(frame.kind, &payload).map_err(|e| e.to_string())?),
                };
                if let Some(tx) = &g.events {
                    let _ = tx.send(ev);
                }
            }
            Kind::Rpc => {
                let req: RpcRequest = proto::parse_json(Kind::Rpc, &payload).map_err(|e| e.to_string())?;
                drop(g);
                let shared = self.clone();
                let handler = self.rpc_handler.clone();
                tokio::spawn(async move {
                    let res = match handler {
                        Some(h) => h.call(req.op, req.args).await,
                        None => Err(format!("不支持的操作：{}", req.op)),
                    };
                    let resp = RpcResponse::from_result(req.rid, res);
                    let _ = shared.push_prio(proto::encode_json(Kind::RpcRes, CONTROL_STREAM, &resp));
                });
                return Ok(());
            }
            Kind::RpcRes => {
                let res: RpcResponse = proto::parse_json(Kind::RpcRes, &payload).map_err(|e| e.to_string())?;
                if let Some(tx) = g.rpc_pending.remove(&res.rid) {
                    let _ = tx.send(res);
                }
            }
            Kind::Ping => {
                g.prio.push_back(proto::encode(Kind::Pong, CONTROL_STREAM, &payload));
            }
            Kind::Pong => {
                let v = proto::decode_u64(Kind::Pong, &payload).map_err(|e| e.to_string())?;
                if let Some((sent, waiter)) = g.pings.remove(&v) {
                    let rtt = sent.elapsed();
                    g.last_rtt = Some(rtt);
                    if let Some(w) = waiter {
                        let _ = w.send(rtt);
                    }
                }
            }
            Kind::Open => {
                drop(g);
                return self.on_open(id, &payload);
            }
            Kind::OpenOk | Kind::OpenErr => {
                if self.role != Role::Controller {
                    return Err(format!("节点收到了 {:?}", frame.kind));
                }
                let result = if frame.kind == Kind::OpenOk {
                    Ok(proto::parse_json::<OpenOk>(Kind::OpenOk, &payload).map_err(|e| e.to_string())?)
                } else {
                    Err(proto::parse_json::<OpenErr>(Kind::OpenErr, &payload).map_err(|e| e.to_string())?)
                };
                match g.streams.get_mut(&id) {
                    None => {
                        // The open was given up; tell the node to drop the stream.
                        if result.is_ok() {
                            g.prio.push_back(proto::encode(Kind::Close, id, &[]));
                        }
                    }
                    Some(st) => {
                        let Phase::Opening(reply) = &mut st.phase else {
                            return Err(format!("流 {} 重复的打开应答", id));
                        };
                        let reply = reply.take();
                        let ok = result.is_ok();
                        if ok {
                            st.phase = Phase::Open;
                            if st.traffic == Traffic::Desktop {
                                g.desktop_id = Some(id);
                            }
                        } else {
                            g.streams.remove(&id);
                        }
                        let delivered = reply.map(|r| r.send(result).is_ok()).unwrap_or(false);
                        if ok && !delivered {
                            g.remove(id);
                            g.prio.push_back(proto::encode(Kind::Close, id, &[]));
                        }
                    }
                }
            }
            Kind::Ctrl => {
                let c: Ctrl = proto::parse_json(Kind::Ctrl, &payload).map_err(|e| e.to_string())?;
                if let Some(st) = g.streams.get(&id) {
                    let _ = st.ctrl_tx.send(c);
                }
            }
            Kind::Data => {
                let Some(st) = g.streams.get_mut(&id) else { return Ok(()) };
                if !matches!(st.phase, Phase::Open) {
                    return Err(format!("流 {} 尚未打开就收到数据", id));
                }
                let n = payload.len() as u32;
                if n > st.recv_allowed {
                    return Err(format!("流 {} 超出流控窗口", id));
                }
                st.recv_allowed -= n;
                if !st.handle_dropped && st.peer_closed.is_none() {
                    st.recv_buffered += payload.len();
                    st.recv.push_back(payload);
                    if let Some(w) = st.read_waker.take() {
                        w.wake();
                    }
                }
            }
            Kind::Credit => {
                let c = proto::decode_credit(&payload).map_err(|e| e.to_string())?;
                let window = g.window;
                let inner = &mut *g;
                let Some(st) = inner.streams.get_mut(&id) else { return Ok(()) };
                if st.released {
                    return Ok(());
                }
                if st.send_window as u64 + c as u64 > window as u64 {
                    return Err(format!("流 {} 的 CREDIT 超出窗口", id));
                }
                st.send_window += c;
                if let Some(w) = st.write_waker.take() {
                    w.wake();
                }
                inner.link_inflight -= c as usize;
                inner.wake_link_waiters();
            }
            Kind::Eof => {
                if let Some(st) = g.streams.get_mut(&id) {
                    st.eof_received = true;
                    if let Some(w) = st.read_waker.take() {
                        w.wake();
                    }
                }
            }
            Kind::Close => {
                let msg = proto::decode_close(&payload).map_err(|e| e.to_string())?;
                let Some(st) = g.streams.get_mut(&id) else { return Ok(()) };
                let msg = msg.unwrap_or_else(|| "流已被对端关闭".to_string());
                match &mut st.phase {
                    Phase::Pending { cancelled } => {
                        *cancelled = true;
                        st.peer_closed = Some(msg);
                    }
                    Phase::Opening(reply) => {
                        if let Some(r) = reply.take() {
                            let _ = r.send(Err(OpenErr::new(OpenErr::PROTOCOL, msg)));
                        }
                        g.remove(id);
                    }
                    Phase::Open => {
                        st.peer_closed = Some(msg);
                        st.wake_all();
                        let gone = st.handle_dropped;
                        g.release(id);
                        if gone {
                            g.remove(id);
                        }
                    }
                }
            }
        }
        drop(g);
        self.out.notify_one();
        Ok(())
    }

    fn on_open(self: &Arc<Self>, id: u32, payload: &[u8]) -> Result<(), String> {
        let reject = |code: &str, msg: String| {
            let _ = self.push_prio(proto::encode_json(Kind::OpenErr, id, &OpenErr::new(code, msg)));
        };
        let handler = match (&self.role, &self.open_handler) {
            (Role::Node, Some(h)) => h.clone(),
            _ => {
                reject(OpenErr::UNSUPPORTED, "此端不接受打开流".into());
                return Ok(());
            }
        };
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        {
            let mut g = self.lock();
            if g.streams.contains_key(&id) {
                return Err(format!("流 {} 重复打开", id));
            }
            if id % 2 == 0 || id <= g.last_peer_id {
                drop(g);
                reject(OpenErr::PROTOCOL, format!("流 ID 无效：{}", id));
                return Ok(());
            }
            g.last_peer_id = id;
            let req = match proto::decode_open(payload) {
                Ok(r) => r,
                Err(e) => {
                    drop(g);
                    reject(OpenErr::BAD_REQUEST, e.to_string());
                    return Ok(());
                }
            };
            let window = g.window;
            g.streams.insert(id, StreamState::new(Phase::Pending { cancelled: false }, window, ctrl_tx, &req));
            drop(g);
            let ctx = OpenContext { stream: id, ctrl_rx, ctrl: CtrlSender::new(self.clone(), id) };
            let shared = self.clone();
            tokio::spawn(async move {
                let res = handler.open(req, ctx).await;
                shared.finish_open(id, res);
            });
        }
        Ok(())
    }

    fn finish_open(self: &Arc<Self>, id: u32, res: Result<Opened, OpenErr>) {
        let mut g = self.lock();
        if g.dead.is_some() {
            return;
        }
        let Some(st) = g.streams.get_mut(&id) else { return };
        let cancelled = matches!(st.phase, Phase::Pending { cancelled: true });
        match res {
            Err(e) => {
                g.remove(id);
                if !cancelled {
                    g.prio.push_back(proto::encode_json(Kind::OpenErr, id, &e));
                }
                drop(g);
                self.out.notify_one();
            }
            Ok(_) if cancelled => {
                g.remove(id);
            }
            Ok(opened) => {
                st.phase = Phase::Open;
                st.handle_live = true;
                let desktop = st.traffic == Traffic::Desktop;
                if !st.outbox.is_empty() && !st.in_rr {
                    st.in_rr = true;
                    g.rr.push_back(id);
                }
                if desktop {
                    g.desktop_id = Some(id);
                }
                g.prio.push_back(proto::encode_json(Kind::OpenOk, id, &OpenOk { info: opened.info.clone() }));
                drop(g);
                self.out.notify_one();
                let ns = NodeStream::new(self.clone(), id, None);
                tokio::spawn(bridge(ns, opened));
            }
        }
    }
}

const BRIDGE_BUF: usize = 64 * 1024;

async fn pump<R, W>(r: &mut R, w: &mut W) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buf = vec![0u8; BRIDGE_BUF];
    loop {
        let n = r.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        w.write_all(&buf[..n]).await?;
        w.flush().await?;
    }
}

/// Node side: copy between the local stream and the logical stream until both
/// directions finished or one failed.
async fn bridge(ns: NodeStream, opened: Opened) {
    let ctrl = ns.ctrl();
    let Opened { stream, exit, .. } = opened;
    let (mut lr, mut lw) = tokio::io::split(stream);
    let (mut nr, mut nw) = tokio::io::split(ns);
    let up = async {
        pump(&mut lr, &mut nw).await?;
        if let Some(exit) = exit {
            if let Some(code) = exit.await {
                let _ = ctrl.send(&Ctrl::Exit { code });
            }
        }
        let _ = nw.shutdown().await;
        Ok::<(), io::Error>(())
    };
    let down = async {
        pump(&mut nr, &mut lw).await?;
        let _ = lw.shutdown().await;
        Ok::<(), io::Error>(())
    };
    tokio::pin!(up, down);
    let (mut up_done, mut down_done) = (false, false);
    while !(up_done && down_done) {
        tokio::select! {
            r = &mut up, if !up_done => {
                up_done = true;
                if let Err(e) = r {
                    ctrl.abort(&e.to_string());
                    break;
                }
            }
            r = &mut down, if !down_done => {
                down_done = true;
                if r.is_err() {
                    // Closed by the controller or the link died.
                    break;
                }
            }
        }
    }
}

async fn read_loop(shared: Arc<Shared>, mut rx: FrameRx) {
    let mut dead_rx = shared.dead_tx.subscribe();
    loop {
        tokio::select! {
            f = rx.recv() => match f {
                Some(f) => {
                    if let Err(e) = shared.on_frame(f) {
                        shared.fail(&format!("协议错误：{}", e));
                        break;
                    }
                }
                None => {
                    shared.fail("连接已断开");
                    break;
                }
            },
            _ = dead_rx.wait_for(|d| d.is_some()) => break,
        }
    }
}

async fn write_loop(shared: Arc<Shared>, tx: FrameTx) {
    loop {
        let next = {
            let mut g = shared.lock();
            if g.dead.is_some() {
                break;
            }
            g.next_frame()
        };
        match next {
            Some(f) => {
                if tx.send(f).await.is_err() {
                    shared.fail("发送失败");
                    break;
                }
            }
            None => shared.out.notified().await,
        }
    }
}

async fn keepalive(shared: Arc<Shared>, interval: Duration, timeout: Duration) {
    let mut tick = tokio::time::interval(interval);
    tick.tick().await;
    let base = Instant::now();
    loop {
        tick.tick().await;
        let stale = {
            let mut g = shared.lock();
            if g.dead.is_some() {
                return;
            }
            if g.last_rx.elapsed() > timeout {
                true
            } else {
                let mut key = base.elapsed().as_micros() as u64;
                while g.pings.contains_key(&key) {
                    key += 1;
                }
                g.pings.insert(key, (Instant::now(), None));
                g.prio.push_back(proto::encode(Kind::Ping, CONTROL_STREAM, &proto::encode_u64(key)));
                false
            }
        };
        if stale {
            shared.fail("心跳超时");
            return;
        }
        shared.out.notify_one();
    }
}

/// Handle to one multiplexed link. Cheap to clone; the link lives until the transport
/// closes or [`Mux::close`] is called.
#[derive(Clone)]
pub struct Mux {
    shared: Arc<Shared>,
}

impl Mux {
    fn start(
        tx: FrameTx,
        rx: FrameRx,
        cfg: MuxConfig,
        role: Role,
        open_handler: Option<Arc<dyn OpenHandler>>,
        rpc_handler: Option<Arc<dyn RpcHandler>>,
    ) -> (Mux, ControlEvents) {
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let keep = cfg.keepalive;
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                window: cfg.window,
                fast_turn: true,
                desktop_id: None,
                streams: HashMap::new(),
                rr: VecDeque::new(),
                prio: VecDeque::new(),
                link_inflight: 0,
                peak_link_inflight: 0,
                peak_stream_inflight: 0,
                link_waiters: Vec::new(),
                next_id: 1,
                last_peer_id: 0,
                dead: None,
                rpc_pending: HashMap::new(),
                next_rid: 1,
                pings: HashMap::new(),
                last_rtt: None,
                last_rx: Instant::now(),
                events: Some(ev_tx),
            }),
            cfg: MuxConfig { max_frame: cfg.max_frame.clamp(1, MAX_DATA), ..cfg },
            role,
            open_handler,
            rpc_handler,
            out: Notify::new(),
            dead_tx: watch::channel(None).0,
        });
        tokio::spawn(read_loop(shared.clone(), rx));
        tokio::spawn(write_loop(shared.clone(), tx));
        if let Some((interval, timeout)) = keep {
            tokio::spawn(keepalive(shared.clone(), interval, timeout));
        }
        (Mux { shared }, ev_rx)
    }

    /// The controller end. Must be called inside a tokio runtime.
    pub fn controller(tx: FrameTx, rx: FrameRx, cfg: MuxConfig) -> (Mux, ControlEvents) {
        Self::start(tx, rx, cfg, Role::Controller, None, None)
    }

    /// The node end: OPENs go to `open`, RPCs to `rpc` (without one, RPCs get an error).
    pub fn node(
        tx: FrameTx,
        rx: FrameRx,
        cfg: MuxConfig,
        open: Arc<dyn OpenHandler>,
        rpc: Option<Arc<dyn RpcHandler>>,
    ) -> (Mux, ControlEvents) {
        Self::start(tx, rx, cfg, Role::Node, Some(open), rpc)
    }

    pub fn role(&self) -> Role {
        self.shared.role
    }

    /// Controller: open a logical stream.
    pub async fn open(&self, req: OpenRequest) -> Result<(NodeStream, OpenOk), MuxError> {
        if self.shared.role != Role::Controller {
            return Err(MuxError::Open(OpenErr::new(OpenErr::UNSUPPORTED, "只有控制端可以打开流")));
        }
        req.validate().map_err(|e| MuxError::Open(OpenErr::new(OpenErr::BAD_REQUEST, e.to_string())))?;
        let (reply_tx, reply_rx) = oneshot::channel();
        let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel();
        let id = {
            let mut g = self.shared.lock();
            if let Some(d) = &g.dead {
                return Err(MuxError::LinkLost(d.clone()));
            }
            let id = g.next_id;
            g.next_id += 2;
            let window = g.window;
            g.streams.insert(id, StreamState::new(Phase::Opening(Some(reply_tx)), window, ctrl_tx, &req));
            g.prio.push_back(proto::encode_json(Kind::Open, id, &req));
            id
        };
        self.shared.out.notify_one();
        let mut guard = OpenGuard { shared: self.shared.clone(), id, armed: true };
        match tokio::time::timeout(self.shared.cfg.open_timeout, reply_rx).await {
            Ok(Ok(Ok(info))) => {
                guard.armed = false;
                self.shared.mark_handle(id);
                Ok((NodeStream::new(self.shared.clone(), id, Some(ctrl_rx)), info))
            }
            Ok(Ok(Err(e))) => {
                guard.armed = false;
                Err(MuxError::Open(e))
            }
            Ok(Err(_)) => Err(self.shared.lost()),
            Err(_) => Err(MuxError::Timeout("打开流")),
        }
    }

    /// RPC with the default timeout.
    pub async fn rpc(&self, op: &str, args: Value) -> Result<Value, MuxError> {
        self.rpc_with_timeout(op, args, self.shared.cfg.rpc_timeout).await
    }

    pub async fn rpc_with_timeout(&self, op: &str, args: Value, timeout: Duration) -> Result<Value, MuxError> {
        let (tx, rx) = oneshot::channel();
        let rid = {
            let mut g = self.shared.lock();
            if let Some(d) = &g.dead {
                return Err(MuxError::LinkLost(d.clone()));
            }
            let rid = g.next_rid;
            g.next_rid += 1;
            g.rpc_pending.insert(rid, tx);
            let req = RpcRequest { rid, op: op.to_string(), args };
            g.prio.push_back(proto::encode_json(Kind::Rpc, CONTROL_STREAM, &req));
            rid
        };
        self.shared.out.notify_one();
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) if res.ok => Ok(res.data.unwrap_or(Value::Null)),
            Ok(Ok(res)) => Err(MuxError::Rpc(res.error.unwrap_or_default())),
            Ok(Err(_)) => Err(self.shared.lost()),
            Err(_) => {
                self.shared.lock().rpc_pending.remove(&rid);
                Err(MuxError::Timeout("RPC"))
            }
        }
    }

    /// Send a PING and wait for its PONG; returns the round-trip time.
    pub async fn ping(&self, timeout: Duration) -> Result<Duration, MuxError> {
        let (tx, rx) = oneshot::channel();
        let key = {
            let mut g = self.shared.lock();
            if let Some(d) = &g.dead {
                return Err(MuxError::LinkLost(d.clone()));
            }
            let mut key = g.next_rid.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            while g.pings.contains_key(&key) {
                key = key.wrapping_add(1);
            }
            g.next_rid += 1;
            g.pings.insert(key, (Instant::now(), Some(tx)));
            g.prio.push_back(proto::encode(Kind::Ping, CONTROL_STREAM, &proto::encode_u64(key)));
            key
        };
        self.shared.out.notify_one();
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(rtt)) => Ok(rtt),
            Ok(Err(_)) => Err(self.shared.lost()),
            Err(_) => {
                self.shared.lock().pings.remove(&key);
                Err(MuxError::Timeout("PING"))
            }
        }
    }

    /// The most recent measured round-trip time (explicit or keepalive pings).
    pub fn last_rtt(&self) -> Option<Duration> {
        self.shared.lock().last_rtt
    }

    /// Send HELLO / TRUST.
    pub fn send_event(&self, ev: &ControlEvent) -> Result<(), MuxError> {
        let frame = match ev {
            ControlEvent::Hello(v) => proto::encode_json(Kind::Hello, CONTROL_STREAM, v),
            ControlEvent::Trust(v) => proto::encode_json(Kind::Trust, CONTROL_STREAM, v),
        };
        self.shared.push_prio(frame)
    }

    /// Tear the link down; every stream fails with `lost_message（reason）`.
    pub fn close(&self, reason: &str) {
        self.shared.fail(reason);
    }

    /// The peer is alive although no frame came through the mux (the node's AUTH_PENDING while
    /// its owner decides): keeps the keepalive from declaring the link dead.
    pub fn touch(&self) {
        self.shared.lock().last_rx = Instant::now();
    }

    /// The link's error once it died.
    pub fn error(&self) -> Option<String> {
        self.shared.lock().dead.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.error().is_some()
    }

    /// Wait until the link dies; returns the error message.
    pub async fn closed(&self) -> String {
        let mut rx = self.shared.dead_tx.subscribe();
        let r = rx.wait_for(|d| d.is_some()).await;
        match r {
            Ok(v) => v.clone().unwrap_or_default(),
            Err(_) => self.shared.cfg.lost_message.clone(),
        }
    }

    pub fn stats(&self) -> MuxStats {
        let g = self.shared.lock();
        MuxStats {
            streams: g.streams.len(),
            link_inflight: g.link_inflight,
            peak_link_inflight: g.peak_link_inflight,
            peak_stream_inflight: g.peak_stream_inflight,
        }
    }
}

/// Cleans up a stream whose `open` future was dropped or timed out.
struct OpenGuard {
    shared: Arc<Shared>,
    id: u32,
    armed: bool,
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut g = self.shared.lock();
        if g.dead.is_some() {
            return;
        }
        let Some(st) = g.streams.get(&self.id) else { return };
        if st.handle_live {
            return;
        }
        g.remove(self.id);
        g.prio.push_back(proto::encode(Kind::Close, self.id, &[]));
        drop(g);
        self.shared.out.notify_one();
    }
}

#[cfg(test)]
#[path = "mux_tests.rs"]
mod tests;
