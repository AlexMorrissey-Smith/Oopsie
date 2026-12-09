//! Tests for [`inspect`](super::inspect). All test files are built here in code.

use super::*;
use std::time::Instant;

// ---------------------------------------------------------------------------------------------
// Builders

/// A tag value for the TIFF builder.
enum V<'a> {
    Ascii(&'a str),
    Short(u16),
    Long(u32),
    Shorts(&'a [u16]),
    Undefined(&'a [u8]),
}

impl V<'_> {
    fn typ_count_bytes(&self) -> (u16, u32, Vec<u8>) {
        match self {
            V::Ascii(s) => {
                let mut b = s.as_bytes().to_vec();
                b.push(0);
                (2, b.len() as u32, b)
            }
            V::Short(v) => (3, 1, v.to_le_bytes().to_vec()),
            V::Long(v) => (4, 1, v.to_le_bytes().to_vec()),
            V::Shorts(v) => (
                3,
                v.len() as u32,
                v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            ),
            V::Undefined(b) => (7, b.len() as u32, b.to_vec()),
        }
    }
}

/// One little-endian IFD placed at absolute offset `at`, with its out-of-line values after it.
fn ifd(entries: &[(u16, V)], at: usize, next: u32) -> Vec<u8> {
    let mut sorted: Vec<&(u16, V)> = entries.iter().collect();
    sorted.sort_by_key(|e| e.0);
    let head = 2 + 12 * sorted.len() + 4;
    let mut out = (sorted.len() as u16).to_le_bytes().to_vec();
    let mut data = Vec::new();
    for (tag, v) in sorted {
        let (typ, count, bytes) = v.typ_count_bytes();
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&typ.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        if bytes.len() <= 4 {
            let mut inline = bytes.clone();
            inline.resize(4, 0);
            out.extend_from_slice(&inline);
        } else {
            let off = (at + head + data.len()) as u32;
            out.extend_from_slice(&off.to_le_bytes());
            data.extend_from_slice(&bytes);
            if data.len() % 2 == 1 {
                data.push(0);
            }
        }
    }
    out.extend_from_slice(&next.to_le_bytes());
    out.extend_from_slice(&data);
    out
}

/// A TIFF with a main IFD and an EXIF IFD. `magic` is normally 42.
fn tiff(ifd0: Vec<(u16, V)>, exif: Vec<(u16, V)>, magic: u16) -> Vec<u8> {
    let mut out = vec![b'I', b'I'];
    out.extend_from_slice(&magic.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    let mut ifd0 = ifd0;
    if exif.is_empty() {
        out.extend(ifd(&ifd0, 8, 0));
        return out;
    }
    // Size the main IFD with a placeholder pointer, then fill in where the EXIF IFD lands.
    ifd0.push((0x8769, V::Long(0)));
    let len0 = ifd(&ifd0, 8, 0).len();
    let exif_at = 8 + len0;
    if let Some(last) = ifd0.last_mut() {
        last.1 = V::Long(exif_at as u32);
    }
    out.extend(ifd(&ifd0, 8, 0));
    out.extend(ifd(&exif, exif_at, 0));
    out
}

/// A TIFF whose IFDs are chained one after another (IFD0, IFD1, ...), as in a CR2.
fn tiff_chain(ifds: &[Vec<(u16, V)>]) -> Vec<u8> {
    let mut out = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
    let mut at = 8;
    for (i, entries) in ifds.iter().enumerate() {
        let len = ifd(entries, at, 0).len();
        let next = if i + 1 < ifds.len() { at + len } else { 0 };
        out.extend(ifd(entries, at, next as u32));
        at += len;
    }
    out
}

fn standard_exif(orientation: u16) -> Vec<u8> {
    tiff(
        vec![
            (0x010F, V::Ascii("Canon")),
            (0x0110, V::Ascii("Canon EOS R6")),
            (0x0112, V::Short(orientation)),
        ],
        vec![
            (0x9003, V::Ascii("2024:05:06 07:08:09")),
            (0xA434, V::Ascii("RF24-105mm F4 L IS USM")),
        ],
        42,
    )
}

/// A smooth picture with light grain, which compresses like a real photo (a 24 MP JPEG of it
/// is a few megabytes).
fn photo_like(w: u32, h: u32) -> DynamicImage {
    let mut rng = Rng(42);
    DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
        let grain = (rng.next() % 9) as u8;
        image::Rgb([
            ((x * 255 / w.max(1)) as u8).saturating_add(grain),
            ((y * 255 / h.max(1)) as u8).saturating_add(grain),
            (((x + y) / 37 % 200) as u8).saturating_add(grain),
        ])
    }))
}

