//! Where the archive goes: kept on this PC only, or sent to an S3 bucket.
//! As `wayrecall storage set`; needs no passphrase, as the key to read is
//! encrypted to the account's public key.

use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Ui};
use wayrecall_core::remote::{Config, Key, DEFAULT_BUFFER};
use wayrecall_core::store::Store;
use zeroize::{Zeroize, Zeroizing};

use crate::estimate;
use crate::settings::{later, take, Pending};

const GIB: u64 = 1 << 30;

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Here,
    Bucket,
}

/// What is typed in to connect a bucket.
struct Form {
    endpoint: String,
    region: String,
    bucket: String,
    write_id: String,
    write_secret: Zeroizing<String>,
    read_id: String,
    read_secret: Zeroizing<String>,
    delay_s: u64,
    buffer_gib: u64,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            endpoint: "https://".into(),
            region: String::new(),
            bucket: String::new(),
            write_id: String::new(),
            write_secret: Zeroizing::default(),
            read_id: String::new(),
            read_secret: Zeroizing::default(),
            delay_s: 0,
            buffer_gib: DEFAULT_BUFFER / GIB,
        }
    }
}

impl Form {
    fn complete(&self) -> bool {
        let filled = |s: &str| !s.trim().is_empty();
        self.endpoint.trim().len() > "https://".len()
            && filled(&self.bucket)
            && filled(&self.region)
            && filled(&self.write_id)
            && filled(&self.write_secret)
            && filled(&self.read_id)
            && filled(&self.read_secret)
    }

    fn forget_secrets(&mut self) {
        self.write_secret.zeroize();
        self.read_secret.zeroize();
    }
}

/// What has been sent, as the files say.
#[derive(Clone, Default)]
struct Sent {
    sent: u64,
    total: u64,
    waiting: u64,
    last_ms: Option<u64>,
}

fn sent(store: &Store) -> Result<Sent, String> {
    let state = store.upload_state().map_err(|e| format!("{e:#}"))?;
    let mut total = 0;
    for device in store.devices().map_err(|e| format!("{e:#}"))? {
        total += store.entries(&device).map_err(|e| format!("{e:#}"))?.len() as u64;
    }
    Ok(Sent {
        sent: state.sent,
        total,
        waiting: store.local_bytes().map_err(|e| format!("{e:#}"))?,
        last_ms: state.last_ms,
    })
}

pub struct Storage {
    store: Store,
    /// As in the file.
    saved: Option<Config>,
    /// What may still change of it: the delay and the limit.
    edited: Option<Config>,
    choice: Choice,
    form: Form,
    connecting: Option<Pending<Result<Config, String>>>,
    testing: Option<Pending<Result<(), String>>>,
    looking: Option<Pending<Result<Sent, String>>>,
    sent: Option<Result<Sent, String>>,
    said: Option<Result<String, String>>,
    /// Set when the bucket was just connected: the service is installed
    /// again, as it needs the network now, and restarted.
    pub connected: bool,
    /// The archive is open: the key to read can be had.
    pub unlocked: bool,
    /// The archive is coming back from the bucket.
    pub leaving: bool,
    /// Bringing it back was asked for.
    leave_asked: bool,
    /// What is in the bucket, and free here.
    measuring_away: Option<Pending<Result<Away, String>>>,
    away: Option<Result<Away, String>>,
}

#[derive(Clone, Copy)]
struct Away {
    packs: usize,
    bytes: u64,
    free: u64,
}

fn away(store: &Store) -> Result<Away, String> {
    let (packs, bytes) = wayrecall_core::remote::in_bucket(store).map_err(|e| format!("{e:#}"))?;
    let free = wayrecall_core::remote::free_here(store).map_err(|e| format!("{e:#}"))?;
    Ok(Away { packs, bytes, free })
}

impl Storage {
    /// The problem reading the file, if any, is returned apart.
    pub fn new(ctx: &egui::Context, store: Store) -> (Self, Option<String>) {
        let (saved, problem) = match store.storage() {
            Ok(saved) => (saved, None),
            Err(e) => (None, Some(format!("storage: {e:#}"))),
        };
        let mut storage = Self {
            choice: if saved.is_some() {
                Choice::Bucket
            } else {
                Choice::Here
            },
            edited: saved.clone(),
            saved,
            store,
            form: Form::default(),
            connecting: None,
            testing: None,
            looking: None,
            sent: None,
            said: None,
            connected: false,
            unlocked: false,
            leaving: false,
            leave_asked: false,
            measuring_away: None,
            away: None,
        };
        storage.look(ctx);
        (storage, problem)
    }

