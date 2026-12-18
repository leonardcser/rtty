//! A workload is something to run on the far end, the keys that drive it, and a
//! way to read from the screen how many of those keys have taken effect.
mod busy;
mod nvim;
mod shell;
use anyhow::Result;
use clap::ValueEnum;

#[derive(Clone, Copy, ValueEnum)]
pub enum Workload {
    /// Type at a shell prompt
    Type,
    /// Scroll Neovim line by line
    Scroll,
    /// Scroll Neovim page by page
    Page,
    /// Press keys while the rest of the screen redraws at 60 Hz
    Busy,
}

pub trait Run {
    /// Run in the terminal at the far end until `quit` is received.
    fn serve(&self) -> Result<()>;
    /// The nth key to press, from zero.
    fn key(&self, n: u32) -> u8;
    /// Keys whose effect is fully visible. None while starting or mid-redraw.
    fn visible(&self, screen: &vt100::Screen) -> Option<u32>;
    fn quit(&self) -> &'static [u8];
}

impl Workload {
    pub fn build(self, keys: u32) -> Result<Box<dyn Run>> {
        Ok(match self {
            Self::Type => Box::new(shell::Typing::new(keys)?),
            Self::Scroll => Box::new(nvim::Scroll::lines(keys)),
            Self::Page => Box::new(nvim::Scroll::pages(keys)),
            Self::Busy => Box::new(busy::Animation),
        })
    }
}
