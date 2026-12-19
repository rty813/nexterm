//! GDI fallback for virtual monitors and systems without desktop duplication.
use anyhow::{ensure, Result};
use windows::Win32::Graphics::Gdi::*;

use super::Frame;
use crate::win::Geometry;

/// Top-down DIB selected into a memory DC. Thread-confined, including Drop.
pub(crate) struct Dib {
    pub dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}

impl Dib {
    pub fn new(width: u16, height: u16) -> Result<Self> {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width.into(),
                biHeight: -i32::from(height),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the DC and DIB created here are owned by this object.
        // Construction failures release any previously acquired object.
        unsafe {
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let dc = CreateCompatibleDC(None);
            let original = SelectObject(dc, bitmap.into());
            if dc.is_invalid() || original.is_invalid() || bits.is_null() {
                let _ = DeleteDC(dc);
                let _ = DeleteObject(bitmap.into());
                anyhow::bail!("无法创建桌面像素缓冲区");
            }
            let len = usize::from(width) * usize::from(height) * 4;
            // Also initialize padding beyond the physical monitor edges.
            std::ptr::write_bytes(bits.cast::<u8>(), 0, len);
            Ok(Self {
                dc,
                bitmap,
                original,
                bits: bits.cast(),
                len,
            })
        }
    }

    pub fn pixels(&mut self) -> Result<&[u8]> {
        // SAFETY: flush writes before reading; 32-bit DIB rows need no
        // padding. The mutable borrow prevents drawing while this slice lives.
        unsafe {
            ensure!(GdiFlush().as_bool(), "无法读取 GDI 桌面");
            Ok(std::slice::from_raw_parts(self.bits, self.len))
        }
    }

    pub fn capture(&mut self, geo: Geometry, frame: &mut Frame) -> Result<()> {
        unsafe {
            let screen = GetDC(None);
            ensure!(!screen.is_invalid(), "无法读取当前桌面");
            let result = BitBlt(
                self.dc,
                0,
                0,
                geo.width.into(),
                geo.height.into(),
                Some(screen),
                geo.x,
                geo.y,
                SRCCOPY | CAPTUREBLT,
            );
            ReleaseDC(None, screen);
            result?;
        }
        frame.update(self.pixels()?);
        Ok(())
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.original);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
