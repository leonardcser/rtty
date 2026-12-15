//! Real local TUIs. Time the visible viewport, not the first byte of a redraw.
use super::{Latency, Observer, session};
use crate::{Plan, latency};
use anyhow::{Context, Result, ensure};
use portable_pty::CommandBuilder;
use std::{
    env, fs,
    io::Write,
    path::Path,
    process::Command,
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum App {
    Nvim,
    NvimPage,
    Lazygit,
    LazygitDiff,
    Less,
}

impl App {
    pub fn program(self) -> &'static str {
        match self {
            Self::Nvim | Self::NvimPage => "nvim",
            Self::Lazygit | Self::LazygitDiff => "lazygit",
            Self::Less => "less",
        }
    }

    fn key(self) -> u8 {
        match self {
            Self::Nvim => 5,     // Ctrl-E
            Self::NvimPage => 6, // Ctrl-F
            Self::Lazygit | Self::Less => b'j',
            Self::LazygitDiff => b'J',
        }
    }

    pub fn run(self, mut cmd: CommandBuilder, plan: &Plan) -> Result<String> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        cmd.cwd(&root);
        cmd.env_clear();
        cmd.env("PATH", env::var_os("PATH").context("missing PATH")?);
        cmd.env("HOME", &root);
        cmd.env("LANG", "C.UTF-8");
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        if matches!(self, Self::Lazygit | Self::LazygitDiff) {
            ensure!(plan.samples <= 256, "use at most 256 Lazygit actions");
            let files = if matches!(self, Self::Lazygit) {
                plan.samples + 1
            } else {
                1
            };
            prepare_git(&root, &mut cmd, files)?;
        } else {
            let path = root.join("code.c");
            let mut out = std::io::BufWriter::new(fs::File::create(&path)?);
            let rows = u32::from(super::ROWS);
            let lines = if matches!(self, Self::NvimPage) {
                plan.samples * rows
            } else {
                plan.samples
            };
            for i in 1..=lines + 2 * rows {
                writeln!(
                    out,
                    "int L{i:07} = calc_{}(table[{}], {}); /* entry {i:07} */",
                    i % 1003,
                    i * 319 % 119175,
                    i * 17 % 1000
                )?;
            }
            out.flush()?;
            if matches!(self, Self::Less) {
                cmd.args(["-S", "-X"]);
            } else {
                cmd.env("NVIM_NOTTYFAST", "1");
                cmd.args([
                    "--clean",
                    "-i",
                    "NONE",
                    "-n",
                    "-R",
                    "-c",
                    "set termguicolors number scrolloff=0 nowrap",
                    "-c",
                    "lua vim.treesitter.start()",
                ]);
            }
            cmd.arg(path);
        }
        session(cmd, |observer, mut input, _| {
            let stats = self.measure(observer, &mut input, plan)?;
            input.write_all(match self {
                Self::Nvim | Self::NvimPage => b":qa!\r",
                _ => b"q",
            })?;
            Ok(stats)
        })
    }

    // Use the fixture's last visible marker, not the app's pane dimensions.
    fn initial_bottom(self, screen: &vt100::Screen) -> Option<u32> {
        let text = screen.contents();
        let (marker, width) = match self {
            Self::Lazygit | Self::LazygitDiff => ("-int item_0000_", 4),
            _ => ("entry ", 7),
        };
        let bottom = text.rsplit_once(marker)?.1.get(..width)?.parse().ok()?;
        (bottom > 2 && self.position(screen, bottom) == Some(0)).then_some(bottom)
    }

    fn position(self, screen: &vt100::Screen, initial: u32) -> Option<u32> {
        if matches!(self, Self::Lazygit | Self::LazygitDiff) {
            let text = screen.contents();
            let mut rows = text.split("-int item_").skip(1);
            let first = rows.next()?;
            let file = first.get(..4)?;
            let start = first.get(5..9)?.parse::<u32>().ok()?;
            let mut end = start;
            // Reject torn scrolls even while the diff header is moving off screen.
            for row in rows {
                end += 1;
                if row.get(5..9)?.parse::<u32>().ok()? != end {
                    return None;
                }
            }
            if end - start < initial {
                return None;
            }
            if matches!(self, Self::LazygitDiff) {
                let offset = end.checked_sub(initial)?;
                return offset
                    .is_multiple_of(SCROLL_HEIGHT)
                    .then_some(offset / SCROLL_HEIGHT);
            }
            // Both staged and unstaged panes must show the new file.
            if end != initial
                || !text.contains("+int item_")
                || text.split("item_").skip(1).any(|s| !s.starts_with(file))
            {
                return None;
            }
            return file.parse().ok();
        }
        let last = u16::try_from(initial - 1).ok()?;
        let top = screen.contents_between(0, 0, 0, super::COLS);
        let bottom = screen.contents_between(last, 0, last, super::COLS);
        let offset = top
            .split_once("int L")?
            .1
            .get(..7)?
            .parse::<u32>()
            .ok()?
            .checked_sub(1)?;
        let end = bottom
            .split_once("entry ")?
            .1
            .get(..7)?
            .parse::<u32>()
            .ok()?;
        // Ctrl-F retains two lines of overlap.
        let stride = if matches!(self, Self::NvimPage) {
            initial - 2
        } else {
            1
        };
        (end == initial + offset && offset.is_multiple_of(stride)).then_some(offset / stride)
    }

    fn measure(
        self,
        observer: &mut Observer,
        input: &mut impl Write,
        plan: &Plan,
    ) -> Result<String> {
        let timeout = Duration::from_secs(10);
        let deadline = Instant::now() + timeout;
        // Exclude initial paint and asynchronous startup redraws.
        let initial = loop {
            let now = Instant::now();
            ensure!(
                now < deadline,
                "waiting for {self:?} initial viewport; check app version and layout"
            );
            match observer.read_until(deadline.min(now + Duration::from_millis(100))) {
                Ok(()) => continue,
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(bottom) = self.initial_bottom(observer.parser.screen()) {
                        break bottom;
                    }
                }
                Err(e) => {
                    return Err(e)
                        .with_context(|| format!("starting {self:?}; check installation"));
                }
            }
        };
        observer.bytes = 0;
        let start = Instant::now();
        let period = Duration::from_secs_f64(1. / f64::from(plan.fps));
        let deadline = start + period * plan.samples + timeout;
        let mut sent = Vec::new();
        let mut times = Vec::new();
        let mut seen = 0;
        while times.len() < plan.samples as usize {
            let now = Instant::now();
            ensure!(
                now < deadline,
                "{self:?} stopped at position {} of {}",
                times.len(),
                plan.samples
            );
            let due = if sent.len() < plan.samples as usize {
                start + period * sent.len() as u32
            } else {
                deadline
            };
            if now >= due {
                sent.push(now);
                input.write_all(&[self.key()])?;
                continue;
            }
            match observer.read_until(due) {
                Ok(()) => (),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(e) => return Err(e.into()),
            }
            if let Some(n) = self
                .position(observer.parser.screen(), initial)
                .map(|n| n as usize)
                && n > times.len()
                && n <= sent.len()
            {
                let at = Instant::now();
                seen += 1;
                // Several commands can coalesce into one visible update.
                times.extend(
                    sent[times.len()..n]
                        .iter()
                        .map(|&t| (at - t).as_secs_f64() * 1000.),
                );
            }
        }
        let finish = times[times.len() - 1];
        let slip = sent
            .iter()
            .enumerate()
            .map(|(i, &at)| (at - start - period * i as u32).as_secs_f64() * 1000.)
            .fold(0., f64::max);
        Ok(format!(
            "{}, {seen}/{} positions seen, final action {finish:.2} ms, max send slip {slip:.2} ms, {:.1} PTY KiB",
            latency("action", &Latency::new(times)),
            plan.samples,
            observer.bytes as f64 / 1024.
        ))
    }
}

