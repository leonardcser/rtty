//! Drive one client in a local PTY and time what its user would see.
use crate::workload::Run;
use anyhow::{Result, ensure};
use portable_pty::{Child, CommandBuilder, PtySize, native_pty_system};
use std::{
    fmt,
    io::{Read, Write},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

pub const ROWS: u16 = 30;
pub const COLS: u16 = 100;

// Lossy links can back off for many seconds without failing.
const PATIENCE: Duration = Duration::from_secs(60);

/// Times in milliseconds.
pub struct Timing {
    /// From launching the client until the workload is ready
    pub ready: f64,
    /// From each key until its effect is visible
    pub times: Vec<f64>,
    /// The latest any key was sent, compared with its schedule
    slip: f64,
    views: Steps,
    trailing: usize,
    incomplete: f64,
    /// Updates that do not depend on keys, and how many there could have been
    background: Option<(Steps, u32)>,
}

/// Visible steps of progress
struct Steps {
    seen: usize,
    last: Instant,
    /// The longest wait for one
    gap: f64,
}

impl Steps {
    fn new(start: Instant) -> Self {
        Self {
            seen: 0,
            last: start,
            gap: 0.,
        }
    }

    fn step(&mut self, now: Instant) {
        self.wait(now);
        self.seen += 1;
        self.last = now;
    }

    fn wait(&mut self, now: Instant) {
        self.gap = self.gap.max(ms(self.last, now));
    }
}

fn ms(from: Instant, to: Instant) -> f64 {
    (to - from).as_secs_f64() * 1000.
}

impl fmt::Display for Timing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut sorted = self.times.clone();
        sorted.sort_by(f64::total_cmp);
        let [p50, p95, max] = [50, 95, 100].map(|p| percentile(&sorted, p));
        write!(
            f,
            "p50 {p50:.1} ms, p95 {p95:.1} ms, max {max:.1} ms, ready in {:.0} ms, keys sent up to {:.1} ms late, {} views, longest gap {:.1} ms, incomplete {:.1} ms",
            self.ready, self.slip, self.views.seen, self.views.gap, self.incomplete
        )?;
        write!(
            f,
            ", caught up in {:.1} ms, {} intermediate views after last key",
            self.times.last().unwrap(),
            self.trailing
        )?;
        if let Some((Steps { seen, gap, .. }, total)) = &self.background {
            write!(
                f,
                ", {seen}/{total} background updates, longest pause {gap:.0} ms"
            )?;
        }
        Ok(())
    }
}

/// Nearest rank, so the result is always a measured time.
fn percentile(sorted: &[f64], p: usize) -> f64 {
    sorted[(sorted.len() * p).div_ceil(100) - 1]
}

// A synchronized redraw is not visible until its closing sequence arrives.
#[derive(Default)]
struct SyncOutput(bool);
impl vt100::Callbacks for SyncOutput {
    fn unhandled_csi(
        &mut self,
        _: &mut vt100::Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        op: char,
    ) {
        if first == Some(b'?')
            && second.is_none()
            && params.iter().any(|p| *p == [2026])
            && matches!(op, 'h' | 'l')
        {
            self.0 = op == 'h';
        }
    }
}

