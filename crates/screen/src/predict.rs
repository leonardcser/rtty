//! Show typed characters before the server echoes them, in any program.
//!
//! Guesses are drawn over an exact copy of the server's screen and taken back
//! before anything else is written. Nothing is shown until the program has echoed
//! an earlier key of the same burst in the expected cell. A matching echo is not
//! proof that the remote terminal still has echo enabled. Never rely on this for
//! sensitive input.
use rtty_protocol::Size;
use std::{
    collections::VecDeque,
    fmt::Write,
    num::NonZeroU16,
    time::{Duration, Instant},
};
use vt100::{Color, Parser, Screen};

/// Below this round trip, the server's own echo already feels immediate.
const SLOW: Duration = Duration::from_millis(30);
/// Unfinished output to hold back before giving up on guesses.
const HOLD: usize = 64 * 1024;
const BEGIN: &str = "\x1b[?2026h";
const END: &str = "\x1b[?2026l";

struct Key {
    byte: u8,
    row: u16,
    col: u16,
    /// The cell already showed this character, so seeing it proves nothing.
    ambiguous: bool,
    shown: bool,
    /// When to stop waiting for its echo
    expires: Instant,
}

/// Whether the program is in the middle of a synchronized update
#[derive(Default)]
struct Synchronized(bool);

impl vt100::Callbacks for Synchronized {
    fn unhandled_csi(
        &mut self,
        _: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        op: char,
    ) {
        if (first, second) == (Some(b'?'), None) && params.contains(&&[2026][..]) {
            self.0 = op == 'h' || self.0 && op != 'l';
        }
    }
}

/// Server output that cannot be shown yet without losing sight of the guesses.
struct Held {
    undo: String,
    bytes: Vec<u8>,
}

impl Held {
    /// Take the guesses back and pass the output on unchanged.
    fn release(self) -> Vec<u8> {
        [synchronized(&[self.undo.as_bytes()]), self.bytes].concat()
    }
}

pub struct Predictor {
    server: Parser<Synchronized>,
    boundary: Boundary,
    /// Keys without an echo yet, oldest first
    typed: VecDeque<Key>,
    /// Until when an echo in the expected place vouches for the next keys
    trusted: Option<Instant>,
    /// A key that may do anything was pressed. Keep what is already drawn, but
    /// draw nothing new until every key before it is settled.
    closed: bool,
    /// The terminal while it shows guesses
    drawn: Option<Parser>,
    held: Option<Held>,
}

impl Predictor {
    pub fn new(size: Size) -> Self {
        Self {
            server: Parser::new_with_callbacks(size.rows, size.cols, 0, Synchronized::default()),
            boundary: Boundary::default(),
            typed: VecDeque::new(),
            trusted: None,
            closed: false,
            drawn: None,
            held: None,
        }
    }

    /// What to draw for input that was just sent to the server.
    pub fn input(&mut self, bytes: &[u8], rtt: Duration, now: Instant) -> Vec<u8> {
        let out = self.expire(now);
        if self.trusted.is_some_and(|until| now >= until) {
            self.trusted = None;
        }
        // Pastes, and keys that may do anything: wait for the server again.
        let plain = bytes.iter().all(|byte| (b' '..=b'~').contains(byte));
        if !plain || bytes.len() > 8 || rtt < SLOW || !self.between_updates() {
            self.close();
        }
        if self.closed || !plain || !self.type_at_cursor(bytes, rtt, now) {
            return out;
        }
        let drawn = self.draw();
        [out, synchronized(&[drawn.as_bytes()])].concat()
    }

    /// Server output, with the guesses around it corrected.
    pub fn output(&mut self, bytes: &[u8]) -> Vec<u8> {
        if let Some(drawn) = self.drawn.take() {
            self.held = Some(Held {
                undo: self.server.screen().state_diff(drawn.screen()),
                bytes: Vec::new(),
            });
        }
        self.server.process(bytes);
        self.boundary.advance(bytes);
        let whole = self.between_updates();
        if let Some(held) = &mut self.held {
            held.bytes.extend_from_slice(bytes);
            if !whole && held.bytes.len() < HOLD {
                return Vec::new();
            }
        }
        if whole {
            self.confirm();
        }
        let redo = self.draw();
        match self.held.take() {
            None => [bytes, &synchronized(&[redo.as_bytes()])].concat(),
            // The program's own markers would show the moment without guesses.
            Some(held) if whole => {
                let bytes = without_markers(&held.bytes);
                synchronized(&[held.undo.as_bytes(), &bytes, redo.as_bytes()])
            }
            Some(held) => held.release(),
        }
    }

