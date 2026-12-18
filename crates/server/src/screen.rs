mod delivery;
use crate::{Pty, input};
use anyhow::Result;
use delivery::Delivery;
use rtty_protocol::{Event, Size};
use rtty_screen::Terminal;
use rtty_transport::Server;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

// No periodic wakeups when idle. A missed datagram at the end of a burst is
// repaired reliably even when there is never another PTY write.
struct Schedule {
    delivery: Delivery,
    interval: Duration,
    next: Instant,
    dirty: bool,
    full: bool,
    repair: Option<(u64, Instant)>,
    sync_deadline: Option<Instant>,
    batch: Option<Instant>,
}

impl Schedule {
    fn new(fps: u16) -> Self {
        Self {
            delivery: Delivery::default(),
            interval: Duration::from_secs_f64(1.0 / f64::from(fps)),
            next: Instant::now(),
            dirty: true,
            full: true,
            repair: None,
            sync_deadline: None,
            batch: None,
        }
    }
    // DEC 2026 can span many PTY reads. Never let a missing end sequence
    // stall the display indefinitely, even if output keeps arriving.
    fn redraw(&mut self, synchronized: bool, now: Instant) -> bool {
        self.dirty = true;
        if !synchronized {
            self.sync_deadline = None;
            return true;
        }
        now >= *self
            .sync_deadline
            .get_or_insert(now + Duration::from_millis(150))
    }
    // One action can produce several writes or even several complete redraws.
    // Bound the wait from the first write, never the most recent one.
    fn batch(&mut self, now: Instant, interactive: bool) {
        if interactive || now >= self.next {
            self.batch.get_or_insert(now + Duration::from_millis(4));
        }
    }
    fn deadline(&self) -> Option<Instant> {
        if self.dirty {
            let due = self.sync_deadline.or(self.batch).unwrap_or(self.next);
            Some(if self.full {
                due
            } else {
                self.delivery.deadline(due)
            })
        } else {
            self.repair.map(|(_, at)| at)
        }
    }
    fn sent(&mut self, id: u64, unreliable: bool, delay: Duration, now: Instant) {
        // Keep the original cadence across timer jitter, but don't catch up
        // missed frames in a burst after an idle period or a slow encode.
        // An early key response doesn't consume the next animation tick.
        if now >= self.next {
            self.next += self.interval;
            if self.next <= now {
                self.next = now + self.interval;
            }
        }
        self.batch = None;
        self.dirty = false;
        self.full = false;
        self.delivery.sent(id, now, delay);
        self.repair = unreliable.then_some((id, now + delay));
    }
    fn ack(&mut self, id: u64) {
        self.delivery.ack(id, Instant::now());
        if self.repair.is_some_and(|(last, _)| last == id) {
            self.repair = None;
        }
    }
}

