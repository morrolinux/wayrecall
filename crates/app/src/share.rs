//! Sharing what a search found with MCP clients, for a while: the only way
//! this app starts the MCP server.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CursorIcon, Rect, RichText, Ui};
use wayrecall_core::mcp::{Share, Sources};
use wayrecall_core::store::Store;
use zeroize::Zeroizing;

use crate::settings::{later, take, Pending};
use crate::times;
use crate::ui::ACCENT;
use crate::worker::Secret;

/// How often whether the server answers is looked at again.
const LOOK_EVERY: Duration = Duration::from_secs(5);

/// Whether the server answers, and what it shares.
type Seen = (bool, Option<Share>);

#[derive(Default)]
pub struct Sharing {
    seen: Option<Seen>,
    looking: Option<Pending<Seen>>,
    looked: Option<Instant>,
    /// Starting or stopping the server, and then how it went.
    doing: Option<Pending<Result<String, String>>>,
    said: Option<Result<String, String>>,
    open: bool,
    /// How long a share lasts, as set when the panel was opened.
    minutes: u32,
    /// The passphrase, or the PIN of the security key.
    passphrase: Zeroizing<String>,
    /// A security key opens the archive, and is used instead of the
    /// passphrase, as when unlocking.
    has_keys: bool,
    with_key: bool,
    /// Set while the security key waits to be touched.
    touching: Arc<AtomicBool>,
    /// What the next share lets be read: the screens unless asked.
    sources: Sources,
}

impl Sharing {
    fn look(&mut self, ctx: &egui::Context, store: &Store) {
        if let Some(seen) = take(&self.looking) {
            self.seen = Some(seen);
            self.looking = None;
            self.looked = Some(Instant::now());
        }
        if let Some(done) = take(&self.doing) {
            self.doing = None;
            self.said = Some(done);
            self.looked = None;
        }
        let due = self.looked.is_none_or(|t| t.elapsed() > LOOK_EVERY);
        if due && self.looking.is_none() && self.doing.is_none() {
            let store = store.clone();
            self.looking = Some(later(ctx, move || {
                let answers = crate::mcp::running(&store);
                (
                    answers,
                    answers.then(|| crate::mcp::shared(&store)).flatten(),
                )
            }));
        }
        ctx.request_repaint_after(LOOK_EVERY);
    }

    fn answering(&self) -> bool {
        self.seen.as_ref().is_some_and(|(answers, _)| *answers)
    }

    /// What MCP clients read now, said when hovered.
    fn hover(&self) -> String {
        match &self.seen {
            Some((true, Some(share))) => format!(
                "Shared via MCP: clients read {}{}",
                share.what,
                share
                    .until_ms
                    .map_or(String::new(), |u| format!(", until {}", times::clock(u)))
            ),
            Some((true, None)) => "The MCP server runs, started outside this app".into(),
            _ => "Share via MCP: let MCP clients on this PC read the text of what the \
                  search found"
                .into(),
        }
    }

    fn opened(&mut self, store: &Store) {
        self.open = true;
        self.said = None;
        self.minutes = store.mcp().map_or(60, |m| m.share_minutes);
        // Read again, as keys may be added meanwhile; who added one wants
        // it first.
        let had = self.has_keys;
        self.has_keys = crate::ui::has_keys(store);
        if self.has_keys != had {
            self.with_key = self.has_keys;
        }
    }

    /// The button among those of the search options: whether it was
    /// clicked, which opens what would be shared.
    pub fn button(&mut self, ui: &mut Ui, store: &Store) -> bool {
        let clicked = icon_button(ui, false, self.answering())
            .on_hover_text(self.hover())
            .clicked();
        if clicked {
            self.opened(store);
        }
        clicked
    }

