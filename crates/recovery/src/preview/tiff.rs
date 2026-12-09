//! A small TIFF reader for RAW files: where the embedded JPEG previews are, and how far into
//! the file the image data is declared to run. Most RAW formats (NEF, CR2, ARW, DNG, ORF,
//! RW2, PEF and others) are TIFF underneath.

use super::bytes::{Endian, slice, u16_at, u32_at};
use std::collections::HashSet;

/// Most IFDs followed in one file. Real RAWs have fewer than twenty.
const MAX_IFDS: usize = 64;
/// Most offsets read from one strip or tile array.
const MAX_ARRAY: usize = 1 << 20;

/// What the walk found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TiffScan {
    /// Byte ranges (absolute offsets into the input) declared to hold JPEG data.
    pub jpegs: Vec<(u64, u64)>,
    /// The furthest byte any image data is declared to reach (absolute).
    pub data_end: u64,
    /// The orientation tag from the first IFD.
    pub orientation: Option<u16>,
    /// Small uncompressed 8-bit RGB images (CR2 keeps one), which make thumbnails for free.
    pub rgb: Vec<RgbStrip>,
}

/// An uncompressed, 8-bit, chunky RGB image held in one strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RgbStrip {
    /// Absolute offset of the pixels.
    pub offset: u64,
    pub width: u32,
    pub height: u32,
}

/// Largest side of an uncompressed RGB image used as a thumbnail source.
const MAX_RGB_SIDE: u32 = 2048;

/// Reads the TIFF header at `base`. Accepts the standard magic number 42 and the variants
/// Olympus (`RO`, `RS`) and Panasonic (`U`) use.
pub(crate) fn header(d: &[u8], base: usize) -> Option<(Endian, u32)> {
    let e = match slice(d, base, 2)? {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => return None,
    };
    let magic = u16_at(d, base.checked_add(2)?, e)?;
    if !matches!(magic, 42 | 0x4F52 | 0x5352 | 0x0055) {
        return None;
    }
    let first = u32_at(d, base.checked_add(4)?, e)?;
    Some((e, first))
}

/// One IFD entry.
struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// Offset of the value field inside the entry (absolute).
    at: usize,
}

fn type_size(typ: u16) -> Option<usize> {
    Some(match typ {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 | 13 => 4,
        5 | 10 | 12 => 8,
        _ => return None,
    })
}

impl Entry {
    /// Absolute offset of the values: inside the entry when they fit in four bytes.
    fn values_at(&self, d: &[u8], base: usize, e: Endian) -> Option<usize> {
        let total = type_size(self.typ)?.checked_mul(usize::try_from(self.count).ok()?)?;
        if total <= 4 {
            Some(self.at)
        } else {
            base.checked_add(usize::try_from(u32_at(d, self.at, e)?).ok()?)
        }
    }

    /// Reads up to `MAX_ARRAY` unsigned values (BYTE, SHORT, LONG or IFD).
    fn uints(&self, d: &[u8], base: usize, e: Endian) -> Vec<u64> {
        let Some(at) = self.values_at(d, base, e) else {
            return Vec::new();
        };
        let n = usize::try_from(self.count).unwrap_or(0).min(MAX_ARRAY);
        let mut out = Vec::with_capacity(n.min(4096));
        for i in 0..n {
            let v = match self.typ {
                1 | 7 => i
                    .checked_add(at)
                    .and_then(|o| d.get(o))
                    .map(|&b| u64::from(b)),
                3 => i
                    .checked_mul(2)
                    .and_then(|o| o.checked_add(at))
                    .and_then(|o| u16_at(d, o, e))
                    .map(u64::from),
                4 | 13 => i
                    .checked_mul(4)
                    .and_then(|o| o.checked_add(at))
                    .and_then(|o| u32_at(d, o, e))
                    .map(u64::from),
                _ => None,
            };
            match v {
                Some(v) => out.push(v),
                None => break,
            }
        }
        out
    }

