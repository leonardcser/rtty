//! Show typed characters before the server echoes them.
//!
//! Only plain characters at the end of a line are predicted, and only while the
//! server is seen to echo them. A matching echo is not proof that the remote
//! terminal still has echo enabled. Never rely on this for sensitive input.
use rtty_protocol::Size;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use vt100::{Color, Parser, Screen};

/// Below this round trip, the server's own echo already feels immediate.
const SLOW: Duration = Duration::from_millis(30);

struct Key {
    byte: u8,
    /// When to stop waiting for its echo
    expires: Instant,
}

pub struct Predictor {
    screen: Parser,
    boundary: Boundary,
    /// Keys without an echo yet, oldest first
    typed: VecDeque<Key>,
    /// How many of those are drawn
    shown: usize,
    /// Only trust a recent, literal echo, never text already on screen.
    echo_until: Option<Instant>,
}

impl Predictor {
    pub fn new(size: Size) -> Self {
        Self {
            screen: Parser::new(size.rows, size.cols, 0),
            boundary: Boundary::default(),
            typed: VecDeque::new(),
            shown: 0,
            echo_until: None,
        }
    }

    /// What to draw for input that was just sent to the server.
    pub fn input(&mut self, bytes: &[u8], rtt: Duration, now: Instant) -> Vec<u8> {
        let plain = bytes.iter().all(|byte| (b' '..=b'~').contains(byte));
        // Pastes, and keys that may do anything: wait for the server again.
        if !plain
            || bytes.len() > 8
            || rtt < SLOW
            || self.typed.len() + bytes.len() > 64
            || !self.boundary.is_clear()
            || !has_room(self.screen.screen(), self.typed.len() + bytes.len())
        {
            return self.reset();
        }
        let mut out = self.expire(now);
        let expires = now + (rtt * 4).clamp(Duration::from_secs(1), Duration::from_secs(3));
        self.typed
            .extend(bytes.iter().map(|&byte| Key { byte, expires }));
        out.extend(self.draw());
        out
    }

    /// Server output, with the predictions around it corrected.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = self.erase();
        out.extend_from_slice(bytes);
        let (row, col) = self.screen.screen().cursor_position();
        self.screen.process(bytes);
        self.boundary.advance(bytes);
        // Prompt changes, redraws and unrelated output all break confidence.
        let n = bytes.len();
        if n > 0
            && n <= self.typed.len()
            && self
                .typed
                .iter()
                .take(n)
                .map(|key| key.byte)
                .eq(bytes.iter().copied())
            && self.screen.screen().cursor_position() == (row, col + n as u16)
        {
            self.echo_until = Some(self.typed[n - 1].expires);
            self.typed.drain(..n);
            out.extend(self.draw());
        } else if n > 0 {
            self.reset();
        } else {
            out.extend(self.draw());
        }
        out
    }

    pub fn resize(&mut self, size: Size) -> Vec<u8> {
        self.screen.screen_mut().set_size(size.rows, size.cols);
        self.reset()
    }

    /// When to call `expire`, if nothing else happens first.
    pub fn deadline(&self) -> Option<Instant> {
        self.typed
            .front()
            .map(|key| key.expires)
            .or(self.echo_until)
    }

    /// Take back keys the server has not echoed in time.
    pub fn expire(&mut self, now: Instant) -> Vec<u8> {
        if self.deadline().is_none_or(|at| now < at) {
            return Vec::new();
        }
        self.reset()
    }

    /// Remove any outstanding guess, including on disconnect.
    pub fn reset(&mut self) -> Vec<u8> {
        self.typed.clear();
        self.echo_until = None;
        self.erase()
    }

    fn erase(&mut self) -> Vec<u8> {
        match std::mem::take(&mut self.shown) {
            0 => Vec::new(),
            n => format!("\x1b[{n}D\x1b[{n}X").into_bytes(),
        }
    }

    fn draw(&mut self) -> Vec<u8> {
        if self.echo_until.is_none() || !self.boundary.is_clear() {
            return Vec::new();
        }
        if !has_room(self.screen.screen(), self.typed.len()) {
            return self.reset();
        }
        let new = self.typed.iter().skip(self.shown).map(|key| key.byte);
        let out = new.collect();
        self.shown = self.typed.len();
        out
    }
}

/// Whether `n` characters can be drawn at the cursor and erased without trace.
fn has_room(screen: &Screen, n: usize) -> bool {
    let (row, col) = screen.cursor_position();
    let (_, cols) = screen.size();
    let end = usize::from(col) + n;
    // Programs with their own cursor leave the real one hidden, anywhere.
    let ordinary = !screen.alternate_screen() && !screen.hide_cursor();
    let erasable = screen.bgcolor() == Color::Default && !screen.inverse();
    // Stay clear of the last column, where the next character may wrap.
    ordinary
        && erasable
        && end + 1 < usize::from(cols.get())
        && (col..=end as u16).all(|x| {
            let cell = screen.cell(row, x);
            cell.is_some_and(|cell| {
                !cell.has_contents() && cell.bgcolor() == Color::Default && !cell.inverse()
            })
        })
}

