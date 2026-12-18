//! A workload is something to run on the far end, the keys that drive it, and a
//! way to read from the screen how many of those keys have taken effect.
mod agent;
mod busy;
mod git;
mod monitor;
mod nvim;
mod panels;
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
    /// Switch files in LazyGit with staged and unstaged changes
    Files,
    /// Scroll a large diff in LazyGit
    Diff,
    /// Navigate a live htop process list
    Htop,
    /// Navigate a simulated coding agent while its response streams
    Agent,
    /// The same agent, repainting the whole pane on every update
    Repaint,
    /// Replace an entire page of changing data in a synthetic dashboard
    Panels,
    /// Alternate full pages and small selection changes in the same session
    Mixed,
    /// Press keys while the rest of the screen redraws at 60 Hz
    Busy,
}

pub trait Run {
    /// Run in the terminal at the far end until `quit` is received.
    fn serve(&self) -> Result<()>;
    /// The nth key to press, from zero.
    fn key(&self, n: u32) -> &[u8];
    /// Keys whose effect is fully visible. None while starting or mid-redraw.
    fn visible(&self, screen: &vt100::Screen) -> Option<u32>;
    /// Sequence number of the most recent independent background update.
    fn background(&self, _screen: &vt100::Screen) -> Option<u32> {
        None
    }
    fn quit(&self) -> &'static [u8];
}

impl Workload {
    pub fn build(self, keys: u32) -> Result<Box<dyn Run>> {
        Ok(match self {
            Self::Type => Box::new(shell::Typing::new(keys)?),
            Self::Scroll => Box::new(nvim::Scroll::lines(keys)),
            Self::Page => Box::new(nvim::Scroll::pages(keys)),
            Self::Files | Self::Diff => {
                Box::new(git::Changes::new(keys, matches!(self, Self::Files))?)
            }
            Self::Htop => Box::new(monitor::Monitor::new(keys)?),
            Self::Agent | Self::Repaint => Box::new(agent::Agent {
                repaint: matches!(self, Self::Repaint),
            }),
            Self::Panels | Self::Mixed => Box::new(panels::Dashboard {
                mixed: matches!(self, Self::Mixed),
            }),
            Self::Busy => Box::new(busy::Animation),
        })
    }
}
