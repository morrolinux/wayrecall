//! The recorder's socket, and `pause` and `resume`. See
//! `wayrecall_core::control`.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result};
use wayrecall_core::control::{Paths, Pause, State, Status, ASK_STATUS};

use crate::archive::Location;

/// What ends a wait between captures.
pub enum Wake {
    /// Asked to stop.
    Signal,
    /// Asked how it is: answered once the pause is looked at.
    Asked(mpsc::Sender<Status>),
}

/// How long a client waits for an answer, and may stay silent.
const CLIENT_TIME: Duration = Duration::from_secs(10);

/// Answers on the socket until dropped.
pub struct Server {
    socket: PathBuf,
}

impl Server {
    pub fn start(paths: &Paths, wake: mpsc::Sender<Wake>) -> Result<Self> {
        paths.make_dir()?;
        // Left by one that did not stop cleanly: the archive's lock says no
        // other recorder runs.
        let _ = fs::remove_file(&paths.socket);
        let listener = UnixListener::bind(&paths.socket)
            .with_context(|| format!("listening on {}", paths.socket.display()))?;
        fs::set_permissions(&paths.socket, fs::Permissions::from_mode(0o600))?;
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let wake = wake.clone();
                std::thread::spawn(move || connection(stream, &wake));
            }
        });
        Ok(Self {
            socket: paths.socket.clone(),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
    }
}

/// One request a line, one answer a line.
fn connection(stream: UnixStream, wake: &mpsc::Sender<Wake>) {
    let _ = stream.set_read_timeout(Some(CLIENT_TIME));
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else {
            return;
        };
        let answer = if line.trim() == ASK_STATUS {
            let (tx, rx) = mpsc::channel();
            if wake.send(Wake::Asked(tx)).is_err() {
                return;
            }
            let Ok(status) = rx.recv_timeout(CLIENT_TIME) else {
                return;
            };
            serde_json::to_string(&status).unwrap_or_default()
        } else {
            r#"{"error":"unknown request"}"#.to_owned()
        };
        if writeln!(out, "{answer}").is_err() {
            return;
        }
    }
}

/// Until resumed without minutes.
pub fn pause(location: &Location, minutes: Option<u32>) -> Result<()> {
    let paths = Paths::of(&location.open()?)?;
    let until_ms = minutes
        .map(|m| crate::now_ms().map(|now| now + u64::from(m) * 60_000))
        .transpose()?;
    paths.set_pause(Some(Pause::until(until_ms)))?;
    let until = until(until_ms);
    match paths.ask() {
        Ok(Some(_)) => println!("recording paused {until}"),
        Ok(None) => println!("the recorder is not running; if started, it records nothing {until}"),
        Err(e) => println!("recording paused {until}; the recorder did not confirm it: {e:#}"),
    }
    Ok(())
}

pub fn resume(location: &Location) -> Result<()> {
    let paths = Paths::of(&location.open()?)?;
    paths.set_pause(None)?;
    match paths.ask() {
        Ok(Some(status)) => println!("{}", describe(Some(status))),
        Ok(None) => println!("not paused; the recorder is not running"),
        Err(e) => println!("not paused; the recorder did not confirm it: {e:#}"),
    }
    Ok(())
}

/// For `status`.
pub fn status(location: &Location) -> Result<()> {
    let paths = Paths::of(&location.open()?)?;
    let status = paths.ask()?;
    let paused = status
        .is_none()
        .then(|| paths.pause_now(crate::now_ms().unwrap_or(0)));
    match paused.flatten() {
        Some(pause) => println!("recorder: not running; paused {}", until(pause.until_ms)),
        None => println!("recorder: {}", describe(status)),
    }
    Ok(())
}

fn describe(status: Option<Status>) -> String {
    let Some(status) = status else {
        return "not running".to_owned();
    };
    match (status.state, status.until_ms) {
        (State::Recording, _) => "recording".to_owned(),
        (State::Paused, until_ms) => format!("paused {}", until(until_ms)),
        (State::Locked, _) => "paused while the screen is locked".to_owned(),
        (State::Full, _) => "paused until the bucket takes what waits".to_owned(),
    }
}

/// "until" a time, or until resumed.
pub fn until(until_ms: Option<u64>) -> String {
    match until_ms {
        Some(ms) => format!("until {}", stamp(ms)),
        None => "until `wayrecall resume`".to_owned(),
    }
}

/// The time, and the day too if not today.
pub fn stamp(unix_ms: u64) -> String {
    let today = crate::now_ms()
        .and_then(crate::archive::local)
        .map(|z| z.date());
    crate::archive::local(unix_ms)
        .map(|z| {
            let format = if today.is_ok_and(|d| d == z.date()) {
                "%H:%M"
            } else {
                "%F %H:%M"
            };
            z.strftime(format).to_string()
        })
        .unwrap_or_default()
}
