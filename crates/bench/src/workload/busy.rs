//! A program that redraws the whole screen in truecolor at 60 Hz. Each frame
//! shows on its bottom row how many keys were read before it.
use super::{Run, fullscreen::Fullscreen};
use crate::measure::{COLS, ROWS};
use anyhow::Result;
use std::{
    io::{self, Write},
    sync::mpsc::TryRecvError,
    thread,
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

pub struct Animation;

fn frame(out: &mut impl Write, i: u32, pressed: u32) -> io::Result<()> {
    write!(out, "\x1b[?2026h")?;
    for row in 1..u32::from(ROWS) {
        write!(out, "\x1b[{row};1H")?;
        for col in 0..u32::from(COLS) {
            let r = (col * 3 + i * 7) % 256;
            let g = (row * 11 + col + i * 5) % 256;
            let b = (row * col + i * 13) % 256;
            let (x, y, z) = (255 - r, 255 - g, 255 - b);
            let glyph = char::from(33 + ((row * col + 17 * i) % 90) as u8);
            write!(out, "\x1b[38;2;{r};{g};{b};48;2;{x};{y};{z}m{glyph}")?;
        }
    }
    write!(out, "\x1b[0m{}\x1b[?2026l", count(pressed))?;
    out.flush()
}

// Two copies of the count, so that a partly drawn one is never misread.
fn count(n: u32) -> String {
    format!("\x1b[{ROWS};1H[{n:05}:{n:05}]")
}

impl Run for Animation {
    fn serve(&self) -> Result<()> {
        let Fullscreen { out, keys } = &mut Fullscreen::open(self.quit())?;
        let (mut pressed, mut next) = (0, Instant::now());
        for i in 1.. {
            loop {
                match keys.try_recv() {
                    Ok(_) => pressed += 1,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            frame(out, i, pressed)?;
            // Slow output delays the animation. It does not try to catch up.
            next = (next + FRAME).max(Instant::now());
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        Ok(())
    }

    fn key(&self, _: u32) -> &[u8] {
        b"x"
    }

    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let row = screen.rows(0, 13).nth(usize::from(ROWS) - 1)?;
        let (a, b) = row.strip_prefix('[')?.strip_suffix(']')?.split_once(':')?;
        (a == b).then(|| a.parse().ok())?
    }

    fn quit(&self) -> &'static [u8] {
        b"q"
    }
}

#[test]
fn partly_drawn_counts_are_ignored() {
    let mut view = vt100::Parser::new(ROWS.try_into().unwrap(), COLS.try_into().unwrap(), 0);
    assert_eq!(Animation.visible(view.screen()), None);
    let next = count(42);
    view.process(count(7).as_bytes());
    let (first, rest) = next.as_bytes().split_at(next.len() - 3);
    view.process(first);
    assert_eq!(Animation.visible(view.screen()), None);
    view.process(rest);
    assert_eq!(Animation.visible(view.screen()), Some(42));
}

#[test]
fn every_animated_cell_changes_between_frames() {
    let mut view = vt100::Parser::new(ROWS.try_into().unwrap(), COLS.try_into().unwrap(), 0);
    let mut draw = |i| {
        let mut bytes = Vec::new();
        frame(&mut bytes, i, 0).unwrap();
        view.process(&bytes);
        let last = view.screen().cell(ROWS - 2, COLS - 1).unwrap();
        assert!(last.has_contents());
        let cell = view.screen().cell(0, 0).unwrap();
        (cell.contents().to_owned(), cell.fgcolor(), cell.bgcolor())
    };
    let (first, second) = (draw(1), draw(2));
    assert!(first.0 != second.0 && first.1 != second.1 && first.2 != second.2);
}
