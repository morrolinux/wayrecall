//! Security keys (FIDO2) that open the archive, as `wayrecall key`. Adding
//! one asks for the passphrase, here and not from the open archive: the
//! account's keys stay in the thread that reads.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use eframe::egui::{self, Ui};
use wayrecall_core::store::Store;
use zeroize::Zeroizing;

use crate::settings::{later, take, Pending};

pub struct KeysTab {
    store: Store,
    /// Those that open the archive now.
    names: Vec<String>,
    found: Option<Pending<Result<Vec<String>, String>>>,
    plugged: Option<Result<Vec<String>, String>>,
    name: String,
    passphrase: Zeroizing<String>,
    pin: Zeroizing<String>,
    adding: Option<Pending<Result<String, String>>>,
    /// Touches asked for so far by the key being added.
    touches: Arc<AtomicUsize>,
    /// Asked to remove, waiting to be confirmed.
    removing: Option<String>,
    said: Option<Result<String, String>>,
    /// The keys changed since last asked: the lock screen reads them again.
    changed: bool,
}

impl KeysTab {
    pub fn new(ctx: &egui::Context, store: Store) -> Self {
        let mut tab = Self {
            store,
            names: Vec::new(),
            found: None,
            plugged: None,
            name: String::new(),
            passphrase: Zeroizing::default(),
            pin: Zeroizing::default(),
            adding: None,
            touches: Arc::default(),
            removing: None,
            said: None,
            changed: false,
        };
        tab.reload();
        tab.look(ctx);
        tab
    }

    fn reload(&mut self) {
        match self.store.sealed_account() {
            Ok(sealed) => self.names = sealed.keys().into_iter().map(str::to_owned).collect(),
            Err(e) => self.said = Some(Err(format!("{e:#}"))),
        }
    }

    fn look(&mut self, ctx: &egui::Context) {
        self.found = Some(later(ctx, || {
            wayrecall_fido::keys()
                .map(|keys| {
                    keys.into_iter()
                        .map(|k| {
                            if k.product.is_empty() {
                                k.path
                            } else {
                                k.product
                            }
                        })
                        .collect()
                })
                .map_err(|e| format!("{e:#}"))
        }));
    }

    pub fn busy(&self) -> bool {
        self.adding.is_some()
    }

    /// Whether keys were added or removed since last asked.
    pub fn take_changed(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    fn add(&mut self, ctx: &egui::Context) {
        let store = self.store.clone();
        let name = self.name.trim().to_owned();
        let passphrase = std::mem::take(&mut self.passphrase);
        let pin = std::mem::take(&mut self.pin);
        let touches = self.touches.clone();
        touches.store(0, Ordering::Relaxed);
        let repaint = ctx.clone();
        self.said = None;
        self.adding = Some(later(ctx, move || {
            let run = || -> anyhow::Result<()> {
                let mut sealed = store.sealed_account()?;
                // Pasted ones often come with a line break.
                let account = sealed.unlock(passphrase.trim())?;
                drop(passphrase);
                wayrecall_fido::add(&account, &mut sealed, &name, &pin, &mut || {
                    touches.fetch_add(1, Ordering::Relaxed);
                    repaint.request_repaint();
                })?;
                store.save_sealed_account(&sealed)
            };
            run()
                .map(|()| format!("\"{name}\" opens the archive, with its PIN"))
                .map_err(|e| format!("{e:#}"))
        }));
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if let Some(found) = take(&self.found) {
            self.plugged = Some(found);
            self.found = None;
        }
        if let Some(done) = take(&self.adding) {
            self.adding = None;
            if done.is_ok() {
                self.name.clear();
                self.reload();
                self.changed = true;
            }
            self.said = Some(done);
        }

        ui.weak(
            "A FIDO2 security key, such as a YubiKey, can open the archive instead of the \
             passphrase, always with its PIN. The passphrase and the recovery key keep \
             working: keep them.",
        );
        ui.add_space(8.0);
        ui.label(egui::RichText::new("Keys that open the archive").strong());
        if self.names.is_empty() {
            ui.weak("None yet.");
        }
        for name in self.names.clone() {
            ui.horizontal(|ui| {
                ui.label(&name);
                if self.removing.as_deref() == Some(name.as_str()) {
                    if ui.button("Remove it").clicked() {
                        self.remove(&name);
                    }
                    if ui.button("Keep it").clicked() {
                        self.removing = None;
                    }
                } else if ui
                    .add_enabled(!self.busy(), egui::Button::new("Remove"))
                    .clicked()
                {
                    self.removing = Some(name.clone());
                }
            });
            if self.removing.as_deref() == Some(name.as_str()) {
                ui.weak(
                    "Copies of the account file made before, such as the one in a bucket's \
                     history, still open with it.",
                );
            }
        }

        ui.add_space(12.0);
        ui.label(egui::RichText::new("Add the key plugged in").strong());
        ui.horizontal(|ui| {
            match &self.plugged {
                None => {
                    ui.spinner();
                }
                Some(Ok(keys)) if keys.is_empty() => {
                    ui.weak("No security key found: plug one in.");
                }
                Some(Ok(keys)) => {
                    ui.weak(format!("Plugged in: {}", keys.join(", ")));
                }
                Some(Err(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            }
            if ui
                .add_enabled(self.found.is_none(), egui::Button::new("Look again"))
                .clicked()
            {
                self.look(&ctx);
            }
        });
        ui.add_space(4.0);
        let free = !self.busy();
        egui::Grid::new("add key")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Name");
                ui.add_enabled(
                    free,
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("blue, spare...")
                        .desired_width(260.0),
                );
                ui.end_row();
                ui.label("Passphrase");
                ui.add_enabled(
                    free,
                    egui::TextEdit::singleline(&mut *self.passphrase)
                        .password(true)
                        .desired_width(260.0),
                );
                ui.end_row();
                ui.label("PIN of the key");
                ui.add_enabled(
                    free,
                    egui::TextEdit::singleline(&mut *self.pin)
                        .password(true)
                        .desired_width(260.0),
                );
                ui.end_row();
            });
        ui.weak(
            "The key must have a PIN: set one with Yubico Authenticator or \
             `ykman fido access change-pin`. Leave only this key plugged in.",
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let ready = free
                && !self.name.trim().is_empty()
                && !self.passphrase.is_empty()
                && !self.pin.is_empty();
            if ui.add_enabled(ready, egui::Button::new("Add")).clicked() {
                self.add(&ctx);
            }
            if self.busy() {
                ui.spinner();
                match self.touches.load(Ordering::Relaxed) {
                    0 => ui.label("Checking the passphrase..."),
                    n => ui.label(format!("Touch the security key ({n} of 2)")),
                };
            }
        });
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

    fn remove(&mut self, name: &str) {
        self.removing = None;
        let done = (|| -> anyhow::Result<()> {
            let mut sealed = self.store.sealed_account()?;
            sealed.remove_key(name)?;
            self.store.save_sealed_account(&sealed)
        })();
        self.said = Some(match done {
            Ok(()) => {
                self.changed = true;
                Ok(format!("\"{name}\" no longer opens the archive"))
            }
            Err(e) => Err(format!("{e:#}")),
        });
        self.reload();
    }
}
