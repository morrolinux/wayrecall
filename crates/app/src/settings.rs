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
use wayrecall_core::control::{Paths, State, Status};
use wayrecall_core::pack::Level;
use wayrecall_core::retention::Retention;
use wayrecall_core::settings::{AudioSource, Codec, Settings, INTERVAL};
use wayrecall_core::store::Store;

use crate::estimate;
use crate::prefs::Prefs;
use crate::ui::ACCENT;

pub(crate) const UNIT: &str = "wayrecall.service";

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Recorder,
    Screens,
    Audio,
    Keep,
    Storage,
    Keys,
    Shortcuts,
    Mcp,
}

/// How the service is, as systemd says.
#[derive(Clone, Default)]
struct Service {
    installed: bool,
    /// From every login.
    enabled: bool,
    active: bool,
    failed: bool,
    /// Whether it may reach the network, as a bucket needs.
    network: bool,
    /// Whether what is said can be written down.
    model: Option<bool>,
    /// The screens connected now.
    screens: Vec<Probed>,
    /// What the recorder says, if it runs.
    recording: Option<Status>,
}

/// A screen connected now, as the recorder finds it.
#[derive(Clone, Debug, PartialEq)]
pub struct Probed {
    pub name: String,
    pub pixels: Option<[u32; 2]>,
    /// What the monitor is called, if the compositor says.
    pub monitor: Option<String>,
}

impl Probed {
    /// Its connector, and its monitor if known.
    pub fn named(all: &[Probed]) -> Vec<(String, String)> {
        all.iter()
            .filter_map(|p| Some((p.name.clone(), p.monitor.clone()?)))
            .collect()
    }
}

/// Something that takes a while, done away from the window.
pub type Pending<T> = Arc<Mutex<Option<T>>>;

pub fn later<T: Send + 'static>(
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

pub fn take<T>(pending: &Option<Pending<T>>) -> Option<T> {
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
    /// What is being done to the service, and then how it went: what the
    /// recorder said, if anything.
    doing: Option<(String, Pending<Result<String, String>>)>,
    /// Where the recorder answers.
    control: Option<Paths>,
    /// The minutes offered, as typed.
    pause_text: String,
    forget_text: String,
    said: Option<String>,
    /// Screens seen in the archive, if it is open.
    seen: Vec<String>,
    /// How this app shows things: saved as soon as changed.
    prefs: Prefs,
    /// What the archive takes now.
    measuring: Option<Pending<(u64, u64)>>,
    /// What the archive takes on this PC, and with what is in the bucket.
    used: Option<u64>,
    used_in_all: Option<u64>,
    storage: crate::storage::Storage,
    keys: crate::keys::KeysTab,
    mcp: crate::mcp::McpTab,
}

impl Panel {
    pub fn new(
        ctx: &egui::Context,
        store: Store,
        archive: PathBuf,
        seen: Vec<String>,
        prefs: Prefs,
    ) -> Self {
        let mut problems = Vec::new();
        let settings = store.settings().unwrap_or_else(|e| {
            problems.push(format!("settings: {e:#}"));
            Settings::default()
        });
        let retention = store.retention().unwrap_or_else(|e| {
            problems.push(format!("keeping: {e:#}"));
            Retention::default()
        });
        let (storage, trouble) = crate::storage::Storage::new(ctx, store.clone());
        problems.extend(trouble);
        let (mcp, trouble) = crate::mcp::McpTab::new(store.clone(), recorder(), archive.clone());
        problems.extend(trouble);
        let problem = (!problems.is_empty()).then(|| problems.join("; "));
        let recorder = recorder();
        let folder = archive.clone();
        let measuring_store = store.clone();
        let measuring = Some(later(ctx, move || {
            // As under the search: what is in the bucket counts too.
            let here = estimate::on_disk(&folder);
            (here, here + estimate::in_bucket(&measuring_store))
        }));
        let keys = crate::keys::KeysTab::new(ctx, store.clone());
        let control = Paths::of(&store).ok();
        let mut panel = Self {
            control,
            pause_text: listed(&settings.pause_minutes),
            forget_text: listed(&settings.forget_minutes),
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
            prefs,
            measuring,
            used: None,
            used_in_all: None,
            storage,
            keys,
            mcp,
        };
        panel.look(ctx);
        panel
    }

    fn look(&mut self, ctx: &egui::Context) {
        let recorder = self.recorder.clone();
        let control = self.control.clone();
        self.looking = Some(later(ctx, move || {
            look(recorder.as_deref(), control.as_ref())
        }));
    }

