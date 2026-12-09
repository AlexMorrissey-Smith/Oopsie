//! JPEG structure: where a JPEG starts and ends, its pixel size, and where its EXIF block is.
//! Used to spot a cut-short photo and to find the previews cameras hide inside RAW files.

use super::bytes::{be_u16, slice};
use std::ops::Range;

/// What a walk through a JPEG's segments found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JpegInfo {
    /// Offset of the first byte (`FF D8`).
    pub start: usize,
    /// Offset just past the end marker, when the end was found.
    pub end: Option<usize>,
    /// Pixel size from the frame header, when one was found.
    pub width: u16,
    pub height: u16,
    /// The frame header's marker (`0xC0` baseline, `0xC2` progressive, `0xC3` lossless...).
    pub sof: Option<u8>,
    /// Colour components in the frame: 1 grey, 3 colour, 4 CMYK.
    pub components: u8,
    /// The TIFF block inside the EXIF segment, as a range of the input.
    pub exif: Option<Range<usize>>,
}

impl JpegInfo {
    /// True when the end marker was reached.
    pub fn complete(&self) -> bool {
        self.end.is_some()
    }

    /// True for the kinds of JPEG the decoders handle: baseline, extended and progressive, in
    /// grey, colour or CMYK. RAW files also hold lossless JPEG streams, which they can't decode.
    pub fn decodable_kind(&self) -> bool {
        matches!(self.sof, Some(0xC0..=0xC2))
            && matches!(self.components, 1 | 3 | 4)
            && self.width > 0
            && self.height > 0
    }

    /// Width times height.
    pub fn area(&self) -> u64 {
        u64::from(self.width).saturating_mul(u64::from(self.height))
    }

    /// The bytes from the start to the end marker, or to the end of `d` when cut short.
    pub fn bytes<'a>(&self, d: &'a [u8]) -> &'a [u8] {
        let end = self.end.unwrap_or(d.len());
        d.get(self.start..end).unwrap_or_default()
    }
}

/// Most segments a real JPEG has. Stops runaway walks over junk.
const MAX_SEGMENTS: usize = 100_000;

/// Walks the JPEG that starts at `start`. Returns `None` when `start` doesn't hold a JPEG start
/// marker followed by a valid segment.
pub(crate) fn walk(d: &[u8], start: usize) -> Option<JpegInfo> {
    if slice(d, start, 3)? != [0xFF, 0xD8, 0xFF] {
        return None;
    }
    let mut info = JpegInfo {
        start,
        end: None,
        width: 0,
        height: 0,
        sof: None,
        components: 0,
        exif: None,
    };
    let mut pos = start.checked_add(2)?;
    let mut segments = 0usize;
    while segments < MAX_SEGMENTS {
        segments += 1;
        // Fill bytes: any number of FF before the marker byte.
        while d.get(pos) == Some(&0xFF) && d.get(pos.checked_add(1)?) == Some(&0xFF) {
            pos = pos.checked_add(1)?;
        }
        if d.get(pos) != Some(&0xFF) {
            break;
        }
        let Some(&marker) = d.get(pos.checked_add(1)?) else {
            break;
        };
        pos = pos.checked_add(2)?;
        match marker {
            0xD9 => {
                info.end = Some(pos);
                break;
            }
            0x01 | 0xD0..=0xD7 => continue,
            // A second start marker or a stuffed zero here means the structure is broken.
            0xD8 | 0x00 => break,
            _ => {}
        }
        let Some(len) = be_u16(d, pos) else { break };
        let len = usize::from(len);
        if len < 2 {
            break;
        }
        let Some(body) = slice(d, pos.checked_add(2)?, len - 2) else {
            break;
        };
        match marker {
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                if info.sof.is_none() && body.len() >= 6 {
                    info.sof = Some(marker);
                    info.height = be_u16(body, 1).unwrap_or(0);
                    info.width = be_u16(body, 3).unwrap_or(0);
                    info.components = body.get(5).copied().unwrap_or(0);
                }
            }
            0xE1 if info.exif.is_none() && body.starts_with(b"Exif\0\0") => {
                let from = pos.checked_add(8)?;
                info.exif = Some(from..pos.checked_add(len)?);
            }
            _ => {}
        }
        pos = pos.checked_add(len)?;
        if marker == 0xDA {
            // Entropy-coded data follows. Its only FF bytes are stuffed (FF 00) or restart
            // markers (FF D0 to FF D7); any other FF starts the next marker.
            match next_marker(d, pos) {
                Some(p) => pos = p,
                None => break,
            }
        }
    }
    // A walk that never reached a frame header or scan isn't a JPEG.
    if info.sof.is_none() && info.end.is_none() && segments < 2 {
        return None;
    }
    Some(info)
}

/// The offset of the next real marker at or after `from` in entropy-coded data.
fn next_marker(d: &[u8], mut from: usize) -> Option<usize> {
    loop {
        let rest = d.get(from..)?;
        let i = memchr::memchr(0xFF, rest)?;
        let at = from.checked_add(i)?;
        match d.get(at.checked_add(1)?) {
            None => return None,
            Some(0x00 | 0xD0..=0xD7 | 0xFF) => from = at.checked_add(1)?,
            Some(_) => return Some(at),
        }
    }
}

/// Finds JPEGs anywhere in `d` by their start marker. Keeps at most `max` that walk to a frame
/// header, looks at no more than `max_hits` start markers, and skips over each JPEG found so a
/// thumbnail inside a preview isn't counted twice.
pub(crate) fn scan(d: &[u8], max: usize, max_hits: usize) -> Vec<JpegInfo> {
    let mut found = Vec::new();
    let mut from = 0usize;
    let mut hits = 0usize;
    let finder = memchr::memmem::Finder::new(&[0xFF, 0xD8, 0xFF]);
    while found.len() < max && hits < max_hits {
        let Some(rest) = d.get(from..) else { break };
        let Some(i) = finder.find(rest) else { break };
        hits += 1;
        let at = from.saturating_add(i);
        match walk(d, at) {
            Some(info) if info.sof.is_some() => {
                from = match info.end {
                    Some(end) if end > at => end,
                    _ => at.saturating_add(3),
                };
                found.push(info);
            }
            _ => from = at.saturating_add(3),
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_pixel(16, 8, image::Rgb([200, 10, 10]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut out)
            .encode_image(&img)
            .unwrap();
        out
    }

    #[test]
    fn walks_a_whole_jpeg() {
        let j = tiny_jpeg();
        let info = walk(&j, 0).unwrap();
        assert_eq!(info.end, Some(j.len()));
        assert_eq!((info.width, info.height), (16, 8));
        assert!(info.decodable_kind());
    }

    #[test]
    fn a_cut_jpeg_has_no_end() {
        let j = tiny_jpeg();
        let cut = &j[..j.len() - 10];
        let info = walk(cut, 0).unwrap();
        assert!(!info.complete());
        assert_eq!(info.width, 16);
    }

    #[test]
    fn scan_finds_jpegs_inside_other_bytes() {
        let j = tiny_jpeg();
        let mut d = vec![0x55u8; 1000];
        d.extend_from_slice(&j);
        d.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0x00, 0x01]);
        d.extend_from_slice(&j);
        let found = scan(&d, 16, 256);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].start, 1000);
        assert!(found.iter().all(JpegInfo::complete));
    }

    #[test]
    fn junk_is_not_a_jpeg() {
        assert_eq!(walk(&[0xFF, 0xD8, 0xFF], 0), None);
        assert_eq!(walk(&[1, 2, 3], 0), None);
        assert_eq!(walk(&[], 5), None);
    }
}
