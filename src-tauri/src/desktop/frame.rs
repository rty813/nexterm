//! Remote desktop picture: an RGBA framebuffer, its dirty region, and the frames sent to
//! the pane's canvas.
//!
//! Frames go out on a per-pane `tauri::ipc::Channel` as raw bytes (little endian):
//!
//! | type | layout                                                                     |
//! |------|----------------------------------------------------------------------------|
//! | 1    | resize: `u16 width, u16 height`, optional `u64 media_epoch` on Node pause/resume |
//! | 2    | batch: `u32 seq, u16 count`, then per rect `u16 x, y, w, h` + `w*h*4` RGBA |
//! | 3    | cursor: `u16 hot_x, hot_y, w, h` + `w*h*4` RGBA (straight alpha)           |
//! | 4    | cursor hidden                                                              |
//! | 5    | cursor default (system arrow)                                              |
//! | 6    | WebView2: `u32 seq, u32 buffer_id` referencing a complete type 2 batch       |
//! | 7    | WebView2: `u32 buffer_id` retire a mapping after all prior batches           |
//!
//! Flow control: the pane acknowledges each batch's `seq` once it has drawn it. While
//! [`WINDOW`] batches are unacknowledged nothing more is sent; updates only grow the dirty
//! region, and the next batch carries the latest pixels of that whole region. The picture
//! is never lost and nothing piles up, without any timer on the page side (a minimized
//! WebView2 throttles those).

use std::sync::{atomic::{AtomicBool, Ordering}, Mutex};
use std::time::{Duration, Instant};

pub const MSG_RESIZE: u8 = 1;
pub const MSG_BATCH: u8 = 2;
pub const MSG_CURSOR: u8 = 3;
pub const MSG_CURSOR_HIDDEN: u8 = 4;
pub const MSG_CURSOR_DEFAULT: u8 = 5;

/// Batches in flight before updates are held back.
pub const WINDOW: u32 = 2;
/// An unanswered batch older than this is taken as lost (the page reloaded).
const STALL: Duration = Duration::from_secs(2);
/// More separate rectangles than this collapse into their bounding box.
pub(super) const MAX_RECTS: usize = 24;
/// Largest desktop accepted (RDP and VNC both stop at 8192).
pub const MAX_SIDE: u32 = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    fn right(&self) -> u32 {
        self.x + self.w
    }

    fn bottom(&self) -> u32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Overlapping or sharing an edge.
    fn touches(&self, o: &Rect) -> bool {
        self.x <= o.right() && o.x <= self.right() && self.y <= o.bottom() && o.y <= self.bottom()
    }

    fn union(&self, o: &Rect) -> Rect {
        let x = self.x.min(o.x);
        let y = self.y.min(o.y);
        Rect::new(x, y, self.right().max(o.right()) - x, self.bottom().max(o.bottom()) - y)
    }

    /// Clipped to a `width` x `height` surface.
    pub fn clip(&self, width: u32, height: u32) -> Rect {
        let x = self.x.min(width);
        let y = self.y.min(height);
        Rect::new(x, y, self.right().min(width) - x, self.bottom().min(height) - y)
    }

    pub fn area(&self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }
}

/// Changed parts of the framebuffer not yet sent: touching rectangles are merged.
#[derive(Debug, Default, Clone)]
pub struct Region {
    rects: Vec<Rect>,
}

impl Region {
    pub fn add(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        let mut rect = rect;
        while let Some(i) = self.rects.iter().position(|r| r.touches(&rect)) {
            rect = rect.union(&self.rects.swap_remove(i));
        }
        self.rects.push(rect);
        if self.rects.len() > MAX_RECTS {
            let all = self.rects.iter().skip(1).fold(self.rects[0], |acc, r| acc.union(r));
            self.rects = vec![all];
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    pub fn take(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.rects)
    }

    pub fn rects(&self) -> &[Rect] {
        &self.rects
    }
}

/// RGBA pixels, 4 bytes each, rows packed.
#[derive(Debug, Clone)]
pub struct Framebuffer {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl Framebuffer {
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width.min(MAX_SIDE), height.min(MAX_SIDE));
        // Opaque black until the server paints.
        let mut data = vec![0u8; width as usize * height as usize * 4];
        for px in data.chunks_exact_mut(4) {
            px[3] = 0xFF;
        }
        Self { width, height, data }
    }

