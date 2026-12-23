//! A workload is something to run on the far end, the keys that drive it, and a
//! way to read from the screen how many of those keys have taken effect.
mod agent;
mod busy;
mod chat;
mod flood;
mod fullscreen;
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
    /// Press keys in a full-screen program that redraws at 60 Hz
    Busy,
    /// Type into Neovim in insert mode
    Insert,
    /// Move the cursor in Neovim's normal mode
    Normal,
    /// Type a prompt while a simulated agent's answer streams above it
    Chat,
    /// Interrupt a command that floods the terminal
    Flood,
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

/// The nth key when typing text
fn letter(n: u32) -> &'static [u8] {
    let index = (n % 26) as usize;
    &b"abcdefghijklmnopqrstuvwxyz"[index..=index]
}

/// How many letters were typed, or None if anything else is there too.
fn only_letters(text: &str) -> Option<u32> {
    let typed = text.trim();
    typed
        .bytes()
        .zip(0..)
        .all(|(byte, n)| [byte] == letter(n))
        .then_some(typed.len() as u32)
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
            Self::Insert => Box::new(nvim::Insert::new(keys)?),
            Self::Normal => Box::new(nvim::Normal::new(keys)?),
            Self::Chat => Box::new(chat::Chat::new(keys)?),
            Self::Flood => Box::new(flood::Flood),
        })
    }
}
