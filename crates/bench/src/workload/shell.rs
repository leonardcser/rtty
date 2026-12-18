//! Typing at a shell prompt. Echo predicted by the client counts as visible.
use super::Run;
use anyhow::{Result, ensure};
use std::process::Command;

pub struct Typing;

impl Typing {
    pub fn new(keys: u32) -> Result<Self> {
        ensure!(keys <= 90, "type at most 90 keys, to stay on one line");
        Ok(Self)
    }
}

impl Run for Typing {
    fn serve(&self) -> Result<()> {
        // Keep the top row free: clients may draw a status line there.
        let status = Command::new("bash")
            .args(["--norc", "--noprofile"])
            .env("PS1", r"\n\n$ ")
            .env("HISTFILE", "")
            .status()?;
        ensure!(status.success(), "bash exited with {status}");
        Ok(())
    }

    fn key(&self, n: u32) -> &[u8] {
        let index = (n % 26) as usize;
        &b"abcdefghijklmnopqrstuvwxyz"[index..=index]
    }

    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let text = screen.contents();
        let line = text.lines().find_map(|line| line.strip_prefix('$'))?;
        let typed = line.trim_start().bytes().zip(0..);
        Some(typed.take_while(|&(key, n)| [key] == self.key(n)).count() as u32)
    }

    fn quit(&self) -> &'static [u8] {
        b"\x15exit 0\r"
    }
}

#[test]
fn counts_only_correct_echo_at_the_prompt() {
    let mut view = vt100::Parser::default();
    assert_eq!(Typing.visible(view.screen()), None);
    view.process(b"status\r\n\r\n$ ");
    assert_eq!(Typing.visible(view.screen()), Some(0));
    view.process(b"abcx");
    assert_eq!(Typing.visible(view.screen()), Some(3));
}