    /// Keeps looking whether something is shared; in the bar at `place`,
    /// only while it is, a button saying so; under the search field, what
    /// would be shared, or what is, once asked for. `wanted` is what the
    /// search finds now, or why nothing.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        place: Rect,
        field: Rect,
        store: &Store,
        archive: &Path,
        wanted: impl FnOnce() -> Result<Share, String>,
    ) {
        self.look(ui.ctx(), store);
        let mut shown = None;
        if self.answering() {
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(place)
                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
            );
            let button = icon_button(&mut child, self.open, true).on_hover_text(self.hover());
            if button.clicked() {
                match self.open {
                    true => self.open = false,
                    false => self.opened(store),
                }
            }
            shown = Some(button);
        }
        if self.open {
            self.panel(ui, field, shown.as_ref(), store, archive, wanted);
        }
    }

    fn panel(
        &mut self,
        ui: &Ui,
        field: Rect,
        button: Option<&egui::Response>,
        store: &Store,
        archive: &Path,
        wanted: impl FnOnce() -> Result<Share, String>,
    ) {
        let mut close = false;
        let shown = egui::Area::new(egui::Id::unique("share via mcp"))
            .order(egui::Order::Foreground)
            .fixed_pos(field.left_bottom() + egui::vec2(0.0, 6.0))
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(16.0)
                    .show(ui, |ui| {
                        ui.set_width((field.width() - 32.0).max(300.0));
                        ui.horizontal(|ui| {
                            let (rect, _) = ui
                                .allocate_exact_size(egui::vec2(14.0, 14.0), egui::Sense::hover());
                            crate::chrome::share(ui.painter(), rect, ui.visuals().text_color());
                            ui.label(RichText::new("Share via MCP").strong());
                        });
                        ui.add_space(8.0);
                        close = self.inside(ui, store, archive, wanted);
                    });
            });
        let rect = shown.response.rect;
        let away = ui.input(|i| {
            i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p))
        }) && !button.is_some_and(|b| b.hovered());
        if close || away || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.open = false;
            self.passphrase = Zeroizing::default();
        }
    }

    /// The sources to share, one toggle each, with the icons of the lanes.
    fn sources_row(&mut self, ui: &mut Ui, busy: bool) {
        ui.horizontal(|ui| {
            ui.label("Share");
            ui.add_space(4.0);
            let list = source_list(&self.sources);
            let mut flipped = None;
            for (i, (on, what, draw)) in list.into_iter().enumerate() {
                let hover = match on {
                    true => format!("{what}: shared"),
                    false => format!("{what}: not shared"),
                };
                let toggle = ui.add_enabled_ui(!busy, |ui| {
                    crate::chrome::icon_button(ui, &hover, on, draw)
                        .on_hover_cursor(CursorIcon::PointingHand)
                });
                if toggle.inner.clicked() {
                    flipped = Some(i);
                }
            }
            match flipped {
                Some(0) => self.sources.screens ^= true,
                Some(1) => self.sources.microphone ^= true,
                Some(2) => self.sources.system_audio ^= true,
                _ => {}
            }
        });
        if !self.sources.any() {
            ui.colored_label(ui.visuals().warn_fg_color, "Nothing chosen to share.");
        }
    }

    /// Whether to close.
    fn inside(
        &mut self,
        ui: &mut Ui,
        store: &Store,
        archive: &Path,
        wanted: impl FnOnce() -> Result<Share, String>,
    ) -> bool {
        let mut close = false;
        let busy = self.doing.is_some();
        let recorder = crate::settings::recorder();
        match (&self.seen, &recorder) {
            (_, None) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    "wayrecall is not in ~/.local/bin nor in PATH",
                );
            }
            (None, _) => {
                ui.spinner();
            }
            (Some((true, share)), Some(recorder)) => {
                match share {
                    Some(share) => {
                        ui.label(format!("MCP clients read {}.", share.what));
                        ui.horizontal(|ui| {
                            ui.weak("From");
                            for (on, what, draw) in source_list(&share.sources) {
                                if on {
                                    let (rect, icon) = ui.allocate_exact_size(
                                        egui::vec2(16.0, 16.0),
                                        egui::Sense::hover(),
                                    );
                                    draw(ui.painter(), rect.shrink(1.0), ui.visuals().text_color());
                                    icon.on_hover_text(what);
                                }
                            }
                        });
                        if let Some(until) = share.until_ms {
                            ui.weak(format!("Until {}, then it stops by itself.", clock(until)));
                        }
                    }
                    None => {
                        ui.label("The MCP server runs, started outside this app.");
                    }
                }
                ui.add_space(4.0);
                ui.weak("To share something else, stop this first.");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let stop = ui
                        .add_enabled(!busy, egui::Button::new("Stop sharing"))
                        .on_hover_cursor(CursorIcon::PointingHand);
                    if stop.clicked() {
                        let (recorder, archive) = (recorder.clone(), archive.to_owned());
                        self.said = None;
                        self.doing = Some(later(ui.ctx(), move || {
                            let args = vec!["mcp".to_owned(), "stop".to_owned()];
                            crate::settings::wayrecall(&recorder, &archive, &args)
                                .map(|()| "Stopped.".to_owned())
                        }));
                    }
                    if busy {
                        ui.spinner();
                    }
                });
            }
            (Some((false, _)), Some(recorder)) => match wanted() {
                Err(why) => {
                    ui.weak(why);
                }
                Ok(mut share) => {
                    ui.label(format!(
                        "MCP clients on this PC will read the text of {}, and nothing else.",
                        share.what
                    ));
                    ui.add_space(8.0);
                    self.sources_row(ui, busy);
                    share.sources = self.sources;
                    let some = self.sources.any();
                    ui.add_space(4.0);
                    let until = times::now_ms() + u64::from(self.minutes) * 60_000;
                    ui.weak(format!(
                        "Secrets are hidden as set in Settings, MCP. It stops by itself after \
                         {}, at {}. Only text, never pictures.",
                        crate::mcp::minutes(self.minutes),
                        clock(until)
                    ));
                    ui.add_space(10.0);
                    let mut go = false;
                    let (hint, unlocks) = match self.with_key {
                        true => (
                            "PIN of the security key",
                            "The security key, with its PIN, unlocks the archive for the server.",
                        ),
                        false => (
                            "passphrase",
                            "The passphrase unlocks the archive for the server.",
                        ),
                    };
                    ui.horizontal(|ui| {
                        let field = ui.add_enabled(
                            !busy,
                            egui::TextEdit::singleline(&mut *self.passphrase)
                                .id_salt(("share secret", self.with_key))
                                .password(true)
                                .hint_text(hint)
                                .desired_width(200.0),
                        );
                        let typed = !self.passphrase.trim().is_empty();
                        go = field.lost_focus()
                            && typed
                            && some
                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let share_button =
                            egui::Button::new(RichText::new("Share").color(Color32::BLACK))
                                .fill(ACCENT)
                                .min_size(egui::vec2(70.0, 24.0));
                        go |= ui
                            .add_enabled(!busy && typed && some, share_button)
                            .on_hover_text(unlocks)
                            .on_disabled_hover_text(match some {
                                true => unlocks,
                                false => "Choose at least one source to share.",
                            })
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .clicked();
                        if busy {
                            ui.spinner();
                            if self.touching.load(Ordering::Relaxed) {
                                ui.label("Touch the security key");
                            }
                        }
                    });
                    if self.has_keys && !busy {
                        let other = match self.with_key {
                            true => "Use the passphrase",
                            false => "Use a security key",
                        };
                        if ui.link(other).clicked() {
                            self.with_key = !self.with_key;
                            self.passphrase = Zeroizing::default();
                            self.said = None;
                        }
                    }
                    if go {
                        let typed = std::mem::take(&mut self.passphrase);
                        let secret = match self.with_key {
                            true => {
                                self.touching.store(false, Ordering::Relaxed);
                                Secret::Key {
                                    pin: Zeroizing::new(
                                        typed.trim_end_matches(['\r', '\n']).to_owned(),
                                    ),
                                    touching: self.touching.clone(),
                                }
                            }
                            // Pasted ones often come with a line break.
                            false => Secret::Passphrase(Zeroizing::new(typed.trim().to_owned())),
                        };
                        let (recorder, archive) = (recorder.clone(), archive.to_owned());
                        let (store, minutes) = (store.clone(), self.minutes);
                        self.said = None;
                        self.doing = Some(later(ui.ctx(), move || {
                            crate::mcp::share(&recorder, &archive, &store, &secret, minutes, &share)
                                .map(|()| {
                                    "Shared. MCP clients run `wayrecall mcp`: Settings, MCP says \
                                 what to give them."
                                        .to_owned()
                                })
                        }));
                    }
                }
            },
        }
        match &self.said {
            Some(Ok(said)) => {
                ui.add_space(6.0);
                ui.weak(said);
            }
            Some(Err(e)) => {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
            None => {}
        }
        ui.add_space(6.0);
        if ui.small_button("Close").clicked() {
            close = true;
        }
        close
    }
}

