//! What moves between this PC and the bucket, shown under the search: the
//! recorder sending, as its files say, and the archive coming back here.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Ui};
use wayrecall_core::remote::{self, Back, Bucket};
use wayrecall_core::store::Store;

use crate::estimate::size;
use crate::settings::{later, take, Pending};

/// Looked at this often while something waits to be sent.
const LOOK: Duration = Duration::from_secs(2);
/// Shown from this much waiting: what one slot closes is sent in moments.
const SHOWN_BYTES: u64 = 64 << 20;
const SHOWN_PACKS: usize = 30;
/// Said when nothing was sent for this long while packs wait.
const STILL: Duration = Duration::from_secs(120);

/// Bringing the archive back from the bucket, on a thread of its own: it
/// goes on when the app locks.
pub struct Leaving {
    store: Store,
    /// The recorder's program, to install the service again.
    recorder: Option<PathBuf>,
    archive: PathBuf,
    /// The service was installed: it is stopped, then installed again.
    installed: bool,
    stage: Mutex<Stage>,
    done: Mutex<Option<Result<String, String>>>,
}

#[derive(Clone, Copy)]
enum Stage {
    Stopping,
    Moving(Back),
    Restarting,
}

impl Leaving {
    pub fn new(store: Store, recorder: Option<PathBuf>, archive: PathBuf, installed: bool) -> Self {
        Self {
            store,
            recorder,
            archive,
            installed,
            stage: Mutex::new(Stage::Stopping),
            done: Mutex::new(None),
        }
    }

    fn set(&self, stage: Stage) {
        *self.stage.lock().unwrap_or_else(|e| e.into_inner()) = stage;
    }

    /// Stops the service, brings everything back, and starts the service
    /// again without network, whatever happened: recording goes on.
    pub fn run(self: Arc<Self>, read: &dyn Bucket, write: &dyn Bucket, ctx: &egui::Context) {
        let outcome = (|| {
            if self.installed {
                // Left behind if the app dies before the service starts again.
                std::fs::write(mark(&self.archive), b"").map_err(|e| format!("{}: {e}", MARK))?;
                systemctl(&["stop", crate::settings::UNIT])?;
            }
            let report = |back: Back| {
                self.set(Stage::Moving(back));
                ctx.request_repaint();
            };
            let left =
                remote::leave(&self.store, read, write, &report).map_err(|e| format!("{e:#}"))?;
            let mut said = format!(
                "The archive is on this PC only again: {} packs ({}) brought back, \
                 and the bucket emptied.",
                left.fetched,
                size(left.bytes as f64)
            );
            if left.missing > 0 {
                said += &format!(
                    " {} packs were in neither place: deleted here before they were sent.",
                    left.missing
                );
            }
            if left.left_behind > 0 {
                said += &format!(
                    " {} objects in the bucket matched nothing here and were left there.",
                    left.left_behind
                );
            }
            Ok(said)
        })();
        let mut outcome = outcome;
        if self.installed {
            self.set(Stage::Restarting);
            ctx.request_repaint();
            if let Err(e) = restart(self.recorder.as_deref(), &self.archive) {
                let note = format!("the recording service could not start again: {e}");
                outcome = match outcome {
                    Ok(said) => Err(format!("{said} But {note}")),
                    Err(was) => Err(format!("{was}; and {note}")),
                };
            }
        }
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(outcome);
        ctx.request_repaint();
    }

