//! Statistics for ordinary RDP and VNC. Count bytes on the desktop stream
//! (above a Node/SSH tunnel) and updates actually sent to this pane's canvas.
//! A Node desktop already reports its own encoder and transport statistics.
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use nexterm_core::node::desktop::Tuning;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::{lock, BoxedStream, DesktopConfig, ProtocolType, SessionCtx, SyncIo, SyncStream};

pub(super) fn settings(d: &DesktopConfig) -> Tuning {
    Tuning {
        quality: d.quality,
        max_fps: d.max_fps,
        bandwidth_kbps: d.bandwidth_kbps,
    }
}

#[derive(Default, Clone)]
struct Detail {
    codec: String,
    vnc: Vnc,
    tuning: Tuning,
}

#[derive(Default, Clone, Copy)]
struct Vnc {
    refresh_fps: u32,
    jpeg: Option<u8>,
    compression: Option<u8>,
    latency: Option<u32>,
}

#[derive(Default)]
pub(super) struct Metrics {
    received: AtomicU64,
    graphics_reset: AtomicBool,
    dynamic_resize: AtomicBool,
    sent: AtomicU64,
    detail: Mutex<Detail>,
}

impl Metrics {
    pub(super) fn set_dynamic_resize(&self, allowed: bool) {
        self.dynamic_resize.store(allowed, Ordering::Release);
    }

    pub(super) fn dynamic_resize(&self) -> bool {
        self.dynamic_resize.load(Ordering::Acquire)
    }

    // RDPEGFX ResetGraphics may replace the content without changing the
    // dimensions, e.g. two identical displays. A size comparison misses it.
    pub(super) fn reset_graphics(&self) {
        self.graphics_reset.store(true, Ordering::Release);
        self.set_codec("");
    }

    pub(super) fn take_reset(&self) -> bool {
        self.graphics_reset.swap(false, Ordering::AcqRel)
    }

    #[cfg(test)]
    pub(super) fn codec(&self) -> String {
        lock(&self.detail).codec.clone()
    }

    pub(super) fn set_codec(&self, codec: &str) {
        let mut detail = lock(&self.detail);
        if detail.codec != codec {
            detail.codec.clear();
            detail.codec.push_str(codec);
        }
    }

    pub(super) fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub(super) fn set_vnc(
        &self,
        refresh_fps: u32,
        jpeg_quality: Option<u8>,
        compression: Option<u8>,
        latency_ms: Option<u32>,
    ) {
        lock(&self.detail).vnc = Vnc {
            refresh_fps,
            jpeg: jpeg_quality,
            compression,
            latency: latency_ms,
        };
    }

    pub(super) fn set_tuning(&self, tuning: Tuning) {
        lock(&self.detail).tuning = tuning;
    }

    pub(super) fn stream(self: &Arc<Self>, stream: BoxedStream) -> SyncStream {
        self.set_codec("");
        SyncIo::new(Box::new(Counted {
            stream,
            stats: self.clone(),
        }))
    }
}

struct Counted {
    stream: BoxedStream,
    stats: Arc<Metrics>,
}

impl AsyncRead for Counted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let old = buf.filled().len();
        let poll = Pin::new(&mut self.stream).poll_read(cx, buf);
        if poll.is_ready() {
            self.stats
                .received
                .fetch_add((buf.filled().len() - old) as u64, Ordering::Relaxed);
        }
        poll
    }
}

