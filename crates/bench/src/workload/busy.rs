//! Keys answered on the bottom row while a truecolor animation fills the others.
use super::Run;
use crate::measure::{COLS, ROWS};
use anyhow::Result;
use std::{
    io::{self, Read, Write},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_nanos(1_000_000_000 / 60);

pub struct Animation;

fn frame(bytes: &mut Vec<u8>, i: u32) -> io::Result<()> {
    bytes.extend_from_slice(b"\x1b[?2026h");
    for row in 1..u32::from(ROWS) {
        write!(bytes, "\x1b[{row};1H")?;
        for col in 0..u32::from(COLS) {
            let r = (col * 3 + i * 7) % 256;
            let g = (row * 11 + col + i * 5) % 256;
            let b = (row * col + i * 13) % 256;
            let (x, y, z) = (255 - r, 255 - g, 255 - b);
            write!(bytes, "\x1b[38;2;{r};{g};{b};48;2;{x};{y};{z}m")?;
            bytes.push(33 + ((row * col + 17 * i) % 90) as u8);
        }
    }
    bytes.extend_from_slice(b"\x1b[0m\x1b[?2026l");
    Ok(())
}

// Two copies of the count, so that a partly drawn one is never misread.
fn count(n: u32) -> String {
    format!("\x1b[{ROWS};1H[{n:05}:{n:05}]")
}

fn animate(stop: mpsc::Receiver<()>) -> io::Result<()> {
    let start = Instant::now();
    let mut bytes = Vec::new();
    for i in 1.. {
        bytes.clear();
        frame(&mut bytes, i)?;
        io::stdout().write_all(&bytes)?;
        io::stdout().flush()?;
        let due = start + FRAME * i;
        let wait = due.saturating_duration_since(Instant::now());
        if stop.recv_timeout(wait) != Err(RecvTimeoutError::Timeout) {
            break;
        }
    }
    Ok(())
}

impl Run for Animation {
    fn serve(&self) -> Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        let (stop, stopped) = mpsc::channel();
        let animation = thread::spawn(move || animate(stopped));
        let answer = |n: u32| {
            let mut out = io::stdout().lock();
            out.write_all(count(n).as_bytes())?;
            out.flush()
        };
        answer(0)?;
        let keys = io::stdin().lock().bytes();
        for (key, n) in keys.zip(1..) {
            if [key?] == self.quit() {
                break;
            }
            answer(n)?;
        }
        drop(stop);
        animation.join().expect("animation panicked")?;
        crossterm::terminal::disable_raw_mode()?;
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
        frame(&mut bytes, i).unwrap();
        view.process(&bytes);
        let last = view.screen().cell(ROWS - 2, COLS - 1).unwrap();
        assert!(last.has_contents());
        let cell = view.screen().cell(0, 0).unwrap();
        (cell.contents().to_owned(), cell.fgcolor(), cell.bgcolor())
    };
    let (first, second) = (draw(1), draw(2));
    assert!(first.0 != second.0 && first.1 != second.1 && first.2 != second.2);
}
