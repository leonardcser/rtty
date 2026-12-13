use crate::Plan;
use anyhow::{Result, ensure};
use std::{
    io::{self, Read, Write},
    thread,
    time::{Duration, Instant},
};

fn marker(out: &mut impl Write, phase: char, n: u32) -> Result<()> {
    // State-based clients can repaint the top row before the rest of a frame.
    let cursor = if phase == 'D' { "\x1b[30;1H" } else { "\x1b[H" };
    write!(out, "{cursor}{phase}{n:05}{n:05}{phase}")?;
    out.flush()?;
    Ok(())
}

fn wait(input: &mut impl Read) -> Result<()> {
    let mut key = [0];
    input.read_exact(&mut key)?;
    ensure!(key[0] == b'x', "expected benchmark trigger");
    Ok(())
}

fn animate(out: &mut impl Write, plan: &Plan, phase: char) -> Result<()> {
    let start = Instant::now();
    let mut bytes = Vec::new();
    for i in 1..=plan.frames {
        let due = start + Duration::from_secs_f64(f64::from(i) / f64::from(plan.fps));
        thread::sleep(due.saturating_duration_since(Instant::now()));
        bytes.clear();
        if phase == 'S' {
            write!(bytes, "\x1b[3;1H\x1b[2K\x1b[3;{}H*", 1 + i % 95)?;
        } else if !plan.burst || i <= plan.frames / 2 {
            dense(&mut bytes, i, plan.per_cell)?;
        }
        marker(&mut bytes, phase, i)?;
        out.write_all(&bytes)?;
        out.flush()?;
    }
    Ok(())
}

pub fn run(plan: &Plan) -> Result<()> {
    crossterm::terminal::enable_raw_mode()?;
    let result = scenarios(plan);
    crossterm::terminal::disable_raw_mode()?;
    result
}
fn scenarios(plan: &Plan) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    out.write_all(b"\x1b[2J")?;
    marker(&mut out, 'K', 0)?;
    for i in 1..=plan.samples {
        wait(&mut input)?;
        marker(&mut out, 'K', i)?;
    }
    for phase in ['S', 'D'] {
        wait(&mut input)?;
        animate(&mut out, plan, phase)?;
    }
    wait(&mut input)?;
    drop(out);
    loaded(&mut input, plan)
}

fn dense(bytes: &mut Vec<u8>, i: u32, per_cell: bool) -> Result<()> {
    if per_cell {
        bytes.extend_from_slice(b"\x1b[?2026h");
        for row in 2..=29 {
            write!(bytes, "\x1b[{row};1H")?;
            for col in 0..96 {
                let r = (col * 3 + i * 7) % 256;
                let g = (row * 11 + col + i * 5) % 256;
                let b = (row * col + i * 13) % 256;
                write!(
                    bytes,
                    "\x1b[38;2;{r};{g};{b};48;2;{};{};{}m",
                    255 - r,
                    255 - g,
                    255 - b
                )?;
                bytes.push(33 + ((row * col + 17 * i) % 90) as u8);
            }
        }
        bytes.extend_from_slice(b"\x1b[0m\x1b[?2026l");
        return Ok(());
    }
    for row in 2..=29 {
        write!(
            bytes,
            "\x1b[{row};1H\x1b[38;2;{};{};99m",
            (row * 11 + i) % 256,
            i % 256
        )?;
        for col in 0..96 {
            bytes.push(33 + ((row * col + 17 * i) % 90) as u8);
        }
    }
    bytes.extend_from_slice(b"\x1b[0m");
    Ok(())
}

#[test]
fn colorful_redraw_changes_glyphs_and_both_rgb_channels() {
    let mut vt = vt100::Parser::new(30.try_into().unwrap(), 100.try_into().unwrap(), 0);
    for i in 1..=2 {
        let mut bytes = Vec::new();
        dense(&mut bytes, i, true).unwrap();
        vt.process(&bytes);
        let cell = vt.screen().cell(1, 0).unwrap();
        let n = i as u8;
        assert_eq!(cell.contents().as_bytes(), &[33 + 17 * n]);
        assert_eq!(cell.fgcolor(), vt100::Color::Rgb(7 * n, 22 + 5 * n, 13 * n));
        assert_eq!(
            cell.bgcolor(),
            vt100::Color::Rgb(255 - 7 * n, 233 - 5 * n, 255 - 13 * n)
        );
        assert!(vt.screen().cell(28, 95).unwrap().has_contents());
    }
}

// Only the animation thread touches rows 2-29. Key replies own row 1 and
// flush immediately rather than waiting on the worker's own animation clock.
fn loaded(input: &mut impl Read, plan: &Plan) -> Result<()> {
    let (stop, rx) = std::sync::mpsc::channel::<()>();
    let fps = plan.fps;
    let per_cell = plan.per_cell;
    let animation = thread::spawn(move || -> Result<()> {
        let start = Instant::now();
        let mut bytes = Vec::new();
        for i in 1.. {
            bytes.clear();
            dense(&mut bytes, i, per_cell)?;
            {
                let mut out = io::stdout().lock();
                out.write_all(&bytes)?;
                if i == 1 {
                    marker(&mut out, 'L', 0)?;
                }
                out.flush()?;
            }
            let due = start + Duration::from_secs_f64(f64::from(i) / f64::from(fps));
            if !matches!(
                rx.recv_timeout(due.saturating_duration_since(Instant::now())),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                break;
            }
        }
        Ok(())
    });
    for n in 1..=plan.samples {
        wait(input)?;
        marker(&mut io::stdout().lock(), 'L', n)?;
    }
    wait(input)?;
    drop(stop);
    animation
        .join()
        .map_err(|_| anyhow::anyhow!("animation thread failed"))?
}
