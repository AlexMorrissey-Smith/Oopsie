//! Theme tokens from `docs/design.md`, and the text styles built on them.
//!
//! The API mirrors Alter's `ui-base::theme` (`Theme`, [`current`], [`set_current`]) so screens
//! can move across.

use crate::fonts::{self, Weight};
use eframe::egui::{self, Color32, FontId, text::LayoutJob, text::TextFormat};

/// Every colour and size the screens use.
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    /// Window background.
    pub window: Color32,
    /// Title bar and the bottom action bar.
    pub title_bar: Color32,
    /// Hover rows and raised boxes.
    pub raised: Color32,
    /// Secondary button fill and progress track.
    pub control: Color32,
    /// The bodies of drawn objects.
    pub object: Color32,
    /// Ridges on drawn objects and unread map squares.
    pub object_detail: Color32,
    /// The metal parts of drawn objects.
    pub object_metal: Color32,
    /// The paper label on the drawn card.
    pub label: Color32,
    /// Ink on the paper label.
    pub label_ink: Color32,
    /// Headings.
    pub text: Color32,
    /// Body text.
    pub text_body: Color32,
    /// Softer body text.
    pub text_soft: Color32,
    /// Secondary text.
    pub text_dim: Color32,
    /// Hints and footers.
    pub text_faint: Color32,
    /// The one primary action, found files on the map, progress.
    pub accent: Color32,
    /// Accent when hovered.
    pub accent_hover: Color32,
    /// Text on the accent.
    pub accent_ink: Color32,
    /// Links.
    pub link: Color32,
    /// Map squares already read.
    pub map_checked: Color32,
    /// Map squares that couldn't be read.
    pub map_bad: Color32,
    /// Where the map is reading now.
    pub map_now: Color32,
    /// "Partly damaged" tags.
    pub warning_text: Color32,
    /// Ticks on reassurance lines.
    pub good: Color32,
    /// Hairline between the content and the bottom bar.
    pub hairline: Color32,
    /// Corner radius of buttons.
    pub radius_button: u8,
    /// Corner radius of rows.
    pub radius_row: u8,
    /// Corner radius of panels.
    pub radius_panel: u8,
    /// Page margin left and right.
    pub page_margin: f32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            window: hex(0x1E1E1E),
            title_bar: hex(0x191919),
            raised: hex(0x262628),
            control: hex(0x2E2E30),
            object: hex(0x2C2C2E),
            object_detail: hex(0x3A3A3C),
            object_metal: hex(0x8E8E90),
            label: hex(0xD8D6D0),
            label_ink: hex(0x1C1C1C),
            text: hex(0xF1F1F1),
            text_body: hex(0xECECEC),
            text_soft: hex(0xD9D9D9),
            text_dim: hex(0xA9A9A9),
            text_faint: hex(0x8D8D8D),
            accent: hex(0xEFAE45),
            accent_hover: hex(0xF4BC5E),
            accent_ink: hex(0x1A1A1A),
            link: hex(0xE9B96A),
            map_checked: hex(0x5A4A2C),
            map_bad: hex(0xD8574B),
            map_now: hex(0xF1F1F1),
            warning_text: hex(0xF0C27A),
            good: hex(0x40BA68),
            hairline: hex(0x0C0C0C),
            radius_button: 11,
            radius_row: 12,
            radius_panel: 14,
            page_margin: 80.0,
        }
    }
}

