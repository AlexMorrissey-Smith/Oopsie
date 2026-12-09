//! Carves a synthetic disk image and checks every file comes back byte for byte.
#![allow(clippy::unwrap_used, clippy::panic)]

use oopsie_engine_sys::{
    CarveEnd, CarveOptions, CarveSink, CarveSource, CarvedFile, Control, carve,
};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor};
use std::sync::Mutex;

/// Whether this platform carves without writing copies (see the shim).
const NO_COPIES: bool = cfg!(any(target_os = "macos", target_os = "linux"));

// PhotoRec has global state: one carve per process at a time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

struct Mem(Vec<u8>);

impl CarveSource for Mem {
    fn size(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let Some(src) = self.0.get(start..) else {
            return Ok(0);
        };
        let n = src.len().min(buf.len());
        buf[..n].copy_from_slice(&src[..n]);
        Ok(n)
    }
}

#[derive(Default)]
struct Collect {
    files: Vec<CarvedFile>,
    /// The copy each file left on disk, if any.
    staged_bytes: Vec<Option<Vec<u8>>>,
    progress_calls: u32,
}

impl CarveSink for Collect {
    fn file(&mut self, file: CarvedFile) {
        self.staged_bytes.push(std::fs::read(&file.staged).ok());
        self.files.push(file);
    }
    fn progress(&mut self, _pass: u32, _offset: u64, _total: u64, _files: u32) -> Control {
        self.progress_calls += 1;
        Control::Continue
    }
}

fn noise_image(w: u32, h: u32, seed: u32) -> image::RgbImage {
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    image::RgbImage::from_fn(w, h, |i, j| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        image::Rgb([(i * 7 + seed) as u8, (j * 3) as u8, (x & 0xff) as u8])
    })
}

fn encode(img: &image::RgbImage, fmt: image::ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, fmt).unwrap();
    out.into_inner()
}

fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

#[test]
fn carves_jpegs_and_pngs_byte_exact() {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut originals = Vec::new();
    for i in 0..4u32 {
        originals.push(encode(
            &noise_image(320 + i * 16, 240, i),
            image::ImageFormat::Jpeg,
        ));
    }
    for i in 0..2u32 {
        originals.push(encode(
            &noise_image(200, 150 + i * 10, 40 + i),
            image::ImageFormat::Png,
        ));
    }

    // Lay the files out 4 KiB aligned, as a camera card would, with gaps of zeros between.
    let mut disk = vec![0u8; 8 * 1024 * 1024];
    let mut offset = 64 * 1024;
    let mut placed = Vec::new();
    for f in &originals {
        disk[offset..offset + f.len()].copy_from_slice(f);
        placed.push(offset as u64);
        offset += f.len().div_ceil(4096) * 4096 + 8192;
    }

    let stage = tempfile::tempdir().unwrap();
    let mut sink = Collect::default();
    let end = carve(
        &Mem(disk.clone()),
        &mut sink,
        &stage.path().join("recup"),
        &CarveOptions::default(),
    )
    .unwrap();
    assert_eq!(end, CarveEnd::Finished);
    assert!(sink.progress_calls > 0);
    if NO_COPIES {
        // The staging folders exist, but hold no files.
        let mut files = 0;
        for e in std::fs::read_dir(stage.path()).unwrap().flatten() {
            if e.path().is_dir() {
                files += std::fs::read_dir(e.path()).unwrap().count();
            } else {
                files += 1;
            }
        }
        assert_eq!(files, 0, "the carve wrote files");
    }

    for (i, original) in originals.iter().enumerate() {
        let found = sink
            .files
            .iter()
            .position(|f| f.runs.first().map(|r| r.offset) == Some(placed[i]))
            .unwrap_or_else(|| panic!("file {i} at {} not found; got {:?}", placed[i], sink.files));
        let file = &sink.files[found];
        // On macOS and Linux nothing is written: found files are read back from the source.
        match (&sink.staged_bytes[found], NO_COPIES) {
            (Some(_), true) => panic!("file {i} was copied to disk"),
            (Some(copy), false) => assert_eq!(sha(copy), sha(original), "staged copy of file {i}"),
            (None, false) => panic!("file {i} has no staged copy"),
            (None, true) => {}
        }
        assert_eq!(file.size, original.len() as u64, "size of file {i}");
        // Reading the runs back from the source gives the same bytes.
        let mut from_runs = Vec::new();
        for r in &file.runs {
            from_runs.extend_from_slice(&disk[r.offset as usize..(r.offset + r.len) as usize]);
        }
        from_runs.truncate(file.size as usize);
        assert_eq!(sha(&from_runs), sha(original), "runs of file {i}");
    }
}

#[test]
fn stops_when_asked() {
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    struct StopNow;
    impl CarveSink for StopNow {
        fn file(&mut self, _file: CarvedFile) {}
        fn progress(&mut self, _: u32, _: u64, _: u64, _: u32) -> Control {
            Control::Stop
        }
    }
    let stage = tempfile::tempdir().unwrap();
    let end = carve(
        &Mem(vec![0; 4 * 1024 * 1024]),
        &mut StopNow,
        &stage.path().join("r"),
        &CarveOptions::default(),
    )
    .unwrap();
    assert_eq!(end, CarveEnd::Stopped);
}

#[test]
fn knows_camera_raw_types() {
    let types = oopsie_engine_sys::file_types();
    for ext in ["jpg", "tif", "mov", "png", "raf", "orf", "rw2", "crw"] {
        assert!(types.iter().any(|t| t.ext == ext), "missing {ext}");
    }
    assert!(types.len() > 300);
}