/// A picture with detail, so cut-short files lose visible content.
fn picture(w: u32, h: u32) -> DynamicImage {
    DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
        let v = (x.wrapping_mul(7) ^ y.wrapping_mul(13)) as u8;
        image::Rgb([v, x as u8, y as u8])
    }))
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&img.to_rgb8())
        .unwrap();
    out
}

/// A JPEG with an EXIF segment holding `tiff`.
fn jpeg_with_exif(w: u32, h: u32, tiff: &[u8]) -> Vec<u8> {
    let plain = encode_jpeg(&picture(w, h), 85);
    let mut app1 = vec![0xFF, 0xE1];
    app1.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(tiff);
    let mut out = plain[..2].to_vec();
    out.extend(app1);
    out.extend_from_slice(&plain[2..]);
    out
}

/// A TIFF-based "RAW": EXIF details, a JPEG preview declared with tags 0x201/0x202, and an
/// uncompressed strip standing in for the sensor data.
fn fake_raw(preview: &[u8], strip_len: usize) -> Vec<u8> {
    const PREVIEW_AT: usize = 4096;
    let strip_at = PREVIEW_AT + preview.len();
    let mut out = tiff(
        vec![
            (0x010F, V::Ascii("NIKON CORPORATION")),
            (0x0110, V::Ascii("NIKON Z 6")),
            (0x0112, V::Short(1)),
            (0x0103, V::Short(1)),
            (0x0111, V::Long(strip_at as u32)),
            (0x0117, V::Long(strip_len as u32)),
            (0x0201, V::Long(PREVIEW_AT as u32)),
            (0x0202, V::Long(preview.len() as u32)),
        ],
        vec![
            (0x9003, V::Ascii("2023:12:24 18:00:00")),
            (0xA434, V::Ascii("NIKKOR Z 50mm f/1.8 S")),
        ],
        42,
    );
    out.resize(PREVIEW_AT, 0);
    out.extend_from_slice(preview);
    out.extend((0..strip_len).map(|i| (i * 31 % 251) as u8));
    out
}

/// A RAW laid out like a CR2: IFD0 holds the full-size JPEG preview as a strip, IFD1 a
/// 160 by 120 JPEG thumbnail, IFD2 a small uncompressed RGB image, IFD3 the sensor data
/// (`tail_len` bytes).
fn fake_cr2(preview: &[u8], w: u32, h: u32, tail_len: usize) -> Vec<u8> {
    const PREVIEW_AT: usize = 4096;
    let thumb = encode_jpeg(&picture(160, 120), 80);
    let thumb_at = PREVIEW_AT + preview.len();
    let rgb_at = thumb_at + thumb.len();
    let rgb_len = (w * h * 3) as usize;
    let raw_at = rgb_at + rgb_len;
    let mut out = tiff_chain(&[
        vec![
            (0x010F, V::Ascii("Canon")),
            (0x0110, V::Ascii("Canon EOS 5D Mark IV")),
            (0x0103, V::Short(6)),
            (0x0111, V::Long(PREVIEW_AT as u32)),
            (0x0117, V::Long(preview.len() as u32)),
        ],
        vec![
            (0x0201, V::Long(thumb_at as u32)),
            (0x0202, V::Long(thumb.len() as u32)),
        ],
        vec![
            (0x0100, V::Long(w)),
            (0x0101, V::Long(h)),
            (0x0102, V::Shorts(&[8, 8, 8])),
            (0x0103, V::Short(1)),
            (0x0106, V::Short(2)),
            (0x0115, V::Short(3)),
            (0x0111, V::Long(rgb_at as u32)),
            (0x0117, V::Long(rgb_len as u32)),
        ],
        vec![
            (0x0103, V::Short(6)),
            (0x0111, V::Long(raw_at as u32)),
            (0x0117, V::Long(tail_len as u32)),
        ],
    ]);
    out.resize(PREVIEW_AT, 0);
    out.extend_from_slice(preview);
    out.extend_from_slice(&thumb);
    out.extend((0..rgb_len).map(|i| (i % 256) as u8));
    // The sensor data is a lossless JPEG stream, which the decoder can't open but the
    // structure walk can follow.
    let mut raw = vec![
        0xFF, 0xD8, 0xFF, 0xC3, 0, 11, 14, 0x0F, 0xA0, 0x17, 0x70, 1, 1, 0x11, 0,
    ];
    raw.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0, 0]);
    raw.extend((raw.len()..tail_len - 2).map(|i| (i * 31 % 251) as u8));
    raw.extend_from_slice(&[0xFF, 0xD9]);
    out.extend(raw);
    out
}

