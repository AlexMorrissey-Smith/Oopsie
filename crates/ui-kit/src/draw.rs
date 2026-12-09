//! Drawn objects: the memory card and its map, the USB stick, the computer, and small stroke
//! icons. Drawn in code so nothing is copied from anywhere.

use crate::theme::{Text, Theme};
use eframe::egui::{
    self, Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, Vec2, epaint::PathShape, pos2,
    vec2,
};

/// One square of the card map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Cell {
    /// Not read yet.
    #[default]
    Unread,
    /// Read, nothing found there.
    Checked,
    /// Read, and photos were found there.
    Found,
    /// Being read now.
    Now,
    /// Couldn't be read.
    Bad,
}

/// Columns in the card map.
pub const MAP_COLUMNS: usize = 16;
/// Squares in the card map.
pub const MAP_CELLS: usize = 288;

/// The notched outline of a memory card in `rect`, with rounded corners of `r`.
fn card_outline(rect: Rect, r: f32) -> Vec<Pos2> {
    let notch_x = rect.left() + rect.width() * 0.74;
    let notch_y = rect.top() + rect.height() * 0.15;
    let corners = [
        rect.left_top(),
        pos2(notch_x, rect.top()),
        pos2(rect.right(), notch_y),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    let mut out = Vec::with_capacity(corners.len() * 6);
    let n = corners.len();
    for i in 0..n {
        let prev = corners[(i + n - 1) % n];
        let here = corners[i];
        let next = corners[(i + 1) % n];
        let a = (prev - here).normalized();
        let b = (next - here).normalized();
        let start = here + a * r;
        let end = here + b * r;
        // A quadratic curve through the corner, sampled.
        for s in 0..=5 {
            let t = s as f32 / 5.0;
            let p = start.to_vec2() * (1.0 - t) * (1.0 - t)
                + here.to_vec2() * 2.0 * (1.0 - t) * t
                + end.to_vec2() * t * t;
            out.push(p.to_pos2());
        }
    }
    out
}

/// Draws the card body: notched shape, contact ridges along the top and the lock switch.
pub fn card_body(painter: &Painter, rect: Rect, theme: &Theme, ridges: bool) {
    let scale = rect.width() / 190.0;
    painter.add(Shape::Path(PathShape::convex_polygon(
        card_outline(rect, 10.0 * scale),
        theme.object,
        Stroke::NONE,
    )));
    if ridges {
        for i in 0..5 {
            let x = rect.left() + (14.0 + i as f32 * 21.0) * scale;
            let r =
                Rect::from_min_size(pos2(x, rect.top() + 6.0 * scale), vec2(12.0, 22.0) * scale);
            painter.rect_filled(r, CornerRadius::same(2), theme.object_detail);
        }
    }
    let lock = Rect::from_min_size(
        pos2(rect.left() - 5.0 * scale, rect.top() + rect.height() * 0.37),
        vec2(8.0, 34.0) * scale,
    );
    painter.rect_filled(lock, CornerRadius::same(2), theme.object_metal);
}

/// The memory card with its paper label: volume name and capacity (`"64"`, `"GB"`).
pub fn card(painter: &Painter, rect: Rect, theme: &Theme, name: &str, amount: &str, unit: &str) {
    card_body(painter, rect, theme, true);
    let s = rect.width() / 190.0;
    let label = Rect::from_min_max(
        pos2(rect.left() + 18.0 * s, rect.top() + 58.0 * s),
        pos2(rect.right() - 18.0 * s, rect.bottom() - 22.0 * s),
    );
    painter.rect_filled(label, CornerRadius::same((6.0 * s) as u8), theme.label);
    let inner = label.shrink(14.0 * s);
    let mut name_fmt = Text::Strong.format(theme.label_ink);
    name_fmt.font_id = egui::FontId::new(
        15.0 * s,
        crate::fonts::family(crate::fonts::Weight::Heavy, 15.0),
    );
    name_fmt.extra_letter_spacing = 0.2;
    let mut job = egui::text::LayoutJob::single_section(name.to_string(), name_fmt);
    job.wrap.max_width = inner.width();
    job.wrap.max_rows = 2;
    let g = painter.layout_job(job);
    painter.galley(inner.left_top(), g, theme.label_ink);
    // The amount and its unit sit on one baseline. Laid out separately, because a mixed-size
    // row aligns the boxes rather than the baselines.
    let scale = s;
    let text = |s: &str, size: f32, spacing: f32| {
        let mut job = egui::text::LayoutJob::default();
        job.append(
            s,
            0.0,
            egui::TextFormat {
                font_id: egui::FontId::new(
                    size * scale,
                    crate::fonts::family(crate::fonts::Weight::Heavy, size),
                ),
                color: theme.label_ink,
                extra_letter_spacing: spacing,
                ..Default::default()
            },
        );
        painter.layout_job(job)
    };
    let big = text(amount, 34.0, -1.0);
    let small = text(unit, 16.0, 0.0);
    let big_pos = pos2(inner.left(), inner.bottom() - big.size().y);
    let base = big_pos.y + baseline(&big);
    let small_pos = pos2(
        big_pos.x + big.size().x + 5.0 * scale,
        base - baseline(&small),
    );
    painter.galley(big_pos, big, theme.label_ink);
    painter.galley(small_pos, small, theme.label_ink);
}

/// The baseline of a galley's first row, from its top.
fn baseline(g: &egui::Galley) -> f32 {
    g.rows
        .first()
        .and_then(|r| r.row.glyphs.first().map(|gl| r.pos.y + gl.pos.y))
        .unwrap_or_else(|| g.size().y)
}

/// The card with the map of its surface in place of the label.
pub fn card_map(painter: &Painter, rect: Rect, theme: &Theme, name: &str, cells: &[Cell]) {
    card_body(painter, rect, theme, false);
    let s = rect.width() / 300.0;
    let title = painter.layout_job({
        let mut f = Text::Small.format(theme.object_metal);
        f.font_id = egui::FontId::new(
            14.0 * s,
            crate::fonts::family(crate::fonts::Weight::Heavy, 14.0),
        );
        f.extra_letter_spacing = 0.2;
        egui::text::LayoutJob::single_section(name.to_string(), f)
    });
    painter.galley(
        pos2(rect.left() + 22.0 * s, rect.top() + 30.0 * s),
        title,
        theme.object_metal,
    );
    let grid = Rect::from_min_max(
        pos2(rect.left() + 22.0 * s, rect.top() + 70.0 * s),
        pos2(rect.right() - 22.0 * s, rect.bottom() - 26.0 * s),
    );
    let gap = 3.0 * s;
    let w = (grid.width() - gap * (MAP_COLUMNS as f32 - 1.0)) / MAP_COLUMNS as f32;
    let h = 13.0 * s;
    for (i, cell) in cells.iter().take(MAP_CELLS).enumerate() {
        let col = i % MAP_COLUMNS;
        let row = i / MAP_COLUMNS;
        let min = grid.min + vec2(col as f32 * (w + gap), row as f32 * (h + gap));
        let color = match cell {
            Cell::Unread => theme.object_detail,
            Cell::Checked => theme.map_checked,
            Cell::Found => theme.accent,
            Cell::Now => theme.map_now,
            Cell::Bad => theme.map_bad,
        };
        painter.rect_filled(
            Rect::from_min_size(min, vec2(w, h)),
            CornerRadius::same(2),
            color,
        );
    }
}

/// A USB stick, upright, in a 40 × 40 box.
pub fn usb_stick(painter: &Painter, rect: Rect, theme: &Theme) {
    let c = rect.center();
    let body = Rect::from_center_size(c + vec2(0.0, 4.0), vec2(20.0, 28.0));
    let plug = Rect::from_min_size(pos2(body.left() + 4.0, body.top() - 8.0), vec2(12.0, 9.0));
    painter.rect_filled(plug, CornerRadius::same(1), theme.object_metal);
    painter.rect_filled(body, CornerRadius::same(4), theme.object_detail);
}

/// A laptop, in a 40 × 40 box.
pub fn computer(painter: &Painter, rect: Rect, theme: &Theme) {
    let c = rect.center();
    let screen = Rect::from_center_size(c - vec2(0.0, 2.0), vec2(34.0, 22.0));
    painter.rect_filled(screen, CornerRadius::same(3), theme.object_detail);
    painter.rect_stroke(
        screen,
        CornerRadius::same(3),
        Stroke::new(2.0, theme.object_metal),
        egui::StrokeKind::Inside,
    );
    let base = Rect::from_center_size(pos2(c.x, screen.bottom() + 1.5), vec2(40.0, 3.0));
    painter.rect_filled(base, CornerRadius::same(1), theme.object_metal);
}

/// A disk image: a stack of three plates, in a 40 × 40 box.
pub fn disk_image(painter: &Painter, rect: Rect, theme: &Theme) {
    let c = rect.center();
    for (i, dy) in [-9.0f32, 0.0, 9.0].into_iter().enumerate() {
        let r = Rect::from_center_size(c + vec2(0.0, dy), vec2(30.0, 7.0));
        let color = if i == 0 {
            theme.object_metal
        } else {
            theme.object_detail
        };
        painter.rect_filled(r, CornerRadius::same(3), color);
    }
}

/// A folder outline in `color`, in a square `rect`.
pub fn folder(painter: &Painter, rect: Rect, color: Color32, width: f32) {
    let s = rect.width() / 24.0;
    let p = |x: f32, y: f32| rect.min + vec2(x * s, y * s);
    let points = vec![
        p(3.0, 7.5),
        p(4.5, 6.0),
        p(9.1, 6.0),
        p(11.1, 8.2),
        p(19.5, 8.2),
        p(21.0, 9.7),
        p(21.0, 18.5),
        p(19.5, 20.0),
        p(4.5, 20.0),
        p(3.0, 18.5),
        p(3.0, 7.5),
    ];
    painter.add(Shape::line(points, Stroke::new(width, color)));
}

/// A tick in `color`, in a square `rect`.
pub fn tick(painter: &Painter, rect: Rect, color: Color32) {
    let s = rect.width() / 24.0;
    let p = |x: f32, y: f32| rect.min + vec2(x * s, y * s);
    painter.add(Shape::line(
        vec![p(5.0, 12.5), p(9.5, 17.0), p(19.0, 7.5)],
        Stroke::new(2.0 * s.max(0.75), color),
    ));
}

/// Size of a drawn object for layout.
pub fn object_size() -> Vec2 {
    vec2(40.0, 40.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outline_is_closed_and_inside() {
        let r = Rect::from_min_size(pos2(10.0, 10.0), vec2(190.0, 248.0));
        let pts = card_outline(r, 10.0);
        assert_eq!(pts.len(), 30);
        assert!(pts.iter().all(|p| r.expand(0.01).contains(*p)));
    }
}
