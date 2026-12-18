//! Repeatable coding-agent UI, without a model or an external service. The
//! transcript advances at 20 Hz while keys move the selected patch independently.
use super::Run;
use anyhow::Result;
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    thread,
    time::Duration,
};

pub struct Agent {
    pub repaint: bool,
}

fn draw(out: &mut impl Write, selected: u32, tick: u32, full: bool, key: bool) -> io::Result<()> {
    write!(out, "\x1b[?2026h")?;
    if full || key {
        write!(
            out,
            "\x1b[2;1H\x1b[1mPatch {selected:05}   src/session.rs\x1b[m"
        )?;
        for line in 0..12 {
            let (color, sign) = if line < 6 { (31, '-') } else { (32, '+') };
            write!(
                out,
                "\x1b[{};1H\x1b[{color}m{sign}    let part_{line:02} = session.update(block_{selected:05}, {});\x1b[m\x1b[K",
                line + 4,
                selected * 13 + line
            )?;
        }
        write!(out, "\x1b[29;1Hreview {selected:05}   j next   q quit")?;
    }
    if full || !key {
        for row in 0..10 {
            if full || tick % 10 == row {
                let n = tick - (tick + 10 - row) % 10;
                write!(
                    out,
                    "\x1b[{};1H\x1b[36mtool {n:05}\x1b[m  checking src/module_{}.rs   {} tests passed\x1b[K",
                    18 + row,
                    n % 73,
                    n * 3
                )?;
            }
        }
    }
    write!(out, "\x1b[?2026l")?;
    out.flush()
}

impl Run for Agent {
    fn serve(&self) -> Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for key in io::stdin().lock().bytes() {
                let Ok(key) = key else { break };
                if tx.send(key).is_err() || key == b'q' {
                    break;
                }
            }
        });
        let mut out = io::BufWriter::new(io::stdout().lock());
        write!(out, "\x1b[?1049h\x1b[?25l")?;
        let (mut selected, mut tick) = (0, 10);
        draw(&mut out, selected, tick, true, true)?;
        let interval = Duration::from_millis(50);
        let mut next = std::time::Instant::now() + interval;
        loop {
            let key =
                match rx.recv_timeout(next.saturating_duration_since(std::time::Instant::now())) {
                    Ok(b'q') | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Ok(b'j') => {
                        selected += 1;
                        true
                    }
                    Ok(_) => continue,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        tick += 1;
                        next = std::time::Instant::now() + interval;
                        false
                    }
                };
            draw(&mut out, selected, tick, self.repaint, key)?;
        }
        write!(out, "\x1b[?25h\x1b[?1049l")?;
        out.flush()?;
        Ok(crossterm::terminal::disable_raw_mode()?)
    }
    fn key(&self, _: u32) -> &[u8] {
        b"j"
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut rows = screen.rows(0, 80);
        let id = rows.nth(1)?.strip_prefix("Patch ")?.get(..5)?.to_owned();
        for row in rows.by_ref().skip(1).take(12) {
            if !row.split_once("block_")?.1.starts_with(&id) {
                return None;
            }
        }
        rows.nth(13)?
            .strip_prefix("review ")?
            .starts_with(&id)
            .then(|| id.parse().ok())?
    }
    fn background(&self, screen: &vt100::Screen) -> Option<u32> {
        screen
            .rows(0, 10)
            .skip(17)
            .take(10)
            .filter_map(|row| row.strip_prefix("tool ")?.parse().ok())
            .max()
    }
    fn quit(&self) -> &'static [u8] {
        b"q"
    }
}

#[test]
fn all_patch_rows_and_the_review_marker_must_agree() {
    let mut screen = vt100::Parser::new(30.try_into().unwrap(), 100.try_into().unwrap(), 0);
    let workload = Agent { repaint: false };
    let mut data = vec![];
    draw(&mut data, 45, 40, true, true).unwrap();
    screen.process(&data);
    assert_eq!(workload.visible(screen.screen()), Some(45));
    assert_eq!(workload.background(screen.screen()), Some(40));
    screen.process(b"\x1b[29;1Hreview 00046");
    assert_eq!(workload.visible(screen.screen()), None);
    screen.process(b"\x1b[29;1Hreview 00045\x1b[15;1H\x1b[K");
    assert_eq!(workload.visible(screen.screen()), None);
}
