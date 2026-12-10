//! Puts back together a JPEG that was saved in two pieces.
//!
//! When a card is nearly full or files were deleted in the middle, a camera can save a photo
//! in two pieces with other data between them. The deep search reads on from the start and
//! gets the first piece followed by whatever sits after it, so the photo looks damaged. This
//! module finds where the picture data turns to something else, then tries each later block
//! as the start of the second piece (gap carving).
//!
//! JPEG picture data follows strict rules: a 0xFF byte is always followed by 0x00, a restart
//! marker or the end marker, and restart markers count 0 to 7 in turn. Other data breaks
//! these rules within a few hundred bytes, so a wrong guess is rejected quickly. Cameras put
//! restart markers in their JPEGs, and their total count is fixed by the picture's size, which
//! rules out joining the first piece to the wrong photo's data. The caller checks the result
//! by decoding it.

/// A JPEG rebuilt from two pieces, as positions in the data handed to [`two_pieces`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pieces {
    /// The first piece is `0..cut`.
    pub cut: usize,
    /// The second piece starts here.
    pub resume: usize,
    /// And ends here, just past the end marker.
    pub end: usize,
}

impl Pieces {
    /// The rebuilt file's bytes.
    pub fn join(&self, d: &[u8]) -> Option<Vec<u8>> {
        let mut out = d.get(..self.cut)?.to_vec();
        out.extend_from_slice(d.get(self.resume..self.end)?);
        Some(out)
    }
}

/// Most places tried for where the first piece ends.
const MAX_CUTS: usize = 16;

/// What the headers say about the picture data.
#[derive(Debug, Clone, Copy)]
struct Layout {
    /// Where the picture data starts.
    data: usize,
    /// Restart markers the whole picture has, if it uses them.
    restarts: Option<u64>,
}

/// The state of a walk through picture data.
#[derive(Debug, Clone, Copy)]
struct State {
    /// The restart marker expected next, 0 to 7.
    next: u8,
    /// Restart markers seen so far.
    seen: u64,
}

enum Walk {
    /// Reached the end marker; the position just past it.
    End(usize, State),
    /// Broke the rules at `at`. `ok` is just past the last restart marker before it, with the
    /// state there.
    Broken { at: usize, ok: usize, state: State },
    /// The data ran out.
    Short,
}

/// Finds the two pieces of a JPEG whose picture data, starting at the beginning of `d`, turns
/// into other data partway. Pieces start on `step`-byte boundaries counted from the start of
/// `d` (the drive's cluster size; the first piece starts a cluster). Returns `None` when the
/// picture isn't broken that way or no second piece fits.
pub fn two_pieces(d: &[u8], step: usize) -> Option<Pieces> {
    if step == 0 {
        return None;
    }
    let layout = layout(d)?;
    let start = State { next: 0, seen: 0 };
    let Walk::Broken { at, ok, state } = walk(d, layout.data, start, layout) else {
        return None;
    };
    // The first piece ends on a boundary at or before the break, and after the last good
    // restart marker (allowing one block for a marker that matched by chance).
    let low = ok.saturating_sub(step).max(layout.data);
    let mut cuts: Vec<usize> = Vec::new();
    let mut c = at - at % step;
    while c > low && cuts.len() < MAX_CUTS {
        cuts.push(c);
        c = c.saturating_sub(step);
    }
    for cut in cuts {
        // The walk up to the cut: restart markers between `ok` and the cut belong to piece one.
        let at_cut = match walk(d.get(..cut)?, ok, state, layout) {
            Walk::Short => state_up_to(d, ok, cut, state)?,
            _ => continue,
        };
        let mut resume = cut.checked_add(step)?;
        while resume < d.len() {
            if let Walk::End(end, fin) = walk(d, resume, at_cut, layout)
                && layout.restarts.is_none_or(|want| fin.seen == want)
            {
                return Some(Pieces { cut, resume, end });
            }
            resume = resume.checked_add(step)?;
        }
    }
    None
}

/// The state after walking `from..to`, which must hold no broken rules.
fn state_up_to(d: &[u8], from: usize, to: usize, mut state: State) -> Option<State> {
    let part = d.get(..to)?;
    let mut i = from;
    while let Some(at) = part.get(i..).and_then(|r| memchr::memchr(0xFF, r)) {
        i += at;
        match part.get(i + 1) {
            Some(0x00) => i += 2,
            Some(&m @ 0xD0..=0xD7) if m - 0xD0 == state.next => {
                state.next = (state.next + 1) % 8;
                state.seen += 1;
                i += 2;
            }
            None => break,
            _ => return None,
        }
    }
    Some(state)
}

/// Walks picture data from `i` to the end marker, checking the rules.
fn walk(d: &[u8], mut i: usize, mut state: State, layout: Layout) -> Walk {
    let mut ok = i;
    let mut ok_state = state;
    loop {
        let Some(at) = d.get(i..).and_then(|r| memchr::memchr(0xFF, r)) else {
            return Walk::Short;
        };
        i += at;
        let Some(&next) = d.get(i + 1) else {
            return Walk::Short;
        };
        match next {
            0x00 => i += 2,
            0xFF => i += 1,
            0xD9 => return Walk::End(i + 2, state),
            0xD0..=0xD7 if layout.restarts.is_some() && next - 0xD0 == state.next => {
                state.next = (state.next + 1) % 8;
                state.seen += 1;
                i += 2;
                ok = i;
                ok_state = state;
            }
            _ => {
                return Walk::Broken {
                    at: i,
                    ok,
                    state: ok_state,
                };
            }
        }
    }
}