    /// How it went, once.
    pub fn finished(&self) -> Option<Result<String, String>> {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn show(&self, ui: &mut Ui, width: f32) {
        let stage = *self.stage.lock().unwrap_or_else(|e| e.into_inner());
        let (part, text) = match stage {
            Stage::Stopping => (
                0.0,
                "Stopping the recorder, to bring the archive back".to_owned(),
            ),
            Stage::Moving(b) if b.to_delete == 0 => (
                fraction(b.bytes, b.to_bytes),
                format!(
                    "Bringing the archive back from the bucket: {} of {} packs, {} of {}",
                    b.fetched,
                    b.to_fetch,
                    size(b.bytes as f64),
                    size(b.to_bytes as f64)
                ),
            ),
            Stage::Moving(b) => (
                fraction(b.deleted as u64, b.to_delete as u64),
                format!(
                    "Emptying the bucket: {} of {} objects",
                    b.deleted, b.to_delete
                ),
            ),
            Stage::Restarting => (
                1.0,
                "Starting the recorder again, without network".to_owned(),
            ),
        };
        bar(ui, width, part, text);
    }
}

/// In the archive's folder while the service is stopped to bring the
/// archive back.
const MARK: &str = "leaving";

fn mark(archive: &Path) -> PathBuf {
    archive.join(MARK)
}

/// Installs the service again, as the bucket now says, and starts it; then
/// the mark goes.
fn restart(recorder: Option<&Path>, archive: &Path) -> Result<(), String> {
    let recorder = recorder.ok_or("the recorder's program was not found")?;
    crate::settings::wayrecall(
        recorder,
        archive,
        &["service".to_owned(), "install".to_owned()],
    )?;
    match std::fs::remove_file(mark(archive)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{MARK}: {e}")),
        _ => Ok(()),
    }
}

/// When the app opens: if it closed while bringing the archive back, the
/// service it stopped is started again. Nothing otherwise.
pub fn resume(archive: &Path) -> Option<Result<String, String>> {
    if !mark(archive).exists() {
        return None;
    }
    let recorder = crate::settings::recorder();
    Some(match restart(recorder.as_deref(), archive) {
        Ok(()) => Ok(
            "The app closed while the archive came back from the bucket: the \
                      recording service, stopped then, was started again. Choose \"on this \
                      PC only\" again to finish, if it did not."
                .to_owned(),
        ),
        Err(e) => Err(format!(
            "The app closed while the archive came back, with the recording service \
             stopped, and it could not start again: {e}"
        )),
    })
}

/// What the recorder has still to send: packs closed and waiting.
#[derive(Clone, Copy, Default)]
struct Waiting {
    packs: usize,
    bytes: u64,
    last_ms: Option<u64>,
}

/// None without a bucket.
fn waiting(store: &Store, archive: &Path) -> Option<Waiting> {
    store.storage().ok().flatten()?;
    let mut w = Waiting {
        last_ms: store.upload_state().ok().and_then(|s| s.last_ms),
        ..Waiting::default()
    };
    for entry in std::fs::read_dir(archive.join("packs")).ok()?.flatten() {
        if entry.path().extension().is_some_and(|e| e == "pack") {
            w.packs += 1;
            w.bytes += entry.metadata().map_or(0, |m| m.len());
        }
    }
    Some(w)
}

/// The recorder sending, followed from its files.
#[derive(Default)]
pub struct Sending {
    looking: Option<Pending<Option<Waiting>>>,
    looked: Option<Instant>,
    now: Option<Waiting>,
    /// The most that waited since the bar showed.
    most: u64,
}

impl Sending {
    pub fn look(&mut self, ctx: &egui::Context, store: &Store, archive: &Path) {
        if let Some(now) = take(&self.looking) {
            self.looking = None;
            self.now = now;
        }
        let due = self.looked.is_none_or(|at| at.elapsed() >= LOOK);
        if due && self.looking.is_none() {
            let (store, archive) = (store.clone(), archive.to_owned());
            self.looking = Some(later(ctx, move || waiting(&store, &archive)));
            self.looked = Some(Instant::now());
        }
        // Without a bucket, looked at as the app repaints anyway.
        if self.now.is_some() {
            ctx.request_repaint_after(LOOK);
        }
    }

    pub fn show(&mut self, ui: &mut Ui, width: f32) {
        let Some(w) = self
            .now
            .filter(|w| w.bytes >= SHOWN_BYTES || w.packs >= SHOWN_PACKS)
        else {
            self.most = 0;
            return;
        };
        self.most = self.most.max(w.bytes);
        let mut text = format!(
            "Sending to the bucket: {} packs, {} left of {}",
            w.packs,
            size(w.bytes as f64),
            size(self.most as f64)
        );
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        let still = w
            .last_ms
            .map(|ms| Duration::from_millis(now.saturating_sub(ms)));
        if still.is_none_or(|s| s >= STILL) {
            text += &match still {
                Some(s) => format!(" · nothing sent for {} min", s.as_secs() / 60),
                None => " · nothing sent yet".to_owned(),
            };
        }
        bar(ui, width, fraction(self.most - w.bytes, self.most), text);
    }
}

fn fraction(done: u64, of: u64) -> f32 {
    if of == 0 {
        0.0
    } else {
        (done as f64 / of as f64).clamp(0.0, 1.0) as f32
    }
}

fn bar(ui: &mut Ui, width: f32, part: f32, text: String) {
    ui.add_space(4.0);
    ui.vertical_centered(|ui| {
        ui.add(
            egui::ProgressBar::new(part)
                .desired_width(width)
                .desired_height(6.0)
                .corner_radius(3.0),
        );
        ui.weak(text);
    });
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|e| format!("systemctl: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "systemctl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}