    fn look(&mut self, ctx: &egui::Context) {
        if self.saved.is_some() {
            let store = self.store.clone();
            self.looking = Some(later(ctx, move || sent(&store)));
        }
    }

    pub fn changed(&self) -> bool {
        match (&self.saved, &self.edited) {
            (Some(a), Some(b)) => a.delay_s != b.delay_s || a.buffer_bytes != b.buffer_bytes,
            _ => false,
        }
    }

    pub fn save(&mut self) -> Result<(), String> {
        if !self.changed() {
            return Ok(());
        }
        let edited = self.edited.clone().expect("changed");
        self.store
            .set_storage(&edited)
            .map_err(|e| format!("storage: {e:#}"))?;
        self.saved = Some(edited);
        Ok(())
    }

    pub fn has_bucket(&self) -> bool {
        self.saved.is_some()
    }

    pub fn busy(&self) -> bool {
        self.connecting.is_some() || self.testing.is_some()
    }

    /// Whether bringing the archive back was just asked for.
    pub fn take_leave(&mut self) -> bool {
        std::mem::take(&mut self.leave_asked)
    }

    /// The archive came back, or not: as the files say now.
    pub fn reload(&mut self, ctx: &egui::Context) {
        self.saved = self.store.storage().ok().flatten();
        self.edited = self.saved.clone();
        self.choice = if self.saved.is_some() {
            Choice::Bucket
        } else {
            Choice::Here
        };
        self.away = None;
        self.look(ctx);
    }

    /// `here` is what the archive takes on this PC, if measured.
    /// `installed`: whether the recording service is.
    pub fn show(&mut self, ui: &mut Ui, here: Option<u64>, installed: bool) {
        let ctx = ui.ctx().clone();
        if let Some(done) = take(&self.connecting) {
            self.connecting = None;
            match done.and_then(|config| {
                self.store
                    .set_storage(&config)
                    .map(|()| config)
                    .map_err(|e| format!("{e:#}"))
            }) {
                Ok(config) => {
                    self.form.forget_secrets();
                    self.saved = Some(config.clone());
                    self.edited = Some(config);
                    self.connected = true;
                    self.said = Some(Ok(if installed {
                        "Connected. The recording service is installed again, as it needs \
                         the network now, and restarted: it sends from now on."
                    } else {
                        "Connected. The recorder sends to the bucket when it runs: install \
                         the recording service from the Recorder tab."
                    }
                    .into()));
                    self.look(&ctx);
                }
                Err(e) => self.said = Some(Err(e)),
            }
        }
        if let Some(done) = take(&self.testing) {
            self.testing = None;
            self.said =
                Some(done.map(|()| "The bucket answers, and the key to write works.".into()));
        }
        if let Some(sent) = take(&self.looking) {
            self.looking = None;
            self.sent = Some(sent);
        }
        if let Some(away) = take(&self.measuring_away) {
            self.measuring_away = None;
            self.away = Some(away);
        }
        let fixed = self.saved.is_some();
        ui.horizontal(|ui| {
            ui.label("The archive is kept");
            ui.add_space(8.0);
            ui.add_enabled_ui(!self.busy() && !self.leaving, |ui| {
                ui.radio_value(&mut self.choice, Choice::Here, "on this PC only");
                ui.radio_value(&mut self.choice, Choice::Bucket, "in an S3 bucket");
            });
        });
        ui.add_space(10.0);
        match (self.choice, fixed) {
            (Choice::Here, true) => self.leave_ui(ui),
            (Choice::Here, false) => {
                ui.weak(
                    "Nothing leaves this PC. The archive's folder is the only copy: \
                     copy it elsewhere, with the recorder stopped, to have a backup.",
                );
            }
            (Choice::Bucket, false) => self.form_ui(ui, here),
            (Choice::Bucket, true) => self.bucket_ui(ui),
        }
        ui.add_space(8.0);
        match &self.said {
            Some(Ok(text)) => {
                ui.label(text);
            }
            Some(Err(text)) => {
                ui.colored_label(ui.visuals().error_fg_color, text);
            }
            None => {}
        }
    }

