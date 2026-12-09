//! The box layout shared by MP4, MOV, HEIC, AVIF and CR3 files: a list of sized, four-letter
//! boxes. Checking that they fit in the file catches cut-short videos, and finding `moov`
//! tells whether the video's index survived.

use super::bytes::{Src, be_u32, be_u64, slice};

/// Most top-level boxes walked. Real files have a handful.
const MAX_BOXES: usize = 4096;
/// Most bytes of `moov` read when looking for the recording time.
const MAX_MOOV_READ: usize = 1 << 20;

/// One box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoxHdr {
    pub typ: [u8; 4],
    /// Offset of the box's first byte.
    pub start: u64,
    /// Offset of the box's contents, just past its header.
    pub body: u64,
    /// Offset just past the box.
    pub end: u64,
}

/// The top-level boxes of a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TopLevel {
    pub boxes: Vec<BoxHdr>,
    /// True when a box claims to run past the end of the file.
    pub runs_past_end: bool,
}

impl TopLevel {
    pub fn first_is(&self, typ: &[u8; 4]) -> bool {
        self.boxes.first().is_some_and(|b| &b.typ == typ)
    }

    pub fn find(&self, typ: &[u8; 4]) -> Option<BoxHdr> {
        self.boxes.iter().find(|b| &b.typ == typ).copied()
    }
}

fn valid_type(t: &[u8]) -> bool {
    t.len() == 4 && t.iter().all(|&c| (0x20..=0x7E).contains(&c) || c == 0xA9)
}

/// Parses a box header from `h` (at least 8 bytes, 16 for a 64-bit size). `start` is the
/// header's offset and `limit` the end of the enclosing space. Returns the box and whether it
/// fits in `limit`.
fn parse_header(h: &[u8], start: u64, limit: u64) -> Option<(BoxHdr, bool)> {
    let size32 = be_u32(h, 0)?;
    let typ: [u8; 4] = slice(h, 4, 4)?.try_into().ok()?;
    if !valid_type(&typ) {
        return None;
    }
    let (hdr_len, size) = match size32 {
        0 => (8u64, limit.saturating_sub(start)),
        1 => (16u64, be_u64(h, 8)?),
        n => (8u64, u64::from(n)),
    };
    if size < hdr_len {
        return None;
    }
    let end = start.checked_add(size)?;
    let body = start.checked_add(hdr_len)?;
    Some((
        BoxHdr {
            typ,
            start,
            body,
            end,
        },
        end <= limit,
    ))
}

/// Walks the top-level boxes. Stops quietly at bytes that don't look like a box, since
/// recovered files often carry junk after their real end.
pub(crate) fn top_level(src: &mut Src) -> TopLevel {
    let mut out = TopLevel::default();
    let len = src.len();
    let mut off = 0u64;
    while out.boxes.len() < MAX_BOXES && off < len {
        let mut h = [0u8; 16];
        let n = src.read_at(off, &mut h);
        let Some(head) = h.get(..n) else { break };
        let Some((b, fits)) = parse_header(head, off, len) else {
            break;
        };
        out.boxes.push(b);
        if !fits {
            out.runs_past_end = true;
            break;
        }
        off = b.end;
    }
    out
}

/// The child boxes inside `buf[from..to]`, with offsets relative to `buf`.
pub(crate) fn children(buf: &[u8], from: usize, to: usize) -> Vec<BoxHdr> {
    let mut out = Vec::new();
    let to = to.min(buf.len());
    let mut off = from;
    while out.len() < MAX_BOXES && off < to {
        let Some(head) = buf.get(off..to) else { break };
        let head = head.get(..head.len().min(16)).unwrap_or_default();
        let (Ok(start), Ok(limit)) = (u64::try_from(off), u64::try_from(to)) else {
            break;
        };
        let Some((b, fits)) = parse_header(head, start, limit) else {
            break;
        };
        if !fits {
            break;
        }
        out.push(b);
        match usize::try_from(b.end) {
            Ok(e) => off = e,
            Err(_) => break,
        }
    }
    out
}

