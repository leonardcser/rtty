//! Authoritative VT state and a bounded client replica. Deltas reference a
//! confirmed screen, not necessarily the most recently transmitted screen.
mod predict;
use anyhow::{Result, ensure};
pub use predict::Predictor;
use rtty_protocol::{Frame, Size};
use std::collections::VecDeque;
use vt100::{Parser, Screen};

#[derive(Default)]
struct History(VecDeque<(u64, Screen)>);

impl History {
    fn push(&mut self, id: u64, screen: Screen) {
        const CAPACITY: usize = 24;
        if self.0.len() == CAPACITY {
            self.0.pop_front();
        }
        self.0.push_back((id, screen));
    }
    fn get(&self, id: u64) -> Option<&Screen> {
        self.0.iter().rev().find(|(n, _)| *n == id).map(|(_, s)| s)
    }
}

#[derive(Default)]
enum Redraw {
    #[default]
    Idle,
    Ready,
    // When a new redraw overtakes an unsent one, keep the last complete
    // screen. The parser can then continue processing the same PTY read.
    Open(Option<Box<Screen>>),
}

#[derive(Default)]
struct Responses {
    bytes: Vec<u8>,
    redraw: Redraw,
}
impl vt100::Callbacks for Responses {
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        a: Option<u8>,
        b: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        if a == Some(b'?') && params.iter().any(|p| *p == [2026]) {
            let open = matches!(self.redraw, Redraw::Open(_));
            match (b, c) {
                (None, 'h') if !open => {
                    let ready = matches!(self.redraw, Redraw::Ready);
                    self.redraw = Redraw::Open(ready.then(|| Box::new(screen.clone())));
                }
                (None, 'l') if open => self.redraw = Redraw::Ready,
                // TUIs may query the mode before using synchronized output.
                (Some(b'$'), 'p') => self.bytes.extend_from_slice(if open {
                    b"\x1b[?2026;1$y"
                } else {
                    b"\x1b[?2026;2$y"
                }),
                _ => {}
            }
        }
        if a.is_some() || b.is_some() {
            return;
        }
        match (c, params) {
            ('n', [[6]]) => {
                let (y, x) = screen.cursor_position();
                self.bytes
                    .extend(format!("\x1b[{};{}R", y + 1, x + 1).bytes());
            }
            ('n', [[5]]) => self.bytes.extend_from_slice(b"\x1b[0n"),
            ('c', [] | [[0]]) => self.bytes.extend_from_slice(b"\x1b[?1;2c"),
            _ => {}
        }
    }
}

pub struct Terminal {
    parser: Parser<Responses>,
    size: Size,
    history: History,
    ack: u64,
    id: u64,
}

impl Terminal {
    pub fn new(size: Size) -> Self {
        Self {
            parser: Parser::new_with_callbacks(size.rows, size.cols, 0, Responses::default()),
            size,
            history: History::default(),
            ack: 0,
            id: 0,
        }
    }
    pub fn process(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.parser.process(bytes);
        std::mem::take(&mut self.parser.callbacks_mut().bytes)
    }
    pub fn holding_redraw(&self) -> bool {
        matches!(self.parser.callbacks().redraw, Redraw::Open(None))
    }
    pub fn resize(&mut self, size: Size) {
        if let Redraw::Open(saved) = &mut self.parser.callbacks_mut().redraw {
            *saved = None;
        }
        self.parser.set_size(size.rows, size.cols);
        self.size = size;
        self.history = History::default();
    }
    pub fn acknowledge(&mut self, id: u64) {
        if id > self.ack && self.history.get(id).is_some() {
            self.ack = id;
        }
    }
    pub fn frame(&mut self, force_full: bool) -> Result<Frame> {
        let (live, state) = self.parser.screen_and_callbacks_mut();
        let screen = match &mut state.redraw {
            Redraw::Open(saved) => saved.take().map_or_else(|| live.clone(), |s| *s),
            _ => {
                state.redraw = Redraw::Idle;
                live.clone()
            }
        };
        let (base, text) = match self.history.get(self.ack) {
            Some(previous) if !force_full => (self.ack, screen.state_diff(previous)),
            _ => (0, screen.state_formatted()),
        };
        self.id += 1;
        self.history.push(self.id, screen);
        Frame::new(self.id, base, self.size, text)
    }
}

#[derive(Debug, PartialEq)]
pub enum Update {
    Render(String),
    Stale,
    NeedSnapshot,
}

#[derive(Default)]
pub struct Replica {
    history: History,
    id: u64,
}

impl Replica {
    pub fn apply(&mut self, frame: Frame) -> Result<Update> {
        let (id, base, size) = (frame.id, frame.base, frame.size);
        if id <= self.id {
            return Ok(Update::Stale);
        }
        ensure!(base < id, "invalid frame dependency");
        size.validate()?;
        let mut parser = Parser::new(size.rows, size.cols, 0);
        if base != 0 {
            let Some(previous) = self.history.get(base) else {
                return Ok(Update::NeedSnapshot);
            };
            ensure!(
                previous.size() == (size.rows, size.cols),
                "delta changed dimensions"
            );
            *parser.screen_mut() = previous.clone();
        }
        parser.process(&frame.unpack()?);
        let screen = parser.screen();
        let text = match self.history.get(self.id) {
            Some(old) if old.size() == screen.size() => screen.state_diff(old),
            _ => screen.state_formatted(),
        };
        self.history.push(id, screen.clone());
        self.id = id;
        Ok(Update::Render(text))
    }
}

#[cfg(test)]
mod tests;
