//! Pace RFB update requests. The server owns the size, format and timing of
//! each response, so a client-side bandwidth target can only be approximate.

use super::{Quality, TightPreferences, Tuning};
use std::time::Duration;
use tokio::time::Instant;

const SAMPLE: Duration = Duration::from_secs(1);
const IDLE_RETRY: Duration = Duration::from_secs(5);

pub(super) struct Pacer {
    settings: Tuning,
    level: usize,
    pending: Option<(Instant, u64)>,
    next: Instant,
    sample: (Instant, u64),
    busy: Duration,
    frames: u32,
    healthy: u8,
    latency: Option<u32>,
}

impl Pacer {
    /// The VNC connector already sent a full update request.
    pub fn new(settings: Tuning, now: Instant, received: u64) -> Self {
        let level = match settings.bandwidth_kbps {
            0 if settings.quality == Quality::Custom => 4,
            0 => 3,
            1..=320 => 0,
            321..=800 => 1,
            801..=1800 => 2,
            1801..=4000 => 3,
            _ => 4,
        };
        Self {
            settings,
            level,
            pending: Some((now, received)),
            next: now + IDLE_RETRY,
            sample: (now, received),
            busy: Duration::ZERO,
            frames: 0,
            healthy: 0,
            latency: None,
        }
    }

    pub fn fps(&self) -> u32 {
        let limit = match self.settings.quality {
            Quality::Speed => [8, 15, 24, 40, 60],
            Quality::Text => [4, 8, 12, 18, 24],
            _ => [6, 12, 20, 30, 60],
        };
        limit[self.level].min(self.settings.max_fps.clamp(1, 60))
    }

    pub fn preferences(&self) -> TightPreferences {
        let jpeg_quality = match self.settings.quality {
            Quality::Text => None,
            Quality::Speed => Some([1, 2, 3, 5, 6][self.level]),
            Quality::Quality => Some([7, 7, 8, 9, 9][self.level]),
            _ => Some([2, 3, 5, 7, 8][self.level]),
        };
        TightPreferences {
            jpeg_quality,
            compression: [8, 7, 5, 3, 2][self.level],
            prefer_tight: jpeg_quality.is_some(),
        }
    }

    pub fn latency_ms(&self) -> Option<u32> {
        self.latency
    }

    pub fn deadline(&self) -> Instant {
        self.next
    }

    pub fn defer(&mut self, now: Instant) {
        // A slow or hidden WebView cannot acknowledge another batch yet.
        self.next = now + Duration::from_millis(33);
        self.pending = None;
    }

    pub fn requested(&mut self, now: Instant, received: u64) {
        self.pending = Some((now, received));
        self.next = now + IDLE_RETRY;
    }

    /// One update can contain hundreds of rectangles, cursor changes or
    /// just LastRect. Release the request slot exactly once per update.
    pub fn complete(&mut self, now: Instant, received: u64, pixels: bool) {
        let Some((sent, before)) = self.pending.take() else {
            return;
        };
        let wait = now.saturating_duration_since(sent);
        let period = Duration::from_micros(1_000_000u64.div_ceil(u64::from(self.fps())));
        let mut spacing = period;
        if pixels {
            self.latency = Some(wait.as_millis().min(u128::from(u32::MAX)) as u32);
            // A response released by a change after an idle sample can
            // contain useful pixels. Its previous idle wait, however, isn't
            // an indicator of a slow connection.
            if sent >= self.sample.0 || self.sample.1 > before {
                self.frames += 1;
                self.busy += wait;
            }
            let limit = u64::from(self.settings.bandwidth_kbps);
            if limit != 0 {
                // 1 kbps = 1 bit/ms. Account for time already spent receiving
                // the update. A large key frame can't freeze the display for
                // an unbounded interval while it repays an old burst.
                let bits = received.saturating_sub(before).saturating_mul(8);
                let ms = bits.div_ceil(limit).min(1000);
                spacing = spacing.max(Duration::from_millis(ms));
            }
        }
        self.next = sent + spacing;
    }