    pub fn prefs(&self) -> &Prefs {
        &self.prefs
    }

    /// What the app is doing: whether the archive is open, and whether it is
    /// coming back from the bucket.
    pub fn set_app(&mut self, unlocked: bool, leaving: bool) {
        self.storage.unlocked = unlocked;
        self.storage.leaving = leaving;
    }

    /// Bringing the archive back, if just asked for.
    pub fn take_leave(&mut self) -> Option<crate::transfer::Leaving> {
        self.storage.take_leave().then(|| {
            crate::transfer::Leaving::new(
                self.store.clone(),
                self.recorder.clone(),
                self.archive.clone(),
                self.service.installed,
            )
        })
    }

    /// Whether security keys were added or removed since last asked.
    pub fn take_keys_changed(&mut self) -> bool {
        self.keys.take_changed()
    }

    /// The archive came back, or not.
    pub fn left(&mut self, ctx: &egui::Context) {
        self.storage.reload(ctx);
        self.look(ctx);
    }

    /// Whether it stays open.
    pub fn show(&mut self, ctx: &egui::Context) -> bool {
        if let Some(service) = take(&self.looking) {
            if self.prefs.learn(&Probed::named(&service.screens)) {
                self.prefs.save();
            }
            self.service = service;
            self.looking = None;
        }
        if let Some((here, all)) = take(&self.measuring) {
            self.used = Some(here);
            self.used_in_all = Some(all);
            self.measuring = None;
        }
        if let Some((what, pending)) = &self.doing {
            if let Some(done) = take(&Some(pending.clone())) {
                self.said = Some(match done {
                    Ok(said) if !said.is_empty() => said,
                    Ok(_) => format!("{what}: done"),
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
                    (Tab::Storage, "Storage"),
                    (Tab::Keys, "Keys"),
                    (Tab::Shortcuts, "Shortcuts"),
                    (Tab::Mcp, "MCP"),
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
                    Tab::Storage => self.storage.show(ui, self.used, self.service.installed),
                    Tab::Keys => self.keys.show(ui),
                    Tab::Shortcuts => self.shortcuts_tab(ui),
                    Tab::Mcp => self.mcp.show(ui),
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
                let recording = self.recording_changed();
                let changed = recording || self.mcp.changed() || self.minutes_changed();
                let note = if recording && self.service.active {
                    "Saving starts the recorder again with them."
                } else if recording {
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
        // Just connected to a bucket: installing the service again gives it
        // the network, and restarts it with the bucket.
        if std::mem::take(&mut self.storage.connected) && self.service.installed {
            if let Some(recorder) = self.recorder.clone() {
                let archive = self.archive.clone();
                let args = vec!["service".to_owned(), "install".to_owned()];
                let pending = later(ctx, move || {
                    wayrecall(&recorder, &archive, &args).map(|()| String::new())
                });
                self.said = None;
                self.doing = Some((
                    "Installing the recording service again, with network".into(),
                    pending,
                ));
            }
        }
        if modal.should_close() && self.doing.is_none() && !self.storage.busy() && !self.keys.busy()
        {
            open = false;
        }
        open
    }

    /// Whether what the recorder reads when it starts changed: MCP settings
    /// are not its, and the minutes offered are read when the menu opens.
    fn recording_changed(&self) -> bool {
        let mut offered = self.settings.clone();
        offered.pause_minutes.clone_from(&self.saved.pause_minutes);
        offered
            .forget_minutes
            .clone_from(&self.saved.forget_minutes);
        offered != self.saved || self.retention != self.kept || self.storage.changed()
    }

    fn minutes_changed(&self) -> bool {
        self.settings.pause_minutes != self.saved.pause_minutes
            || self.settings.forget_minutes != self.saved.forget_minutes
    }

    /// Whether all went well.
    fn save(&mut self, ctx: &egui::Context) -> bool {
        let restart = self.recording_changed() && self.service.active;
        let written = self
            .store
            .set_settings(&self.settings)
            .map_err(|e| format!("settings: {e:#}"))
            .and_then(|()| {
                self.store
                    .set_retention(&self.retention)
                    .map_err(|e| format!("keeping: {e:#}"))
            })
            .and_then(|()| self.storage.save())
            .and_then(|()| self.mcp.save());
        if let Err(e) = written {
            self.problem = Some(e);
            return false;
        }
        self.saved = self.settings.clone();
        self.kept = self.retention.clone();
        self.problem = None;
        if restart {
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
                if s.recording.is_some() || s.active {
                    ui.label("Now");
                    ui.label(describe(s.recording));
                    ui.end_row();
                }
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
        if s.installed && !s.network && self.storage.has_bucket() {
            ui.add_space(10.0);
            ui.colored_label(
                ui.visuals().warn_fg_color,
                "The archive goes to a bucket, but the service was installed without \
                 network: nothing is sent until it is installed again.",
            );
        }
        ui.add_space(14.0);
        let busy = self.doing.is_some();
        let mut asked = None;
        let mut asked_for: Option<(String, Vec<String>)> = None;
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
        ui.add_space(14.0);
        self.pause_and_forget(ui, &mut asked_for);
        let asked = asked
            .map(|(what, args): (&str, Vec<&str>)| {
                (
                    what.to_owned(),
                    args.into_iter().map(str::to_owned).collect(),
                )
            })
            .or(asked_for);
        if let (Some((what, args)), Some(recorder)) = (asked, self.recorder.clone()) {
            let archive = self.archive.clone();
            let pending = later(ui.ctx(), move || says(&recorder, &archive, &args));
            self.said = None;
            self.doing = Some((what, pending));
        }
    }

    /// As in the tray: at once, also while the recorder is stopped.
    fn pause_and_forget(&mut self, ui: &mut Ui, asked: &mut Option<(String, Vec<String>)>) {
        let paused = self
            .service
            .recording
            .is_some_and(|r| r.state == State::Paused);
        let ready = self.doing.is_none() && self.recorder.is_some();
        ui.add_enabled_ui(ready, |ui| {
            ui.horizontal(|ui| {
                let pause = if paused {
                    "Pause instead"
                } else {
                    "Pause recording"
                };
                ui.menu_button(pause, |ui| {
                    for m in &self.saved.pause_minutes {
                        if ui.button(format!("For {}", minutes(*m))).clicked() {
                            *asked = Some(("Pausing".into(), vec!["pause".into(), m.to_string()]));
                        }
                    }
                    if ui.button("Until resumed").clicked() {
                        *asked = Some(("Pausing".into(), vec!["pause".into()]));
                    }
                });
                if paused && ui.button("Resume recording").clicked() {
                    *asked = Some(("Resuming".into(), vec!["resume".into()]));
                }
                ui.menu_button("Forget", |ui| {
                    for m in &self.saved.forget_minutes {
                        let last = match m {
                            1 => "The last minute".into(),
                            60 => "The last hour".into(),
                            m => format!("The last {}", minutes(*m)),
                        };
                        if ui.button(last).clicked() {
                            *asked =
                                Some(("Forgetting".into(), vec!["forget".into(), m.to_string()]));
                        }
                    }
                });
            });
        });
        ui.add_space(10.0);
        egui::Grid::new("minutes")
            .num_columns(2)
            .spacing([18.0, 8.0])
            .show(ui, |ui| {
                for (label, text, minutes, longest) in [
                    (
                        "Minutes to pause",
                        &mut self.pause_text,
                        &mut self.settings.pause_minutes,
                        wayrecall_core::control::LONGEST_PAUSE_MINUTES,
                    ),
                    (
                        "Minutes to forget",
                        &mut self.forget_text,
                        &mut self.settings.forget_minutes,
                        wayrecall_core::control::LONGEST_FORGET_MINUTES,
                    ),
                ] {
                    ui.label(label);
                    ui.vertical(|ui| {
                        ui.add(egui::TextEdit::singleline(text).desired_width(160.0));
                        match minutes_typed(text).and_then(|m| offered(m, longest)) {
                            Ok(m) => *minutes = m,
                            Err(e) => {
                                ui.colored_label(ui.visuals().error_fg_color, e);
                            }
                        }
                    });
                    ui.end_row();
                }
            });
        ui.weak(
            "Also in the tray, where the desktop has one. Forgetting deletes whole time \
             slots, so also some time before, and what is already in the bucket if its key \
             allows. It cannot be undone.",
        );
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
                ui.label("Stored as");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.codec, Codec::Av1, "Video")
                        .on_hover_text("AV1: about a fifth of the space, text as sharp, colour a little softer");
                    ui.radio_value(&mut s.codec, Codec::Jpeg, "Pictures")
                        .on_hover_text("One JPEG each: sharper colour, about five times the space");
                });
                ui.end_row();
                ui.label("Quality");
                ui.add_enabled(
                    s.codec == Codec::Jpeg,
                    egui::Slider::new(&mut s.quality, 30..=100),
                )
                .on_hover_text("Of the JPEG pictures: higher is sharper, and larger")
                .on_disabled_hover_text("Video is stored at one quality, as sharp as JPEG at 85");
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
                    let connected: Vec<String> =
                        self.service.screens.iter().map(|p| p.name.clone()).collect();
                    let mut known = connected.clone();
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
                            let shown = self.prefs.label(name);
                            let mut label = match shown == *name {
                                true => name.clone(),
                                false => format!("{shown} ({name})"),
                            };
                            if !connected.contains(name) {
                                label += ", not connected now";
                            }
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
                ui.label("Called");
                ui.vertical(|ui| {
                    let mut by_monitor = self.prefs.by_monitor();
                    let example = self.prefs.monitors.iter().next();
                    let monitor = match example {
                        Some((screen, monitor)) => format!("By monitor, as {monitor} for {screen}"),
                        None => "By monitor, where the desktop tells".to_owned(),
                    };
                    let changed = ui.radio_value(&mut by_monitor, true, monitor).changed()
                        | ui
                            .radio_value(&mut by_monitor, false, "By connector, as DP-1")
                            .changed();
                    if changed {
                        self.prefs.monitor_names = Some(by_monitor);
                        self.prefs.save();
                    }
                    ui.weak("In this app, at once.");
                });
                ui.end_row();
            });
    }

    fn shortcuts_tab(&mut self, ui: &mut Ui) {
        ui.label(egui::RichText::new("In a scene").strong());
        ui.weak("The wheel over the lanes, with a key held. A key taken is swapped.");
        ui.add_space(4.0);
        egui::Grid::new("shortcuts")
            .num_columns(2)
            .spacing([24.0, 8.0])
            .show(ui, |ui| {
                use crate::prefs::WheelDoes;
                for (does, name, about) in [
                    (
                        WheelDoes::Zoom,
                        "More or less of the time",
                        "Around the pointer: out to see before and after the scene, \
                         in to see less.",
                    ),
                    (
                        WheelDoes::Pan,
                        "Earlier or later",
                        "As long as shown, through the day; the wheel sideways too, \
                         or the bar that shows near the bottom of the lanes.",
                    ),
                    (
                        WheelDoes::Jog,
                        "The moment, a little",
                        "As a jog wheel: the line moves with the wheel, and the time \
                         shown follows it.",
                    ),
                ] {
                    ui.label(name);
                    ui.vertical(|ui| {
                        let mut keys = self.prefs.wheel_keys();
                        if let Some(key) = modifier(ui, keys.get(does)) {
                            keys.set(does, key);
                            self.prefs.set_wheel_keys(keys);
                            self.prefs.save();
                        }
                        ui.weak(about);
                    });
                    ui.end_row();
                }
                for (keys, what) in [
                    ("Space", "Play or pause"),
                    ("A", "Faster, twice each time"),
                    ("← →", "The picture before, the next one"),
                    (
                        "Enter, Shift+Enter",
                        "In the search: where the words are next, before",
                    ),
                    ("Esc", "All screens again, then out of the scene"),
                    (
                        "Wheel on a screen alone",
                        "Magnify; with Ctrl up and down, with Shift sideways",
                    ),
                ] {
                    ui.monospace(keys);
                    ui.label(what);
                    ui.end_row();
                }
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

    /// Width and height of the screens that would be recorded: those
    /// chosen, or else all those connected, or seen; of a common size when
    /// not known.
    fn recorded(&self) -> Vec<[u32; 2]> {
        const COMMON: [u32; 2] = [1920, 1080];
        let connected = &self.service.screens;
        let pixels = |name: &String| {
            connected
                .iter()
                .find(|p| p.name == *name)
                .and_then(|p| p.pixels)
                .unwrap_or(COMMON)
        };
        if !self.settings.screens.is_empty() {
            return self.settings.screens.iter().map(pixels).collect();
        }
        if !connected.is_empty() {
            return connected
                .iter()
                .map(|p| p.pixels.unwrap_or(COMMON))
                .collect();
        }
        match self.seen.len() {
            0 => vec![COMMON],
            n => vec![COMMON; n],
        }
    }

    fn keep_tab(&mut self, ui: &mut Ui) {
        let screens = self.recorded();
        let mut hours = self.prefs.hours();
        let estimate = estimate::estimate(&estimate::Input {
            settings: &self.settings,
            retention: &self.retention,
            screens: &screens,
            hours_a_day: f64::from(hours),
        });
        let of = |level| {
            estimate
                .levels
                .iter()
                .find(|(l, _)| *l == level)
                .map(|(_, r)| *r)
                .unwrap_or_default()
        };
        egui::Grid::new("keep")
            .num_columns(4)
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
                    ui.weak(estimate::range(of(level)));
                    ui.end_row();
                    days = (!forever).then_some(n);
                    // Only days of one or more: always accepted.
                    let _ = self.retention.set(level, days);
                }
            });
        ui.add_space(14.0);
        ui.separator();
        ui.add_space(6.0);
        egui::Grid::new("estimate")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("Space it takes");
                let mut total = RichText::new(estimate::range(estimate.total)).strong();
                if estimate.forever {
                    total = RichText::new(format!(
                        "{} for each year, and growing",
                        estimate::range(estimate.total)
                    ))
                    .strong();
                }
                let n = screens.len();
                ui.label(total).on_hover_text(format!(
                    "Estimated for {n} screen{} and {} audio track{}, as the settings say. \
                     The least is for a quiet use, mostly reading; the most for screens that \
                     change all the time, and sound all day. The search index is not counted.",
                    if n == 1 { "" } else { "s" },
                    self.settings.audio.len(),
                    if self.settings.audio.len() == 1 {
                        ""
                    } else {
                        "s"
                    },
                ));
                ui.end_row();
                ui.label("At the PC");
                let response = ui.add(
                    egui::DragValue::new(&mut hours)
                        .range(0.5..=24.0)
                        .speed(0.1)
                        .max_decimals(1)
                        .suffix(" hours a day"),
                );
                if response.changed() {
                    self.prefs.hours = Some(hours);
                }
                // Once, not at each step of a drag.
                if response.drag_stopped() || response.lost_focus() {
                    self.prefs.save();
                }
                ui.end_row();
                ui.label("Now");
                match self.used_in_all {
                    Some(used) => ui.label(estimate::size(used as f64)),
                    None => ui.weak("…"),
                };
                ui.end_row();
            });
        ui.add_space(10.0);
        ui.weak(
            "Text is the index of everything else, so nothing is kept longer than text. \
             What is past its time is deleted by the recorder while it runs.",
        );
    }
}

