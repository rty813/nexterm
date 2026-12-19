//! Send shapes over the RDP pointer channel. The client moves its own cursor
//! locally, so motion doesn't require a video frame or a network round trip.
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use ironrdp_server::{DisplayUpdate, RGBAPointer};
use tokio::sync::mpsc::Sender;
use windows::{
    core::Owned,
    Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*},
};

use super::gdi::Dib;
use crate::Gate;

pub(crate) struct Cursor {
    due: Instant,
    previous: Option<HCURSOR>,
    arrow: Option<HCURSOR>,
    cache: Vec<RGBAPointer>,
    slots: u16,
    next: u16,
}

impl Cursor {
    pub fn new(gate: &Gate, view_only: bool, slots: u16) -> Option<Self> {
        if view_only || gate.synthetic || slots == 0 || !gate.allowed() {
            return None;
        }
        Some(Self {
            due: Instant::now(),
            previous: None,
            // Shared system handle. Never destroy it or any GetCursorInfo handle.
            arrow: unsafe { LoadCursorW(None, IDC_ARROW) }.ok(),
            cache: Vec::new(),
            slots: slots.min(16),
            next: 0,
        })
    }

    pub fn poll(&mut self, now: Instant, gate: &Gate, output: &Sender<DisplayUpdate>) {
        if now < self.due || !gate.presented() {
            return;
        }
        self.due = now + Duration::from_millis(40);
        let Ok(permit) = output.try_reserve() else {
            return;
        };
        let mut info = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if !gate.allowed() || unsafe { GetCursorInfo(&mut info) }.is_err() {
            return;
        }
        let cursor = if info.flags == CURSOR_SHOWING {
            info.hCursor
        } else {
            HCURSOR::default()
        };
        if self.previous == Some(cursor) {
            return;
        }
        let update = if cursor.is_invalid() {
            DisplayUpdate::HidePointer
        } else if self.arrow == Some(cursor) {
            DisplayUpdate::DefaultPointer
        } else {
            match render(cursor) {
                Ok(shape) => self.cached(shape),
                Err(_) => DisplayUpdate::DefaultPointer,
            }
        };
        if gate.allowed() {
            self.previous = Some(cursor);
            permit.send(update);
        }
    }

    fn cached(&mut self, mut shape: RGBAPointer) -> DisplayUpdate {
        // Compare the shape, not the Windows handle. Handles can be reused.
        if let Some(known) = self.cache.iter().find(|p| {
            p.hot_x == shape.hot_x
                && p.hot_y == shape.hot_y
                && p.width == shape.width
                && p.height == shape.height
                && p.data == shape.data
        }) {
            return DisplayUpdate::CachedPointer(known.cache_index);
        }
        shape.cache_index = self.next;
        if self.cache.len() > usize::from(self.next) {
            self.cache[usize::from(self.next)] = shape.clone();
        } else {
            self.cache.push(shape.clone());
        }
        self.next = (self.next + 1) % self.slots;
        DisplayUpdate::RGBAPointer(shape)
    }
}

// The client renders in local CSS pixels, independent of the transmitted
// monitor projection. Keep high-DPI cursors within the base RDP 32px limit
// and scale both the shape and the click hotspot together.
fn dimensions(w: i32, h: i32, x: u32, y: u32) -> Result<(u16, u16, u16, u16)> {
    ensure!(
        (1..=4096).contains(&w) && (1..=4096).contains(&h),
        "invalid cursor dimensions"
    );
    let (w, h) = (w as u32, h as u32);
    ensure!(x < w && y < h, "invalid cursor hotspot");
    let longest = w.max(h).max(32);
    let fit = |v: u32| ((v * 32 + longest / 2) / longest).max(1);
    let hotspot = |p: u32, size: u32| ((2 * p + 1) * fit(size) / (2 * size)) as u16;
    Ok((fit(w) as u16, fit(h) as u16, hotspot(x, w), hotspot(y, h)))
}

fn render(cursor: HCURSOR) -> Result<RGBAPointer> {
    // SAFETY: CopyIcon owns a stable copy. GetIconInfo returns two caller-
    // owned bitmaps (one for monochrome). Owned drops them on all paths.
    unsafe {
        let icon = Owned::new(CopyIcon(cursor.into())?);
        let mut info = ICONINFO::default();
        GetIconInfo(*icon, &mut info)?;
        let mask = Owned::new(info.hbmMask);
        let color = Owned::new(info.hbmColor);
        let mono = color.is_invalid();
        let image = if mono { *mask } else { *color };
        let mut bitmap = BITMAP::default();
        let len = std::mem::size_of::<BITMAP>() as i32;
        ensure!(
            GetObjectW(
                image.into(),
                len,
                Some(std::ptr::addr_of_mut!(bitmap).cast())
            ) == len,
            "cursor bitmap"
        );
        // Monochrome hbmMask stores the AND and XOR masks stacked vertically.
        let h = if mono {
            bitmap.bmHeight / 2
        } else {
            bitmap.bmHeight
        };
        let (width, height, hot_x, hot_y) =
            dimensions(bitmap.bmWidth, h, info.xHotspot, info.yHotspot)?;
        let mut black = Dib::new(width, height)?;
        let mut white = Dib::new(width, height)?;
        let (w, h) = (i32::from(width), i32::from(height));
        ensure!(
            PatBlt(white.dc, 0, 0, w, h, WHITENESS).as_bool(),
            "cursor background"
        );
        for dc in [black.dc, white.dc] {
            DrawIconEx(dc, 0, 0, *icon, w, h, 0, None, DI_NORMAL)?;
        }
        Ok(RGBAPointer {
            cache_index: 0,
            width,
            height,
            hot_x,
            hot_y,
            data: xor_mask(black.pixels()?, white.pixels()?, width),
        })
    }
}