    /// Copy `rect` (framebuffer coordinates) from `src`, whose pixel (0, 0) lands on
    /// (`src_x`, `src_y`) of the framebuffer and whose rows are `src_stride` bytes. Alpha is
    /// forced opaque (servers leave it 0). Returns the clipped rectangle written.
    pub fn put(&mut self, rect: Rect, src: &[u8], src_stride: usize, src_x: u32, src_y: u32) -> Rect {
        let rect = rect.clip(self.width, self.height);
        if rect.is_empty() || rect.x < src_x || rect.y < src_y {
            return Rect::new(0, 0, 0, 0);
        }
        let row_bytes = rect.w as usize * 4;
        for row in 0..rect.h {
            let sy = (rect.y - src_y + row) as usize;
            let sx = (rect.x - src_x) as usize * 4;
            let start = sy * src_stride + sx;
            let Some(line) = src.get(start..start + row_bytes) else {
                break;
            };
            let dst = ((rect.y + row) as usize * self.width as usize + rect.x as usize) * 4;
            let out = &mut self.data[dst..dst + row_bytes];
            // Set alpha during the copy, avoiding a second strided pass
            // across a large desktop for each frame.
            for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip(line.as_chunks::<4>().0) {
                *dst = (u32::from_le_bytes(*src) | 0xff00_0000).to_le_bytes();
            }
        }
        rect
    }

    /// VNC CopyRect: move `src` to (`dst_x`, `dst_y`) inside the framebuffer.
    pub fn copy_within(&mut self, src: Rect, dst_x: u32, dst_y: u32) -> Rect {
        let src = src.clip(self.width, self.height);
        let dst = Rect::new(dst_x, dst_y, src.w, src.h).clip(self.width, self.height);
        let (w, h) = (dst.w.min(src.w), dst.h.min(src.h));
        if w == 0 || h == 0 {
            return Rect::new(0, 0, 0, 0);
        }
        let stride = self.width as usize * 4;
        let row_bytes = w as usize * 4;
        // Copy rows in the order that never overwrites unread source rows.
        let rows: Box<dyn Iterator<Item = u32>> = if dst.y > src.y { Box::new((0..h).rev()) } else { Box::new(0..h) };
        for row in rows {
            let s = (src.y + row) as usize * stride + src.x as usize * 4;
            let d = (dst.y + row) as usize * stride + dst.x as usize * 4;
            self.data.copy_within(s..s + row_bytes, d);
        }
        Rect::new(dst.x, dst.y, w, h)
    }

    /// Stream packed rows directly to the IPC message or the mapped slot.
    fn extract(&self, rect: Rect, mut write: impl FnMut(&[u8])) {
        let row_bytes = rect.w as usize * 4;
        if rect.x == 0 && rect.w == self.width {
            let start = rect.y as usize * row_bytes;
            write(&self.data[start..start + rect.h as usize * row_bytes]);
            return;
        }
        for row in rect.y..rect.y + rect.h {
            let start = (row as usize * self.width as usize + rect.x as usize) * 4;
            write(&self.data[start..start + row_bytes]);
        }
    }

    /// Node AVC420 covers the full virtual screen even for a video playing
    /// on a single monitor. Compare whole scan lines and trim unchanged
    /// edges in blocks. Never discard a changed pixel or an unverified row.
    fn changed_area(&self, image: &[u8], stride: usize) -> Option<Rect> {
        let full = Rect::new(0, 0, self.width, self.height);
        if stride == 0 || stride != self.width as usize * 4 || image.len() != self.data.len() {
            return Some(full);
        }
        let mut rows = self.data.chunks_exact(stride).zip(image.chunks_exact(stride));
        let top = rows.position(|(a, b)| a != b)?;
        let bottom = rows.rposition(|(a, b)| a != b).map_or(top + 1, |n| top + 2 + n);
        let (mut left, mut right) = (stride, 0);
        const BLOCK: usize = 64 * 4;
        for y in top..bottom {
            let row = y * stride..(y + 1) * stride;
            let (old, new) = (&self.data[row.clone()], &image[row]);
            if let Some(i) = old[..left].chunks(BLOCK).zip(new[..left].chunks(BLOCK)).position(|(a, b)| a != b) {
                left = i * BLOCK;
            }
            if let Some(i) = old[right..].rchunks(BLOCK).zip(new[right..].rchunks(BLOCK)).position(|(a, b)| a != b) {
                right = stride - i * BLOCK;
            }
            if left == 0 && right == stride {
                break;
            }
        }
        Some(Rect::new((left / 4) as u32, top as u32, ((right - left) / 4) as u32, (bottom - top) as u32))
    }
}

