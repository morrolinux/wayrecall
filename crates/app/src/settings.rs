//! How this PC records, and the recorder as a service: changed here as with
//! `wayrecall settings` and `wayrecall service`. Nothing here needs the
//! passphrase, as the files do not: they are not encrypted.
//!
//! The recorder is a program of its own; it is run for what only it does,
//! and systemctl for how the service is.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText, Ui};
use wayrecall_core::pack::Level;
use wayrecall_core::retention::Retention;
use wayrecall_core::settings::{AudioSource, Settings, INTERVAL};
use wayrecall_core::store::Store;

use crate::ui::ACCENT;

const UNIT: &str = "wayrecall.service";

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Recorder,
    Screens,
    Audio,
    Keep,
}

/// How the service is, as systemd says.
#[derive(Clone, Default)]
struct Service {
    installed: bool,
    /// From every login.
    enabled: bool,
    active: bool,
    failed: bool,
    /// Whether what is said can be written down.
    model: Option<bool>,
    /// The screens connected now.
    screens: Vec<String>,
}

/// Something that takes a while, done away from the window.
type Pending<T> = Arc<Mutex<Option<T>>>;

fn later<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> T + Send + 'static,
) -> Pending<T> {
    let slot: Pending<T> = Arc::default();
    let (to, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        let done = work();
        *to.lock().unwrap_or_else(|e| e.into_inner()) = Some(done);
        ctx.request_repaint();
    });
    slot
}

fn take<T>(pending: &Option<Pending<T>>) -> Option<T> {
    pending
        .as_ref()
        .and_then(|p| p.lock().unwrap_or_else(|e| e.into_inner()).take())
}

pub struct Panel {
    tab: Tab,
    store: Store,
    archive: PathBuf,
    recorder: Option<PathBuf>,
    saved: Settings,
    settings: Settings,
    kept: Retention,
    retention: Retention,
    /// What could not be read or written.
    problem: Option<String>,
    service: Service,
    looking: Option<Pending<Service>>,
    /// What is being done to the service, and then how it went.
    doing: Option<(String, Pending<Result<(), String>>)>,
    said: Option<String>,
    /// Screens seen in the archive, if it is open.
    seen: Vec<String>,
}

impl Panel {
    pub fn new(ctx: &egui::Context, store: Store, archive: PathBuf, seen: Vec<String>) -> Self {
        let mut problems = Vec::new();
        let settings = store.settings().unwrap_or_else(|e| {
            problems.push(format!("settings: {e:#}"));
            Settings::default()
        });
        let retention = store.retention().unwrap_or_else(|e| {
            problems.push(format!("keeping: {e:#}"));
            Retention::default()
        });
        let problem = (!problems.is_empty()).then(|| problems.join("; "));
        let recorder = recorder();
        let mut panel = Self {
            tab: Tab::Recorder,
            store,
            archive,
            recorder,
            saved: settings.clone(),
            settings,
            kept: retention.clone(),
            retention,
            problem,
            service: Service::default(),
            looking: None,
            doing: None,
            said: None,
            seen,
        };
        panel.look(ctx);
        panel
    }

    fn look(&mut self, ctx: &egui::Context) {
        let recorder = self.recorder.clone();
        self.looking = Some(later(ctx, move || look(recorder.as_deref())));
    }