    pub fn resize(&mut self, size: Size) -> Vec<u8> {
        let out = self.reset();
        self.server.screen_mut().set_size(size.rows, size.cols);
        out
    }

    /// When to call `expire`, if nothing else happens first.
    pub fn deadline(&self) -> Option<Instant> {
        self.typed.front().map(|key| key.expires)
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
        self.distrust();
        if let Some(held) = self.held.take() {
            return held.release();
        }
        let undo = self.drawn.take();
        let undo = undo.map(|drawn| self.server.screen().state_diff(drawn.screen()));
        synchronized(&[undo.unwrap_or_default().as_bytes()])
    }

    fn distrust(&mut self) {
        self.typed.clear();
        self.trusted = None;
        self.closed = false;
    }

    fn close(&mut self) {
        self.trusted = None;
        self.closed = !self.typed.is_empty();
    }

    fn between_updates(&self) -> bool {
        self.boundary == Boundary::Clear && !self.server.callbacks().0
    }

    /// Queue keys for the cells after the cursor. False if they do not fit there.
    fn type_at_cursor(&mut self, bytes: &[u8], rtt: Duration, now: Instant) -> bool {
        let screen = self.server.screen();
        let cols = screen.size().1.get();
        let expires = now + (rtt * 4).clamp(Duration::from_secs(1), Duration::from_secs(3));
        for &byte in bytes {
            let (row, col) = match self.typed.back() {
                Some(key) => (key.row, key.col + 1),
                None => screen.cursor_position(),
            };
            let ambiguous = shows(screen, row, col, byte);
            // Only append. Inserting would move text that may belong to anything.
            // Stay clear of the last column, where the next character may wrap.
            let free = ambiguous || shows(screen, row, col, b' ');
            if screen.hide_cursor() || !free || col + 2 >= cols || self.typed.len() >= 64 {
                self.close();
                return false;
            }
            self.typed.push_back(Key {
                byte,
                row,
                col,
                ambiguous,
                shown: false,
                expires,
            });
        }
        true
    }

    /// Compare what was typed with what the server now shows.
    fn confirm(&mut self) {
        let screen = self.server.screen();
        // A hidden cursor may be anywhere, for example during a redraw.
        if screen.hide_cursor() {
            return;
        }
        let cursor = screen.cursor_position();
        while let Some(key) = self.typed.front() {
            if cursor == (key.row, key.col) {
                break; // No echo yet
            }
            let passed = cursor.0 == key.row && cursor.1 > key.col;
            if !passed || !shows(screen, key.row, key.col, key.byte) {
                return self.distrust();
            }
            if !key.ambiguous && !self.closed {
                self.trusted = Some(key.expires);
            }
            self.typed.pop_front();
        }
        self.closed &= !self.typed.is_empty();
    }

    /// Bring the terminal from what it shows to the server's screen plus guesses.
    fn draw(&mut self) -> String {
        if !self.between_updates() {
            return String::new();
        }
        if self.trusted.is_some() && !self.closed {
            self.typed.iter_mut().for_each(|key| key.shown = true);
        }
        if !self.typed.front().is_some_and(|key| key.shown) {
            return String::new();
        }
        let server = self.server.screen();
        // The size comes with the screen.
        let mut terminal = Parser::new(NonZeroU16::MIN, NonZeroU16::MIN, 0);
        *terminal.screen_mut() = server.clone();
        for key in self.typed.iter().take_while(|key| key.shown) {
            let text = styled(terminal.screen(), key);
            terminal.process(text.as_bytes());
        }
        let previous = self.drawn.as_ref().map_or(server, Parser::screen);
        let out = terminal.screen().state_diff(previous);
        self.drawn = Some(terminal);
        out
    }
}

