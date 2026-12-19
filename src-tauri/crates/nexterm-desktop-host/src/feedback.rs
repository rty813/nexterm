//! Fresh delivery measurements from EGFX acknowledgements. An ACK includes
//! time spent transmitting that frame. Distinguish it from queueing behind
//! previous frames, and don't repeatedly charge a slow first key frame.
use std::{
    collections::VecDeque,
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

use ironrdp_server::autodetect::AutoDetectHandles;

use crate::quality::Feedback;

#[derive(Clone, Default)]
pub(crate) struct Timing(Arc<Mutex<History>>);

impl Timing {
    pub fn acknowledged(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).ack_count > 0
    }

    pub fn sent(&self, id: u32, bytes: usize) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sent(id, bytes, Instant::now());
    }

    pub fn ack(&self, id: u32) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .ack(id, Instant::now());
    }

    pub fn reset(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = History::default();
    }

    pub fn snapshot(&self, now: Instant, network: &AutoDetectHandles, inflight: u32) -> Feedback {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot(now, network, inflight)
    }
}

struct Pending {
    id: u32,
    start: Instant,
    bytes: u32,
}

#[derive(Default)]
pub(crate) struct History {
    sent: VecDeque<Pending>,
    last_ack: Option<Instant>,
    ack_count: u32,
    recent_base: VecDeque<(Instant, u32)>,
    recent_rates: VecDeque<(Instant, u32)>,
    delivery: VecDeque<(Instant, u32, u32)>,
    delivered_kbps: u32,
    rtt: u32,
    last_bytes: u32,
    bandwidth_generation: u32,
    fresh: bool,
    startup: bool,
    bulk: bool,
}

impl History {
    pub(crate) fn sent(&mut self, id: u32, bytes: usize, now: Instant) {
        // The channel may suspend acknowledgments. Never retain an unbounded
        // history, even when a client resumes much later.
        if self.sent.len() == 8 {
            self.sent.pop_front();
        }
        self.sent.push_back(Pending {
            id,
            start: now,
            bytes: bytes as u32,
        });
    }

    pub(crate) fn ack(&mut self, id: u32, now: Instant) {
        let Some(slot) = self.sent.iter().position(|p| p.id == id) else {
            return;
        };
        let Some(frame) = self.sent.remove(slot) else {
            return;
        };
        fn elapsed(now: Instant, then: Instant) -> u32 {
            now.saturating_duration_since(then)
                .as_millis()
                .clamp(1, 60_000) as u32
        }
        self.rtt = elapsed(now, frame.start);
        self.last_bytes = frame.bytes;
        self.fresh = true;
        self.ack_count = self.ack_count.saturating_add(1);

        // A single large update bounds useful throughput, even when RTT is
        // unknown. With overlapping frames the ACK spacing is a better
        // estimate. Clamp it to discount ACKs bunched by the scheduler.
        if frame.bytes >= 2048 {
            self.bulk = true;
            let time = self
                .last_ack
                .map(|then| elapsed(now, then))
                .unwrap_or(self.rtt)
                .clamp((self.rtt / 4).max(1), self.rtt);
            let kbps = (u64::from(frame.bytes) * 8 / u64::from(time)).min(100_000) as u32;
            if time >= 8 && kbps >= 48 {
                self.observe_rate(now, kbps);
                if self.ack_count == 1 {
                    self.startup = true;
                }
            }
        }
        // Tiny frames, including static refinements, reveal base delay but
        // never imply that the available bandwidth has collapsed.
        if self.recent_base.len() >= 48 {
            self.recent_base.pop_front();
        }
        self.recent_base.push_back((now, self.rtt));
        if self.delivery.len() >= 128 {
            self.delivery.pop_front();
        }
        self.delivery.push_back((now, frame.bytes, self.rtt));
        self.last_ack = Some(now);
    }

    // A smooth, small desktop can be source-limited. The time between
    // pictures then tells us more about the capture clock than the link.
    // Use recent small acknowledgements as the baseline for larger ones.
    // Require repeated samples, discount the small picture's bytes and
    // include a timer margin. This hint must never raise the encoder rate.
    fn headroom(&self, now: Instant) -> u32 {
        let small = self
            .delivery
            .iter()
            .filter(|&&(t, bytes, _)| {
                bytes <= 1024 && now.saturating_duration_since(t) < Duration::from_secs(8)
            })
            .min_by_key(|&&(_, _, ms)| ms);
        let Some(&(_, small_bytes, base)) = small else {
            return 0;
        };
        let mut rates = Vec::new();
        for &(at, bytes, ms) in self.delivery.iter().rev() {
            if now.saturating_duration_since(at) > Duration::from_secs(2) {
                break;
            }
            if bytes >= 2048 {
                let extra = ms.saturating_sub(base) + 8;
                rates.push(
                    (u64::from(bytes - small_bytes) * 8 / u64::from(extra)).min(100_000) as u32,
                );
            }
        }
        if rates.len() < 4 {
            return 0;
        }
        rates.sort_unstable();
        rates[(rates.len() - 1) / 2]
    }

