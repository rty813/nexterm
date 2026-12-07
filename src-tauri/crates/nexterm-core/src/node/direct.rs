//! Direct links to a node on the LAN, without the relay. The node listens on TCP
//! (`node.toml` `[direct]`), the controller dials `host[:port]`.
//!
//! The relay only ever carried opaque payloads, so a direct link carries the very same ones
//! (the `auth` handshake, then sealed `proto` frames); only the framing and the opening differ:
//!
//! ```text
//! C → N  MAGIC                       8 bytes, raw: "NXNODE\0\x01"
//! N → C  [len u32 BE][PROBE]         PROBE = [version 1][node ID, 10 ASCII digits][identity key 32]
//! then both ways [len u32 BE][payload], payload as on the relay (auth frames, sealed frames)
//! ```
//!
//! PROBE is plain text and unauthenticated: the controller only learns which ID to run the
//! handshake with. A wrong ID fails the password handshake (the verifier is salted with it), a
//! wrong key fails the node's signature, so nothing in it has to be trusted.

use std::io;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::id::{NodeId, PUBLIC_KEY_LEN};

/// Port the node listens on unless `[direct] port` says otherwise.
pub const DEFAULT_PORT: u16 = 7590;
/// What a controller sends first; anything else is dropped without an answer.
pub const MAGIC: &[u8; 8] = b"NXNODE\x00\x01";
pub const PROBE_VERSION: u8 = 1;
pub const PROBE_LEN: usize = 1 + 10 + PUBLIC_KEY_LEN;
/// Largest payload either side accepts (a sealed 64 KB mux frame is far below it).
pub const MAX_FRAME: usize = 1024 * 1024;

/// What the node tells a controller before the handshake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub node_id: NodeId,
    pub identity_pub: [u8; PUBLIC_KEY_LEN],
}

impl Probe {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(PROBE_LEN);
        out.push(PROBE_VERSION);
        out.extend_from_slice(self.node_id.as_str().as_bytes());
        out.extend_from_slice(&self.identity_pub);
        out
    }

    pub fn decode(b: &[u8]) -> Result<Probe, String> {
        if b.first() != Some(&PROBE_VERSION) || b.len() != PROBE_LEN {
            return Err("对方不是 Nexterm 节点，或版本不兼容".into());
        }
        let id = std::str::from_utf8(&b[1..11]).map_err(|_| "节点 ID 格式无效".to_string())?;
        let node_id = NodeId::parse(id)?;
        Ok(Probe { node_id, identity_pub: b[11..].try_into().expect("32 bytes") })
    }
}

/// Reads one `[len][payload]` frame; `Ok(None)` when the peer closed between frames.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len).await {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("帧过大（{len} 字节）")));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(Some(buf))
}

/// Writes one `[len][payload]` frame (not flushed).
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "帧过大"));
    }
    w.write_all(&(payload.len() as u32).to_be_bytes()).await?;
    w.write_all(payload).await
}

/// `host`, `host:port`, `[v6]`, `[v6]:port` or a bare IPv6 address; the port defaults to
/// [`DEFAULT_PORT`].
pub fn parse_address(input: &str) -> Result<(String, u16), String> {
    let s = input.trim();
    let bad = || format!("地址无效：{s}（例如 192.168.1.20 或 my-pc:{DEFAULT_PORT}）");
    if s.is_empty() || s.contains(|c: char| c.is_whitespace() || c == '/' || c == '@') {
        return Err(bad());
    }
    let (host, port) = if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or_else(bad)?;
        match after {
            "" => (host, None),
            p => (host, Some(p.strip_prefix(':').ok_or_else(bad)?)),
        }
    } else {
        match s.matches(':').count() {
            0 => (s, None),
            1 => {
                let (h, p) = s.split_once(':').expect("one colon");
                (h, Some(p))
            }
            // A bare IPv6 address.
            _ => (s, None),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    let port = match port {
        None => DEFAULT_PORT,
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 => n,
            _ => return Err(bad()),
        },
    };
    Ok((host.to_string(), port))
}

/// `host:port`, with brackets around IPv6 addresses.
pub fn format_address(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// The address other machines on the LAN most likely reach this one at (the source address of
/// the default route; nothing is sent). `None` without a network.
pub fn primary_lan_ip() -> Option<std::net::IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:9").ok()?;
    let ip = sock.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_round_trip() {
        let p = Probe { node_id: NodeId::parse("1234567890").unwrap(), identity_pub: [9; 32] };
        let b = p.encode();
        assert_eq!(b.len(), PROBE_LEN);
        assert_eq!(&b[..11], b"\x011234567890");
        assert_eq!(Probe::decode(&b).unwrap(), p);
        assert!(Probe::decode(&b[..20]).is_err());
        let mut v2 = b.clone();
        v2[0] = 2;
        assert!(Probe::decode(&v2).is_err());
        let mut bad = b;
        bad[1] = b'0';
        assert!(Probe::decode(&bad).is_err());
    }

    #[test]
    fn addresses() {
        let p = DEFAULT_PORT;
        assert_eq!(parse_address("192.168.1.20"), Ok(("192.168.1.20".into(), p)));
        assert_eq!(parse_address(" my-pc:7000 "), Ok(("my-pc".into(), 7000)));
        assert_eq!(parse_address("fe80::1"), Ok(("fe80::1".into(), p)));
        assert_eq!(parse_address("[fe80::1]"), Ok(("fe80::1".into(), p)));
        assert_eq!(parse_address("[::1]:22"), Ok(("::1".into(), 22)));
        for bad in ["", "host:", "host:0", "host:99999", "[::1", "[::1]x", ":22", "a b", "http://x", "u@h"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
        assert_eq!(format_address("::1", 22), "[::1]:22");
        assert_eq!(format_address("pc", 22), "pc:22");
    }

    #[tokio::test]
    async fn frames() {
        let (mut a, mut b) = tokio::io::duplex(64);
        let w = tokio::spawn(async move {
            write_frame(&mut a, b"hello").await.unwrap();
            write_frame(&mut a, b"").await.unwrap();
            a.flush().await.unwrap();
        });
        assert_eq!(read_frame(&mut b).await.unwrap().as_deref(), Some(&b"hello"[..]));
        assert_eq!(read_frame(&mut b).await.unwrap().as_deref(), Some(&b""[..]));
        w.await.unwrap();
        assert_eq!(read_frame(&mut b).await.unwrap(), None);

        let (mut a, mut b) = tokio::io::duplex(64);
        a.write_all(&(MAX_FRAME as u32 + 1).to_be_bytes()).await.unwrap();
        assert!(read_frame(&mut b).await.is_err());
    }
}
