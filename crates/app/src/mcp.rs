//! What an MCP client may see: of which time, and with what hidden. As
//! `wayrecall redact`; needs no passphrase, as passwords given are encrypted
//! to the account's public key.

use eframe::egui::{self, RichText, Ui};
use jiff::civil::Date;
use wayrecall_core::known::MIN_CHARS;
use wayrecall_core::mcp::{Exposure, Mcp, Redaction, BITS, MAX_HOURS, RANDOM_CHARS};
use wayrecall_core::store::Store;
use zeroize::Zeroizing;

use crate::times;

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
}

impl McpTab {
    pub fn new(store: Store) -> (Self, Option<String>) {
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

    fn server(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Server").strong());
        ui.add_space(4.0);
        ui.weak(
            "The MCP server is not part of this version yet: these settings are what it \
             will follow. It does not start by itself unless asked, and never without a \
             time chosen here.",
        );
        ui.add_space(8.0);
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
                ui.label("At login");
                let chosen = matches!(form.exposure(), Ok(Some(_)));
                if !chosen {
                    self.edited.autostart = false;
                }
                ui.add_enabled(
                    chosen,
                    egui::Checkbox::new(&mut self.edited.autostart, "Start the MCP server"),
                )
                .on_disabled_hover_text("Choose the time it may read first.");
                ui.end_row();
            });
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
            let long = self.password.chars().count() >= MIN_CHARS;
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
