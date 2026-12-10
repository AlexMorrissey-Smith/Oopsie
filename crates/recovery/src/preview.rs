//! Checking found files and making their thumbnails.
//!
//! [`inspect`] looks at a recovered file's bytes and answers three questions: will it open
//! (a [`Verdict`] with a plain reason), what are its photo details (camera, lens, time, size),
//! and what does it look like (a small JPEG thumbnail on disk).
//!
//! Photos are decoded with the `image` crate. RAW files are never developed: the camera's own
//! JPEG preview inside them is found and decoded instead, which is fast and proves the file was
//! recovered intact at least that far. Videos and documents get structural checks. On macOS,
//! kinds Oopsie can't decode itself get their thumbnail from Quick Look.
//!
//! Every byte here comes from a damaged or deleted file, so all parsing is bounds-checked and
//! capped, and the whole check runs under `catch_unwind` as a last line of defence against a
//! bug in a decoder (`AGENTS.md §2.2`).

mod bytes;
mod exifinfo;
mod isobmff;
mod jpeg;
mod quicklook;
#[cfg(test)]
mod tests;
mod tiff;

use crate::model::{Kind, PhotoInfo, Verdict};
use bytes::{Src, be_u32, starts};
use exifinfo::Meta;
use image::{DynamicImage, GenericImageView, ImageError, ImageFormat, ImageReader, Limits};
use jpeg::JpegInfo;
use std::io::{BufWriter, Cursor};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

pub use quicklook::quit as stop_system_thumbnails;

/// Longest side of a thumbnail, in pixels.
pub const THUMB_SIZE: u32 = 320;

/// [`THUMB_SIZE`] as a JPEG frame dimension.
const THUMB_SIDE: u16 = 320;
/// Most pixels on either side of an image Oopsie will decode.
const MAX_DIM: u32 = 40_000;
/// Most memory one decode may use.
const MAX_ALLOC: u64 = 768 << 20;
/// Most JPEG previews looked at inside one RAW file.
const MAX_PREVIEWS: usize = 16;
/// Most JPEG start markers checked while searching a RAW file for previews.
const MAX_MARKERS: usize = 4096;
/// Largest preview, in pixels, that decodes in a few milliseconds.
const QUICK_PREVIEW_AREA: u64 = 4_000_000;
/// Most previews decoded while looking for one that works.
const MAX_DECODE_TRIES: usize = 4;
/// JPEG quality of thumbnails.
const THUMB_QUALITY: u8 = 85;

/// The result of checking one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Inspection {
    /// How likely the file is to open, with the reason.
    pub verdict: Verdict,
    /// Photo details read from the file, if any.
    pub photo: Option<PhotoInfo>,
    /// The thumbnail written, if one could be made.
    pub thumb: Option<PathBuf>,
}

/// Checks a recovered file and makes its thumbnail.
///
/// `data` is the file's bytes (the caller caps it, for example at the first 96 MiB). `file` is
/// a path to the same bytes on disk when one exists; it lets checks read past the cap and lets
/// the system thumbnailer run. `ext` is the lower-case extension. A JPEG thumbnail, at most
/// [`THUMB_SIZE`] pixels on its longest side, is written to `thumb_path` when one can be made.
///
/// Never panics, whatever the bytes.
pub fn inspect(data: &[u8], file: Option<&Path>, ext: &str, thumb_path: &Path) -> Inspection {
    let ext = ext.trim_start_matches('.').to_ascii_lowercase();
    catch_unwind(AssertUnwindSafe(|| {
        inspect_inner(data, file, &ext, thumb_path)
    }))
    .unwrap_or(Inspection {
        verdict: Verdict::NotChecked,
        photo: None,
        thumb: None,
    })
}

/// What a check found, before the thumbnail is written.
struct Outcome {
    verdict: Verdict,
    meta: Meta,
    /// A decoded picture to make the thumbnail from.
    picture: Option<DynamicImage>,
    /// Whether to fall back to the system thumbnailer.
    system_thumb: bool,
}