/// The major brand and compatible brands from an `ftyp` box.
pub(crate) fn brands(src: &mut Src, ftyp: &BoxHdr) -> Vec<[u8; 4]> {
    let len = usize::try_from(ftyp.end.saturating_sub(ftyp.body))
        .unwrap_or(0)
        .min(256);
    let body = src.read_vec(ftyp.body, len);
    let mut out = Vec::new();
    if let Some(major) = slice(&body, 0, 4).and_then(|b| <[u8; 4]>::try_from(b).ok()) {
        out.push(major);
    }
    let mut at = 8;
    while let Some(b) = slice(&body, at, 4).and_then(|b| <[u8; 4]>::try_from(b).ok()) {
        out.push(b);
        at += 4;
    }
    out
}

/// Reads up to `MAX_MOOV_READ` bytes of a box's contents.
pub(crate) fn body(src: &mut Src, b: &BoxHdr) -> Vec<u8> {
    let len = usize::try_from(b.end.saturating_sub(b.body)).unwrap_or(usize::MAX);
    src.read_vec(b.body, len.min(MAX_MOOV_READ))
}

/// The recording time from `moov/mvhd`, as `YYYY-MM-DD HH:MM:SS` UTC.
pub(crate) fn recorded(moov: &[u8]) -> Option<String> {
    let mvhd = children(moov, 0, moov.len())
        .into_iter()
        .find(|b| &b.typ == b"mvhd")?;
    let at = usize::try_from(mvhd.body).ok()?;
    let secs = match moov.get(at)? {
        0 => u64::from(be_u32(moov, at.checked_add(4)?)?),
        1 => be_u64(moov, at.checked_add(4)?)?,
        _ => return None,
    };
    from_1904(secs)
}

/// Seconds since 1904-01-01 UTC (the QuickTime epoch) as `YYYY-MM-DD HH:MM:SS`. `None` for
/// zero and for times before 1990 or after 2200, which come from unset clocks.
pub(crate) fn from_1904(secs: u64) -> Option<String> {
    const TO_UNIX: u64 = 2_082_844_800;
    let unix = secs.checked_sub(TO_UNIX)?;
    let days = i64::try_from(unix / 86_400).ok()?;
    let rem = unix % 86_400;
    let (y, m, d) = civil(days);
    if !(1990..=2200).contains(&y) {
        return None;
    }
    Some(format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    ))
}

/// Days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        y,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = u32::try_from(body.len() + 8)
            .unwrap()
            .to_be_bytes()
            .to_vec();
        out.extend_from_slice(typ);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn dates_from_the_quicktime_epoch() {
        // 2024-02-29 12:34:56 UTC.
        assert_eq!(
            from_1904(1_709_210_096 + 2_082_844_800),
            Some("2024-02-29 12:34:56".into())
        );
        assert_eq!(from_1904(0), None);
        assert_eq!(from_1904(u64::MAX), None);
    }

    #[test]
    fn walks_and_flags_boxes_past_the_end() {
        let mut d = mk(b"ftyp", b"isom\0\0\0\0isom");
        d.extend(mk(b"free", &[0; 4]));
        let mut src = Src::new(&d, None);
        let top = top_level(&mut src);
        assert_eq!(top.boxes.len(), 2);
        assert!(!top.runs_past_end);
        assert_eq!(brands(&mut src, &top.boxes[0]), vec![*b"isom", *b"isom"]);

        let mut cut = d.clone();
        cut.extend_from_slice(&[0, 0, 1, 0, b'm', b'd', b'a', b't', 1, 2, 3]);
        let top = top_level(&mut Src::new(&cut, None));
        assert!(top.runs_past_end);
    }

    #[test]
    fn junk_stops_the_walk() {
        let top = top_level(&mut Src::new(&[0xFF; 64], None));
        assert!(top.boxes.is_empty());
        let top = top_level(&mut Src::new(&[0, 0, 0, 1, b'a', b'b', b'c', b'd'], None));
        assert!(top.boxes.is_empty());
    }
}
