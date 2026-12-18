use crate::{Args, Display};
use anyhow::{Context, Result};
use crossterm::terminal;
use rtty_protocol::{Event, MAX_INPUT, Reply, Size};
use rtty_screen::{Predictor, Replica, Update};
use rtty_transport::{Client, Replies};
use std::{
    io::{self, Read, Write},
    thread,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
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

/// What the terminal writer needs to know about local events, to predict echo.
enum Local {
    Input { bytes: Vec<u8>, rtt: Duration },
    Resize(Size),
}

/// Write native output to the terminal, which may block. Returns the exit code.
async fn write(
    mut replies: Replies,
    mut prediction: Option<(Predictor, mpsc::Receiver<Local>)>,
    bytes: &mut usize,
) -> Result<u32> {
    loop {
        let reply = if let Some((predictor, local)) = &mut prediction {
            if local.is_closed() {
                output(&predictor.reset())?;
                prediction = None;
                continue;
            }
            let deadline = predictor.deadline();
            tokio::select! {
                reply = replies.recv() => reply,
                Some(event) = local.recv() => {
                    let text = match event {
                        Local::Input { bytes, rtt } => predictor.input(&bytes, rtt, Instant::now()),
                        Local::Resize(size) => predictor.resize(size),
                    };
                    if !text.is_empty() { output(&text)?; }
                    continue;
                }
                _ = async { tokio::time::sleep_until(deadline.unwrap().into()).await }, if deadline.is_some() => {
                    output(&predictor.expire(Instant::now()))?;
                    continue;
                }
            }
        } else {
            replies.recv().await
        };
        if let Ok(Reply::Output(text)) = reply {
            *bytes += text.len();
            match &mut prediction {
                Some((predictor, _)) => output(&predictor.output(&text))?,
                None => output(&text)?,
            }
        } else {
            if let Some((mut predictor, _)) = prediction {
                output(&predictor.reset())?;
            }
            match reply? {
                Reply::Exit(code) => return Ok(code),
                _ => anyhow::bail!("expected native output"),
            }
        }
    }
}

pub async fn interact(client: Client, args: &Args) -> Result<u32> {
    let mode = args.mode;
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
            let (mut input, replies) = client.into_native();
            let (mut tell, prediction) = if args.predict {
                let (tx, rx) = mpsc::channel(64);
                (Some(tx), Some((Predictor::new(size()?), rx)))
            } else {
                (None, None)
            };
            // A terminal that stops reading must not block the keyboard.
            let mut writer = tokio::task::spawn_blocking(move || {
                let mut bytes = 0;
                let result = write(replies, prediction, &mut bytes);
                (Handle::current().block_on(result), bytes)
            });
            let forward = async {
                loop {
                    let event = next().await?;
                    let done = matches!(event, Event::Disconnect);
                    let echo = match &event {
                        Event::Input(bytes) if tell.is_some() => Some(Local::Input {
                            bytes: bytes.clone(),
                            rtt: input.rtt(),
                        }),
                        Event::Resize(size) if tell.is_some() => Some(Local::Resize(*size)),
                        _ => None,
                    };
                    input.send(event).await?;
                    // Never block the keyboard. After a missed event the shadow
                    // screen cannot safely predict, so close its input channel.
                    if let (Some(tx), Some(echo)) = (&tell, echo)
                        && tx.try_send(echo).is_err()
                    {
                        tell = None;
                    }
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
    if args.stats {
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