pub async fn run(
    server: Server,
    mut pty: Pty,
    mut output: crate::pty::Output,
    size: Size,
    fps: u16,
) -> Result<()> {
    let (mut session, writer) = server.start();
    tokio::pin!(writer);
    let mut term = Terminal::new(size);
    let mut clock = Schedule::new(fps);
    let mut awaiting_response = false;
    loop {
        let deadline = clock.deadline();
        tokio::select! {
            result = &mut writer => return result,
            event = session.events.recv() => {
                match event? {
                    Event::Input(bytes) => {
                        // PTYs don't label replies. Give the next write after a
                        // short input a fast path, not every chunk of a paste.
                        awaiting_response = bytes.len() <= 32;
                        input(&pty,bytes).await?;
                    }
                    Event::Ack(id) => {clock.ack(id); term.acknowledge(id);}
                    Event::Resize(size) => {
                        pty.resize(size)?;
                        term.resize(size);
                        clock.dirty = true;
                        clock.full = true;
                    }
                    Event::Resync => {clock.dirty = true; clock.full = true;}
                    Event::Disconnect => return Ok(()),
                }
                continue;
            }
            output = output.recv() => {
                let Some(bytes) = output else {
                    session.publish(term.frame(true)?,Some(pty.exit_code()?))?;
                    return writer.await;
                };
                let response = term.process(&bytes?);
                if !response.is_empty() { pty.write(response).await?; }
                let now = Instant::now();
                let holding = term.holding_redraw();
                if !clock.redraw(holding, now) {continue;}
                let interactive = std::mem::take(&mut awaiting_response);
                clock.batch(now, interactive);
                continue;
            }
            _ = async {sleep_until(deadline.unwrap()).await}, if deadline.is_some() => {}
        }
        let frame = term.frame(clock.full || !clock.dirty)?;
        let id = frame.id;
        let unreliable = session.publish(frame, None)?;
        let now = Instant::now();
        clock.sent(id, unreliable, session.retry_delay(), now);
        // A published snapshot can already have a partial successor.
        if term.holding_redraw() && clock.sync_deadline.is_none() {
            clock.redraw(true, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synchronized_writes_hold_redraws_until_end_or_fixed_deadline() {
        let mut c = Schedule::new(120);
        let start = c.next;
        assert!(!c.redraw(true, start));
        let deadline = c.deadline().unwrap();
        assert!(!c.redraw(true, start + Duration::from_millis(50)));
        assert_eq!(c.deadline(), Some(deadline));
        assert!(c.redraw(true, deadline));
        assert!(c.redraw(false, deadline));
        assert_eq!(c.deadline(), Some(start));
    }
    #[test]
    fn a_burst_has_one_deadline_unless_a_synchronized_redraw_opens() {
        let mut c = Schedule::new(60);
        let now = c.next;
        c.sent(1, false, Duration::ZERO, now);
        c.redraw(false, now);
        c.batch(now, true);
        let due = c.deadline().unwrap();
        assert!(due > now && due < c.next);
        c.batch(now + Duration::from_millis(2), true);
        assert_eq!(c.deadline(), Some(due));
        assert!(!c.redraw(true, now));
        assert!(c.deadline().unwrap() > due);
        c.redraw(false, due);
        assert_eq!(c.deadline(), Some(due));
        c.sent(2, false, Duration::ZERO, due);
        assert!(c.deadline().is_none());
    }
    #[test]
    fn jitter_does_not_accumulate_and_idle_time_cannot_bank_frames() {
        let mut c = Schedule::new(60);
        let start = c.next;
        for i in 0..60 {
            c.sent(i, false, Duration::ZERO, c.next + Duration::from_millis(2));
        }
        assert_eq!(c.next, start + c.interval * 60);
        let after_pause = start + Duration::from_secs(5);
        c.sent(61, false, Duration::ZERO, after_pause);
        assert_eq!(c.next, after_pause + c.interval);
    }
    #[test]
    fn immediate_key_replies_leave_animation_deadline_in_place() {
        let mut c = Schedule::new(60);
        let start = c.next;
        c.sent(1, false, Duration::ZERO, start);
        let tick = c.next;
        c.sent(
            2,
            true,
            Duration::from_millis(80),
            start + Duration::from_millis(2),
        );
        c.dirty = true;
        assert_eq!(c.deadline(), Some(tick));
    }
    #[test]
    fn only_latest_ack_cancels_idle_repair() {
        let mut c = Schedule::new(60);
        c.sent(5, true, Duration::from_millis(80), c.next);
        c.ack(4);
        assert!(c.deadline().is_some());
        c.ack(5);
        assert!(c.deadline().is_none());
    }
    #[test]
    fn pressure_only_defers_replaceable_redraws() {
        let mut c = Schedule::new(60);
        let start = c.next;
        let at = |ms| start + Duration::from_millis(ms);
        for id in 1..=4 {
            c.sent(id, true, Duration::from_millis(300), at(20 * id));
        }
        c.delivery.ack(1, at(120));
        c.delivery.ack(2, at(190));
        c.delivery.ack(3, at(230));
        assert_eq!(c.deadline(), Some(at(380)));
        c.redraw(false, at(240));
        c.batch(at(240), true);
        assert_eq!(c.deadline(), Some(at(380)));
        c.full = true;
        assert_eq!(c.deadline(), Some(at(244)));
    }
    #[test]
    fn queued_output_uses_frame_budget_not_round_trip_time() {
        let mut c = Schedule::new(60);
        c.sent(1, true, Duration::from_millis(200), c.next);
        let repair = c.deadline().unwrap();
        c.dirty = true;
        assert_eq!(
            repair - c.deadline().unwrap(),
            Duration::from_millis(200) - Duration::from_secs_f64(1.0 / 60.0)
        );
    }
}
