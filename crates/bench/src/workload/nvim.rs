//! Neovim: scroll, insert and move through text.
use super::{Run, letter, only_letters};
use crate::measure::{COLS, ROWS};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Write},
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
    process::Command,
};

// All rows except the status and command lines.
const HEIGHT: u32 = ROWS as u32 - 2;

/// Join Neovim's own Lua sources, which every installation includes.
fn source(path: &Path, lines: u32) -> Result<()> {
    let output = Command::new("nvim")
        .args(["--clean", "--headless", "-c"])
        .arg("lua io.stdout:write(vim.env.VIMRUNTIME)")
        .args(["-c", "quit"])
        .output()
        .context("starting nvim")?;
    ensure!(
        output.status.success() && !output.stdout.is_empty(),
        "cannot locate Neovim runtime"
    );
    let runtime = PathBuf::from(OsString::from_vec(output.stdout));
    let mut files = fs::read_dir(runtime.join("lua/vim"))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    files.retain(|file| file.extension().is_some_and(|ext| ext == "lua"));
    files.sort();
    let mut out = BufWriter::new(File::create(path)?);
    let mut left = lines;
    for file in files.iter().cycle().take(files.len() * 100) {
        for line in BufReader::new(File::open(file)?).lines() {
            if left == 0 {
                return Ok(out.flush()?);
            }
            writeln!(out, "{}", line?)?;
            left -= 1;
        }
    }
    anyhow::bail!("not enough Lua source in {}", runtime.display())
}

fn edit(nvim: &mut Command, path: &Path, commands: &[&str]) -> Result<()> {
    nvim.args(["--clean", "-n"]);
    for command in commands {
        nvim.args(["-c", command]);
    }
    let status = nvim.arg(path).status()?;
    ensure!(status.success(), "nvim exited with {status}");
    Ok(())
}

/// Scroll highlighted source code. Line numbers show the position.
pub struct Scroll {
    key: u8,
    step: u32,
    lines: u32,
}

impl Scroll {
    pub fn lines(keys: u32) -> Self {
        Self::new(5, 1, keys) // Ctrl-E
    }

    pub fn pages(keys: u32) -> Self {
        // Ctrl-F keeps two lines of overlap.
        Self::new(6, HEIGHT - 2, keys)
    }

    fn new(key: u8, step: u32, keys: u32) -> Self {
        Self {
            key,
            step,
            lines: keys * step + 2 * HEIGHT,
        }
    }
}

impl Run for Scroll {
    fn serve(&self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.lua");
        source(&path, self.lines)?;
        edit(
            Command::new("nvim").arg("-R").env("NVIM_NOTTYFAST", "1"),
            &path,
            &[
                "set termguicolors number scrolloff=0 nowrap nomodeline",
                "lua vim.treesitter.start()",
            ],
        )
    }

    fn key(&self, _: u32) -> &[u8] {
        std::slice::from_ref(&self.key)
    }

    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut rows = screen.rows(0, 12).map(|row| {
            let number = row.split_whitespace().next()?;
            number.parse::<u32>().ok()
        });
        let top = rows.next()??;
        // Reject torn redraws: every row must belong to the same view.
        for n in 1..HEIGHT {
            if rows.next()?? != top + n {
                return None;
            }
        }
        let offset = top.checked_sub(1)?;
        offset.is_multiple_of(self.step).then(|| offset / self.step)
    }

    fn quit(&self) -> &'static [u8] {
        b":qa!\r"
    }
}

/// Type at the end of a line in the middle of highlighted source code.
pub struct Insert {
    lines: u32,
}

const LINE: &str = "local word =";

impl Insert {
    pub fn new(keys: u32) -> Result<Self> {
        ensure!(keys <= 80, "insert at most 80 keys, to stay on one line");
        Ok(Self {
            lines: keys + 2 * HEIGHT,
        })
    }
}

impl Run for Insert {
    fn serve(&self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.lua");
        source(&path, self.lines)?;
        edit(
            &mut Command::new("nvim"),
            &path,
            &[
                "set termguicolors number ruler nowrap nomodeline",
                "lua vim.treesitter.start()",
                &format!("call append(9, '{LINE} ')"),
                "10",
                "startinsert!",
            ],
        )
    }

    fn key(&self, n: u32) -> &[u8] {
        letter(n)
    }

    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut rows = screen.rows(0, COLS);
        rows.find_map(|row| only_letters(row.split_once(LINE)?.1))
    }

    fn quit(&self) -> &'static [u8] {
        b"\x1b:qa!\r"
    }
}

/// Move through text in normal mode, where letters are commands. The text looks
/// like their echo, so any change to it is a client's wrong guess.
pub struct Normal;

const TEXT: &str =
    "jl lj  ljjl jj ll  j lljj l lj  jl ll j  lj l jjl l j  jjll lj jl  l jlj ll jl  j";
// Three steps to the right, then one down
const STAIR: u32 = 4;

impl Normal {
    pub fn new(keys: u32) -> Result<Self> {
        ensure!(keys <= 100, "normal mode supports at most 100 keys");
        Ok(Self)
    }
}

impl Run for Normal {
    fn serve(&self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("text");
        fs::write(&path, format!("{TEXT}\n").repeat(HEIGHT as usize))?;
        edit(&mut Command::new("nvim"), &path, &["set ruler nowrap"])
    }

    fn key(&self, n: u32) -> &[u8] {
        if n % STAIR == STAIR - 1 { b"j" } else { b"l" }
    }

    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let mut rows = screen.rows(0, COLS).take(HEIGHT as usize);
        if screen.hide_cursor() || !rows.all(|row| row.trim_end() == TEXT) {
            return None;
        }
        let (row, col) = screen.cursor_position();
        let step = u32::from(col).checked_sub(u32::from(row) * (STAIR - 1))?;
        (step < STAIR).then_some(u32::from(row) * STAIR + step)
    }

    fn quit(&self) -> &'static [u8] {
        b":qa!\r"
    }
}

#[test]
fn normal_mode_counts_moves_and_rejects_changed_text() {
    let mut view = vt100::Parser::new(ROWS.try_into().unwrap(), COLS.try_into().unwrap(), 0);
    let page = format!("{TEXT}\r\n").repeat(HEIGHT as usize);
    view.process(format!("{page}\x1b[2;6H").as_bytes());
    assert_eq!(Normal.visible(view.screen()), Some(6));
    view.process(b"x\x1b[2;6H");
    assert_eq!(Normal.visible(view.screen()), None);
}

#[test]
fn a_view_counts_only_once_every_row_has_moved() {
    let mut view = vt100::Parser::new(ROWS.try_into().unwrap(), 100.try_into().unwrap(), 0);
    let mut draw = |top: u32, rows: std::ops::Range<u32>| {
        for row in rows {
            view.process(format!("\x1b[{};1H{:>4} code 7", row + 1, top + row).as_bytes());
        }
        Scroll::pages(1).visible(view.screen())
    };
    assert_eq!(draw(1, 0..HEIGHT), Some(0));
    assert_eq!(draw(HEIGHT - 1, 0..HEIGHT - 1), None);
    assert_eq!(draw(HEIGHT - 1, HEIGHT - 1..HEIGHT), Some(1));
}