// Draw over two backgrounds to recover straight alpha even for legacy
// mask-based pointers. IronRDP's New Pointer Update sends bottom-up BGRA.
fn xor_mask(black: &[u8], white: &[u8], width: u16) -> Vec<u8> {
    let stride = usize::from(width) * 4;
    let mut out = Vec::with_capacity(black.len());
    for (y, (dark, light)) in black
        .chunks_exact(stride)
        .zip(white.chunks_exact(stride))
        .rev()
        .enumerate()
    {
        for (x, (b, w)) in dark
            .as_chunks::<4>()
            .0
            .iter()
            .zip(light.as_chunks::<4>().0)
            .enumerate()
        {
            if w[0] < b[0] {
                // CSS has no destination inversion. A monochrome checker
                // remains legible on either light or dark backgrounds.
                let bit = if (x + y) % 2 == 0 { 255 } else { 0 };
                out.extend_from_slice(&[bit, bit, bit, 255]);
            } else {
                let a = 255 - (w[0] - b[0]);
                let straight = |v: u8| {
                    let d = u16::from(a.max(1));
                    ((u16::from(v) * 255 + d / 2) / d).min(255) as u8
                };
                out.extend_from_slice(&[straight(b[0]), straight(b[1]), straight(b[2]), a]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_graphics::pointer::{DecodedPointer, PointerBitmapTarget};
    use ironrdp_pdu::pointer::{ColorPointerAttribute, Point16, PointerAttribute};

    #[test]
    fn high_dpi_scales_the_hotspot_with_the_cursor() {
        assert_eq!(dimensions(96, 48, 48, 24).unwrap(), (32, 16, 16, 8));
        assert_eq!(dimensions(48, 96, 47, 95).unwrap(), (16, 32, 15, 31));
        assert_eq!(dimensions(192, 192, 0, 0).unwrap(), (32, 32, 0, 0));
        assert_eq!(dimensions(24, 18, 13, 15).unwrap(), (24, 18, 13, 15));
        assert!(dimensions(0, 32, 0, 0).is_err());
        assert!(dimensions(32, 32, 32, 0).is_err());
    }

    #[test]
    fn client_decodes_cursor_orientation_colors_and_alpha() {
        let xor = xor_mask(
            &[0, 0, 255, 0, 0, 0, 0, 0, 128, 0, 0, 0, 255, 255, 255, 0],
            &[0, 0, 255, 0, 255, 255, 255, 0, 255, 127, 127, 0, 0, 0, 0, 0],
            2,
        );
        let pointer = PointerAttribute {
            xor_bpp: 32,
            color_pointer: ColorPointerAttribute {
                cache_index: 1,
                hot_spot: Point16 { x: 0, y: 1 },
                width: 2,
                height: 2,
                xor_mask: &xor,
                and_mask: &[0, 0, 0x40, 0],
            },
        };
        let decoded =
            DecodedPointer::decode_pointer_attribute(&pointer, PointerBitmapTarget::Accelerated)
                .unwrap();
        assert_eq!((decoded.hotspot_x, decoded.hotspot_y), (0, 1));
        assert_eq!(
            decoded.bitmap_data,
            [255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255, 128, 0, 0, 0, 255]
        );
    }

    #[test]
    fn cursor_access_is_disabled_for_unapproved_and_synthetic_sessions() {
        let mut gate = Gate {
            projection_epoch: Default::default(),
            priority: Default::default(),
            authenticated: false.into(),
            started: true.into(),
            synthetic: false,
            viewport: Default::default(),
        };
        assert!(Cursor::new(&gate, false, 1).is_none());
        gate.authenticated = true.into();
        assert!(Cursor::new(&gate, true, 1).is_none());
        assert!(Cursor::new(&gate, false, 0).is_none());
        gate.synthetic = true;
        assert!(Cursor::new(&gate, false, 1).is_none());
    }

    #[test]
    fn stock_cursors_render_and_reuse_only_negotiated_slots() -> Result<()> {
        // Load standard resources, never read or change the user's cursor.
        let arrow = render(unsafe { LoadCursorW(None, IDC_ARROW)? })?;
        let beam = render(unsafe { LoadCursorW(None, IDC_IBEAM)? })?;
        for shape in [&arrow, &beam] {
            assert!(shape.width <= 32 && shape.height <= 32);
            assert!(shape.hot_x < shape.width && shape.hot_y < shape.height);
            assert!(shape.data.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            assert!(shape.data.as_chunks::<4>().0.iter().any(|p| p[3] == 0));
        }
        let mut state = Cursor {
            due: Instant::now(),
            previous: None,
            arrow: None,
            cache: Vec::new(),
            slots: 1,
            next: 0,
        };
        assert!(matches!(
            state.cached(arrow.clone()),
            DisplayUpdate::RGBAPointer(_)
        ));
        assert!(matches!(
            state.cached(arrow.clone()),
            DisplayUpdate::CachedPointer(0)
        ));
        assert!(matches!(state.cached(beam), DisplayUpdate::RGBAPointer(_)));
        assert!(matches!(state.cached(arrow), DisplayUpdate::RGBAPointer(_)));
        assert_eq!(state.cache.len(), 1);
        Ok(())
    }
}
