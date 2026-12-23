//! Resume quickly after an outage. QUIC doubles its probe interval while a path
//! is dead, and a full congestion window keeps everything else from leaving. An
//! acknowledgment delayed by the outage then inflates its timers even further.
//! Let one fresh packet through at a steady pace until the peer confirms one.
use quinn::{
    Connection, ConnectionError, SendDatagramError,
    congestion::{Controller, ControllerFactory, CubicConfig},
};
use quinn_proto::RttEstimator;
use std::{
    any::Any,
    ops::Deref,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::{sync::Notify, time::sleep_until};

const INTERVAL: Duration = Duration::from_millis(250);
/// Probe less often once an outage has lasted this long.
const LONG: Duration = Duration::from_secs(30);
const LONG_INTERVAL: Duration = Duration::from_secs(1);
// Round trips measured across an outage can be far too long.
const MAX_RTT: Duration = Duration::from_secs(1);
// Room for one full packet, beyond the regular congestion window.
const ALLOWANCE: u64 = 1500;

#[derive(Default)]
struct State {
    /// Since when something we sent has gone without any confirmation
    waiting: Option<Instant>,
    /// The first probe of this outage
    probing: Option<Instant>,
    allowance: u64,
}

impl State {
    fn acknowledged(&mut self, sent: Instant, now: Instant) {
        // Old packets can be confirmed late. Only a packet from after the first
        // probe shows that the path works again and refreshes QUIC's timers.
        if self.probing.is_none_or(|probing| sent >= probing) {
            *self = Self {
                waiting: self.waiting.map(|_| now),
                ..Self::default()
            };
        }
    }

    /// Returns when to look again, after allowing a probe if one is due.
    fn check(&mut self, patience: Duration, now: Instant) -> Option<(Instant, bool)> {
        let due = self.waiting? + patience;
        if now < due {
            return Some((due, false));
        }
        let probing = *self.probing.get_or_insert(now);
        self.allowance += ALLOWANCE;
        let interval = if now - probing < LONG {
            INTERVAL
        } else {
            LONG_INTERVAL
        };
        Some((now + interval, true))
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    sent: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Watches one connection, from its congestion controller. Clones share state.
#[derive(Clone, Default)]
pub struct Outage(Arc<Shared>);

impl Outage {
    async fn probe(self, conn: Connection) {
        let watch = async {
            loop {
                let patience = Duration::from_millis(500) + 2 * conn.rtt().min(MAX_RTT);
                let next = self.0.state().check(patience, Instant::now());
                let Some((at, probe)) = next else {
                    self.0.sent.notified().await;
                    continue;
                };
                if probe {
                    // Empty, so the peer ignores it. The packet itself matters.
                    let _ = conn.send_datagram(Vec::new().into());
                }
                sleep_until(at.into()).await;
            }
        };
        tokio::select! {
            _ = conn.closed() => {}
            () = watch => {}
        }
    }
}

/// An authenticated connection that resumes soon after an outage.
#[derive(Clone)]
pub struct Link {
    pub conn: Connection,
    outage: Outage,
}

impl Link {
    /// `outage` must be the congestion controller of `conn`.
    pub fn new(conn: Connection, outage: Outage, probes: bool) -> Self {
        if probes {
            tokio::spawn(outage.clone().probe(conn.clone()));
        }
        Self { conn, outage }
    }

    /// Call after writing to a stream. Its confirmation is now awaited.
    pub fn sent(&self) {
        let mut state = self.outage.0.state();
        if state.waiting.is_none() {
            state.waiting = Some(Instant::now());
            self.outage.0.sent.notify_one();
        }
    }

    pub fn send_datagram(&self, bytes: Vec<u8>) -> Result<(), SendDatagramError> {
        self.conn.send_datagram(bytes.into())?;
        self.sent();
        Ok(())
    }

    /// The next datagram with content. Empty ones only probe the path.
    pub async fn read_datagram(&self) -> Result<impl Deref<Target = [u8]>, ConnectionError> {
        loop {
            let packet = self.conn.read_datagram().await?;
            if !packet.is_empty() {
                return Ok(packet);
            }
        }
    }
}

impl ControllerFactory for Outage {
    fn build(self: Arc<Self>, now: Instant, mtu: u16) -> Box<dyn Controller> {
        Box::new(Probing {
            inner: Arc::new(CubicConfig::default()).build(now, mtu),
            outage: (*self).clone(),
        })
    }
}

/// The default congestion controller, with room for probes.
struct Probing {
    inner: Box<dyn Controller>,
    outage: Outage,
}

impl Controller for Probing {
    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.inner.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.outage.0.state().acknowledged(sent, now);
        self.inner.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        if in_flight == 0 {
            *self.outage.0.state() = State::default();
        }
        self.inner
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.inner
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.inner.on_mtu_update(new_mtu);
    }

    fn window(&self) -> u64 {
        self.inner.window() + self.outage.0.state().allowance
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            inner: self.inner.clone_box(),
            outage: self.outage.clone(),
        })
    }

    fn initial_window(&self) -> u64 {
        self.inner.initial_window()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self.inner.into_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATIENCE: Duration = Duration::from_millis(600);

    #[test]
    fn only_a_packet_sent_during_the_outage_ends_probing() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut state = State::default();
        assert_eq!(state.check(PATIENCE, start), None);

        state.waiting = Some(start);
        assert_eq!(state.check(PATIENCE, at(10)), Some((at(600), false)));
        assert_eq!(state.check(PATIENCE, at(600)), Some((at(850), true)));
        assert_eq!(state.check(PATIENCE, at(850)), Some((at(1100), true)));
        assert_eq!(state.allowance, 2 * ALLOWANCE);

        state.acknowledged(at(5), at(900));
        assert_eq!(state.check(PATIENCE, at(1100)), Some((at(1350), true)));
        state.acknowledged(at(850), at(1200));
        assert_eq!(state.allowance, 0);
        assert_eq!(state.check(PATIENCE, at(1200)), Some((at(1800), false)));
    }

    #[test]
    fn steady_confirmations_never_trigger_a_probe() {
        let start = Instant::now();
        let mut state = State {
            waiting: Some(start),
            ..State::default()
        };
        for n in 1..100 {
            let now = start + n * INTERVAL;
            state.acknowledged(now - INTERVAL, now);
            assert!(!state.check(PATIENCE, now).unwrap().1);
        }
    }

    #[test]
    fn long_outages_are_probed_less_often() {
        let start = Instant::now();
        let mut state = State {
            waiting: Some(start),
            ..State::default()
        };
        state.check(PATIENCE, start + PATIENCE);
        let later = start + PATIENCE + LONG;
        assert_eq!(
            state.check(PATIENCE, later),
            Some((later + LONG_INTERVAL, true))
        );
    }
}
