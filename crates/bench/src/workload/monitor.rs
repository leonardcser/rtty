//! A live htop with a stable list of processes owned by the fixture.
use super::Run;
use anyhow::{Result, ensure};
use std::{
    os::unix::process::CommandExt,
    process::{Child, Command},
};

pub struct Monitor(u32);
impl Monitor {
    pub fn new(keys: u32) -> Result<Self> {
        ensure!(keys <= 96, "htop supports at most 96 keys");
        Ok(Self(keys))
    }
}

#[derive(Default)]
struct Tasks(Vec<Child>);
impl Drop for Tasks {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Run for Monitor {
    fn serve(&self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut tasks = Tasks::default();
        for i in 0..=self.0 {
            tasks.0.push(
                Command::new("sleep")
                    .arg0(format!("task{i:04}"))
                    .arg("300")
                    .spawn()?,
            );
        }
        let pids = tasks
            .0
            .iter()
            .map(|child| child.id().to_string())
            .collect::<Vec<_>>()
            .join(",");
        let status = Command::new("htop")
            .env("XDG_CONFIG_HOME", dir.path())
            .args(["-s", "PID", "-d", "3", "-p", &pids])
            .status()?;
        ensure!(status.success(), "htop exited with {status}");
        Ok(())
    }
    fn key(&self, _: u32) -> &[u8] {
        b"\x1bOB"
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut selected = screen
            .rows(0, super::super::measure::COLS)
            .enumerate()
            .filter_map(|(row, text)| {
                let n = text.split_once("task")?.1.get(..4)?.parse().ok()?;
                let cell = screen.cell(row as u16, 2)?;
                (cell.bgcolor() != vt100::Color::Default || cell.inverse()).then_some(n)
            });
        let n = selected.next()?;
        selected.next().is_none().then_some(n)
    }
    fn quit(&self) -> &'static [u8] {
        b"q"
    }
}
