//! A share never leaves the desktop of the Windows user who started it.
//! While that desktop is unavailable, keep only the authenticated transport.
//! Re-open input and media only after a new capture has reached the viewer.
use std::sync::{atomic::Ordering, MutexGuard};

use crate::{win, Gate};

#[derive(Default)]
pub(super) struct Surface {
    pub(super) view: Option<win::Projection>,
    /// Even: normal desktop. Odd: no desktop or waiting for the first fresh frame.
    pub(super) media_epoch: u64,
    pub(super) clipboard: bool,
    clipboard_sequence: u32,
    absent: bool,
    #[cfg(any(test, feature = "test-pattern"))]
    pub(super) availability: Option<tokio::sync::watch::Receiver<bool>>,
}

impl Surface {
    fn cycle(&self) -> u64 {
        self.media_epoch.div_ceil(2)
    }

    fn interactive(&self, synthetic: bool) -> bool {
        if !synthetic {
            return win::interactive();
        }
        #[cfg(any(test, feature = "test-pattern"))]
        if let Some(rx) = &self.availability {
            return *rx.borrow();
        }
        true
    }
}

impl Gate {
    pub(super) fn surface(&self) -> MutexGuard<'_, Surface> {
        self.viewport.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update_view(&self, surface: &mut Surface, next: Option<win::Projection>) {
        if surface.view != next {
            surface.view = next;
            self.projection_epoch.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(super) fn set_viewport(&self, next: Option<win::Projection>) {
        self.update_view(&mut self.surface(), next);
    }

    pub(super) fn presented(&self) -> bool {
        self.surface().view.is_some()
    }

    /// Every observer may suspend the share. Only the capture thread may
    /// begin a new cycle. A second lock during warmup invalidates it too.
    fn available(&self, surface: &mut Surface) -> bool {
        if !self.authenticated.load(Ordering::Acquire) {
            return false;
        }
        if surface.interactive(self.synthetic) {
            return true;
        }
        if !surface.absent {
            surface.absent = true;
            surface.media_epoch = (surface.media_epoch + 1) | 1;
            self.priority.new_projection();
            self.update_view(surface, None);
        }
        false
    }

    pub(super) fn observe_desktop(&self) {
        self.available(&mut self.surface());
    }

    pub(super) fn media_epoch(&self) -> Option<u64> {
        let mut s = self.surface();
        (self.available(&mut s) && s.media_epoch & 1 == 0).then_some(s.media_epoch)
    }

    pub(super) fn allowed(&self) -> bool {
        self.media_epoch().is_some()
    }

    pub(super) fn clipboard_epoch(&self) -> Option<(u64, u32)> {
        let mut s = self.surface();
        (self.available(&mut s) && s.media_epoch & 1 == 0)
            .then_some((s.media_epoch, s.clipboard_sequence))
    }

    pub(super) fn capture_cycle(&self) -> Option<u64> {
        let mut s = self.surface();
        if !self.available(&mut s) {
            return None;
        }
        s.absent = false;
        Some(s.cycle())
    }

    pub(super) fn present(&self, cycle: u64, view: win::Projection) -> bool {
        let mut s = self.surface();
        if !self.available(&mut s) || s.absent || s.cycle() != cycle {
            return false;
        }
        if s.media_epoch & 1 != 0 {
            // An input barrier received while locked can't authorize the new
            // picture. Require another ordered ACK, even at the same size.
            self.priority.new_projection();
            if s.clipboard && !self.synthetic {
                s.clipboard_sequence = nexterm_clipboard::sequence();
            }
            s.media_epoch += 1;
        }
        self.update_view(&mut s, Some(view));
        true
    }
}
