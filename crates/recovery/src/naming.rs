//! Names and folders for recovered files.
//!
//! Files found with their original names keep them. Files found by their contents get a name
//! from when the photo was taken (`2026-03-14 10.42.07.cr3`), or a plain numbered name
//! (`Photo 0012.jpg`) when there is no date.

use crate::model::{Found, Kind, Origin};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How to arrange recovered files in the destination folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Layout {
    /// Original folders where known; files found without a name go in one folder.
    #[default]
    KeepFolders,
    /// One folder per day taken.
    ByDate,
    /// Everything in one folder.
    Flat,
}

/// The folder for files whose original names are lost.
pub const UNNAMED_FOLDER: &str = "Found without names";

/// The file name to save `file` as, before making it unique.
pub fn file_name(file: &Found) -> String {
    let ext = if file.ext.is_empty() {
        "bin".to_string()
    } else {
        file.ext.clone()
    };
    if file.name_is_original && !file.name.is_empty() {
        return sanitize(&file.name);
    }
    if let Some(name) = file.photo.as_ref().and_then(|p| p.camera_name.as_deref()) {
        return sanitize(name);
    }
    if let Some(taken) = file.photo.as_ref().and_then(|p| p.taken.as_deref())
        && let Some(stamp) = stamp(taken)
    {
        return format!("{stamp}.{ext}");
    }
    let word = match file.kind {
        Kind::Photo | Kind::Raw => "Photo",
        Kind::Video => "Video",
        Kind::Audio => "Sound",
        Kind::Document => "Document",
        Kind::Archive => "Archive",
        Kind::Other => "File",
    };
    format!("{word} {:04}.{ext}", file.id)
}

/// The folder, relative to the destination, to save `file` in.
pub fn folder(file: &Found, layout: Layout) -> PathBuf {
    match layout {
        Layout::Flat => PathBuf::new(),
        Layout::ByDate => match file.day() {
            Some(day) => PathBuf::from(sanitize(&day)),
            None => PathBuf::from("No date"),
        },
        Layout::KeepFolders => match (&file.folder, file.origin) {
            (Some(f), Origin::FileSystem | Origin::Orphan) => {
                let mut p = PathBuf::new();
                for part in f
                    .split('/')
                    .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                {
                    p.push(sanitize(part));
                }
                p
            }
            _ => PathBuf::from(UNNAMED_FOLDER),
        },
    }
}

/// `2026-03-14 10:42:07` to `2026-03-14 10.42.07`, checking the shape.
fn stamp(taken: &str) -> Option<String> {
    let b = taken.as_bytes();
    let digits =
        |r: std::ops::Range<usize>| b.get(r).is_some_and(|s| s.iter().all(u8::is_ascii_digit));
    if b.len() < 19 || !digits(0..4) || !digits(5..7) || !digits(8..10) || !digits(11..13) {
        return None;
    }
    if !digits(14..16) || !digits(17..19) {
        return None;
    }
    let s = taken.get(..19)?;
    Some(format!(
        "{} {}",
        s.get(..10)?,
        s.get(11..)?.replace(':', ".")
    ))
}

/// Makes a name safe on every platform: no separators, control characters or reserved names.
pub fn sanitize(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    out = out.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "LPT1", "LPT2", "LPT3",
    ];
    if out.is_empty() || reserved.contains(&stem.as_str()) {
        out.insert(0, '_');
    }
    if out.len() > 200 {
        let mut cut = 200;
        while !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out
}

/// Adds ` (2)`, ` (3)` and so on before the extension until `taken` says the name is free.
pub fn unique(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 2..100_000u32 {
        let candidate = format!("{stem} ({n}){ext}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{stem} (copy){ext}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{PhotoInfo, Verdict};

    fn found(name: &str, original: bool, origin: Origin) -> Found {
        Found {
            id: 7,
            name: name.into(),
            name_is_original: original,
            folder: Some("DCIM/100CANON".into()),
            ext: "cr3".into(),
            kind: Kind::Raw,
            size: 10,
            runs: vec![],
            origin,
            deleted: true,
            modified: None,
            photo: None,
            verdict: Verdict::NotChecked,
            thumb: None,
        }
    }

    #[test]
    fn originals_keep_names_and_folders() {
        let f = found("IMG_0042.CR3", true, Origin::FileSystem);
        assert_eq!(file_name(&f), "IMG_0042.CR3");
        assert_eq!(
            folder(&f, Layout::KeepFolders),
            PathBuf::from("DCIM").join("100CANON")
        );
    }

    #[test]
    fn carved_files_get_dates_or_numbers() {
        let mut f = found("", false, Origin::Carved);
        assert_eq!(file_name(&f), "Photo 0007.cr3");
        assert_eq!(
            folder(&f, Layout::KeepFolders),
            PathBuf::from(UNNAMED_FOLDER)
        );
        f.photo = Some(PhotoInfo {
            taken: Some("2026-03-14 10:42:07".into()),
            ..Default::default()
        });
        assert_eq!(file_name(&f), "2026-03-14 10.42.07.cr3");
        assert_eq!(folder(&f, Layout::ByDate), PathBuf::from("2026-03-14"));
    }

    #[test]
    fn hostile_names_are_made_safe() {
        assert_eq!(sanitize("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(sanitize("CON.txt"), "_CON.txt");
        assert_eq!(sanitize("a\u{0}b"), "a_b");
        let f = Found {
            folder: Some("../../x".into()),
            ..found("a", true, Origin::FileSystem)
        };
        assert_eq!(folder(&f, Layout::KeepFolders), PathBuf::from("x"));
    }

    #[test]
    fn unique_names() {
        let taken = ["a.jpg", "a (2).jpg"];
        assert_eq!(unique("a.jpg", |n| taken.contains(&n)), "a (3).jpg");
        assert_eq!(unique("b.jpg", |n| taken.contains(&n)), "b.jpg");
    }
}
