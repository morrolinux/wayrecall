//! The recorder while it runs: whether it records, and pausing it.
//!
//! Nothing here needs a key. A pause is a file in the user's runtime folder,
//! read by the recorder at every round: it holds also while the recorder is
//! not running, until it ends or the user logs out. The recorder's socket
//! says how it is, and makes it look at the pause at once.

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::store::write_private;
use crate::{check_version, VERSION};

/// A request: the answer is a [`Status`], as a JSON line.
pub const ASK_STATUS: &str = "status";
/// A request, followed by minutes: the answer is a [`Forgot`], or an error.
pub const ASK_FORGET: &str = "forget";
/// Longest pause with an end, in minutes.
pub const LONGEST_PAUSE_MINUTES: u32 = 24 * 60;
/// How far back can be forgotten, in minutes.
pub const LONGEST_FORGET_MINUTES: u32 = 24 * 60;
/// How long an answer is waited for: the recorder answers between captures.
const ANSWER_TIME: Duration = Duration::from_secs(10);

/// Where the recorder of an archive answers, and its pause: one for each
/// archive, in the user's runtime folder.
#[derive(Clone, Debug)]
pub struct Paths {
    pub socket: PathBuf,
    pub pause: PathBuf,
}

impl Paths {
    pub fn of(store: &crate::store::Store) -> Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .context("XDG_RUNTIME_DIR is not set")?;
        let id = store.sealed_account()?.public.id().to_string();
        Ok(Self::in_dir(
            &PathBuf::from(runtime).join("wayrecall"),
            &id[..id.len().min(16)],
        ))
    }

    fn in_dir(dir: &Path, id: &str) -> Self {
        let name = format!("recorder-{id}");
        Self {
            socket: dir.join(format!("{name}.sock")),
            pause: dir.join(format!("{name}.pause.json")),
        }
    }

    /// Made only this user can open.
    pub fn make_dir(&self) -> Result<()> {
        let dir = self.socket.parent().context("no parent directory")?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        Ok(())
    }

    /// The pause asked for, even if over. One that cannot be read holds until
    /// resumed: better nothing recorded than what the user did not want.
    pub fn pause(&self) -> Option<Pause> {
        match fs::read(&self.pause) {
            Ok(bytes) => Some(
                serde_json::from_slice::<Pause>(&bytes)
                    .ok()
                    .filter(|p| check_version(p.v).is_ok())
                    .unwrap_or(Pause::until(None)),
            ),
            Err(_) => None,
        }
    }

    /// The pause in force now; one that is over is deleted.
    pub fn pause_now(&self, now_ms: u64) -> Option<Pause> {
        let pause = self.pause()?;
        if pause.over(now_ms) {
            // Unless a new one replaced it meanwhile.
            if self.pause() == Some(pause) {
                let _ = fs::remove_file(&self.pause);
            }
            return None;
        }
        Some(pause)
    }

    /// Without a pause, recording goes on.
    pub fn set_pause(&self, pause: Option<Pause>) -> Result<()> {
        match pause {
            Some(pause) => {
                self.make_dir()?;
                write_private(&self.pause, &serde_json::to_vec(&pause)?)
            }
            None => match fs::remove_file(&self.pause) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    Err(e).with_context(|| format!("deleting {}", self.pause.display()))
                }
                _ => Ok(()),
            },
        }
    }

    /// How the recorder is; `None` if it is not running.
    pub fn ask(&self) -> Result<Option<Status>> {
        let Some(line) = self.request(ASK_STATUS)? else {
            return Ok(None);
        };
        let status = serde_json::from_str(&line).context("what the recorder answered")?;
        Ok(Some(status))
    }

    /// Has the recorder forget the last minutes; `None` if it is not
    /// running.
    pub fn forget(&self, minutes: u32) -> Result<Option<Forgot>> {
        let Some(line) = self.request(&format!("{ASK_FORGET} {minutes}"))? else {
            return Ok(None);
        };
        if let Ok(Failed { error }) = serde_json::from_str(&line) {
            anyhow::bail!("{error}");
        }
        let forgot = serde_json::from_str(&line).context("what the recorder answered")?;
        Ok(Some(forgot))
    }

    fn request(&self, line: &str) -> Result<Option<String>> {
        let mut stream = match UnixStream::connect(&self.socket) {
            Ok(stream) => stream,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                return Ok(None)
            }
            Err(e) => return Err(e).context("talking to the recorder"),
        };
        stream.set_read_timeout(Some(ANSWER_TIME))?;
        stream.write_all(format!("{line}\n").as_bytes())?;
        let mut answer = String::new();
        BufReader::new(stream)
            .read_line(&mut answer)
            .context("the recorder did not answer")?;
        anyhow::ensure!(!answer.is_empty(), "the recorder did not answer");
        Ok(Some(answer))
    }
}