impl Outcome {
    fn new(verdict: Verdict) -> Self {
        Self {
            verdict,
            meta: Meta::default(),
            picture: None,
            system_thumb: true,
        }
    }
}

fn inspect_inner(data: &[u8], file: Option<&Path>, ext: &str, thumb_path: &Path) -> Inspection {
    let mut src = Src::new(data, file);
    let kind = Kind::from_ext(ext);
    let mut out = match ext {
        "jpg" | "jpeg" | "jpe" | "jfif" => photo_jpeg(&src),
        "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" => photo_other(&src),
        "heic" | "heif" | "avif" => heif(&mut src, ext),
        "psd" => magic(&src, kind, &[b"8BPS"]),
        "jxl" => magic(&src, kind, &[&[0xFF, 0x0A], b"\0\0\0\x0cJXL "]),
        "mov" | "mp4" | "m4v" | "3gp" | "insv" | "lrv" => video_mp4(&mut src, ext),
        "avi" => video_avi(&src),
        "mkv" | "webm" => magic(&src, kind, &[&[0x1A, 0x45, 0xDF, 0xA3]]),
        "mxf" => magic(&src, kind, &[&[0x06, 0x0E, 0x2B, 0x34]]),
        "mts" | "m2ts" => video_ts(&src),
        "pdf" => pdf(&mut src),
        "zip" | "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" => zip(&mut src, kind),
        _ if kind == Kind::Raw => raw(&mut src, ext),
        _ => Outcome::new(Verdict::NotChecked),
    };

    let mut thumb = None;
    if let Some(picture) = out.picture.take() {
        if write_thumb(picture, out.meta.orientation, thumb_path) {
            thumb = Some(thumb_path.to_path_buf());
        }
    } else if out.system_thumb
        && !matches!(out.verdict, Verdict::ProbablyDamaged(_))
        && let Some(f) = file
        && let Some(picture) = (kind == Kind::Video)
            .then(|| quicklook::video_frame(f, THUMB_SIZE))
            .flatten()
            .or_else(|| quicklook::thumbnail(f, THUMB_SIZE))
        // Quick Look has already turned the picture upright.
        && write_thumb(picture, None, thumb_path)
    {
        thumb = Some(thumb_path.to_path_buf());
    }
    Inspection {
        verdict: out.verdict,
        photo: out.meta.into_info(),
        thumb,
    }
}

/// The word for a kind of file in messages.
fn noun(kind: Kind) -> &'static str {
    match kind {
        Kind::Photo | Kind::Raw => "photo",
        Kind::Video => "video",
        Kind::Audio => "recording",
        Kind::Document => "document",
        Kind::Archive => "archive",
        Kind::Other => "file",
    }
}

fn not_this_kind(kind: Kind) -> Verdict {
    Verdict::ProbablyDamaged(format!("This doesn't look like a {} any more", noun(kind)))
}

fn part_missing() -> Verdict {
    Verdict::PartlyDamaged("Part of the photo is missing".into())
}

fn end_missing(what: &str) -> Verdict {
    Verdict::PartlyDamaged(format!("The end of the {what} is missing"))
}

// ---------------------------------------------------------------------------------------------
// Photos