const SCROLL_HEIGHT: u32 = 2;

fn prepare_git(root: &Path, cmd: &mut CommandBuilder, samples: u32) -> Result<()> {
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    let git = |args: &[&str]| -> Result<()> {
        let status = Command::new("git")
            .env_clear()
            .env("PATH", env::var_os("PATH").context("missing PATH")?)
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&repo)
            .args(args)
            .status()?;
        ensure!(
            status.success(),
            "creating Lazygit fixture: git {args:?} failed"
        );
        Ok(())
    };
    git(&["init", "-q"])?;
    // Populate both staged and unstaged panes without creating a commit.
    for ty in ["int", "long"] {
        for n in 0..samples {
            let mut f =
                std::io::BufWriter::new(fs::File::create(repo.join(format!("module_{n:04}.c")))?);
            for i in 0..1200 {
                writeln!(f, "{ty} item_{n:04}_{i:04} = {};", n * 1200 + i)?;
            }
            f.flush()?;
        }
        if ty == "int" {
            git(&["add", "."])?;
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1");
    let config = root.join("lazygit");
    fs::create_dir(&config)?;
    fs::write(
        config.join("config.yml"),
        format!(
            "disableStartupPopups: true\ngit:\n  autoFetch: false\n  autoRefresh: false\ngui:\n  showFileTree: false\n  scrollHeight: {SCROLL_HEIGHT}\nupdate:\n  method: never\n"
        ),
    )?;
    cmd.arg("--use-config-dir");
    cmd.arg(config);
    cmd.arg("--path");
    cmd.arg(repo);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paging_requires_both_ends_of_the_new_viewport() {
        let mut view = vt100::Parser::default();
        view.process(b"int L0000001 = 1;\x1b[20;1H/* entry 0000020 */");
        let initial = App::NvimPage.initial_bottom(view.screen()).unwrap();
        view.process(b"\x1b[Hint L0000019");
        assert_eq!(App::NvimPage.position(view.screen(), initial), None);
        view.process(b"\x1b[20;1H/* entry 0000038 */");
        assert_eq!(App::NvimPage.position(view.screen(), initial), Some(1));
    }

    #[test]
    fn diff_scroll_requires_a_complete_run_of_rows() {
        let mut view = vt100::Parser::default();
        view.process(b"-int item_0000_0000\r\n-int item_0000_0001\r\n-int item_0000_0002\r\n-int item_0000_0003");
        let initial = App::LazygitDiff.initial_bottom(view.screen()).unwrap();
        view.process(b"\x1b[2J\x1b[H-int item_0000_0004\r\n-int item_0000_0005");
        assert_eq!(App::LazygitDiff.position(view.screen(), initial), None);
        view.process(b"\x1b[H-int item_0000_0002\r\n-int item_0000_0003\r\n-int item_0000_0004\r\n-int item_0000_0005");
        assert_eq!(App::LazygitDiff.position(view.screen(), initial), Some(1));
    }

    #[test]
    fn switching_files_requires_both_diff_panes_to_change() {
        let mut view = vt100::Parser::default();
        view.process(b"-int item_0001_0000\r\n-int item_0001_0001\r\n+int item_0000_0000");
        assert_eq!(App::Lazygit.position(view.screen(), 1), None);
        view.process(b"\r+int item_0001_0000");
        assert_eq!(App::Lazygit.position(view.screen(), 1), Some(1));
    }
}
