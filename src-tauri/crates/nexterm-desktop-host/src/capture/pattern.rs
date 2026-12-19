//! Deterministic visual fixture for offline bandwidth comparisons.
//! Render text to a memory-only DIB. No desktop read or user input.
use std::time::Duration;

use anyhow::{ensure, Result};
use windows::{
    core::w,
    Win32::{Foundation::COLORREF, Graphics::Gdi::*},
};

use super::gdi::Dib;
use crate::win::PhysicalPixels;

const WIDTH: u16 = 1920;
const HEIGHT: u16 = 1080;
const ROWS: u16 = HEIGHT + 8 * 440;

pub struct TestPattern {
    pixels: Vec<u8>,
    width: u16,
    height: u16,
}

impl TestPattern {
    pub fn new(wide: bool) -> Result<Self> {
        if wide {
            let (width, height) = (3440, 1440);
            let mut pixels = Vec::with_capacity(usize::from(width) * usize::from(height) * 8);
            for y in 0..height {
                for x in 0..width {
                    let band = ((x / 59) ^ (y / 41)) as u8;
                    pixels.extend_from_slice(&[
                        (u32::from(x) + u32::from(y) / 2) as u8,
                        (u32::from(x) / 3 + u32::from(y)) as u8,
                        band.wrapping_mul(23), 255,
                    ]);
                }
            }
            pixels.extend_from_within(..);
            return Ok(Self { pixels, width, height });
        }
        let _dpi = PhysicalPixels::enter()?;
        let mut dib = Dib::new(WIDTH, ROWS)?;
        let messages = [
            "接收传感器数据",
            "采样队列已更新",
            "设备状态同步完成",
            "网络延迟较高",
            "位置更新成功",
            "处理任务已完成",
            "数据已缓存",
        ];
        // SAFETY: all selected objects are restored before releasing our font.
        // The DIB lives until all text output is complete.
        unsafe {
            let font = CreateFontW(
                -18,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Microsoft YaHei"),
            );
            ensure!(!font.is_invalid(), "无法加载测试字体");
            let old = SelectObject(dib.dc, font.into());
            let background = COLORREF(0x00221710);
            SetBkColor(dib.dc, background);
            let brush = CreateSolidBrush(background);
            let rect = windows::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: WIDTH.into(),
                bottom: ROWS.into(),
            };
            let mut ok = FillRect(dib.dc, &rect, brush) != 0;
            let _ = DeleteObject(brush.into());
            for i in 0..usize::from(ROWS).div_ceil(27) {
                let warn = i % 7 == 3;
                let status = if warn { "WARN" } else { "INFO" };
                let text = format!(
                    "15:{:02}:{:02}.{:03}      {status}      node-{:02}       {:<12}      id={i:04}       rate={:02}.{:02}       delta={:03} ms       rx={:04} KiB       tx={:04} KiB       p50={:03} ms       p95={:03} ms       第 {:04} 组数据       读取完成",
                    i / 60, i % 60, i * 641 % 1000, i * 11 % 80 + 10, messages[i % messages.len()],
                    i * 23 % 100, i * 47 % 100, i * 17 % 83, i * 129 % 8400, i * 123 % 6321, i * 7 % 61,
                    i * 3 % 57 + 70, i,
                );
                SetTextColor(dib.dc, COLORREF(if warn { 0x00768fff } else { 0x00e9d8b6 }));
                let s: Vec<u16> = text.encode_utf16().collect();
                ok &= TextOutW(dib.dc, 14, (i * 27) as i32, &s).as_bool();
            }
            SelectObject(dib.dc, old);
            let _ = DeleteObject(font.into());
            ensure!(ok, "无法绘制测试画面");
        }
        let mut pixels = dib.pixels()?.to_vec();
        for a in pixels.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
        Ok(Self { pixels, width: WIDTH, height: HEIGHT })
    }

    /// Standard desktop scrolls for 8 s with a 4 s pause. The wide source
    /// stays in motion for 10 s and then stops so tests can check recovery.
    pub fn frame(&self, elapsed: Duration) -> &[u8] {
        let row = if self.width == WIDTH {
            ((elapsed.as_millis() % 12_000).min(8_000) * 440 / 1000) as usize
        } else {
            (elapsed.as_millis().min(10_000) * 440 / 1000) as usize % usize::from(self.height)
        };
        let stride = usize::from(self.width) * 4;
        &self.pixels[row * stride..(row + usize::from(self.height)) * stride]
    }
}
