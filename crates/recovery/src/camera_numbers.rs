//! Gives photos that lost their names the name the camera gave them.
//!
//! Canon cameras keep running counts in their private camera-info block. On some models one
//! equals the number in the file name (an EOS R6 Mark III's `5H0A2421.CR3` holds 2421); on
//! others the shutter count moves in step with it, a fixed amount ahead (an EOS R5's
//! `232A1022.CR3` holds 141626, 140604 more). Where these sit differs between models and is
//! not documented, so Oopsie learns it from the drive itself: for photos that still have their
//! names, it notes, for every place in the block, how far the value there is from the name's
//! number. Places where that gap is the same in every named photo from one camera move in step
//! with the file number. A lost photo from that camera is then named with the same prefix and
//! the number those places give, so it sorts into the gap it left.

use crate::model::Found;
use std::collections::{BTreeMap, HashMap};

/// Named photos needed before Oopsie trusts a learned place. One photo can hold its number in
/// more than one place by chance; a few agreeing photos rule that out.
const NEEDED: usize = 3;

/// The largest number a camera puts in a file name.
const MAX_NUMBER: u32 = 9999;

/// What Oopsie has learned about one camera model on this drive.
#[derive(Debug, Default, Clone)]
struct Camera {
    /// File name prefix, like `2I8A`.
    prefix: String,
    /// Whether the camera writes the extension in capitals.
    upper: bool,
    /// Places in the camera-info block, each with how far its value was from the name's
    /// number. Only places where that was the same in every named photo seen are kept.
    places: BTreeMap<usize, i64>,
    /// Named photos seen.
    seen: usize,
    /// Set when named photos disagree about the prefix, so no names are made.
    mixed: bool,
}

/// Learns where each camera model keeps its image count, and names lost photos with it.
#[derive(Debug, Default, Clone)]
pub struct CameraNumbers {
    cameras: HashMap<String, Camera>,
}

impl CameraNumbers {
    /// Learns from a photo that still has its original name. Returns true when what Oopsie
    /// knows changed, so names already made may need making again.
    pub fn learn(&mut self, f: &Found) -> bool {
        if !f.name_is_original {
            return false;
        }
        let Some(photo) = &f.photo else {
            return false;
        };
        let (Some(model), Some(block)) = (&photo.camera, &photo.maker_block) else {
            return false;
        };
        let Some((prefix, number, upper)) = split_name(&f.name) else {
            return false;
        };
        let cam = self.cameras.entry(model.clone()).or_default();
        let before = (cam.places.len(), cam.seen >= NEEDED, cam.mixed);
        if cam.seen == 0 {
            cam.prefix = prefix.to_string();
            cam.upper = upper;
            cam.places = gaps(block, number).collect();
        } else {
            if cam.prefix != prefix {
                cam.mixed = true;
            }
            cam.places.retain(|&at, gap| {
                read_u32(block, at).map(|v| i64::from(v) - i64::from(number)) == Some(*gap)
            });
        }
        cam.seen += 1;
        before != (cam.places.len(), cam.seen >= NEEDED, cam.mixed)
    }

    /// The camera's own number and name for a photo that lost its name, once enough named
    /// photos from the same camera agree on where the number is.
    pub fn name_for(&self, f: &Found) -> Option<(u32, String)> {
        if f.name_is_original {
            return None;
        }
        let photo = f.photo.as_ref()?;
        let cam = self.cameras.get(photo.camera.as_ref()?)?;
        if cam.seen < NEEDED || cam.mixed || cam.places.is_empty() {
            return None;
        }
        // Every place that moved in step must give the same number.
        let block = photo.maker_block.as_ref()?;
        let mut number = None;
        for (&at, &gap) in &cam.places {
            let n = i64::from(read_u32(block, at)?) - gap;
            if *number.get_or_insert(n) != n {
                return None;
            }
        }
        let number = u32::try_from(number?).ok()?;
        if number == 0 || number > MAX_NUMBER {
            return None;
        }
        let ext = if cam.upper {
            f.ext.to_ascii_uppercase()
        } else {
            f.ext.to_ascii_lowercase()
        };
        Some((number, format!("{}{number:04}.{ext}", cam.prefix)))
    }

    /// Names `f` from its camera number if it lost its name and the number can be read.
    /// Returns true when the name changed.
    pub fn apply(&self, f: &mut Found) -> bool {
        let Some((number, name)) = self.name_for(f) else {
            return false;
        };
        let Some(photo) = f.photo.as_mut() else {
            return false;
        };
        if photo.camera_name.as_deref() == Some(name.as_str()) {
            return false;
        }
        photo.file_number = Some(number);
        photo.camera_name = Some(name.clone());
        f.name = name;
        true
    }
}

/// Splits `2I8A1194.CR3` into its prefix, number and whether the extension is in capitals.
/// The number is the last four digits of the stem, as cameras write them.
fn split_name(name: &str) -> Option<(&str, u32, bool)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let digits = stem.get(stem.len().checked_sub(4)?..)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let prefix = stem.get(..stem.len() - 4)?;
    if prefix.is_empty() || prefix.len() > 8 || !prefix.is_ascii() {
        return None;
    }
    let number: u32 = digits.parse().ok()?;
    if number == 0 {
        return None;
    }
    let upper = ext.bytes().any(|b| b.is_ascii_uppercase());
    Some((prefix, number, upper))
}

