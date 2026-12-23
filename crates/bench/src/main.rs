//! Time how long each key takes to become visible, for any workload through any client.
mod client;
mod measure;
mod workload;
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use client::Client;
use std::{fs::File, io::Write, path::PathBuf, time::Duration};
use workload::Workload;

#[derive(Parser)]
#[command(about = "Compare remote terminal clients in a 100x30 terminal")]
struct Args {
    /// What to do in the terminal
    #[arg(long, value_enum, default_value = "type")]
    workload: Workload,
    /// Clients to compare, in order
    #[arg(long, value_enum, value_delimiter = ',', default_value = "direct,rtty")]
    clients: Vec<Client>,
    /// SSH destination with rtty-bench in its PATH (default: this machine)
    #[arg(long)]
    host: Option<String>,
    #[arg(long, default_value_t = 80, value_parser = clap::value_parser!(u32).range(1..=10000))]
    keys: u32,
    /// Keys per second, sent without waiting for replies
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u32).range(1..=120))]
    rate: u32,
    /// Extra seconds after the first key, for example to sit out an outage
    #[arg(long, default_value_t = 0)]
    pause: u64,
    /// CSV: client,key,ms. Key 0 is launch to ready, or "failed" for a failed run.
    #[arg(long, value_name = "CSV")]
    log: Option<PathBuf>,
    /// Run the far end of the workload
    #[arg(long, hide = true)]
    serve: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let workload = args.workload.build(args.keys)?;
    if args.serve {
        return workload.serve();
    }
    ensure!(
        args.clients.len() == 1 || std::env::var_os("RTTY_BENCH_START").is_none(),
        "scheduled network changes require a single client"
    );
    let mut log = args.log.as_ref().map(File::create).transpose()?;
    let mut failed = false;
    for client in &args.clients {
        let result = client
            .command(args.host.as_deref(), args.workload, args.keys)
            .and_then(|cmd| {
                let pause = Duration::from_secs(args.pause);
                measure::run(cmd, &*workload, args.keys, args.rate, pause)
            });
        let value = client.to_possible_value().context("missing client name")?;
        let name = value.get_name();
        match result {
            Ok(run) => {
                println!("{name:<12} {run}");
                if let Some(log) = &mut log {
                    let times = std::iter::once(run.ready).chain(run.times);
                    for (key, ms) in times.enumerate() {
                        writeln!(log, "{name},{key},{ms:.3}")?;
                    }
                }
            }
            Err(e) => {
                println!("{name:<12} failed: {e:#}");
                failed = true;
                if let Some(log) = &mut log {
                    writeln!(log, "{name},0,failed")?;
                }
            }
        }
    }
    ensure!(!failed, "one or more clients failed");
    Ok(())
}