/// What forgetting deleted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forgot {
    /// Nothing is left from here: the start of the oldest time slot deleted,
    /// so possibly earlier than asked.
    pub from_ms: u64,
    pub to_ms: u64,
    pub packs: usize,
}

/// What the recorder answers when a request failed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    pub error: String,
}

/// Recording stops until the end, or until resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pause {
    v: u32,
    /// Absent: until resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
}

impl Pause {
    pub fn until(until_ms: Option<u64>) -> Self {
        Self {
            v: VERSION,
            until_ms,
        }
    }

    pub fn over(&self, now_ms: u64) -> bool {
        self.until_ms.is_some_and(|until| now_ms >= until)
    }
}

/// What the recorder answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub state: State,
    /// Paused by the user: until when, absent if until resumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Recording,
    /// By the user.
    Paused,
    /// The screen is locked.
    Locked,
    /// What waits to be sent to the bucket reached its limit.
    Full,
}

impl Status {
    /// A pause by the user is said first: it is the one to end by hand.
    pub fn of(pause: Option<Pause>, locked: bool, full: bool) -> Self {
        let state = match (pause, locked, full) {
            (Some(_), _, _) => State::Paused,
            (None, true, _) => State::Locked,
            (None, false, true) => State::Full,
            (None, false, false) => State::Recording,
        };
        Self {
            state,
            until_ms: pause.and_then(|p| p.until_ms),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, Paths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_dir(&dir.path().join("wayrecall"), "abc");
        (dir, paths)
    }

    #[test]
    fn pause_ends_by_itself() {
        let (_dir, paths) = paths();
        assert_eq!(paths.pause_now(0), None);
        paths.set_pause(Some(Pause::until(Some(1000)))).unwrap();
        let mode = fs::metadata(paths.pause.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        assert_eq!(paths.pause_now(999), Some(Pause::until(Some(1000))));
        assert_eq!(paths.pause_now(1000), None);
        assert!(!paths.pause.exists());
    }

    #[test]
    fn pause_until_resumed() {
        let (_dir, paths) = paths();
        paths.set_pause(Some(Pause::until(None))).unwrap();
        assert_eq!(paths.pause_now(u64::MAX), Some(Pause::until(None)));
        paths.set_pause(None).unwrap();
        assert_eq!(paths.pause_now(0), None);
        // Resuming twice is no error.
        paths.set_pause(None).unwrap();
    }

    #[test]
    fn unreadable_pause_holds() {
        let (_dir, paths) = paths();
        paths.make_dir().unwrap();
        fs::write(&paths.pause, b"{not json").unwrap();
        assert_eq!(paths.pause_now(u64::MAX), Some(Pause::until(None)));
        fs::write(&paths.pause, br#"{"v":99,"until_ms":5}"#).unwrap();
        assert_eq!(paths.pause_now(u64::MAX), Some(Pause::until(None)));
    }

    #[test]
    fn no_recorder_no_status() {
        let (_dir, paths) = paths();
        assert_eq!(paths.ask().unwrap(), None);
    }

    #[test]
    fn the_pause_is_said_first() {
        let pause = Some(Pause::until(Some(7)));
        assert_eq!(
            Status::of(pause, true, true),
            Status {
                state: State::Paused,
                until_ms: Some(7)
            }
        );
        assert_eq!(Status::of(None, true, true).state, State::Locked);
        assert_eq!(Status::of(None, false, true).state, State::Full);
        assert_eq!(Status::of(None, false, false).state, State::Recording);
        let line = serde_json::to_string(&Status::of(None, false, false)).unwrap();
        assert_eq!(line, r#"{"state":"recording"}"#);
    }
}
