//! CPU-side BGRA backing store shared by the AVC and bitmap paths. A stalled
//! consumer only retains current pixels and dirty tiles, never a frame FIFO.
pub(crate) mod cursor;
mod dxgi;
pub(super) mod gdi;
#[cfg(any(test, feature = "test-pattern"))]
pub(crate) mod pattern;
mod scale;

use std::time::Duration;

use anyhow::Result;
use ironrdp_egfx::server::MixedTilePayload;
use ironrdp_graphics::clearcodec::ClearCodecEncoder;
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_server::{BitmapUpdate, DesktopSize, DisplayUpdate, PixelFormat};

use crate::win::{Geometry, Projection};

const TILE: usize = 64;

pub(crate) struct Frame {
    pub size: DesktopSize,
    pub pixels: Vec<u8>,
    pub stride: usize,
    cols: usize,
    tiles: Vec<bool>,
    next: usize,
    // Keep exact changed bounds while only a few tiles have changed. Large
    // motion takes the AVC path and needn't calculate per-pixel differences.
    small: Option<Vec<(usize, ExclusiveRectangle)>>,
}

impl Frame {
    pub fn new(size: DesktopSize) -> Self {
        let cols = usize::from(size.width).div_ceil(TILE);
        let rows = usize::from(size.height).div_ceil(TILE);
        let stride = usize::from(size.width) * 4;
        Self {
            size,
            pixels: vec![0; stride * usize::from(size.height)],
            stride,
            cols,
            tiles: vec![true; cols * rows],
            next: 0,
            small: None,
        }
    }

    pub fn dirty(&self) -> bool {
        self.tiles.contains(&true)
    }

    /// Count changed source tiles, not the area between distant small edits.
    pub fn large_change(&self) -> bool {
        self.tiles.iter().filter(|&&tile| tile).count() * 5 >= self.tiles.len()
    }

    /// AVC still encodes the complete picture. Mark just the changed
    /// source tiles for compositing so a video window does not repaint an
    /// otherwise idle ultrawide desktop. Idle refinement has no dirty tiles.
    pub fn damage_bounds(&self) -> Option<ExclusiveRectangle> {
        let first = self.tiles.iter().position(|&t| t)?;
        let last = self.tiles.iter().rposition(|&t| t)?;
        let (top, bottom) = (first / self.cols, last / self.cols);
        let (mut left, mut right) = (self.cols, 0);
        for row in self.tiles[top * self.cols..(bottom + 1) * self.cols].chunks_exact(self.cols) {
            if let Some(x) = row.iter().position(|&t| t) {
                left = left.min(x);
                right = right.max(row.iter().rposition(|&t| t).unwrap() + 1);
                if left == 0 && right == self.cols {
                    break;
                }
            }
        }
        Some(ExclusiveRectangle {
            left: (left * TILE) as u16,
            top: (top * TILE) as u16,
            right: (right * TILE).min(self.size.width as usize) as u16,
            bottom: ((bottom + 1) * TILE).min(self.size.height as usize) as u16,
        })
    }

    pub fn invalidate(&mut self) {
        self.tiles.fill(true);
        self.small = None;
    }

    pub fn clear(&mut self) {
        self.tiles.fill(false);
        self.small.get_or_insert_with(Vec::new).clear();
    }

    fn update(&mut self, source: &[u8]) {
        for (y, row) in source.chunks_exact(self.stride).enumerate() {
            self.update_span(0, y, row);
        }
    }

