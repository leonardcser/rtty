use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rtty_protocol::{Mode, Options, Size};
use std::{
    io::{Read, Write},
    thread,
};
use tokio::sync::mpsc;

fn geometry(size: Size) -> PtySize {
    PtySize {
        rows: size.rows.get(),
        cols: size.cols.get(),
        pixel_width: size.pixel_width,
        pixel_height: size.pixel_height,
    }
}

#[cfg(unix)]
fn input_writer(master: &dyn MasterPty) -> Result<std::fs::File> {
    // portable-pty's writer sends LF and VEOF on drop. A raw client
    // like tmux can forward both as keystrokes before SIGHUP arrives.
    let fd = master.as_raw_fd().context("missing PTY master fd")?;
    // SAFETY: the master owns the descriptor throughout the duplication.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    Ok(std::fs::File::from(fd.try_clone_to_owned()?))
}

pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    input: mpsc::Sender<Vec<u8>>,
    // Release the master and close both I/O queues before reaping the child.
    // On macOS a slave with pending output can block in close until then.
    child: Shell,
}

struct Shell(Box<dyn Child + Send + Sync>);

pub type Output = mpsc::Receiver<std::io::Result<Vec<u8>>>;

impl Pty {
    pub fn open(options: &Options, mut cmd: CommandBuilder) -> Result<(Self, Output)> {
        let pair = native_pty_system().openpty(geometry(options.size))?;
        let (term, color) = match &options.mode {
            Mode::Native { term, colorterm } => (term.as_str(), colorterm.as_str()),
            Mode::Screen { .. } => ("xterm-256color", "truecolor"),
        };
        cmd.env("TERM", term);
        cmd.env_remove("COLORTERM");
        if !color.is_empty() {
            cmd.env("COLORTERM", color);
        }
        let mut reader = pair.master.try_clone_reader()?;
        #[cfg(unix)]
        let mut writer = input_writer(&*pair.master)?;
        #[cfg(not(unix))]
        let mut writer = pair.master.take_writer()?;
        let child = pair
            .slave
            .spawn_command(cmd)
            .context("starting PTY shell")?;
        drop(pair.slave);
        // Blocking file descriptors stay off the async runtime. Both directions
        // have bounded queues, so long pastes and slow links exert backpressure.
        let (out, output) = mpsc::channel(8);
        thread::spawn(move || {
            let mut buf = [0; rtty_protocol::MAX_BLOCK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if out.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        let _ = out.blocking_send(Err(e));
                        break;
                    }
                }
            }
        });
        let (input, mut rx) = mpsc::channel::<Vec<u8>>(16);
        thread::spawn(move || {
            while let Some(data) = rx.blocking_recv() {
                if writer.write_all(&data).is_err() {
                    break;
                }
            }
        });
        Ok((
            Self {
                master: pair.master,
                input,
                child: Shell(child),
            },
            output,
        ))
    }
    pub async fn write(&self, data: Vec<u8>) -> Result<()> {
        self.input
            .send(data)
            .await
            .map_err(|_| anyhow::anyhow!("PTY closed"))
    }
    pub fn resize(&self, size: Size) -> Result<()> {
        size.validate()?;
        self.master.resize(geometry(size))
    }
    pub fn exit_code(&mut self) -> Result<u32> {
        Ok(self.child.0.wait()?.exit_code())
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn closing_input_keeps_a_raw_terminal_quiet() -> Result<()> {
        let pair = native_pty_system().openpty(PtySize::default())?;
        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = input_writer(&*pair.master)?;
        let mut marker = writer.try_clone()?;
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "stty raw -echo && printf R && exec cat"]);
        let _child = Shell(pair.slave.spawn_command(cmd)?);
        drop(pair.slave);
        let mut ready = [0];
        reader.read_exact(&mut ready)?;
        assert_eq!(&ready, b"R");

        // Any bytes injected on close must arrive before the marker.
        writer.write_all(b"A")?;
        drop(writer);
        marker.write_all(b"B")?;
        let mut received = [0; 2];
        reader.read_exact(&mut received)?;
        assert_eq!(&received, b"AB");
        Ok(())
    }
}
