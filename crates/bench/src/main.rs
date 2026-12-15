mod link;
mod measure;
mod workload;
use anyhow::{Context, Result, ensure};
use clap::{Args, Parser, ValueEnum};
use portable_pty::CommandBuilder;
use std::{
    env,
    path::{Path, PathBuf},
};

#[derive(ValueEnum, Clone, Copy, Debug)]
enum Target {
    Direct,
    Native,
    Screen,
    Mosh,
    Ssh,
}

#[derive(Args)]
struct Plan {
    /// Serialized input round trips, or fixed-rate actions with --app
    #[arg(long,default_value_t=40,value_parser=clap::value_parser!(u32).range(1..=99999))]
    samples: u32,
    /// Idle time before each unloaded key; excluded from measured latency
    #[arg(long, default_value_t = 0)]
    gap_ms: u32,
    /// Frames per animation scenario
    #[arg(long,default_value_t=180,value_parser=clap::value_parser!(u32).range(2..=99999))]
    frames: u32,
    /// Change RGB foreground and background on every ASCII cell in dense and loaded tests
    #[arg(long)]
    per_cell: bool,
    /// Switch from full redraws to marker-only updates halfway through the dense clip
    #[arg(long)]
    burst: bool,
    /// Workload rate and RTTY screen cap
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u32).range(1..=120))]
    fps: u32,
}

#[derive(Parser)]
#[command(about = "Compare remote terminal clients in a 100x30 PTY")]
struct Cli {
    #[arg(long, hide = true)]
    worker: bool,
    /// Local application: --samples actions at --fps actions/second
    #[arg(long, value_enum, conflicts_with_all = ["host", "startup", "per_cell", "burst", "frames", "gap_ms", "worker"])]
    app: Option<measure::App>,
    /// Remote destination (requires rtty-bench in PATH except for --startup)
    #[arg(long)]
    host: Option<String>,
    /// Local defaults: direct,native,screen. Remote defaults: native,screen,ssh,mosh
    #[arg(long, value_delimiter = ',', value_enum)]
    targets: Vec<Target>,
    /// Measure launch to first remote output only, over N independent sessions
    #[arg(long, value_name="N", value_parser=clap::value_parser!(u32).range(2..=1000))]
    startup: Option<u32>,
    /// Repeat the comparison, rotating which target goes first
    #[arg(long, default_value_t=1, value_parser=clap::value_parser!(u32).range(1..=100))]
    rounds: u32,
    #[command(flatten)]
    link: link::Link,
    #[command(flatten)]
    plan: Plan,
}

// Keep the PTY alive until the observer confirms the marker. A fixed shell
// probe avoids requiring a separate benchmark binary on the remote PATH.
const PROBE: &str = r#"printf "\033[HK0000000000K"; read -r reply"#;

fn command(
    target: Target,
    args: &Cli,
    relay: Option<std::net::SocketAddr>,
    worker: &Path,
) -> Result<CommandBuilder> {
    let host = args.host.as_deref();
    let mut cmd = match target {
        Target::Direct => {
            ensure!(host.is_none(), "direct is local only");
            CommandBuilder::new(worker)
        }
        Target::Native | Target::Screen => {
            let mut cmd = CommandBuilder::new(env::current_exe()?.with_file_name("rtty"));
            if let Some(addr) = relay {
                cmd.args([
                    "--port",
                    &addr.port().to_string(),
                    "--address",
                    &addr.ip().to_string(),
                ]);
            }
            if matches!(target, Target::Screen) {
                cmd.args(["--mode", "screen", "--fps", &args.plan.fps.to_string()]);
            }
            cmd.args([host.unwrap_or("--local"), "--"]);
            cmd.arg(worker);
            cmd
        }
        Target::Mosh => {
            let mut cmd = CommandBuilder::new("mosh");
            if host.is_none() {
                cmd.arg("--local");
            }
            cmd.args([
                "--predict=never",
                "--no-ssh-pty",
                "--",
                host.unwrap_or("127.0.0.1"),
            ]);
            cmd.arg(worker);
            cmd
        }
        Target::Ssh => {
            let mut cmd = CommandBuilder::new("ssh");
            cmd.args([
                "-tt",
                "-oBatchMode=yes",
                "--",
                host.context("ssh requires --host")?,
            ]);
            cmd.arg(worker);
            cmd
        }
    };
    cmd.env("TERM", "xterm-256color");
    Ok(cmd)
}

