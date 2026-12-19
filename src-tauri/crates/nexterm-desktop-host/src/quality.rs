//! Bounded, per-session adaptation. Measurements are after RDP framing and
//! client decode, so a slow decoder also puts backpressure on the sender.
use std::time::Duration;

use crate::{Quality, Tuning};

/// Leave room for a picture and input even on a very small explicit cap.
pub(crate) fn audio_kbps(limit: u32) -> u32 {
    match limit {
        1..=96 => 12,
        97..=192 => 20,
        193..=320 => 32,
        _ => 48,
    }
}

pub(crate) struct Rate {
    tuning: Tuning,
    pixels: u32,
    audio: bool,
    target: u32,
    fps: u32,
    min_rtt: u32,
    bad: u8,
    good: u8,
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Feedback {
    pub rtt: u32,
    pub baseline: u32,
    pub inflight: u32,
    pub stalled: bool,
    pub goodput: u32,
    /// Delivery capacity inferred from the extra RTT of larger updates.
    /// Only used to decide whether it is safe to try more pixels.
    pub headroom_kbps: u32,
    pub serialization: u32,
    pub fresh: bool,
    pub startup: bool,
    pub bulk: bool,
}

impl Rate {
    pub fn new(tuning: Tuning, pixels: u32, audio: bool) -> Self {
        let mut rate = Self {
            tuning,
            pixels,
            audio,
            target: 0,
            fps: 0,
            min_rtt: u32::MAX,
            bad: 0,
            good: 0,
        };
        rate.set(tuning);
        rate
    }

    pub fn set(&mut self, tuning: Tuning) {
        self.tuning = tuning;
        let initial = match tuning.quality {
            Quality::Smooth => 900,
            Quality::Sharp => 2600,
            Quality::Text => 1750,
            _ => 1450,
        };
        if tuning.quality == Quality::Custom {
            self.target = self.budget();
            self.fps = tuning.max_fps.clamp(1, 60);
        } else {
            self.target = initial.min(self.budget());
            self.fps = 24.min(self.fps_limit());
        }
        self.good = 0;
        self.bad = 0;
    }

    fn budget(&self) -> u32 {
        let kbps = self.tuning.max_kbps;
        if kbps != 0 {
            // 25 packets per second plus RDP and TLS framing.
            let reserve = if self.audio { audio_kbps(kbps) + 22 } else { 0 };
            return (kbps.min(100_000) * 85 / 100)
                .saturating_sub(reserve)
                .max(32);
        }
        let base = (self.pixels / 500).clamp(900, 18_000);
        match self.tuning.quality {
            Quality::Smooth => base * 2 / 3,
            Quality::Sharp => base * 2,
            _ => base,
        }
    }

    fn fps_limit(&self) -> u32 {
        let max = self.tuning.max_fps.clamp(1, 60);
        if self.tuning.quality == Quality::Custom {
            return max;
        }
        let adaptive = match self.target {
            0..=150 => 4,
            151..=350 => 8,
            351..=750 => 15,
            751..=1500 => 24,
            1501..=3000 => 30,
            _ => 60,
        };
        max.min(match self.tuning.quality {
            Quality::Text => (adaptive * 2 / 3).clamp(2, 24),
            Quality::Smooth => adaptive * 5 / 4,
            _ => adaptive,
        })
    }

    pub fn kbps(&self) -> u32 {
        self.target
    }
    /// Media Foundation assigns a frame budget from a fixed nominal clock.
    /// Adjust the bits per nominal second while the capture clock changes,
    /// avoiding a transform reset (and a large IDR) for every FPS change.
    pub fn encoder_kbps(&self) -> u32 {
        // Avoid an oversized per-frame budget when the encoder is already
        // bottlenecked on a low-rate link. A 3 fps scheduler must not make
        // a 100 kbps target turn into a 1 Mbps encoder.
        let divisor = self.fps.max(20);
        (self.target * 30 / divisor).clamp(1, 100_000)
    }
    pub fn interval(&self) -> Duration {
        Duration::from_micros(1_000_000 / u64::from(self.fps))
    }

    pub fn window(&self) -> u32 {
        // Large windows hide latency but increase head-of-line blocking.
        if self.target < 700 {
            return 2;
        }
        if self.min_rtt == u32::MAX || self.min_rtt.saturating_mul(self.fps) <= 1000 {
            return 2;
        }
        (2 + self.min_rtt.min(250) * self.fps / 1000).clamp(3, 4)
    }

    pub fn refine_frames(&self) -> u8 {
        match self.tuning.quality {
            Quality::Text => 45,
            Quality::Sharp => 36,
            Quality::Smooth => 12,
            _ => 30,
        }
    }