    fn observe_rate(&mut self, now: Instant, kbps: u32) {
        if self.recent_rates.len() >= 24 {
            self.recent_rates.pop_front();
        }
        self.recent_rates.push_back((now, kbps));
    }

    pub(crate) fn snapshot(
        &mut self,
        now: Instant,
        network: &AutoDetectHandles,
        inflight: u32,
    ) -> Feedback {
        let generation = network.bandwidth_generation.load(Ordering::Acquire);
        if self.bandwidth_generation != generation {
            self.bandwidth_generation = generation;
            let kbps = network.bandwidth.load(Ordering::Relaxed);
            if (48..=100_000).contains(&kbps) {
                self.observe_rate(now, kbps);
            }
        }
        // Expire old route minima and old throughput measurements after a
        // change of link. Use a high percentile rather than a single peak.
        self.recent_rates
            .retain(|(t, _)| now.saturating_duration_since(*t) < Duration::from_secs(8));
        self.recent_base
            .retain(|(t, _)| now.saturating_duration_since(*t) < Duration::from_secs(12));
        let mut rates: Vec<_> = self.recent_rates.iter().map(|(_, v)| *v).collect();
        rates.sort_unstable();
        self.delivered_kbps = rates.get(rates.len() * 3 / 4).copied().unwrap_or(0);
        let mut base = self.recent_base.iter().map(|(_, v)| *v).min().unwrap_or(0);
        let probe = network.rtt.load(Ordering::Relaxed);
        if probe != u32::MAX && self.ack_count < 4 {
            base = if base == 0 { probe } else { probe.min(base) }.max(1);
        }
        let serialization = |bytes: u32| {
            if self.delivered_kbps > 0 {
                (u64::from(bytes) * 8 / u64::from(self.delivered_kbps)).min(20_000) as u32
            } else {
                0
            }
        };
        let stall = inflight > 0
            && self.ack_count > 0
            && self.sent.front().is_some_and(|p| {
                let ms = base + serialization(p.bytes) + 850;
                now.saturating_duration_since(p.start) > Duration::from_millis(ms.into())
            });
        let rtt = if inflight == 0 && !self.fresh && probe != u32::MAX {
            probe
        } else {
            self.rtt
        };
        Feedback {
            rtt,
            baseline: base,
            inflight,
            stalled: stall,
            goodput: self.delivered_kbps,
            headroom_kbps: self.headroom(now),
            serialization: serialization(self.last_bytes),
            fresh: std::mem::take(&mut self.fresh),
            startup: std::mem::take(&mut self.startup),
            bulk: std::mem::take(&mut self.bulk),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_hint_needs_recent_small_and_bulk_acknowledgements() {
        let mut history = History::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        history.delivery.push_back((start, 500, 90));
        for n in 1..=8 {
            history.delivery.push_back((at(n * 125), 4500, 215));
        }
        assert!(history.headroom(at(1000)) <= 256);
        history.delivery.push_back((at(1100), 4500, 91));
        assert!(history.headroom(at(1100)) <= 256);
        for n in 1..=8 {
            history.delivery.push_back((at(2500 + n * 125), 4500, 102));
        }
        assert_eq!(history.headroom(at(3500)), 1600);
        assert_eq!(history.headroom(at(7000)), 0);
        for n in 1..=8 {
            history.delivery.push_back((at(8500 + n * 125), 4500, 102));
        }
        assert_eq!(history.headroom(at(9500)), 0);
    }

    #[test]
    fn cold_start_stale_data_and_bursty_ack_spacing() {
        let network = AutoDetectHandles::default();
        let mut h = History::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        h.sent(1, 64_000, start);
        h.ack(1, at(2080));
        let initial = h.snapshot(at(2100), &network, 0);
        assert!(initial.fresh && initial.startup);
        assert!((240..=255).contains(&initial.goodput));
        assert!(!h.snapshot(at(2250), &network, 0).fresh);
        h.sent(2, 200, at(2220));
        h.ack(2, at(2304));
        h.sent(3, 5_000, at(2240));
        h.ack(3, at(2460));
        let sample = h.snapshot(at(2600), &network, 0);
        assert_eq!(sample.baseline, 84);
        assert!((240..=260).contains(&sample.goodput));
        assert!(sample.serialization >= 150);
        assert!(!sample.startup);
        let expired = h.snapshot(at(18_000), &network, 0);
        assert_eq!(expired.goodput, 0);
        assert!(!expired.fresh);
    }
}
