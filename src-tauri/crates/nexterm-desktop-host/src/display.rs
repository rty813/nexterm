//! Drive IronRDP's graphics pipeline from a single, cancellable capture thread.
//! Independent of the Node transport, including for tests using a synthetic source.
use std::{
    sync::{atomic::Ordering, Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

use anyhow::{ensure, Context, Result};
use ironrdp_egfx::{
    pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet},
    server::{FrameSubmissionError, GraphicsPipelineHandler},
};
use ironrdp_server::{
    DesktopSize, DisplayContext, DisplayUpdate, EgfxServerMessage, GfxContext, GfxServerFactory,
    GfxServerHandle, RdpServerDisplay, RdpServerDisplayUpdates, ServerError, ServerErrorExt,
    ServerEvent, ServerEventSender, ServerResult,
};
use nexterm_video::Encoder;
use tokio::sync::mpsc;

use crate::{
    capture::{cursor::Cursor, Capture, Frame},
    feedback::Timing,
    monitors::Layout,
    network::Meter,
    quality::{Feedback, Rate},
    resize::Adaptation,
    win::PhysicalPixels,
    Gate, Options, Stats, Tuning,
};

type Events = mpsc::UnboundedSender<ServerEvent>;

#[derive(Clone, Default)]
pub(crate) struct Gfx {
    events: Arc<OnceLock<Events>>,
    timing: Timing,
}

impl ServerEventSender for Gfx {
    fn set_sender(&mut self, sender: Events) {
        let _ = self.events.set(sender);
    }
}

impl GfxServerFactory for Gfx {
    fn build_gfx_handler(&self, _: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(Handler(self.timing.clone()))
    }
}

struct Handler(Timing);
impl GraphicsPipelineHandler for Handler {
    fn capabilities_advertise(&mut self, _: &CapabilitiesAdvertisePdu) {}
    fn on_ready(&mut self, _: &CapabilitySet) {
        self.0.reset();
    }
    fn on_frame_ack(&mut self, id: u32, _: u32, _: u32) {
        self.0.ack(id);
    }
    fn max_frames_in_flight(&self) -> u32 {
        2
    }
}

#[derive(Clone)]
pub(crate) struct Display {
    layout: Arc<std::sync::Mutex<Layout>>,
    gate: Arc<Gate>,
    options: Options,
    gfx: Gfx,
    meter: Arc<Meter>,
}

impl Display {
    pub fn new(geo: Layout, gate: Arc<Gate>, options: Options, meter: Arc<Meter>) -> Self {
        Self {
            layout: Arc::new(std::sync::Mutex::new(geo)),
            gate,
            options,
            gfx: Gfx::default(),
            meter,
        }
    }
    pub fn gfx_factory(&self) -> Gfx {
        self.gfx.clone()
    }

    fn layout(&self) -> Layout {
        self.layout
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn tuning(&self) -> Tuning {
        self.options
            .tuning
            .as_ref()
            .map(|t| *t.borrow())
            .unwrap_or(Tuning {
                quality: self.options.quality,
                max_fps: self.options.max_fps,
                max_kbps: self.options.max_kbps,
            })
    }
}

struct Updates {
    rx: mpsc::Receiver<DisplayUpdate>,
    capture: Option<thread::JoinHandle<()>>,
    gate: Arc<Gate>,
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.gate.set_viewport(None);
        // Unblock a pending bitmap or resize send before waiting. The next
        // activation must not capture concurrently with a previous one.
        self.rx.close();
        if let Some(worker) = self.capture.take() {
            let _ = worker.join();
        }
        self.gate.set_viewport(None);
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        Ok(self.rx.recv().await)
    }
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        self.layout()
            .projection(self.tuning(), self.options.hardware)
            .view
    }
    async fn offers_display_control(&mut self) -> bool {
        false
    }

    async fn updates(
        &mut self,
        ctx: DisplayContext,
    ) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        if !self.gate.authenticated.load(Ordering::Acquire)
            || (!self.gate.started.load(Ordering::Acquire) && !self.gate.allowed())
        {
            return Err(ServerError::reason(
                "Node desktop",
                "登录失败或当前桌面不可用",
            ));
        }
        let (tx, rx) = mpsc::channel(1);
        let display = self.clone();
        let settings = self.tuning();
        self.gate.set_viewport(None);
        let capture = thread::Builder::new()
            .name("node-desktop-capture".into())
            .spawn(move || {
                // The receiver closing is the per-activation cancellation signal.
                // If capture fails, dropping the sole sender disconnects the peer.
                if let Err(error) = display.run(ctx, tx, settings) {
                    if let Some(events) = display.gfx.events.get() {
                        let _ = events.send(ServerEvent::Quit(format!("desktop: {error}")));
                    }
                }
            })
            .map_err(|e| ServerError::io("start desktop capture", e))?;
        self.gate.started.store(true, Ordering::Release);
        Ok(Box::new(Updates {
            rx,
            capture: Some(capture),
            gate: self.gate.clone(),
        }))
    }
}

