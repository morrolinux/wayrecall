//! Scenes as cards, by day, the newest first; or those found.

use eframe::egui::{
    self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, Ui,
};
use jiff::civil::Date;
use wayrecall_view::{printable, Day, Scene, SceneHit};

use crate::composite::{Layout, Placed};
use crate::scene::View;
use crate::times;
use crate::ui::{self, Open, ACCENT};
use crate::worker::Size;

const CARD: egui::Vec2 = vec2(250.0, 190.0);
const PICTURE: f32 = 141.0;
const SPACE: f32 = 12.0;
const TITLE: f32 = 38.0;
const SCRUB: f32 = 74.0;
/// Height of a day not read yet.
const GUESS: f32 = 300.0;

/// What a click asks for.
struct Chosen {
    date: Date,
    scene: Scene,
    at: u64,
    screen: Option<String>,
}

pub fn show(open: &mut Open, ui: &mut Ui) {
    let mut chosen = None;
    if let Some(results) = open.search.results.take() {
        egui::CentralPanel::default().show(ui, |ui| {
            match &results {
                Ok(found) if found.is_empty() => {
                    ui.centered_and_justified(|ui| ui.weak("Nothing found"));
                }
                Ok(found) => chosen = results_grid(open, ui, found),
                Err(why) => {
                    ui.centered_and_justified(|ui| ui.weak(why));
                }
            };
        });
        if open.search.results.is_none() {
            open.search.results = Some(results);
        }
    } else {
        egui::Panel::right("dates")
            .exact_size(SCRUB)
            .resizable(false)
            .show(ui, |ui| scrubber(open, ui));
        egui::CentralPanel::default().show(ui, |ui| chosen = timeline(open, ui));
    }
    if let Some(c) = chosen {
        // The keys are for the scene now.
        ui.ctx().memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        let words = open.search.words.clone();
        open.view = Some(View::new(c.date, c.scene, c.at, c.screen, &words));
    }
}

fn columns(width: f32) -> usize {
    (((width + SPACE) / (CARD.x + SPACE)) as usize).max(1)
}

fn height(open: &Open, date: Date, columns: usize) -> f32 {
    match open.days.get(&date) {
        Some(day) if day.scenes.is_empty() => 0.0,
        Some(day) => TITLE + day.scenes.len().div_ceil(columns) as f32 * (CARD.y + SPACE),
        None => GUESS,
    }
}

fn timeline(open: &mut Open, ui: &mut Ui) -> Option<Chosen> {
    let dates = open.dates.clone();
    if dates.is_empty() {
        ui.centered_and_justified(|ui| ui.weak("Nothing recorded yet"));
        return None;
    }
    let columns = columns(ui.available_width() - 16.0);
    let heights: Vec<f32> = dates.iter().map(|d| height(open, *d, columns)).collect();
    let mut area = egui::ScrollArea::vertical().auto_shrink(false);
    if let Some(date) = open.jump.take() {
        let before = dates.iter().take_while(|d| **d > date).count();
        area = area.vertical_scroll_offset(heights[..before].iter().sum());
    }
    let mut chosen = None;
    area.show_viewport(ui, |ui, viewport| {
        ui.set_height(heights.iter().sum());
        let origin = ui.min_rect().left_top();
        let mut y = 0.0;
        for (date, height) in dates.iter().zip(&heights) {
            let top = y;
            y += height;
            if y < viewport.top() || top > viewport.bottom() {
                continue;
            }
            open.want_day(*date);
            let Some(day) = open.days.get(date) else {
                ui.painter().text(
                    origin + vec2(4.0, top + 10.0),
                    Align2::LEFT_TOP,
                    format!("{} ...", times::title(*date)),
                    FontId::proportional(17.0),
                    ui.visuals().weak_text_color(),
                );
                continue;
            };
            let (data, scenes) = (day.day.clone(), day.scenes.clone());
            if scenes.is_empty() {
                continue;
            }
            ui.painter().text(
                origin + vec2(4.0, top + 10.0),
                Align2::LEFT_TOP,
                times::title(*date),
                FontId::proportional(17.0),
                ui.visuals().strong_text_color(),
            );
            // Within a day, the newest first as well.
            for (i, scene) in scenes.iter().rev().enumerate() {
                let place = vec2(
                    (i % columns) as f32 * (CARD.x + SPACE),
                    top + TITLE + (i / columns) as f32 * (CARD.y + SPACE),
                );
                if place.y + CARD.y < viewport.top() || place.y > viewport.bottom() {
                    continue;
                }
                let rect = Rect::from_min_size(origin + place, CARD);
                if let Some(at) = card(open, ui, rect, &data, scene, None) {
                    chosen = Some(Chosen {
                        date: *date,
                        scene: scene.clone(),
                        at: at.0,
                        screen: at.1,
                    });
                }
            }
        }
    });
    chosen
}

