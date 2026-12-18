use std::{collections::VecDeque, time::Duration};
use tokio::time::Instant;

struct Pending {
    id: u64,
    sent: Instant,
    retry: Instant,
    first: bool,
    unreliable: bool,
}

/// Measure the whole trip through the client repaint, not just QUIC delivery.
#[derive(Default)]
pub(super) struct Delivery {
    pending: VecDeque<Pending>,
    baseline: Option<Duration>,
    late: u8,
}

impl Delivery {
    pub fn sent(&mut self, id: u64, unreliable: bool, delay: Duration, now: Instant) {
        // Expiring the wait doesn't mean the queue drained. Keep timing
        // late replies, but start afresh after an idle gap.
        if self
            .pending
            .back()
            .is_some_and(|p| now - p.sent >= Duration::from_secs(1))
        {
            self.pending.clear();
            self.late = 0;
        }
        if self.pending.len() == 32 {
            self.pending.pop_front();
        }
        self.pending.push_back(Pending {
            id,
            sent: now,
            retry: now + delay,
            unreliable,
            first: self.pending.is_empty(),
        });
    }

    pub fn ack(&mut self, id: u64, now: Instant) {
        // ACKs are cumulative. Never time a skipped frame or count a stale ACK twice.
        let Some(i) = self.pending.iter().position(|p| p.id == id) else {
            return;
        };
        let frame = &self.pending[i];
        let elapsed = now - frame.sent;
        // The first frame after draining can establish a new, longer RTT.
        let base = self.baseline.get_or_insert(elapsed);
        if frame.first || elapsed < *base {
            *base = elapsed;
        }
        self.pending.drain(..=i);
        // A single delayed ACK can just be jitter or packet loss.
        self.late = if elapsed > *base + Duration::from_millis(25) {
            self.late.saturating_add(1)
        } else {
            0
        };
    }

    pub fn idle_repair(&self) -> Option<Instant> {
        let last = self.pending.back()?;
        last.unreliable.then_some(last.retry)
    }

    pub fn deadline(&self, due: Instant) -> Instant {
        if self.late >= 2
            && let Some(last) = self.pending.back()
        {
            due.max(last.retry)
        } else {
            due
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn growth_limits_publication_until_caught_up_then_relearns_the_path() {
        let mut d = Delivery::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let retry = Duration::from_millis(500);
        for id in 1..=5 {
            d.sent(id, true, retry, at(30 * id));
        }
        d.ack(1, at(230));
        d.ack(2, at(261));
        assert_eq!(d.deadline(at(270)), at(270));
        d.ack(3, at(330));
        d.ack(3, at(335));
        assert_eq!(d.deadline(at(340)), at(340));
        d.ack(4, at(400));
        d.ack(2, at(410));
        d.ack(100, at(415));
        assert_eq!(d.deadline(at(420)), at(650));
        d.ack(5, at(430));
        assert_eq!(d.deadline(at(430)), at(430));
        d.sent(6, true, retry, at(430));
        d.ack(6, at(730));
        d.sent(7, true, retry, at(740));
        assert_eq!(d.deadline(at(760)), at(760));
    }

    #[test]
    fn missing_ack_cannot_starve_redraws_or_poison_new_samples() {
        let mut d = Delivery::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let retry = Duration::from_millis(200);
        for id in 1..=5 {
            d.sent(id, true, retry, at(10 * id));
        }
        d.ack(1, at(80));
        d.ack(3, at(150));
        d.ack(4, at(180));
        assert_eq!(d.deadline(at(190)), at(250));
        d.sent(6, true, retry, at(250));
        d.ack(6, at(260));
        d.ack(5, at(265));
        assert_eq!(d.deadline(at(270)), at(270));
    }
}
