//! Secrets typed and shown on the terminal, never through stdout.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, IsTerminal, Write};

use anyhow::{ensure, Context, Result};
use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions, Termios};
use zeroize::Zeroizing;

pub struct Terminal(File);

impl Terminal {
    pub fn open() -> Result<Self> {
        let tty = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .context("this needs a terminal")?;
        Ok(Self(tty))
    }

    pub fn show(&mut self, text: &str) -> Result<()> {
        self.0.write_all(text.as_bytes())?;
        Ok(self.0.flush()?)
    }

    /// Clears the screen and, where supported, the scrollback.
    pub fn clear(&mut self) -> Result<()> {
        self.show("\x1b[3J\x1b[2J\x1b[H")
    }

    pub fn ask_secret(&mut self, prompt: &str) -> Result<Zeroizing<String>> {
        self.show(prompt)?;
        let hidden = Hidden::start(&self.0)?;
        let line = read_line(&self.0);
        drop(hidden);
        self.show("\n")?;
        line
    }
}

struct Hidden<'a>(&'a File, Termios);

impl<'a> Hidden<'a> {
    fn start(tty: &'a File) -> Result<Self> {
        let saved = tcgetattr(tty)?;
        let mut quiet = saved.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        tcsetattr(tty, OptionalActions::Flush, &quiet)?;
        Ok(Self(tty, saved))
    }
}

impl Drop for Hidden<'_> {
    fn drop(&mut self) {
        let _ = tcsetattr(self.0, OptionalActions::Flush, &self.1);
    }
}

fn read_line(from: impl std::io::Read) -> Result<Zeroizing<String>> {
    let mut line = Zeroizing::new(String::new());
    let read = BufReader::new(from).read_line(&mut line)?;
    ensure!(read > 0, "nothing was typed");
    Ok(line)
}

/// From the terminal, or from standard input when it is not one.
pub fn secret(prompt: &str) -> Result<Zeroizing<String>> {
    if std::io::stdin().is_terminal() {
        Terminal::open()?.ask_secret(prompt)
    } else {
        // Through stdin's own buffer: a new one would take later lines too.
        let mut line = Zeroizing::new(String::new());
        let read = std::io::stdin().lock().read_line(&mut line)?;
        ensure!(read > 0, "nothing was typed");
        Ok(line)
    }
}
