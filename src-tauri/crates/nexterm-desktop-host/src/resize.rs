//! Hysteresis for automatic resolution. An explicit user setting or physical
//! monitor change always wins. Only Auto and Smooth may lower their output.
use crate::{quality::Feedback, win::Projection, Quality, Tuning};
use std::time::{Duration, Instant};

const COOLDOWN: Duration = Duration::from_secs(12);
const RECOVERY_STEP: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
enum Level {
    #[default]
    Native,
    Hd,
    Low,
}

#[derive(Default)]
pub(crate) struct Adaptation {
    level: Level,
    candidate: Level,
    changed: Option<Instant>,
    recovering: bool,
    slow: u8,
    good: u8,
    motion_samples: u8,
    last_motion: Option<Instant>,
}

impl Adaptation {
    /// A fast LAN can still leave several large pictures waiting for the
    /// decoder. Lower only the transmitted size, after sustained motion and
    /// slow acknowledgements. Restore detail when the scene settles, even
    /// if a static desktop no longer produces ACKs.
    pub fn update(
        &mut self,
        now: Instant,
        s: Tuning,
        hw: bool,
        current: Projection,
        ack: Feedback,
        motion: u32,
    ) -> Option<Projection> {
        if let Some(network) = self.sample(now, s, hw, current, ack) {
            return Some(network);
        }
        if self.level != Level::Native || s.quality != Quality::Auto || s.max_fps < 24 {
            return None;
        }
        if let Some(last) = &mut self.last_motion {
            if motion >= 2 {
                *last = now;
            } else if now.saturating_duration_since(*last) >= Duration::from_secs(6)
                && ack.inflight == 0 && !ack.stalled
            {
                self.last_motion = None;
                let full = current.source.projection(s, hw).on_desktop(current.desktop);
                return (full != current).then_some(full);
            }
            return None;
        }
        let pixels = u32::from(current.view.width) * u32::from(current.view.height);
        if pixels <= 3_000_000 || motion < 3 || !ack.fresh || ack.rtt < 45 || ack.inflight == 0 {
            self.motion_samples = 0;
            return None;
        }
        self.motion_samples = self.motion_samples.saturating_add(1);
        if self.motion_samples < 3 {
            return None;
        }
        self.motion_samples = 0;
        let next = current.source.fit(2560, 1200).on_desktop(current.desktop);
        if next == current {
            return None;
        }
        self.last_motion = Some(now);
        Some(next)
    }

