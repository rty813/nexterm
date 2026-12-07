//! The node's LAN listener (`node.toml` `[direct]`, wire format in [`super::direct`]): every TCP
//! connection that opens with the magic gets the PROBE and is then served exactly like a relay
//! client ([`super::host_link::serve`]): same handshake, lockouts, confirmation and policy.
//!
//! Without the relay there is no join limit in front of the node, so connections are limited
//! here: [`PER_IP_PER_MINUTE`] new connections per source address, [`MAX_CONNECTIONS`] at once.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::direct::{self, Probe, MAGIC};
use super::host::{host_log, DirectState, Inner};

/// New connections per source address and minute (the relay allows 30 joins).
pub const PER_IP_PER_MINUTE: usize = 30;
/// Direct connections at once, authenticated or not.
pub const MAX_CONNECTIONS: usize = 64;
/// The controller must send the magic within this time.
const MAGIC_TIMEOUT: Duration = Duration::from_secs(10);
/// Wait before binding again after the port could not be opened.
const RETRY_BIND: Duration = Duration::from_secs(10);

/// Sliding one-minute window of connection attempts per source address.
#[derive(Default)]
pub(super) struct RateLimit {
    seen: HashMap<IpAddr, VecDeque<Instant>>,
}

impl RateLimit {
    /// Records an attempt; `false` when the address is over the limit.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let window = Duration::from_secs(60);
        self.seen.retain(|_, q| {
            while q.front().is_some_and(|t| now.duration_since(*t) >= window) {
                q.pop_front();
            }
            !q.is_empty()
        });
        let q = self.seen.entry(ip).or_default();
        if q.len() >= PER_IP_PER_MINUTE {
            return false;
        }
        q.push_back(now);
        true
    }
}

/// What to type on another computer for a listener bound to `addr`.
fn reach_for(addr: SocketAddr) -> Vec<String> {
    let port = addr.port();
    if !addr.ip().is_unspecified() {
        return vec![direct::format_address(&addr.ip().to_string(), port)];
    }
    let mut out = Vec::new();
    if let Some(ip) = direct::primary_lan_ip() {
        out.push(direct::format_address(&ip.to_string(), port));
    }
    let name = crate::relay_link::computer_name();
    if !name.trim().is_empty() {
        out.push(direct::format_address(name.trim(), port));
    }
    out
}

/// The listener loop of [`super::host::NodeHost::run`]: (re)binds whenever `[direct]` changes.
pub(super) async fn run(inner: Arc<Inner>) {
    let mut shutdown = inner.shutdown.subscribe();
    let mut changed = inner.direct_changed.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        changed.borrow_and_update();
        let cfg = inner.lock().cfg.direct.clone();
        let attempt = async {
            if !cfg.enabled {
                inner.lock().direct = DirectState::Disabled;
                return std::future::pending::<()>().await;
            }
            let addr = match cfg.listen_addr() {
                Ok(a) => a,
                Err(error) => {
                    inner.lock().direct = DirectState::Error { error };
                    return std::future::pending::<()>().await;
                }
            };
            if let Err(e) = inner.ensure_id() {
                host_log(&format!("保存节点 ID 失败：{e}"));
            }
            let listener = match TcpListener::bind(addr).await {
                Ok(l) => l,
                Err(e) => {
                    let error = format!("无法监听 {addr}：{e}");
                    host_log(&format!("直连：{error}；{} 秒后重试", RETRY_BIND.as_secs()));
                    inner.lock().direct = DirectState::Error { error };
                    tokio::time::sleep(RETRY_BIND).await;
                    return;
                }
            };
            let bound = listener.local_addr().unwrap_or(addr);
            host_log(&format!("局域网直连已开启，监听 {bound}"));
            inner.lock().direct = DirectState::Listening { addr: bound.to_string(), reach: reach_for(bound) };
            accept_loop(&inner, listener).await;
        };
        tokio::select! {
            _ = attempt => {}
            _ = changed.changed() => {}
            _ = shutdown.wait_for(|s| *s) => break,
        }
    }
    inner.lock().direct = DirectState::Disabled;
}