    fn update_span(&mut self, x: usize, y: usize, bytes: &[u8]) {
        let start = y * self.stride + x * 4;
        let line = &mut self.pixels[start..start + bytes.len()];
        if line == bytes {
            return;
        }
        let mut off = 0;
        while off < bytes.len() {
            let col = (x + off / 4) / TILE;
            let end = bytes.len().min(((col + 1) * TILE - x) * 4);
            if line[off..end] != bytes[off..end] {
                let tile = y / TILE * self.cols + col;
                self.tiles[tile] = true;
                if let Some(rects) = &mut self.small {
                    let old = &line[off..end];
                    let new = &bytes[off..end];
                    let left = old.iter().zip(new).position(|(a, b)| a != b).unwrap();
                    let right = old.iter().zip(new).rposition(|(a, b)| a != b).unwrap();
                    let x0 = (x + (off + left) / 4) as u16;
                    let x1 = (x + (off + right) / 4 + 1) as u16;
                    let top = y as u16;
                    if let Some((_, rect)) = rects.iter_mut().find(|(id, _)| *id == tile) {
                        rect.left = rect.left.min(x0);
                        rect.right = rect.right.max(x1);
                        rect.top = rect.top.min(top);
                        rect.bottom = rect.bottom.max(top + 1);
                    } else if rects.len() < 8 {
                        rects.push((
                            tile,
                            ExclusiveRectangle {
                                left: x0,
                                top,
                                right: x1,
                                bottom: top + 1,
                            },
                        ));
                    } else {
                        self.small = None;
                    }
                }
                line[off..end].copy_from_slice(&bytes[off..end]);
            }
            off = end;
        }
    }

    /// A blinking caret, typed characters and small status changes can be
    /// sent losslessly without re-encoding or repainting the whole desktop.
    pub fn sparse(&self, kbps: u32) -> bool {
        let Some(rects) = &self.small else {
            return false;
        };
        let pixels: usize = rects
            .iter()
            .map(|(_, r)| usize::from(r.right - r.left) * usize::from(r.bottom - r.top))
            .sum();
        // At most about 50 ms of raw pixels, with room for a single caret
        // on very slow links. No speculative encodes: ClearCodec is stateful.
        pixels != 0 && pixels <= (kbps as usize * 125 / 80).clamp(256, 8192)
    }

    pub fn lossless(&self, encoder: &mut ClearCodecEncoder) -> (Vec<MixedTilePayload>, usize) {
        let mut bytes = 0;
        let mut tiles = Vec::new();
        for (_, r) in self.small.as_deref().unwrap_or_default() {
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            let mut bgra = Vec::with_capacity(usize::from(width) * usize::from(height) * 4);
            for row in r.top..r.bottom {
                let start = usize::from(row) * self.stride + usize::from(r.left) * 4;
                bgra.extend_from_slice(&self.pixels[start..start + usize::from(width) * 4]);
            }
            let bitmap_data = encoder.encode(&bgra, width, height);
            bytes += bitmap_data.len();
            tiles.push(MixedTilePayload::ClearCodec {
                destination: r.clone(),
                bitmap_data,
            });
        }
        (tiles, bytes)
    }

    /// Return a horizontal strip of changed tiles. Bound each update to avoid
    /// monopolizing the stream on a busy, high-resolution desktop. Round-robin
    /// start keeps the bottom of the screen from starving during scrolling.
    pub fn bitmap(&mut self) -> Option<DisplayUpdate> {
        let index = self.tiles[self.next..]
            .iter()
            .position(|v| *v)
            .map(|offset| self.next + offset)
            .or_else(|| self.tiles[..self.next].iter().position(|v| *v))?;
        let mut end = index + 1;
        while end < self.tiles.len() && end % self.cols != 0 && self.tiles[end] && end - index < 16
        {
            end += 1;
        }
        self.tiles[index..end].fill(false);
        self.next = end % self.tiles.len();
        let x = index % self.cols * TILE;
        let y = index / self.cols * TILE;
        let width = ((end - index) * TILE).min(usize::from(self.size.width) - x);
        let height = TILE.min(usize::from(self.size.height) - y);
        let stride = width * 4;
        let mut bytes = Vec::with_capacity(stride * height);
        for row in y..y + height {
            let pos = row * self.stride + x * 4;
            bytes.extend_from_slice(&self.pixels[pos..pos + stride]);
        }
        Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x: x as u16,
            y: y as u16,
            width: (width as u16).try_into().unwrap(),
            height: (height as u16).try_into().unwrap(),
            stride: stride.try_into().unwrap(),
            format: PixelFormat::BgrX32,
            data: bytes.into(),
        }))
    }
}

enum Backend {
    Duplication(dxgi::Outputs),
    Desktop(gdi::Dib),
    #[cfg(any(test, feature = "test-pattern"))]
    Pattern(pattern::TestPattern),
}