fn decode(d: &[u8], format: ImageFormat) -> Result<DynamicImage, ImageError> {
    let mut reader = ImageReader::new(Cursor::new(d));
    reader.set_format(format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    reader.decode()
}

/// True when a decode failure says nothing about damage: a format feature the decoder lacks,
/// or a picture too big for the limits.
fn not_damage(e: &ImageError) -> bool {
    matches!(e, ImageError::Unsupported(_) | ImageError::Limits(_))
}

fn photo_jpeg(src: &Src) -> Outcome {
    let d = src.data();
    if !starts(d, &[0xFF, 0xD8, 0xFF]) {
        return photo_other(src);
    }
    let info = jpeg::walk(d, 0);
    let mut out = Outcome::new(Verdict::OpensFine);
    out.system_thumb = false;
    let exif = info.as_ref().and_then(|i| i.exif.clone());
    if let Some(range) = exif.clone() {
        out.meta = exifinfo::from_tiff(d.get(range).unwrap_or_default());
    }
    match decode(d, ImageFormat::Jpeg) {
        Ok(img) => {
            let complete = info.as_ref().is_some_and(JpegInfo::complete) || src.capped();
            out.verdict = if complete {
                Verdict::OpensFine
            } else if bottom_is_blank(&img) {
                Verdict::PartlyDamaged("The bottom of the photo is missing".into())
            } else {
                part_missing()
            };
            set_size(&mut out.meta, &img);
            out.picture = Some(img);
        }
        Err(e) if not_damage(&e) || src.capped() => {
            out.verdict = Verdict::NotChecked;
            out.system_thumb = true;
        }
        Err(_) => {
            // The start is a JPEG, so the damage is further in. The EXIF thumbnail, if any,
            // still shows what the photo was.
            out.verdict = if info.is_some_and(|i| i.sof.is_some()) {
                part_missing()
            } else {
                not_this_kind(Kind::Photo)
            };
            out.picture = exif.and_then(|r| exif_thumbnail(d, r.start));
            out.system_thumb = out.picture.is_none();
        }
    }
    out
}

/// The small thumbnail cameras store in a JPEG's EXIF block.
fn exif_thumbnail(d: &[u8], tiff_start: usize) -> Option<DynamicImage> {
    let scan = tiff::scan(d, tiff_start)?;
    scan.jpegs
        .iter()
        .find_map(|&(off, len)| decode_preview(&declared_jpeg(d, off, len)?, d))
}

/// PNG, GIF, BMP, WebP and TIFF, plus photos whose bytes are another format than their name.
fn photo_other(src: &Src) -> Outcome {
    let d = src.data();
    let Ok(format) = image::guess_format(d) else {
        return Outcome::new(not_this_kind(Kind::Photo));
    };
    let mut out = Outcome::new(Verdict::OpensFine);
    out.system_thumb = false;
    out.meta = match format {
        ImageFormat::Tiff => exifinfo::from_tiff(d),
        ImageFormat::Png | ImageFormat::WebP => exifinfo::from_container(d),
        ImageFormat::Jpeg => return photo_jpeg(src),
        _ => Meta::default(),
    };
    match decode(d, format) {
        Ok(img) => {
            set_size(&mut out.meta, &img);
            out.picture = Some(img);
        }
        Err(e) if not_damage(&e) || src.capped() => {
            out.verdict = Verdict::NotChecked;
            out.system_thumb = true;
        }
        Err(_) => {
            out.verdict = part_missing();
            out.system_thumb = true;
        }
    }
    out
}

/// Decodes an embedded JPEG preview at reduced size: the decoder skips most of the inverse DCT
/// work, so a 24-megapixel preview costs a fraction of a full decode. Every byte of the
/// compressed data is still read, so damage inside it still fails the decode.
fn decode_preview(preview: &JpegInfo, d: &[u8]) -> Option<DynamicImage> {
    use jpeg_decoder::{Decoder, PixelFormat};
    // The decoder only handles these frame kinds (it gives up on others).
    if !preview.decodable_kind() {
        return None;
    }
    let mut dec = Decoder::new(preview.bytes(d));
    dec.set_max_decoding_buffer_size(usize::try_from(MAX_ALLOC).unwrap_or(usize::MAX));
    dec.read_info().ok()?;
    let info = dec.info()?;
    if info.width == 0 || info.height == 0 || u32::from(info.width.max(info.height)) > MAX_DIM {
        return None;
    }
    let (w, h) = dec.scale(THUMB_SIDE, THUMB_SIDE).ok()?;
    let pixels = dec.decode().ok()?;
    let (w, h) = (u32::from(w), u32::from(h));
    match dec.info()?.pixel_format {
        PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(DynamicImage::ImageRgb8),
        PixelFormat::L8 => image::GrayImage::from_raw(w, h, pixels).map(DynamicImage::ImageLuma8),
        PixelFormat::CMYK32 => {
            // Adobe CMYK JPEGs store inverted values.
            let rgb: Vec<u8> = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&[c, m, y, k]| {
                    let k = u16::from(k);
                    [c, m, y].map(|v| u8::try_from(u16::from(v) * k / 255).unwrap_or(255))
                })
                .collect();
            image::RgbImage::from_raw(w, h, rgb).map(DynamicImage::ImageRgb8)
        }
        PixelFormat::L16 => None,
    }
}