    /// Whether it stays open.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if let Some(service) = take(&self.looking) {
            self.service = service;
            self.looking = None;
        }
        if let Some((what, pending)) = &self.doing {
            if let Some(done) = take(&Some(pending.clone())) {
                self.said = Some(match done {
                    Ok(()) => format!("{what}: done"),
                    Err(e) => format!("{what}: {e}"),
                });
                self.doing = None;
                self.look(ctx);
            }
        }
        let mut open = true;
        let modal = egui::Modal::new(egui::Id::unique("settings")).show(ctx, |ui| {
            ui.set_width(600.0);
            ui.horizontal(|ui| {
                ui.heading("Settings");
                ui.add_space(16.0);
                for (tab, name) in [
                    (Tab::Recorder, "Recorder"),
                    (Tab::Screens, "Screens"),
                    (Tab::Audio, "Audio"),
                    (Tab::Keep, "Keep"),
                ] {
                    ui.selectable_value(&mut self.tab, tab, name);
                }
            });
            ui.separator();
            ui.add_space(6.0);
            egui::Frame::new().show(ui, |ui| {
                ui.set_min_height(300.0);
                match self.tab {
                    Tab::Recorder => self.recorder_tab(ui),
                    Tab::Screens => self.screens_tab(ui),
                    Tab::Audio => self.audio_tab(ui),
                    Tab::Keep => self.keep_tab(ui),
                }
            });
            ui.separator();
            if let Some(problem) = &self.problem {
                ui.colored_label(ui.visuals().error_fg_color, problem);
            }
            if let Some(said) = &self.said {
                ui.weak(said);
            }
            ui.horizontal(|ui| {
                let changed = self.settings != self.saved || self.retention != self.kept;
                let note = if changed && self.service.active {
                    "Saving starts the recorder again with them."
                } else if changed {
                    "The recorder reads them when it starts."
                } else {
                    ""
                };
                ui.weak(note);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let save = egui::Button::new(RichText::new("Save").color(Color32::BLACK))
                        .fill(ACCENT)
                        .min_size(egui::vec2(80.0, 28.0));
                    if ui.add_enabled(changed, save).clicked() && self.save(ctx) {
                        open = false;
                    }
                    let close = if changed { "Cancel" } else { "Close" };
                    if ui.button(close).clicked() {
                        open = false;
                    }
                });
            });
        });
        if modal.should_close() && self.doing.is_none() {
            open = false;
        }
        open
    }

    /// Whether all went well.
    fn save(&mut self, ctx: &egui::Context) -> bool {
        let written = self
            .store
            .set_settings(&self.settings)
            .map_err(|e| format!("settings: {e:#}"))
            .and_then(|()| {
                self.store
                    .set_retention(&self.retention)
                    .map_err(|e| format!("keeping: {e:#}"))
            });
        if let Err(e) = written {
            self.problem = Some(e);
            return false;
        }
        self.saved = self.settings.clone();
        self.kept = self.retention.clone();
        self.problem = None;
        if self.service.active {
            // In the background: it outlives this panel.
            later(ctx, || systemctl(&["restart", UNIT]));
        }
        true
    }

    fn recorder_tab(&mut self, ui: &mut Ui) {
        let s = &self.service;
        let (state, color) = if self.looking.is_some() && !s.installed {
            ("Looking…", ui.visuals().weak_text_color())
        } else if !s.installed {
            (
                "Not installed: nothing is recorded in the background",
                ui.visuals().weak_text_color(),
            )
        } else if s.active {
            ("Recording", Color32::from_rgb(110, 200, 120))
        } else if s.failed {
            ("Stopped on an error", ui.visuals().error_fg_color)
        } else {
            ("Stopped", ui.visuals().warn_fg_color)
        };
        egui::Grid::new("recorder")
            .num_columns(2)
            .spacing([18.0, 12.0])
            .show(ui, |ui| {
                ui.label("Service");
                ui.colored_label(color, state);
                ui.end_row();
                if s.installed {
                    ui.label("At login");
                    ui.label(if s.enabled {
                        "Starts by itself"
                    } else {
                        "Does not start"
                    });
                    ui.end_row();
                }
                ui.label("Archive");
                ui.monospace(self.archive.display().to_string());
                ui.end_row();
                ui.label("Recorder");
                match &self.recorder {
                    Some(path) => ui.monospace(path.display().to_string()),
                    None => ui.colored_label(
                        ui.visuals().error_fg_color,
                        "wayrecall is not in ~/.local/bin nor in PATH",
                    ),
                };
                ui.end_row();
            });
        ui.add_space(14.0);
        let busy = self.doing.is_some();
        let mut asked = None;
        ui.horizontal(|ui| {
            ui.add_enabled_ui(!busy && self.recorder.is_some(), |ui| {
                if !s.installed {
                    if ui.button("Install").clicked() {
                        asked = Some(("Installing", vec!["service", "install"]));
                    }
                } else {
                    if s.active {
                        if ui.button("Stop").clicked() {
                            asked = Some(("Stopping", vec!["service", "stop"]));
                        }
                    } else if ui.button("Start").clicked() {
                        asked = Some(("Starting", vec!["service", "start"]));
                    }
                    if ui.button("Install again").clicked() {
                        asked = Some(("Installing", vec!["service", "install"]));
                    }
                    if ui.button("Remove").clicked() {
                        asked = Some(("Removing", vec!["service", "remove"]));
                    }
                }
            });
            if busy {
                ui.spinner();
            }
        });
        ui.add_space(10.0);
        ui.weak(
            "Installed, it records from every login, as these settings say. When it starts, \
             the desktop may ask whether the screens can be shared. Removing it keeps the archive.",
        );
        if let (Some((what, args)), Some(recorder)) = (asked, self.recorder.clone()) {
            let archive = self.archive.clone();
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let pending = later(ui.ctx(), move || wayrecall(&recorder, &archive, &args));
            self.said = None;
            self.doing = Some((what.to_owned(), pending));
        }
    }

    fn screens_tab(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        egui::Grid::new("screens")
            .num_columns(2)
            .spacing([18.0, 14.0])
            .show(ui, |ui| {
                ui.label("Every");
                ui.add(
                    egui::DragValue::new(&mut s.interval_seconds)
                        .range(INTERVAL)
                        .speed(0.1)
                        .max_decimals(2)
                        .suffix(" s"),
                )
                .on_hover_text("Seconds between screenshots. A screen that did not change is not stored again.");
                ui.end_row();
                ui.label("Quality");
                ui.add(egui::Slider::new(&mut s.quality, 30..=100))
                    .on_hover_text("Of the JPEG pictures: higher is sharper, and larger");
                ui.end_row();
                ui.label("Text");
                ui.checkbox(&mut s.ocr, "Read the text on the screens")
                    .on_hover_text("Without it, what is recorded cannot be searched");
                ui.end_row();
                ui.label("Readable after");
                egui::ComboBox::from_id_salt("slot")
                    .selected_text(format!("{} minutes", s.slot_minutes))
                    .show_ui(ui, |ui| {
                        for minutes in [1, 2, 5, 10] {
                            ui.selectable_value(&mut s.slot_minutes, minutes, format!("{minutes} minutes"));
                        }
                    })
                    .response
                    .on_hover_text("What is being recorded can be read once this time is over");
                ui.end_row();
                ui.label("Screens");
                ui.vertical(|ui| {
                    let mut all = s.screens.is_empty();
                    if ui.radio_value(&mut all, true, "All of them").clicked() {
                        s.screens.clear();
                    }
                    let mut known: Vec<String> = self.service.screens.clone();
                    known.extend(self.seen.iter().cloned());
                    known.extend(s.screens.iter().cloned());
                    known.sort();
                    known.dedup();
                    let some = ui
                        .add_enabled(!known.is_empty(), egui::RadioButton::new(!all, "Only these"))
                        .clicked();
                    if some && all {
                        s.screens = known.first().cloned().into_iter().collect();
                    }
                    if !s.screens.is_empty() {
                        for name in &known {
                            let mut on = s.screens.contains(name);
                            let connected = self.service.screens.contains(name);
                            let label = if connected {
                                name.clone()
                            } else {
                                format!("{name} (not connected now)")
                            };
                            // One at least.
                            let last = on && s.screens.len() == 1;
                            let response =
                                ui.add_enabled(!last, egui::Checkbox::new(&mut on, label));
                            if response.changed() {
                                if on {
                                    s.screens.push(name.clone());
                                } else {
                                    s.screens.retain(|n| n != name);
                                }
                            }
                        }
                    }
                });
                ui.end_row();
            });
    }

    fn audio_tab(&mut self, ui: &mut Ui) {
        let s = &mut self.settings;
        egui::Grid::new("audio")
            .num_columns(2)
            .spacing([18.0, 14.0])
            .show(ui, |ui| {
                ui.label("Record");
                ui.vertical(|ui| {
                    for (source, name) in [
                        (AudioSource::Mic, "The microphone"),
                        (AudioSource::System, "What the PC plays"),
                    ] {
                        let mut on = s.audio.contains(&source);
                        if ui.checkbox(&mut on, name).changed() {
                            if on {
                                s.audio.push(source);
                                s.audio.sort();
                            } else {
                                s.audio.retain(|a| *a != source);
                            }
                        }
                    }
                });
                ui.end_row();
                ui.label("Words");
                ui.add_enabled(
                    !s.audio.is_empty(),
                    egui::Checkbox::new(&mut s.transcription, "Write down what is said"),
                )
                .on_hover_text("On this PC, with the speech model: so that it can be searched");
                ui.end_row();
                ui.label("Speech model");
                match self.service.model {
                    Some(true) => ui.label("Installed"),
                    Some(false) => ui.colored_label(
                        ui.visuals().warn_fg_color,
                        "Not installed: `wayrecall speech download` installs it (670 MB)",
                    ),
                    None => ui.weak("…"),
                };
                ui.end_row();
            });
        ui.add_space(14.0);
        if !s.audio.is_empty() {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "Other people are recorded too: whoever is heard in the room, or in a call.",
            );
        }
        ui.weak(
            "While audio is recorded the desktop says so when recording starts. \
             `wayrecall audio off` pauses it until the next login.",
        );
    }

    fn keep_tab(&mut self, ui: &mut Ui) {
        egui::Grid::new("keep")
            .num_columns(3)
            .spacing([18.0, 12.0])
            .show(ui, |ui| {
                for level in Level::ALL {
                    let name = match level {
                        Level::Full => "Full pictures",
                        Level::Thin => "Reduced pictures",
                        Level::Audio => "Audio",
                        Level::Text => "Text",
                    };
                    ui.label(name);
                    let mut days = self.retention.days(level);
                    let mut forever = days.is_none();
                    let mut n = days.unwrap_or(30);
                    ui.add_enabled(
                        !forever,
                        egui::DragValue::new(&mut n).range(1..=3650).suffix(" days"),
                    );
                    ui.checkbox(&mut forever, "Forever");
                    ui.end_row();
                    days = (!forever).then_some(n);
                    // Only days of one or more: always accepted.
                    let _ = self.retention.set(level, days);
                }
            });
        ui.add_space(14.0);
        ui.weak(
            "Text is the index of everything else, so nothing is kept longer than text. \
             What is past its time is deleted by the recorder while it runs.",
        );
    }
}

