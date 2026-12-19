//! Windows interactive desktop checks. We never switch desktops or impersonate
//! another user. In particular these checks must succeed for every input event.
use crate::{Quality, Tuning};
use anyhow::{ensure, Result};
use ironrdp_server::DesktopSize;
use windows::Win32::{
    Foundation::HANDLE,
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

fn object_named(handle: HANDLE, name: &str) -> bool {
    let mut buffer = [0u16; 64];
    // SAFETY: handles are borrowed, and the OS receives the byte size of
    // a writable UTF-16 buffer. Unexpected object names fail closed.
    unsafe {
        if GetUserObjectInformationW(
            handle,
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            std::mem::size_of_val(&buffer) as u32,
            None,
        )
        .is_err()
        {
            return false;
        }
    }
    let len = buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).eq_ignore_ascii_case(name)
}

pub(crate) fn interactive() -> bool {
    // SAFETY: GetProcessWindowStation/GetThreadDesktop return borrowed handles.
    // OpenInputDesktop gives us a handle which we must release ourselves.
    unsafe {
        let Ok(winsta) = GetProcessWindowStation() else {
            return false;
        };
        if !object_named(HANDLE(winsta.0), "WinSta0") {
            return false;
        }
        let Ok(thread) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        if !object_named(HANDLE(thread.0), "Default") {
            return false;
        }
        // A disconnected session's OpenInputDesktop may refer to a desktop
        // that will only become active when the interactive user returns.
        let mut receiving: i32 = 0;
        if GetUserObjectInformationW(
            HANDLE(thread.0),
            UOI_IO,
            Some(std::ptr::addr_of_mut!(receiving).cast()),
            std::mem::size_of::<i32>() as u32,
            None,
        )
        .is_err()
            || receiving == 0
        {
            return false;
        }
        let Ok(current) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let ok = object_named(HANDLE(current.0), "Default");
        let _ = CloseDesktop(current);
        ok
    }
}

/// Scoped to the calling thread: Node GUI and other Tokio jobs keep their
/// original DPI context. Never hold this guard across an await.
pub(crate) struct PhysicalPixels(DPI_AWARENESS_CONTEXT);
impl PhysicalPixels {
    pub fn enter() -> Result<Self> {
        // The virtual desktop and DXGI both need physical pixels. Failing
        // closed here avoids directing clicks to a DPI-virtualized monitor.
        unsafe {
            let mut old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if old.0.is_null() {
                old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            }
            let guard = Self(old);
            ensure!(
                GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                    == DPI_AWARENESS_PER_MONITOR_AWARE,
                "无法获取每个显示器的物理像素坐标"
            );
            Ok(guard)
        }
    }
}
impl Drop for PhysicalPixels {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Geometry {
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
}

impl Geometry {
    pub fn current() -> Result<Self> {
        let _guard = PhysicalPixels::enter()?;
        unsafe {
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            ensure!(
                (1..=32764).contains(&w)
                    && (1..=32764).contains(&h)
                    && i64::from(w) * i64::from(h) <= 8192 * 8192,
                "节点虚拟桌面分辨率 {w} × {h} 不在支持的范围内"
            );
            Ok(Self {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: w as u16,
                height: h as u16,
            })
        }
    }