/// Tracks whether output stopped between characters and escape sequences, the
/// only places where something else can be written.
#[derive(Default, PartialEq)]
enum Boundary {
    #[default]
    Clear,
    Escape,
    Control,
    Text,
    TextEscape,
    Utf8(u8),
}

impl Boundary {
    fn is_clear(&self) -> bool {
        *self == Self::Clear
    }

    fn advance(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            *self = match (&self, byte) {
                (_, 0x18 | 0x1a) => Self::Clear,
                (Self::Text, 0x07) => Self::Clear,
                (Self::Text, 0x1b) => Self::TextEscape,
                (Self::Text, _) => Self::Text,
                (Self::TextEscape, b'\\') => Self::Clear,
                (_, 0x1b) => Self::Escape,
                (Self::Escape | Self::TextEscape, b'[') => Self::Control,
                (Self::Escape | Self::TextEscape, b']' | b'P' | b'_' | b'^' | b'X') => Self::Text,
                (Self::Escape, 0x00..=0x2f) => Self::Escape,
                (Self::Control, 0x00..=0x3f) => Self::Control,
                (Self::Utf8(2..), 0x80..=0xbf) => {
                    let Self::Utf8(left) = self else {
                        unreachable!()
                    };
                    Self::Utf8(*left - 1)
                }
                (Self::Clear | Self::Utf8(_), 0xc2..=0xdf) => Self::Utf8(1),
                (Self::Clear | Self::Utf8(_), 0xe0..=0xef) => Self::Utf8(2),
                (Self::Clear | Self::Utf8(_), 0xf0..=0xf4) => Self::Utf8(3),
                _ => Self::Clear,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTT: Duration = Duration::from_millis(100);

    /// A terminal that gets predictions, beside one that only gets the truth.
    struct Session {
        predictor: Predictor,
        terminal: Parser,
        server: Parser,
        now: Instant,
    }

    /// Everything a user can see. Blank cells have no visible text color.
    fn visible(screen: &Screen) -> impl PartialEq + std::fmt::Debug {
        let cells = (0..6).flat_map(|row| (0..40).map(move |col| (row, col)));
        let cells = cells.map(|(row, col)| {
            let cell = screen.cell(row, col).unwrap();
            let text = cell.has_contents().then(|| {
                let text = cell.contents().to_owned();
                (text, cell.fgcolor(), cell.bold(), cell.underline())
            });
            (text, cell.bgcolor(), cell.inverse())
        });
        let pen = (screen.fgcolor(), screen.bgcolor(), screen.inverse());
        let cursor = (screen.cursor_position(), screen.hide_cursor());
        (cells.collect::<Vec<_>>(), pen, cursor)
    }

    impl Session {
        fn new() -> Self {
            let size = Size::new(40, 6).unwrap();
            let parser = || Parser::new(size.rows, size.cols, 0);
            Self {
                predictor: Predictor::new(size),
                terminal: parser(),
                server: parser(),
                now: Instant::now(),
            }
        }
        fn key(&mut self, bytes: &[u8]) {
            let out = self.predictor.input(bytes, RTT, self.now);
            self.terminal.process(&out);
            self.check();
        }
        fn server(&mut self, bytes: &[u8]) {
            self.server.process(bytes);
            let out = self.predictor.output(bytes);
            self.terminal.process(&out);
            self.check();
        }
        /// Erasing predictions must always leave exactly the server's screen.
        fn check(&mut self) {
            if !self.predictor.boundary.is_clear() {
                assert_eq!(self.predictor.shown, 0);
                return;
            }
            let mut screen = Parser::new(6.try_into().unwrap(), 40.try_into().unwrap(), 0);
            *screen.screen_mut() = self.terminal.screen().clone();
            if self.predictor.shown > 0 {
                let n = self.predictor.shown;
                screen.process(format!("\x1b[{n}D\x1b[{n}X").as_bytes());
            }
            assert_eq!(visible(screen.screen()), visible(self.server.screen()));
        }
        fn line(&self) -> String {
            let (row, _) = self.terminal.screen().cursor_position();
            self.terminal.screen().rows(0, 40).nth(row.into()).unwrap()
        }
    }

    #[test]
    fn typing_appears_at_once_after_the_first_echo() {
        let mut s = Session::new();
        s.server(b"$ ");
        s.key(b"g");
        assert_eq!(s.line(), "$ ");
        s.key(b"i");
        s.server(b"g");
        assert_eq!(s.line(), "$ gi");
        s.key(b"t");
        assert_eq!(s.line(), "$ git");
        s.server(b"it");
        assert_eq!(s.line(), "$ git");
        assert!(s.predictor.typed.is_empty());
    }

    #[test]
    fn typing_after_enter_waits_for_a_new_echo() {
        let mut s = Session::new();
        s.server(b"$ ");
        for &key in b"sudo" {
            s.key(&[key]);
            s.server(&[key]);
        }
        s.key(b"\r");
        s.key(b"x");
        s.server(b"\r\nPassword: ");
        for &key in b"hunter2" {
            s.key(&[key]);
            assert_eq!(s.line().trim_end(), "Password:");
        }
    }

    #[test]
    fn a_prompt_change_is_not_an_echo_even_if_the_suffix_matches() {
        for prompt in [&b"\r\n$ a"[..], b"\r$ a", b"\r\nPin", b"\x1b[0m"] {
            let mut s = Session::new();
            s.server(b"$ ");
            s.key(b"a");
            s.server(b"a");
            s.key(b"a");
            s.server(prompt);
            s.key(b"b");
            assert_eq!(s.predictor.shown, 0);
        }
    }

    #[test]
    fn a_pause_expires_confidence_even_without_pending_keys() {
        let mut s = Session::new();
        s.server(b"$ ");
        s.key(b"a");
        s.server(b"a");
        s.now += Duration::from_secs(4);
        s.key(b"b");
        assert_eq!(s.line(), "$ a");
    }

    #[test]
    fn only_the_end_of_an_ordinary_line_is_predicted() {
        for setup in [
            &b"\x1b[?1049h"[..],      // full-screen program
            b"\x1b[?25l",             // program with its own cursor
            b"ghost\x1b[5D",          // suggestion after the cursor
            b"\x1b[41m",              // colored background
            b"\x1b[38G",              // next to the right edge
            b"\x1b[1;30H\x1b]0;open", // output stopped inside a sequence
        ] {
            let mut s = Session::new();
            s.server(b"$ ");
            s.key(b"a");
            s.server(b"a");
            s.server(setup);
            s.key(b"b");
            assert_eq!(s.predictor.shown, 0, "{:?}", setup.escape_ascii());
        }
    }

    #[test]
    fn wrong_or_missing_echo_is_taken_back() {
        let mut s = Session::new();
        s.server(b"$ ");
        s.key(b"a");
        s.server(b"a");
        s.key(b"b");
        assert_eq!(s.line(), "$ ab");
        s.server(b"*");
        assert_eq!(s.line(), "$ a*");
        s.key(b"c");
        s.server(b"c");
        s.key(b"d");
        assert_eq!(s.line(), "$ a*cd");
        let late = s.predictor.deadline().unwrap();
        let out = s.predictor.expire(late);
        s.terminal.process(&out);
        s.check();
        assert_eq!(s.line(), "$ a*c");
    }

    #[test]
    fn fast_connections_are_left_alone() {
        let mut s = Session::new();
        s.server(b"$ ");
        for &key in b"ls" {
            let out = s.predictor.input(&[key], Duration::from_millis(5), s.now);
            assert!(out.is_empty());
            s.server(&[key]);
        }
    }

    /// Random typing against random output, split and delayed at any point.
    #[test]
    fn the_screen_always_returns_to_what_the_server_sent() {
        let mut seed = 1u64;
        let mut random = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let extra: [&[u8]; 14] = [
            b"\r\n$ ",
            b"\x08 \x08",
            b"\x1b[31mred\x1b[0m",
            b"\x1b[2Dxy",
            "\u{e9}\u{4e16}\u{1f600}".as_bytes(),
            b"\x1b]0;title\x07",
            b"\x1b_Gf=24;AAAA\x1b\\",
            b"\x1b[90mghost\x1b[0m\x1b[5D",
            b"\x1b[K",
            b"\x1b[H\x1b[2J",
            b"\x1b[44m",
            b"\x1b[0m",
            b"\x1b[?1049h\x1b[?1049l",
            b"\x1b[?25l \x1b[?25h",
        ];
        let mut predicted = 0;
        for _ in 0..100 {
            let mut s = Session::new();
            let mut wire = VecDeque::from(*b"$ ");
            for _ in 0..60 {
                match random(10) {
                    0 => s.key([&b"\r"[..], b"\x7f", b"\x1b[A", b"\x03"][random(4)]),
                    1..5 => {
                        let key = b'a' + random(4) as u8;
                        s.key(&[key]);
                        // Most keys are echoed, as they would be at a prompt.
                        if random(8) > 0 {
                            wire.push_back(key);
                        }
                    }
                    5 => wire.extend(extra[random(extra.len())]),
                    _ => {
                        let n = random(wire.len() + 1);
                        let bytes: Vec<_> = wire.drain(..n).collect();
                        s.server(&bytes);
                    }
                }
                predicted += s.predictor.shown;
            }
        }
        assert!(predicted > 500, "too few predictions: {predicted}");
    }
}