    fn form_ui(&mut self, ui: &mut Ui, here: Option<u64>) {
        let busy = self.busy();
        let f = &mut self.form;
        ui.add_enabled_ui(!busy, |ui| {
            egui::Grid::new("bucket-form")
                .num_columns(2)
                .spacing([18.0, 8.0])
                .show(ui, |ui| {
                    let wide = |ui: &mut Ui, text: &mut String, hint: &str, hidden: bool| {
                        ui.add(
                            egui::TextEdit::singleline(text)
                                .hint_text(hint)
                                .password(hidden)
                                .desired_width(360.0),
                        );
                    };
                    ui.label("Endpoint");
                    wide(ui, &mut f.endpoint, "https://s3.example.org", false);
                    ui.end_row();
                    ui.label("Bucket");
                    wide(ui, &mut f.bucket, "one for each PC", false);
                    ui.end_row();
                    ui.label("Region");
                    wide(ui, &mut f.region, "as the storage names it", false);
                    ui.end_row();
                    ui.label("Key to write");
                    wide(ui, &mut f.write_id, "access key ID", false);
                    ui.end_row();
                    ui.label("");
                    wide(ui, &mut f.write_secret, "secret key", true);
                    ui.end_row();
                    ui.label("Key to read");
                    wide(ui, &mut f.read_id, "access key ID", false);
                    ui.end_row();
                    ui.label("");
                    wide(ui, &mut f.read_secret, "secret key", true);
                    ui.end_row();
                    ui.label("Send after");
                    ui.add(
                        egui::DragValue::new(&mut f.delay_s)
                            .range(0..=86_400)
                            .suffix(" s"),
                    )
                    .on_hover_text(
                        "How long a closed pack stays here before it is sent: until then it \
                         can be deleted without asking the bucket.",
                    );
                    ui.end_row();
                    ui.label("Pause at");
                    ui.add(
                        egui::DragValue::new(&mut f.buffer_gib)
                            .range(1..=10_000)
                            .suffix(" GiB waiting"),
                    )
                    .on_hover_text("Recording pauses when this much waits to be sent.");
                    ui.end_row();
                });
        });
        ui.add_space(8.0);
        ui.weak(
            "Two keys, both kept on this PC: one that only writes, readable by your user so \
             that recording needs no passphrase, and one that only reads, encrypted so that \
             only the passphrase opens it. \
             Everything is encrypted before it leaves; once the bucket has a pack, it is \
             deleted here, so the bucket becomes the only copy: back it up elsewhere.",
        );
        if let Some(here) = here.filter(|b| *b > 0) {
            ui.weak(format!(
                "What is here now ({}) is sent too, then deleted here.",
                estimate::size(here as f64)
            ));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let ready = self.form.complete() && !busy;
            if ui
                .add_enabled(ready, egui::Button::new("Try the keys and connect"))
                .clicked()
            {
                self.connect(ui.ctx());
            }
            if self.connecting.is_some() {
                ui.spinner();
            }
        });
    }

    fn connect(&mut self, ctx: &egui::Context) {
        let account = match self.store.sealed_account() {
            Ok(sealed) => sealed.public,
            Err(e) => {
                self.said = Some(Err(format!("{e:#}")));
                return;
            }
        };
        let f = &self.form;
        let key = |id: &str, secret: &str| Key {
            id: id.trim().to_owned(),
            secret: secret.trim().to_owned(),
        };
        let (write, read) = (
            key(&f.write_id, &f.write_secret),
            key(&f.read_id, &f.read_secret),
        );
        let (endpoint, region, bucket) = (
            f.endpoint.trim().to_owned(),
            f.region.trim().to_owned(),
            f.bucket.trim().to_owned(),
        );
        let (delay_s, buffer_bytes) = (f.delay_s, f.buffer_gib.saturating_mul(GIB));
        self.said = None;
        self.connecting = Some(later(ctx, move || {
            wayrecall_storage::connect(
                &account,
                wayrecall_storage::Asked {
                    endpoint: &endpoint,
                    region: &region,
                    bucket: &bucket,
                    write,
                    read,
                    delay_s,
                    buffer_bytes,
                },
            )
            .map_err(|e| format!("{e:#}"))
        }));
    }

    fn bucket_ui(&mut self, ui: &mut Ui) {
        let Some(edited) = &mut self.edited else {
            return;
        };
        egui::Grid::new("bucket")
            .num_columns(2)
            .spacing([18.0, 10.0])
            .show(ui, |ui| {
                ui.label("Endpoint");
                ui.monospace(&edited.endpoint);
                ui.end_row();
                ui.label("Bucket");
                ui.monospace(format!("{} ({})", edited.bucket, edited.region));
                ui.end_row();
                ui.label("Key to write");
                ui.monospace(&edited.write.id);
                ui.end_row();
                ui.label("Key to read");
                ui.weak("on this PC, encrypted: only the passphrase opens it")
                    .on_hover_text(
                        "Both keys stay on this PC, in the archive's folder: the bucket cannot \
                         keep the keys that open it. The key to write is readable by your user, \
                         so that recording needs no passphrase.",
                    );
                ui.end_row();
                ui.label("Send after");
                ui.add(
                    egui::DragValue::new(&mut edited.delay_s)
                        .range(0..=86_400)
                        .suffix(" s"),
                );
                ui.end_row();
                ui.label("Pause at");
                let mut gib = (edited.buffer_bytes / GIB).max(1);
                if ui
                    .add(
                        egui::DragValue::new(&mut gib)
                            .range(1..=10_000)
                            .suffix(" GiB waiting"),
                    )
                    .changed()
                {
                    edited.buffer_bytes = gib * GIB;
                }
                ui.end_row();
                match &self.sent {
                    Some(Ok(s)) => {
                        ui.label("Sent");
                        ui.label(format!("{} of {} packs", s.sent, s.total));
                        ui.end_row();
                        ui.label("Waiting here");
                        ui.label(estimate::size(s.waiting as f64));
                        ui.end_row();
                        ui.label("Last sent");
                        ui.label(s.last_ms.map_or("never".into(), ago));
                        ui.end_row();
                    }
                    Some(Err(e)) => {
                        ui.label("Sent");
                        ui.colored_label(ui.visuals().error_fg_color, e);
                        ui.end_row();
                    }
                    None => {
                        ui.label("Sent");
                        ui.weak("…");
                        ui.end_row();
                    }
                }
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.busy(), egui::Button::new("Try the connection"))
                .clicked()
            {
                let config = self.saved.clone().expect("fixed");
                self.said = None;
                self.testing = Some(later(ui.ctx(), move || try_writing(&config)));
            }
            if ui.button("Refresh").clicked() {
                self.look(ui.ctx());
            }
            if self.testing.is_some() {
                ui.spinner();
            }
        });
        ui.add_space(6.0);
        ui.weak(
            "To keep the archive on this PC only again, choose it above: everything comes \
             back here first. Another bucket cannot be chosen yet. `wayrecall storage check` \
             also tries what the keys must not allow.",
        );
    }

    fn leave_ui(&mut self, ui: &mut Ui) {
        if self.leaving {
            ui.label("The archive is coming back: the bar under the search shows how far.");
            return;
        }
        if self.away.is_none() && self.measuring_away.is_none() {
            let store = self.store.clone();
            self.measuring_away = Some(later(ui.ctx(), move || away(&store)));
        }
        let bucket = self.saved.as_ref().map_or("", |c| c.bucket.as_str());
        let mut ready = self.unlocked;
        match &self.away {
            Some(Ok(a)) => {
                ui.label(format!(
                    "{} packs ({}) come back from {bucket}; {} free here.",
                    a.packs,
                    estimate::size(a.bytes as f64),
                    estimate::size(a.free as f64)
                ));
                if a.free < a.bytes + GIB {
                    ready = false;
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        "Not enough room here: free some space first.",
                    );
                }
            }
            Some(Err(e)) => {
                ready = false;
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            None => {
                ready = false;
                ui.spinner();
            }
        }
        ui.add_space(6.0);
        ui.weak(
            "Each pack is checked as it comes back. Only once all are here is what this PC \
             put in the bucket deleted, and the bucket forgotten. The recorder stops \
             meanwhile, and starts again without network.",
        );
        if !self.unlocked {
            ui.weak("Unlock the archive first: the key to read needs the passphrase.");
        }
        ui.add_space(8.0);
        if ui
            .add_enabled(
                ready,
                egui::Button::new("Bring it back and empty the bucket"),
            )
            .clicked()
        {
            self.leave_asked = true;
            self.leaving = true;
            self.said = None;
        }
    }
}

/// Writes and deletes a small file with the key to write.
fn try_writing(config: &Config) -> Result<(), String> {
    use wayrecall_core::remote::Bucket;
    let run = || -> anyhow::Result<()> {
        let writer = wayrecall_storage::S3::writer(config)?;
        let probe = format!("check/{}", wayrecall_core::Id::random()?);
        writer.put(&probe, b"wayrecall")?;
        writer.delete(&probe)?;
        Ok(())
    };
    run().map_err(|e| format!("{e:#}"))
}

fn ago(ms: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let s = now.saturating_sub(ms) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}