fn mp4_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(typ);
    out.extend_from_slice(body);
    out
}

fn mvhd(created_1904: u32) -> Vec<u8> {
    let mut body = vec![0u8; 4]; // version 0, flags
    body.extend_from_slice(&created_1904.to_be_bytes());
    body.extend_from_slice(&created_1904.to_be_bytes());
    body.extend_from_slice(&1000u32.to_be_bytes());
    body.extend_from_slice(&5000u32.to_be_bytes());
    body.resize(100, 0);
    mp4_box(b"mvhd", &body)
}

fn mp4(with_moov: bool) -> Vec<u8> {
    let mut d = mp4_box(b"ftyp", b"isom\0\0\x02\0isomiso2mp41");
    d.extend(mp4_box(b"mdat", &[7u8; 5000]));
    if with_moov {
        // 2024-02-29 12:34:56 UTC.
        d.extend(mp4_box(b"moov", &mvhd(1_709_210_096 + 2_082_844_800)));
    }
    d
}

fn heic(brand: &[u8; 4], with_meta: bool) -> Vec<u8> {
    let mut ftyp = brand.to_vec();
    ftyp.extend_from_slice(&[0, 0, 0, 0]);
    ftyp.extend_from_slice(b"mif1");
    ftyp.extend_from_slice(brand);
    let mut d = mp4_box(b"ftyp", &ftyp);
    if with_meta {
        d.extend(mp4_box(b"meta", &[0u8; 32]));
    }
    d.extend(mp4_box(b"mdat", &[1u8; 300]));
    d
}

fn zip_bytes() -> Vec<u8> {
    let mut d = b"PK\x03\x04".to_vec();
    d.extend_from_slice(&[0u8; 26]);
    d.extend_from_slice(&[9u8; 100]);
    d.extend_from_slice(b"PK\x01\x02");
    d.extend_from_slice(&[0u8; 42]);
    d.extend_from_slice(b"PK\x05\x06");
    d.extend_from_slice(&[0u8; 18]);
    d
}

/// A small, deterministic random-number source.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, n: usize) -> Vec<u8> {
        (0..n).map(|_| self.next() as u8).collect()
    }
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn thumb(&self) -> PathBuf {
        self.dir.path().join("thumbs").join("t.jpg")
    }

    /// Runs the check without the panic guard, so a bug fails the test instead of hiding.
    fn run(&self, data: &[u8], ext: &str) -> Inspection {
        inspect_inner(data, None, ext, &self.thumb())
    }

    fn run_with_file(&self, data: &[u8], ext: &str) -> Inspection {
        let path = self.dir.path().join(format!("file.{ext}"));
        std::fs::write(&path, data).unwrap();
        inspect_inner(data, Some(&path), ext, &self.thumb())
    }
}

fn thumb_size(path: &Path) -> (u32, u32) {
    image::open(path).unwrap().dimensions()
}

fn partly(msg: &str) -> Verdict {
    Verdict::PartlyDamaged(msg.into())
}

// ---------------------------------------------------------------------------------------------
// Photos

/// Checks a thumbnail's size, allowing one pixel of rounding on the short side.
fn assert_thumb(path: &Path, want: (u32, u32)) {
    let (w, h) = thumb_size(path);
    assert!(
        w.abs_diff(want.0) <= 1 && h.abs_diff(want.1) <= 1,
        "thumbnail is {w} by {h}, wanted about {} by {}",
        want.0,
        want.1
    );
}

#[test]
fn jpeg_with_exif_opens_fine_and_reads_details() {
    let fx = Fixture::new();
    let data = jpeg_with_exif(640, 480, &standard_exif(6));
    let r = fx.run(&data, "jpg");
    assert_eq!(r.verdict, Verdict::OpensFine);
    let photo = r.photo.unwrap();
    assert_eq!(photo.camera.as_deref(), Some("Canon EOS R6"));
    assert_eq!(photo.lens.as_deref(), Some("RF24-105mm F4 L IS USM"));
    assert_eq!(photo.taken.as_deref(), Some("2024-05-06 07:08:09"));
    // Orientation 6 turns the picture a quarter turn: shown upright it is 480 by 640.
    assert_eq!((photo.width, photo.height), (Some(480), Some(640)));
    assert_eq!(thumb_size(&r.thumb.unwrap()), (240, 320));
}

