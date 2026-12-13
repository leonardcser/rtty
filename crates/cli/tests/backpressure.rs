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
    let timeout = Duration::from_secs(5);
    let listener = UdpSocket::bind("127.0.0.1:0")?;
    listener.set_read_timeout(Some(timeout))?;
    let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_rtty"));
    // Observe the remote key out of band. Its terminal output cannot reach us
    // until we resume reading the master.
    command.args([
        "--local",
        "--",
        "bash",
        "-c",
        r#"
        set -e
        stty raw -echo
        exec 3>/dev/udp/127.0.0.1/$1
        dd if=/dev/zero bs=16384 count=64 2>/dev/null &
        read -r -n 1 key
        printf '%s' "$key" >&3
        wait
        printf E
        exit 7
    "#,
        "test",
        &listener.local_addr()?.port().to_string(),
    ]);
    let pair = native_pty_system().openpty(PtySize::default())?;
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
    let result = (|| -> Result<()> {
        let mut output = rx.recv_timeout(timeout)?;
        ensure!(output.starts_with(&[0]), "expected binary terminal output");
        thread::sleep(Duration::from_millis(150));
        let start = Instant::now();
        input.write_all(b"x")?;
        let mut key = [0];
        listener.recv_from(&mut key)?;
        ensure!(key == *b"x", "wrong key");
        eprintln!("key delivery with blocked output: {:?}", start.elapsed());
        loop {
            match rx.recv_timeout(timeout) {
                Ok(chunk) => output.extend(chunk),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(
            output.iter().take_while(|&&b| b == 0).count() == 1024 * 1024,
            "incomplete terminal output"
        );
        ensure!(
            output.get(1024 * 1024) == Some(&b'E'),
            "missing final marker"
        );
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
    Ok(())
}
