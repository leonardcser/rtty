//! Scrolling highlighted source code. Line numbers show the position.
use super::Run;
use crate::measure::ROWS;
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

    /// Join Neovim's own Lua sources, which every installation includes.
    fn source(&self, path: &Path) -> Result<()> {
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
        let mut left = self.lines;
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
}

impl Run for Scroll {
    fn serve(&self) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("source.lua");
        self.source(&path)?;
        let status = Command::new("nvim")
            .args(["--clean", "-n", "-R", "-c"])
            .arg("set termguicolors number scrolloff=0 nowrap nomodeline")
            .args(["-c", "lua vim.treesitter.start()"])
            .arg(path)
            .env("NVIM_NOTTYFAST", "1")
            .status()?;
        ensure!(status.success(), "nvim exited with {status}");
        Ok(())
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
