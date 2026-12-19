//! Session-scoped privacy screens. The normal input desktop stays active;
//! DWM excludes these opaque, click-through windows from screen capture.
//! All HWNDs live on the priority thread, not the viewer or a global service.
use std::mem::size_of;
use std::sync::OnceLock;

use anyhow::{ensure, Result};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Globalization::GetUserDefaultUILanguage,
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DwmIsCompositionEnabled, DWMWA_CLOAKED},
            Gdi::*,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
    },
};

use crate::monitors::{Layout, Monitor};

const CLASS: PCWSTR = w!("NextermNodePrivacyWindow");
const STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_NOACTIVATE.0
        | WS_EX_TOOLWINDOW.0,
);

pub(super) struct Curtain {
    windows: Vec<Screen>,
}

impl Curtain {
    pub(super) fn show() -> Result<Self> {
        // On older Windows builds WDA_EXCLUDEFROMCAPTURE can instead black
        // out the remote image. Never cover a desktop relying on that fallback.
        ensure!(windows_version::OsVersion::current().build >= 19041);
        ensure!(unsafe { DwmIsCompositionEnabled()? }.as_bool());
        let mut curtain = Self {
            windows: Vec::new(),
        };
        curtain.refresh()?;
        Ok(curtain)
    }

    pub(super) fn refresh(&mut self) -> Result<()> {
        let list = Layout::current()?.public.monitors;
        if !list.iter().eq(self.windows.iter().map(|s| &s.monitor)) {
            // Keep the previous set until the complete replacement is ready.
            let next: Vec<_> = list
                .into_iter()
                .map(Screen::hidden)
                .collect::<Result<_>>()?;
            for screen in &next {
                screen.reveal()?;
            }
            self.windows = next;
        }
        for screen in &self.windows {
            screen.check()?;
        }
        Ok(())
    }
}

struct Screen {
    hwnd: HWND,
    monitor: Monitor,
}

impl Screen {
    fn hidden(monitor: Monitor) -> Result<Self> {
        static CLASS_ID: OnceLock<u16> = OnceLock::new();
        // SAFETY: the process module is borrowed for the lifetime of the
        // executable. The class has no per-window pointers or stored callbacks
        // into a session, and its procedure uses only OS-owned message data.
        unsafe {
            let module = HINSTANCE(GetModuleHandleW(None)?.0);
            let registered = CLASS_ID.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(window_proc),
                    hInstance: module,
                    lpszClassName: CLASS,
                    ..Default::default()
                })
            });
            ensure!(*registered != 0);
            let hwnd = CreateWindowExW(
                STYLE,
                CLASS,
                w!("Nexterm Node"),
                WS_POPUP,
                monitor.x,
                monitor.y,
                monitor.width.into(),
                monitor.height.into(),
                None,
                None,
                Some(module),
                None,
            )?;
            let screen = Self { hwnd, monitor };
            // Explicit opacity. WS_EX_TRANSPARENT on a layered window directs
            // the real application to receive mouse input beneath the overlay.
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
            Ok(screen)
        }
    }

    fn reveal(&self) -> Result<()> {
        let m = &self.monitor;
        // SAFETY: this thread owns the window. Showing it must not change
        // focus, activate a different application or alter monitor settings.
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                m.x,
                m.y,
                m.width.into(),
                m.height.into(),
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )?;
            ensure!(UpdateWindow(self.hwnd).as_bool());
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        let mut affinity = 0u32;
        let mut rect = RECT::default();
        let mut cloaked = 0u32;
        let m = &self.monitor;
        // SAFETY: all output buffers are initialized and sized by type.
        // Keep the curtain above newly opened topmost application windows.
        unsafe {
            ensure!(IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool());
            GetWindowDisplayAffinity(self.hwnd, &mut affinity)?;
            ensure!(affinity == WDA_EXCLUDEFROMCAPTURE.0);
            DwmGetWindowAttribute(
                self.hwnd,
                DWMWA_CLOAKED,
                std::ptr::addr_of_mut!(cloaked).cast(),
                size_of::<u32>() as u32,
            )?;
            ensure!(cloaked == 0);
            GetWindowRect(self.hwnd, &mut rect)?;
            ensure!(
                rect.left == m.x
                    && rect.top == m.y
                    && rect.right - rect.left == i32::from(m.width)
                    && rect.bottom - rect.top == i32::from(m.height)
            );
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOSENDCHANGING,
            )?;
        }
        Ok(())
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // SAFETY: always on the original worker thread, including rollback
        // after only some of the displays were created or shown.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            // SAFETY: WM_PAINT is handled synchronously on the owner thread.
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut rect = RECT::default();
                if !dc.is_invalid() && GetClientRect(hwnd, &mut rect).is_ok() {
                    let chinese = GetUserDefaultUILanguage() & 0x03ff == 4;
                    paint(dc, rect, GetDpiForWindow(hwnd), chinese);
                }
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

