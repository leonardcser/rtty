//! Vary the amount of new content independently of the input rate.
use super::Run;
use anyhow::Result;
use std::io::{self, Read, Write};

pub struct Dashboard {
    pub mixed: bool,
}

impl Dashboard {
    // During selection-only phases the grid stays on the last page.
    fn page(&self, n: u32) -> u32 {
        if self.mixed && (n / 16) % 2 == 1 {
            n / 16 * 16
        } else {
            n
        }
    }
    fn draw(&self, out: &mut impl Write, n: u32) -> io::Result<()> {
        write!(out, "\x1b[?2026h\x1b[2;1HSelection {n:05}")?;
        let page = self.page(n);
        if page == n {
            let mut x = page + 1;
            for row in 3..29 {
                write!(out, "\x1b[{row};1H{page:05} \x1b[3{}m", row % 7)?;
                for _ in 0..13 {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    write!(out, "{:05} ", x % 100000)?;
                }
                write!(out, "\x1b[m{page:05}")?;
            }
        }
        write!(out, "\x1b[29;1HSelected {n:05}\x1b[?2026l")?;
        out.flush()
    }
}
impl Run for Dashboard {
    fn serve(&self) -> Result<()> {
        crossterm::terminal::enable_raw_mode()?;
        let mut out = io::BufWriter::new(io::stdout().lock());
        write!(out, "\x1b[?1049h\x1b[?25l")?;
        self.draw(&mut out, 0)?;
        for (key, n) in io::stdin().lock().bytes().zip(1..) {
            if key? == b'q' {
                break;
            }
            self.draw(&mut out, n)?;
        }
        write!(out, "\x1b[?25h\x1b[?1049l")?;
        out.flush()?;
        Ok(crossterm::terminal::disable_raw_mode()?)
    }
    fn key(&self, _: u32) -> &[u8] {
        b"j"
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut rows = screen.rows(0, crate::measure::COLS);
        let n = rows.nth(1)?.strip_prefix("Selection ")?.parse().ok()?;
        let page = format!("{:05}", self.page(n));
        for row in rows.by_ref().take(26) {
            if row.len() != 89 || !row.starts_with(&page) || !row.ends_with(&page) {
                return None;
            }
        }
        (rows.next()? == format!("Selected {n:05}")).then_some(n)
    }
    fn quit(&self) -> &'static [u8] {
        b"q"
    }
}

#[test]
fn a_selection_cannot_overtake_its_page() {
    let dashboard = Dashboard { mixed: true };
    let mut parser = vt100::Parser::new(30.try_into().unwrap(), 100.try_into().unwrap(), 0);
    let mut draw = |n| {
        let mut bytes = vec![];
        dashboard.draw(&mut bytes, n).unwrap();
        parser.process(&bytes);
        dashboard.visible(parser.screen())
    };
    assert_eq!(draw(15), Some(15));
    assert_eq!(draw(17), None);
    assert_eq!(draw(16), Some(16));
    assert_eq!(draw(17), Some(17));
}