    /// Hysteresis prevents oscillation and avoids changing the encoding list
    /// on each response. A quiet desktop can hold an incremental request for
    /// minutes: that delay alone says nothing about network quality.
    pub fn sample(&mut self, now: Instant, received: u64) {
        let (start, before) = self.sample;
        let elapsed = now.saturating_duration_since(start);
        if elapsed < SAMPLE {
            return;
        }
        self.sample = (now, received);
        let busy = std::mem::take(&mut self.busy);
        let frames = std::mem::take(&mut self.frames);
        let bytes = received.saturating_sub(before);
        // A large initial frame on a weak link can take far longer than
        // five seconds. Never queue another request during active delivery.
        if self.pending.is_some() && bytes > 0 {
            self.next = now + IDLE_RETRY;
        }
        let budget = u64::from(self.settings.bandwidth_kbps);
        if bytes < 2048 || self.settings.quality == Quality::Custom && budget == 0 {
            self.healthy = 0;
            return;
        }
        let kbps = bytes.saturating_mul(8) / elapsed.as_millis().max(1) as u64;
        let slow = frames >= 2 && busy / frames > Duration::from_millis(220);
        let still_receiving = self.pending.is_some_and(|(at, n)| {
            now.saturating_duration_since(at) >= Duration::from_millis(400)
                && received.saturating_sub(n) >= 4096
        });
        if slow || still_receiving || (budget > 0 && kbps > budget * 11 / 10) {
            self.level = self.level.saturating_sub(1);
            self.healthy = 0;
        } else if frames >= 2
            && busy / frames < Duration::from_millis(140)
            && (budget == 0 || kbps < budget * 3 / 4)
        {
            self.healthy += 1;
            if self.healthy >= 4 {
                self.level = (self.level + 1).min(4);
                self.healthy = 0;
            }
        } else {
            self.healthy = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_follow_saved_settings_and_text_mode_stays_lossless() {
        let now = Instant::now();
        for quality in [
            Quality::Auto,
            Quality::Speed,
            Quality::Quality,
            Quality::Text,
            Quality::Custom,
        ] {
            for bandwidth_kbps in [0, 64, 256, 512, 1000, 2000, 5000, 100000] {
                let settings = Tuning {
                    quality,
                    max_fps: 7,
                    bandwidth_kbps,
                };
                let p = Pacer::new(settings, now, 0);
                assert!((1..=7).contains(&p.fps()));
                let preference = p.preferences();
                assert_eq!(preference.jpeg_quality.is_none(), quality == Quality::Text);
                assert_eq!(preference.prefer_tight, quality != Quality::Text);
                assert!(preference.compression <= 9);
            }
        }
        let initial = Pacer::new(Tuning::default(), now, 0);
        assert_eq!(initial.fps(), 30);
        assert_eq!(initial.preferences().jpeg_quality, Some(7));
    }

    #[test]
    fn one_update_in_flight_and_spacing_accounts_for_time_spent_reading() {
        let t = Instant::now();
        let settings = Tuning {
            bandwidth_kbps: 256,
            ..Default::default()
        };
        let mut p = Pacer::new(settings, t, 10_000);
        assert_eq!(p.deadline(), t + IDLE_RETRY);
        p.complete(t + Duration::from_millis(100), 18_000, true);
        assert_eq!(p.latency_ms(), Some(100));
        assert_eq!(p.deadline(), t + Duration::from_millis(250));
        // A second, unsolicited update does not open another request slot.
        p.complete(t + Duration::from_millis(134), 19_000, true);
        assert_eq!(p.deadline(), t + Duration::from_millis(250));
        let next = p.deadline();
        p.requested(next, 19_000);
        p.complete(next + Duration::from_millis(40), 9_000_000, true);
        assert_eq!(p.deadline(), next + Duration::from_secs(1));
        p.defer(p.deadline());
        assert_eq!(p.deadline(), next + Duration::from_millis(1033));
    }

    #[test]
    fn idle_wait_is_not_congestion_and_sustained_activity_recovers_quality() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut p = Pacer::new(Tuning::default(), t, 0);
        let first = p.preferences();
        p.complete(at(4500), 64, true);
        p.sample(at(4500), 64);
        assert_eq!(p.preferences(), first);
        let mut bytes = 64;
        for start in [4600, 5000] {
            p.requested(at(start), bytes);
            bytes += 100_000;
            p.complete(at(start + 350), bytes, true);
        }
        p.sample(at(5500), bytes);
        let reduced = p.preferences();
        assert!(reduced.jpeg_quality < first.jpeg_quality);
        assert!(reduced.compression > first.compression);
        assert!(p.fps() < 30);
        for second in 0..4 {
            let start = 5500 + second * 1000;
            for n in 0..10 {
                let sent = start + n * 100;
                p.requested(at(sent), bytes);
                bytes += 500;
                p.complete(at(sent + 30), bytes, true);
            }
            p.sample(at(start + 1000), bytes);
            if second < 3 {
                assert_eq!(p.preferences(), reduced);
            }
        }
        assert_eq!(p.preferences(), first);
    }

    #[test]
    fn a_slow_transfer_keeps_its_request_slot_until_complete() {
        let t = Instant::now();
        let mut p = Pacer::new(Tuning::default(), t, 0);
        for n in 1..=12 {
            let now = t + Duration::from_secs(n);
            p.sample(now, 10_000 * n);
            assert_eq!(p.deadline(), now + IDLE_RETRY);
        }
        let finish = t + Duration::from_secs(12);
        p.complete(finish, 120_000, true);
        assert!(p.deadline() <= finish);
        assert_eq!(p.latency_ms(), Some(12_000));
    }

    #[test]
    fn first_paint_after_an_idle_period_does_not_reduce_quality() {
        let t = Instant::now();
        let mut p = Pacer::new(Tuning::default(), t, 0);
        let first = p.preferences();
        p.sample(t + SAMPLE, 0);
        p.sample(t + 2 * SAMPLE, 0);
        p.complete(t + Duration::from_millis(2200), 5500, true);
        p.requested(t + Duration::from_millis(2220), 5500);
        p.complete(t + Duration::from_millis(2250), 11000, true);
        p.sample(t + 3 * SAMPLE, 11000);
        assert_eq!(p.preferences(), first);
    }

    #[test]
    fn high_throughput_or_an_incomplete_bulk_transfer_reduces_the_target() {
        let t = Instant::now();
        let mut p = Pacer::new(
            Tuning {
                bandwidth_kbps: 2000,
                ..Default::default()
            },
            t,
            0,
        );
        p.complete(t + Duration::from_millis(30), 512_000, true);
        p.sample(t + SAMPLE, 512_000);
        assert_eq!(p.fps(), 20);
        p.requested(t + SAMPLE, 512_000);
        p.sample(t + 2 * SAMPLE, 517_000);
        assert_eq!(p.fps(), 12);
    }
}
