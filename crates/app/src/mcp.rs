//! What an MCP client may see: with what hidden, and for how long a search
//! is shared. As `wayrecall redact`; needs no passphrase, as passwords given
//! are encrypted to the account's public key. The server is `wayrecall mcp
//! serve`, a program of its own: started from the search with the
//! passphrase, it runs until stopped or its time is over, also when this
//! app is closed.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText, Ui};
use wayrecall_core::known::{fold, MIN_CHARS};
use wayrecall_core::mcp::{Mcp, Paths, Redaction, Share, BITS, RANDOM_CHARS, SHARE_MINUTES};
use wayrecall_core::store::Store;
use zeroize::Zeroizing;

use crate::settings::{later, take, Pending};
use crate::times;
use crate::worker::Secret;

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

/// What is shared now, if the server answers for a search of this app.
pub fn shared(store: &Store) -> Option<Share> {
    let path = Paths::of(store).ok()?.share;
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Starts the server for what a search found, unlocked with the passphrase
/// or a security key and its PIN, to stop by itself after `minutes`; waits
/// until it answers or gives up. What it says goes to its log, where the
/// server asking for the key to be touched is looked for.
pub fn share(
    recorder: &Path,
    archive: &Path,
    store: &Store,
    secret: &Secret,
    minutes: u32,
    share: &Share,
) -> Result<(), String> {
    share.check().map_err(|e| format!("{e:#}"))?;
    let what = serde_json::to_string(share).map_err(|e| format!("{e}"))?;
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
    // Only what this run writes is read for the touch.
    let from = log.metadata().map_or(0, |m| m.len());
    let (typed, key) = match secret {
        Secret::Passphrase(passphrase) => (passphrase, None),
        Secret::Key { pin, touching } => (pin, Some(touching)),
    };
    let mut command = Command::new(recorder);
    command
        .arg("--archive")
        .arg(archive)
        .args(["mcp", "serve", "--share", "--stop-after"])
        .arg(minutes.to_string());
    if key.is_some() {
        command.arg("--key");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(log)
        // Not stopped with this app, nor by a key in its terminal.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", recorder.display()))?;
    if let Some(mut stdin) = child.stdin.take() {
        let typed = Zeroizing::new(format!("{}\n{what}\n", typed.as_str()));
        stdin
            .write_all(typed.as_bytes())
            .map_err(|e| format!("{e}"))?;
    }
    let started = Instant::now();
    let result = loop {
        if let Some(touching) = key {
            // Until the server says something else after asking.
            let said = read_from(&paths.log, from);
            let last = said.lines().rev().find(|l| !l.trim().is_empty());
            let asked = last.is_some_and(|l| l.contains("Touch the security key"));
            touching.store(asked, Ordering::Relaxed);
        }
        if running(store) {
            // Its end is waited for aside, so that it leaves nothing behind.
            std::thread::spawn(move || child.wait());
            break Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            let said = read_from(&paths.log, from);
            let last = said
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("");
            break Err(format!("the server stopped: {last}"));
        }
        if started.elapsed() > Duration::from_secs(90) {
            std::thread::spawn(move || child.wait());
            break Err("the server does not answer yet: see its log".into());
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if let Some(touching) = key {
        touching.store(false, Ordering::Relaxed);
    }
    result
}

/// What a file has from byte `from` on.
fn read_from(path: &Path, from: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let mut text = String::new();
    if let Ok(mut file) = std::fs::File::open(path) {
        if file.seek(SeekFrom::Start(from)).is_ok() {
            let _ = file.read_to_string(&mut text);
        }
    }
    text
}

/// What the server is doing, as last looked at.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Unknown,
    Answering,
    Stopped,
}

pub struct McpTab {
    store: Store,
    saved: Mcp,
    edited: Mcp,
    /// Passwords given, as counted on disk.
    known: usize,
    password: Zeroizing<String>,
    forgetting: bool,
    said: Option<Result<String, String>>,
    recorder: Option<PathBuf>,
    archive: PathBuf,
    state: State,
    looking: Option<Pending<(bool, Option<Share>)>>,
    looked: Option<Instant>,
    /// Starting or stopping the server, and then how it went.
    doing: Option<Pending<Result<(), String>>>,
    server_said: Option<Result<String, String>>,
    /// What is shared, as the server wrote it.
    sharing: Option<Share>,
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
            sharing: None,
        };
        (tab, (!problems.is_empty()).then(|| problems.join("; ")))
    }

    pub fn changed(&self) -> bool {
        self.edited != self.saved
    }

    pub fn save(&mut self) -> Result<(), String> {
        if !self.changed() {
            return Ok(());
        }
        let mcp = self.edited.clone();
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
        if let Some((answers, sharing)) = take(&self.looking) {
            self.state = if answers {
                State::Answering
            } else {
                State::Stopped
            };
            self.sharing = sharing;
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
            self.looking = Some(later(ctx, move || {
                let answers = running(&store);
                (answers, answers.then(|| shared(&store)).flatten())
            }));
        }
        ctx.request_repaint_after(LOOK_EVERY);
    }

    fn server(&mut self, ui: &mut Ui) {
        self.look(ui.ctx());
        ui.label(RichText::new("Server").strong());
        ui.add_space(4.0);
        ui.weak(
            "Started from the search, with Share via MCP: MCP clients on this PC read only \
             what the search found, without the secrets below, and nothing while the \
             screen is locked. It runs until stopped or until its time is over, also with \
             this app closed. Only text is shown, never pictures.",
        );
        ui.add_space(8.0);
        self.control(ui);
        ui.add_space(10.0);
        egui::Grid::new("mcp-server")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("A share ends after");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut self.edited.share_minutes)
                            .range(SHARE_MINUTES)
                            .speed(1.0)
                            .suffix(" minutes"),
                    );
                    ui.weak(minutes(self.edited.share_minutes));
                });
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
            if let (State::Answering, Some(share)) = (self.state, &self.sharing) {
                let until = share
                    .until_ms
                    .map_or(String::new(), |u| format!(" until {}", times::clock(u)));
                ui.weak(format!("{}{until}", share.what));
            }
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
                    ui.weak("Share a search to start it.");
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

/// A length of time, as read.
pub fn minutes(n: u32) -> String {
    match (n / 60, n % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(minutes(30), "30 min");
        assert_eq!(minutes(60), "1 h");
        assert_eq!(minutes(90), "1 h 30 min");
    }
}