/// A colour from `0xRRGGBB`.
pub const fn hex(rgb: u32) -> Color32 {
    Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The theme in use.
pub fn current(ctx: &egui::Context) -> Theme {
    ctx.data(|d| d.get_temp::<Theme>(egui::Id::NULL))
        .unwrap_or_default()
}

/// Sets the theme and the matching egui visuals.
pub fn set_current(ctx: &egui::Context, theme: &Theme) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, theme.clone()));
    let mut style = (*ctx.global_style()).clone();
    let v = &mut style.visuals;
    *v = egui::Visuals::dark();
    v.panel_fill = theme.window;
    v.window_fill = theme.window;
    v.extreme_bg_color = theme.title_bar;
    v.override_text_color = Some(theme.text_body);
    v.hyperlink_color = theme.link;
    v.selection.bg_fill = theme.accent.gamma_multiply(0.35);
    v.selection.stroke.color = theme.accent;
    v.widgets.noninteractive.bg_fill = theme.window;
    v.widgets.inactive.bg_fill = theme.control;
    v.widgets.inactive.weak_bg_fill = theme.control;
    v.widgets.hovered.bg_fill = theme.raised;
    v.widgets.hovered.weak_bg_fill = theme.raised;
    v.widgets.active.bg_fill = theme.object_detail;
    style.spacing.item_spacing = egui::vec2(0.0, 0.0);
    style.spacing.scroll.bar_width = 8.0;
    style.interaction.selectable_labels = false;
    ctx.set_global_style(style);
}

/// The text styles of the design, by role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Text {
    /// Page headline: 40/46, 650, -0.8.
    Headline,
    /// Results headline: 32/38, 650, -0.6.
    Title,
    /// Big counts: 44/50, 650, -1.
    Count,
    /// Answer rows: 22/30, 500.
    Answer,
    /// Name next to the big drawn card: 22/28, 600.
    CardName,
    /// Lead paragraph: 17/25.
    Lead,
    /// Day headings in results: 17, 600.
    Heading,
    /// Body: 15/22.
    Body,
    /// Row titles and buttons: 16/22, 600.
    Strong,
    /// Plain buttons: 16/22.
    Button,
    /// Small: 14/20.
    Small,
    /// Footnotes: 13/18.
    Note,
    /// File names under thumbnails: 12/16.
    Caption,
    /// Tags on thumbnails: 11/14.
    Tag,
}

impl Text {
    /// Size, line height, weight and tracking.
    pub fn spec(self) -> (f32, f32, Weight, f32) {
        match self {
            Self::Headline => (40.0, 46.0, Weight::Bold, -0.8),
            Self::Title => (32.0, 38.0, Weight::Bold, -0.6),
            Self::Count => (44.0, 50.0, Weight::Bold, -1.0),
            Self::Answer => (22.0, 30.0, Weight::Medium, 0.0),
            Self::CardName => (22.0, 28.0, Weight::Semibold, 0.0),
            Self::Lead => (17.0, 25.0, Weight::Regular, 0.0),
            Self::Heading => (17.0, 24.0, Weight::Semibold, 0.0),
            Self::Body => (15.0, 22.0, Weight::Regular, 0.0),
            Self::Strong => (16.0, 22.0, Weight::Semibold, 0.0),
            Self::Button => (16.0, 22.0, Weight::Regular, 0.0),
            Self::Small => (14.0, 20.0, Weight::Regular, 0.0),
            Self::Note => (13.0, 18.0, Weight::Regular, 0.0),
            Self::Caption => (12.0, 16.0, Weight::Regular, 0.0),
            Self::Tag => (11.0, 14.0, Weight::Regular, 0.0),
        }
    }

    /// The font for this style.
    pub fn font(self) -> FontId {
        let (size, _, weight, _) = self.spec();
        FontId::new(size, fonts::family(weight, size))
    }

    /// A text format for this style in `color`.
    pub fn format(self, color: Color32) -> TextFormat {
        let (_, line, _, tracking) = self.spec();
        TextFormat {
            font_id: self.font(),
            color,
            extra_letter_spacing: tracking,
            line_height: Some(line),
            ..Default::default()
        }
    }

    /// A layout job for `text` in this style, wrapped at `width` (infinite for none).
    pub fn job(self, text: impl Into<String>, color: Color32, width: f32) -> LayoutJob {
        let mut job = LayoutJob::single_section(text.into(), self.format(color));
        job.wrap.max_width = width;
        job
    }
}