struct Avc {
    encoder: Encoder,
    clear: ironrdp_graphics::clearcodec::ClearCodecEncoder,
    timing: Timing,
    surface: Option<u16>,
    force_idr: bool,
    buffered: bool,
    empty: u8,
    remaining: u8,
    backoff_until: Instant,
    fence: Option<tokio::sync::oneshot::Receiver<Option<std::net::SocketAddr>>>,
}

enum Submission {
    Sent { motion: bool },
    // The encoder hasn't seen this picture. Retry when the transport drains.
    Busy,
    // The encoder has already consumed the input. Wait for the next capture.
    Consumed,
}

/// Preserve the capture clock across small wake-up delays. Missing a whole
/// period must not cause a burst of back-to-back captures to catch up.
fn next_capture(due: Instant, now: Instant, interval: Duration) -> Instant {
    if now.saturating_duration_since(due) >= interval / 2 {
        now + interval
    } else {
        due + interval
    }
}

impl Avc {
    fn new(size: DesktopSize, rate: &Rate, hardware: bool, timing: Timing) -> Result<Self> {
        Ok(Self {
            timing,
            clear: ironrdp_graphics::clearcodec::ClearCodecEncoder::new(),
            encoder: Encoder::new(
                size.width.into(),
                size.height.into(),
                30,
                rate.encoder_kbps(),
                hardware,
            )?,
            surface: None,
            force_idr: true,
            buffered: false,
            empty: 0,
            remaining: 0,
            backoff_until: Instant::now(),
            fence: None,
        })
    }

    fn live(&self, frame: &Frame, now: Instant) -> bool {
        frame.dirty() || (self.remaining > 0 && now >= self.backoff_until)
    }