fn synthetic(mut cmd: CommandBuilder, plan: &Plan) -> Result<String> {
    if plan.per_cell {
        cmd.arg("--per-cell");
    }
    if plan.burst {
        cmd.arg("--burst");
    }
    cmd.args([
        "--worker",
        "--samples",
        &plan.samples.to_string(),
        "--frames",
        &plan.frames.to_string(),
        "--fps",
        &plan.fps.to_string(),
    ]);
    let s = measure::run(cmd, plan)?;
    let mut dense = motion(
        if plan.burst { "burst " } else { "dense " },
        &s.dense,
        plan.frames,
    );
    if plan.burst {
        dense.push_str(&s.dense.recovery_ms.map_or_else(
            || ", not caught up".into(),
            |ms| format!(", caught up after {ms:.2} ms"),
        ));
    }
    Ok(format!(
        "{}, {:.1} PTY KiB\n         {}\n         {}\n         {dense}",
        latency("key   ", &s.key),
        s.kib,
        latency("loaded", &s.loaded),
        motion("sparse", &s.sparse, plan.frames),
    ))
}

fn motion(label: &str, motion: &measure::Motion, frames: u32) -> String {
    let value = |n: Option<f64>| n.map_or_else(|| "n/a".to_owned(), |n| format!("{n:.2}"));
    format!(
        "{label} {:.2} fps, {}/{} seen, {} short gaps, {} stalls, gap p95/max {}/{} ms, late p95/finish {:.2}/{:.2} ms",
        motion.fps,
        motion.seen,
        frames,
        motion.catch_up,
        motion.stalls,
        value(motion.gap_p95),
        value(motion.gap_max),
        motion.late_p95,
        motion.finish_ms
    )
}

fn latency(label: &str, keys: &measure::Latency) -> String {
    format!(
        "{label} p50/p95/p99/max {:.2}/{:.2}/{:.2}/{:.2} ms, {} >100 ms",
        keys.p50, keys.p95, keys.p99, keys.max, keys.over_100ms
    )
}

#[derive(Clone, Copy)]
enum Workload {
    Startup(u32),
    App(measure::App),
    Synthetic,
}

impl Workload {
    fn run(self, target: Target, args: &Cli) -> Result<String> {
        args.link.run(|relay| {
            let launch = |worker: &std::path::Path| command(target, args, relay, worker);
            match self {
                Self::Startup(n) => {
                    let (first, p50, p95) = measure::startup(n, || {
                        let mut cmd = launch("sh".as_ref())?;
                        // SSH joins arguments into a single shell command.
                        if matches!(target, Target::Ssh) {
                            cmd.arg(format!("-c '{PROBE}'"));
                        } else {
                            cmd.args(["-c", PROBE]);
                        }
                        Ok(cmd)
                    })?;
                    Ok(format!(
                        "first {first:.2} ms, repeat p50/p95 {p50:.2}/{p95:.2} ms"
                    ))
                }
                Self::App(app) => app.run(launch(app.program().as_ref())?, &args.plan),
                Self::Synthetic => {
                    let worker = if args.host.is_some() {
                        PathBuf::from("rtty-bench")
                    } else {
                        env::current_exe()?
                    };
                    synthetic(launch(&worker)?, &args.plan)
                }
            }
        })
    }
}

fn main() -> Result<()> {
    let mut args = Cli::parse();
    if args.worker {
        return workload::run(&args.plan);
    }
    let p = &args.plan;
    let workload = match (args.startup, args.app) {
        (Some(n), _) => {
            println!("Startup: {n} launches per target per round");
            Workload::Startup(n)
        }
        (_, Some(app)) => {
            ensure!(
                args.targets
                    .iter()
                    .all(|t| matches!(t, Target::Native | Target::Direct)),
                "--app requires local native or direct targets"
            );
            println!("{app:?}: {} actions at {} Hz", p.samples, p.fps);
            Workload::App(app)
        }
        _ => {
            println!(
                "{} keys ({} ms unloaded gap), {} frames at {} Hz, RGB per {}{}",
                p.samples,
                p.gap_ms,
                p.frames,
                p.fps,
                if p.per_cell { "cell" } else { "row" },
                if p.burst { ", half-clip burst" } else { "" }
            );
            Workload::Synthetic
        }
    };
    if args.targets.is_empty() {
        args.targets = if matches!(workload, Workload::App(_)) {
            vec![Target::Native]
        } else if args.host.is_some() {
            vec![Target::Native, Target::Screen, Target::Ssh, Target::Mosh]
        } else if args.link.rtt_ms.is_some() {
            vec![Target::Native, Target::Screen]
        } else {
            vec![Target::Direct, Target::Native, Target::Screen]
        };
    }
    ensure!(
        args.link.rtt_ms.is_none()
            || args
                .targets
                .iter()
                .all(|t| matches!(t, Target::Native | Target::Screen)),
        "link emulation requires local native or screen mode"
    );
    let mut failed = false;
    for round in 1..=args.rounds {
        println!("Round {round}/{}", args.rounds);
        for &target in &args.targets {
            match workload.run(target, &args) {
                Ok(row) => println!("{:<8} {row}", format!("{target:?}")),
                Err(e) => {
                    eprintln!("{target:?}: {e:#}");
                    failed = true;
                }
            }
        }
        args.targets.rotate_left(1);
    }
    ensure!(!failed, "one or more scenarios failed");
    Ok(())
}