#[test]
fn the_public_entry_point_works_too() {
    let fx = Fixture::new();
    let data = jpeg_with_exif(64, 48, &standard_exif(1));
    let r = inspect(&data, None, "JPG", &fx.thumb());
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert_eq!(thumb_size(&r.thumb.unwrap()), (64, 48));
}

#[test]
fn cut_short_jpeg_is_partly_damaged() {
    let fx = Fixture::new();
    let data = jpeg_with_exif(800, 600, &standard_exif(1));
    let cut = &data[..data.len() * 6 / 10];
    let r = fx.run(cut, "jpg");
    assert_eq!(r.verdict, partly("The bottom of the photo is missing"));
    // What survived is still shown, and the details still read.
    assert!(r.thumb.is_some());
    assert_eq!(r.photo.unwrap().camera.as_deref(), Some("Canon EOS R6"));
}

#[test]
fn jpeg_that_wont_decode_shows_its_exif_thumbnail() {
    let fx = Fixture::new();
    // EXIF with a 160 by 120 thumbnail in IFD1, as cameras write it.
    let small = encode_jpeg(&picture(160, 120), 80);
    let mut exif = tiff_chain(&[
        vec![(0x0110, V::Ascii("X-T4"))],
        vec![
            (0x0201, V::Long(512)),
            (0x0202, V::Long(small.len() as u32)),
        ],
    ]);
    exif.resize(512, 0);
    exif.extend_from_slice(&small);
    let whole = jpeg_with_exif(400, 300, &exif);
    // Cut the photo right after its frame header, so it has no picture data at all.
    let sof = whole.windows(2).rposition(|w| w == [0xFF, 0xC0]).unwrap();
    let sof_len = usize::from(u16::from_be_bytes([whole[sof + 2], whole[sof + 3]]));
    let r = fx.run(&whole[..sof + 2 + sof_len], "jpg");
    assert_eq!(r.verdict, part_missing());
    assert_thumb(&r.thumb.unwrap(), (160, 120));
    assert_eq!(r.photo.unwrap().camera.as_deref(), Some("X-T4"));
}

#[test]
fn jpeg_cut_just_before_its_end_is_partly_damaged() {
    let fx = Fixture::new();
    let data = jpeg_with_exif(64, 64, &standard_exif(1));
    let r = fx.run(&data[..data.len() - 2], "jpg");
    assert!(matches!(r.verdict, Verdict::PartlyDamaged(_)));
}

#[test]
fn a_capped_jpeg_is_not_called_damaged() {
    // The caller read only the first part, but the file on disk is whole.
    let fx = Fixture::new();
    let data = jpeg_with_exif(256, 256, &standard_exif(1));
    let path = fx.dir.path().join("whole.jpg");
    std::fs::write(&path, &data).unwrap();
    let r = inspect_inner(&data[..data.len() - 100], Some(&path), "jpg", &fx.thumb());
    assert!(!matches!(
        r.verdict,
        Verdict::PartlyDamaged(_) | Verdict::ProbablyDamaged(_)
    ));
}

#[test]
fn random_bytes_named_jpg_are_probably_damaged() {
    let fx = Fixture::new();
    let data = Rng(7).bytes(10_000);
    let r = fx.run(&data, "jpg");
    assert_eq!(
        r.verdict,
        Verdict::ProbablyDamaged("This doesn't look like a photo any more".into())
    );
    assert_eq!(r.thumb, None);
    let zeros = fx.run(&[0u8; 4096], "jpg");
    assert!(matches!(zeros.verdict, Verdict::ProbablyDamaged(_)));
}

#[test]
fn png_opens_fine_and_cut_png_is_partly_damaged() {
    let fx = Fixture::new();
    let mut png = Vec::new();
    picture(500, 400)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let r = fx.run(&png, "png");
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert_eq!(thumb_size(&r.thumb.unwrap()), (320, 256));
    let photo = r.photo.unwrap();
    assert_eq!((photo.width, photo.height), (Some(500), Some(400)));

    let r = fx.run(&png[..png.len() / 2], "png");
    assert_eq!(r.verdict, part_missing());
}

#[test]
fn photo_in_another_format_than_its_name_still_opens() {
    let fx = Fixture::new();
    let mut png = Vec::new();
    picture(20, 20)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    assert_eq!(fx.run(&png, "jpg").verdict, Verdict::OpensFine);
}

