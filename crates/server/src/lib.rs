//! A single authenticated interactive session, with a shell on a real PTY.
mod pty;
mod screen;
use anyhow::{Result, bail, ensure};
use portable_pty::CommandBuilder;
use pty::Pty;
use rtty_protocol::{Event, MAX_INPUT, Mode, Options};
use rtty_transport::Server;

pub async fn serve(server: Server, options: Options) -> Result<()> {
    options.validate()?;
    let cmd = if let Some((exe, args)) = options.command.split_first() {
        let mut cmd = CommandBuilder::new(exe);
        cmd.args(args);
        cmd
    } else {
        CommandBuilder::new_default_prog()
    };
    let (pty, output) = Pty::open(&options, cmd)?;
    match options.mode {
        Mode::Native { .. } => native(server, pty, output).await,
        Mode::Screen { fps } => screen::run(server, pty, output, options.size, fps).await,
    }
}

async fn input(pty: &Pty, bytes: Vec<u8>) -> Result<()> {
    ensure!(bytes.len() <= MAX_INPUT, "input chunk too large");
    pty.write(bytes).await
}

async fn native(mut server: Server, mut pty: Pty, mut output: pty::Output) -> Result<()> {
    // Keep both pumps alive across writes. A full QUIC send window must not
    // block Ctrl-C, and a blocked paste must not stop us draining the PTY.
    let read = async {
        loop {
            match server.events.recv().await? {
                Event::Input(bytes) => input(&pty, bytes).await?,
                Event::Resize(size) => pty.resize(size)?,
                Event::Disconnect => return Ok(()),
                _ => bail!("invalid event for native terminal"),
            }
        }
    };
    let write = async {
        while let Some(bytes) = output.recv_joined().await {
            server.output.write(bytes?).await?;
        }
        anyhow::Ok(())
    };
    tokio::select! {
        result = read => return result,
        result = write => result?,
    }
    server.output.finish(pty.exit_code()?).await
}

#[cfg(test)]
mod tests;
