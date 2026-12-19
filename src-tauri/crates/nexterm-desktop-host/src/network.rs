//! Count actual RDP bytes after framing, TLS and compression. The encoder's
//! target is a hint, so pace the whole connection when a user supplies a cap.
use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicU32, AtomicU64, Ordering},
        Arc,
    },
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf},
    time::{Instant, Sleep},
};

pub(crate) struct Meter {
    pub bytes: AtomicU64,
    pub max_kbps: AtomicU32,
}

impl Meter {
    pub fn new(max_kbps: u32) -> Self {
        Self {
            bytes: AtomicU64::new(0),
            max_kbps: AtomicU32::new(max_kbps),
        }
    }
}

pub(crate) struct Paced {
    stream: DuplexStream,
    meter: Arc<Meter>,
    next: Instant,
    timer: Option<Pin<Box<Sleep>>>,
}

impl Paced {
    pub fn new(stream: DuplexStream, meter: Arc<Meter>) -> Self {
        Self {
            stream,
            meter,
            next: Instant::now(),
            timer: None,
        }
    }
}

impl AsyncRead for Paced {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Paced {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let kbps = u64::from(self.meter.max_kbps.load(Ordering::Relaxed));
        let now = Instant::now();
        let data = if kbps != 0 {
            let next = self.next;
            if next > now {
                let timer = self
                    .timer
                    .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(next)));
                timer.as_mut().reset(next);
                std::task::ready!(timer.as_mut().poll(cx));
            }
            // Bound bursts and allow the transport to coalesce small PDUs.
            let size = (kbps * 125 / 40).clamp(128, 16 * 1024) as usize;
            &data[..size.min(data.len())]
        } else {
            data
        };
        let n = std::task::ready!(Pin::new(&mut self.stream).poll_write(cx, data))?;
        self.meter.bytes.fetch_add(n as u64, Ordering::Relaxed);
        if let Some(ns) = (n as u64 * 8_000_000).checked_div(kbps) {
            // Recover at most one timer quantum. Don't bank idle time and
            // release an unbounded burst after a static desktop.
            let floor = now.checked_sub(Duration::from_millis(10)).unwrap_or(now);
            self.next = self.next.max(floor) + Duration::from_nanos(ns);
        } else {
            self.next = now;
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn actual_bytes_are_paced_and_pacing_never_blocks_incoming_input() {
        let (io, mut client) = tokio::io::duplex(16384);
        let meter = Arc::new(Meter::new(256));
        let mut stream = Paced::new(io, meter.clone());
        let start = Instant::now();
        stream.write_all(&[1; 800]).await.unwrap();
        client.write_all(&[21]).await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 21);
        stream.write_all(&[2; 7200]).await.unwrap();
        // 8,000 bytes at 32,000 bytes/s, allowing one final chunk on credit.
        assert!(start.elapsed() >= Duration::from_millis(210));
        assert_eq!(meter.bytes.load(Ordering::Relaxed), 8000);
        meter.max_kbps.store(0, Ordering::Relaxed);
        stream.write_all(&[3; 4096]).await.unwrap();
        assert_eq!(meter.bytes.load(Ordering::Relaxed), 12096);
    }
}