fn set_size(meta: &mut Meta, img: &DynamicImage) {
    meta.width = Some(img.width());
    meta.height = Some(img.height());
}

/// True when the bottom rows of a decoded picture are one flat colour, which is how a decoder
/// fills the part of a cut-short JPEG it never received.
fn bottom_is_blank(img: &DynamicImage) -> bool {
    let (w, h) = img.dimensions();
    if w == 0 || h < 16 {
        return false;
    }
    let step = (w / 64).max(1);
    let reference = img.get_pixel(0, h - 1);
    let close = |a: image::Rgba<u8>| {
        a.0.iter()
            .zip(reference.0.iter())
            .all(|(&x, &y)| x.abs_diff(y) <= 3)
    };
    let mut flat_rows = 0u32;
    for y in (0..h).rev() {
        let flat = (0..w)
            .step_by(step as usize)
            .all(|x| close(img.get_pixel(x, y)));
        if !flat {
            break;
        }
        flat_rows += 1;
    }
    flat_rows >= (h / 50).max(8) && flat_rows < h
}

// ---------------------------------------------------------------------------------------------
// RAW

/// Walks a JPEG whose position a file's own structure declares, keeping within the declared
/// length.
fn declared_jpeg(d: &[u8], off: u64, len: u64) -> Option<JpegInfo> {
    let off = usize::try_from(off).ok()?;
    let end = off
        .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
        .min(d.len());
    jpeg::walk(d.get(..end)?, off)
}

