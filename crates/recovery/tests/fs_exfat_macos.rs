//! exFAT round trip with a real exFAT driver: on macOS, format a raw image with
//! `newfs_exfat`, mount it with `hdiutil`, copy files in, delete some, unmount, then check
//! that `scan_names` finds them all, deleted ones included, byte for byte.
//!
//! Skipped (with a message) on other systems, or when the tools are missing or the image
//! can't be attached, for example in a sandbox.
#![allow(clippy::unwrap_used, clippy::panic)]
#![cfg(target_os = "macos")]

use oopsie_recovery::fs::{looks_like_folder, scan_names, scan_names_at};
use oopsie_recovery::model::{Found, Origin};
use oopsie_recovery::source::{BlockSource, ImageSource};
use std::path::{Path, PathBuf};
use std::process::Command;

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| {
            (i as u32)
                .wrapping_mul(97)
                .wrapping_add(u32::from(seed) * 11 + 3) as u8
        })
        .collect()
}

/// Detaches an attached image when dropped, so a failing test never leaves it attached.
struct Attached(String);

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = Command::new("hdiutil")
            .args(["detach", "-force", &self.0])
            .output();
    }
}

/// Attaches `image` as a raw disk. Returns the device and, when mounted, the guard keeps it
/// until dropped.
fn attach(image: &Path, mount: Option<&Path>) -> Option<Attached> {
    let mut cmd = Command::new("hdiutil");
    cmd.args(["attach", "-imagekey", "diskimage-class=CRawDiskImage"]);
    match mount {
        Some(m) => cmd.arg("-nobrowse").arg("-mountpoint").arg(m),
        None => cmd.arg("-nomount"),
    };
    let out = cmd.arg(image).output().ok()?;
    if !out.status.success() {
        eprintln!(
            "hdiutil attach failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let dev = text
        .split_whitespace()
        .find(|w| w.starts_with("/dev/disk"))?;
    Some(Attached(dev.to_string()))
}

fn find<'a>(found: &'a [Found], folder: Option<&str>, name: &str) -> &'a Found {
    found
        .iter()
        .find(|f| f.name == name && f.folder.as_deref() == folder)
        .unwrap_or_else(|| {
            let all: Vec<_> = found
                .iter()
                .map(|f| (&f.folder, &f.name, f.deleted))
                .collect();
            panic!("{folder:?}/{name} not found in {all:?}")
        })
}

fn read(src: &dyn BlockSource, f: &Found) -> Vec<u8> {
    let mut out = Vec::new();
    for r in &f.runs {
        let mut buf = vec![0u8; r.len as usize];
        assert_eq!(src.read_at(r.offset, &mut buf).unwrap(), buf.len());
        out.extend_from_slice(&buf);
    }
    out
}

#[test]
fn exfat_made_by_macos_gives_back_deleted_files() {
    if !Path::new("/sbin/newfs_exfat").exists() || !Path::new("/usr/bin/hdiutil").exists() {
        eprintln!("skipped: newfs_exfat or hdiutil missing");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let image: PathBuf = dir.path().join("card.img");
    std::fs::File::create(&image)
        .unwrap()
        .set_len(64 * 1024 * 1024)
        .unwrap();

    {
        let Some(disk) = attach(&image, None) else {
            eprintln!("skipped: could not attach the image");
            return;
        };
        let status = Command::new("/sbin/newfs_exfat")
            .args(["-v", "TEST", &disk.0])
            .output()
            .unwrap();
        assert!(status.status.success(), "newfs_exfat failed");
    }

    let keep = [
        ("DCIM/100CANON", "IMG_0001.JPG", content(1, 300_000)),
        (
            "DCIM/100CANON",
            "A long name for a photo.jpg",
            content(2, 10_000),
        ),
    ];
    let gone = [
        ("DCIM/100CANON", "IMG_0002.JPG", content(3, 200_000)),
        ("Notes", "deleted note.txt", content(4, 5_000)),
        ("Old", "inside a deleted folder.mov", content(5, 50_000)),
    ];
    let mount = dir.path().join("mnt");
    std::fs::create_dir(&mount).unwrap();
    {
        let Some(_mounted) = attach(&image, Some(&mount)) else {
            eprintln!("skipped: could not mount the image");
            return;
        };
        // Fill the first clusters, which a macOS exFAT format wipes, so the folders below
        // sit where a later quick format leaves them alone.
        std::fs::write(mount.join("filler.bin"), content(9, 4 * 1024 * 1024)).unwrap();
        for (folder, name, data) in keep.iter().chain(gone.iter()) {
            let d = mount.join(folder);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(name), data).unwrap();
        }
        for (folder, name, _) in &gone {
            std::fs::remove_file(mount.join(folder).join(name)).unwrap();
        }
        std::fs::remove_dir(mount.join("Old")).unwrap();
        let _ = Command::new("sync").status();
    }

    let src = ImageSource::open(&image).unwrap();
    let mut found = Vec::new();
    let report = scan_names(&src, &|| false, &mut |f| found.push(f)).unwrap();
    assert_eq!(report.volumes.len(), 1);
    assert_eq!(report.volumes[0].format, "exFAT");
    assert_eq!(report.volumes[0].label.as_deref(), Some("TEST"));
    for (folder, name, data) in &keep {
        let f = find(&found, Some(folder), name);
        assert!(!f.deleted, "{name}");
        assert_eq!(f.origin, Origin::FileSystem);
        assert_eq!(&read(&src, f), data, "{name}");
    }
    for (folder, name, data) in &gone {
        let f = find(&found, Some(folder), name);
        assert!(f.deleted, "{name}");
        assert_eq!(&read(&src, f), data, "{name}");
    }
    drop(src);

    // Quick-format, then check that folder marks from a full read (as the deep search makes
    // them) find the same orphaned files as the full folder search.
    {
        let Some(disk) = attach(&image, None) else {
            eprintln!("skipped: could not attach the image again");
            return;
        };
        let status = Command::new("/sbin/newfs_exfat")
            .args(["-v", "TEST", &disk.0])
            .output()
            .unwrap();
        assert!(status.status.success(), "second newfs_exfat failed");
    }
    let bytes = std::fs::read(&image).unwrap();
    let src = ImageSource::open(&image).unwrap();
    let mut full = Vec::new();
    scan_names(&src, &|| false, &mut |f| full.push(f)).unwrap();
    assert!(full.iter().any(|f| f.origin == Origin::Orphan));
    let marks: std::collections::BTreeSet<u64> = bytes
        .chunks(512)
        .enumerate()
        .filter(|(_, s)| looks_like_folder(s))
        .map(|(i, _)| i as u64 * 512)
        .collect();
    let mut hinted = Vec::new();
    scan_names_at(&src, &marks, &|| false, &mut |f| hinted.push(f)).unwrap();
    let key = |f: &Found| (f.folder.clone(), f.name.clone(), f.first_offset());
    let mut a: Vec<_> = full.iter().map(key).collect();
    let mut b: Vec<_> = hinted.iter().map(key).collect();
    a.sort();
    b.sort();
    assert_eq!(a, b);
}