/// Where the recorder is: where it is installed, or else wherever it is found.
fn recorder() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let installed = home.map(|h| h.join(".local/bin/wayrecall"));
    let in_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join("wayrecall"));
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("wayrecall")));
    installed
        .into_iter()
        .chain(in_path)
        .chain(beside)
        .find(|p| p.is_file())
}

fn look(recorder: Option<&Path>) -> Service {
    let ask = |what: &str| {
        Command::new("systemctl")
            .args(["--user", what, UNIT])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let enabled = ask("is-enabled");
    let active = ask("is-active");
    let quiet = |args: &[&str]| {
        recorder.and_then(|r| {
            Command::new(r)
                .args(args)
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
        })
    };
    let model = quiet(&["speech", "status"]).map(|o| o.status.success());
    // "  NAME at X,Y" under "outputs:".
    let screens = quiet(&["probe"])
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .filter(|l| l.starts_with("  ") && l.contains(" at "))
                .filter_map(|l| l.trim().split(" at ").next().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Service {
        installed: !enabled.is_empty() && enabled != "not-found",
        enabled: enabled == "enabled",
        active: active == "active" || active == "activating",
        failed: active == "failed",
        model,
        screens,
    }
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
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// The recorder's own command, on this archive.
fn wayrecall(recorder: &Path, archive: &Path, args: &[String]) -> Result<(), String> {
    let out = Command::new(recorder)
        .arg("--archive")
        .arg(archive)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", recorder.display()))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.lines().last().unwrap_or("failed").trim().to_owned())
}

/// A gear, for the settings.
pub fn gear(p: &egui::Painter, r: egui::Rect, c: Color32) {
    let center = r.center();
    let outer = r.width() / 2.0;
    let teeth = 8;
    let points: Vec<egui::Pos2> = (0..teeth * 4)
        .map(|i| {
            let a = std::f32::consts::TAU * (i as f32 - 0.5) / (teeth * 4) as f32;
            // Out on two steps of four, in on the others.
            let radius = if (i % 4) < 2 { outer } else { outer * 0.72 };
            center + egui::vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    p.add(egui::Shape::closed_line(points, egui::Stroke::new(1.4, c)));
    p.circle_stroke(center, outer * 0.32, egui::Stroke::new(1.4, c));
}