fn raw(src: &mut Src, ext: &str) -> Outcome {
    let d = src.data();
    let mut previews: Vec<JpegInfo> = Vec::new();
    let mut rgb: Vec<tiff::RgbStrip> = Vec::new();
    // Previews the file's own records point at. One of these not reaching its end marker,
    // in a file that isn't cut short, means damage inside the file.
    let mut declared = 0usize;
    let mut declared_broken = false;
    let mut cut_short = false;
    let mut meta = Meta::default();
    let mut add_declared = |previews: &mut Vec<JpegInfo>, off: u64, len: u64| {
        declared += 1;
        match declared_jpeg(d, off, len) {
            Some(p) => {
                declared_broken |= !p.complete();
                previews.push(p);
            }
            None => declared_broken = true,
        }
    };
    let header_ok = match ext {
        "cr3" => {
            let top = isobmff::top_level(src);
            let ok = top.first_is(b"ftyp")
                && top.boxes.first().is_some_and(|f| {
                    isobmff::brands(src, f)
                        .first()
                        .is_some_and(|b| b == b"crx ")
                });
            if ok {
                cut_short = top.runs_past_end;
                if let Some(moov) = top.find(b"moov") {
                    meta = cr3_meta(&isobmff::body(src, &moov));
                }
            }
            ok
        }
        "raf" => {
            let ok = starts(d, b"FUJIFILMCCD-RAW");
            if ok {
                let pair = |at| Some((u64::from(be_u32(d, at)?), u64::from(be_u32(d, at + 4)?)));
                if let Some((off, len)) = pair(84) {
                    add_declared(&mut previews, off, len);
                    cut_short |= off.saturating_add(len) > src.len();
                }
                if let Some((off, len)) = pair(100) {
                    cut_short |= off.saturating_add(len) > src.len();
                }
            }
            ok
        }
        "crw" => d.get(6..14) == Some(b"HEAPCCDR".as_slice()),
        "x3f" => starts(d, b"FOVb"),
        "mrw" => {
            let ok = starts(d, b"\0MRM");
            if ok {
                meta = mrw_meta(d);
            }
            ok
        }
        _ => {
            let ok = tiff::header(d, 0).is_some() || (ext == "iiq" && starts(d, b"IIII"));
            if let Some(scan) = tiff::scan(d, 0) {
                meta = exifinfo::from_tiff(d);
                if meta.orientation.is_none() {
                    meta.orientation = scan.orientation.and_then(|o| u8::try_from(o).ok());
                }
                for &(off, len) in &scan.jpegs {
                    add_declared(&mut previews, off, len);
                }
                rgb = scan.rgb;
                cut_short = scan.data_end > src.len();
            }
            ok
        }
    };
    if !header_ok {
        return Outcome::new(not_this_kind(Kind::Raw));
    }

    // Search the bytes when the file's own records gave nothing that makes a thumbnail
    // quickly. Cameras often hide a mid-size preview in their own data (Nikon's maker notes,
    // say) that decodes far faster than the full-size one.
    let sharp = |p: &JpegInfo| p.width.max(p.height) >= THUMB_SIDE;
    let quick = |p: &JpegInfo| {
        p.decodable_kind() && p.complete() && sharp(p) && p.area() <= QUICK_PREVIEW_AREA
    };
    let rgb_thumb = rgb
        .iter()
        .filter(|r| r.width.max(r.height) >= THUMB_SIZE)
        .min_by_key(|r| u64::from(r.width) * u64::from(r.height))
        .copied();
    if rgb_thumb.is_none() && !previews.iter().any(quick) {
        for p in jpeg::scan(d, MAX_PREVIEWS, MAX_MARKERS) {
            if !previews.iter().any(|q| q.start == p.start) {
                previews.push(p);
            }
        }
    }
    previews.retain(JpegInfo::decodable_kind);

    // The thumbnail comes from the cheapest source that is sharp enough: an uncompressed RGB
    // image, else the smallest JPEG preview of at least thumbnail size. Big previews cost
    // tens of milliseconds to decode, and the structure walk has already checked them.
    let mut picture = rgb_thumb.and_then(|r| rgb_image(d, r));
    let mut order: Vec<&JpegInfo> = previews.iter().collect();
    if picture.is_none() {
        order.sort_by_key(|p| {
            let size = if sharp(p) {
                p.area()
            } else {
                u64::MAX - p.area()
            };
            (!p.complete(), !sharp(p), size)
        });
    } else {
        // Only proving that a preview decodes: the smallest is quickest.
        order.sort_by_key(|p| (!p.complete(), p.area()));
    }
    let mut decoded = false;
    for p in order.iter().take(MAX_DECODE_TRIES) {
        if let Some(img) = decode_preview(p, d) {
            decoded = true;
            picture.get_or_insert(img);
            break;
        }
    }

    if let Some(largest) = previews.iter().max_by_key(|p| p.area()) {
        // Use the preview's EXIF (RAF keeps it there) and size to fill gaps.
        if let Some(exif) = largest.exif.clone() {
            meta.merge(exifinfo::from_tiff(d.get(exif).unwrap_or_default()));
        }
        if meta.width.is_none() {
            meta.width = Some(u32::from(largest.width));
            meta.height = Some(u32::from(largest.height));
        }
    }

    let verdict = if cut_short {
        end_missing("file")
    } else if decoded && !declared_broken {
        Verdict::OpensFine
    } else if declared > 0 || !previews.is_empty() {
        part_missing()
    } else {
        Verdict::NotChecked
    };
    Outcome {
        verdict,
        meta,
        system_thumb: picture.is_none(),
        picture,
    }
}

