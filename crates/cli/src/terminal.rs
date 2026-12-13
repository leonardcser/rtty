use crate::Display;
use anyhow::{Context, Result};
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

pub async fn interact(client: Client, mode: Display, stats: bool) -> Result<u32> {
    let mut resize = signal(SignalKind::window_change())?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let guard = Raw::enter(mode)?;
    let mut keys = keyboard();
    let mut next = async || -> Result<Event> {
        tokio::select! {
            _ = resize.recv() => Ok(Event::Resize(size()?)),
            data = keys.recv() => {
                let data = data.context("keyboard closed")??;
                if data.is_empty() || data == [0x1d] {
                    Ok(Event::Disconnect)
                } else {
                    Ok(Event::Input(data))
                }
            }
        }
    };
    let stop = async {
        tokio::select! {
            _ = term.recv() => 143,
            _ = interrupt.recv() => 130,
        }
    };
    let mut counters = Counters::default();
    let code = match mode {
        Display::Native => {
            let (mut input, mut replies) = client.into_native();
            let mut writer = tokio::task::spawn_blocking(move || {
                let mut bytes = 0;
                let result = write_native(&mut replies, &mut bytes);
                (result, bytes)
            });
            let forward = async {
                loop {
                    let event = next().await?;
                    let done = matches!(event, Event::Disconnect);
                    input.send(event).await?;
                    if done {
                        return anyhow::Ok(0);
                    }
                }
            };
            let local = async {
                tokio::select! { code = stop => Ok(code), result = forward => result }
            };
            let (code, bytes) = tokio::select! {
                result = &mut writer => result?,
                result = local => {
                    // Closing QUIC wakes the reader. Join it before leaving raw mode.
                    drop(input);
                    (result, writer.await?.1)
                }
            };
            counters.bytes = bytes;
            code?
        }
        Display::Screen => tokio::select! {
            code = stop => code,
            result = screen(client, next, &mut counters) => result?,
        },
    };
    drop(guard);
    if stats {
        counters.print();
    }
    Ok(code)
}

#[derive(Default)]
struct Counters {
    bytes: usize,
    frames: u64,
    stale: u64,
}

impl Counters {
    fn print(&self) {
        eprintln!(
            "rtty: {} terminal bytes, {} screen updates, {} stale",
            self.bytes, self.frames, self.stale
        );
    }
}

fn write_native(replies: &mut mpsc::Receiver<Result<Reply>>, bytes: &mut usize) -> Result<u32> {
    loop {
        let reply = replies.blocking_recv().context("reply stream closed")??;
        if let Reply::Exit(code) = reply {
            return Ok(code);
        }
        let data = reply.into_output()?;
        output(&data)?;
        *bytes += data.len();
    }
}

async fn screen(
    mut client: Client,
    mut next: impl AsyncFnMut() -> Result<Event>,
    counters: &mut Counters,
) -> Result<u32> {
    let mut replica = Replica::default();
    let mut resync = false;
    loop {
        let event = tokio::select! {
            event = next() => event?,
            message = client.recv() => match message? {
                Reply::Exit(code) => return Ok(code),
                Reply::Frame(frame) => {
                    let id = frame.id;
                    match replica.apply(frame)? {
                        Update::Render(text) => {
                            counters.bytes += repaint(&text)?;
                            counters.frames += 1;
                            resync = false;
                            Event::Ack(id)
                        }
                        Update::Stale => { counters.stale += 1; continue; }
                        Update::NeedSnapshot if !resync => { resync = true; Event::Resync }
                        Update::NeedSnapshot => continue,
                    }
                }
                _ => anyhow::bail!("unexpected native bytes"),
            }
        };
        let done = matches!(event, Event::Disconnect);
        client.send(event).await?;
        if done {
            return Ok(0);
        }
    }
}