fn results_grid(open: &mut Open, ui: &mut Ui, found: &[(Date, SceneHit)]) -> Option<Chosen> {
    let columns = columns(ui.available_width() - 16.0);
    let rows = found.len().div_ceil(columns);
    ui.label(ui::small(format!("{} scenes", found.len())));
    let mut chosen = None;
    egui::ScrollArea::vertical()
        .id_salt("results")
        .auto_shrink(false)
        .show_viewport(ui, |ui, viewport| {
            ui.set_height(rows as f32 * (CARD.y + SPACE));
            let origin = ui.min_rect().left_top();
            for (i, (date, hit)) in found.iter().enumerate() {
                let place = vec2(
                    (i % columns) as f32 * (CARD.x + SPACE),
                    (i / columns) as f32 * (CARD.y + SPACE),
                );
                if place.y + CARD.y < viewport.top() || place.y > viewport.bottom() {
                    continue;
                }
                let rect = Rect::from_min_size(origin + place, CARD);
                let Some(day) = open.days.get(date).map(|d| d.day.clone()) else {
                    open.want_day(*date);
                    ui.painter()
                        .rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
                    continue;
                };
                if let Some(at) = card(open, ui, rect, &day, &hit.scene, Some(hit)) {
                    chosen = Some(Chosen {
                        date: *date,
                        scene: hit.scene.clone(),
                        at: at.0,
                        screen: at.1,
                    });
                }
            }
        });
    chosen
}

/// When clicked: the moment, and the screen to look at.
fn card(
    open: &mut Open,
    ui: &mut Ui,
    rect: Rect,
    day: &Day,
    scene: &Scene,
    hit: Option<&SceneHit>,
) -> Option<(u64, Option<String>)> {
    let response = ui.interact(
        rect,
        ui.scope_id().with(("card", scene.start, hit.is_some())),
        Sense::click(),
    );
    let name = format!(
        "Scene at {}, {} minutes",
        times::clock(scene.start),
        scene.minutes()
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let picture = Rect::from_min_size(rect.min, vec2(rect.width(), PICTURE));
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 6.0, ui.visuals().faint_bg_color);
    painter.rect_filled(picture, 6.0, Color32::from_gray(12));

    // The best match: on a screen that is shown, if there is one.
    let shown = |m: &&wayrecall_view::Match| {
        scene.screens.contains(&m.source) && open.prefs.shows(&m.source)
    };
    let best = hit.and_then(|h| h.matches.iter().find(shown).or(h.matches.first()));
    let on_screen = best.filter(shown);
    let mut at = match best {
        Some(m) => m.first.clamp(scene.start, scene.end - 1),
        None => scene
            .cover
            .and_then(|i| day.shots.get(i))
            .map_or(scene.start, |s| s.unix_ms),
    };
    // Moving over a card goes through the scene.
    let mut progress = None;
    if let Some(pointer) = response.hover_pos().filter(|_| hit.is_none()) {
        let share = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        at = scene.start + ((scene.end - scene.start) as f32 * share) as u64;
        at = at.min(scene.end - 1);
        progress = Some(rect.left() + rect.width() * share);
    }
    let quote = best.map(|m| printable(&m.text)).or_else(|| {
        let said = day.said.iter().find(|s| scene.contains(s.unix_ms));
        said.map(|s| printable(&s.text))
    });
    match on_screen {
        // Where the words are.
        Some(m) => screen(
            open,
            &painter,
            picture,
            day,
            scene,
            &m.source,
            at,
            Size::Small,
        ),
        None if scene.screens.is_empty() => {
            let quote = quote.as_deref().unwrap_or("");
            paragraph(&painter, picture.shrink(10.0), quote, 14.0);
        }
        // All of them: which one matters cannot be told.
        None => {
            let mut placed = crate::scene::placed(day, scene, at);
            let wanted = |p: &Placed| open.prefs.shows(&p.name);
            // With none of them, as on another PC, all.
            if placed.iter().any(wanted) {
                placed.retain(wanted);
            }
            let layout = Layout::new(placed);
            let whole = layout.area(picture.shrink(2.0));
            let size = match layout.screens.len() {
                1 => Size::Small,
                _ => Size::Tiny,
            };
            for s in &layout.screens {
                let place = layout.rect(s, whole).shrink(0.5);
                screen(open, &painter, place, day, scene, &s.name, at, size);
            }
        }
    }
    // Above the pictures.
    if let Some(x) = progress {
        painter.vline(x, picture.y_range(), Stroke::new(1.5, ACCENT));
    }
    voice(&painter, picture, day, scene);

    let mut title = format!("{}  {} min", times::clock(scene.start), scene.minutes());
    if hit.is_some() {
        title = format!("{}  {title}", times::local(scene.start).strftime("%-d %b"));
    }
    if !scene.tracks.is_empty() {
        title += "  voice";
    }
    let below = rect.left_top() + vec2(8.0, PICTURE + 5.0);
    painter.text(
        below,
        Align2::LEFT_TOP,
        title,
        FontId::proportional(13.0),
        ui.visuals().strong_text_color(),
    );
    let font = FontId::proportional(12.0);
    let mut job = egui::text::LayoutJob {
        wrap: egui::text::TextWrapping::truncate_at_width(rect.width() - 16.0),
        ..Default::default()
    };
    match hit {
        Some(h) => {
            let seen = h
                .matches
                .iter()
                .filter(|m| scene.screens.contains(&m.source))
                .count();
            let heard = h.matches.len() - seen;
            let plain = Color32::from_gray(200);
            let mut counts = String::new();
            for (glyph, n) in [("🖵", seen), ("🎤", heard)] {
                if n > 0 {
                    counts += &format!("{glyph} {n}  ");
                }
            }
            job.append(
                &counts,
                0.0,
                format(&font, ui.visuals().strong_text_color()),
            );
            let words = crate::scene::terms(&open.search.words);
            let quote = quote.unwrap_or_default();
            let near = near_mark(&quote, &words);
            if near.len() < quote.len() {
                job.append("…", 0.0, format(&font, plain));
            }
            marked(&mut job, near, &words, &font, plain);
        }
        None => job.append(
            &scene.screens.join(" "),
            0.0,
            format(&font, ui.visuals().weak_text_color()),
        ),
    }
    let galley = painter.layout_job(job);
    painter.galley(below + vec2(0.0, 19.0), galley, Color32::GRAY);
    if response.hovered() {
        painter.rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.5, ACCENT),
            StrokeKind::Inside,
        );
    }
    response
        .clicked()
        .then(|| (at, on_screen.map(|m| m.source.clone())))
}