    #[cfg(any(test, feature = "test-pattern"))]
    pub fn test_pattern() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        }
    }

    /// The bitmap fallback expects a multiple of four pixels horizontally,
    /// and AVC420 also needs an even height. Leave padding black.
    pub fn size(self) -> ironrdp_server::DesktopSize {
        ironrdp_server::DesktopSize {
            width: self.width.next_multiple_of(4),
            height: self.height.next_multiple_of(2),
        }
    }

    pub fn projection(self, tuning: Tuning, hardware: bool) -> Projection {
        let native = self.size();
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        let (long, short) = if matches!(tuning.quality, Quality::Auto | Quality::Smooth)
            && (1..=300).contains(&tuning.max_kbps)
        {
            (960, 540)
        } else if matches!(tuning.quality, Quality::Auto | Quality::Smooth)
            && (301..=650).contains(&tuning.max_kbps)
        {
            (1280, 720)
        } else if tuning.quality == Quality::Smooth {
            (1920, 1080)
        } else if hardware && tuning.quality == Quality::Auto && w.max(h) > 4096 {
            // Widescreen and portrait desktops can exceed a hardware MFT's
            // limit. Preserve the aspect ratio and every monitor.
            (4096, 2160)
        } else if w.max(h) > 8192 {
            // The host may span three 4K displays. Core RDP and the
            // viewer framebuffer both accept at most 8192 per side.
            (8192, 8192)
        } else {
            return Projection {
                desktop: self,
                source: self,
                view: native,
            };
        };
        self.fit(long, short)
    }

    pub(super) fn fit(self, long: u32, short: u32) -> Projection {
        let native = self.size();
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        let (max_w, max_h) = if w >= h { (long, short) } else { (short, long) };
        let view = if w <= max_w && h <= max_h {
            native
        } else {
            let (n, d) = if w * max_h > h * max_w {
                (max_w, w)
            } else {
                (max_h, h)
            };
            DesktopSize {
                width: ((w * n).div_ceil(d) as u16).next_multiple_of(4),
                height: ((h * n).div_ceil(d) as u16).next_multiple_of(2),
            }
        };
        Projection {
            desktop: self,
            source: self,
            view,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Projection {
    /// Full virtual coordinate range used by Windows absolute input.
    pub desktop: Geometry,
    /// Rectangle actually captured, possibly just one monitor.
    pub source: Geometry,
    pub view: DesktopSize,
}

impl Projection {
    pub(crate) fn on_desktop(mut self, desktop: Geometry) -> Self {
        self.desktop = desktop;
        self
    }

    /// Physical screen coordinates, including negative monitor origins, to
    /// the current video surface. Ignore positions outside this projection.
    pub fn projected(&self, screen_x: i32, screen_y: i32) -> Option<(u16, u16)> {
        let pixel = |v: i32, origin: i32, dim: u16, output: u16| {
            let p = u32::try_from(v.checked_sub(origin)?).ok()?;
            if p >= u32::from(dim) {
                return None;
            }
            if self.view == self.source.size() {
                return Some(p as u16);
            }
            let last = u32::from(dim - 1).max(1);
            Some(((p * u32::from(output - 1) + last / 2) / last) as u16)
        };
        Some((
            pixel(screen_x, self.source.x, self.source.width, self.view.width)?,
            pixel(
                screen_y,
                self.source.y,
                self.source.height,
                self.view.height,
            )?,
        ))
    }

    pub fn physical(&self, x: u16, y: u16) -> (u16, u16) {
        if self.view == self.source.size() {
            return (x.min(self.source.width - 1), y.min(self.source.height - 1));
        }
        let map = |p: u16, size: u16, true_size: u16| {
            let last = u32::from(size - 1).max(1);
            let index = u32::from(p).min(last);
            ((index * u32::from(true_size - 1) + last / 2) / last) as u16
        };
        (
            map(x, self.view.width, self.source.width),
            map(y, self.view.height, self.source.height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_dpi_contexts_restore_the_calling_thread() -> Result<()> {
        let before = unsafe { GetThreadDpiAwarenessContext() };
        {
            let _outer = PhysicalPixels::enter()?;
            let inner = PhysicalPixels::enter()?;
            drop(inner);
            assert_eq!(
                unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) },
                DPI_AWARENESS_PER_MONITOR_AWARE
            );
        }
        assert!(
            unsafe { AreDpiAwarenessContextsEqual(before, GetThreadDpiAwarenessContext()) }
                .as_bool()
        );
        Ok(())
    }

    #[test]
    fn scaling_preserves_all_edges_and_negative_origins() {
        let full = Geometry {
            x: -2560,
            y: -1080,
            width: 6400,
            height: 1080,
        };
        let tuning = Tuning {
            quality: Quality::Auto,
            max_fps: 30,
            max_kbps: 0,
        };
        let adjusted = full.projection(tuning, true);
        assert_eq!((adjusted.view.width, adjusted.view.height), (4096, 692));
        assert_eq!(adjusted.physical(0, 0), (0, 0));
        assert_eq!(adjusted.physical(4095, 691), (6399, 1079));
        assert_eq!(adjusted.projected(-2560, -1080), Some((0, 0)));
        assert_eq!(adjusted.projected(3839, -1), Some((4095, 691)));
        assert_eq!(adjusted.projected(-2561, -1080), None);
        assert_eq!(adjusted.projected(3840, -1), None);
        for nx in 0..adjusted.view.width {
            let (x, y) = adjusted.physical(nx, 360);
            assert_eq!(
                adjusted.projected(i32::from(x) - 2560, i32::from(y) - 1080),
                Some((nx, 360))
            );
        }
        assert_eq!(adjusted.physical(2048, 346), (3200, 540));
        assert_eq!(adjusted.source.x, -2560);
        assert_eq!(full.projection(tuning, false).view, full.size());
        for quality in [Quality::Text, Quality::Sharp] {
            assert_eq!(
                full.projection(Tuning { quality, ..tuning }, true).view,
                full.size()
            );
        }
        let small = Geometry::test_pattern().projection(
            Tuning {
                quality: Quality::Smooth,
                max_kbps: 256,
                ..tuning
            },
            true,
        );
        assert_eq!((small.view.width, small.view.height), (960, 540));
        assert_eq!(small.physical(959, 539), (1919, 1079));
        let odd = Geometry {
            width: 1365,
            height: 767,
            ..full
        }
        .projection(tuning, true);
        assert_eq!(odd.physical(1365, 767), (1364, 766));
    }
}