/// Each source: whether it is on, its name, its icon.
fn source_list(s: &Sources) -> [(bool, &'static str, crate::chrome::Draw); 3] {
    [
        (s.screens, "Text on the screens", crate::chrome::screen),
        (
            s.microphone,
            "Transcript of the microphone",
            crate::chrome::microphone,
        ),
        (
            s.system_audio,
            "Transcript of the system audio",
            crate::chrome::speaker,
        ),
    ]
}

/// A button with the share icon before its text.
fn icon_button(ui: &mut Ui, on: bool, shared: bool) -> egui::Response {
    let id = egui::IdSalt::new("share icon");
    let (text, color) = match shared {
        true => (RichText::new("MCP").color(ACCENT), Some(ACCENT)),
        false => (RichText::new("MCP"), None),
    };
    let shown = egui::Button::new((egui::Atom::custom(id, egui::vec2(14.0, 14.0)), text))
        .selected(on)
        .min_size(egui::vec2(0.0, 24.0))
        .atom_ui(ui);
    if let Some(rect) = shown.rect(id) {
        let color = color.unwrap_or_else(|| ui.visuals().widgets.style(&shown).fg_stroke.color);
        crate::chrome::share(ui.painter(), rect, color);
    }
    shown
        .response
        .clone()
        .on_hover_cursor(CursorIcon::PointingHand)
}

/// The time, with the day when not today.
fn clock(unix_ms: u64) -> String {
    let at = times::local(unix_ms);
    match at.date() == times::today() {
        true => at.strftime("%H:%M").to_string(),
        false => at.strftime("%-d %B %H:%M").to_string(),
    }
}