#[test]
fn transparent_png_thumbnail_is_flattened() {
    let fx = Fixture::new();
    let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        10,
        10,
        image::Rgba([0, 0, 0, 0]),
    ));
    let mut png = Vec::new();
    img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let r = fx.run(&png, "png");
    let thumb = image::open(r.thumb.unwrap()).unwrap().to_rgb8();
    assert!(thumb.get_pixel(5, 5).0.iter().all(|&c| c > 240));
}

// ---------------------------------------------------------------------------------------------
// RAW

#[test]
fn tiff_based_raws_show_their_preview_and_details() {
    let preview = encode_jpeg(&picture(1024, 683), 80);
    let data = fake_raw(&preview, 50_000);
    for ext in ["nef", "cr2", "arw", "dng"] {
        let fx = Fixture::new();
        let r = fx.run(&data, ext);
        assert_eq!(r.verdict, Verdict::OpensFine, "{ext}");
        assert_thumb(&r.thumb.unwrap(), (320, 213));
        let photo = r.photo.unwrap();
        assert_eq!(photo.camera.as_deref(), Some("NIKON Z 6"), "{ext}");
        assert_eq!(photo.lens.as_deref(), Some("NIKKOR Z 50mm f/1.8 S"));
        assert_eq!(photo.taken.as_deref(), Some("2023-12-24 18:00:00"));
        assert_eq!((photo.width, photo.height), (Some(1024), Some(683)));
    }
}

#[test]
fn raw_thumbnail_comes_from_its_uncompressed_rgb_image() {
    let fx = Fixture::new();
    let preview = encode_jpeg(&picture(1200, 800), 80);
    let data = fake_cr2(&preview, 362, 234, 10_000);
    let r = fx.run(&data, "cr2");
    assert_eq!(r.verdict, Verdict::OpensFine);
    // 362 by 234 shrinks to 320 by 206; the 1200 px preview would give 320 by 213.
    assert_thumb(&r.thumb.unwrap(), (320, 206));
    assert_eq!(
        r.photo.unwrap().camera.as_deref(),
        Some("Canon EOS 5D Mark IV")
    );
}

#[test]
fn raw_with_a_broken_declared_preview_is_partly_damaged() {
    let fx = Fixture::new();
    let preview = encode_jpeg(&picture(1200, 800), 80);
    let mut data = fake_cr2(&preview, 362, 234, 10_000);
    // Break the preview's segment structure in its middle; the RGB image still shows.
    let mid = 4096 + preview.len() / 2;
    data[mid..mid + 64].fill(0xFF);
    data[mid + 64] = 0xD8;
    let r = fx.run(&data, "cr2");
    assert_eq!(r.verdict, part_missing());
    assert!(r.thumb.is_some());
}

#[test]
fn raw_cut_short_says_the_end_is_missing() {
    let fx = Fixture::new();
    let preview = encode_jpeg(&picture(400, 300), 80);
    let data = fake_raw(&preview, 50_000);
    let r = fx.run(&data[..data.len() - 1000], "nef");
    assert_eq!(r.verdict, end_missing("file"));
    // The preview survived, so there is still a thumbnail.
    assert!(r.thumb.is_some());
}

#[test]
fn raw_whose_preview_is_damaged_is_partly_damaged() {
    let fx = Fixture::new();
    let preview = encode_jpeg(&picture(400, 300), 80);
    let mut data = fake_raw(&preview, 1000);
    // Wipe the preview's start so nothing decodes.
    for b in &mut data[4096..4096 + 600] {
        *b = 0;
    }
    let r = fx.run(&data, "nef");
    assert_eq!(r.verdict, part_missing());
}

#[test]
fn raw_preview_found_by_searching_when_not_declared() {
    let fx = Fixture::new();
    // An ORF-style header (magic "RO") with no preview tags; the preview sits in the data.
    let mut data = tiff(vec![(0x0110, V::Ascii("E-M1MarkII"))], vec![], 0x4F52);
    data.resize(2048, 0);
    data.extend(encode_jpeg(&picture(640, 480), 80));
    data.extend([0u8; 512]);
    let r = fx.run(&data, "orf");
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert!(r.thumb.is_some());
    assert_eq!(r.photo.unwrap().camera.as_deref(), Some("E-M1MarkII"));
}