    fn submit(
        &mut self,
        frame: &mut Frame,
        gfx: &GfxServerHandle,
        events: &Events,
        timestamp: Duration,
        rate: &mut Rate,
    ) -> Result<Submission> {
        // A client may legally suspend frame acknowledgements. In that case
        // IronRDP's in-flight count becomes zero, while its outbound event
        // channel is still unbounded. Queue a cheap FIFO barrier behind each
        // frame so at most one frame can await the underlying transport.
        if let Some(fence) = &mut self.fence {
            if matches!(
                fence.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ) {
                return Ok(Submission::Busy);
            }
        }
        let surface = {
            let mut server = gfx.lock().map_err(|_| anyhow::anyhow!("EGFX lock"))?;
            if !server.is_ready() || !server.supports_avc420() {
                return Ok(Submission::Busy);
            }
            server.set_max_frames_in_flight(rate.window());
            if server.frames_in_flight() >= server.max_frames_in_flight() {
                return Ok(Submission::Busy);
            }
            if self
                .surface
                .is_some_and(|id| server.get_surface(id).is_none())
            {
                self.surface = None;
                self.force_idr = true;
                self.clear = ironrdp_graphics::clearcodec::ClearCodecEncoder::new();
            }
            match self.surface {
                Some(id) => id,
                None => {
                    let (w, h) = (frame.size.width, frame.size.height);
                    if server.output_dimensions() != (0, 0) {
                        server.resize(w, h);
                    }
                    let id = server.create_surface(w, h).context("EGFX surface")?;
                    ensure!(server.map_surface_to_output(id, 0, 0), "EGFX mapping");
                    self.surface = Some(id);
                    id
                }
            }
        };

        let sparse = frame.sparse(rate.kbps());
        // Send tiny changes losslessly once initial refinement has completed.
        // This path sends its own StartFrame/EndFrame with ClearCodec tiles.
        // The next AVC frame still refers to the previous AVC bitstream.
        if sparse && self.remaining == 0 && !self.force_idr && self.empty == 0 {
            let (tiles, bytes) = frame.lossless(&mut self.clear);
            let (channel_id, pdus) = {
                let mut server = gfx.lock().map_err(|_| anyhow::anyhow!("EGFX lock"))?;
                let id = server
                    .send_mixed_frame(surface, tiles, timestamp.as_millis() as u32)
                    .context("EGFX text update")?;
                self.timing.sent(id, bytes);
                (
                    server.channel_id().context("EGFX channel")?,
                    server.drain_output(),
                )
            };
            self.emit(events, channel_id, pdus)?;
            frame.clear();
            return Ok(Submission::Sent { motion: false });
        }
        // Never hold IronRDP's channel lock across Media Foundation calls.
        let full = self.force_idr || self.buffered;
        self.encoder.set_bitrate(rate.encoder_kbps())?;
        let packet = self
            .encoder
            .encode(&frame.pixels, frame.stride, self.force_idr)?;
        self.force_idr = false;
        let Some(packet) = packet else {
            // Once an MFT buffers an input, later packets need not match
            // this capture's damage. Keep full coverage for this encoder.
            self.buffered = true;
            self.empty += 1;
            ensure!(self.empty <= 8, "H.264 encoder produced no images");
            return Ok(Submission::Consumed);
        };
        self.empty = 0;
        let (channel_id, pdus) = {
            let mut server = gfx.lock().map_err(|_| anyhow::anyhow!("EGFX lock"))?;
            let region = match frame.damage_bounds() {
                Some(r) if !full => Avc420Region::new(r.left, r.top, r.right, r.bottom, 22, 100),
                _ => Avc420Region::full_frame(frame.size.width, frame.size.height, 22),
            };
            match server.try_send_avc420_frame(
                surface,
                &packet,
                &[region],
                timestamp.as_millis() as u32,
            ) {
                Ok(id) => self.timing.sent(id, packet.len()),
                Err(FrameSubmissionError::Backpressured { .. }) => {
                    // A compressed frame may be a reference. If it could not
                    // be enqueued the following frame needs a fresh IDR.
                    self.force_idr = true;
                    return Ok(Submission::Consumed);
                }
                Err(error) => anyhow::bail!("EGFX frame: {error:?}"),
            }
            (
                server.channel_id().context("EGFX channel")?,
                server.drain_output(),
            )
        };
        self.emit(events, channel_id, pdus)?;
        if frame.dirty() && !sparse {
            self.remaining = rate.refine_frames();
            self.backoff_until = Instant::now() + Duration::from_millis(120);
        } else {
            // A blinking caret must not restart a full refinement cycle.
            self.remaining = self.remaining.saturating_sub(1);
        }
        let motion = frame.large_change();
        frame.clear();
        Ok(Submission::Sent { motion })
    }

    fn emit(
        &mut self,
        events: &Events,
        channel_id: u32,
        pdus: Vec<ironrdp_dvc::DvcMessage>,
    ) -> Result<()> {
        let messages =
            ironrdp_dvc::encode_dvc_messages(channel_id, pdus, ironrdp_svc::ChannelFlags::empty())?;
        ensure!(
            events
                .send(ServerEvent::Egfx(EgfxServerMessage::SendMessages {
                    messages
                }))
                .is_ok(),
            "EGFX event receiver closed"
        );
        let (ack, done) = tokio::sync::oneshot::channel();
        let _ = events.send(ServerEvent::GetLocalAddr(ack));
        self.fence = Some(done);
        Ok(())
    }
}

struct Reports {
    last: Instant,
    bytes: u64,
    frames: u32,
    motion: u32,
    encode: Duration,
}

impl Reports {
    fn new(meter: &Meter) -> Self {
        Self {
            last: Instant::now(),
            // A resize reuses the connection meter. Never count the previous
            // activation's lifetime bytes as the first half-second's traffic.
            bytes: meter.bytes.load(Ordering::Relaxed),
            frames: 0,
            motion: 0,
            encode: Duration::ZERO,
        }
    }

