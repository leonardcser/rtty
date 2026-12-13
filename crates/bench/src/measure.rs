use crate::Plan;
use anyhow::{Context, Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub struct Stats {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub loaded_p50: f64,
    pub loaded_p95: f64,
    pub sparse: Motion,
    pub dense: Motion,
    pub kib: f64,
}

pub struct Motion {
    pub seen: usize,
    pub fps: Option<f64>,
    pub gap_p95: Option<f64>,
    pub gap_max: Option<f64>,
}

impl Motion {
    fn from_markers(times: &[Instant]) -> Self {
        let mut gaps: Vec<_> = times
            .windows(2)
            .map(|w| (w[1] - w[0]).as_secs_f64() * 1000.)
            .collect();
        gaps.sort_by(f64::total_cmp);
        // Only intervals between observed markers measure steady animation.
        // Including the trigger would charge one input RTT to every clip.
        let elapsed = times
            .last()
            .zip(times.first())
            .map_or(0., |(end, start)| (*end - *start).as_secs_f64());
        Self {
            seen: times.len(),
            fps: (elapsed > 0.).then(|| gaps.len() as f64 / elapsed),
            gap_p95: (!gaps.is_empty()).then(|| percentile(&gaps, 95)),
            gap_max: gaps.last().copied(),
        }
    }
}

fn percentile(sorted: &[f64], p: usize) -> f64 {
    sorted[(sorted.len() * p).div_ceil(100) - 1]
}

// A partial redraw can leave the previous phase's final count on screen.
// Check both phase tags as well as both copies of the counter.
fn marker(row: &str) -> Option<(char, u32)> {
    let phase = row.get(..1)?;
    let digits = row.get(1..6)?;
    if phase != row.get(11..12)? || digits != row.get(6..11)? {
        return None;
    }
    Some((phase.chars().next()?, digits.parse().ok()?))
}

struct Observer {
    parser: vt100::Parser,
    chunks: mpsc::Receiver<Vec<u8>>,
    bytes: usize,
}
impl Observer {
    fn observe(&mut self, phase: char, goal: u32, timeout: Duration) -> Result<()> {
        self.track(phase, goal, timeout, || {})
    }
    fn track(
        &mut self,
        phase: char,
        goal: u32,
        timeout: Duration,
        mut seen: impl FnMut(),
    ) -> Result<()> {
        let mut previous = None;
        let deadline = Instant::now() + timeout;
        loop {
            ensure!(
                Instant::now() < deadline,
                "timed out waiting for marker {phase}{goal}"
            );
            let chunk = self
                .chunks
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .with_context(|| format!("waiting for {phase}{goal}: check the client, authentication and worker PATH"))?;
            self.bytes += chunk.len();
            self.parser.process(&chunk);
            let row = self.parser.screen().rows(0, 12).next().unwrap();
            if let Some((tag, id)) = marker(&row)
                && tag == phase
                && previous.is_none_or(|last| id > last)
            {
                previous = Some(id);
                seen();
                if id == goal {
                    return Ok(());
                }
            }
        }
    }
    fn scenarios(&mut self, plan: &Plan, mut stdin: impl Write) -> Result<Stats> {
        let timeout = Duration::from_secs(15);
        self.observe('K', 0, timeout)?;
        self.bytes = 0;
        let mut times = Vec::new();
        for n in 1..=plan.samples {
            if plan.gap_ms > 0 {
                thread::sleep(Duration::from_millis(plan.gap_ms.into()));
            }
            let start = Instant::now();
            stdin.write_all(b"x")?;
            self.observe('K', n, timeout)?;
            times.push(start.elapsed().as_secs_f64() * 1000.);
        }
        times.sort_by(f64::total_cmp);
        let mut animation = |phase| -> Result<Motion> {
            let mut markers = Vec::with_capacity(plan.frames as usize);
            stdin.write_all(b"x")?;
            self.track(
                phase,
                plan.frames,
                timeout + Duration::from_secs_f64(f64::from(plan.frames) / f64::from(plan.fps)),
                || markers.push(Instant::now()),
            )?;
            Ok(Motion::from_markers(&markers))
        };
        let sparse = animation('S')?;
        let dense = animation('D')?;
        stdin.write_all(b"x")?;
        self.observe('L', 0, timeout)?;
        let mut loaded = Vec::new();
        for n in 1..=plan.samples {
            // Vary phase relative to the frame clock. Keep parsing output
            // during the gap so reader backlog doesn't inflate key latency.
            let due = Instant::now() + Duration::from_millis(25 + u64::from((n * 7) % 19));
            while let Ok(chunk) = self
                .chunks
                .recv_timeout(due.saturating_duration_since(Instant::now()))
            {
                self.bytes += chunk.len();
                self.parser.process(&chunk);
                if Instant::now() >= due {
                    break;
                }
            }
            let start = Instant::now();
            stdin.write_all(b"x")?;
            self.observe('L', n, timeout)?;
            loaded.push(start.elapsed().as_secs_f64() * 1000.);
        }
        loaded.sort_by(f64::total_cmp);
        stdin.write_all(b"x")?;
        Ok(Stats {
            loaded_p50: percentile(&loaded, 50),
            loaded_p95: percentile(&loaded, 95),
            p50: percentile(&times, 50),
            p95: percentile(&times, 95),
            p99: percentile(&times, 99),
            sparse,
            dense,
            kib: self.bytes as f64 / 1024.,
        })
    }
}

pub fn run(cmd: CommandBuilder, plan: &Plan) -> Result<Stats> {
    session(cmd, |observer, stdin, _| observer.scenarios(plan, stdin))
}

pub fn startup(runs: u32, command: impl Fn() -> Result<CommandBuilder>) -> Result<(f64, f64, f64)> {
    let mut samples = Vec::new();
    for _ in 0..runs {
        let ms = session(command()?, |observer, mut stdin, start| {
            observer.observe('K', 0, Duration::from_secs(30))?;
            let ms = start.elapsed().as_secs_f64() * 1000.;
            stdin.write_all(b"x\r")?;
            Ok(ms)
        })?;
        samples.push(ms);
    }
    let first = samples.remove(0);
    samples.sort_by(f64::total_cmp);
    Ok((first, percentile(&samples, 50), percentile(&samples, 95)))
}

fn session<T>(
    cmd: CommandBuilder,
    measure: impl FnOnce(&mut Observer, Box<dyn Write + Send>, Instant) -> Result<T>,
) -> Result<T> {
    let pair = native_pty_system().openpty(PtySize {
        rows: 30,
        cols: 100,
        pixel_width: 1000,
        pixel_height: 600,
    })?;
    let mut reader = pair.master.try_clone_reader()?;
    let stdin = pair.master.take_writer()?;
    let start = Instant::now();
    let mut child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let (tx, chunks) = mpsc::sync_channel(32);
    thread::spawn(move || {
        let mut buf = [0; 16384];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut observer = Observer {
        parser: vt100::Parser::new(30.try_into()?, 100.try_into()?, 0),
        chunks,
        bytes: 0,
    };
    let stats = measure(&mut observer, stdin, start);
    if stats.is_err() {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let stats = stats?;
    ensure!(status.success(), "client exited with {status}");
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn startup_opens_a_new_pty_for_every_sample() {
        let calls = std::cell::Cell::new(0);
        startup(3, || {
            calls.set(calls.get() + 1);
            let mut cmd = CommandBuilder::new("sh");
            cmd.args(["-c", crate::PROBE]);
            Ok(cmd)
        })
        .unwrap();
        assert_eq!(calls.get(), 3);
    }
    #[test]
    fn motion_counts_intervals_and_exposes_stalls() {
        let start = Instant::now();
        let times = [0, 10, 20, 100].map(|ms| start + Duration::from_millis(ms));
        let m = Motion::from_markers(&times);
        assert_eq!(m.fps, Some(30.));
        assert_eq!(m.gap_max, Some(80.));
        assert_eq!(Motion::from_markers(&times[..1]).fps, None);
    }
    #[test]
    fn ignores_torn_or_unrelated_markers() {
        assert_eq!(marker("S0001000009S"), None);
        assert_eq!(marker("D0006000060S"), None);
        assert_eq!(marker("S0001000010S"), Some(('S', 10)));
        assert_eq!(marker("$ "), None);
    }
    #[test]
    fn nearest_rank_preserves_tail() {
        assert_eq!(percentile(&[1., 2., 7., 55.], 99), 55.);
        assert_eq!(percentile(&[1., 2., 7., 55.], 50), 2.);
    }
}
