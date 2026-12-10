//! Photo details from EXIF: camera, lens, capture time, size and orientation. Parsing is done
//! by `kamadak-exif`; this module picks out the fields Oopsie shows.

use crate::model::PhotoInfo;
use exif::{Exif, Field, In, Reader, Value};
use std::io::Cursor;

/// Most bytes handed to the EXIF parser for a TIFF-based file. The fields Oopsie reads sit near
/// the start; past this the parser skips what it can't reach.
const MAX_TIFF_COPY: usize = 32 << 20;

/// EXIF details, before they become a [`PhotoInfo`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Meta {
    pub camera: Option<String>,
    pub lens: Option<String>,
    pub taken: Option<String>,
    /// Stored pixel size (before orientation).
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// EXIF orientation, 1 to 8.
    pub orientation: Option<u8>,
    /// The maker's private information block (Canon's camera info).
    pub maker_block: Option<std::sync::Arc<[u8]>>,
}

impl Meta {
    /// Fills any gaps in `self` from `other`.
    pub fn merge(&mut self, other: Meta) {
        fill(&mut self.camera, other.camera);
        fill(&mut self.lens, other.lens);
        fill(&mut self.taken, other.taken);
        if self.width.is_none() || self.height.is_none() {
            self.width = other.width;
            self.height = other.height;
        }
        fill(&mut self.orientation, other.orientation);
        fill(&mut self.maker_block, other.maker_block);
    }

    /// True when orientation turns the picture a quarter turn, swapping width and height.
    pub fn quarter_turn(&self) -> bool {
        matches!(self.orientation, Some(5..=8))
    }

