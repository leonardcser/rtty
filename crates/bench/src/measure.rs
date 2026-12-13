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
    pub key: Latency,
    pub loaded: Latency,
    pub sparse: Motion,
    pub dense: Motion,
    pub kib: f64,
}

pub struct Latency {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
    pub over_100ms: usize,
}

impl Latency {
    fn new(mut times: Vec<f64>) -> Self {
        times.sort_by(f64::total_cmp);
        Self {
            p50: percentile(&times, 50),
            p95: percentile(&times, 95),
            p99: percentile(&times, 99),
            max: percentile(&times, 100),
            over_100ms: times.len() - times.partition_point(|&t| t <= 100.),
        }
    }
}

pub struct Motion {
    pub seen: usize,
    pub finish_ms: f64,
    pub late_p95: f64,
    pub fps: f64,
    pub catch_up: usize,
    pub stalls: usize,
    pub recovery_ms: Option<f64>,
    pub gap_p95: Option<f64>,
    pub gap_max: Option<f64>,
}

impl Motion {
    fn from_markers(
        times: &[(u32, Instant)],
        start: Instant,
        fps: u32,
        burst_baseline_ms: Option<f64>,
    ) -> Self {
        let period = 1000. / f64::from(fps);
        let mut gaps: Vec<_> = times
            .windows(2)
            .map(|w| (w[1].1 - w[0].1).as_secs_f64() * 1000.)
            .collect();
        let mut late: Vec<_> = times
            .iter()
            .map(|&(id, at)| (at - start).as_secs_f64() * 1000. - f64::from(id) * period)
            .collect();
        let &(last, end) = times.last().expect("final marker was observed");
        // Use marker IDs, not positions: a state-based client may skip frames.
        let recovery_ms = burst_baseline_ms.and_then(|baseline| {
            let switch = last / 2;
            times.iter().zip(&late).find_map(|(&(id, at), &lag)| {
                (id > switch && lag <= baseline + period)
                    .then(|| (at - start).as_secs_f64() * 1000. - f64::from(switch) * period)
            })
        });
        gaps.sort_by(f64::total_cmp);
        late.sort_by(f64::total_cmp);
        // Count the entire clip, including startup and any backlog at the end.
        let elapsed = (end - start).as_secs_f64();
        let finish_ms = elapsed * 1000. - f64::from(last) * period;
        Self {
            seen: times.len(),
            finish_ms,
            late_p95: percentile(&late, 95),
            fps: times.len() as f64 / elapsed,
            catch_up: gaps.partition_point(|&gap| gap < period / 2.),
            stalls: gaps.len() - gaps.partition_point(|&gap| gap <= period + 50.),
            recovery_ms,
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
        self.track(phase, goal, timeout, |_| {})
    }
    fn track(
        &mut self,
        phase: char,
        goal: u32,
        timeout: Duration,
        mut seen: impl FnMut(u32),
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
            let y = if phase == 'D' { 29 } else { 0 };
            let row = self.parser.screen().contents_between(y, 0, y, 12);
            if let Some((tag, id)) = marker(&row)
                && tag == phase
                && previous.is_none_or(|last| id > last)
            {
                previous = Some(id);
                seen(id);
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
        let key = Latency::new(times);
        let mut animation = |phase| -> Result<Motion> {
            let mut markers = Vec::with_capacity(plan.frames as usize);
            let duration = Duration::from_secs_f64(f64::from(plan.frames) / f64::from(plan.fps));
            let start = Instant::now();
            stdin.write_all(b"x")?;
            self.track(phase, plan.frames, timeout + duration, |id| {
                markers.push((id, Instant::now()))
            })?;
            let baseline = (plan.burst && phase == 'D').then_some(key.p50);
            Ok(Motion::from_markers(&markers, start, plan.fps, baseline))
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
        stdin.write_all(b"x")?;
        Ok(Stats {
            key,
            loaded: Latency::new(loaded),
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
    } else {
        // Frames still in flight after the stop key can fill the PTY and
        // block the client before exit. Drain them outside the timed run.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match observer.chunks.recv_timeout(left) {
                Ok(_) if !left.is_zero() => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    anyhow::bail!("client did not finish after final input");
                }
            }
        }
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
    fn drains_in_flight_output_after_last_marker() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "dd if=/dev/zero bs=8192 count=128 2>/dev/null"]);
        session(cmd, |_, _, _| Ok(())).unwrap();
    }
    #[test]
    fn delayed_bursts_and_skipped_frames_do_not_inflate_delivery_rate() {
        let start = Instant::now();
        let times =
            [(1, 70), (2, 73), (4, 100)].map(|(id, ms)| (id, start + Duration::from_millis(ms)));
        let m = Motion::from_markers(&times, start, 50, None);
        assert_eq!(m.finish_ms, 20.);
        assert_eq!(m.late_p95, 50.);
        assert_eq!(m.fps, 30.);
        assert_eq!(m.catch_up, 1);
        assert_eq!(m.gap_max, Some(27.));
        assert_eq!(
            Motion::from_markers(&times[..1], start, 50, None).gap_max,
            None
        );
    }
    #[test]
    fn burst_recovery_uses_scheduled_ids_and_the_unloaded_baseline() {
        let start = Instant::now();
        let times = [(1, 30), (6, 130), (8, 140), (12, 150)]
            .map(|(id, ms)| (id, start + Duration::from_millis(ms)));
        let m = Motion::from_markers(&times, start, 100, Some(25.));
        assert_eq!(m.stalls, 1);
        assert_eq!(m.recovery_ms, Some(90.));
        assert_eq!(
            Motion::from_markers(&times, start, 100, Some(10.)).recovery_ms,
            None
        );
    }
    #[test]
    fn isolated_slow_key_is_visible_even_when_p99_is_fast() {
        let mut samples = vec![5.; 98];
        samples.extend([300., 100.]);
        let keys = Latency::new(samples);
        assert_eq!(keys.p99, 100.);
        assert_eq!(keys.max, 300.);
        assert_eq!(keys.over_100ms, 1);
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
