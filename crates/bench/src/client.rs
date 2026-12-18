//! Each client is the command its user would type, with default settings.
use crate::workload::Workload;
use anyhow::{Context, Result, ensure};
use clap::ValueEnum;
use portable_pty::CommandBuilder;
use std::env;

#[derive(Clone, Copy, ValueEnum)]
pub enum Client {
    /// No client: the workload runs in the local terminal
    Direct,
    Ssh,
    Mosh,
    Rtty,
    /// RTTY with --predict
    RttyPredict,
    /// RTTY in screen mode
    RttyScreen,
}

impl Client {
    /// Open the far end of a workload through this client.
    pub fn command(
        self,
        host: Option<&str>,
        workload: Workload,
        keys: u32,
    ) -> Result<CommandBuilder> {
        let here = env::current_exe()?;
        let worker = match host {
            Some(_) => "rtty-bench".into(),
            None => here.clone(),
        };
        let mut cmd = match self {
            Self::Direct => {
                ensure!(host.is_none(), "direct is local only");
                CommandBuilder::new(&worker)
            }
            Self::Ssh => {
                let mut cmd = CommandBuilder::new("ssh");
                cmd.args(["-t", "--", host.context("ssh requires --host")?]);
                cmd.arg(&worker);
                cmd
            }
            Self::Mosh => {
                let mut cmd = CommandBuilder::new("mosh");
                if host.is_none() {
                    cmd.arg("--local");
                }
                cmd.args(["--", host.unwrap_or("127.0.0.1")]);
                cmd.arg(&worker);
                cmd
            }
            Self::Rtty | Self::RttyPredict | Self::RttyScreen => {
                let mut cmd = CommandBuilder::new(here.with_file_name("rtty"));
                match self {
                    Self::RttyPredict => cmd.arg("--predict"),
                    Self::RttyScreen => cmd.args(["--mode", "screen"]),
                    _ => {}
                }
                cmd.args([host.unwrap_or("--local"), "--"]);
                cmd.arg(&worker);
                cmd
            }
        };
        let name = workload
            .to_possible_value()
            .context("missing workload name")?;
        cmd.args(["--serve", "--workload", name.get_name()]);
        cmd.args(["--keys", &keys.to_string()]);
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        Ok(cmd)
    }
}