#[test]
fn raw_preview_in_panasonic_field_is_found() {
    let fx = Fixture::new();
    let preview = encode_jpeg(&picture(640, 480), 80);
    let data = tiff(vec![(0x002E, V::Undefined(&preview))], vec![], 0x0055);
    let r = fx.run(&data, "rw2");
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert!(r.thumb.is_some());
}

#[test]
fn raw_without_any_preview_is_not_checked() {
    let fx = Fixture::new();
    let data = tiff(vec![(0x0110, V::Ascii("Model"))], vec![], 42);
    assert_eq!(fx.run(&data, "dng").verdict, Verdict::NotChecked);
}

#[test]
fn random_bytes_named_raw_are_probably_damaged() {
    let fx = Fixture::new();
    let data = Rng(99).bytes(20_000);
    for ext in ["nef", "cr2", "cr3", "raf", "crw", "x3f", "mrw", "iiq"] {
        assert_eq!(
            fx.run(&data, ext).verdict,
            Verdict::ProbablyDamaged("This doesn't look like a photo any more".into()),
            "{ext}"
        );
    }
}

#[test]
fn cr3_reads_its_exif_blocks_and_preview() {
    let fx = Fixture::new();
    let cmt1 = tiff(
        vec![
            (0x010F, V::Ascii("Canon")),
            (0x0110, V::Ascii("Canon EOS R5")),
            (0x0112, V::Short(8)),
        ],
        vec![],
        42,
    );
    let cmt2 = tiff(vec![(0x9003, V::Ascii("2022:01:02 03:04:05"))], vec![], 42);
    let mut uuid = CANON_UUID.to_vec();
    uuid.extend(mp4_box(b"CMT1", &cmt1));
    uuid.extend(mp4_box(b"CMT2", &cmt2));
    let mut d = mp4_box(b"ftyp", b"crx \0\0\0\x01crx isom");
    d.extend(mp4_box(b"moov", &mp4_box(b"uuid", &uuid)));
    d.extend(mp4_box(b"mdat", &encode_jpeg(&picture(600, 400), 80)));
    let r = fx.run(&d, "cr3");
    assert_eq!(r.verdict, Verdict::OpensFine);
    let photo = r.photo.unwrap();
    assert_eq!(photo.camera.as_deref(), Some("Canon EOS R5"));
    assert_eq!(photo.taken.as_deref(), Some("2022-01-02 03:04:05"));
    // Orientation 8 is a quarter turn.
    assert_eq!((photo.width, photo.height), (Some(400), Some(600)));
    assert_thumb(&r.thumb.unwrap(), (213, 320));

    let cut = &d[..d.len() - 100];
    assert_eq!(fx.run(cut, "cr3").verdict, end_missing("file"));
}

#[test]
fn raf_uses_its_header_and_the_preview_exif() {
    let fx = Fixture::new();
    let preview = jpeg_with_exif(500, 400, &standard_exif(1));
    let mut d = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
    d.resize(160, 0);
    let jpeg_at = 160u32;
    d[84..88].copy_from_slice(&jpeg_at.to_be_bytes());
    d[88..92].copy_from_slice(&(preview.len() as u32).to_be_bytes());
    let cfa_at = jpeg_at + preview.len() as u32;
    d[100..104].copy_from_slice(&cfa_at.to_be_bytes());
    d[104..108].copy_from_slice(&2000u32.to_be_bytes());
    d.extend_from_slice(&preview);
    d.extend([3u8; 2000]);
    let r = fx.run(&d, "raf");
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert_eq!(r.photo.unwrap().camera.as_deref(), Some("Canon EOS R6"));
    assert_eq!(
        fx.run(&d[..d.len() - 10], "raf").verdict,
        end_missing("file")
    );
}

// ---------------------------------------------------------------------------------------------
// Video, HEIC and documents

#[test]
fn mp4_with_its_index_opens_fine_and_has_a_time() {
    let fx = Fixture::new();
    let r = fx.run(&mp4(true), "mp4");
    assert_eq!(r.verdict, Verdict::OpensFine);
    assert_eq!(
        r.photo.unwrap().taken.as_deref(),
        Some("2024-02-29 12:34:56")
    );
}

#[test]
fn mp4_without_its_index_is_partly_damaged() {
    let fx = Fixture::new();
    let r = fx.run(&mp4(false), "mov");
    assert_eq!(
        r.verdict,
        partly("The video's index is missing, so most players won't open it")
    );
}