    fn first(&self, d: &[u8], base: usize, e: Endian) -> Option<u64> {
        self.uints(d, base, e).first().copied()
    }
}

fn entries(d: &[u8], at: usize, e: Endian) -> Option<(Vec<Entry>, u32)> {
    let count = usize::from(u16_at(d, at, e)?);
    let mut out = Vec::with_capacity(count.min(512));
    for i in 0..count {
        let off = at.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let (Some(tag), Some(typ), Some(cnt)) = (
            u16_at(d, off, e),
            u16_at(d, off.checked_add(2)?, e),
            u32_at(d, off.checked_add(4)?, e),
        ) else {
            break;
        };
        out.push(Entry {
            tag,
            typ,
            count: cnt,
            at: off.checked_add(8)?,
        });
    }
    let next_at = at.checked_add(2)?.checked_add(count.checked_mul(12)?)?;
    let next = u32_at(d, next_at, e).unwrap_or(0);
    Some((out, next))
}

/// Walks the TIFF structure at `base` (its IFD chain and sub-IFDs) and lists embedded JPEGs and
/// how far the image data reaches. `None` when there is no TIFF header.
pub(crate) fn scan(d: &[u8], base: usize) -> Option<TiffScan> {
    let (e, first) = header(d, base)?;
    let mut out = TiffScan::default();
    let mut seen = HashSet::new();
    let mut queue: Vec<(u64, bool)> = vec![(u64::from(first), true)];
    while let Some((rel, top)) = queue.pop() {
        if rel == 0 || seen.len() >= MAX_IFDS || !seen.insert(rel) {
            continue;
        }
        let Some(at) = usize::try_from(rel).ok().and_then(|r| base.checked_add(r)) else {
            continue;
        };
        let Some((list, next)) = entries(d, at, e) else {
            continue;
        };
        if top {
            queue.push((u64::from(next), true));
        }
        if out.orientation.is_none() && seen.len() == 1 {
            out.orientation = list
                .iter()
                .find(|x| x.tag == 0x0112)
                .and_then(|x| x.first(d, base, e))
                .and_then(|v| u16::try_from(v).ok());
        }
        read_ifd(d, base, e, &list, &mut out, &mut queue);
    }
    Some(out)
}

fn read_ifd(
    d: &[u8],
    base: usize,
    e: Endian,
    list: &[Entry],
    out: &mut TiffScan,
    queue: &mut Vec<(u64, bool)>,
) {
    let find = |tag: u16| list.iter().find(|x| x.tag == tag);
    let abs = |rel: u64| u64::try_from(base).unwrap_or(u64::MAX).saturating_add(rel);
    let compression = find(0x0103).and_then(|x| x.first(d, base, e));

    // Pairs of (offsets, lengths) tags: strips and tiles.
    for (off_tag, len_tag) in [(0x0111, 0x0117), (0x0144, 0x0145)] {
        let (Some(offs), Some(lens)) = (find(off_tag), find(len_tag)) else {
            continue;
        };
        let offs = offs.uints(d, base, e);
        let lens = lens.uints(d, base, e);
        for (&o, &l) in offs.iter().zip(lens.iter()) {
            out.data_end = out.data_end.max(abs(o).saturating_add(l));
        }
        if off_tag != 0x0111 || offs.len() != 1 {
            continue;
        }
        let (Some(&o), Some(&l)) = (offs.first(), lens.first()) else {
            continue;
        };
        // A single-strip JPEG (old-style 6 or new-style 7) is a preview candidate.
        if matches!(compression, Some(6 | 7)) {
            out.jpegs.push((abs(o), l));
        }
        // So is a small uncompressed RGB image.
        if matches!(compression, None | Some(1))
            && let Some((width, height)) = rgb_size(list, d, base, e)
            && u64::from(width) * u64::from(height) * 3 <= l
        {
            out.rgb.push(RgbStrip {
                offset: abs(o),
                width,
                height,
            });
        }
    }

    // JPEGInterchangeFormat and its length.
    if let (Some(o), Some(l)) = (
        find(0x0201).and_then(|x| x.first(d, base, e)),
        find(0x0202).and_then(|x| x.first(d, base, e)),
    ) {
        out.jpegs.push((abs(o), l));
        out.data_end = out.data_end.max(abs(o).saturating_add(l));
    }

    // Panasonic keeps its preview in an UNDEFINED field (JpgFromRaw).
    if let Some(x) = find(0x002E)
        && x.typ == 7
        && let Some(at) = x.values_at(d, base, e)
    {
        let at = u64::try_from(at).unwrap_or(u64::MAX);
        out.jpegs.push((at, u64::from(x.count)));
    }

    // Sub-IFDs hold the full-size previews in NEF and DNG.
    if let Some(x) = find(0x014A) {
        for rel in x.uints(d, base, e).into_iter().take(MAX_IFDS) {
            queue.push((rel, false));
        }
    }
}