/// An uncompressed RGB image stored in a RAW file.
fn rgb_image(d: &[u8], r: tiff::RgbStrip) -> Option<DynamicImage> {
    let len = usize::try_from(u64::from(r.width) * u64::from(r.height) * 3).ok()?;
    let pixels = bytes::slice(d, usize::try_from(r.offset).ok()?, len)?;
    image::RgbImage::from_raw(r.width, r.height, pixels.to_vec()).map(DynamicImage::ImageRgb8)
}

/// Canon's UUID for the box in CR3's `moov` that holds the EXIF blocks.
const CANON_UUID: [u8; 16] = [
    0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A, 0x48,
];

/// EXIF from a CR3's `CMT1` (main IFD) and `CMT2` (EXIF IFD) blocks, and Canon's camera info
/// from `CMT3` (maker notes).
fn cr3_meta(moov: &[u8]) -> Meta {
    let mut meta = Meta::default();
    for b in isobmff::children(moov, 0, moov.len()) {
        let (Ok(body), Ok(end)) = (usize::try_from(b.body), usize::try_from(b.end)) else {
            continue;
        };
        if &b.typ != b"uuid" || moov.get(body..body.saturating_add(16)) != Some(&CANON_UUID[..]) {
            continue;
        }
        for c in isobmff::children(moov, body.saturating_add(16), end) {
            let (Ok(s), Ok(e)) = (usize::try_from(c.body), usize::try_from(c.end)) else {
                continue;
            };
            let block = moov.get(s..e).unwrap_or_default();
            match &c.typ {
                b"CMT1" | b"CMT2" => meta.merge(exifinfo::from_tiff(block)),
                b"CMT3" => meta.merge(exifinfo::canon_camera_info(block)),
                _ => {}
            }
        }
    }
    meta
}

/// Where a CR3's timed-metadata sample (`CTMD`) sits, as (offset within the file, length).
/// Some cameras (the EOS R5) keep their maker notes, with the shutter count, there rather than
/// in `moov`. It usually sits near the end of the file, past what a check reads, so the caller
/// reads it separately. `head` is the start of the file, holding `moov`.
pub fn cr3_metadata_track(head: &[u8]) -> Option<(u64, u64)> {
    let mut src = Src::new(head, None);
    let top = isobmff::top_level(&mut src);
    let moov = top.find(b"moov")?;
    let moov = isobmff::body(&mut src, &moov);
    let path = |buf: &[u8], from: usize, to: usize, typ: &[u8; 4]| {
        isobmff::children(buf, from, to)
            .into_iter()
            .find(|b| &b.typ == typ)
            .and_then(|b| Some((usize::try_from(b.body).ok()?, usize::try_from(b.end).ok()?)))
    };
    for trak in isobmff::children(&moov, 0, moov.len()) {
        if &trak.typ != b"trak" {
            continue;
        }
        let (Ok(tb), Ok(te)) = (usize::try_from(trak.body), usize::try_from(trak.end)) else {
            continue;
        };
        let Some((mb, me)) = path(&moov, tb, te, b"mdia") else {
            continue;
        };
        let Some((nb, ne)) = path(&moov, mb, me, b"minf") else {
            continue;
        };
        let Some((sb, se)) = path(&moov, nb, ne, b"stbl") else {
            continue;
        };
        let Some((db, _)) = path(&moov, sb, se, b"stsd") else {
            continue;
        };
        // stsd: version and flags, entry count, then the first entry's size and type.
        if moov.get(db.saturating_add(12)..db.saturating_add(16)) != Some(b"CTMD") {
            continue;
        }
        let (zb, _) = path(&moov, sb, se, b"stsz")?;
        let fixed = be_u32(&moov, zb.saturating_add(4))?;
        let len = if fixed != 0 {
            fixed
        } else {
            be_u32(&moov, zb.saturating_add(12))?
        };
        let offset = if let Some((cb, _)) = path(&moov, sb, se, b"co64") {
            let hi = u64::from(be_u32(&moov, cb.saturating_add(8))?);
            let lo = u64::from(be_u32(&moov, cb.saturating_add(12))?);
            (hi << 32) | lo
        } else {
            let (cb, _) = path(&moov, sb, se, b"stco")?;
            u64::from(be_u32(&moov, cb.saturating_add(8))?)
        };
        return (len > 0 && len <= 4 << 20).then_some((offset, u64::from(len)));
    }
    None
}