#[test]
fn mp4_cut_short_says_the_end_is_missing() {
    let fx = Fixture::new();
    let mut d = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
    d.extend(mp4_box(b"moov", &mvhd(0)));
    d.extend(mp4_box(b"mdat", &[7u8; 5000]));
    let r = fx.run(&d[..d.len() - 100], "mp4");
    assert_eq!(r.verdict, end_missing("video"));
    assert_eq!(r.photo, None);
}

#[test]
fn not_a_video_any_more() {
    let fx = Fixture::new();
    let r = fx.run(&Rng(3).bytes(4000), "mp4");
    assert_eq!(
        r.verdict,
        Verdict::ProbablyDamaged("This doesn't look like a video any more".into())
    );
    // A MOV may start with other boxes than ftyp.
    let mut mov = mp4_box(b"wide", &[]);
    mov.extend(mp4_box(b"mdat", &[0; 64]));
    mov.extend(mp4_box(b"moov", &mvhd(0)));
    assert_eq!(fx.run(&mov, "mov").verdict, Verdict::OpensFine);
}

#[test]
fn heic_structure_checks() {
    let fx = Fixture::new();
    assert_eq!(
        fx.run(&heic(b"heic", true), "heic").verdict,
        Verdict::OpensFine
    );
    assert_eq!(
        fx.run(&heic(b"avif", true), "avif").verdict,
        Verdict::OpensFine
    );
    assert_eq!(
        fx.run(&heic(b"heic", false), "heic").verdict,
        part_missing()
    );
    assert_eq!(
        fx.run(&mp4(true), "heic").verdict,
        Verdict::ProbablyDamaged("This doesn't look like a photo any more".into())
    );
}

#[test]
fn other_videos_check_their_start() {
    let fx = Fixture::new();
    let mut avi = b"RIFF".to_vec();
    avi.extend_from_slice(&1000u32.to_le_bytes());
    avi.extend_from_slice(b"AVI LIST");
    avi.resize(1008, 0);
    assert_eq!(fx.run(&avi, "avi").verdict, Verdict::NotChecked);
    assert_eq!(fx.run(&avi[..500], "avi").verdict, end_missing("video"));
    let mut ts = vec![0u8; 192 * 5];
    for i in 0..5 {
        ts[4 + i * 192] = 0x47;
    }
    assert_eq!(fx.run(&ts, "mts").verdict, Verdict::NotChecked);
    let junk = Rng(5).bytes(1000);
    for ext in ["avi", "mts", "mkv", "mxf"] {
        assert!(matches!(
            fx.run(&junk, ext).verdict,
            Verdict::ProbablyDamaged(_)
        ));
    }
}

#[test]
fn pdf_checks() {
    let fx = Fixture::new();
    let good = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\ntrailer\n<<>>\n%%EOF\n".to_vec();
    assert_eq!(fx.run(&good, "pdf").verdict, Verdict::OpensFine);
    assert_eq!(fx.run(&good[..20], "pdf").verdict, end_missing("document"));
    assert_eq!(
        fx.run(b"hello", "pdf").verdict,
        Verdict::ProbablyDamaged("This doesn't look like a document any more".into())
    );
}

#[test]
fn zip_checks() {
    let fx = Fixture::new();
    let z = zip_bytes();
    assert_eq!(fx.run(&z, "docx").verdict, Verdict::OpensFine);
    assert_eq!(fx.run(&z, "zip").verdict, Verdict::OpensFine);
    assert_eq!(fx.run(&z[..100], "xlsx").verdict, end_missing("document"));
    assert_eq!(fx.run(&z[..100], "zip").verdict, end_missing("archive"));
    assert!(matches!(
        fx.run(b"not a zip", "pptx").verdict,
        Verdict::ProbablyDamaged(_)
    ));
}

#[test]
fn unknown_kinds_are_not_checked() {
    let fx = Fixture::new();
    assert_eq!(fx.run(b"whatever", "xyz").verdict, Verdict::NotChecked);
    assert_eq!(fx.run(b"", "mp3").verdict, Verdict::NotChecked);
}

// ---------------------------------------------------------------------------------------------
// Garbage never panics

const ALL_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "heic", "heif", "avif", "psd",
    "jxl", "cr2", "cr3", "crw", "nef", "nrw", "arw", "srf", "sr2", "dng", "raf", "orf", "rw2",
    "pef", "srw", "x3f", "erf", "3fr", "iiq", "mos", "kdc", "dcr", "mrw", "rwl", "mov", "mp4",
    "m4v", "avi", "mts", "m2ts", "3gp", "mkv", "mxf", "insv", "pdf", "zip", "docx", "xlsx", "pptx",
    "txt", "",
];