pub fn encode_resize(width: u32, height: u32) -> Vec<u8> {
    let mut out = vec![MSG_RESIZE];
    out.extend_from_slice(&(width as u16).to_le_bytes());
    out.extend_from_slice(&(height as u16).to_le_bytes());
    out
}

pub(super) fn batch_len(rects: &[Rect]) -> usize {
    let pixels: u64 = rects.iter().map(Rect::area).sum();
    7 + rects.len() * 8 + pixels as usize * 4
}

pub(super) fn write_batch(fb: &Framebuffer, seq: u32, rects: &[Rect], mut write: impl FnMut(&[u8])) {
    write(&[MSG_BATCH]);
    write(&seq.to_le_bytes());
    write(&(rects.len() as u16).to_le_bytes());
    for r in rects {
        for v in [r.x, r.y, r.w, r.h] {
            write(&(v as u16).to_le_bytes());
        }
        fb.extract(*r, &mut write);
    }
}

pub fn encode_batch(fb: &Framebuffer, seq: u32, rects: &[Rect]) -> Vec<u8> {
    let mut out = Vec::with_capacity(batch_len(rects));
    write_batch(fb, seq, rects, |data| out.extend_from_slice(data));
    out
}

pub fn encode_cursor(hot_x: u32, hot_y: u32, width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + rgba.len());
    out.push(MSG_CURSOR);
    for v in [hot_x, hot_y, width, height] {
        out.extend_from_slice(&(v as u16).to_le_bytes());
    }
    out.extend_from_slice(rgba);
    out
}

/// Where frames go (the pane's channel; a vector in tests). `false` = the pane is gone.
pub trait FrameSink: Send + Sync {
    fn send(&self, frame: Vec<u8>) -> bool;

    fn batch(&self, fb: &Framebuffer, seq: u32, rects: &[Rect]) {
        self.send(encode_batch(fb, seq, rects));
    }

    fn owner(&self) -> Option<&str> { None }
    fn buffer_ready(&self, _id: u32) -> bool { false }
    fn release_through(&self, _seq: u32) {}
    fn buffer_lost(&self, _id: u32, _seq: u32) -> bool { false }
    fn finish(&self) {}
}

struct OutState {
    media_epoch: u64,
    /// Last sequence issued before this surface was created. A late ACK
    /// from its predecessor must never unlock input on a blank desktop.
    new_surface: u32,
    fb: Framebuffer,
    dirty: Region,
    sent: u32,
    acked: u32,
    last_send: Instant,
    /// Pixel writes so far (MCP: did a new picture arrive?).
    version: u64,
    /// Desktop size changes so far (MCP: are screenshot coordinates still valid?).
    generation: u32,
    last_change: Instant,
}

impl OutState {
    fn changed(&mut self, written: Rect) {
        if !written.is_empty() {
            self.version += 1;
            self.last_change = Instant::now();
        }
    }
}

/// A copy of the framebuffer (or part of it) for an MCP screenshot.
pub struct Snapshot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The framebuffer shared by a session's protocol task (writes) and the pane's
/// acknowledgements (which release the next batch).
pub struct FrameOut {
    // The synchronous input path must never wait for large RGBA copies or IPC.
    // All writes are ordered under state with the corresponding surface/ACK.
    painted: AtomicBool,
    state: Mutex<OutState>,
    sink: Box<dyn FrameSink>,
}

