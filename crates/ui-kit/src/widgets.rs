//! Widgets: the buttons, rows, bars and boxes the screens are made of.

use crate::draw;
use crate::theme::{self, Text, Theme};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, Response, Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

/// Wrapped text in a style. Returns its response (for hover help, never for clicks).
pub fn text(
    ui: &mut Ui,
    style: Text,
    s: impl Into<String>,
    color: Color32,
    width: f32,
) -> Response {
    let job = style.job(s, color, width);
    let galley = ui.painter().layout_job(job);
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    response
}

fn button_like(
    ui: &mut Ui,
    label: &str,
    style: Text,
    fill: Color32,
    hover_fill: Color32,
    ink: Color32,
    pad: egui::Vec2,
) -> Response {
    let galley = ui
        .painter()
        .layout_job(style.job(label, ink, f32::INFINITY));
    let size = galley.size() + pad * 2.0;
    let size = vec2(size.x, size.y.max(46.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let t = theme::current(ui.ctx());
    let fill = if response.hovered() { hover_fill } else { fill };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(t.radius_button), fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            CornerRadius::same(t.radius_button + 2),
            Stroke::new(2.0, t.accent.gamma_multiply(0.7)),
            StrokeKind::Outside,
        );
    }
    let pos = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, ink);
    let enabled = ui.is_enabled();
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The one primary action on a screen.
pub fn primary(ui: &mut Ui, label: &str) -> Response {
    let t = theme::current(ui.ctx());
    button_like(
        ui,
        label,
        Text::Strong,
        t.accent,
        t.accent_hover,
        t.accent_ink,
        vec2(24.0, 12.0),
    )
}

/// A secondary action.
pub fn secondary(ui: &mut Ui, label: &str) -> Response {
    let t = theme::current(ui.ctx());
    button_like(
        ui,
        label,
        Text::Button,
        t.control,
        t.object_detail,
        t.text_body,
        vec2(22.0, 12.0),
    )
}

/// A quiet action with no box (Stop, Look anyway).
pub fn quiet(ui: &mut Ui, label: &str) -> Response {
    let t = theme::current(ui.ctx());
    button_like(
        ui,
        label,
        Text::Button,
        Color32::TRANSPARENT,
        t.raised,
        t.text_dim,
        vec2(12.0, 12.0),
    )
}

/// A text link.
pub fn link(ui: &mut Ui, style: Text, label: &str) -> Response {
    let t = theme::current(ui.ctx());
    let galley = ui
        .painter()
        .layout_job(style.job(label, t.link, f32::INFINITY));
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::click());
    let color = if response.hovered() {
        t.accent_hover
    } else {
        t.link
    };
    let galley = ui
        .painter()
        .layout_job(style.job(label, color, f32::INFINITY));
    ui.painter().galley(rect.min, galley, color);
    if response.hovered() {
        let y = rect.bottom() - 2.0;
        ui.painter()
            .hline(rect.x_range(), y, Stroke::new(1.0, color));
    }
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A quiet link in a faint colour (More options).
pub fn faint_link(ui: &mut Ui, style: Text, label: &str) -> Response {
    let t = theme::current(ui.ctx());
    let galley = ui
        .painter()
        .layout_job(style.job(label, t.text_faint, f32::INFINITY));
    let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::click());
    let color = if response.hovered() {
        t.text_body
    } else {
        t.text_faint
    };
    let galley = ui
        .painter()
        .layout_job(style.job(label, color, f32::INFINITY));
    ui.painter().galley(rect.min, galley, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// "Back", top left.
pub fn back(ui: &mut Ui) -> Response {
    link(ui, Text::Body, "Back")
}

/// A big spoken answer: a title and a short line under it, the whole row clickable.
pub fn answer(ui: &mut Ui, title: &str, sub: &str, width: f32) -> Response {
    let t = theme::current(ui.ctx());
    let title_g = ui
        .painter()
        .layout_job(Text::Answer.job(title, t.text_body, width - 40.0));
    let sub_g = ui
        .painter()
        .layout_job(Text::Body.job(sub, t.text_dim, width - 40.0));
    let h = 18.0 + title_g.size().y + 2.0 + sub_g.size().y + 18.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(t.radius_row), t.raised);
    }
    let x = rect.left() + 20.0;
    ui.painter()
        .galley(pos2(x, rect.top() + 18.0), title_g.clone(), t.text_body);
    ui.painter().galley(
        pos2(x, rect.top() + 20.0 + title_g.size().y),
        sub_g,
        t.text_dim,
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// What a place row draws on its left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceIcon {
    /// A memory card.
    Card,
    /// A USB stick.
    Usb,
    /// A computer.
    Computer,
    /// A disk image.
    Image,
}

