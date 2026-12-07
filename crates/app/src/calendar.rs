//! A month to pick a day from.

use eframe::egui::{self, CursorIcon, RichText, Ui};
use jiff::civil::Date;
use jiff::Span;

use crate::times;

const DAY: egui::Vec2 = egui::vec2(30.0, 24.0);

/// Shows the month of `shown`, which the arrows change; gives the day
/// clicked. `chosen` stands out, and so does today.
pub fn month(ui: &mut Ui, shown: &mut Date, chosen: Option<Date>) -> Option<Date> {
    let first = shown.first_of_month();
    let mut picked = None;
    ui.horizontal(|ui| {
        let arrow = |ui: &mut Ui, glyph: &str, what: &str| {
            ui.add(egui::Button::new(glyph).frame(false).min_size(DAY))
                .on_hover_text(what)
                .on_hover_cursor(CursorIcon::PointingHand)
                .clicked()
        };
        if arrow(ui, "⏴", "The month before") {
            *shown = first.checked_sub(Span::new().months(1)).unwrap_or(first);
        }
        // Between the arrows, as wide as the days.
        let title = RichText::new(first.strftime("%B %Y").to_string()).strong();
        ui.add_sized(
            egui::vec2(DAY.x * 5.0 + ui.spacing().item_spacing.x * 4.0, DAY.y),
            egui::Label::new(title).selectable(false),
        );
        if arrow(ui, "⏵", "The month after") {
            *shown = first.checked_add(Span::new().months(1)).unwrap_or(first);
        }
    });
    let today = times::today();
    egui::Grid::new(("calendar", first))
        .num_columns(7)
        .spacing([2.0, 2.0])
        .show(ui, |ui| {
            for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                ui.add_sized(
                    DAY,
                    egui::Label::new(RichText::new(name).small().weak()).selectable(false),
                );
            }
            ui.end_row();
            let blank = first.weekday().to_monday_zero_offset();
            for _ in 0..blank {
                ui.allocate_space(DAY);
            }
            for n in 1..=first.days_in_month() {
                let day = first.with().day(n).build().unwrap_or(first);
                let mut text = RichText::new(n.to_string());
                if day == today {
                    text = text.strong().underline();
                }
                let button = egui::Button::selectable(chosen == Some(day), text).min_size(DAY);
                if ui
                    .add(button)
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
                {
                    picked = Some(day);
                }
                if (blank + n) % 7 == 0 {
                    ui.end_row();
                }
            }
        });
    picked
}