    fn tick(
        &mut self,
        now: Instant,
        ctx: &DisplayContext,
        display: &Display,
        rate: &mut Rate,
        avc: Option<&Avc>,
    ) -> Option<(Feedback, u32)> {
        let elapsed = now.saturating_duration_since(self.last);
        if elapsed < Duration::from_millis(500) {
            return None;
        }
        let inflight = ctx
            .gfx_handle
            .as_ref()
            .and_then(|h| h.lock().ok())
            .map_or(0, |gfx| gfx.frames_in_flight());
        let feedback = display.gfx.timing.snapshot(now, &ctx.autodetect, inflight);
        let wire = display.meter.bytes.load(Ordering::Relaxed);
        if avc.is_some() {
            rate.sample(feedback, feedback.fresh);
        }
        if let Some(stats) = &display.options.stats {
            stats.send_replace(Stats {
                codec: avc
                    .map(|avc| avc.encoder.name())
                    .unwrap_or("RDP Bitmap")
                    .to_owned(),
                fps: (f64::from(self.frames) / elapsed.as_secs_f64()).round() as u32,
                kbps: ((wire - self.bytes) as f64 / elapsed.as_secs_f64() / 125.0).round() as u32,
                rtt_ms: feedback.rtt,
                encode_ms: (self.encode.as_millis() / u128::from(self.frames.max(1))) as u32,
                queued_frames: feedback.inflight,
                target_kbps: rate.kbps(),
            });
        }
        self.bytes = wire;
        self.last = now;
        let motion = std::mem::take(&mut self.motion);
        self.frames = 0;
        self.encode = Duration::ZERO;
        avc.map(|_| (feedback, motion))
    }
}

impl Display {
    fn run(
        &self,
        ctx: DisplayContext,
        output: mpsc::Sender<DisplayUpdate>,
        settings: Tuning,
    ) -> Result<()> {
        let _dpi = PhysicalPixels::enter()?;
        let mut retry_since = None;
        let mut paused = false;
        // A bitmap-only peer keeps this negotiated core size until an
        // explicit resize, even when monitors changed while Windows was locked.
        let native = self
            .layout()
            .projection(settings, self.options.hardware)
            .view;
        while !output.is_closed() && self.gate.authenticated.load(Ordering::Acquire) {
            let Some(cycle) = self.gate.capture_cycle() else {
                if !paused {
                    if let Some(stats) = &self.options.stats {
                        stats.send_replace(Stats::default());
                    }
                    paused = true;
                }
                retry_since = None;
                thread::sleep(Duration::from_millis(80));
                continue;
            };
            paused = false;
            // Drop every acquisition handle, pixel buffer, cached cursor and
            // encoder before waiting. A resumed desktop starts with a full
            // picture, even when its dimensions didn't change.
            let current = if cycle == 0 { settings } else { self.tuning() };
            let result = self.capture(&ctx, &output, current, cycle, native);
            if output.is_closed() {
                return Ok(());
            }
            if self.gate.capture_cycle() != Some(cycle) {
                // A desktop transition may surface as an acquisition error
                // (including DXGI access lost). It isn't a broken transport.
                continue;
            }
            if result.is_err()
                && self.gate.surface().media_epoch & 1 != 0
                && retry_since.get_or_insert_with(Instant::now).elapsed() < Duration::from_secs(5)
            {
                // DWM / monitor enumeration can lag the unlock notification.
                thread::sleep(Duration::from_millis(100));
                continue;
            }
            return result;
        }
        Ok(())
    }