/// One screen of a card: its picture, or else its text.
#[allow(clippy::too_many_arguments)]
fn screen(
    open: &mut Open,
    painter: &egui::Painter,
    rect: Rect,
    day: &Day,
    scene: &Scene,
    name: &str,
    at: u64,
    size: Size,
) {
    painter.rect_filled(rect, 1.0, Color32::from_gray(24));
    let Some(mut shot) = crate::scene::shot(day, scene, name, at) else {
        let since = scene.start.saturating_sub(SINCE);
        if let Some(page) = day.page_at(name, at, since) {
            crate::scene::skeleton(painter, rect, page, None, &[]);
        }
        return;
    };
    // The reduced one of about the same time is quicker to decode.
    if size == Size::Tiny {
        let near = day
            .shots_in(shot.unix_ms.saturating_sub(NEAR), shot.unix_ms + NEAR)
            .iter()
            .filter(|s| s.screen == name && !s.full);
        if let Some(thin) = near.min_by_key(|s| s.unix_ms.abs_diff(shot.unix_ms)) {
            shot = thin;
        }
    }
    if let Some(texture) = open.pictures.get(&open.worker, shot, size) {
        let inner = ui::fit(texture.resolution_vec2(), rect);
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture.id(), inner, uv, Color32::WHITE);
    }
}

/// Close enough, on a card.
const NEAR: u64 = 30_000;

/// A picture may have been stored this long before, if nothing changed.
pub const SINCE: u64 = 6 * 60 * 1000;

fn paragraph(painter: &egui::Painter, rect: Rect, text: &str, size: f32) {
    let galley = painter.layout(
        text.to_owned(),
        FontId::proportional(size),
        Color32::from_gray(190),
        rect.width(),
    );
    painter
        .with_clip_rect(rect)
        .galley(rect.min, galley, Color32::GRAY);
}

/// When somebody spoke, along the bottom.
fn voice(painter: &egui::Painter, rect: Rect, day: &Day, scene: &Scene) {
    let length = (scene.end - scene.start).max(1) as f32;
    for said in day.said.iter().filter(|s| scene.contains(s.unix_ms)) {
        let x = |at: u64| {
            let share = at.saturating_sub(scene.start) as f32 / length;
            rect.left() + rect.width() * share.min(1.0)
        };
        let bar = Rect::from_min_max(
            pos2(x(said.unix_ms), rect.bottom() - 4.0),
            pos2(x(said.end()).max(x(said.unix_ms) + 1.5), rect.bottom()),
        );
        painter.rect_filled(bar, 0.0, color(&said.track));
    }
}

