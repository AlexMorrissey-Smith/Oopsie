//! The platform's own UI font, read from the system at start-up.
//!
//! No font file is part of the repository. On macOS the system font is one variable font
//! (`SFNS.ttf`); egui draws variable fonts at given axis values, so each weight is a family
//! bound to the same font bytes with its own `wght`, and its `opsz` set to the Text design for
//! small type and the Display design for headlines. Where no system font is found the toolkit's
//! own fonts are used.

use eframe::egui::{self, FontData, FontDefinitions, FontFamily, epaint::text::FontTweak};
use std::sync::Arc;

/// Largest font file we will load.
const MAX_FONT_BYTES: u64 = 64 << 20;
/// Text below this size uses the Text design; larger text the Display design.
const DISPLAY_FROM: f32 = 20.0;

/// Stroke weight of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weight {
    /// Ordinary text (470: macOS darkens stems when it draws text and egui doesn't).
    Regular,
    /// Answer rows (530).
    Medium,
    /// Row titles and buttons (600).
    Semibold,
    /// Headlines and big counts (650).
    Bold,
    /// The paper label on the drawn card (720).
    Heavy,
}

impl Weight {
    const ALL: [Self; 5] = [
        Self::Regular,
        Self::Medium,
        Self::Semibold,
        Self::Bold,
        Self::Heavy,
    ];

    fn axis(self) -> f32 {
        match self {
            Self::Regular => 470.0,
            Self::Medium => 530.0,
            Self::Semibold => 600.0,
            Self::Bold => 650.0,
            Self::Heavy => 720.0,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Medium => "medium",
            Self::Semibold => "semibold",
            Self::Bold => "bold",
            Self::Heavy => "heavy",
        }
    }
}

/// The font family for text of `weight` at `size` points.
pub fn family(weight: Weight, size: f32) -> FontFamily {
    let design = if size >= DISPLAY_FROM {
        "display"
    } else {
        "text"
    };
    FontFamily::Name(format!("ui-{}-{design}", weight.word()).into())
}

fn candidates() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["/System/Library/Fonts/SFNS.ttf"]
    } else if cfg!(windows) {
        &[
            "C:\\Windows\\Fonts\\SegUIVar.ttf",
            "C:\\Windows\\Fonts\\segoeui.ttf",
        ]
    } else {
        &[
            "/usr/share/fonts/truetype/cantarell/Cantarell-VF.otf",
            "/usr/share/fonts/cantarell/Cantarell-VF.otf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]
    }
}

fn looks_like_a_font(bytes: &[u8]) -> bool {
    matches!(bytes.get(..4), Some([0, 1, 0, 0] | b"true" | b"OTTO"))
}

fn read(path: &str) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    looks_like_a_font(&bytes).then_some(bytes)
}

/// Font definitions with every family of [`family`] bound: to the system font when `bytes` is
/// given, else to the toolkit's own.
pub fn definitions(bytes: Option<Vec<u8>>) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let blob: Option<Arc<dyn AsRef<[u8]> + Send + Sync>> =
        bytes.map(|b| Arc::new(b) as Arc<dyn AsRef<[u8]> + Send + Sync>);
    for weight in Weight::ALL {
        for (design, opsz, size) in [("text", 17.0, 13.0), ("display", 28.0, 40.0)] {
            let mut list = Vec::with_capacity(fallbacks.len() + 1);
            if let Some(blob) = &blob {
                let name = format!("system-{}-{design}", weight.word());
                let tweak = FontTweak {
                    coords: egui::epaint::text::VariationCoords::new([
                        (b"wght", weight.axis()),
                        (b"opsz", opsz),
                    ]),
                    ..Default::default()
                };
                let data = FontData::from_blob(Arc::clone(blob), 0).tweak(tweak);
                fonts.font_data.insert(name.clone(), Arc::new(data));
                list.push(name);
            }
            list.extend(fallbacks.iter().cloned());
            fonts.families.insert(family(weight, size), list);
        }
    }
    if blob.is_some()
        && let Some(list) = fonts.families.get_mut(&FontFamily::Proportional)
    {
        list.insert(0, "system-regular-text".to_owned());
    }
    fonts
}

/// Installs the system font (or the toolkit's fonts with every family bound). Returns a line
/// for the log saying which.
pub fn install(ctx: &egui::Context) -> String {
    for path in candidates() {
        if let Some(bytes) = read(path) {
            ctx.set_fonts(definitions(Some(bytes)));
            return format!("Using the system font {path}");
        }
    }
    ctx.set_fonts(definitions(None));
    "Using the built-in fonts".to_string()
}
