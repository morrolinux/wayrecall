//! The window's own frame, in the bar: moved by dragging the bar, sized from
//! its edges, with its buttons drawn here; and the icons no font draws well.

use eframe::egui::{
    self, pos2, vec2, Color32, CursorIcon, Painter, Rect, ResizeDirection, Sense, Shape, Stroke,
    Ui, ViewportCommand,
};

/// Thickness of the edges that size the window.
const EDGE: f32 = 5.0;
pub const BUTTON: egui::Vec2 = vec2(28.0, 24.0);

fn maximized(ui: &Ui) -> bool {
    ui.input(|i| i.viewport().maximized.unwrap_or(false))
}

/// Dragging an empty part of the bar moves the window; twice, it fills the
/// screen or stops. Call before what is in the bar, which comes first.
pub fn drag_area(ui: &mut Ui, rect: Rect) {
    let response = ui.interact(
        rect,
        ui.scope_id().with("move window"),
        Sense::click_and_drag(),
    );
    if response.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if response.double_clicked() {
        let to = !maximized(ui);
        ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(to));
    }
}

/// Close, fill the screen, hide: from the right.
pub fn window_buttons(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let close = button(ui, "Close", true, |p, r, c| {
        let r = r.shrink(1.5);
        p.line_segment([r.left_top(), r.right_bottom()], Stroke::new(1.4, c));
        p.line_segment([r.right_top(), r.left_bottom()], Stroke::new(1.4, c));
    });
    if close.clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
    let full = maximized(ui);
    let what = if full { "Restore" } else { "Maximize" };
    let size = button(ui, what, false, |p, r, c| {
        let stroke = Stroke::new(1.2, c);
        if full {
            let back = Rect::from_min_max(r.min + vec2(3.0, 0.0), r.max - vec2(0.0, 3.0));
            let front = Rect::from_min_max(r.min + vec2(0.0, 3.0), r.max - vec2(3.0, 0.0));
            p.line_segment([back.left_top(), back.right_top()], stroke);
            p.line_segment([back.right_top(), back.right_bottom()], stroke);
            p.rect_stroke(front, 1.0, stroke, egui::StrokeKind::Middle);
        } else {
            p.rect_stroke(r, 1.0, stroke, egui::StrokeKind::Middle);
        }
    });
    if size.clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!full));
    }
    let hide = button(ui, "Minimize", false, |p, r, c| {
        p.hline(r.x_range(), r.bottom() - 1.0, Stroke::new(1.4, c));
    });
    if hide.clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
}

/// A round button of the window, with what `draw` draws in a small square.
fn button(
    ui: &mut Ui,
    what: &str,
    danger: bool,
    draw: impl Fn(&Painter, Rect, Color32),
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(26.0, 24.0), Sense::click());
    let response = response.on_hover_text(what);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, what));
    let painter = ui.painter();
    let hovered = response.hovered();
    if hovered {
        let fill = if danger {
            Color32::from_rgb(196, 43, 28)
        } else {
            Color32::from_gray(60)
        };
        painter.circle_filled(rect.center(), 10.0, fill);
    }
    let ink = if hovered {
        Color32::WHITE
    } else {
        Color32::from_gray(190)
    };
    draw(
        painter,
        Rect::from_center_size(rect.center(), vec2(9.0, 9.0)),
        ink,
    );
    response
}

