//! Finds JPEG pictures that the deep search can't see.
//!
//! The deep search looks for file starts only at the start of each block. A JPEG that sits
//! partway through a block is missed. The common case is the full-size JPEG preview inside a
//! camera RAW file (a CR3 keeps one near its start) whose own start, and so its name and index,
//! was lost or overwritten. While the deep search reads the drive, every place that looks like
//! a JPEG start is noted ([`looks_like_start`]); afterwards each one that no found file covers
//! is measured ([`extent`]) and, if it is a full-size picture that opens, offered as a photo.

/// The smallest picture side kept. Thumbnails (160 by 120 in a CR3) aren't worth offering.
pub const MIN_SIDE: u16 = 600;

/// Most bytes read to measure one hidden JPEG.
pub const MAX_LEN: u64 = 48 << 20;

/// Bytes read first; most previews end within this.
pub const FIRST_READ: u64 = 4 << 20;

/// True when `b` starts like a JPEG: the start marker, then a first segment a camera writes
/// (an application segment, a quantisation or Huffman table, or a frame header) with a
/// sensible length. Being strict keeps chance matches in other data rare.
pub fn looks_like_start(b: &[u8]) -> bool {
    let [0xFF, 0xD8, 0xFF, m, hi, lo, ..] = *b else {
        return false;
    };
    let len = u16::from_be_bytes([hi, lo]);
    matches!(m, 0xE0..=0xEF | 0xDB | 0xC4 | 0xC0 | 0xC2 | 0xFE) && (4..=0xFFF0).contains(&len)
}

/// Where JPEG starts are in `data`.
pub fn starts(data: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memmem::find_iter(data, b"\xFF\xD8\xFF")
        .filter(move |&i| data.get(i..).is_some_and(looks_like_start))
}

/// A measured JPEG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Extent {
    /// Length in bytes, through the end marker.
    pub len: u64,
    pub width: u16,
    pub height: u16,
}

/// What measuring found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Measure {
    /// A whole JPEG.
    Whole(Extent),
    /// The data ended before the JPEG did: read more.
    Short,
    /// Not a JPEG.
    Bad,
}

/// Walks a JPEG's segments from its start marker to its end marker.
pub fn extent(d: &[u8]) -> Measure {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return Measure::Bad;
    }
    let mut i = 2usize;
    let mut size: Option<(u16, u16)> = None;
    for _ in 0..4096 {
        // Markers may be padded with extra FF bytes.
        let Some(&first) = d.get(i) else {
            return Measure::Short;
        };
        if first != 0xFF {
            return Measure::Bad;
        }
        while d.get(i) == Some(&0xFF) {
            i += 1;
        }
        let Some(&m) = d.get(i) else {
            return Measure::Short;
        };
        i += 1;
        match m {
            0xD9 => {
                let Some((width, height)) = size else {
                    return Measure::Bad;
                };
                return Measure::Whole(Extent {
                    len: i as u64,
                    width,
                    height,
                });
            }
            0x01 | 0xD0..=0xD7 => continue,
            0x00 | 0xD8 => return Measure::Bad,
            _ => {}
        }
        let (Some(&hi), Some(&lo)) = (d.get(i), d.get(i + 1)) else {
            return Measure::Short;
        };
        let len = usize::from(u16::from_be_bytes([hi, lo]));
        if len < 2 {
            return Measure::Bad;
        }
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            let (Some(h), Some(w)) = (be16(d, i + 3), be16(d, i + 5)) else {
                return Measure::Short;
            };
            if w == 0 || h == 0 {
                return Measure::Bad;
            }
            size = Some((w, h));
        }
        i = i.saturating_add(len);
        if m == 0xDA {
            // Picture data: runs until a marker that isn't a stuffed byte or a restart.
            loop {
                let Some(at) = d.get(i..).and_then(|rest| memchr::memchr(0xFF, rest)) else {
                    return Measure::Short;
                };
                i += at;
                let Some(&next) = d.get(i + 1) else {
                    return Measure::Short;
                };
                if next == 0x00 || next == 0xFF || (0xD0..=0xD7).contains(&next) {
                    i += if next == 0xFF { 1 } else { 2 };
                    continue;
                }
                break;
            }
        }
    }
    Measure::Bad
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*d.get(at)?, *d.get(at + 1)?]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, 90])
        });
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode_image(&img)
            .unwrap();
        out
    }

    #[test]
    fn a_jpeg_partway_through_other_data_is_found_and_measured() {
        let pic = jpeg(800, 600);
        let mut data = vec![0x5Au8; 1234];
        data.extend_from_slice(&pic);
        data.extend(vec![0x11u8; 5000]);
        let found: Vec<usize> = starts(&data).collect();
        assert_eq!(found, vec![1234]);
        assert_eq!(
            extent(&data[1234..]),
            Measure::Whole(Extent {
                len: pic.len() as u64,
                width: 800,
                height: 600
            })
        );
        assert_eq!(extent(&data[1234..1234 + pic.len() / 2]), Measure::Short);
        assert_eq!(extent(&data[..100]), Measure::Bad);
    }

    #[test]
    fn chance_matches_are_rejected() {
        assert!(!looks_like_start(&[0xFF, 0xD8, 0xFF, 0x00, 0x00, 0x10]));
        assert!(!looks_like_start(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x01]));
        assert!(looks_like_start(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x10]));
    }
}