/// A quiet row in the "Somewhere else" list.
pub fn place(ui: &mut Ui, icon: PlaceIcon, title: &str, sub: &str, width: f32) -> Response {
    let t = theme::current(ui.ctx());
    let text_w = width - 28.0 - 56.0;
    let title_g = ui
        .painter()
        .layout_job(Text::Strong.job(title, t.text_body, text_w));
    let sub_g = ui
        .painter()
        .layout_job(Text::Small.job(sub, t.text_dim, text_w));
    let h = (title_g.size().y + 2.0 + sub_g.size().y).max(40.0) + 24.0;
    let (rect, response) = ui.allocate_exact_size(vec2(width, h), Sense::click());
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(t.radius_row), t.raised);
    }
    let icon_rect = Rect::from_min_size(
        pos2(rect.left() + 14.0, rect.center().y - 20.0),
        vec2(40.0, 40.0),
    );
    match icon {
        PlaceIcon::Card => {
            let r = Rect::from_center_size(icon_rect.center(), vec2(26.0, 34.0));
            draw::card_body(ui.painter(), r, &t, false);
        }
        PlaceIcon::Usb => draw::usb_stick(ui.painter(), icon_rect, &t),
        PlaceIcon::Computer => draw::computer(ui.painter(), icon_rect, &t),
        PlaceIcon::Image => draw::disk_image(ui.painter(), icon_rect, &t),
    }
    let x = icon_rect.right() + 16.0;
    let total = title_g.size().y + 2.0 + sub_g.size().y;
    let y = rect.center().y - total / 2.0;
    ui.painter()
        .galley(pos2(x, y), title_g.clone(), t.text_body);
    ui.painter()
        .galley(pos2(x, y + title_g.size().y + 2.0), sub_g, t.text_dim);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A progress bar, 6 px high.
pub fn progress(ui: &mut Ui, fraction: f32, width: f32) {
    let t = theme::current(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), t.control);
    let f = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if f > 0.0 {
        let fill = Rect::from_min_size(rect.min, vec2((rect.width() * f).max(6.0), 6.0));
        ui.painter()
            .rect_filled(fill, CornerRadius::same(3), t.accent);
    }
}

/// A progress bar for work whose length isn't known yet: a short segment glides along the
/// track, so it's clear something is happening.
pub fn progress_busy(ui: &mut Ui, width: f32) {
    let t = theme::current(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(width, 6.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), t.control);
    let seg = rect.width() * 0.22;
    let time = ui.input(|i| i.time) as f32;
    // Ease back and forth over 1.6 seconds.
    let phase = (time / 1.6).fract();
    let k = 0.5 - 0.5 * (phase * std::f32::consts::TAU).cos();
    let x = rect.left() + (rect.width() - seg) * k;
    let fill = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(seg, 6.0));
    ui.painter()
        .rect_filled(fill, CornerRadius::same(3), t.accent);
    ui.ctx().request_repaint();
}