/// Width and height when an IFD describes chunky 8-bit RGB of a usable size.
fn rgb_size(list: &[Entry], d: &[u8], base: usize, e: Endian) -> Option<(u32, u32)> {
    let find = |tag: u16| list.iter().find(|x| x.tag == tag);
    let one = |tag: u16| find(tag).and_then(|x| x.first(d, base, e));
    let width = u32::try_from(one(0x0100)?).ok()?;
    let height = u32::try_from(one(0x0101)?).ok()?;
    let bits = find(0x0102)?.uints(d, base, e);
    let ok = one(0x0106) == Some(2)
        && one(0x0115) == Some(3)
        && matches!(one(0x011C), None | Some(1))
        && bits.len() == 3
        && bits.iter().all(|&b| b == 8)
        && width > 0
        && height > 0
        && width.max(height) <= MAX_RGB_SIDE;
    ok.then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A little-endian TIFF with one IFD: a JPEG at 200..300 and a strip at 300..1300.
    fn sample() -> Vec<u8> {
        let mut d = vec![0u8; 2000];
        d[..8].copy_from_slice(&[b'I', b'I', 42, 0, 8, 0, 0, 0]);
        let entries: [(u16, u16, u32, u32); 5] = [
            (0x0112, 3, 1, 6),
            (0x0111, 4, 1, 300),
            (0x0117, 4, 1, 1000),
            (0x0201, 4, 1, 200),
            (0x0202, 4, 1, 100),
        ];
        d[8..10].copy_from_slice(&5u16.to_le_bytes());
        for (i, (t, ty, c, v)) in entries.iter().enumerate() {
            let o = 10 + i * 12;
            d[o..o + 2].copy_from_slice(&t.to_le_bytes());
            d[o + 2..o + 4].copy_from_slice(&ty.to_le_bytes());
            d[o + 4..o + 8].copy_from_slice(&c.to_le_bytes());
            d[o + 8..o + 12].copy_from_slice(&v.to_le_bytes());
        }
        d
    }

    #[test]
    fn finds_jpeg_and_data_end() {
        let s = scan(&sample(), 0).unwrap();
        assert_eq!(s.jpegs, vec![(200, 100)]);
        assert_eq!(s.data_end, 1300);
        assert_eq!(s.orientation, Some(6));
    }

    #[test]
    fn loops_and_junk_are_harmless() {
        let mut d = sample();
        // Point the next-IFD link back at the first IFD.
        let next = 10 + 5 * 12;
        d[next..next + 4].copy_from_slice(&8u32.to_le_bytes());
        assert!(scan(&d, 0).is_some());
        assert_eq!(
            scan(&[b'I', b'I', 42, 0, 0xFF, 0xFF, 0xFF, 0xFF], 0)
                .unwrap()
                .jpegs,
            vec![]
        );
        assert_eq!(scan(b"not a tiff", 0), None);
    }
}