/// Canon's camera-info blocks from a CR3 timed-metadata sample, joined. The sample holds
/// TIFF-format records; any with a camera-info entry contribute it.
pub fn cr3_metadata_block(ctmd: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = 0usize;
    let mut found = 0;
    while found < 8
        && let Some(i) = ctmd
            .get(at..)
            .and_then(|rest| rest.windows(4).position(|w| w == b"II*\0"))
    {
        let start = at + i;
        if let Some(b) =
            exifinfo::canon_camera_info(ctmd.get(start..).unwrap_or_default()).maker_block
        {
            out.extend_from_slice(&b);
            found += 1;
        }
        at = start + 4;
    }
    (!out.is_empty()).then_some(out)
}

/// EXIF from a Minolta MRW's `TTW` block, which is a TIFF.
fn mrw_meta(d: &[u8]) -> Meta {
    let data_start = be_u32(d, 4)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    let mut at = 8usize;
    for _ in 0..64 {
        let (Some(tag), Some(len)) = (d.get(at..at.saturating_add(4)), be_u32(d, at + 4)) else {
            break;
        };
        let body = at.saturating_add(8);
        let end = body.saturating_add(usize::try_from(len).unwrap_or(usize::MAX));
        if tag == b"\0TTW" {
            return exifinfo::from_tiff(d.get(body..end.min(d.len())).unwrap_or_default());
        }
        if end > data_start.saturating_add(8) || end <= at {
            break;
        }
        at = end;
    }
    Meta::default()
}

// ---------------------------------------------------------------------------------------------
// HEIF and video

fn heif(src: &mut Src, ext: &str) -> Outcome {
    let top = isobmff::top_level(src);
    let brands = top
        .boxes
        .first()
        .filter(|b| &b.typ == b"ftyp")
        .map(|f| isobmff::brands(src, f))
        .unwrap_or_default();
    let accepted: &[&[u8; 4]] = if ext == "avif" {
        &[b"avif", b"avis", b"mif1", b"msf1"]
    } else {
        &[
            b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1", b"mif2",
        ]
    };
    if !brands.iter().any(|b| accepted.contains(&b)) {
        return Outcome::new(not_this_kind(Kind::Photo));
    }
    let mut out = Outcome::new(if top.find(b"meta").is_none() {
        part_missing()
    } else if top.runs_past_end {
        end_missing("file")
    } else {
        Verdict::OpensFine
    });
    out.meta = exifinfo::from_container(src.data());
    out
}

fn video_mp4(src: &mut Src, ext: &str) -> Outcome {
    let top = isobmff::top_level(src);
    let first_ok = top.first_is(b"ftyp")
        || (ext == "mov"
            && top.boxes.first().is_some_and(|b| {
                matches!(
                    &b.typ,
                    b"wide" | b"free" | b"skip" | b"mdat" | b"moov" | b"pnot"
                )
            }));
    if !first_ok {
        return Outcome::new(not_this_kind(Kind::Video));
    }
    let Some(moov) = top.find(b"moov") else {
        let mut out = Outcome::new(Verdict::PartlyDamaged(
            "The video's index is missing, so most players won't open it".into(),
        ));
        out.system_thumb = false;
        return out;
    };
    let mut out = Outcome::new(if top.runs_past_end {
        end_missing("video")
    } else {
        Verdict::OpensFine
    });
    out.meta.taken = isobmff::recorded(&isobmff::body(src, &moov));
    out
}