/// A check box with a title and an optional line under it.
pub fn check(ui: &mut Ui, on: &mut bool, title: &str, sub: Option<&str>, width: f32) -> Response {
    let t = theme::current(ui.ctx());
    let text_w = width - 34.0;
    let title_g = ui
        .painter()
        .layout_job(Text::Body.job(title, t.text_body, text_w));
    let sub_g = sub.map(|s| {
        ui.painter()
            .layout_job(Text::Small.job(s, t.text_dim, text_w))
    });
    let h = title_g.size().y + sub_g.as_ref().map_or(0.0, |g| g.size().y + 2.0);
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, h.max(22.0)), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let boxr = Rect::from_min_size(pos2(rect.left(), rect.top() + 2.0), vec2(18.0, 18.0));
    if *on {
        ui.painter()
            .rect_filled(boxr, CornerRadius::same(5), t.accent);
        draw::tick(ui.painter(), boxr.shrink(1.0), t.accent_ink);
    } else {
        let edge = if response.hovered() {
            t.text_dim
        } else {
            t.object_metal
        };
        ui.painter().rect_stroke(
            boxr,
            CornerRadius::same(5),
            Stroke::new(1.5, edge),
            StrokeKind::Inside,
        );
    }
    let x = boxr.right() + 14.0;
    ui.painter()
        .galley(pos2(x, rect.top()), title_g.clone(), t.text_body);
    if let Some(g) = sub_g {
        ui.painter()
            .galley(pos2(x, rect.top() + title_g.size().y + 2.0), g, t.text_dim);
    }
    let checked = *on;
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, checked, title));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Two or three choices side by side; returns true when the choice changed.
pub fn segmented(ui: &mut Ui, selected: &mut usize, labels: &[&str]) -> bool {
    let t = theme::current(ui.ctx());
    let galleys: Vec<_> = labels
        .iter()
        .map(|l| {
            ui.painter()
                .layout_job(Text::Small.job(*l, t.text_body, f32::INFINITY))
        })
        .collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 28.0).collect();
    let total = widths.iter().sum::<f32>() + 4.0 * (labels.len().saturating_sub(1)) as f32 + 6.0;
    let (rect, _) = ui.allocate_exact_size(vec2(total, 34.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(9), theme::hex(0x2A2A2C));
    let mut x = rect.left() + 3.0;
    let mut changed = false;
    for (i, (g, w)) in galleys.into_iter().zip(widths).enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(w, 28.0));
        let resp = ui.interact(r, ui.scope_id().with(("seg", i)), Sense::click());
        let sel = *selected == i;
        let label = labels.get(i).copied().unwrap_or("");
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, sel, label));
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        if *selected == i {
            ui.painter()
                .rect_filled(r, CornerRadius::same(7), t.object_detail);
        } else if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(7), t.raised);
        }
        ui.painter()
            .galley(r.center() - g.size() / 2.0, g, t.text_body);
        x += w + 4.0;
    }
    changed
}

/// A line with a green tick in front: a plain promise ("Oopsie only reads the card").
pub fn promise(ui: &mut Ui, s: &str, width: f32) {
    let t = theme::current(ui.ctx());
    let g = ui
        .painter()
        .layout_job(Text::Body.job(s, t.text_soft, width - 30.0));
    let (rect, _) = ui.allocate_exact_size(vec2(width, g.size().y.max(22.0)), Sense::hover());
    draw::tick(
        ui.painter(),
        Rect::from_min_size(pos2(rect.left(), rect.top() + 2.0), vec2(18.0, 18.0)),
        t.good,
    );
    ui.painter()
        .galley(pos2(rect.left() + 30.0, rect.top()), g, t.text_soft);
}

/// The bottom action bar: a darker strip with a hairline above it.
pub fn bottom_bar(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let t = theme::current(ui.ctx());
    egui::Frame::new()
        .fill(t.title_bar)
        .inner_margin(egui::Margin::symmetric(40, 16))
        .show(ui, |ui| {
            let top = ui.max_rect().top() - 16.0;
            ui.painter().hline(
                ui.max_rect().x_range().expand(40.0),
                top,
                Stroke::new(1.0, t.hairline),
            );
            ui.set_width(ui.available_width());
            add(ui);
        });
}

/// Paints a small tag on a thumbnail (Partly damaged).
pub fn tag(painter: &egui::Painter, at: egui::Pos2, s: &str, theme: &Theme) {
    let g = painter.layout_job(Text::Tag.job(s, theme.warning_text, f32::INFINITY));
    let r = Rect::from_min_size(at - vec2(0.0, g.size().y + 4.0), g.size() + vec2(12.0, 4.0));
    painter.rect_filled(r, CornerRadius::same(4), theme.window);
    painter.galley(r.min + vec2(6.0, 2.0), g, theme.warning_text);
}

/// Paints centred text in a rect, for placeholders.
pub fn centred(painter: &egui::Painter, rect: Rect, s: &str, style: Text, color: Color32) {
    let g = painter.layout_job(style.job(s, color, rect.width()));
    let pos = Align2::CENTER_CENTER
        .anchor_size(rect.center(), g.size())
        .min;
    painter.galley(pos, g, color);
}