/// Valid samples of each structure, to be cut and corrupted.
fn samples() -> Vec<Vec<u8>> {
    let preview = encode_jpeg(&picture(200, 150), 70);
    let mut png = Vec::new();
    picture(40, 30)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    vec![
        jpeg_with_exif(64, 48, &standard_exif(6)),
        fake_raw(&preview, 2000),
        png,
        mp4(true),
        heic(b"heic", true),
        zip_bytes(),
        b"%PDF-1.4\n%%EOF".to_vec(),
    ]
}

#[test]
fn garbage_and_damaged_bytes_never_panic() {
    let fx = Fixture::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut inputs: Vec<Vec<u8>> = vec![Vec::new(), vec![0xFF], vec![0xFF, 0xD8, 0xFF]];
    for len in [1usize, 7, 16, 100, 1000, 5000] {
        inputs.push(rng.bytes(len));
    }
    for s in samples() {
        // Every cut point near the start, then coarser ones.
        for cut in (0..s.len().min(64)).chain((64..s.len()).step_by(97)) {
            inputs.push(s[..cut].to_vec());
        }
        // Random byte changes.
        for _ in 0..40 {
            let mut m = s.clone();
            for _ in 0..1 + rng.next() % 8 {
                let i = (rng.next() as usize) % m.len();
                m[i] = rng.next() as u8;
            }
            inputs.push(m);
        }
        // Random 32-bit values, which make huge sizes and offsets.
        for _ in 0..20 {
            let mut m = s.clone();
            let i = (rng.next() as usize) % m.len().saturating_sub(4).max(1);
            if let Some(w) = m.get_mut(i..i + 4) {
                w.copy_from_slice(&(rng.next() as u32).to_le_bytes());
            }
            inputs.push(m);
        }
    }
    for data in &inputs {
        for ext in ALL_EXTS {
            let _ = fx.run(data, ext);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Slow, system-dependent and timing checks

/// Needs macOS and Quick Look; run with `cargo test -- --ignored`.
#[test]
#[ignore = "depends on the system thumbnailer"]
#[cfg(target_os = "macos")]
fn quick_look_makes_a_thumbnail() {
    let fx = Fixture::new();
    let mut png = Vec::new();
    picture(800, 600)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let path = fx.dir.path().join("pic.png");
    std::fs::write(&path, &png).unwrap();
    let img = quicklook::thumbnail(&path, THUMB_SIZE).unwrap();
    assert!(img.width().max(img.height()) <= THUMB_SIZE);
    // A HEIC-named file goes the Quick Look route end to end.
    let r = fx.run_with_file(&heic(b"heic", true), "heic");
    assert_eq!(r.verdict, Verdict::OpensFine);
}

/// Times 25 MB RAWs: one shaped like a CR2 (full-size preview plus an uncompressed RGB
/// image), one with a 1620 px preview (like CR3, ARW and NEF), and the worst case, a full-size
/// preview alone. Run with
/// `cargo test --release -p oopsie-recovery -- --ignored timing --nocapture`.
#[test]
#[ignore = "timing only"]
fn timing_25mb_raw() {
    let fx = Fixture::new();
    let big = encode_jpeg(&photo_like(6000, 4000), 90);
    let small = encode_jpeg(&photo_like(1620, 1080), 85);
    let cases = [
        (
            "CR2-like, full-size preview and RGB image",
            fake_cr2(&big, 362, 234, 25_000_000 - big.len()),
        ),
        (
            "1620 px preview",
            fake_raw(&small, 25_000_000 - small.len()),
        ),
        (
            "full-size preview only (worst case)",
            fake_raw(&big, 25_000_000 - big.len()),
        ),
    ];
    for (name, data) in cases {
        let mut best = u128::MAX;
        for _ in 0..5 {
            let t = Instant::now();
            let r = fx.run(&data, "cr2");
            best = best.min(t.elapsed().as_micros());
            assert_eq!(r.verdict, Verdict::OpensFine);
        }
        println!(
            "{name}: {} MB: {:.1} ms",
            data.len() / 1_000_000,
            best as f64 / 1000.0
        );
    }
    let t = Instant::now();
    let _ = fx.run(&big, "jpg");
    println!(
        "24 MP JPEG ({} KB): {:.1} ms",
        big.len() / 1000,
        t.elapsed().as_micros() as f64 / 1000.0
    );
}