impl AsyncWrite for Counted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.stream).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &result {
            self.stats.sent.fetch_add(*n as u64, Ordering::Relaxed);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[derive(Default)]
struct Totals {
    received: u64,
    sent: u64,
    batches: u32,
}

impl Totals {
    fn rates(&self, last: &Self, elapsed: Duration) -> (u32, u32, u32) {
        let secs = elapsed.as_secs_f64().max(0.001);
        let kbps = |n: u64| (n as f64 * 8.0 / (secs * 1000.0)).round() as u32;
        (
            kbps(self.received.saturating_sub(last.received)),
            kbps(self.sent.saturating_sub(last.sent)),
            (f64::from(self.batches.wrapping_sub(last.batches)) / secs).round() as u32,
        )
    }
}

/// Run alongside the protocol. Dropping the session future also stops this
/// reporter. A background tab never creates a detached per-connection timer.
pub(super) fn reporter(ctx: &SessionCtx) -> impl std::future::Future<Output = ()> + Send + 'static {
    let sink = ctx.sink.clone();
    let id = ctx.instance_id.clone();
    let channel_id = ctx.channel_id;
    let frames = ctx.frames.clone();
    let metrics = ctx.metrics.clone();
    let active = ctx.live.clone();
    let superseded = ctx.superseded.clone();
    let is_rdp = ctx.session.protocol == ProtocolType::Rdp;
    metrics.set_dynamic_resize(is_rdp);
    let audio = is_rdp && ctx.desktop.audio == "local";
    let clipboard = ctx.desktop.clipboard;
    metrics.set_tuning(settings(&ctx.desktop));
    async move {
        let mut prev = Totals::default();
        let mut time = Instant::now();
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        timer.tick().await;
        loop {
            timer.tick().await;
            let now = Instant::now();
            let sums = Totals {
                received: metrics.received(),
                sent: metrics.sent.load(Ordering::Relaxed),
                batches: frames.issued(),
            };
            let (kbps, sent_kbps, fps) = sums.rates(&prev, now.saturating_duration_since(time));
            time = now;
            prev = sums;
            let view_only = {
                let live = lock(&active);
                if live.status != "connected" || superseded.load(Ordering::SeqCst) {
                    continue;
                }
                live.view_only
            };
            let (width, height) = frames.size();
            let d = lock(&metrics.detail).clone();
            let fields = serde_json::json!({
                "instanceId":id, "channelId":channel_id, "protocol":if is_rdp {"rdp"} else {"vnc"},
                "dynamicResize":metrics.dynamic_resize(),
                "codec":d.codec, "fps":fps, "kbps":kbps, "sentKbps":sent_kbps,
                "queuedFrames":frames.in_flight(), "width":width, "height":height,
                "quality":d.tuning.quality,"bandwidthKbps":d.tuning.bandwidth_kbps,
                "maxFps":d.tuning.max_fps, "refreshFps":d.vnc.refresh_fps,
                "jpegQuality":d.vnc.jpeg, "compression":d.vnc.compression,
                "updateMs":d.vnc.latency,"audio":audio,"clipboard":clipboard,"viewOnly":view_only
            });
            if !superseded.load(Ordering::SeqCst) {
                sink.emit_event("node-desktop-stats", fields);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn counts_partial_reads_and_only_accepted_writes() {
        let stats = Arc::new(Metrics::default());
        let (a, mut b) = tokio::io::duplex(16);
        let mut stream = stats.stream(Box::new(a));
        b.write_all(&[1; 12]).await.unwrap();
        let mut in_buf = [0; 5];
        stream.read_exact(&mut in_buf).await.unwrap();
        assert_eq!(stats.received(), 5);
        assert_eq!(stream.write(&[9; 32]).await.unwrap(), 16);
        assert_eq!(stats.sent.load(Ordering::Relaxed), 16);
        stream.shutdown().await.unwrap();
        assert_eq!(stats.received(), 5);
    }

    #[test]
    fn rates_use_actual_time_and_wrapping_canvas_sequence() {
        let t1 = Totals {
            received: 12000,
            sent: 700,
            batches: u32::MAX - 2,
        };
        let t2 = Totals {
            received: 76000,
            sent: 8700,
            batches: 3,
        };
        assert_eq!(t2.rates(&t1, Duration::from_secs(2)), (256, 32, 3));
        assert_eq!(t2.rates(&t2, Duration::ZERO), (0, 0, 0));
    }
}
