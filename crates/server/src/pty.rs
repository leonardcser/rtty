use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rtty_protocol::{MAX_BLOCK, Mode, Options, Size};
use std::{
    io::{self, Read, Write},
    thread,
    time::Duration,
};
use tokio::{sync::mpsc, time::timeout};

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

/// What programs write, until the last one closes the terminal.
pub struct Output {
    reads: mpsc::Receiver<io::Result<Vec<u8>>>,
    /// Followed output that had to be returned first
    error: Option<io::Error>,
}

impl Output {
    fn new(reads: mpsc::Receiver<io::Result<Vec<u8>>>) -> Self {
        Self { reads, error: None }
    }

    /// The next read. Safe to cancel.
    pub async fn recv(&mut self) -> Option<io::Result<Vec<u8>>> {
        match self.error.take() {
            Some(error) => Some(Err(error)),
            None => self.reads.recv().await,
        }
    }

    /// The next reads, joined if a program wrote them at once. Linux splits large
    /// writes, which would arrive as a half-drawn screen if the network delays
    /// the rest. Cancelling this can lose output.
    pub async fn recv_joined(&mut self) -> Option<io::Result<Vec<u8>>> {
        const FULL_READ: usize = 4095;
        let mut bytes = match self.recv().await? {
            Ok(bytes) => bytes,
            error => return Some(error),
        };
        let mut last = bytes.len();
        while last == FULL_READ && bytes.len() + FULL_READ <= MAX_BLOCK {
            match timeout(Duration::from_millis(1), self.reads.recv()).await {
                Ok(Some(Ok(more))) => {
                    last = more.len();
                    bytes.extend(more);
                }
                Ok(Some(Err(error))) => {
                    self.error = Some(error);
                    break;
                }
                Ok(None) | Err(_) => break,
            }
        }
        Some(Ok(bytes))
    }
}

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
        let (out, reads) = mpsc::channel(8);
        thread::spawn(move || {
            let mut buf = [0; MAX_BLOCK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if out.blocking_send(Ok(buf[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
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
            Output::new(reads),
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

    #[tokio::test]
    async fn large_writes_are_joined_and_errors_follow_their_output() {
        let (tx, reads) = mpsc::channel(8);
        let mut output = Output::new(reads);
        for read in [
            Ok(vec![1; 4095]),
            Ok(vec![2; 10]),
            Ok(vec![3; 4095]),
            Err(io::Error::other("gone")),
        ] {
            tx.try_send(read).unwrap();
        }
        let joined = output.recv_joined().await.unwrap().unwrap();
        assert_eq!(joined, [vec![1; 4095], vec![2; 10]].concat());
        assert_eq!(output.recv_joined().await.unwrap().unwrap(), [3; 4095]);
        assert!(output.recv_joined().await.unwrap().is_err());
    }
}
