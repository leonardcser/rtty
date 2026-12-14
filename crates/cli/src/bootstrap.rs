use crate::Args;
use anyhow::{Context, Result, ensure};
use rtty_protocol::Options;
use rtty_transport::{Client, Listener, read_ticket};
use std::{
    env,
    io::{self, IsTerminal},
    net::{IpAddr, Ipv4Addr},
    process::Stdio,
    time::Duration,
};
use tokio::{
    process::{Child, Command},
    time::timeout,
};

// The SSH command returns as soon as it forwards the ticket. The session
// process must not retain SSH's descriptors or be tied to its process group.
pub async fn launch(port: u16) -> Result<()> {
    ensure!(
        !io::stdout().is_terminal(),
        "refusing to print a private ticket to a terminal"
    );
    let mut session = Command::new(env::current_exe()?)
        .args(["--session", "--port", &port.to_string()])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = session.stdout.take().context("session pipe missing")?;
    let ticket = read_ticket(&mut pipe)
        .await
        .context("session did not start; check the UDP port")?;
    rtty_transport::write_ticket(&ticket, io::stdout().lock())
}

pub async fn serve(local: bool, port: u16) -> Result<()> {
    ensure!(
        !io::stdout().is_terminal(),
        "refusing to print a private ticket to a terminal"
    );
    let ip = if local {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        env::var("SSH_CONNECTION")?
            .split_whitespace()
            .nth(2)
            .context("no SSH server address")?
            .parse()?
    };
    let listener = Listener::bind((ip, port).into())?;
    listener.bootstrap(io::stdout().lock())?;
    let (server, options) = listener.accept().await?;
    rtty_server::serve(server, options).await
}

fn ssh(host: &str, require_pq: bool, interactive: bool) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.arg("-oStrictHostKeyChecking=yes");
    // A multiplexed connection cannot renegotiate its key exchange.
    if require_pq {
        cmd.args([
            "-oControlPath=none",
            "-oControlMaster=no",
            "-oKexAlgorithms=mlkem768x25519-sha256",
        ]);
    }
    cmd.args([if interactive { "-tt" } else { "-T" }, "--", host]);
    if !interactive {
        cmd.arg("rtty");
    }
    cmd
}

fn fallback(args: &Args, err: &anyhow::Error) -> Option<Command> {
    let host = args.host.as_deref()?;
    if args.quic_only
        || !matches!(args.mode, crate::Display::Native)
        || !args.command.is_empty()
        || !err.is::<rtty_transport::QuicTimeout>()
    {
        return None;
    }
    Some(ssh(host, args.require_pq, true))
}

#[derive(Debug)]
pub struct SshUnavailable;
impl std::fmt::Display for SshUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSH bootstrap unavailable")
    }
}

pub async fn connect(args: &Args, options: Options) -> Result<(Client, Option<Child>)> {
    let start = std::time::Instant::now();
    let mut cmd = if let Some(host) = &args.host {
        ssh(host, args.require_pq, false)
    } else {
        let mut cmd = Command::new(env::current_exe()?);
        cmd.arg("--local");
        cmd
    };
    let mut child = cmd
        .arg("--serve")
        .arg("--port")
        .arg(args.port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut pipe = child.stdout.take().context("missing bootstrap pipe")?;
    Client::prepare_crypto()?;
    let mut ticket = match timeout(Duration::from_secs(90), read_ticket(&mut pipe)).await? {
        Ok(ticket) => ticket,
        Err(err) => {
            if args.transport_status
                && args.host.is_some()
                && matches!(timeout(Duration::from_secs(2), child.wait()).await, Ok(Ok(status)) if status.code() == Some(255))
            {
                return Err(err.context(SshUnavailable));
            }
            return Err(err)
                .context("bootstrap failed: check SSH login, host key and remote rtty in PATH");
        }
    };
    if let Some(ip) = args.address {
        ticket.address.set_ip(ip);
    }
    let bootstrap_time = start.elapsed();
    let local_server = if args.host.is_some() {
        // The complete ticket arrives over authenticated SSH. QUIC verifies
        // the server independently of when SSH finishes closing its channel.
        tokio::spawn(async move {
            let _ = timeout(Duration::from_secs(5), child.wait()).await;
        });
        None
    } else {
        Some(child)
    };
    let address = ticket.address;
    let connected = Client::connect_with_idle(
        ticket,
        options,
        args.require_pq,
        Duration::from_secs(args.idle_timeout),
    )
    .await;
    let client = match connected {
        Ok(client) => client,
        Err(err) => {
            if let Some(cmd) = fallback(args, &err) {
                use std::os::unix::process::CommandExt;
                eprintln!(
                    "rtty: no QUIC response from {address}; opening regular SSH without roaming"
                );
                return Err(cmd.into_std().exec().into());
            }
            return Err(err).with_context(|| format!("connecting to {address} over UDP"));
        }
    };
    if args.stats {
        let total = start.elapsed();
        eprintln!(
            "rtty: bootstrap {:.1} ms, QUIC {:.1} ms, connected {:.1} ms",
            bootstrap_time.as_secs_f64() * 1000.,
            (total - bootstrap_time).as_secs_f64() * 1000.,
            total.as_secs_f64() * 1000.
        );
    }
    Ok((client, local_server))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn only_initial_timeouts_for_interactive_native_shells_fall_back() {
        let timeout = anyhow::Error::new(rtty_transport::QuicTimeout);
        let shell = Args::try_parse_from(["rtty", "host"]).unwrap();
        let ssh = fallback(&shell, &timeout).unwrap();
        let args: Vec<_> = ssh
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert!(args.ends_with(&["-tt", "--", "host"]));
        assert!(!args.iter().any(|s| s.starts_with("-oKexAlgorithms")));
        assert!(fallback(&shell, &anyhow::anyhow!("bad certificate")).is_none());
        for argv in [
            vec!["rtty", "--local"],
            vec!["rtty", "--mode", "screen", "host"],
            vec!["rtty", "host", "--", "top"],
            vec!["rtty", "--quic-only", "host"],
        ] {
            assert!(fallback(&Args::try_parse_from(argv).unwrap(), &timeout).is_none());
        }
    }
    #[test]
    fn standard_bootstrap_honors_openssh_connection_sharing() {
        let cmd = ssh("dev@server", false, false);
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert!(args.contains(&"-oStrictHostKeyChecking=yes"));
        assert!(args.iter().all(|arg| !arg.starts_with("-oControl")));
        assert!(args.ends_with(&["-T", "--", "dev@server", "rtty"]));
    }
    #[test]
    fn strict_ssh_requires_hybrid_and_pinned_host() {
        let cmd = ssh("dev@server", true, false);
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert!(args.contains(&"-oKexAlgorithms=mlkem768x25519-sha256"));
        assert!(args.contains(&"-oControlPath=none"));
        assert!(args.contains(&"-oStrictHostKeyChecking=yes"));
        assert!(args.ends_with(&["--", "dev@server", "rtty"]));
    }
}
