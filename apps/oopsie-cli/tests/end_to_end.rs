//! Runs the real binary: deep-search an image in a worker process and save what it finds.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use sha2::{Digest, Sha256};
use std::process::Command;

fn noise_png(w: u32, h: u32, seed: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    let mut x = seed.wrapping_mul(2_654_435_761);
    for p in img.pixels_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *p = image::Rgb([x as u8, (x >> 8) as u8, (x >> 16) as u8]);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

#[test]
fn recovers_files_from_an_image_byte_exact() {
    let dir = tempfile::tempdir().unwrap();
    let mut disk = vec![0u8; 8 * 1024 * 1024];
    let mut want = Vec::new();
    for (i, off) in [65_536usize, 1_048_576, 3_145_728].into_iter().enumerate() {
        let png = noise_png(120 + i as u32 * 10, 90, i as u32 + 1);
        disk[off..off + png.len()].copy_from_slice(&png);
        want.push(sha(&png));
    }
    let img = dir.path().join("card.img");
    std::fs::write(&img, &disk).unwrap();
    let out = dir.path().join("Recovered");
    let status = Command::new(env!("CARGO_BIN_EXE_oopsie-cli"))
        .args([
            "recover",
            img.to_str().unwrap(),
            "--to",
            out.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let mut got = Vec::new();
    for entry in walk(&out) {
        if entry.extension().is_some_and(|e| e == "png") {
            got.push(sha(&std::fs::read(&entry).unwrap()));
        }
    }
    for w in &want {
        assert!(got.contains(w), "a PNG didn't come back byte-exact");
    }
    let receipt = std::fs::read_to_string(out.join("Oopsie receipt.txt")).unwrap();
    assert!(receipt.contains("Saved 3 files"), "{receipt}");
}

#[test]
fn refuses_to_save_onto_an_unwritable_place() {
    let dir = tempfile::tempdir().unwrap();
    let img = dir.path().join("blank.img");
    std::fs::write(&img, vec![0u8; 1 << 20]).unwrap();
    let file_in_the_way = dir.path().join("not-a-folder");
    std::fs::write(&file_in_the_way, b"x").unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_oopsie-cli"))
        .args(["recover", img.to_str().unwrap(), "--names-only", "--to"])
        .arg(file_in_the_way.join("sub"))
        .status()
        .unwrap();
    assert!(!status.success());
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// A picture partway through a block, as the preview inside a raw photo whose start was lost:
/// the deep search can't see it, but the byte-by-byte scan brings it back.
#[test]
fn finds_a_picture_partway_through_a_block() {
    let dir = tempfile::tempdir().unwrap();
    let mut disk = vec![0u8; 8 * 1024 * 1024];
    let mut img = image::RgbImage::new(800, 600);
    let mut x = 7u32;
    for p in img.pixels_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *p = image::Rgb([x as u8, (x >> 8) as u8, (x >> 16) as u8]);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 90)
        .encode_image(&img)
        .unwrap();
    let off = 2_097_152 + 1_234;
    // What's left of the raw file around it: not zeros, not a known file.
    for (i, b) in disk[2_097_152..off].iter_mut().enumerate() {
        *b = (i % 199) as u8 | 1;
    }
    disk[off..off + jpeg.len()].copy_from_slice(&jpeg);
    let card = dir.path().join("card.img");
    std::fs::write(&card, &disk).unwrap();
    let out = dir.path().join("Recovered");
    let status = Command::new(env!("CARGO_BIN_EXE_oopsie-cli"))
        .args([
            "recover",
            card.to_str().unwrap(),
            "--to",
            out.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let want = sha(&jpeg);
    let got: Vec<_> = walk(&out)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .map(|p| sha(&std::fs::read(p).unwrap()))
        .collect();
    assert!(
        got.contains(&want),
        "the hidden picture didn't come back byte-exact"
    );
}

/// A photo saved in two pieces with other data between them comes back whole.
#[test]
fn puts_a_photo_saved_in_two_pieces_back_together() {
    let dir = tempfile::tempdir().unwrap();
    let mut disk = vec![0u8; 8 * 1024 * 1024];
    let mut img = image::RgbImage::new(640, 480);
    let mut x = 5u32;
    for p in img.pixels_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *p = image::Rgb([x as u8, (x >> 8) as u8, (x >> 16) as u8]);
    }
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .encode_image(&img)
        .unwrap();
    let step = 32 * 1024;
    let start = 1_048_576;
    let cut = (jpeg.len() / 2) / step * step;
    disk[start..start + cut].copy_from_slice(&jpeg[..cut]);
    // Two clusters of other data between the pieces.
    let gap = start + cut;
    for b in disk[gap..gap + 2 * step].iter_mut() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *b = x as u8;
    }
    let resume = gap + 2 * step;
    disk[resume..resume + jpeg.len() - cut].copy_from_slice(&jpeg[cut..]);
    let card = dir.path().join("card.img");
    std::fs::write(&card, &disk).unwrap();
    let out = dir.path().join("Recovered");
    let status = Command::new(env!("CARGO_BIN_EXE_oopsie-cli"))
        .args([
            "recover",
            card.to_str().unwrap(),
            "--to",
            out.to_str().unwrap(),
        ])
        .status()
        .unwrap();
    assert!(status.success());
    let want = sha(&jpeg);
    let got: Vec<_> = walk(&out)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "jpg"))
        .map(|p| sha(&std::fs::read(p).unwrap()))
        .collect();
    assert!(
        got.contains(&want),
        "the two pieces didn't come back as one photo"
    );
}
