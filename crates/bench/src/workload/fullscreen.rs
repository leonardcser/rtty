//! The terminal of a synthetic full-screen program.
use anyhow::Result;
use std::{
    io::{self, BufWriter, Read, StdoutLock, Write},
    sync::mpsc,
    thread,
};

/// Holds the alternate screen in raw mode, and restores the terminal on drop.
pub struct Fullscreen {
    pub out: BufWriter<StdoutLock<'static>>,
    /// Disconnects when the program should quit
    pub keys: mpsc::Receiver<u8>,
}

impl Fullscreen {
    pub fn open(quit: &'static [u8]) -> Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        let (tx, keys) = mpsc::channel();
        // Large enough for a truecolor frame, which leaves in one write.
        let out = BufWriter::with_capacity(1 << 18, io::stdout().lock());
        let mut terminal = Self { out, keys };
        terminal.out.write_all(b"\x1b[?1049h\x1b[?25l")?;
        thread::spawn(move || {
            for key in io::stdin().lock().bytes().map_while(Result::ok) {
                if [key] == quit || tx.send(key).is_err() {
                    break;
                }
            }
        });
        Ok(terminal)
    }
}

impl Drop for Fullscreen {
    fn drop(&mut self) {
        let _ = self.out.write_all(b"\x1b[?25h\x1b[?1049l");
        let _ = self.out.flush();
        let _ = crossterm::terminal::disable_raw_mode();
    }
}
