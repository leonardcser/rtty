mod bootstrap;
mod terminal;
use anyhow::{Result, ensure};
use clap::{Parser, ValueEnum};
use rtty_protocol::{Mode, Options};
use std::{
    env,
    io::{self, IsTerminal},
    net::IpAddr,
    process::ExitCode,
    time::Duration,
};

#[derive(Clone, Copy, ValueEnum)]
enum Display {
    Native,
    Screen,
}

#[derive(Parser)]
#[command(
    version,
    about = "Remote TTY over QUIC. Exit normally or press Ctrl-] to disconnect from RTTY."
)]
struct Args {
    /// SSH destination, e.g. dev@server
    #[arg(required_unless_present_any=["local","serve","session"],conflicts_with="local")]
    host: Option<String>,
    /// Run both endpoints on loopback (no SSH required)
    #[arg(long)]
    local: bool,
    /// Require hybrid ML-KEM key exchange on SSH and QUIC
    #[arg(long)]
    require_pq: bool,
    /// Fail instead of opening an SSH shell if the QUIC handshake times out
    #[arg(long)]
    quic_only: bool,
    /// Maximum seconds without a peer response, including suspend
    #[arg(long, default_value_t = 900, value_parser = clap::value_parser!(u64).range(5..=900))]
    idle_timeout: u64,
    /// Reserve exit 255 for timeouts and 254 for failed SSH bootstrap
    #[arg(long)]
    transport_status: bool,
    /// Native passes through all bytes; screen is experimental text-grid sync
    #[arg(long, value_enum, default_value = "native")]
    mode: Display,
    /// Predict typed characters on slow links (experimental, native only).
    /// May display sensitive input. Leave off when entering secrets.
    #[arg(long)]
    predict: bool,
    /// Animation rate in screen mode (key responses may update sooner)
    #[arg(long,default_value_t=60,value_parser=clap::value_parser!(u16).range(1..=120))]
    fps: u16,
    /// Server UDP port (0 picks a free port in 60000-61000)
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Override advertised UDP address (loopback only with --local)
    #[arg(long)]
    address: Option<IpAddr>,
    /// Print startup timings and session counters
    #[arg(long)]
    stats: bool,
    #[arg(long, hide = true, conflicts_with = "host")]
    serve: bool,
    #[arg(long, hide=true, conflicts_with_all=["serve","host","local"])]
    session: bool,
    /// Run this program instead of the login shell
    #[arg(last = true, value_name = "COMMAND")]
    command: Vec<String>,
}

#[tokio::main(worker_threads = 2)]
async fn main() -> Result<ExitCode> {
    let args = Args::parse();
    if args.serve && !args.local {
        bootstrap::launch(args.port).await?;
        return Ok(ExitCode::SUCCESS);
    }
    if args.session || args.serve {
        bootstrap::serve(args.local, args.port).await?;
        return Ok(ExitCode::SUCCESS);
    }
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "rtty requires an interactive terminal"
    );
    ensure!(
        !args.local || args.address.is_none_or(|ip| ip.is_loopback()),
        "--local requires a loopback address"
    );
    ensure!(
        !args.predict || matches!(args.mode, Display::Native),
        "--predict requires native mode"
    );
    let mode = match args.mode {
        Display::Screen => Mode::Screen { fps: args.fps },
        Display::Native => Mode::Native {
            term: env::var("TERM").unwrap_or_else(|_| "xterm-256color".into()),
            colorterm: env::var("COLORTERM").unwrap_or_default(),
        },
    };
    let options = Options {
        size: terminal::size()?,
        mode,
        command: args.command.clone(),
    };
    options.validate()?;
    let result = run(&args, options).await;
    if args.transport_status {
        match &result {
            Err(err) if err.is::<bootstrap::SshUnavailable>() => {
                eprintln!("rtty: {err:#}");
                return Ok(ExitCode::from(254));
            }
            Err(err)
                if err.is::<rtty_transport::SessionExpired>()
                    || err.is::<rtty_transport::QuicTimeout>()
                    || err.is::<tokio::time::error::Elapsed>() =>
            {
                eprintln!("rtty: {err:#}");
                return Ok(ExitCode::from(255));
            }
            Ok(254 | 255) => return Ok(ExitCode::FAILURE),
            _ => {}
        }
    }
    Ok(ExitCode::from(result?.try_into().unwrap_or(1)))
}

async fn run(args: &Args, options: Options) -> Result<u32> {
    let (client, local_server) = bootstrap::connect(args, options).await?;
    let result = terminal::interact(client, args).await;
    if let Some(mut child) = local_server {
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cli_requires_one_destination_and_valid_frame_budget() {
        for args in [
            vec!["rtty"],
            vec!["rtty", "--local", "remote"],
            vec!["rtty", "--local", "--fps", "121"],
        ] {
            assert!(Args::try_parse_from(args).is_err());
        }
        assert!(
            Args::try_parse_from(["rtty", "--local", "--mode", "screen", "--fps", "120"]).is_ok()
        );
        assert!(Args::try_parse_from(["rtty", "--serve", "--port", "60001"]).is_ok());
    }
}
