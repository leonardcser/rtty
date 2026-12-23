//! Interrupt a command that prints as fast as it can, then watch for the prompt.
use super::Run;
use anyhow::{Context, Result};
use std::{os::unix::process::CommandExt, process::Command};

pub struct Flood;

// Each Ctrl-C stops the flood for a moment. The first one finds it paused.
const SCRIPT: &str = r#"
prompt() { printf '\n[%d]$ ' "$n"; }
n=0
trap 'exit 0' QUIT
trap 'n=$((n + 1)); prompt; sleep .4' INT
prompt; sleep 60
while :; do seq 1000000 9000000; done
"#;

impl Run for Flood {
    fn serve(&self) -> Result<()> {
        // Ctrl-C reaches every process in the terminal, so leave only the script.
        let error = Command::new("bash").args(["-c", SCRIPT]).exec();
        Err(error).context("starting bash")
    }
    fn key(&self, _: u32) -> &[u8] {
        b"\x03"
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let text = screen.contents();
        let prompt = text.trim_end().lines().last()?;
        prompt.strip_prefix('[')?.strip_suffix("]$")?.parse().ok()
    }
    fn quit(&self) -> &'static [u8] {
        b"\x1c"
    }
}

#[test]
fn only_a_prompt_after_the_flood_counts() {
    let mut screen = vt100::Parser::default();
    screen.process(b"1000000\r\n1000001\r\n\r\n[3]$ ");
    assert_eq!(Flood.visible(screen.screen()), Some(3));
    screen.process(b"1000000\r\n");
    assert_eq!(Flood.visible(screen.screen()), None);
}