/// For every place in `block`, how far its little-endian 32-bit value is from `number`.
fn gaps(block: &[u8], number: u32) -> impl Iterator<Item = (usize, i64)> + '_ {
    block.windows(4).enumerate().filter_map(move |(at, w)| {
        let v = u32::from_le_bytes(w.try_into().ok()?);
        Some((at, i64::from(v) - i64::from(number)))
    })
}

fn read_u32(block: &[u8], at: usize) -> Option<u32> {
    let b: [u8; 4] = block.get(at..at.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Origin, PhotoInfo, Verdict};
    use std::sync::Arc;

    /// A camera-info block with `count` at offset 0x84B, as on an EOS R6 Mark III, plus noise
    /// that by chance repeats some numbers elsewhere.
    fn block(count: u32, noise: u32) -> Arc<[u8]> {
        let mut b = vec![0u8; 4608];
        b[0x84B..0x84F].copy_from_slice(&count.to_le_bytes());
        b[0x100..0x104].copy_from_slice(&noise.to_le_bytes());
        Arc::from(b.as_slice())
    }

    fn photo(id: u64, name: &str, original: bool, count: u32, noise: u32) -> Found {
        Found {
            id,
            name: name.into(),
            name_is_original: original,
            folder: None,
            ext: "cr3".into(),
            kind: Kind::Raw,
            size: 1,
            runs: vec![],
            origin: if original {
                Origin::FileSystem
            } else {
                Origin::Carved
            },
            deleted: !original,
            modified: None,
            photo: Some(PhotoInfo {
                camera: Some("Canon EOS R6 Mark III".into()),
                maker_block: Some(block(count, noise)),
                ..Default::default()
            }),
            verdict: Verdict::OpensFine,
            thumb: None,
        }
    }

    #[test]
    fn lost_photos_get_the_camera_name_once_named_ones_agree() {
        let mut n = CameraNumbers::default();
        let mut lost = photo(9, "2026-11-13 15.27.45.cr3", false, 1195, 7);
        // The first named photo also holds its number in the noise by chance.
        assert!(n.learn(&photo(1, "2I8A1194.CR3", true, 1194, 1194)));
        assert!(!n.apply(&mut lost), "one photo is not enough to trust");
        n.learn(&photo(2, "2I8A1310.CR3", true, 1310, 3));
        assert!(n.learn(&photo(3, "2I8A1311.CR3", true, 1311, 4)));
        assert!(n.apply(&mut lost));
        assert_eq!(lost.name, "2I8A1195.CR3");
        let p = lost.photo.as_ref().unwrap();
        assert_eq!(p.file_number, Some(1195));
        assert_eq!(crate::naming::file_name(&lost), "2I8A1195.CR3");
        assert!(!n.apply(&mut lost), "naming again changes nothing");
    }

    #[test]
    fn a_count_that_moves_in_step_works_too() {
        // As on an EOS R5: no file number, but a shutter count a fixed amount ahead.
        let shutter = |n: u32| {
            let mut b = vec![0u8; 4096];
            b[0x2F0..0x2F4].copy_from_slice(&(n + 140_604).to_le_bytes());
            b[0x10..0x14].copy_from_slice(&77u32.to_le_bytes());
            Arc::<[u8]>::from(b.as_slice())
        };
        let mut n = CameraNumbers::default();
        for (i, num) in [579u32, 655, 1022].into_iter().enumerate() {
            let mut f = photo(i as u64, &format!("232A{num:04}.CR3"), true, 0, 0);
            f.photo.as_mut().unwrap().maker_block = Some(shutter(num));
            n.learn(&f);
        }
        let mut lost = photo(9, "x.cr3", false, 0, 0);
        lost.photo.as_mut().unwrap().maker_block = Some(shutter(700));
        assert!(n.apply(&mut lost));
        assert_eq!(lost.name, "232A0700.CR3");
    }

    #[test]
    fn other_cameras_and_mixed_prefixes_get_no_names() {
        let mut n = CameraNumbers::default();
        for (i, num) in [1194, 1310, 1311].into_iter().enumerate() {
            n.learn(&photo(i as u64, &format!("2I8A{num}.CR3"), true, num, 0));
        }
        let mut other = photo(9, "x.cr3", false, 1195, 0);
        other.photo.as_mut().unwrap().camera = Some("Canon EOS R5".into());
        assert!(n.name_for(&other).is_none());

        n.learn(&photo(5, "IMG_1312.CR3", true, 1312, 0));
        assert!(n.name_for(&photo(9, "x.cr3", false, 1195, 0)).is_none());
    }

    #[test]
    fn names_are_split_into_prefix_and_number() {
        assert_eq!(split_name("2I8A1194.CR3"), Some(("2I8A", 1194, true)));
        assert_eq!(split_name("IMG_0042.jpg"), Some(("IMG_", 42, false)));
        assert_eq!(split_name("1194.CR3"), None);
        assert_eq!(split_name("2I8AX194.CR3"), None);
        assert_eq!(split_name("noext"), None);
    }
}
