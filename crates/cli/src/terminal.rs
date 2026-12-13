use crate::Display;
use anyhow::{Context, Result, ensure};
use crossterm::terminal;
use rtty_protocol::{Event, MAX_INPUT, Reply, Size};
use rtty_screen::{Replica, Update};
use rtty_transport::Client;
use std::{
    io::{self, Read, Write},
    thread,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

pub fn size() -> Result<Size> {
    let window = terminal::window_size()?;
    let mut size = Size::new(window.columns, window.rows)?;
    size.pixel_width = window.width;
    size.pixel_height = window.height;
    Ok(size)
}

struct Raw(Display);
impl Raw {
    fn enter(mode: Display) -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self(mode);
        if matches!(mode, Display::Screen) {
            output(b"\x1b[?1049h\x1b[0m\x1b[2J\x1b[H")?;
        }
        Ok(guard)
    }
}
impl Drop for Raw {
    fn drop(&mut self) {
        let _=output(b"\x1b[?2026l\x1b[0m\x1b[?25h\x1b[?1l\x1b>\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l");
        if matches!(self.0, Display::Screen) {
            let _ = output(b"\x1b[?1049l");
        }
        let _ = terminal::disable_raw_mode();
    }
}

fn output(bytes: &[u8]) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(bytes)?;
    stdout.flush()
}

fn repaint(text: &str) -> io::Result<usize> {
    if text.is_empty() {
        return Ok(0);
    }
    let mut stdout = io::stdout().lock();
    let begin = b"\x1b[?2026h";
    let end = b"\x1b[?2026l";
    stdout.write_all(begin)?;
    stdout.write_all(text.as_bytes())?;
    stdout.write_all(end)?;
    stdout.flush()?;
    Ok(begin.len() + text.len() + end.len())
}

fn keyboard() -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel(8);
    // Dedicated thread: blocking tokio stdin would stall runtime shutdown.
    thread::spawn(move || {
        let mut buf = [0; MAX_INPUT];
        let mut stdin = io::stdin().lock();
        loop {
            let result = stdin.read(&mut buf).map(|n| buf[..n].to_vec());
            let done = result.as_ref().is_ok_and(|v| v.is_empty()) || result.is_err();
            if tx.blocking_send(result).is_err() || done {
                break;
            }
        }
    });
    rx
}

pub async fn interact(mut client: Client, mode: Display, stats: bool) -> Result<u32> {
    let mut resize = signal(SignalKind::window_change())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let guard = Raw::enter(mode)?;
    let mut keys = keyboard();
    let mut replica = Replica::default();
    let mut frames = 0u64;
    let mut bytes = 0usize;
    let mut stale = 0u64;
    let mut resync = false;
    let code = loop {
        tokio::select! {
            _=term.recv()=>break 143,
            _=interrupt.recv()=>break 130,
            _=resize.recv()=>client.send(Event::Resize(size()?)).await?,
            data=keys.recv()=>{
                let data=data.context("keyboard closed")??;
                if data.is_empty() || data==[0x1d] {
                    client.send(Event::Disconnect).await?;
                    break 0;
                }
                client.send(Event::Input(data)).await?;
            }
            message=client.recv()=>match message? {
                Reply::Exit(code)=>break code,
                reply @ (Reply::Output(_) | Reply::Compressed { .. })=>{
                    ensure!(matches!(mode,Display::Native),"unexpected native bytes");
                    let data = reply.into_output()?;
                    output(&data)?;
                    bytes+=data.len();
                }
                Reply::Frame(frame)=>{
                    ensure!(matches!(mode,Display::Screen),"unexpected screen update");
                    let id=frame.id;
                    match replica.apply(frame)? {
                        Update::Render(text)=>{
                            bytes += repaint(&text)?;
                            frames+=1;
                            resync=false;
                            client.send(Event::Ack(id)).await?;
                        }
                        Update::Stale=>stale+=1,
                        Update::NeedSnapshot if !resync=>{client.send(Event::Resync).await?;resync=true;}
                        Update::NeedSnapshot=>{}
                    }
                }
            }
        }
    };
    drop(guard);
    if stats {
        eprintln!("rtty: {bytes} terminal bytes, {frames} screen updates, {stale} stale");
    }
    Ok(code)
}
