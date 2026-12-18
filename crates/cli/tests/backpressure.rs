use anyhow::{Result, ensure};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::{
    io::{Read, Write},
    net::UdpSocket,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn native_forwards_keys_while_terminal_is_full() -> Result<()> {
    let output = blocked_terminal("native", "dd if=/dev/zero bs=16384 count=64 2>/dev/null &")?;
    ensure!(
        output.iter().take_while(|&&b| b == 0).count() == 1024 * 1024,
        "incomplete terminal output"
    );
    ensure!(
        output[1024 * 1024..].starts_with(b"END"),
        "missing final marker"
    );
    Ok(())
}

#[test]
fn screen_forwards_keys_during_a_blocked_repaint() -> Result<()> {
    // One synchronized repaint larger than the local PTY's output buffer.
    let output = blocked_terminal("screen", r"printf '\033[?2026h%050000d\033[?2026l' 0")?;
    ensure!(
        output.windows(3).any(|chunk| chunk == b"END"),
        "missing final marker"
    );
    Ok(())
}

fn blocked_terminal(mode: &str, fill: &str) -> Result<Vec<u8>> {
    let timeout = Duration::from_secs(5);
    let listener = UdpSocket::bind("127.0.0.1:0")?;
    listener.set_read_timeout(Some(timeout))?;
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_rtty"));
    // Observe the remote key out of band. Its terminal output cannot reach us
    // until we resume reading the master.
    command.args([
        "--local",
        "--mode",
        mode,
        "--",
        "bash",
        "-c",
        &format!(
            r#"
        set -e
        stty raw -echo
        exec 3>/dev/udp/127.0.0.1/$1
        {fill}
        read -r -n 1 key
        printf '%s' "$key" >&3
        wait
        printf END
        exit 7
    "#
        ),
        "test",
        &listener.local_addr()?.port().to_string(),
    ]);
    let pair = native_pty_system().openpty(PtySize {
        cols: 256,
        rows: 220,
        ..PtySize::default()
    })?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut input = pair.master.take_writer()?;
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut buf = [0; 16384];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut output = Vec::new();
    let result = (|| -> Result<()> {
        let marker = if mode == "native" { 0 } else { b'0' };
        while !output.windows(32).any(|chunk| chunk == [marker; 32]) {
            output.extend(rx.recv_timeout(timeout)?);
        }
        thread::sleep(Duration::from_millis(150));
        let start = Instant::now();
        input.write_all(b"x")?;
        let mut key = [0];
        listener.recv_from(&mut key)?;
        ensure!(key == *b"x", "wrong key");
        eprintln!(
            "{mode} key delivery with blocked output: {:?}",
            start.elapsed()
        );
        loop {
            match rx.recv_timeout(timeout) {
                Ok(chunk) => output.extend(chunk),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    })();
    if result.is_err() {
        drop(rx);
        drop(input);
        drop(pair.master);
        let _ = child.kill();
    }
    let status = child.wait()?;
    result?;
    assert_eq!(status.exit_code(), 7);
    Ok(output)
}