impl FrameOut {
    pub fn new(sink: Box<dyn FrameSink>) -> Self {
        Self {
            painted: AtomicBool::new(false),
            state: Mutex::new(OutState {
                media_epoch: 0,
                new_surface: 0,
                fb: Framebuffer::new(0, 0),
                dirty: Region::default(),
                sent: 0,
                acked: 0,
                last_send: Instant::now(),
                version: 0,
                generation: 0,
                last_change: Instant::now(),
            }),
            sink,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, OutState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn size(&self) -> (u32, u32) {
        let st = self.lock();
        (st.fb.width, st.fb.height)
    }

    /// Ordered with batches on the same IPC channel. Blank immediately on a
    /// lock, withhold snapshots and stage decoded pixels until the host has
    /// acknowledged a fresh surface. No old canvas ACK can open the input gate.
    pub(super) fn set_media_epoch(&self, epoch: u64) {
        let mut st = self.lock();
        if epoch <= st.media_epoch {
            return;
        }
        st.media_epoch = epoch;
        st.new_surface = st.sent;
        st.acked = st.sent;
        self.painted.store(false, Ordering::Release);
        st.generation = st.generation.wrapping_add(1);
        st.last_change = Instant::now();
        let (w, h) = (st.fb.width, st.fb.height);
        if epoch & 1 != 0 {
            st.dirty.clear();
            for px in st.fb.data.chunks_exact_mut(4) {
                px.copy_from_slice(&[0, 0, 0, 255]);
            }
        }
        let mut resize = encode_resize(w, h);
        resize.extend_from_slice(&epoch.to_le_bytes());
        self.sink.send(resize);
        self.flush_locked(&mut st);
    }

    /// New desktop size: a black framebuffer; the server repaints it.
    pub fn resize(&self, width: u32, height: u32) {
        let mut st = self.lock();
        self.painted.store(false, Ordering::Release);
        st.fb = Framebuffer::new(width, height);
        st.new_surface = st.sent;
        st.dirty.clear();
        st.generation = st.generation.wrapping_add(1);
        st.last_change = Instant::now();
        let (w, h) = (st.fb.width, st.fb.height);
        self.sink.send(encode_resize(w, h));
        // The resize message clears the canvas. A full black pixel batch would only
        // consume IPC bandwidth and an ACK slot before any real pixels arrive.
    }

    /// Pixels changed (see [`Framebuffer::put`]); sent by the next [`FrameOut::flush`].
    pub fn put(&self, rect: Rect, src: &[u8], src_stride: usize, src_x: u32, src_y: u32) {
        let mut st = self.lock();
        let written = st.fb.put(rect, src, src_stride, src_x, src_y);
        st.dirty.add(written);
        st.changed(written);
    }

    /// Publish the latest decoded RDP pixels for one paint interval as a single batch.
    pub fn present(&self, rects: Vec<Rect>, image: &[u8], stride: usize) {
        self.present_inner(rects, image, stride, false);
    }

    pub(super) fn present_node(&self, rects: Vec<Rect>, image: &[u8], stride: usize) {
        self.present_inner(rects, image, stride, true);
    }

    fn present_inner(&self, rects: Vec<Rect>, image: &[u8], stride: usize, node: bool) {
        let mut st = self.lock();
        let trim = node && rects.len() == 1 && self.painted() && st.media_epoch & 1 == 0;
        for rect in rects {
            let rect = if trim && rect == Rect::new(0, 0, st.fb.width, st.fb.height) {
                let Some(changed) = st.fb.changed_area(image, stride) else { continue };
                changed
            } else {
                rect
            };
            let written = st.fb.put(rect, image, stride, 0, 0);
            st.dirty.add(written);
            st.changed(written);
        }
        self.flush_locked(&mut st);
    }

    pub fn copy_within(&self, src: Rect, dst_x: u32, dst_y: u32) {
        let mut st = self.lock();
        let written = st.fb.copy_within(src, dst_x, dst_y);
        st.dirty.add(written);
        st.changed(written);
    }

    /// Send the dirty region now unless the pane is behind.
    pub fn flush(&self) {
        let mut st = self.lock();
        self.flush_locked(&mut st);
    }

    /// The pane drew batch `seq`.
    pub fn ack(&self, seq: u32) {
        let mut st = self.lock();
        // Wrapping: seq only grows, compare by distance.
        if seq.wrapping_sub(st.acked) <= st.sent.wrapping_sub(st.acked) {
            st.acked = seq;
            self.sink.release_through(seq);
            if seq != st.new_surface && seq.wrapping_sub(st.new_surface) <= st.sent.wrapping_sub(st.new_surface) {
                self.painted.store(true, Ordering::Release);
            }
        }
        self.flush_locked(&mut st);
    }

    pub(super) fn owned_by(&self, window: &str) -> bool {
        self.sink.owner() == Some(window)
    }

    /// A disconnected pane can retain the final framebuffer until it is
    /// closed. No more IPC slots are needed for that still image.
    pub(super) fn finish(&self) {
        let _guard = self.lock();
        self.sink.finish();
    }

    pub(crate) fn buffer_ready(&self, window: &str, id: u32) -> bool {
        self.owned_by(window) && self.sink.buffer_ready(id)
    }

    /// A renderer that cannot use a posted slot must never acknowledge a
    /// missing picture. Resend the current surface through ordinary IPC once.
    pub(crate) fn buffer_lost(&self, id: u32, seq: u32) {
        let mut st = self.lock();
        if st.media_epoch & 1 != 0 || !self.sink.buffer_lost(id, seq) {
            return;
        }
        st.new_surface = st.sent;
        st.acked = st.sent;
        self.painted.store(false, Ordering::Release);
        let full = Rect::new(0, 0, st.fb.width, st.fb.height);
        st.dirty.add(full);
        self.flush_locked(&mut st);
    }

    /// Pixel writes so far; grows with every change of the picture.
    pub fn version(&self) -> u64 {
        self.lock().version
    }

    pub fn painted(&self) -> bool {
        self.painted.load(Ordering::Acquire)
    }

    /// Desktop size changes so far (a reconnect starts with a resize too).
    pub fn generation(&self) -> u32 {
        self.lock().generation
    }

    /// How long the picture has not changed.
    pub fn quiet_for(&self) -> Duration {
        self.lock().last_change.elapsed()
    }

    /// The latest pixels of `rect` (clipped; `None` = the whole desktop), whether or not
    /// the pane has drawn them. `None` before the desktop has a size.
    pub fn snapshot(&self, rect: Option<Rect>) -> Option<Snapshot> {
        let st = self.lock();
        if st.media_epoch & 1 != 0 {
            return None;
        }
        let (w, h) = (st.fb.width, st.fb.height);
        let rect = rect.unwrap_or(Rect::new(0, 0, w, h)).clip(w, h);
        if rect.is_empty() {
            return None;
        }
        let mut rgba = Vec::with_capacity(rect.area() as usize * 4);
        st.fb.extract(rect, |bytes| rgba.extend_from_slice(bytes));
        Some(Snapshot { width: rect.w, height: rect.h, rgba })
    }

    /// Batches sent and not yet drawn.
    pub fn in_flight(&self) -> u32 {
        let st = self.lock();
        st.sent.wrapping_sub(st.acked)
    }

    /// Monotonic wrapping batch sequence, including canvas coalescing.
    pub(super) fn issued(&self) -> u32 {
        self.lock().sent
    }

    fn flush_locked(&self, st: &mut OutState) {
        if st.media_epoch & 1 != 0 || st.dirty.is_empty() || st.fb.width == 0 || st.fb.height == 0 {
            return;
        }
        if st.sent.wrapping_sub(st.acked) >= WINDOW {
            if st.last_send.elapsed() < STALL {
                return;
            }
            st.acked = st.sent;
        }
        let rects: Vec<Rect> = st
            .dirty
            .take()
            .into_iter()
            .map(|r| r.clip(st.fb.width, st.fb.height))
            .filter(|r| !r.is_empty())
            .collect();
        if rects.is_empty() {
            return;
        }
        st.sent = st.sent.wrapping_add(1);
        st.last_send = Instant::now();
        self.sink.batch(&st.fb, st.sent, &rects);
    }

    pub fn cursor(&self, hot_x: u32, hot_y: u32, width: u32, height: u32, rgba: &[u8]) {
        if width == 0 || height == 0 || rgba.len() < width as usize * height as usize * 4 {
            self.sink.send(vec![MSG_CURSOR_HIDDEN]);
            return;
        }
        self.sink.send(encode_cursor(hot_x, hot_y, width, height, &rgba[..width as usize * height as usize * 4]));
    }

    pub fn cursor_hidden(&self) {
        self.sink.send(vec![MSG_CURSOR_HIDDEN]);
    }

    pub fn cursor_default(&self) {
        self.sink.send(vec![MSG_CURSOR_DEFAULT]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Default, Clone)]
    struct Collect(Arc<Mutex<Vec<Vec<u8>>>>);

    impl FrameSink for Collect {
        fn send(&self, frame: Vec<u8>) -> bool {
            self.0.lock().unwrap().push(frame);
            true
        }
    }

    impl Collect {
        fn kinds(&self) -> Vec<u8> {
            self.0.lock().unwrap().iter().map(|f| f[0]).collect()
        }
    }

    #[test]
    fn node_trims_unchanged_monitors_and_preserves_every_edge() {
        let outbox = Collect::default();
        let frames = FrameOut::new(Box::new(outbox.clone()));
        let (w, h) = (1300u32, 24u32);
        let full = Rect::new(0, 0, w, h);
        let stride = w as usize * 4;
        let mut image = Framebuffer::new(w, h).data;
        frames.resize(w, h);
        frames.present_node(vec![full], &image, stride);
        assert_eq!(frames.issued(), 1, "a blank first picture still opens the ACK gate");
        frames.ack(1);
        frames.present_node(vec![full], &image, stride);
        assert_eq!(frames.issued(), 1, "identical refinement");
        for (x, y) in [(0, 0), (1299, 23), (8, 23), (1279, 1), (499, 7), (256, 13), (1299, 0)] {
            image[y * stride + x * 4] ^= 0xff;
            frames.present_node(vec![full], &image, stride);
            frames.ack(frames.issued());
            assert_eq!(frames.snapshot(None).unwrap().rgba, image);
            assert!(outbox.0.lock().unwrap().last().unwrap().len() <= 15 + 2 * 64 * 4);
        }
        for (x, y) in [(200, 5), (300, 5), (1200, 14), (7, 18), (800, 12)] {
            image[y * stride + x * 4 + 1] ^= 0xff;
        }
        frames.present_node(vec![full], &image, stride);
        assert_eq!(frames.snapshot(None).unwrap().rgba, image);
        let batches = outbox.0.lock().unwrap();
        let batch = batches.last().unwrap();
        assert_eq!(u16::from_le_bytes([batch[9], batch[10]]), 5);
        assert_eq!(u16::from_le_bytes([batch[13], batch[14]]), 14);
    }

    #[test]
    fn suspension_blanks_cached_frames_and_invalidates_old_acknowledgements() {
        let outbox = Collect::default();
        let frames = FrameOut::new(Box::new(outbox.clone()));
        let pixel = Rect::new(0, 0, 1, 1);
        frames.resize(1, 1);
        frames.present(vec![pixel], &[255, 0, 0, 255], 4);
        let old = frames.issued();
        frames.ack(old);
        assert!(frames.painted());
        frames.set_media_epoch(1);
        let generation = frames.generation();
        assert!(!frames.painted() && frames.snapshot(None).is_none());
        frames.present(vec![pixel], &[0, 200, 0, 255], 4);
        frames.ack(old);
        assert_eq!(frames.issued(), old);
        assert!(!frames.painted() && frames.snapshot(None).is_none());
        frames.set_media_epoch(2);
        frames.set_media_epoch(1);
        frames.set_media_epoch(2);
        assert_eq!(frames.generation(), generation + 1);
        assert_eq!(frames.snapshot(None).unwrap().rgba, [0, 200, 0, 255]);
        frames.ack(old);
        assert!(!frames.painted());
        frames.ack(frames.issued());
        assert!(frames.painted());
        assert_eq!(outbox.kinds(), [MSG_RESIZE, MSG_BATCH, MSG_RESIZE, MSG_RESIZE, MSG_BATCH]);
        let frames = outbox.0.lock().unwrap();
        for (index, epoch) in [(2, 1_u64), (3, 2)] {
            assert_eq!(&frames[index][5..], &epoch.to_le_bytes());
        }
    }

    #[test]
    fn region_merges_touching_rects_and_keeps_apart_ones() {
        let mut r = Region::default();
        r.add(Rect::new(0, 0, 10, 10));
        r.add(Rect::new(10, 0, 10, 10)); // shares an edge
        r.add(Rect::new(100, 100, 5, 5));
        assert_eq!(r.rects().len(), 2);
        assert!(r.rects().contains(&Rect::new(0, 0, 20, 10)));
        // A rect bridging both merges everything.
        r.add(Rect::new(15, 5, 90, 96));
        assert_eq!(r.rects(), &[Rect::new(0, 0, 105, 105)]);
        r.add(Rect::new(1, 1, 0, 5));
        assert_eq!(r.rects().len(), 1, "empty rects are ignored");
    }

    #[test]
    fn region_collapses_many_rects_into_bounding_box() {
        let mut r = Region::default();
        for i in 0..=MAX_RECTS as u32 {
            r.add(Rect::new(i * 10, i * 10, 2, 2));
        }
        assert_eq!(r.rects(), &[Rect::new(0, 0, MAX_RECTS as u32 * 10 + 2, MAX_RECTS as u32 * 10 + 2)]);
    }

    #[test]
    fn put_copies_rows_clips_and_forces_alpha() {
        let mut fb = Framebuffer::new(4, 3);
        // A 2x2 source placed at (3, 2): only its top-left pixel fits.
        let src = [1, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0];
        let written = fb.put(Rect::new(3, 2, 2, 2), &src, 8, 3, 2);
        assert_eq!(written, Rect::new(3, 2, 1, 1));
        let at = (2 * 4 + 3) * 4;
        assert_eq!(&fb.data[at..at + 4], &[1, 2, 3, 255]);
        // Source given as a whole frame (stride of the full width).
        let full: Vec<u8> = (0..4 * 3 * 4).map(|i| i as u8).collect();
        fb.put(Rect::new(1, 1, 2, 1), &full, 16, 0, 0);
        let at = (4 + 1) * 4;
        assert_eq!(&fb.data[at..at + 8], &[20, 21, 22, 255, 24, 25, 26, 255]);
    }

    #[test]
    fn copy_within_handles_overlap_downwards() {
        let mut fb = Framebuffer::new(1, 4);
        for y in 0..4u8 {
            fb.data[y as usize * 4] = y + 1;
        }
        fb.copy_within(Rect::new(0, 0, 1, 3), 0, 1);
        let col: Vec<u8> = (0..4).map(|y| fb.data[y * 4]).collect();
        assert_eq!(col, vec![1, 1, 2, 3]);
        fb.copy_within(Rect::new(0, 1, 1, 3), 0, 0);
        let col: Vec<u8> = (0..4).map(|y| fb.data[y * 4]).collect();
        assert_eq!(col, vec![1, 2, 3, 3]);
    }

    #[test]
    fn batch_encoding_layout() {
        let mut fb = Framebuffer::new(2, 2);
        fb.put(Rect::new(0, 0, 2, 2), &[9; 16], 8, 0, 0);
        let msg = encode_batch(&fb, 7, &[Rect::new(1, 0, 1, 2)]);
        assert_eq!(msg[0], MSG_BATCH);
        assert_eq!(u32::from_le_bytes(msg[1..5].try_into().unwrap()), 7);
        assert_eq!(u16::from_le_bytes([msg[5], msg[6]]), 1);
        assert_eq!(&msg[7..15], &[1, 0, 0, 0, 1, 0, 2, 0]);
        assert_eq!(&msg[15..], &[9, 9, 9, 255, 9, 9, 9, 255]);
    }

    #[test]
    fn shared_batch_fallback_replaces_the_surface_and_rejects_stale_acks() {
        struct Missing(Collect, AtomicBool);
        impl FrameSink for Missing {
            fn send(&self, frame: Vec<u8>) -> bool { self.0.send(frame) }
            fn owner(&self) -> Option<&str> { Some("main") }
            fn buffer_ready(&self, id: u32) -> bool { id == 12 }
            fn buffer_lost(&self, id: u32, seq: u32) -> bool {
                id == 12 && seq == 1 && !self.1.swap(true, Ordering::Relaxed)
            }
        }
        let outbox = Collect::default();
        let frames = FrameOut::new(Box::new(Missing(outbox.clone(), AtomicBool::new(false))));
        assert!(frames.buffer_ready("main", 12));
        assert!(!frames.buffer_ready("other", 12));
        frames.resize(2, 1);
        frames.put(Rect::new(0, 0, 1, 1), &[1, 2, 3, 0], 4, 0, 0);
        frames.flush();
        frames.put(Rect::new(1, 0, 1, 1), &[4, 5, 6, 0], 4, 1, 0);
        frames.flush();
        frames.buffer_lost(11, 1);
        assert_eq!(frames.issued(), 2);
        frames.buffer_lost(12, 1);
        frames.buffer_lost(12, 1);
        assert_eq!(frames.issued(), 3);
        let messages = outbox.0.lock().unwrap();
        assert_eq!(&messages.last().unwrap()[15..], &[1, 2, 3, 255, 4, 5, 6, 255]);
        drop(messages);
        frames.ack(2);
        assert!(!frames.painted());
        frames.ack(3);
        assert!(frames.painted());
    }

    #[test]
    fn present_merges_scan_lines_and_resize_discards_unsent_pixels() {
        let sink = Collect::default();
        let out = FrameOut::new(Box::new(sink.clone()));
        out.resize(2, 2);
        let lines = vec![Rect::new(0, 0, 2, 1), Rect::new(0, 1, 2, 1)];
        out.present(lines.clone(), &[7; 16], 8);
        assert_eq!(sink.kinds(), vec![MSG_RESIZE, MSG_BATCH]);
        assert_eq!(&sink.0.lock().unwrap()[1][5..15], &[1, 0, 0, 0, 0, 0, 2, 0, 2, 0]);
        out.present(lines.clone(), &[8; 16], 8);
        out.present(lines, &[9; 16], 8); // window full: still pending
        out.resize(1, 1);
        out.ack(2);
        assert_eq!(sink.kinds(), vec![MSG_RESIZE, MSG_BATCH, MSG_BATCH, MSG_RESIZE]);
    }

    #[test]
    fn flow_control_holds_updates_until_acked() {
        let sink = Collect::default();
        let out = FrameOut::new(Box::new(sink.clone()));
        out.resize(8, 8);
        assert_eq!(sink.kinds(), vec![MSG_RESIZE]);
        out.present(vec![Rect::new(0, 0, 8, 8)], &[0; 8 * 8 * 4], 8 * 4); // actual batch #1
        let px = [1u8; 4];
        out.put(Rect::new(0, 0, 1, 1), &px, 4, 0, 0);
        out.flush(); // batch #2: window now full
        out.put(Rect::new(5, 5, 1, 1), &px, 4, 5, 5);
        out.flush();
        out.put(Rect::new(6, 5, 1, 1), &px, 4, 6, 5);
        out.flush();
        assert_eq!(sink.kinds().len(), 3, "held back while two batches are in flight");
        assert_eq!(out.in_flight(), 2);
        out.ack(1); // releases one merged batch with both pending pixels
        let frames = sink.0.lock().unwrap().clone();
        assert_eq!(frames.len(), 4);
        let last = &frames[3];
        assert_eq!(u16::from_le_bytes([last[5], last[6]]), 1, "the two pixels were merged");
        assert_eq!(&last[7..15], &[5, 0, 5, 0, 2, 0, 1, 0]);
        // A stale or bogus ack changes nothing.
        out.ack(1);
        out.ack(99);
        assert_eq!(out.in_flight(), 2);
    }

    #[test]
    fn snapshot_has_latest_pixels_even_when_the_pane_is_behind() {
        let sink = Collect::default();
        let out = FrameOut::new(Box::new(sink.clone()));
        assert!(out.snapshot(None).is_none());
        out.resize(4, 2);
        assert_eq!(out.generation(), 1);
        assert_eq!(out.version(), 0);
        for _ in 0..WINDOW {
            out.put(Rect::new(0, 0, 1, 1), &[1, 2, 3, 0], 4, 0, 0);
            out.flush();
        }
        // The pane acknowledges nothing: further pixels are held back, but still land.
        out.put(Rect::new(3, 1, 1, 1), &[9, 8, 7, 0], 4, 3, 1);
        out.flush();
        assert_eq!(out.in_flight(), WINDOW);
        assert_eq!(out.version(), u64::from(WINDOW) + 1);
        let all = out.snapshot(None).unwrap();
        assert_eq!((all.width, all.height), (4, 2));
        assert_eq!(&all.rgba[..4], &[1, 2, 3, 0xFF]);
        assert_eq!(&all.rgba[28..32], &[9, 8, 7, 0xFF]);
        let part = out.snapshot(Some(Rect::new(3, 1, 10, 10))).unwrap();
        assert_eq!((part.width, part.height), (1, 1));
        assert_eq!(part.rgba, vec![9, 8, 7, 0xFF]);
        // Empty writes are not changes; a new size is a new generation.
        out.put(Rect::new(10, 10, 1, 1), &[0; 4], 4, 10, 10);
        assert_eq!(out.version(), u64::from(WINDOW) + 1);
        out.resize(8, 8);
        assert_eq!(out.generation(), 2);
    }
}