async fn accept_loop(inner: &Arc<Inner>, listener: TcpListener) {
    let active = Arc::new(AtomicUsize::new(0));
    let mut limit = RateLimit::default();
    loop {
        let (stream, peer) = match listener.accept().await {
            Ok(v) => v,
            Err(e) => {
                // Out of handles and the like: do not spin.
                host_log(&format!("直连：接受连接失败：{e}"));
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        if !limit.allow(peer.ip(), Instant::now()) {
            host_log(&format!("直连：{} 连接过于频繁，已拒绝", peer.ip()));
            continue;
        }
        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            host_log(&format!("直连：连接数已达上限（{MAX_CONNECTIONS}），拒绝 {peer}"));
            continue;
        }
        active.fetch_add(1, Ordering::SeqCst);
        let inner = inner.clone();
        let active = active.clone();
        tokio::spawn(async move {
            serve_conn(inner, stream, peer).await;
            active.fetch_sub(1, Ordering::SeqCst);
        });
    }
}

/// One controller: magic, PROBE, then the same link as a relay client.
pub(super) async fn serve_conn(inner: Arc<Inner>, mut stream: TcpStream, peer: SocketAddr) {
    let _ = stream.set_nodelay(true);
    let mut magic = [0u8; MAGIC.len()];
    match tokio::time::timeout(MAGIC_TIMEOUT, stream.read_exact(&mut magic)).await {
        Ok(Ok(_)) if &magic == MAGIC => {}
        // Port scanners, browsers, old clients: drop without a word.
        _ => return,
    }
    let node_id = match inner.ensure_id() {
        Ok(id) => id,
        Err(e) => {
            host_log(&format!("直连：节点没有 ID：{e}"));
            return;
        }
    };
    let probe = Probe { node_id, identity_pub: inner.lock().identity.public_key() };

    let (read, write) = stream.into_split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (in_tx, in_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let _ = out_tx.send(probe.encode());
    let writer = tokio::spawn(async move {
        let mut w = BufWriter::new(write);
        while let Some(frame) = out_rx.recv().await {
            if direct::write_frame(&mut w, &frame).await.is_err() {
                return;
            }
            while let Ok(more) = out_rx.try_recv() {
                if direct::write_frame(&mut w, &more).await.is_err() {
                    return;
                }
            }
            if w.flush().await.is_err() {
                return;
            }
        }
        let _ = w.shutdown().await;
    });
    let reader = tokio::spawn(async move {
        let mut read = read;
        // Ends (dropping `in_tx`) when the controller closes or sends garbage.
        while let Ok(Some(frame)) = direct::read_frame(&mut read).await {
            if in_tx.send(frame).is_err() {
                return;
            }
        }
    });
    let label = format!("direct:{peer}");
    let _end = super::host_link::serve(inner, &label, in_rx, out_tx).await;
    reader.abort();
    // Every sender is gone now: the writer drains what is queued (CLOSE, AUTH_REJECT) and ends.
    if tokio::time::timeout(Duration::from_secs(2), writer).await.is_err() {
        host_log(&format!("{label} 发送超时"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_per_address() {
        let mut l = RateLimit::default();
        let t0 = Instant::now();
        let a: IpAddr = "192.168.1.2".parse().unwrap();
        let b: IpAddr = "192.168.1.3".parse().unwrap();
        for _ in 0..PER_IP_PER_MINUTE {
            assert!(l.allow(a, t0));
        }
        assert!(!l.allow(a, t0 + Duration::from_secs(59)));
        assert!(l.allow(b, t0 + Duration::from_secs(59)));
        assert!(l.allow(a, t0 + Duration::from_secs(60)));
    }

    #[test]
    fn reach_of_specific_address() {
        let a: SocketAddr = "192.168.1.9:7590".parse().unwrap();
        assert_eq!(reach_for(a), vec!["192.168.1.9:7590".to_string()]);
        let v6: SocketAddr = "[fe80::1]:7590".parse().unwrap();
        assert_eq!(reach_for(v6), vec!["[fe80::1]:7590".to_string()]);
    }
}