    /// One sample per 500 ms. The network's baseline may already be hundreds
    /// of ms; use the delay added by the queue, not a fixed absolute RTT.
    pub fn sample(&mut self, feedback: Feedback, active: bool) {
        if feedback.baseline != 0 {
            self.min_rtt = feedback.baseline;
        }
        if feedback.rtt != 0 {
            self.min_rtt = self.min_rtt.min(feedback.rtt);
        }
        let excess = feedback
            .rtt
            .saturating_sub(self.min_rtt)
            .saturating_sub(feedback.serialization);
        let observed = feedback.goodput.min(100_000);
        let budget = self.budget();
        if active && feedback.startup && observed != 0 {
            // The first complete frame is itself a throughput probe. Don't
            // keep streaming at LAN rates when it took seconds to arrive.
            self.target = self.target.min((observed * 84 / 100).max(96)).min(budget);
            self.fps = self.fps.min(self.fps_limit());
            return;
        }
        // Delivery measured across a short train of overlapping updates is
        // a lower bound, even if a large frame incurred extra latency. Don't
        // mistake its own size for evidence of a still slower network.
        let reachable = (observed * 74 / 100).clamp(96, budget.max(96)).min(budget);
        if active && !feedback.stalled && self.target < reachable {
            self.target = (self.target + (self.target / 2).max(120)).min(reachable);
            self.fps = (self.fps + 5).min(self.fps_limit());
        }
        if feedback.stalled || active && excess > 120 {
            self.good = 0;
            self.bad = self.bad.saturating_add(1);
            if feedback.stalled || excess > 450 || self.bad >= 2 {
                let percent = if feedback.stalled || excess > 450 {
                    56
                } else {
                    76
                };
                let min_rate = if feedback.stalled {
                    96
                } else {
                    reachable.min(self.target)
                };
                self.target = (self.target * percent / 100).max(min_rate).min(budget);
                // Preserve temporal prediction while lowering bitrate first.
                // Large scroll distances can otherwise make every P frame
                // as expensive as the preceding high-motion frame.
                let floor = if self.target >= 700 {
                    20
                } else if self.target >= 350 {
                    12
                } else {
                    6
                };
                self.fps = (self.fps * 4 / 5).max(floor).min(self.fps_limit());
                self.bad = 0;
            }
        } else if active && excess < 60 {
            self.bad = 0;
            self.good += 1;
            if self.good >= 3 {
                self.target = (self.target + (self.target / 8).clamp(48, 350)).min(self.budget());
                self.fps = (self.fps + 3).min(self.fps_limit());
                self.good = 0;
            }
        } else {
            self.good = 0;
            self.bad = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(kbps: u32) -> Rate {
        Rate::new(
            Tuning {
                quality: Quality::Auto,
                max_fps: 30,
                max_kbps: kbps,
            },
            1920 * 1080,
            false,
        )
    }

    #[test]
    fn a_short_link_does_not_buffer_three_pictures() {
        let mut rate = new(0);
        assert_eq!(rate.window(), 2);
        rate.sample(Feedback { rtt: 12, baseline: 10, ..Default::default() }, true);
        assert_eq!(rate.window(), 2);
        rate.sample(Feedback { rtt: 155, baseline: 115, ..Default::default() }, true);
        assert!((3..=4).contains(&rate.window()));
    }

    #[test]
    fn tolerate_base_delay_and_single_spike_then_cut_and_recover() {
        let mut rate = new(0);
        let mut sample = Feedback {
            baseline: 300,
            rtt: 320,
            ..Default::default()
        };
        for _ in 0..6 {
            rate.sample(sample, true);
        }
        let good = rate.kbps();
        assert!(good > 1450);
        sample.rtt = 515;
        rate.sample(sample, true);
        assert_eq!(rate.kbps(), good);
        rate.sample(sample, true);
        let low = rate.kbps();
        assert!(low < good);
        sample.rtt = 320;
        for _ in 0..3 {
            rate.sample(sample, true);
        }
        assert!(rate.kbps() > low);
    }

    #[test]
    fn idle_does_not_probe_up_and_caps_apply_to_all_presets() {
        for cap in [64, 256, 512, 1_000, 2_000, 5_000, 100_000] {
            let mut rate = new(cap);
            let initial = rate.kbps();
            for _ in 0..20 {
                rate.sample(Feedback::default(), false);
            }
            assert_eq!(rate.kbps(), initial);
            for _ in 0..200 {
                rate.sample(Feedback::default(), true);
            }
            assert!(rate.kbps() <= cap);
            assert!(rate.fps <= 30);
        }
    }

    #[test]
    fn stale_ack_does_not_keep_cutting_an_idle_desktop() {
        let mut rate = new(0);
        let delayed = Feedback {
            rtt: 1000,
            baseline: 25,
            ..Default::default()
        };
        for _ in 0..15 {
            rate.sample(delayed, false);
        }
        assert_eq!(rate.target, 1450);
        rate.sample(delayed, true);
        assert!(rate.target < 1450);
    }

    #[test]
    fn slow_first_frame_is_a_probe_and_steady_delivery_restores_the_rate() {
        let mut rate = new(0);
        let mut ack = Feedback {
            rtt: 2100,
            baseline: 80,
            goodput: 248,
            serialization: 2065,
            fresh: true,
            startup: true,
            ..Default::default()
        };
        rate.sample(ack, true);
        assert_eq!(rate.target, 208);
        ack.startup = false;
        ack.rtt = 500;
        ack.serialization = 160;
        for _ in 0..15 {
            rate.sample(ack, true);
        }
        assert!(rate.target >= 180);
        ack.goodput = 1995;
        ack.rtt = 125;
        ack.serialization = 32;
        for _ in 0..10 {
            rate.sample(ack, true);
        }
        assert!(rate.target >= 1400);
        assert!(rate.fps >= 20);
    }
}