pub(crate) struct Capture {
    geo: Geometry,
    backend: Backend,
    scaler: Option<scale::Scaler>,
}

impl Capture {
    /// Change only the outbound projection. Reuse the source backing store
    /// even when the physical desktop hasn't changed since the last frame.
    pub fn reproject(&mut self, frame: &mut Frame, next: Projection) {
        let mut original = match self.scaler.take() {
            Some(scaler) => scaler.original,
            None => std::mem::replace(frame, Frame::new(next.view)),
        };
        original.invalidate();
        if next.source.size() == next.view {
            *frame = original;
        } else {
            if frame.size != next.view {
                *frame = Frame::new(next.view);
            }
            frame.invalidate();
            self.scaler = Some(scale::Scaler::from_frame(next, original));
        }
    }
    pub fn new(projection: Projection, synthetic: bool) -> Result<Self> {
        let geo = projection.source;
        let scaler = (geo.size() != projection.view).then(|| scale::Scaler::new(projection));
        if synthetic {
            #[cfg(any(test, feature = "test-pattern"))]
            return Ok(Self {
                geo,
                backend: Backend::Pattern(pattern::TestPattern::new(geo.width == 3440)?),
                scaler,
            });
            #[cfg(not(any(test, feature = "test-pattern")))]
            anyhow::bail!("未启用测试画面");
        }
        let backend = match dxgi::Outputs::new(geo) {
            Ok(outputs) => Backend::Duplication(outputs),
            Err(_) => Backend::Desktop(gdi::Dib::new(geo.size().width, geo.size().height)?),
        };
        Ok(Self {
            geo,
            backend,
            scaler,
        })
    }

