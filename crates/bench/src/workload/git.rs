//! Switch between changed files or scroll a single diff in LazyGit.
use super::Run;
use anyhow::{Result, ensure};
use std::{
    fs,
    io::{BufWriter, Write},
    process::Command,
};

pub struct Changes {
    keys: u32,
    files: bool,
}
impl Changes {
    pub fn new(keys: u32, files: bool) -> Result<Self> {
        ensure!(keys <= 256, "LazyGit supports at most 256 keys");
        Ok(Self { keys, files })
    }
}
impl Run for Changes {
    fn serve(&self) -> Result<()> {
        let root = tempfile::tempdir()?;
        let repo = root.path().join("repo");
        let config = root.path().join("config");
        fs::create_dir(&repo)?;
        fs::create_dir(&config)?;
        fs::write(
            config.join("config.yml"),
            "disableStartupPopups: true\ngit:\n  autoFetch: false\n  autoRefresh: false\ngui:\n  showFileTree: false\n  scrollHeight: 2\nupdate:\n  method: never\n",
        )?;
        let command = |name: &str| {
            let mut cmd = Command::new(name);
            cmd.current_dir(&repo)
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("HOME", root.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("LANG", "C.UTF-8")
                .env("TERM", std::env::var("TERM").unwrap_or_default());
            if let Some(value) = std::env::var_os("COLORTERM") {
                cmd.env("COLORTERM", value);
            }
            cmd
        };
        ensure!(
            command("git").args(["init", "-q"]).status()?.success(),
            "git init failed"
        );
        for ty in ["int", "long"] {
            for n in 0..=if self.files { self.keys } else { 0 } {
                let mut f =
                    BufWriter::new(fs::File::create(repo.join(format!("module_{n:04}.c")))?);
                for i in 0..(self.keys * 2 + 40) {
                    writeln!(f, "{ty} item_{n:04}_{i:04} = {};", n * 1000 + i)?;
                }
                f.flush()?;
            }
            if ty == "int" {
                ensure!(
                    command("git").args(["add", "."]).status()?.success(),
                    "git add failed"
                );
            }
        }
        let status = command("lazygit")
            .arg("--use-config-dir")
            .arg(config)
            .status()?;
        ensure!(status.success(), "LazyGit exited with {status}");
        Ok(())
    }
    fn key(&self, _: u32) -> &[u8] {
        if self.files { b"j" } else { b"J" }
    }
    fn visible(&self, screen: &vt100::Screen) -> Option<u32> {
        let text = screen.contents();
        let mut rows = text.split("-int item_").skip(1);
        let first = rows.next()?;
        let file = first.get(..4)?;
        let start = first.get(5..9)?.parse::<u32>().ok()?;
        let mut end = start;
        for row in rows {
            end += 1;
            if row.get(5..9)?.parse::<u32>().ok()? != end {
                return None;
            }
        }
        // The staged pane stays put. Its new-file header takes one more
        // line, so its line count equals the initial zero-based left end.
        let mut initial = 0;
        for row in text.split("+int item_").skip(1) {
            if row.get(5..9)?.parse::<u32>().ok()? != initial {
                return None;
            }
            initial += 1;
        }
        if initial < 10
            || end - start < initial
            || !text.split("item_").skip(1).all(|s| s.starts_with(file))
        {
            return None;
        }
        if self.files {
            return (end == initial).then(|| file.parse().ok())?;
        }
        let offset = end.checked_sub(initial)?;
        offset.is_multiple_of(2).then_some(offset / 2)
    }
    fn quit(&self) -> &'static [u8] {
        b"q"
    }
}

#[test]
fn both_panes_must_show_the_same_file_and_consecutive_lines() {
    let mut screen = vt100::Parser::default();
    let files = Changes::new(10, true).unwrap();
    for n in 0..=12 {
        screen.process(format!("\x1b[{};1H-int item_0003_{n:04}", n + 1).as_bytes());
        if n > 0 {
            screen.process(format!(" +int item_0003_{:04}", n - 1).as_bytes());
        }
    }
    assert_eq!(files.visible(screen.screen()), Some(3));
    screen.process(b"\x1b[1;1H-int item_0004_0000");
    assert_eq!(files.visible(screen.screen()), None);
    screen.process(b"\x1b[1;1H-int item_0003_0002");
    assert_eq!(files.visible(screen.screen()), None);
}
