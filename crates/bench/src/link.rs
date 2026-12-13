//! Local QUIC path only. Never alter the host's routing or traffic control.
use anyhow::{Context, Result};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    io::{self, ErrorKind},
    net::{SocketAddr, UdpSocket},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[derive(clap::Args)]
pub struct Link {
    /// Added round-trip delay for local native/screen trials (Linux loopback)
    #[arg(long, conflicts_with_all = ["host", "startup"])]
    pub rtt_ms: Option<u16>,
    /// Downstream Mbps with a 25 ms queue (default: unlimited)
    #[arg(long, requires = "rtt_ms", value_parser = clap::value_parser!(u16).range(1..))]
    pub mbps: Option<u16>,
}

impl Link {
    pub fn run<T>(&self, trial: impl FnOnce(Option<SocketAddr>) -> Result<T>) -> Result<T> {
        let Some(ms) = self.rtt_ms else {
            return trial(None);
        };
        let socket = UdpSocket::bind("127.0.0.2:0").context("binding loopback relay")?;
        let addr = socket.local_addr()?;
        let delay = Duration::from_micros(u64::from(ms) * 500);
        let rate = self.mbps.map(|n| f64::from(n) * 125_000.);
        let (done, stop) = mpsc::channel();
        let relay = thread::spawn(move || forward(socket, stop, delay, rate));
        let result = trial(Some(addr));
        drop(done);
        let drops = relay.join().expect("relay panicked")?;
        println!(
            "  Added RTT {ms} ms, downstream {} Mbps, queue drops {drops}",
            self.mbps
                .map_or_else(|| "unlimited".into(), |n| n.to_string())
        );
        result
    }
}

fn forward(
    socket: UdpSocket,
    stop: mpsc::Receiver<()>,
    delay: Duration,
    rate: Option<f64>,
) -> io::Result<usize> {
    let server = SocketAddr::from(([127, 0, 0, 1], socket.local_addr()?.port()));
    let mut client = None;
    let mut pending = BinaryHeap::<Reverse<(Instant, SocketAddr, Vec<u8>)>>::new();
    let mut buf = [0; 65536];
    let mut tail = Instant::now();
    let mut drops = 0;
    while matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
        let mut wait = Duration::from_millis(20);
        while let Some(Reverse((due, _, _))) = pending.peek() {
            let left = due.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                wait = wait.min(left);
                break;
            }
            let Reverse((_, dest, data)) = pending.pop().unwrap();
            socket.send_to(&data, dest)?;
        }
        socket.set_read_timeout(Some(wait))?;
        let (n, from) = match socket.recv_from(&mut buf) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            other => other?,
        };
        let mut at = Instant::now();
        let dest = if from == server {
            let Some(peer) = client else { continue };
            if let Some(rate) = rate {
                if tail > at + Duration::from_millis(25) {
                    drops += 1;
                    continue;
                }
                tail = tail.max(at) + Duration::from_secs_f64(n as f64 / rate);
                at = tail;
            }
            peer
        } else if from.ip().is_loopback() {
            client = Some(from);
            server
        } else {
            continue;
        };
        pending.push(Reverse((at + delay, dest, buf[..n].to_vec())));
    }
    Ok(drops)
}