struct Terminal {
    screen: vt100::Parser<SyncOutput>,
    output: mpsc::Receiver<Vec<u8>>,
    /// Received after the synchronized update that is on screen
    unpainted: Vec<u8>,
    input: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl Terminal {
    fn open(cmd: CommandBuilder) -> Result<Self> {
        let pair = native_pty_system().openpty(PtySize {
            rows: ROWS,
            cols: COLS,
            pixel_width: COLS * 10,
            pixel_height: ROWS * 20,
        })?;
        let mut reader = pair.master.try_clone_reader()?;
        let (tx, output) = mpsc::sync_channel(32);
        let child = pair.slave.spawn_command(cmd)?;
        thread::spawn(move || {
            let mut buf = [0; 16384];
            while let Ok(n @ 1..) = reader.read(&mut buf) {
                if tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            screen: vt100::Parser::new_with_callbacks(
                ROWS.try_into()?,
                COLS.try_into()?,
                0,
                SyncOutput::default(),
            ),
            output,
            unpainted: Vec::new(),
            input: pair.master.take_writer()?,
            child,
        })
    }

    /// Process output up to the next paint. Terminals paint at every end of a
    /// synchronized update, even if the start of another one follows it.
    fn paint(&mut self) {
        const END: &[u8] = b"\x1b[?2026l";
        let end = self.unpainted.windows(END.len()).position(|w| w == END);
        let next = end.map_or(self.unpainted.len(), |at| at + END.len());
        self.screen.process(&self.unpainted[..next]);
        self.unpainted.drain(..next);
    }

    /// Process the next output. False if there was none before the deadline.
    fn update(&mut self, deadline: Instant) -> Result<bool> {
        if self.unpainted.is_empty() {
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(wait) {
                Ok(bytes) => self.unpainted = bytes,
                Err(RecvTimeoutError::Timeout) => return Ok(false),
                Err(RecvTimeoutError::Disconnected) => {
                    let screen = self.screen.screen().contents();
                    anyhow::bail!("client exited early: {}", screen.trim())
                }
            }
        }
        self.paint();
        Ok(true)
    }

    fn ready(&mut self, workload: &dyn Run, deadline: Instant) -> Result<Instant> {
        let mut first = None;
        loop {
            // Require a stable initial position, not a silent terminal. Animated
            // output can keep update() ready even after the deadline.
            let now = Instant::now();
            let next = match first {
                Some(at) => {
                    let settled = at + Duration::from_millis(500);
                    if now >= settled {
                        if !self.screen.callbacks().0 {
                            return Ok(at);
                        }
                        deadline
                    } else {
                        settled.min(deadline)
                    }
                }
                None => deadline,
            };
            ensure!(now < deadline, "initial position did not settle");
            if self.update(next)? && !self.screen.callbacks().0 {
                if workload.visible(self.screen.screen()) == Some(0) {
                    first.get_or_insert_with(Instant::now);
                } else {
                    first = None;
                }
            }
        }
    }

    fn close(mut self) -> Result<()> {
        // Output still in flight can fill the PTY and block the client's exit.
        let deadline = Instant::now() + PATIENCE;
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match self.output.recv_timeout(wait) {
                Ok(_) if !wait.is_zero() => continue,
                Err(RecvTimeoutError::Disconnected) => break,
                _ => anyhow::bail!("client did not finish"),
            }
        }
        let status = self.child.wait()?;
        ensure!(status.success(), "client exited with {status}");
        Ok(())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            // Unread output blocks the client's exit, so read it all first.
            while self.output.recv().is_ok() {}
            let _ = self.child.wait();
        }
    }
}