    pub fn poll(&mut self, output: &mut Frame, _elapsed: Duration) -> Result<()> {
        let frame = match &mut self.scaler {
            Some(scaler) => &mut scaler.original,
            None => &mut *output,
        };
        match &mut self.backend {
            #[cfg(any(test, feature = "test-pattern"))]
            Backend::Pattern(pattern) => {
                let pixels = pattern.frame(_elapsed);
                if self.geo.width != 640 {
                    frame.update(pixels);
                } else {
                    // Three synthetic 640x1080 screens share the 1920-wide
                    // fixture. Copy only the selected strip. Mark its first
                    // tile by ID so integration tests can identify the
                    // decoded frame after same-size switches.
                    let offset = (self.geo.x + 640) as usize * 4;
                    let color = match self.geo.x {
                        -640 => [0, 0, 235, 255],
                        0 => [0, 235, 0, 255],
                        _ => [235, 0, 0, 255],
                    };
                    let tile = color.repeat(64);
                    for (y, row) in pixels.chunks_exact(1920 * 4).enumerate() {
                        let selected = &row[offset..offset + frame.stride];
                        if y < 64 {
                            frame.update_span(0, y, &tile);
                            frame.update_span(64, y, &selected[256..]);
                        } else {
                            frame.update_span(0, y, selected);
                        }
                    }
                }
            }
            Backend::Desktop(gdi) => gdi.capture(self.geo, frame)?,
            Backend::Duplication(dxgi) => {
                if dxgi.capture(frame).is_err() {
                    // Duplication is also revoked when Windows leaves the
                    // unlocked desktop. Don't try GDI in that case.
                    anyhow::ensure!(crate::win::interactive(), "桌面已锁定或切换");
                    let mut gdi = gdi::Dib::new(frame.size.width, frame.size.height)?;
                    gdi.capture(self.geo, frame)?;
                    self.backend = Backend::Desktop(gdi);
                }
            }
        }
        if let Some(scaler) = &mut self.scaler {
            scaler.apply(output);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avc_damage_includes_separate_tiles_and_clips_padded_edges() {
        let mut frame = Frame::new(DesktopSize { width: 644, height: 482 });
        let bounds = |f: &Frame| f.damage_bounds().map(|r| (r.left, r.top, r.right, r.bottom));
        assert_eq!(bounds(&frame), Some((0, 0, 644, 482)));
        frame.clear();
        assert_eq!(bounds(&frame), None);
        frame.update_span(643, 481, &[1; 4]);
        assert_eq!(bounds(&frame), Some((640, 448, 644, 482)));
        frame.update_span(300, 203, &[2; 4]);
        assert_eq!(bounds(&frame), Some((256, 192, 644, 482)));
        frame.update_span(192, 384, &[2; 4]);
        assert_eq!(bounds(&frame), Some((192, 192, 644, 482)));
        frame.invalidate();
        assert_eq!(bounds(&frame), Some((0, 0, 644, 482)));
    }

    #[test]
    fn disconnected_carets_use_small_lossless_regions() {
        let mut frame = Frame::new(DesktopSize {
            width: 1920,
            height: 1080,
        });
        frame.clear();
        for y in 80..100 {
            frame.update_span(67, y, &[0xEE; 8]);
            frame.update_span(1882, y + 576, &[0x33; 4]);
        }
        assert!(frame.sparse(256));
        let (tiles, bytes) = frame.lossless(&mut ClearCodecEncoder::new());
        assert_eq!(tiles.len(), 2);
        assert!(bytes < 128);
        let mut decoder = ironrdp_graphics::clearcodec::ClearCodecDecoder::new();
        for tile in tiles {
            let MixedTilePayload::ClearCodec {
                destination: r,
                bitmap_data,
            } = tile
            else {
                panic!()
            };
            let decoded = decoder
                .decode(&bitmap_data, r.right - r.left, r.bottom - r.top)
                .unwrap();
            let color = if r.left == 67 { 0xEE } else { 0x33 };
            assert!(decoded
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p == &[color, color, color, 255]));
        }
        frame.update_span(0, 300, &[1; 1920 * 4]);
        assert!(!frame.sparse(50_000));
    }

    #[test]
    #[ignore = "read-only smoke test of the current, unlocked Windows desktop"]
    fn interactive_capture_sources() -> Result<()> {
        if std::env::var("NEXTERM_DESKTOP_CAPTURE_SMOKE").as_deref() != Ok("1") {
            return Ok(());
        }
        let _dpi = crate::win::PhysicalPixels::enter()?;
        anyhow::ensure!(crate::win::interactive(), "no unlocked interactive desktop");
        let geo = Geometry::current()?;
        let size = geo.size();
        let mut frame = Frame::new(size);
        let mut dib = gdi::Dib::new(size.width, size.height)?;
        frame.clear();
        dib.capture(geo, &mut frame)?;
        anyhow::ensure!(frame.dirty(), "GDI did not supply an image");
        eprintln!("GDI captured {}x{} in memory", size.width, size.height);
        let mut duplication = dxgi::Outputs::new(geo)?;
        frame.pixels.fill(0);
        frame.clear();
        duplication.capture(&mut frame)?;
        anyhow::ensure!(frame.dirty(), "DXGI did not supply an image");
        eprintln!("DXGI captured {}x{} in memory", size.width, size.height);
        frame.clear();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(75));
            anyhow::ensure!(crate::win::interactive(), "desktop no longer active");
            duplication.capture(&mut frame)?;
            if frame.dirty() {
                break;
            }
        }
        eprintln!("DXGI detected changes during sample: {}", frame.dirty());
        Ok(())
    }

    #[test]
    fn disconnected_damage_stays_separate_and_padded_edges_are_sent() {
        let mut frame = Frame::new(DesktopSize {
            width: 644,
            height: 482,
        });
        frame.clear();
        frame.update_span(0, 0, &[1; 8]);
        frame.update_span(643, 481, &[2; 4]);
        let Some(DisplayUpdate::Bitmap(first)) = frame.bitmap() else {
            panic!()
        };
        assert_eq!(
            (first.x, first.y, first.width.get(), first.height.get()),
            (0, 0, 64, 64)
        );
        let Some(DisplayUpdate::Bitmap(last)) = frame.bitmap() else {
            panic!()
        };
        assert_eq!(
            (last.x, last.y, last.width.get(), last.height.get()),
            (640, 448, 4, 34)
        );
        assert_eq!(last.data.last(), Some(&2));
        assert!(!frame.dirty());
        frame.update_span(643, 481, &[2; 4]);
        assert!(!frame.dirty());
    }
}
