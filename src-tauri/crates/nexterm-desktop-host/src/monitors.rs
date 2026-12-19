//! Physical monitor layout. No display names, hardware IDs or serial numbers
//! are sent to the viewer. Only the node can resolve an ID to a capture area.
use std::mem::size_of;

use crate::win::{Geometry, PhysicalPixels, Projection};
use crate::Tuning;
use anyhow::{ensure, Context, Result};
use windows::{
    core::BOOL,
    Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
        UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
    },
};

/// Per-share Windows monitor numbers. Coordinates are physical pixels of
/// the virtual desktop, not the downscaled RDP surface. Zero means all.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Monitor {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    pub primary: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorLayout {
    pub revision: u32,
    pub selected: u32,
    pub monitors: Vec<Monitor>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorChoice {
    pub revision: u32,
    pub monitor_id: u32,
}

impl Monitor {
    fn geometry(&self) -> Geometry {
        Geometry {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

fn display_number(name: &[u16]) -> Option<u32> {
    let n = name.iter().position(|v| *v == 0).unwrap_or(name.len());
    let s = String::from_utf16_lossy(&name[..n]);
    s.strip_prefix(r"\\.\DISPLAY")?
        .parse()
        .ok()
        .filter(|v| *v > 0)
}

unsafe extern "system" fn enumerate(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: EnumDisplayMonitors is synchronous. The caller passes an
    // exclusive reference to a Vec for the duration of this enumeration.
    let monitors = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool() {
        return BOOL(0);
    }
    let rect = info.monitorInfo.rcMonitor;
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    if !(1..=32764).contains(&width) || !(1..=32764).contains(&height) || monitors.len() >= 64 {
        return BOOL(0);
    }
    monitors.push(Monitor {
        id: display_number(&info.szDevice).unwrap_or(0),
        x: rect.left,
        y: rect.top,
        width: width as u16,
        height: height as u16,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    BOOL(1)
}

#[derive(Debug, Clone)]
pub(crate) struct Layout {
    pub desktop: Geometry,
    pub public: MonitorLayout,
}

impl Layout {
    pub fn current() -> Result<Self> {
        let _pixels = PhysicalPixels::enter()?;
        let desktop = Geometry::current()?;
        let mut list = Vec::new();
        // SAFETY: enumerate only uses list during this synchronous call.
        ensure!(
            unsafe {
                EnumDisplayMonitors(
                    None,
                    None,
                    Some(enumerate),
                    LPARAM(std::ptr::addr_of_mut!(list) as isize),
                )
            }
            .as_bool(),
            "无法枚举当前显示器"
        );
        Self::from_monitors(desktop, list)
    }

    #[cfg(any(test, feature = "test-pattern"))]
    pub fn fixture() -> Self {
        Self::from_monitors(
            Geometry {
                x: -640,
                ..Geometry::test_pattern()
            },
            [3, 1, 2]
                .into_iter()
                .enumerate()
                .map(|(i, id)| Monitor {
                    id,
                    x: (i as i32 - 1) * 640,
                    y: 0,
                    width: 640,
                    height: 1080,
                    primary: id == 1,
                })
                .collect(),
        )
        .unwrap()
    }

    #[cfg(feature = "test-pattern")]
    pub fn wide_fixture() -> Self {
        let screen = Monitor { id: 1, x: 0, y: 0, width: 3440, height: 1440, primary: true };
        Self::from_monitors(screen.geometry(), vec![screen]).unwrap()
    }

    fn from_monitors(desktop: Geometry, mut monitors: Vec<Monitor>) -> Result<Self> {
        ensure!((1..=64).contains(&monitors.len()), "显示器数量不受支持");
        monitors.sort_by_key(|m| (m.x, m.y, m.id));
        ensure!(
            monitors.iter().filter(|m| m.primary).count() == 1,
            "无法确认主显示器"
        );
        for i in 0..monitors.len() {
            let m = &monitors[i];
            let x = i64::from(m.x) - i64::from(desktop.x);
            let y = i64::from(m.y) - i64::from(desktop.y);
            ensure!(
                m.width > 0
                    && m.height > 0
                    && x >= 0
                    && y >= 0
                    && x + i64::from(m.width) <= i64::from(desktop.width)
                    && y + i64::from(m.height) <= i64::from(desktop.height),
                "显示器布局正在变化"
            );
            if m.id == 0 || monitors[..i].iter().any(|prev| prev.id == m.id) {
                let id = (1..=65)
                    .find(|id| monitors.iter().all(|m| m.id != *id))
                    .context("显示器编号不足")?;
                monitors[i].id = id;
            }
        }
        Ok(Self {
            desktop,
            public: MonitorLayout {
                revision: 1,
                selected: 0,
                monitors,
            },
        })
    }

    /// Resolve an opening preference before negotiating the RDP size. The
    /// first revision already describes the requested area, even if the
    /// previous screen disappeared. Never start on an enlarged fallback.
    pub fn restore(&mut self, preferred: Option<u32>) {
        let id = preferred.unwrap_or(0);
        let screens = &self.public.monitors;
        self.public.selected = if screens.len() == 1 || id == 0 {
            0
        } else if screens.iter().any(|screen| screen.id == id) {
            id
        } else {
            screens.iter().find(|screen| screen.primary).map_or(0, |screen| screen.id)
        };
    }

    pub fn source(&self) -> Geometry {
        self.public
            .monitors
            .iter()
            .find(|m| m.id == self.public.selected)
            .map(Monitor::geometry)
            .unwrap_or(self.desktop)
    }

    pub fn projection(&self, settings: Tuning, hardware: bool) -> Projection {
        self.source()
            .projection(settings, hardware)
            .on_desktop(self.desktop)
    }

    fn bump(&mut self) {
        self.public.revision = self.public.revision.saturating_add(1);
    }

    pub fn select(&mut self, choice: MonitorChoice) -> bool {
        if choice.revision != self.public.revision
            || choice.monitor_id == self.public.selected
            || (choice.monitor_id != 0
                && !self
                    .public
                    .monitors
                    .iter()
                    .any(|m| m.id == choice.monitor_id))
        {
            return false;
        }
        self.public.selected = choice.monitor_id;
        self.bump();
        true
    }

    pub fn update(&mut self, new: Self) -> bool {
        if self.desktop == new.desktop && self.public.monitors == new.public.monitors {
            return false;
        }
        self.desktop = new.desktop;
        self.public.monitors = new.public.monitors;
        let id = self.public.selected;
        // A disconnected selected screen falls back to the primary display,
        // not a newly expanded share. In a one-display layout both coincide.
        if self.public.monitors.len() == 1 {
            self.public.selected = 0;
        } else if id != 0 && !self.public.monitors.iter().any(|m| m.id == id) {
            self.public.selected = self
                .public
                .monitors
                .iter()
                .find(|m| m.primary)
                .map_or(0, |m| m.id);
        }
        self.bump();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_frame_uses_preferred_source_and_missing_screen_falls_back_to_primary() {
        for (wanted, expected) in [(Some(3), 3), (Some(2), 2), (Some(99), 1), (Some(0), 0), (None, 0)] {
            let mut desktop = Layout::fixture();
            desktop.restore(wanted);
            assert_eq!(desktop.public.revision, 1);
            assert_eq!(desktop.public.selected, expected);
            assert_eq!(desktop.source().width, if expected == 0 { 1920 } else { 640 });
        }
    }

    #[test]
    fn windows_number_and_synthetic_fallback_are_stable() {
        let dev: Vec<_> = r"\\.\DISPLAY12".encode_utf16().chain([0, 0]).collect();
        assert_eq!(display_number(&dev), Some(12));
        assert_eq!(display_number(&[]), None);
        let test = Layout::fixture();
        let mut entries = test.public.monitors.clone();
        entries[0].id = 0;
        entries[2].id = 1;
        let layout = Layout::from_monitors(test.desktop, entries).unwrap();
        let mut ids = layout
            .public
            .monitors
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>();
        ids.sort();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn same_size_switches_are_versioned_and_stale_requests_never_select_another_screen() {
        let mut l = Layout::fixture();
        assert_eq!(
            l.public.monitors.iter().map(|m| m.id).collect::<Vec<_>>(),
            [3, 1, 2]
        );
        assert_eq!(l.source(), l.desktop);
        let choose = |revision, monitor_id| MonitorChoice {
            revision,
            monitor_id,
        };
        assert!(!l.select(choose(1, 99)));
        assert!(l.select(choose(1, 3)));
        assert_eq!(l.source().x, -640);
        assert!(!l.select(choose(1, 1)));
        assert!(l.select(choose(2, 2)));
        assert_eq!(l.source().x, 640);
        assert_eq!(l.public.revision, 3);
        assert!(!l.select(choose(3, 2)));
        assert!(l.select(choose(3, 0)));
        assert_eq!(l.source(), l.desktop);
        assert!(!l.update(Layout::fixture()));
        assert_eq!(l.public.revision, 4);
    }

    #[test]
    fn change_or_removal_is_detected_even_when_outer_bounds_are_unchanged() {
        let mut l = Layout::fixture();
        assert!(l.select(MonitorChoice {
            revision: 1,
            monitor_id: 3
        }));
        let mut n = Layout::fixture();
        n.public.monitors[0].id = 4;
        assert!(l.update(n));
        assert_eq!(l.public.selected, 1);
        assert_eq!(l.public.revision, 3);
        let primary = l.public.monitors[1].clone();
        let n = Layout::from_monitors(primary.geometry(), vec![primary]).unwrap();
        assert!(l.update(n));
        assert_eq!(l.public.selected, 0);
        assert_eq!(l.public.revision, 4);
    }

    #[test]
    fn three_4k_displays_fit_the_wire_even_without_hardware_encoding() {
        let g = Geometry {
            x: -3840,
            y: 0,
            width: 11520,
            height: 2160,
        };
        let monitors = [3, 1, 2]
            .into_iter()
            .enumerate()
            .map(|(i, id)| Monitor {
                id,
                x: (i as i32 - 1) * 3840,
                y: 0,
                width: 3840,
                height: 2160,
                primary: id == 1,
            })
            .collect();
        let mut l = Layout::from_monitors(g, monitors).unwrap();
        for hw in [false, true] {
            let p = l.projection(Tuning::default(), hw);
            assert_eq!(p.view.width, if hw { 4096 } else { 8192 });
            assert_eq!(
                p.physical(p.view.width - 1, p.view.height - 1),
                (11519, 2159)
            );
        }
        assert!(l.select(MonitorChoice {
            revision: 1,
            monitor_id: 1
        }));
        let p = l.projection(Tuning::default(), true);
        assert_eq!(p.view.width, 3840);
        assert_eq!(p.desktop, g);
        assert_eq!(p.source.x, 0);
    }

    #[test]
    #[ignore = "read-only Windows monitor enumeration without pixels or input"]
    fn attached_displays_fit_virtual_screen() -> Result<()> {
        let l = Layout::current()?;
        eprintln!(
            "Windows monitors enumerated: {}, one primary, verified physical bounds",
            l.public.monitors.len()
        );
        assert_eq!(l.public.selected, 0);
        Ok(())
    }
}
