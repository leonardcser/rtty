//! Compose a prompt in a full-screen agent UI while its answer streams above.
//! The app owns the echo: it redraws the input box on every key.
use super::{Run, fullscreen::Fullscreen, letter, only_letters};
use crate::measure::{COLS, ROWS};
use anyhow::{Result, ensure};
use std::{
    collections::VecDeque,
    io::{self, Write},
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

pub struct Chat;

impl Chat {
    pub fn new(keys: u32) -> Result<Self> {
        ensure!(keys <= 90, "type at most 90 keys, to stay on one line");
        Ok(Self)
    }
}

const WORDS: [&str; 12] = [
    "session",
    "the",
    "update",
    "\x1b[33mlet\x1b[m",
    "buffer",
    "when",
    "a",
    "\x1b[36mResult\x1b[m",
    "packet",
    "returns",
    "is",
    "retry",
];

fn draw(out: &mut impl Write, lines: &VecDeque<String>, typed: &str, tick: u32) -> io::Result<()> {
    write!(out, "\x1b[?2026h\x1b[?25l\x1b[1;1Htokens {tick:05}\x1b[K")?;
    for (row, line) in lines.iter().enumerate() {
        write!(out, "\x1b[{};1H{line}\x1b[K", row + 2)?;
    }
    write!(
        out,
        "\x1b[{};1H\x1b[2m{}\x1b[m",
        ROWS - 3,
        "-".repeat(COLS.into())
    )?;
    write!(out, "\x1b[{};1H> {typed}\x1b[K", ROWS - 2)?;
    write!(out, "\x1b[{};1H\x1b[2mctrl-c to stop\x1b[m\x1b[K", ROWS)?;
    write!(
        out,
        "\x1b[{};{}H\x1b[?25h\x1b[?2026l",
        ROWS - 2,
        typed.len() + 3
    )?;
    out.flush()
}

impl Run for Chat {
    fn serve(&self) -> Result<()> {
        let Fullscreen { out, keys } = &mut Fullscreen::open(self.quit())?;
        let height = usize::from(ROWS) - 6;
        let mut lines = VecDeque::from(vec![String::new()]);
        let (mut typed, mut tick, mut seed) = (String::new(), 0u32, 1u32);
        draw(out, &lines, &typed, tick)?;
        let interval = Duration::from_millis(40);
        let mut next = Instant::now() + interval;
        loop {
            match keys.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(key) => typed.push(key.into()),
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
                Err(RecvTimeoutError::Timeout) => {
                    next += interval;
                    tick += 1;
                    for _ in 0..2 {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let word = WORDS[(seed >> 16) as usize % WORDS.len()];
                        if lines.back().unwrap().len() + word.len() > 85 {
                            lines.push_back(String::new());
                            if lines.len() > height {
                                lines.pop_front();
                            }
                        }
                        lines.back_mut().unwrap().extend([word, " "]);
                    }
                }
            }
            draw(out, &lines, &typed, tick)?;
        }
    }
    fn key(&self, n: u32) -> &[u8] {
        letter(n)
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let row = screen.rows(0, COLS).nth(usize::from(ROWS) - 3)?;
        only_letters(row.strip_prefix('>')?)
    }
    fn background(&self, screen: &vt100::Screen) -> Option<u32> {
        screen
            .rows(0, 12)
            .next()?
            .strip_prefix("tokens ")?
            .parse()
            .ok()
    }
    fn quit(&self) -> &'static [u8] {
        b"\x03"
    }
}