fn video_avi(src: &Src) -> Outcome {
    let d = src.data();
    if !starts(d, b"RIFF") || d.get(8..12) != Some(b"AVI ".as_slice()) {
        return Outcome::new(not_this_kind(Kind::Video));
    }
    let declared = bytes::u32_at(d, 4, bytes::Endian::Little).map_or(0, u64::from);
    Outcome::new(if declared.saturating_add(8) > src.len() {
        end_missing("video")
    } else {
        Verdict::NotChecked
    })
}

/// AVCHD and other transport streams: 188-byte packets, or 192-byte ones with a 4-byte
/// timestamp first, each starting with the sync byte 0x47.
fn video_ts(src: &Src) -> Outcome {
    let d = src.data();
    let synced =
        |first: usize, stride: usize| (0..4).all(|i| d.get(first + i * stride) == Some(&0x47));
    let ok = synced(0, 188) || synced(4, 192);
    Outcome::new(if ok {
        Verdict::NotChecked
    } else {
        not_this_kind(Kind::Video)
    })
}

/// Checks a magic number at the start; `NotChecked` when it matches.
fn magic(src: &Src, kind: Kind, any_of: &[&[u8]]) -> Outcome {
    let ok = any_of.iter().any(|m| starts(src.data(), m));
    Outcome::new(if ok {
        Verdict::NotChecked
    } else {
        not_this_kind(kind)
    })
}

// ---------------------------------------------------------------------------------------------
// Documents

fn tail(src: &mut Src, n: u64) -> Vec<u8> {
    let from = src.len().saturating_sub(n);
    src.read_vec(from, usize::try_from(n).unwrap_or(usize::MAX))
}

fn pdf(src: &mut Src) -> Outcome {
    let head = src
        .data()
        .get(..src.data().len().min(1024))
        .unwrap_or_default();
    if memchr::memmem::find(head, b"%PDF-").is_none() {
        return Outcome::new(not_this_kind(Kind::Document));
    }
    let end = tail(src, 2048);
    Outcome::new(if memchr::memmem::find(&end, b"%%EOF").is_some() {
        Verdict::OpensFine
    } else {
        end_missing("document")
    })
}

fn zip(src: &mut Src, kind: Kind) -> Outcome {
    let d = src.data();
    if !starts(d, b"PK\x03\x04") && !starts(d, b"PK\x05\x06") {
        return Outcome::new(not_this_kind(kind));
    }
    // The end record is 22 bytes plus a comment of up to 65,535.
    let end = tail(src, 22 + 65_535);
    Outcome::new(if memchr::memmem::rfind(&end, b"PK\x05\x06").is_some() {
        Verdict::OpensFine
    } else {
        end_missing(noun(kind))
    })
}

// ---------------------------------------------------------------------------------------------
// Thumbnails

/// Shrinks, turns upright and writes a thumbnail. Returns true when the file was written.
fn write_thumb(picture: DynamicImage, orientation: Option<u8>, path: &Path) -> bool {
    let mut small = if picture.width() > THUMB_SIZE || picture.height() > THUMB_SIZE {
        picture.thumbnail(THUMB_SIZE, THUMB_SIZE)
    } else {
        picture
    };
    if let Some(o) = orientation.and_then(image::metadata::Orientation::from_exif) {
        small.apply_orientation(o);
    }
    let rgb = flatten(&small);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && std::fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    let Ok(f) = std::fs::File::create(path) else {
        return false;
    };
    let mut w = BufWriter::new(f);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, THUMB_QUALITY)
        .encode_image(&rgb)
        .is_ok()
        && std::io::Write::flush(&mut w).is_ok()
}

/// Drops transparency by laying the picture over white.
fn flatten(img: &DynamicImage) -> image::RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = u16::from(p[3]);
        let mix = |c: u8| {
            let v = (u16::from(c) * a + 255 * (255 - a)) / 255;
            u8::try_from(v).unwrap_or(255)
        };
        image::Rgb([mix(p[0]), mix(p[1]), mix(p[2])])
    })
}
