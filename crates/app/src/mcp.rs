//! What an MCP client may see: of which time, and with what hidden. As
//! `wayrecall redact`; needs no passphrase, as passwords given are encrypted
//! to the account's public key. The server is `wayrecall mcp serve`, a
//! program of its own: started here with the passphrase, it runs until
//! stopped, also when this app is closed.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use jiff::civil::Date;
use wayrecall_core::known::{fold, MIN_CHARS};
use wayrecall_core::mcp::{Exposure, Mcp, Paths, Redaction, BITS, MAX_HOURS, RANDOM_CHARS};
use wayrecall_core::store::Store;
use zeroize::Zeroizing;

use crate::settings::{later, take, Pending};
use crate::times;

/// How often whether the server answers is looked at again.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// Whether the server of this archive answers.
pub fn running(store: &Store) -> bool {
    let talk = || -> anyhow::Result<bool> {
        let mut stream = UnixStream::connect(Paths::of(store)?.socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"ping\"}\n")?;
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line)?;
        Ok(line.contains("\"result\""))
    };
    talk().unwrap_or(false)
}

/// Starts the server, unlocked with the passphrase, and waits until it
/// answers or gives up. What it says goes to its log.
pub fn start(
    recorder: &Path,
    archive: &Path,
    store: &Store,
    passphrase: &str,
) -> Result<(), String> {
    let paths = Paths::of(store).map_err(|e| format!("{e:#}"))?;
    let dir = paths.log.parent().ok_or("no folder for the log")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("{e}"))?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&paths.log)
        .map_err(|e| format!("{}: {e}", paths.log.display()))?;
    let mut child = Command::new(recorder)
        .arg("--archive")
        .arg(archive)
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log)
        // Not stopped with this app, nor by a key in its terminal.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", recorder.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let typed = Zeroizing::new(format!("{passphrase}\n"));
        stdin
            .write_all(typed.as_bytes())
            .map_err(|e| format!("{e}"))?;
    }
    let started = Instant::now();
    loop {
        if running(store) {
            // Its end is waited for aside, so that it leaves nothing behind.
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            let said = std::fs::read_to_string(&paths.log).unwrap_or_default();
            let last = said
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            return Err(format!("the server stopped: {last}"));
        }
        if started.elapsed() > Duration::from_secs(90) {
            std::thread::spawn(move || child.wait());
            return Err("the server does not answer yet: see its log".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// What the server is doing, as last looked at.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Unknown,
    Answering,
    Stopped,
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Unset,
    Recent,
    Between,
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Hours,
    Days,
}

/// The time as typed, until it is a valid one.
struct Form {
    choice: Choice,
    count: u32,
    unit: Unit,
    from: String,
    to: String,
}

impl Form {
    fn of(exposure: Option<Exposure>) -> Self {
        let today = times::today().to_string();
        let mut form = Self {
            choice: Choice::Unset,
            count: 1,
            unit: Unit::Days,
            from: today.clone(),
            to: today,
        };
        match exposure {
            None => {}
            Some(Exposure::Recent { hours }) => {
                form.choice = Choice::Recent;
                (form.count, form.unit) = match hours % 24 {
                    0 => (hours / 24, Unit::Days),
                    _ => (hours, Unit::Hours),
                };
            }
            Some(Exposure::Between { from_ms, to_ms }) => {
                form.choice = Choice::Between;
                form.from = times::local(from_ms).date().to_string();
                // The end is the start of the day after.
                form.to = times::local(to_ms.saturating_sub(1)).date().to_string();
            }
        }
        form
    }

    /// The time chosen, or why it is not one.
    fn exposure(&self) -> Result<Option<Exposure>, String> {
        match self.choice {
            Choice::Unset => Ok(None),
            Choice::Recent => {
                let hours = match self.unit {
                    Unit::Hours => self.count,
                    Unit::Days => self.count.saturating_mul(24),
                };
                let exposure = Exposure::Recent { hours };
                exposure.check().map_err(|e| format!("{e:#}"))?;
                Ok(Some(exposure))
            }
            Choice::Between => {
                let day = |text: &str| {
                    text.trim()
                        .parse::<Date>()
                        .map_err(|_| format!("not a day: {text} (YYYY-MM-DD)"))
                };
                let (from, to) = (day(&self.from)?, day(&self.to)?);
                let exposure = Exposure::Between {
                    from_ms: times::bounds(from).0,
                    to_ms: times::bounds(to).1,
                };
                exposure.check().map_err(|e| format!("{e:#}"))?;
                Ok(Some(exposure))
            }
        }
    }
}

pub struct McpTab {
    store: Store,
    saved: Mcp,
    edited: Mcp,
    form: Form,
    /// Passwords given, as counted on disk.
    known: usize,
    password: Zeroizing<String>,
    forgetting: bool,
    said: Option<Result<String, String>>,
    recorder: Option<PathBuf>,
    archive: PathBuf,
    state: State,
    looking: Option<Pending<bool>>,
    looked: Option<Instant>,
    /// Starting or stopping the server, and then how it went.
    doing: Option<Pending<Result<(), String>>>,
    server_said: Option<Result<String, String>>,
    passphrase: Zeroizing<String>,
}

impl McpTab {
    pub fn new(
        store: Store,
        recorder: Option<PathBuf>,
        archive: PathBuf,
    ) -> (Self, Option<String>) {
        let mut problems = Vec::new();
        let saved = store.mcp().unwrap_or_else(|e| {
            problems.push(format!("MCP: {e:#}"));
            Mcp::default()
        });
        let known = store.known_count().unwrap_or_else(|e| {
            problems.push(format!("passwords given: {e:#}"));
            0
        });
        let tab = Self {
            store,
            form: Form::of(saved.exposure),
            edited: saved.clone(),
            saved,
            known,
            password: Zeroizing::default(),
            forgetting: false,
            said: None,
            recorder,
            archive,
            state: State::Unknown,
            looking: None,
            looked: None,
            doing: None,
            server_said: None,
            passphrase: Zeroizing::default(),
        };
        (tab, (!problems.is_empty()).then(|| problems.join("; ")))
    }

    pub fn changed(&self) -> bool {
        let mut now = self.edited.clone();
        now.exposure = self.form.exposure().unwrap_or(now.exposure);
        now != self.saved
    }

    pub fn save(&mut self) -> Result<(), String> {
        if !self.changed() {
            return Ok(());
        }
        let mut mcp = self.edited.clone();
        mcp.exposure = self.form.exposure()?;
        if mcp.exposure.is_none() {
            mcp.autostart = false;
        }
        self.store
            .set_mcp(&mcp)
            .map_err(|e| format!("MCP: {e:#}"))?;
        self.edited = mcp.clone();
        self.saved = mcp;
        Ok(())
    }

    pub fn show(&mut self, ui: &mut Ui) {
        egui::ScrollArea::vertical()
            .max_height(440.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                self.warning(ui);
                ui.add_space(12.0);
                self.server(ui);
                ui.add_space(14.0);
                ui.separator();
                ui.add_space(6.0);
                self.redaction(ui);
            });
    }

    fn warning(&self, ui: &mut Ui) {
        egui::Frame::group(ui.style())
            .stroke(egui::Stroke::new(1.0, ui.visuals().warn_fg_color))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    RichText::new("Hiding secrets is not perfect").strong(),
                );
                ui.label(
                    "Some secrets will get through, and some harmless text will be hidden. \
                     What an MCP client reads goes to the model it uses: prefer a model that \
                     runs on this PC. Passwords made at random by a password manager are the \
                     easiest to find; a password made of words, alone on screen, is not found \
                     unless it is given below.",
                );
            });
    }

    /// Looks again whether the server answers, now and then.
    fn look(&mut self, ctx: &egui::Context) {
        if let Some(answers) = take(&self.looking) {
            self.state = if answers {
                State::Answering
            } else {
                State::Stopped
            };
            self.looking = None;
            self.looked = Some(Instant::now());
        }
        if let Some(done) = take(&self.doing) {
            self.doing = None;
            self.server_said = Some(done.map(|()| "Done.".into()));
            self.looked = None;
        }
        let due = self.looked.is_none_or(|t| t.elapsed() > LOOK_EVERY);
        if due && self.looking.is_none() && self.doing.is_none() {
            let store = self.store.clone();
            self.looking = Some(later(ctx, move || running(&store)));
        }
        ctx.request_repaint_after(LOOK_EVERY);
    }

    fn server(&mut self, ui: &mut Ui) {
        self.look(ui.ctx());
        ui.label(RichText::new("Server").strong());
        ui.add_space(4.0);
        ui.weak(
            "It answers MCP clients on this PC only for the time chosen, without the \
             secrets below, and nothing while the screen is locked. Started, it runs until \
             stopped, also with this app closed. Only text is shown, never pictures.",
        );
        ui.add_space(8.0);
        self.control(ui);
        ui.add_space(10.0);
        let form = &mut self.form;
        egui::Grid::new("mcp-server")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("Time it may read");
                ui.vertical(|ui| {
                    ui.radio_value(
                        &mut form.choice,
                        Choice::Unset,
                        "Not chosen: it does not start",
                    );
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut form.choice, Choice::Recent, "The last");
                        let max = match form.unit {
                            Unit::Hours => MAX_HOURS,
                            Unit::Days => MAX_HOURS / 24,
                        };
                        ui.add_enabled(
                            form.choice == Choice::Recent,
                            egui::DragValue::new(&mut form.count).range(1..=max),
                        );
                        ui.add_enabled_ui(form.choice == Choice::Recent, |ui| {
                            egui::ComboBox::from_id_salt("mcp-unit")
                                .selected_text(match form.unit {
                                    Unit::Hours => "hours",
                                    Unit::Days => "days",
                                })
                                .width(70.0)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut form.unit, Unit::Hours, "hours");
                                    ui.selectable_value(&mut form.unit, Unit::Days, "days");
                                });
                        });
                    });
                    ui.horizontal(|ui| {
                        ui.radio_value(&mut form.choice, Choice::Between, "From");
                        let on = form.choice == Choice::Between;
                        ui.add_enabled(
                            on,
                            egui::TextEdit::singleline(&mut form.from)
                                .hint_text("YYYY-MM-DD")
                                .desired_width(90.0),
                        );
                        ui.label("to");
                        ui.add_enabled(
                            on,
                            egui::TextEdit::singleline(&mut form.to)
                                .hint_text("YYYY-MM-DD")
                                .desired_width(90.0),
                        );
                        ui.weak("both days included");
                    });
                    if let Err(e) = form.exposure() {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                });
                ui.end_row();
                ui.label("By itself");
                let chosen = matches!(form.exposure(), Ok(Some(_)));
                if !chosen {
                    self.edited.autostart = false;
                }
                ui.add_enabled(
                    chosen,
                    egui::Checkbox::new(
                        &mut self.edited.autostart,
                        "Start the server when this app is unlocked",
                    ),
                )
                .on_disabled_hover_text("Choose the time it may read first.");
                ui.end_row();
            });
        ui.add_space(10.0);
        self.client(ui);
    }

    /// Whether it answers, and the buttons to start or stop it.
    fn control(&mut self, ui: &mut Ui) {
        let busy = self.doing.is_some();
        ui.horizontal(|ui| {
            let (text, color) = match self.state {
                State::Unknown => ("Looking…", ui.visuals().weak_text_color()),
                State::Answering => ("Answering", Color32::from_rgb(110, 200, 120)),
                State::Stopped => ("Not running", ui.visuals().weak_text_color()),
            };
            ui.colored_label(color, text);
            ui.add_space(12.0);
            let Some(recorder) = self.recorder.clone() else {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "wayrecall is not in ~/.local/bin nor in PATH",
                );
                return;
            };
            match self.state {
                State::Answering => {
                    if ui.add_enabled(!busy, egui::Button::new("Stop")).clicked() {
                        let archive = self.archive.clone();
                        let args = vec!["mcp".to_owned(), "stop".to_owned()];
                        self.server_said = None;
                        self.doing = Some(later(ui.ctx(), move || {
                            crate::settings::wayrecall(&recorder, &archive, &args)
                        }));
                    }
                }
                State::Stopped => {
                    let ready = self.saved.exposure.is_some() && !self.changed();
                    ui.add_enabled(
                        ready && !busy,
                        egui::TextEdit::singleline(&mut *self.passphrase)
                            .password(true)
                            .hint_text("passphrase")
                            .desired_width(220.0),
                    );
                    let start_clicked = ui
                        .add_enabled(
                            ready && !busy && !self.passphrase.trim().is_empty(),
                            egui::Button::new("Start"),
                        )
                        .on_disabled_hover_text(if ready {
                            "The passphrase unlocks the archive for the server."
                        } else {
                            "Choose the time it may read, and save, first."
                        });
                    if start_clicked.clicked() {
                        let typed = std::mem::take(&mut self.passphrase);
                        let passphrase = Zeroizing::new(typed.trim().to_owned());
                        let (store, archive) = (self.store.clone(), self.archive.clone());
                        self.server_said = None;
                        self.doing = Some(later(ui.ctx(), move || {
                            start(&recorder, &archive, &store, &passphrase)
                        }));
                    }
                }
                State::Unknown => {}
            }
            if busy {
                ui.spinner();
            }
        });
        match &self.server_said {
            Some(Ok(said)) => {
                ui.weak(said);
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            None => {}
        }
    }

    /// What to give an MCP client: the command it runs.
    fn client(&self, ui: &mut Ui) {
        let command = self
            .recorder
            .as_ref()
            .map_or("wayrecall".into(), |p| p.display().to_string());
        let config = format!(
            "\"wayrecall\": {{ \"command\": {}, \"args\": [\"mcp\"] }}",
            serde_json::Value::String(command)
        );
        ui.horizontal(|ui| {
            ui.label("For MCP clients");
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(config.clone());
            }
        });
        // A long path is folded, not let to widen the window.
        ui.add(egui::Label::new(RichText::new(&config).monospace()).wrap());
        let log =
            Paths::of(&self.store).map_or_else(|_| "?".into(), |p| p.log.display().to_string());
        ui.weak(format!(
            "Under \"mcpServers\" in the client's settings. It holds no key: it passes what \
             the client asks to the server started here. Each call is written to {log}."
        ));
    }

    fn redaction(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Hidden from MCP clients").strong());
        ui.add_space(4.0);
        ui.weak("Replaced by what they are, as [password] or [token]. All are on at first.");
        ui.add_space(8.0);
        let r: &mut Redaction = &mut self.edited.redaction;
        let bits = |ui: &mut Ui, on: bool, value: &mut f64| {
            ui.add_enabled(
                on,
                egui::DragValue::new(value)
                    .range(BITS)
                    .speed(0.05)
                    .max_decimals(1)
                    .prefix("from ")
                    .suffix(" bits a character"),
            )
            .on_hover_text(
                "Lower finds more, and hides more harmless words too. Words of a language \
                 and of code have 2 to 4 bits a character, random strings 6 and more.",
            );
        };
        egui::Grid::new("mcp-redaction")
            .num_columns(2)
            .spacing([18.0, 8.0])
            .show(ui, |ui| {
                ui.checkbox(&mut r.private_keys, "Private keys");
                ui.weak("PEM and OpenSSH, even cut");
                ui.end_row();
                ui.checkbox(&mut r.tokens, "Keys of known services");
                ui.weak("GitHub, AWS, Anthropic, OpenAI, Slack, JWT, Bearer…");
                ui.end_row();
                ui.checkbox(&mut r.named, "Values after a name");
                ui.weak("password: x, DB_PASSWORD=x, --token x, user:pass@host");
                ui.end_row();
                ui.checkbox(&mut r.cards, "Card numbers");
                ui.weak("those that pass their check");
                ui.end_row();
                ui.checkbox(&mut r.ibans, "IBANs");
                ui.weak("those that pass their check");
                ui.end_row();
                ui.checkbox(&mut r.archive_keys, "This archive's keys");
                ui.weak("its passphrase and recovery key, age keys");
                ui.end_row();
                ui.checkbox(&mut r.random, "Long random strings");
                ui.add_enabled(
                    r.random,
                    egui::DragValue::new(&mut r.random_chars)
                        .range(RANDOM_CHARS)
                        .prefix("from ")
                        .suffix(" characters"),
                );
                ui.end_row();
                ui.checkbox(&mut r.unusual, "Unusual words").on_hover_text(
                    "Words unlike those usually read on this PC, learned from the search \
                         index: 364wh0d5 is found, Juventus2019 is not.",
                );
                bits(ui, r.unusual, &mut r.unusual_bits);
                ui.end_row();
                ui.checkbox(&mut r.labels, "Words near a label")
                    .on_hover_text(
                        "After \"Password\", \"PIN\", \"OTP\"… on the same line, or the field \
                         to its right or under it: letters with digits or signs, a PIN, or \
                         a surprising word.",
                    );
                bits(ui, r.labels, &mut r.label_bits);
                ui.end_row();
                ui.checkbox(&mut r.known, "Passwords given");
                ui.weak(format!("{} given", self.known));
                ui.end_row();
            });
        ui.add_space(8.0);
        self.passwords(ui);
        ui.add_space(8.0);
        ui.weak(
            "`wayrecall redact stats` shows how much each finds in what was read, to \
             choose the thresholds.",
        );
    }

    fn passwords(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut *self.password)
                    .password(true)
                    .hint_text("a password to hide wherever it is read")
                    .desired_width(300.0),
            );
            let long = fold(&self.password).len() >= MIN_CHARS;
            if ui
                .add_enabled(long, egui::Button::new("Give"))
                .on_disabled_hover_text(format!("At least {MIN_CHARS} characters."))
                .clicked()
            {
                let given = self
                    .store
                    .sealed_account()
                    .and_then(|sealed| self.store.add_known(&sealed.public, &self.password));
                self.password = Zeroizing::default();
                self.said = Some(match given {
                    Ok(()) => Ok("Given. Kept only as a keyed hash, encrypted.".into()),
                    Err(e) => Err(format!("{e:#}")),
                });
                self.recount();
            }
            if self.known > 0 && !self.forgetting && ui.button("Forget all").clicked() {
                self.forgetting = true;
            }
        });
        if self.forgetting {
            ui.horizontal(|ui| {
                ui.label(format!("Forget the {} passwords given?", self.known));
                if ui.button("Forget them").clicked() {
                    self.said = Some(
                        self.store
                            .forget_known()
                            .map(|()| "Forgotten.".into())
                            .map_err(|e| format!("{e:#}")),
                    );
                    self.forgetting = false;
                    self.recount();
                }
                if ui.button("Keep them").clicked() {
                    self.forgetting = false;
                }
            });
        }
        ui.weak(
            "Given at once, without Save. Many at a time from a password manager's \
             export: `wayrecall redact import FILE.csv`.",
        );
        match &self.said {
            Some(Ok(said)) => {
                ui.weak(said);
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            None => {}
        }
    }

    fn recount(&mut self) {
        match self.store.known_count() {
            Ok(n) => self.known = n,
            Err(e) => self.said = Some(Err(format!("{e:#}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_typed_and_back() {
        let recent = Form::of(Some(Exposure::Recent { hours: 72 }));
        assert!(recent.unit == Unit::Days && recent.count == 3);
        assert_eq!(recent.exposure(), Ok(Some(Exposure::Recent { hours: 72 })));
        let odd = Form::of(Some(Exposure::Recent { hours: 5 }));
        assert!(odd.unit == Unit::Hours && odd.count == 5);

        let mut between = Form::of(None);
        assert_eq!(between.exposure(), Ok(None));
        between.choice = Choice::Between;
        between.from = "2026-12-01".into();
        between.to = "2026-12-03".into();
        let exposure = between.exposure().unwrap().unwrap();
        let back = Form::of(Some(exposure));
        assert_eq!(
            (back.from.as_str(), back.to.as_str()),
            ("2026-12-01", "2026-12-03")
        );
        between.to = "2026-11-30".into();
        assert!(between.exposure().is_err());
        between.to = "yesterday".into();
        assert!(between.exposure().is_err());
    }
}