fn paint(dc: HDC, rect: RECT, dpi: u32, chinese: bool) {
    let scale = (dpi.max(96) as f32 / 96.0)
        .min(rect.right as f32 / 460.0)
        .min(rect.bottom as f32 / 230.0);
    let px = |n: i32| (scale * n as f32).round() as i32;
    let center = rect.bottom / 2;
    // SAFETY: the DC is borrowed from BeginPaint or a test DIB. Each created
    // font is unselected and deleted. DC_BRUSH belongs to Windows.
    unsafe {
        let brush = HBRUSH(GetStockObject(DC_BRUSH).0);
        SetDCBrushColor(dc, rgb(13, 22, 34));
        FillRect(dc, &rect, brush);
        SetBkMode(dc, TRANSPARENT);
        let header = if chinese {
            "Nexterm  ·  隐私模式"
        } else {
            "Nexterm  ·  Privacy mode"
        };
        let title = if chinese {
            "此电脑正在被远程控制"
        } else {
            "This PC is under remote control"
        };
        let hint = if chinese {
            "移动鼠标或按键即可接管"
        } else {
            "Move the mouse or press a key to take control"
        };
        for (label, offset, height, weight, color) in [
            (header, -53, 17, FW_SEMIBOLD, rgb(105, 225, 201)),
            (title, 0, 28, FW_SEMIBOLD, rgb(247, 249, 254)),
            (hint, 48, 16, FW_NORMAL, rgb(181, 196, 215)),
        ] {
            let font = CreateFontW(
                -px(height).max(1),
                0,
                0,
                0,
                weight.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                if chinese {
                    w!("Microsoft YaHei UI")
                } else {
                    w!("Segoe UI")
                },
            );
            let old = SelectObject(dc, font.into());
            let mut line = RECT {
                left: 0,
                right: rect.right,
                top: center + px(offset - height),
                bottom: center + px(offset + height),
            };
            let mut text: Vec<u16> = label.encode_utf16().collect();
            SetTextColor(dc, color);
            DrawTextW(
                dc,
                &mut text,
                &mut line,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if !old.is_invalid() {
                SelectObject(dc, old);
            }
            let _ = DeleteObject(font.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curtain_is_opaque_to_eyes_but_passes_input_and_never_activates() {
        for ex in [
            WS_EX_TRANSPARENT,
            WS_EX_LAYERED,
            WS_EX_NOACTIVATE,
            WS_EX_TOPMOST,
            WS_EX_TOOLWINDOW,
        ] {
            assert!(STYLE.contains(ex));
        }
        unsafe {
            assert_eq!(
                window_proc(HWND::default(), WM_NCHITTEST, WPARAM(0), LPARAM(0)).0,
                HTTRANSPARENT as isize
            );
            assert_eq!(
                window_proc(HWND::default(), WM_MOUSEACTIVATE, WPARAM(0), LPARAM(0)).0,
                MA_NOACTIVATE as isize
            );
        }
    }

    /// Render into an in-memory bitmap. Never create or show a visible window.
    #[test]
    fn local_notice_renders_in_both_languages_at_multiple_scales() -> Result<()> {
        use crate::capture::gdi::Dib;
        for (width, height, dpi) in [(640, 480, 96), (1080, 1920, 144), (1920, 1080, 192)] {
            for zh in [true, false] {
                let mut dib = Dib::new(width, height)?;
                paint(
                    dib.dc,
                    RECT {
                        left: 0,
                        top: 0,
                        right: width.into(),
                        bottom: height.into(),
                    },
                    dpi,
                    zh,
                );
                let pixels = dib.pixels()?;
                let mut bands = 0;
                let mut prev = false;
                for line in pixels.chunks_exact(usize::from(width) * 4) {
                    let text = line.chunks_exact(4).any(|pixel| pixel[1] > 95);
                    if text && !prev {
                        bands += 1;
                    }
                    prev = text;
                    for x in [0, 1, usize::from(width) - 1] {
                        assert_eq!(&line[x * 4..x * 4 + 3], &[34, 22, 13]);
                    }
                }
                assert!(bands >= 3, "missing text at {width} × {height}, zh={zh}");
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "configures an invisible window only; requires Windows 10 2004+ and DWM"]
    fn hidden_window_confirms_capture_exclusion_and_rollback() -> Result<()> {
        let _pixels = crate::win::PhysicalPixels::enter()?;
        let monitor = Layout::current()?.public.monitors.remove(0);
        let screen = Screen::hidden(monitor)?;
        let hwnd = screen.hwnd;
        let mut affinity = 0;
        unsafe {
            assert!(!IsWindowVisible(hwnd).as_bool());
            GetWindowDisplayAffinity(hwnd, &mut affinity)?;
            assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
            drop(screen);
            assert!(!IsWindow(Some(hwnd)).as_bool());
        }
        Ok(())
    }
}
