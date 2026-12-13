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
    let pty = Pty::open(&options, cmd)?;
    match options.mode {
        Mode::Native { .. } => native(server, pty).await,
        Mode::Screen { fps } => screen::run(server, pty, options.size, fps).await,
    }
}

async fn input(pty: &Pty, bytes: Vec<u8>) -> Result<()> {
    ensure!(bytes.len() <= MAX_INPUT, "input chunk too large");
    pty.write(bytes).await
}

async fn native(mut server: Server, mut pty: Pty) -> Result<()> {
    loop {
        tokio::select! {
            event=server.event()=>match event? {
                Event::Input(bytes)=> input(&pty,bytes).await?,
                Event::Resize(size)=>pty.resize(size)?,
                Event::Disconnect=>return Ok(()),
                _=>bail!("invalid event for native terminal"),
            },
            output=pty.output.recv()=>match output {
                Some(bytes)=>server.output(bytes?).await?,
                None=>return server.finish(pty.exit_code()?).await,
            }
        }
    }
}

#[cfg(test)]
mod tests;