    fn sample(
        &mut self,
        now: Instant,
        s: Tuning,
        hw: bool,
        current: Projection,
        ack: Feedback,
    ) -> Option<Projection> {
        if !matches!(s.quality, Quality::Smooth | Quality::Auto)
            || (1..=650).contains(&s.max_kbps)
            || !ack.fresh
            || !ack.bulk
            || ack.goodput == 0
        {
            return None;
        }
        let level = if ack.goodput <= 300 {
            Level::Low
        } else if ack.goodput <= 650 {
            Level::Hd
        } else {
            Level::Native
        };
        let backlog = ack.rtt.saturating_sub(ack.baseline);
        let congested =
            ack.rtt >= 250 && (ack.inflight > 0 || backlog >= 120 || ack.serialization >= 120);
        let capacity = if backlog < 55 {
            ack.goodput.max(ack.headroom_kbps)
        } else {
            ack.goodput
        };
        let stable = backlog < 120
            && !ack.stalled
            && match self.level {
                Level::Native => false,
                Level::Hd => capacity > 1300,
                Level::Low => capacity > 600,
            };
        let since = self
            .changed
            .map(|last| now.saturating_duration_since(last))
            .unwrap_or(Duration::MAX);
        let next = if level > self.level && congested {
            self.good = 0;
            self.slow = self.slow.saturating_add(1);
            self.candidate = self.candidate.max(level);
            if self.slow < 2 || since < COOLDOWN {
                return None;
            }
            self.candidate
        } else if stable {
            self.slow = 0;
            self.candidate = Level::Native;
            // Count stable samples during the hold instead of imposing an
            // additional warm-up afterwards. Once a recovery is under way,
            // allow the next upward step sooner, still with fresh evidence.
            self.good = self.good.saturating_add(1);
            let hold = if self.recovering {
                RECOVERY_STEP
            } else {
                COOLDOWN
            };
            if self.good < 5 || since < hold {
                return None;
            }
            if self.level == Level::Low && capacity <= 1300 {
                Level::Hd
            } else {
                Level::Native
            }
        } else {
            self.slow = 0;
            self.candidate = Level::Native;
            self.good = 0;
            return None;
        };
        *self = Self {
            level: next,
            changed: Some(now),
            recovering: next < self.level,
            ..Default::default()
        };
        let cap = match next {
            Level::Native => s.max_kbps,
            Level::Hd => 650,
            Level::Low => 300,
        };
        let view = current
            .source
            .projection(Tuning { max_kbps: cap, ..s }, hw)
            .on_desktop(current.desktop);
        (view != current).then_some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::Geometry;

    #[test]
    fn motion_pressure_reduces_only_transport_pixels_and_idle_restores_detail() {
        let start = Instant::now();
        let at = |n: u64| start + Duration::from_millis(n * 500);
        let settings = Tuning { quality: Quality::Auto, max_fps: 30, max_kbps: 0 };
        let source = Geometry { width: 3440, height: 1440, x: -3440, y: -70 };
        let desktop = Geometry { width: 5360, ..source };
        let current = source.projection(settings, true).on_desktop(desktop);
        let slow = Feedback {
            rtt: 88, baseline: 25, inflight: 2, goodput: 1560, bulk: true, fresh: true,
            ..Default::default()
        };
        let mut state = Adaptation::default();
        for n in 0..8 {
            let ack = if n % 2 == 0 { slow } else { Feedback { rtt: 20, ..slow } };
            assert_eq!(state.update(at(n), settings, true, current, ack, 12), None);
        }
        for n in 8..10 {
            assert_eq!(state.update(at(n), settings, true, current, slow, 12), None);
        }
        let scaled = state.update(at(10), settings, true, current, slow, 12).unwrap();
        assert_eq!((scaled.view.width, scaled.view.height), (2560, 1072));
        assert_eq!(scaled.source, source);
        assert_eq!(scaled.desktop, desktop);
        assert_eq!(scaled.physical(2559, 1071), (3439, 1439));
        assert_eq!(scaled.projected(-1, 1369), Some((2559, 1071)));
        let fast = Feedback { rtt: 15, inflight: 0, ..slow };
        for n in 11..40 {
            assert_eq!(state.update(at(n), settings, true, scaled, fast, 14), None);
        }
        assert_eq!(state.update(at(50), settings, true, scaled, Feedback::default(), 0), None);
        assert_eq!(state.update(at(51), settings, true, scaled, Feedback::default(), 0), Some(current));
    }

    #[test]
    fn no_motion_downshift_for_sparse_edits_fixed_quality_or_slow_start() {
        let start = Instant::now();
        let source = Geometry { width: 3440, height: 1440, x: 0, y: 0 };
        for (quality, fps, motion) in [
            (Quality::Auto, 30, 1),
            (Quality::Auto, 12, 9),
            (Quality::Text, 30, 9),
            (Quality::Sharp, 30, 9),
            (Quality::Smooth, 30, 9),
        ] {
            let settings = Tuning { quality, max_fps: fps, max_kbps: 0 };
            let current = source.projection(settings, true);
            let mut state = Adaptation::default();
            if quality == Quality::Smooth {
                assert_eq!((current.view.width, current.view.height), (1920, 804));
                assert_eq!(current.physical(1919, 803), (3439, 1439));
            } else {
                assert_eq!(current.view, source.size());
            }
            for n in 0..8 {
                let ack = Feedback { rtt: 80, inflight: 2, fresh: true, ..Default::default() };
                assert_eq!(state.update(start + Duration::from_secs(n), settings, true, current, ack, motion), None);
            }
        }
    }

    #[test]
    fn two_bad_samples_lower_resolution_and_sustained_delivery_restores_it() {
        let start = Instant::now();
        let now = |n| start + Duration::from_secs(n);
        let tuning = Tuning {
            quality: Quality::Auto,
            max_fps: 30,
            max_kbps: 0,
        };
        let full = Geometry::test_pattern().projection(tuning, true);
        let mut state = Adaptation::default();
        let mut ack = Feedback {
            rtt: 680,
            baseline: 80,
            inflight: 2,
            goodput: 255,
            bulk: true,
            fresh: true,
            ..Default::default()
        };
        assert!(state.sample(now(0), tuning, true, full, ack).is_none());
        let low = state.sample(now(1), tuning, true, full, ack).unwrap();
        assert_eq!((low.view.width, low.view.height), (960, 540));
        ack.rtt = 125;
        ack.goodput = 4000;
        for t in 2..13 {
            assert!(state.sample(now(t), tuning, true, low, ack).is_none());
        }
        assert_eq!(state.sample(now(13), tuning, true, low, ack), Some(full));
    }

    #[test]
    fn source_limited_recovery_needs_sustained_evidence_and_low_queue_delay() {
        let start = Instant::now();
        let tuning = Tuning {
            quality: Quality::Auto,
            max_fps: 30,
            max_kbps: 0,
        };
        let source = Geometry::test_pattern();
        let low = source.projection(
            Tuning {
                max_kbps: 256,
                ..tuning
            },
            true,
        );
        let mut state = Adaptation {
            level: Level::Low,
            changed: Some(start),
            ..Default::default()
        };
        let mut ack = Feedback {
            goodput: 240,
            headroom_kbps: 900,
            rtt: 180,
            baseline: 100,
            bulk: true,
            fresh: true,
            ..Default::default()
        };
        let now = |n: u64| start + Duration::from_millis(n * 500);
        for i in 0..30 {
            assert!(state.sample(now(i), tuning, true, low, ack).is_none());
        }
        ack.rtt = 115;
        for i in 30..34 {
            assert!(state.sample(now(i), tuning, true, low, ack).is_none());
        }
        let hd = state.sample(now(34), tuning, true, low, ack).unwrap();
        assert_eq!(hd.view.height, 720);
        ack.headroom_kbps = 2000;
        for i in 35..42 {
            assert!(state.sample(now(i), tuning, true, hd, ack).is_none());
        }
        assert_eq!(
            state.sample(now(42), tuning, true, hd, ack),
            Some(source.projection(tuning, true))
        );
    }

    #[test]
    fn no_resize_on_short_updates_or_fixed_quality_modes() {
        for quality in [
            Quality::Auto,
            Quality::Custom,
            Quality::Sharp,
            Quality::Text,
        ] {
            let tuning = Tuning {
                quality,
                max_fps: 30,
                max_kbps: 0,
            };
            let full = Geometry::test_pattern().projection(tuning, true);
            let mut state = Adaptation::default();
            let ack = Feedback {
                rtt: 650,
                inflight: 2,
                goodput: 255,
                bulk: quality != Quality::Auto,
                fresh: true,
                ..Default::default()
            };
            for _ in 0..20 {
                assert!(state
                    .sample(Instant::now(), tuning, true, full, ack)
                    .is_none());
            }
        }
    }
}