pub fn color(track: &str) -> Color32 {
    if track == "microphone" {
        Color32::from_rgb(110, 200, 140)
    } else {
        Color32::from_rgb(110, 160, 240)
    }
}

/// Days along the right side: clicking goes there.
fn scrubber(open: &mut Open, ui: &mut Ui) {
    let (Some(newest), Some(oldest)) = (open.dates.first().copied(), open.dates.last().copied())
    else {
        return;
    };
    let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
    let span = (newest - oldest).get_days().max(1) as f32;
    let inner = rect.shrink2(vec2(6.0, 14.0));
    let y = |d: Date| inner.top() + (newest - d).get_days() as f32 / span * inner.height();
    let painter = ui.painter_at(rect);
    let mut last_label = f32::MIN;
    for date in &open.dates {
        let at = y(*date);
        painter.hline(
            inner.right() - 10.0..=inner.right(),
            at,
            Stroke::new(1.5, Color32::from_gray(120)),
        );
        if at - last_label >= 16.0 {
            painter.text(
                pos2(inner.right() - 14.0, at),
                Align2::RIGHT_CENTER,
                date.strftime("%-d %b").to_string(),
                FontId::proportional(11.0),
                ui.visuals().weak_text_color(),
            );
            last_label = at;
        }
    }
    if let Some(p) = response.interact_pointer_pos() {
        open.jump = open
            .dates
            .iter()
            .copied()
            .min_by(|a, b| (y(*a) - p.y).abs().total_cmp(&(y(*b) - p.y).abs()));
    }
}

fn format(font: &FontId, color: Color32) -> egui::TextFormat {
    egui::TextFormat::simple(font.clone(), color)
}

/// Where in the text a word begins with one of the words searched for, and
/// how long that part is, in bytes.
fn marks(text: &str, words: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    let ends = text.char_indices().map(Some).chain([None]);
    for next in ends {
        let alnum = next.is_some_and(|(_, c)| c.is_alphanumeric());
        match (start, next) {
            (None, Some((at, _))) if alnum => start = Some(at),
            (Some(from), _) if !alnum => {
                let to = next.map_or(text.len(), |(at, _)| at);
                let word = &text[from..to];
                let lower = word.to_lowercase();
                let longest = words
                    .iter()
                    .filter(|w| lower.starts_with(w.as_str()))
                    .map(|w| w.chars().count())
                    .max();
                if let Some(n) = longest {
                    let length = word.char_indices().nth(n).map_or(word.len(), |(i, _)| i);
                    out.push((from, length));
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// The text from a little before the first mark: it must not be cut off.
fn near_mark<'a>(text: &'a str, words: &[String]) -> &'a str {
    const BEFORE: usize = 12;
    let Some((at, _)) = marks(text, words).first().copied() else {
        return text;
    };
    let chars: Vec<usize> = text[..at].char_indices().map(|(i, _)| i).collect();
    if chars.len() <= BEFORE {
        return text;
    }
    // From the start of a word, if there is one near.
    let from = chars[chars.len() - BEFORE];
    let from = text[from..at]
        .find(' ')
        .map_or(from, |space| from + space + 1);
    &text[from..]
}

/// The text, with the words searched for standing out.
fn marked(
    job: &mut egui::text::LayoutJob,
    text: &str,
    words: &[String],
    font: &FontId,
    plain: Color32,
) {
    let mut done = 0;
    for (from, length) in marks(text, words) {
        job.append(&text[done..from], 0.0, format(font, plain));
        job.append(&text[from..from + length], 0.0, format(font, ACCENT));
        done = from + length;
    }
    job.append(&text[done..], 0.0, format(font, plain));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_where_words_begin() {
        let words = vec!["19gb".to_owned(), "vr".to_owned()];
        let text = "19GB di VRAM, non 219GB";
        let found: Vec<&str> = marks(text, &words)
            .into_iter()
            .map(|(at, n)| &text[at..at + n])
            .collect();
        assert_eq!(found, ["19GB", "VR"]);
        assert!(marks("più è", &["è".to_owned()]).len() == 1);
    }

    #[test]
    fn starts_near_the_mark() {
        let words = vec!["mini".to_owned()];
        let text = "una frase piuttosto lunga prima di un Mini";
        let near = near_mark(text, &words);
        assert!(
            near.starts_with("di un") || near.starts_with("prima"),
            "{near}"
        );
        assert_eq!(near_mark("un Mini", &words), "un Mini");
    }
}