/// Whether a cell holds this character. An empty cell looks like a space.
fn shows(screen: &Screen, row: u16, col: u16, byte: u8) -> bool {
    screen.cell(row, col).is_some_and(|cell| {
        cell.contents().as_bytes() == [byte] || byte == b' ' && !cell.has_contents()
    })
}

/// One typed character, in the style of the text it continues.
fn styled(screen: &Screen, key: &Key) -> String {
    let mut out = format!("\x1b[{};{}H\x1b[0", key.row + 1, key.col + 1);
    let previous = key
        .col
        .checked_sub(1)
        .filter(|&col| !shows(screen, key.row, col, b' '));
    if let Some(cell) = previous.and_then(|col| screen.cell(key.row, col)) {
        out.push_str(if cell.bold() { ";1" } else { "" });
        out.push_str(if cell.italic() { ";3" } else { "" });
        color(&mut out, cell.fgcolor(), 30);
    }
    if let Some(cell) = screen.cell(key.row, key.col) {
        color(&mut out, cell.bgcolor(), 40);
    }
    out.push('m');
    out.push(key.byte.into());
    out
}

fn color(out: &mut String, color: Color, base: u8) {
    let extended = base + 8;
    let _ = match color {
        Color::Default => Ok(()),
        Color::Idx(i) => write!(out, ";{extended};5;{i}"),
        Color::Rgb(r, g, b) => write!(out, ";{extended};2;{r};{g};{b}"),
    };
}

/// Join parts into one synchronized update, unless there is nothing to show.
fn synchronized(parts: &[&[u8]]) -> Vec<u8> {
    if parts.iter().all(|part| part.is_empty()) {
        return Vec::new();
    }
    [&[BEGIN.as_bytes()], parts, &[END.as_bytes()]]
        .concat()
        .concat()
}