/// Press `rate` keys per second, with an extra `pause` after the first one.
pub fn run(
    cmd: CommandBuilder,
    workload: &dyn Run,
    keys: u32,
    rate: u32,
    pause: Duration,
) -> Result<Timing> {
    let launch = Instant::now();
    let mut terminal = Terminal::open(cmd)?;
    let ready = terminal.ready(workload, launch + PATIENCE)?;

    // A router can change the link relative to the first input, not login.
    if let Some(path) = std::env::var_os("RTTY_BENCH_START") {
        std::fs::File::create_new(path)?;
    }
    let period = Duration::from_secs(1) / rate;
    let start = Instant::now();
    let due_at = |n: u32| start + period * n + if n > 0 { pause } else { Duration::ZERO };
    let deadline = due_at(keys) + PATIENCE;
    let mut sent = Vec::new();
    let mut times = Vec::new();
    let mut views = Steps::new(start);
    let mut trailing = 0;
    let mut incomplete = 0_f64;
    let mut torn_since = None;
    let initial = workload.background(terminal.screen.screen());
    let mut newest = initial;
    let mut updates = Steps::new(start);
    while times.len() < keys as usize {
        let n = sent.len() as u32;
        let due = if n < keys { due_at(n) } else { deadline };
        let now = Instant::now();
        if n < keys && now >= due {
            sent.push(now);
            terminal.input.write_all(workload.key(n))?;
            continue;
        }
        ensure!(
            now < deadline,
            "only {} of {keys} keys visible",
            times.len()
        );
        if !terminal.update(due)? || terminal.screen.callbacks().0 {
            continue;
        }
        let now = Instant::now();
        if let Some(tick) = workload.background(terminal.screen.screen())
            && Some(tick) > newest
        {
            newest = Some(tick);
            updates.step(now);
        }
        let Some(visible) = workload
            .visible(terminal.screen.screen())
            .filter(|&v| v <= n && v as usize >= times.len())
        else {
            torn_since.get_or_insert(now);
            continue;
        };
        if let Some(at) = torn_since.take() {
            incomplete += ms(at, now);
        }
        // Several keys can become visible in one update.
        if visible as usize > times.len() {
            views.step(now);
            if n == keys && visible < keys {
                trailing += 1;
            }
            times.extend(
                sent[times.len()..visible as usize]
                    .iter()
                    .map(|&key| ms(key, now)),
            );
        }
    }
    updates.wait(Instant::now());
    let late = sent.iter().zip(0..).map(|(&at, n)| ms(due_at(n), at));
    let slip = late.fold(0., f64::max);
    terminal.input.write_all(workload.quit())?;
    terminal.close()?;
    Ok(Timing {
        ready: ms(launch, ready),
        times,
        slip,
        views,
        trailing,
        incomplete,
        background: initial
            .zip(newest)
            .map(|(first, last)| (updates, last - first)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Echoes each key only after every key has been typed.
    struct Held;
    impl Run for Held {
        fn serve(&self) -> Result<()> {
            unreachable!()
        }
        fn key(&self, _: u32) -> &[u8] {
            b"x"
        }
        fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
            let count = screen.contents().strip_prefix('>')?.len();
            Some(count as u32)
        }
        fn quit(&self) -> &'static [u8] {
            b"q"
        }
    }

    #[test]
    fn keys_that_appear_together_are_each_timed_from_their_own_press() {
        let mut cmd = CommandBuilder::new("bash");
        cmd.args([
            "-c",
            "stty raw -echo; printf '>'; read -rN3 keys; printf %s \"$keys\"; read -rN1",
        ]);
        let run = run(cmd, &Held, 3, 5, Duration::ZERO).unwrap();
        assert_eq!(run.times.len(), 3);
        assert_eq!(run.views.seen, 1);
        assert_eq!(run.trailing, 0);
        assert!(run.times[0] > run.times[1] + 100.);
        assert!(run.times[1] > run.times[2] + 100.);
    }

    #[test]
    fn intermediate_views_after_release_exclude_the_final_position() {
        let mut cmd = CommandBuilder::new("bash");
        cmd.args([
            "-c",
            "stty raw -echo; printf '>'; read -rN3; printf x; sleep .08; printf xx; read -rN1",
        ]);
        let run = run(cmd, &Held, 3, 20, Duration::ZERO).unwrap();
        assert_eq!(run.views.seen, 2);
        assert_eq!(run.trailing, 1);
        assert!(run.times[2] >= 70.);
    }

    #[test]
    fn a_synchronized_edit_is_hidden_until_the_end_marker() {
        let mut screen = vt100::Parser::new_with_callbacks(
            ROWS.try_into().unwrap(),
            COLS.try_into().unwrap(),
            0,
            SyncOutput::default(),
        );
        screen.process(b"\x1b[?2026$p");
        assert!(!screen.callbacks().0);
        screen.process(b"\x1b[?2026h>x\x1b[?20");
        assert!(screen.callbacks().0);
        screen.process(b"26l");
        assert!(!screen.callbacks().0);
    }

    #[test]
    fn every_update_is_painted_even_if_the_next_one_has_begun() {
        let mut cmd = CommandBuilder::new("printf");
        cmd.arg(r"\033[?2026h>x\033[?2026l\033[?2026h\r>xx\033[?2026l\033[?2026h\r>");
        let mut terminal = Terminal::open(cmd).unwrap();
        let mut painted = Vec::new();
        while let Ok(true) = terminal.update(Instant::now() + PATIENCE) {
            if !terminal.screen.callbacks().0 {
                painted.push(terminal.screen.screen().contents());
            }
        }
        assert_eq!(painted, [">x", ">xx"]);
    }

    #[test]
    fn unrelated_output_does_not_extend_startup() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "while :; do printf x; done"]);
        let mut terminal = Terminal::open(cmd).unwrap();
        let result = terminal.ready(&Held, Instant::now() + Duration::from_millis(30));
        assert!(result.unwrap_err().to_string().contains("did not settle"));
    }

    #[test]
    fn a_client_that_exits_early_reports_its_screen() {
        let mut cmd = CommandBuilder::new("sh");
        cmd.args(["-c", "echo no route to host; exit 1"]);
        let error = run(cmd, &Held, 1, 20, Duration::ZERO)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("no route to host"), "{error}");
    }

    #[test]
    fn percentiles_are_measured_times_and_keep_the_tail() {
        assert_eq!(percentile(&[1., 2., 7., 55.], 50), 2.);
        assert_eq!(percentile(&[1., 2., 7., 55.], 95), 55.);
    }
}