/// Where the recorder is: where it is installed, or else wherever it is found.
pub(crate) fn recorder() -> Option<PathBuf> {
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

fn look(recorder: Option<&Path>, control: Option<&Paths>) -> Service {
    let ask = |what: &str| {
        Command::new("systemctl")
            .args(["--user", what, UNIT])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .unwrap_or_default()
    };
    let enabled = ask("is-enabled");
    let active = ask("is-active");
    let families = Command::new("systemctl")
        .args(["--user", "show", "-P", "RestrictAddressFamilies", UNIT])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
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
    let screens = quiet(&["probe"])
        .map(|o| probed(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    Service {
        installed: !enabled.is_empty() && enabled != "not-found",
        enabled: enabled == "enabled",
        active: active == "active" || active == "activating",
        failed: active == "failed",
        network: families.contains("AF_INET"),
        model,
        screens,
        // Not running, a pause still holds for when it starts.
        recording: control.and_then(|c| {
            c.ask().ok().flatten().or_else(|| {
                c.pause_now(crate::times::now_ms()).map(|p| Status {
                    state: State::Paused,
                    until_ms: p.until_ms,
                })
            })
        }),
    }
}

/// The screens connected now, as the recorder finds them.
pub fn probe() -> Vec<Probed> {
    let Some(recorder) = recorder() else {
        return Vec::new();
    };
    Command::new(recorder)
        .arg("probe")
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| probed(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default()
}

/// "  NAME at X,Y size WxH named MONITOR" under "outputs:"; older recorders
/// stop after the place.
fn probed(out: &str) -> Vec<Probed> {
    out.lines()
        .filter(|l| l.starts_with("  ") && l.contains(" at "))
        .filter_map(|l| {
            let (name, rest) = l.trim().split_once(" at ")?;
            let (rest, monitor) = match rest.split_once(" named ") {
                Some((rest, monitor)) => (rest, Some(wayrecall_view::printable(monitor.trim()))),
                None => (rest, None),
            };
            let pixels = rest.split_once(" size ").and_then(|(_, size)| {
                let (w, h) = size.trim().split_once('x')?;
                Some([w.parse().ok()?, h.parse().ok()?])
            });
            Some(Probed {
                name: name.to_owned(),
                pixels,
                monitor: monitor.filter(|m| !m.is_empty()),
            })
        })
        .collect()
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

/// The recorder's own command, on this archive: the last line it printed.
fn says(recorder: &Path, archive: &Path, args: &[String]) -> Result<String, String> {
    let out = Command::new(recorder)
        .arg("--archive")
        .arg(archive)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", recorder.display()))?;
    if out.status.success() {
        let said = String::from_utf8_lossy(&out.stdout);
        return Ok(said.lines().last().unwrap_or_default().trim().to_owned());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(said.lines().last().unwrap_or("failed").trim().to_owned())
}

/// "5, 30, 60"
fn listed(minutes: &[u32]) -> String {
    minutes
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Minutes as typed, checked as the settings check them.
fn minutes_typed(text: &str) -> Result<Vec<u32>, String> {
    text.split([',', ' '])
        .filter(|w| !w.is_empty())
        .map(|w| {
            w.parse::<u32>()
                .map_err(|_| format!("\u{201c}{w}\u{201d} is not minutes"))
        })
        .collect()
}

/// Up to five, each once, shortest first.
fn offered(mut minutes: Vec<u32>, longest: u32) -> Result<Vec<u32>, String> {
    minutes.sort_unstable();
    minutes.dedup();
    if minutes.is_empty() || minutes.len() > wayrecall_core::settings::OFFERED {
        return Err(format!(
            "1 to {} choices",
            wayrecall_core::settings::OFFERED
        ));
    }
    if minutes.iter().any(|m| !(1..=longest).contains(m)) {
        return Err(format!("from 1 to {longest} minutes"));
    }
    Ok(minutes)
}

/// "5 minutes", "1 hour".
fn minutes(m: u32) -> String {
    match m {
        1 => "1 minute".into(),
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

fn describe(status: Option<Status>) -> String {
    let Some(status) = status else {
        return "Not running".into();
    };
    match (status.state, status.until_ms) {
        (State::Recording, _) => "Recording".into(),
        (State::Paused, Some(ms)) => format!("Paused until {}", crate::times::clock(ms)),
        (State::Paused, None) => "Paused until resumed".into(),
        (State::Locked, _) => "Paused while the screen is locked".into(),
        (State::Full, _) => "Paused until the bucket takes what waits".into(),
    }
}

/// The recorder's own command, on this archive.
pub(crate) fn wayrecall(recorder: &Path, archive: &Path, args: &[String]) -> Result<(), String> {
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
/// A key to hold with the wheel over the lanes: the one chosen, if changed.
/// One taken by something else goes to what had this one.
fn modifier(ui: &mut Ui, now: crate::prefs::Modifier) -> Option<crate::prefs::Modifier> {
    let mut chosen = None;
    ui.horizontal(|ui| {
        for k in crate::prefs::Modifier::ALL {
            if ui.radio(now == k, format!("{}+wheel", k.name())).clicked() && k != now {
                chosen = Some(k);
            }
        }
    });
    chosen
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minutes_as_typed() {
        let check = |text: &str| minutes_typed(text).and_then(|m| offered(m, 1440));
        assert_eq!(check("5, 30, 60"), Ok(vec![5, 30, 60]));
        assert_eq!(check("60 5,30 5"), Ok(vec![5, 30, 60]));
        assert!(check("").is_err());
        assert!(check("5, x").is_err());
        assert!(check("0").is_err());
        assert!(check("1441").is_err());
        assert!(check("1 2 3 4 5 6").is_err());
        assert_eq!(listed(&[5, 30]), "5, 30");
        assert_eq!(minutes(120), "2 hours");
    }

    #[test]
    fn reads_what_the_recorder_finds() {
        let out = "outputs:\n  DP-1 at 1920,864 size 2560x1440 named Samsung LS24AG32x\n  \
                   HDMI-A-1 at 0,0\next-image-copy-capture: no\n";
        assert_eq!(
            probed(out),
            [
                Probed {
                    name: "DP-1".into(),
                    pixels: Some([2560, 1440]),
                    monitor: Some("Samsung LS24AG32x".into()),
                },
                Probed {
                    name: "HDMI-A-1".into(),
                    pixels: None,
                    monitor: None,
                },
            ]
        );
    }
}