/// The edges and corners size the window. Call last: they are above the rest.
pub fn edges(ui: &mut Ui) {
    if maximized(ui) || ui.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
        return;
    }
    let all = ui.ctx().content_rect();
    let (l, r, t, b) = (all.left(), all.right(), all.top(), all.bottom());
    let corner = EDGE * 3.0;
    use ResizeDirection as D;
    let zones = [
        (
            D::NorthWest,
            Rect::from_min_max(pos2(l, t), pos2(l + corner, t + corner)),
        ),
        (
            D::NorthEast,
            Rect::from_min_max(pos2(r - corner, t), pos2(r, t + corner)),
        ),
        (
            D::SouthWest,
            Rect::from_min_max(pos2(l, b - corner), pos2(l + corner, b)),
        ),
        (
            D::SouthEast,
            Rect::from_min_max(pos2(r - corner, b - corner), pos2(r, b)),
        ),
        (D::North, Rect::from_min_max(pos2(l, t), pos2(r, t + EDGE))),
        (D::South, Rect::from_min_max(pos2(l, b - EDGE), pos2(r, b))),
        (D::West, Rect::from_min_max(pos2(l, t), pos2(l + EDGE, b))),
        (D::East, Rect::from_min_max(pos2(r - EDGE, t), pos2(r, b))),
    ];
    // The corners first: where they overlap the sides, they win.
    for (i, (direction, zone)) in zones.into_iter().enumerate() {
        let response = ui.interact(zone, ui.scope_id().with(("edge", i)), Sense::drag());
        let icon = match direction {
            D::North | D::South => CursorIcon::ResizeVertical,
            D::East | D::West => CursorIcon::ResizeHorizontal,
            D::NorthWest | D::SouthEast => CursorIcon::ResizeNwSe,
            D::NorthEast | D::SouthWest => CursorIcon::ResizeNeSw,
        };
        if response.hovered() || response.dragged() {
            ui.ctx().set_cursor_icon(icon);
        }
        if response.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

/// A button of the bar with a drawn icon.
pub fn icon_button(
    ui: &mut Ui,
    what: &str,
    on: bool,
    draw: impl Fn(&Painter, Rect, Color32),
) -> egui::Response {
    let response = ui
        .add(egui::Button::new("").min_size(BUTTON).selected(on))
        .on_hover_text(what);
    let ink = if on {
        ui.visuals().selection.stroke.color
    } else {
        ui.visuals().widgets.style(&response).fg_stroke.color
    };
    let square = Rect::from_center_size(response.rect.center(), vec2(14.0, 14.0));
    draw(ui.painter(), square, ink);
    response
}

/// A closed padlock.
pub fn padlock(p: &Painter, r: Rect, c: Color32) {
    let body = Rect::from_min_max(pos2(r.left() + 1.0, r.top() + 6.0), r.right_bottom());
    p.rect_filled(body, 2.0, c);
    let center = pos2(r.center().x, r.top() + 6.0);
    let radius = r.width() / 2.0 - 3.5;
    let points: Vec<_> = (0..=16)
        .map(|i| {
            let a = std::f32::consts::PI * (1.0 + i as f32 / 16.0);
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    p.add(Shape::line(points, Stroke::new(1.8, c)));
    // The hole for the key.
    p.circle_filled(body.center(), 1.4, Color32::from_gray(30));
}

/// Three sliders, as for settings.
pub fn sliders(p: &Painter, r: Rect, c: Color32) {
    let stroke = Stroke::new(1.5, c);
    for (i, knob) in [0.7f32, 0.3, 0.55].into_iter().enumerate() {
        let y = r.top() + 2.0 + i as f32 * (r.height() - 4.0) / 2.0;
        p.hline(r.x_range(), y, stroke);
        let x = r.left() + r.width() * knob;
        p.line_segment([pos2(x, y - 3.0), pos2(x, y + 3.0)], Stroke::new(2.5, c));
    }
}

/// Three dots joined: one shared with two.
pub fn share(p: &Painter, r: Rect, c: Color32) {
    let (w, h) = (r.width(), r.height());
    let from = pos2(r.left() + w * 0.2, r.center().y);
    let to = [
        pos2(r.right() - w * 0.2, r.top() + h * 0.18),
        pos2(r.right() - w * 0.2, r.bottom() - h * 0.18),
    ];
    let stroke = Stroke::new(1.4, c);
    for end in to {
        p.line_segment([from, end], stroke);
    }
    let radius = w * 0.15;
    for dot in [from, to[0], to[1]] {
        p.circle_filled(dot, radius, c);
    }
}

/// Draws an icon in a square.
pub type Draw = fn(&Painter, Rect, Color32);

/// A microphone on its stand.
pub fn microphone(p: &Painter, r: Rect, c: Color32) {
    let w = r.width();
    let head = Rect::from_center_size(
        pos2(r.center().x, r.top() + w * 0.3),
        vec2(w * 0.38, w * 0.6),
    );
    p.rect_filled(head, w * 0.19, c);
    let stroke = Stroke::new(1.3, c);
    let center = pos2(r.center().x, r.top() + w * 0.42);
    let radius = w * 0.33;
    let cup: Vec<_> = (0..=12)
        .map(|i| {
            let a = std::f32::consts::PI * (i as f32 / 12.0);
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    p.add(Shape::line(cup, stroke));
    let foot = r.top() + w * 0.95;
    p.line_segment(
        [
            pos2(r.center().x, center.y + radius),
            pos2(r.center().x, foot),
        ],
        stroke,
    );
    p.hline(
        r.center().x - w * 0.22..=r.center().x + w * 0.22,
        foot,
        stroke,
    );
}

/// A screen on its foot.
pub fn screen(p: &Painter, r: Rect, c: Color32) {
    let w = r.width();
    let face = Rect::from_min_max(
        r.left_top() + vec2(0.0, w * 0.08),
        pos2(r.right(), r.top() + w * 0.72),
    );
    p.rect_stroke(face, 1.5, Stroke::new(1.3, c), egui::StrokeKind::Inside);
    let foot = r.top() + w * 0.95;
    let stroke = Stroke::new(1.3, c);
    p.line_segment(
        [pos2(r.center().x, face.bottom()), pos2(r.center().x, foot)],
        stroke,
    );
    p.hline(
        r.center().x - w * 0.25..=r.center().x + w * 0.25,
        foot,
        stroke,
    );
}

/// A speaker, with the sound coming out.
pub fn speaker(p: &Painter, r: Rect, c: Color32) {
    let w = r.width();
    let mid = r.center().y;
    let left = r.left() + w * 0.05;
    let back = Rect::from_min_max(
        pos2(left, mid - w * 0.14),
        pos2(left + w * 0.21, mid + w * 0.14),
    );
    p.rect_filled(back, 0.0, c);
    let cone = vec![
        pos2(left + w * 0.2, mid - w * 0.14),
        pos2(left + w * 0.45, mid - w * 0.38),
        pos2(left + w * 0.45, mid + w * 0.38),
        pos2(left + w * 0.2, mid + w * 0.14),
    ];
    p.add(Shape::convex_polygon(cone, c, Stroke::NONE));
    let stroke = Stroke::new(1.2, c);
    let center = pos2(left + w * 0.42, mid);
    for radius in [w * 0.28, w * 0.48] {
        let arc: Vec<_> = (0..=8)
            .map(|i| {
                let a = -0.9 + 1.8 * i as f32 / 8.0;
                center + vec2(a.cos(), a.sin()) * radius
            })
            .collect();
        p.add(Shape::line(arc, stroke));
    }
}

/// A line across, for what is off.
pub fn struck(p: &Painter, r: Rect, c: Color32) {
    p.line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.5, c));
}