/// Reads the headers up to the picture data: where it starts, and how many restart markers
/// the picture has.
fn layout(d: &[u8]) -> Option<Layout> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let be16 = |at: usize| Some(u16::from_be_bytes([*d.get(at)?, *d.get(at + 1)?]));
    let mut i = 2usize;
    let mut interval: Option<u16> = None;
    let mut mcus: Option<u64> = None;
    for _ in 0..256 {
        if d.get(i) != Some(&0xFF) {
            return None;
        }
        while d.get(i) == Some(&0xFF) {
            i += 1;
        }
        let m = *d.get(i)?;
        i += 1;
        let len = usize::from(be16(i)?);
        if len < 2 {
            return None;
        }
        match m {
            // Only single-scan pictures: progressive ones are rare from cameras.
            0xC0 | 0xC1 => mcus = Some(mcu_count(d.get(i..i + len)?)?),
            0xC2 | 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => return None,
            0xDD => interval = be16(i + 2).filter(|&n| n > 0),
            0xDA => {
                let restarts = match (interval, mcus) {
                    (Some(n), Some(total)) => Some(total.div_ceil(u64::from(n)).saturating_sub(1)),
                    _ => None,
                };
                return Some(Layout {
                    data: i.checked_add(len)?,
                    restarts,
                });
            }
            _ => {}
        }
        i = i.checked_add(len)?;
    }
    None
}

/// Blocks of pixels (MCUs) a frame header describes.
fn mcu_count(sof: &[u8]) -> Option<u64> {
    let h = u64::from(u16::from_be_bytes([*sof.get(3)?, *sof.get(4)?]));
    let w = u64::from(u16::from_be_bytes([*sof.get(5)?, *sof.get(6)?]));
    let n = usize::from(*sof.get(7)?);
    let (mut hmax, mut vmax) = (1u64, 1u64);
    for c in 0..n {
        let s = *sof.get(8 + c * 3 + 1)?;
        hmax = hmax.max(u64::from(s >> 4));
        vmax = vmax.max(u64::from(s & 0x0F));
    }
    Some(w.div_ceil(8 * hmax) * h.div_ceil(8 * vmax))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A noisy 640 by 480 JPEG.
    fn camera_jpeg(seed: u32) -> Vec<u8> {
        let mut img = image::RgbImage::new(640, 480);
        let mut x = seed;
        for p in img.pixels_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *p = image::Rgb([x as u8, (x >> 8) as u8, (x >> 16) as u8]);
        }
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
            .encode_image(&img)
            .unwrap();
        out
    }

    #[test]
    fn restart_markers_must_count_in_turn() {
        let layout = Layout {
            data: 0,
            restarts: Some(3),
        };
        let start = State { next: 0, seen: 0 };
        let good = [
            1, 0xFF, 0xD0, 2, 0xFF, 0x00, 0xFF, 0xD1, 3, 0xFF, 0xD2, 4, 0xFF, 0xD9,
        ];
        assert!(matches!(walk(&good, 0, start, layout), Walk::End(14, s) if s.seen == 3));
        let skipped = [1, 0xFF, 0xD0, 2, 0xFF, 0xD2, 3, 0xFF, 0xD9];
        assert!(matches!(
            walk(&skipped, 0, start, layout),
            Walk::Broken { at: 4, ok: 3, .. }
        ));
    }

    #[test]
    fn a_jpeg_split_by_other_data_is_put_back_together() {
        let step = 4096;
        let pic = camera_jpeg(11);
        // Piece one is whole clusters; then three clusters of other data; then the rest.
        let cut = (pic.len() / 2) / step * step;
        let mut other = Vec::new();
        let mut x = 99u32;
        for _ in 0..3 * step {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            other.push(x as u8);
        }
        let mut d = pic[..cut].to_vec();
        d.extend_from_slice(&other);
        let resume = d.len();
        d.extend_from_slice(&pic[cut..]);
        d.extend(vec![0u8; step]);

        let p = two_pieces(&d, step).expect("found the pieces");
        assert_eq!(p.cut, cut);
        assert_eq!(p.resume, resume);
        assert_eq!(p.join(&d).unwrap(), pic);
        let img = image::load_from_memory(&p.join(&d).unwrap()).unwrap();
        assert_eq!((img.width(), img.height()), (640, 480));
    }

    #[test]
    fn a_whole_jpeg_needs_no_repair() {
        let pic = camera_jpeg(3);
        assert_eq!(two_pieces(&pic, 4096), None);
    }

    #[test]
    fn restart_counts_follow_the_picture_size() {
        // 4:2:0 colour: blocks are 16 by 16.
        let sof = [
            0, 17, 8, 0x01, 0xE0, 0x02, 0x80, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1,
        ];
        assert_eq!(mcu_count(&sof), Some(40 * 30));
    }
}