    fn capture(
        &self,
        ctx: &DisplayContext,
        output: &mpsc::Sender<DisplayUpdate>,
        mut settings: Tuning,
        cycle: u64,
        native: DesktopSize,
    ) -> Result<()> {
        let mut layout = self.layout();
        if cycle != 0 && !self.gate.synthetic && layout.update(Layout::current()?) {
            *self.layout.lock().unwrap_or_else(|e| e.into_inner()) = layout.clone();
        }
        let mut selection = self.options.selection.clone();
        let mut projection = layout.projection(settings, self.options.hardware);
        let mut capture = Capture::new(projection, self.gate.synthetic)?;
        let mut cursor = None;
        let mut frame = Frame::new(projection.view);
        let mut resolution = Adaptation::default();
        let mut tuning = self.options.tuning.clone();
        if let Some(rx) = &mut tuning {
            // During a reactivation the original receiver may still hold
            // a change notification for the settings we just adopted.
            if *rx.borrow() == settings {
                let _ = *rx.borrow_and_update();
            }
        }
        self.gfx.timing.reset();
        let mut rate = Rate::new(
            settings,
            u32::from(projection.view.width) * u32::from(projection.view.height),
            self.options.audio,
        );
        let events = self
            .gfx
            .events
            .get()
            .context("EGFX event channel not configured")?;
        let mut avc = None;
        let mut reports = Reports::new(&self.meter);
        let start = Instant::now();
        let mut due = start;
        let mut retry = false;
        let mut sending_bitmap = false;
        let mut topology = start;
        let mut announce = true;
        let mut use_bitmap = ctx.gfx_handle.is_none();
        let mut suppressed = false;
        let mut first_frame = true;
        while !output.is_closed() && self.gate.capture_cycle() == Some(cycle) {
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(start);
            if !first_frame
                && !self.gate.presented()
                && (use_bitmap || self.gfx.timing.acknowledged())
            {
                if !self.gate.present(cycle, projection) {
                    return Ok(());
                }
                // Cursor initialization checks the same gate as input. On
                // resume it must wait for presentation of the new surface.
                cursor = Cursor::new(&self.gate, self.options.view_only, ctx.pointer_cache_size);
                if announce {
                    if let Some(tx) = &self.options.monitors {
                        // A revision acknowledges the new capture, never just
                        // receipt of a selection on the control stream.
                        tx.send_if_modified(|last| {
                            if last.revision == layout.public.revision {
                                return false;
                            }
                            *last = layout.public.clone();
                            true
                        });
                    }
                    announce = false;
                }
            }
            let mut changed = false;
            if !self.gate.synthetic && now >= topology {
                topology = now + Duration::from_millis(500);
                changed = layout.update(Layout::current()?);
            }
            if let Some(rx) = &mut selection {
                if rx.has_changed().unwrap_or(false) {
                    let choice = *rx.borrow_and_update();
                    changed |= layout.select(choice);
                }
            }
            let mut next = None;
            if changed {
                self.gate.set_viewport(None);
                if !self.options.view_only {
                    self.gate.priority.new_projection();
                }
                *self.layout.lock().unwrap_or_else(|e| e.into_inner()) = layout.clone();
                next = Some(layout.projection(settings, self.options.hardware));
                resolution = Adaptation::default();
                announce = true;
            }
            if let Some(rx) = tuning.as_mut() {
                if rx.has_changed().unwrap_or(false) {
                    settings = *rx.borrow_and_update();
                    self.meter
                        .max_kbps
                        .store(settings.max_kbps, Ordering::Relaxed);
                    next = Some(layout.projection(settings, self.options.hardware));
                    resolution = Adaptation::default();
                    rate.set(settings);
                    frame.invalidate();
                    sending_bitmap = false;
                    due = now;
                }
            }
            if let Some((ack, motion)) = reports.tick(now, ctx, self, &mut rate, avc.as_ref()) {
                if next.is_none() && self.gate.presented() {
                    next = resolution.update(now, settings, self.options.hardware, projection, ack, motion);
                }
            }
            if let Some(new) = next.filter(|new| changed || *new != projection) {
                // Pause mapping while the client sees the old geometry.
                // EGFX carries ResetGraphics, surface replacement and the new
                // IDR over the same stream, without tearing down the session.
                self.gate.set_viewport(None);
                if !changed && !self.options.view_only {
                    // A change of transport size also invalidates old pointer
                    // coordinates. Drain the previous input stream just as
                    // for a monitor switch, without fabricating local activity.
                    self.gate.priority.new_projection();
                }
                if avc.is_none() {
                    let _ = output.blocking_send(DisplayUpdate::Resize(new.view));
                    break;
                }
                avc = None;
                self.gfx.timing.reset();
                if changed {
                    // Release the previous duplication handles first. The
                    // same process cannot duplicate one DXGI output twice.
                    drop(capture);
                    frame = Frame::new(new.view);
                    capture = Capture::new(new, self.gate.synthetic)?;
                    rate = Rate::new(
                        settings,
                        u32::from(new.view.width) * u32::from(new.view.height),
                        self.options.audio,
                    );
                    cursor = None;
                } else {
                    capture.reproject(&mut frame, new);
                }
                projection = new;
                first_frame = true;
                due = now;
                retry = false;
                sending_bitmap = false;
            }
            if !first_frame
                && elapsed >= Duration::from_secs(1)
                && ctx.display_suppressed.load(Ordering::Relaxed)
            {
                suppressed = true;
                thread::sleep(Duration::from_millis(50));
                continue;
            }
            if suppressed {
                suppressed = false;
                retry = false;
                sending_bitmap = false;
                due = now;
                frame.invalidate();
                // An update in flight during suppression may not have been
                // applied, so repopulate the peer's pointer cache.
                cursor = Cursor::new(&self.gate, self.options.view_only, ctx.pointer_cache_size);
            }
            if let Some(cursor) = &mut cursor {
                cursor.poll(now, &self.gate, output);
            }
            if !use_bitmap && avc.is_none() {
                let gfx = ctx.gfx_handle.as_ref().and_then(|h| h.lock().ok());
                let ready = gfx.as_ref().is_some_and(|g| g.is_ready());
                let supports_avc = gfx.as_ref().is_some_and(|g| g.supports_avc420());
                drop(gfx);
                if !ready && elapsed < Duration::from_millis(1300) {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                if ready && supports_avc {
                    avc = Avc::new(
                        projection.view,
                        &rate,
                        self.options.hardware,
                        self.gfx.timing.clone(),
                    )
                    .ok();
                }
                use_bitmap = avc.is_none();
                due = Instant::now();
                continue;
            }
            if use_bitmap && projection.view != native {
                // Legacy bitmaps use the negotiated core desktop size. A
                // changed projection must be negotiated again on fallback.
                self.gate.set_viewport(None);
                let _ = output.blocking_send(DisplayUpdate::Resize(
                    layout.projection(settings, self.options.hardware).view,
                ));
                break;
            }
            // Pace bytes once, at the transport. Delaying each subsequent
            // frame again by the size of the preceding IDR breaks motion
            // prediction on scrolling text, causing even larger updates.
            // A bitmap refresh consists of multiple horizontal strips.
            // Finish it before sampling again, even on a slow client.
            let capture_due = now >= due && !sending_bitmap;
            if capture_due {
                due = next_capture(due, now, rate.interval());
                capture.poll(&mut frame, elapsed)?;
                sending_bitmap = use_bitmap && frame.dirty();
            }
            if capture_due || retry {
                retry = false;
                if output.is_closed() || self.gate.capture_cycle() != Some(cycle) {
                    break;
                }
                if let (Some(codec), Some(gfx)) = (&mut avc, &ctx.gfx_handle) {
                    if codec.live(&frame, now) {
                        let begin = Instant::now();
                        match codec.submit(&mut frame, gfx, events, elapsed, &mut rate) {
                            Ok(Submission::Sent { motion }) => {
                                reports.encode += begin.elapsed();
                                reports.frames += 1;
                                reports.motion += u32::from(motion);
                                first_frame = false;
                                if !capture_due {
                                    due = due.max(now + rate.interval() / 2);
                                }
                            }
                            Ok(Submission::Busy) => retry = true,
                            Ok(Submission::Consumed) => {}
                            Err(_) => {
                                // Hardware/codec failure is local to this
                                // activation. Keep the RDP session usable.
                                avc = if codec.encoder.is_hardware() {
                                    Avc::new(projection.view, &rate, false, self.gfx.timing.clone())
                                        .ok()
                                } else {
                                    None
                                };
                                use_bitmap = avc.is_none();
                                frame.invalidate();
                                due = now;
                                continue;
                            }
                        }
                    }
                }
            }
            if sending_bitmap && output.capacity() > 0 {
                if let Some(bitmap) = frame.bitmap() {
                    if output.blocking_send(bitmap).is_err() {
                        break;
                    }
                    // Count a completed bitmap refresh, never each strip or
                    // an unsent dirty capture behind a full output queue.
                    sending_bitmap = frame.dirty();
                    if !sending_bitmap {
                        reports.frames += 1;
                    }
                    first_frame = false;
                    continue;
                }
            }
            let max_wait = if retry {
                Duration::from_millis(3)
            } else {
                Duration::from_millis(30)
            };
            // Encoding can consume an entire frame period. In that case the
            // next capture is already due; don't add a mandatory extra sleep.
            let wait = if sending_bitmap {
                Duration::from_millis(2)
            } else {
                due.saturating_duration_since(Instant::now()).min(max_wait)
            };
            if !wait.is_zero() {
                thread::sleep(wait);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakeup_jitter_does_not_accumulate_or_trigger_catch_up_bursts() {
        let start = Instant::now();
        let tick = Duration::from_micros(33_333);
        let mut due = start;
        for _ in 0..300 {
            due = next_capture(due, due + Duration::from_millis(2), tick);
        }
        assert_eq!(due, start + tick * 300);
        let late = due + tick * 8;
        assert_eq!(next_capture(due, late, tick), late + tick);
    }
}