fn without_markers(mut bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    while let Some((&first, rest)) = bytes.split_first() {
        let marker = [BEGIN, END]
            .iter()
            .find(|m| bytes.starts_with(m.as_bytes()));
        if let Some(marker) = marker {
            bytes = &bytes[marker.len()..];
        } else {
            out.push(first);
            bytes = rest;
        }
    }
    out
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
    fn advance(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            *self = match (&*self, byte) {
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
                (Self::Utf8(left @ 2..), 0x80..=0xbf) => Self::Utf8(left - 1),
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
        /// A prompt that has just echoed one key
        fn trusted() -> Self {
            let mut s = Self::new();
            s.server(b"$ ");
            s.key(b"a");
            s.server(b"a");
            s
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
        /// Without guesses or held output, the terminal is exactly the server's.
        fn check(&self) {
            if self.predictor.drawn.is_none() && self.predictor.held.is_none() {
                let (terminal, server) = (self.terminal.screen(), self.server.screen());
                assert_eq!(terminal.state_formatted(), server.state_formatted());
                assert_eq!(terminal.alternate_screen(), server.alternate_screen());
            }
        }
        fn line(&self) -> String {
            let (row, _) = self.terminal.screen().cursor_position();
            let line = self.terminal.screen().rows(0, 40).nth(row.into());
            line.unwrap().trim_end().into()
        }
    }

    #[test]
    fn typing_appears_at_once_after_the_first_echo() {
        let mut s = Session::new();
        s.server(b"$ ");
        s.key(b"g");
        assert_eq!(s.line(), "$");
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
    fn full_screen_programs_are_predicted_in_their_own_style() {
        let mut s = Session::new();
        s.server(b"\x1b[?1049h\x1b[44m\x1b[2J\x1b[2;1H\x1b[31m> ");
        s.key(b"a");
        s.server(b"\x1b[?25l\x1b[6;1H1,4\x1b[2;3H\x1b[1ma\x1b[?25h");
        s.key(b"b");
        assert_eq!(s.line(), "> ab");
        let cell = s.terminal.screen().cell(1, 3).unwrap();
        assert!(cell.bold());
        assert_eq!(cell.fgcolor(), Color::Idx(1));
        assert_eq!(cell.bgcolor(), Color::Idx(4));
    }

    #[test]
    fn a_redraw_never_shows_the_moment_without_guesses() {
        let mut s = Session::trusted();
        s.key(b"b");
        s.server.process(b"\x1b[?2026h\x1b[5;1Hstatus");
        assert!(s.predictor.output(b"\x1b[?2026h\x1b[5;1Hstatus").is_empty());
        let out = s.predictor.output(b"\x1b[1;4H\x1b[?2026l");
        let out = String::from_utf8(out).unwrap();
        assert_eq!(
            (out.matches(BEGIN).count(), out.matches(END).count()),
            (1, 1)
        );
        assert!(out.starts_with(BEGIN) && out.ends_with(END));
        s.terminal.process(out.as_bytes());
        assert_eq!(s.line(), "$ ab");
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
            assert_eq!(s.line(), "Password:");
        }
    }

    #[test]
    fn a_command_key_keeps_pending_text_but_the_next_key_is_not_drawn() {
        let mut s = Session::trusted();
        s.key(b"b");
        s.key(b"c");
        s.key(b"\x1b");
        s.key(b"j");
        assert_eq!(s.line(), "$ abc");
        s.server(b"b");
        assert_eq!(s.line(), "$ abc");
        s.server(b"c");
        s.key(b"j");
        assert_eq!(s.line(), "$ abc");
    }

    #[test]
    fn moving_over_a_matching_character_is_not_an_echo() {
        let mut s = Session::new();
        s.server(b"\x1b[?1049hllll\x1b[H");
        for _ in 0..3 {
            s.key(b"l");
            s.server(b"\x1b[C");
            assert!(s.predictor.trusted.is_none());
        }
    }

    #[test]
    fn a_prompt_change_is_not_an_echo_even_if_the_suffix_matches() {
        for prompt in [&b"\r\n$ a"[..], b"\r\nPin", b"\x1b[H"] {
            let mut s = Session::trusted();
            s.key(b"a");
            s.server(prompt);
            s.key(b"b");
            assert!(s.predictor.drawn.is_none());
        }
    }

    #[test]
    fn a_pause_expires_confidence_even_without_pending_keys() {
        let mut s = Session::trusted();
        s.now += Duration::from_secs(4);
        s.key(b"b");
        assert_eq!(s.line(), "$ a");
    }

    #[test]
    fn only_visible_cursors_at_the_end_of_text_are_predicted() {
        for setup in [
            &b"\x1b[?25l"[..],        // program with its own cursor
            b"ghost\x1b[5D",          // text after the cursor
            b"\x1b[39G",              // next to the right edge
            b"\x1b[1;30H\x1b]0;open", // output stopped inside a sequence
            b"\x1b[?2026h",           // or inside an update
        ] {
            let mut s = Session::trusted();
            s.server(setup);
            s.key(b"b");
            assert!(s.predictor.drawn.is_none(), "{}", setup.escape_ascii());
        }
    }

    #[test]
    fn wrong_or_missing_echo_is_taken_back() {
        let mut s = Session::trusted();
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
        let extra: [&[u8]; 18] = [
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
            b"\x1b[?1049h",
            b"\x1b[?1049l",
            b"\x1b[?25l",
            b"\x1b[?25h",
            b"\x1b[?2026h\x1b[s\x1b[3;3Hsync\x1b[?2026l",
            b"\x1b[?2026h",
        ];
        let mut predicted = 0;
        for _ in 0..200 {
            let mut s = Session::new();
            let mut wire = VecDeque::from(*b"$ ");
            for _ in 0..80 {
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
                    6 if random(6) == 0 => {
                        s.now += Duration::from_secs(4);
                        let out = s.predictor.expire(s.now);
                        s.terminal.process(&out);
                        s.check();
                    }
                    _ => {
                        let n = random(wire.len() + 1);
                        let bytes: Vec<_> = wire.drain(..n).collect();
                        s.server(&bytes);
                    }
                }
                predicted += usize::from(s.predictor.drawn.is_some());
            }
            let out = s.predictor.reset();
            s.terminal.process(&out);
            s.check();
        }
        assert!(predicted > 500, "too few predictions: {predicted}");
    }
}