    /// The details as shown to people: size is as displayed, after orientation.
    pub fn into_info(self) -> Option<PhotoInfo> {
        let turn = self.quarter_turn();
        let (width, height) = if turn {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        let info = PhotoInfo {
            camera: self.camera,
            lens: self.lens,
            taken: self.taken,
            width,
            height,
            file_number: None,
            camera_name: None,
            maker_block: self.maker_block,
        };
        (info != PhotoInfo::default()).then_some(info)
    }
}

fn fill<T>(slot: &mut Option<T>, value: Option<T>) {
    if slot.is_none() {
        *slot = value;
    }
}

/// Reads EXIF from a TIFF block: an EXIF segment's contents, a TIFF-based RAW, or one of the
/// TIFF blocks inside a CR3.
pub(crate) fn from_tiff(tiff: &[u8]) -> Meta {
    let mut copy = tiff
        .get(..tiff.len().min(MAX_TIFF_COPY))
        .unwrap_or_default()
        .to_vec();
    // Olympus and Panasonic use their own magic numbers; the parser wants 42.
    if let Some(magic) = copy.get_mut(2..4) {
        match magic {
            [b'R', b'O'] | [b'R', b'S'] | [b'U', 0] => magic.copy_from_slice(&[42, 0]),
            [b'O', b'R'] | [0, b'U'] => magic.copy_from_slice(&[0, 42]),
            _ => {}
        }
    }
    match Reader::new().continue_on_error(true).read_raw(copy) {
        Ok(exif) => read(&exif),
        Err(e) => e
            .distill_partial_result(|_| {})
            .map(|exif| read(&exif))
            .unwrap_or_default(),
    }
}

/// Largest maker block kept. Canon's camera info is a few KB.
const MAX_MAKER_BLOCK: usize = 64 << 10;

/// Reads Canon's camera-info block (tag 0x000D) from a CR3's `CMT3` maker-note TIFF.
pub(crate) fn canon_camera_info(tiff: &[u8]) -> Meta {
    let copy = tiff
        .get(..tiff.len().min(MAX_TIFF_COPY))
        .unwrap_or_default()
        .to_vec();
    let exif = match Reader::new().continue_on_error(true).read_raw(copy) {
        Ok(exif) => Some(exif),
        Err(e) => e.distill_partial_result(|_| {}).ok(),
    };
    let block = exif
        .as_ref()
        .and_then(|exif| match &field(exif, 0x000D)?.value {
            Value::Undefined(b, _) if !b.is_empty() && b.len() <= MAX_MAKER_BLOCK => {
                Some(std::sync::Arc::from(b.as_slice()))
            }
            _ => None,
        });
    Meta {
        maker_block: block,
        ..Meta::default()
    }
}

/// Reads EXIF from a whole PNG, WebP or HEIF file.
pub(crate) fn from_container(data: &[u8]) -> Meta {
    let mut cursor = Cursor::new(data);
    match Reader::new()
        .continue_on_error(true)
        .read_from_container(&mut cursor)
    {
        Ok(exif) => read(&exif),
        Err(e) => e
            .distill_partial_result(|_| {})
            .map(|exif| read(&exif))
            .unwrap_or_default(),
    }
}

/// Finds a field by tag number in any IFD context, preferring the main image's IFD. Matching
/// by number lets the same code read CR3's separate EXIF block, whose fields sit in a
/// top-level IFD.
fn field(exif: &Exif, number: u16) -> Option<&Field> {
    let mut fallback = None;
    for f in exif.fields() {
        if f.tag.number() == number {
            if f.ifd_num == In::PRIMARY {
                return Some(f);
            }
            fallback.get_or_insert(f);
        }
    }
    fallback
}

fn text(exif: &Exif, number: u16) -> Option<String> {
    let Value::Ascii(parts) = &field(exif, number)?.value else {
        return None;
    };
    let raw = parts.iter().find(|p| !p.is_empty())?;
    let s = String::from_utf8_lossy(raw);
    let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    (!s.is_empty()).then(|| s.chars().filter(|c| !c.is_control()).take(128).collect())
}

fn uint(exif: &Exif, number: u16) -> Option<u32> {
    field(exif, number)?.value.get_uint(0)
}

fn read(exif: &Exif) -> Meta {
    let taken = [0x9003, 0x9004, 0x0132]
        .iter()
        .find_map(|&n| text(exif, n).and_then(|t| date(&t)));
    let (width, height) = match (
        uint(exif, 0xA002).filter(|&w| w > 0),
        uint(exif, 0xA003).filter(|&h| h > 0),
    ) {
        (Some(w), Some(h)) => (Some(w), Some(h)),
        _ => (None, None),
    };
    Meta {
        camera: camera(text(exif, 0x010F), text(exif, 0x0110)),
        lens: text(exif, 0xA434),
        taken,
        width,
        height,
        orientation: uint(exif, 0x0112)
            .and_then(|o| u8::try_from(o).ok())
            .filter(|o| (1..=8).contains(o)),
        maker_block: None,
    }
}

/// Joins make and model without repeating the brand: "Canon" + "Canon EOS R6" gives
/// "Canon EOS R6", and "NIKON CORPORATION" + "NIKON Z 6" gives "NIKON Z 6".
pub(crate) fn camera(make: Option<String>, model: Option<String>) -> Option<String> {
    match (make, model) {
        (None, None) => None,
        (Some(m), None) => Some(m),
        (None, Some(m)) => Some(m),
        (Some(make), Some(model)) => {
            let brand = make.split_whitespace().next().unwrap_or_default();
            let model_lower = model.to_lowercase();
            if !brand.is_empty() && model_lower.starts_with(&brand.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{make} {model}"))
            }
        }
    }
}

/// Turns EXIF's `YYYY:MM:DD HH:MM:SS` into `YYYY-MM-DD HH:MM:SS`. Rejects blank and malformed
/// dates (cameras write `0000:00:00 00:00:00` when the clock was never set).
pub(crate) fn date(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let b = b.get(..19)?;
    let digits = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];
    if !digits
        .iter()
        .all(|&i| b.get(i).is_some_and(u8::is_ascii_digit))
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<u32>().ok());
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if y < 1900 || !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60
    {
        return None;
    }
    Some(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{se:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_names_drop_the_repeated_brand() {
        let s = |x: &str| Some(x.to_string());
        assert_eq!(camera(s("Canon"), s("Canon EOS R6")), s("Canon EOS R6"));
        assert_eq!(
            camera(s("NIKON CORPORATION"), s("NIKON Z 6")),
            s("NIKON Z 6")
        );
        assert_eq!(camera(s("SONY"), s("ILCE-7M3")), s("SONY ILCE-7M3"));
        assert_eq!(camera(None, s("X100V")), s("X100V"));
        assert_eq!(camera(None, None), None);
    }

    #[test]
    fn dates_are_reformatted_or_rejected() {
        assert_eq!(
            date("2024:05:06 07:08:09"),
            Some("2024-05-06 07:08:09".into())
        );
        assert_eq!(date("0000:00:00 00:00:00"), None);
        assert_eq!(date("    :  :     :  :  "), None);
        assert_eq!(date("2024:05"), None);
    }

    #[test]
    fn garbage_gives_no_details() {
        assert_eq!(from_tiff(b"II*\0\xff\xff\xff\xff"), Meta::default());
        assert_eq!(from_tiff(&[]), Meta::default());
        assert_eq!(from_container(b"nonsense"), Meta::default());
    }
}
