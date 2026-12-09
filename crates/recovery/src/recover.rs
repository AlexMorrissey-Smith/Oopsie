//! Copying found files somewhere safe, checking each copy, and writing a receipt.
//!
//! Bytes come from the source's runs, never from a staged copy, so what is saved is exactly
//! what is on the drive. Each file is hashed as it is read, written, then read back and hashed
//! again. The destination is refused when it is on the drive being recovered (`AGENTS.md §2.1`).

use crate::model::Found;
use crate::naming::{self, Layout};
use crate::source::BlockSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

const CHUNK: usize = 1 << 20;

/// Why a destination can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestProblem {
    /// It is on the drive being recovered.
    OnSource,
    /// Not enough free space: needed, available.
    NoRoom(u64, u64),
    /// It can't be created or written.
    NotWritable(String),
}

impl std::fmt::Display for DestProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OnSource => {
                write!(
                    f,
                    "This folder is on the drive you're recovering from. Saving there could overwrite the files you want back."
                )
            }
            Self::NoRoom(need, have) => write!(
                f,
                "There isn't enough space here. The files need {}, and there's {} free.",
                human_size(*need),
                human_size(*have)
            ),
            Self::NotWritable(why) => write!(f, "Oopsie can't save to this folder: {why}"),
        }
    }
}

/// Checks a destination before saving: not on the source, writable, and with room.
///
/// `source_mounts` are the places the source drive is mounted, and `source_whole_disk` the
/// source's device path (`/dev/disk4`) when it is a drive.
pub fn check_destination(
    dest: &Path,
    source_mounts: &[PathBuf],
    source_whole_disk: Option<&str>,
    bytes_needed: u64,
) -> Result<(), DestProblem> {
    fs::create_dir_all(dest).map_err(|e| DestProblem::NotWritable(e.to_string()))?;
    let real = fs::canonicalize(dest).map_err(|e| DestProblem::NotWritable(e.to_string()))?;
    for m in source_mounts {
        if let Ok(m) = fs::canonicalize(m)
            && real.starts_with(&m)
        {
            return Err(DestProblem::OnSource);
        }
    }
    if let Some(disk) = source_whole_disk
        && whole_disk_of(&real).as_deref() == Some(disk)
    {
        return Err(DestProblem::OnSource);
    }
    let probe = real.join(".oopsie-write-check");
    File::create(&probe)
        .and_then(|mut f| f.write_all(b"ok"))
        .map_err(|e| DestProblem::NotWritable(e.to_string()))?;
    let _ = fs::remove_file(&probe);
    if let Ok(free) = oopsie_platform::free_space(&real) {
        let margin = 64 * 1024 * 1024;
        if free < bytes_needed.saturating_add(margin) {
            return Err(DestProblem::NoRoom(bytes_needed, free));
        }
    }
    Ok(())
}

/// The whole drive a path lives on, as a device path, where the platform can tell.
pub fn whole_disk_of(path: &Path) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/sbin/diskutil")
            .arg("info")
            .arg("-plist")
            .arg(path)
            .output()
            .ok()?;
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct Info {
            parent_whole_disk: Option<String>,
            #[serde(default, rename = "APFSPhysicalStores")]
            stores: Vec<Store>,
        }
        #[derive(Deserialize)]
        struct Store {
            #[serde(rename = "APFSPhysicalStore")]
            store: String,
        }
        let info: Info = plist::from_bytes(&out.stdout).ok()?;
        // APFS volumes sit on a virtual disk; the physical store names the real one.
        if let Some(store) = info.stores.first() {
            let whole: String = store
                .store
                .char_indices()
                .take_while(|(i, c)| *i < 4 || c.is_ascii_digit())
                .map(|(_, c)| c)
                .collect();
            return Some(format!("/dev/{whole}"));
        }
        info.parent_whole_disk.map(|d| format!("/dev/{d}"))
    }
    #[cfg(target_os = "linux")]
    {
        let out = std::process::Command::new("findmnt")
            .args(["-no", "SOURCE", "--target"])
            .arg(path)
            .output()
            .ok()?;
        let dev = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let out = std::process::Command::new("lsblk")
            .args(["-no", "PKNAME", &dev])
            .output()
            .ok()?;
        let parent = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if parent.is_empty() {
            Some(dev)
        } else {
            Some(format!("/dev/{parent}"))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        None
    }
}

/// Options for saving.
#[derive(Debug, Clone)]
pub struct RecoverOptions {
    /// The folder to save into.
    pub dest: PathBuf,
    /// How to arrange files in it.
    pub layout: Layout,
}

/// One saved file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    /// The found file's id.
    pub id: u64,
    /// Where it was saved.
    pub path: PathBuf,
    /// Size in bytes.
    pub size: u64,
    /// SHA-256 of the saved bytes, in hex.
    pub sha256: String,
    /// Some of it came from places on the drive that couldn't be read, so it has gaps.
    pub has_gaps: bool,
}

/// One file that couldn't be saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failed {
    /// The found file's id.
    pub id: u64,
    /// Its name.
    pub name: String,
    /// Why, in plain words.
    pub reason: String,
}

/// What happened, written next to the files as `Oopsie receipt.txt`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// Where files were saved.
    pub dest: PathBuf,
    /// Saved files.
    pub saved: Vec<Saved>,
    /// Files that couldn't be saved.
    pub failed: Vec<Failed>,
    /// True if the person stopped it part way.
    pub stopped: bool,
}

impl Receipt {
    /// Total bytes saved.
    pub fn bytes(&self) -> u64 {
        self.saved.iter().map(|s| s.size).sum()
    }

    /// The receipt as plain text.
    pub fn to_text(&self, source_name: &str) -> String {
        let mut s = String::new();
        s.push_str("Oopsie recovery receipt\n\n");
        s.push_str(&format!("Recovered from: {source_name}\n"));
        s.push_str(&format!("Saved to: {}\n", self.dest.display()));
        s.push_str(&format!(
            "Saved {} {} ({}).\n",
            self.saved.len(),
            if self.saved.len() == 1 {
                "file"
            } else {
                "files"
            },
            human_size(self.bytes())
        ));
        if self.stopped {
            s.push_str("You stopped saving before the end.\n");
        }
        if !self.failed.is_empty() {
            s.push_str(&format!("\nCouldn't save {}:\n", self.failed.len()));
            for f in &self.failed {
                s.push_str(&format!("  {}: {}\n", f.name, f.reason));
            }
        }
        s.push_str("\nEach file was read back after saving and checked against what was read from the drive.\n\nFiles saved:\n");
        for f in &self.saved {
            let rel = f.path.strip_prefix(&self.dest).unwrap_or(&f.path);
            s.push_str(&format!(
                "  {}  {}{}\n",
                f.sha256,
                rel.display(),
                if f.has_gaps { "  (has gaps)" } else { "" }
            ));
        }
        s
    }
}

/// What the caller wants after each file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Go {
    /// Keep going.
    On,
    /// Stop now.
    Stop,
}

/// Saves `files` from `source` into `opts.dest`. Call [`check_destination`] first. Reports
/// `(files done, files total, bytes done)` after each file.
pub fn recover(
    source: &dyn BlockSource,
    files: &[&Found],
    opts: &RecoverOptions,
    progress: &mut dyn FnMut(usize, usize, u64) -> Go,
) -> io::Result<Receipt> {
    fs::create_dir_all(&opts.dest)?;
    let mut receipt = Receipt {
        dest: opts.dest.clone(),
        ..Default::default()
    };
    let mut used: HashSet<PathBuf> = HashSet::new();
    let mut bytes_done = 0u64;
    for (i, file) in files.iter().enumerate() {
        let dir = opts.dest.join(naming::folder(file, opts.layout));
        let name = naming::file_name(file);
        let name = naming::unique(&name, |n| {
            let p = dir.join(n);
            used.contains(&p) || p.exists()
        });
        let path = dir.join(&name);
        used.insert(path.clone());
        match save_one(source, file, &dir, &path) {
            Ok(saved) => {
                bytes_done = bytes_done.saturating_add(saved.size);
                receipt.saved.push(saved);
            }
            Err(e) => {
                let _ = fs::remove_file(&path);
                receipt.failed.push(Failed {
                    id: file.id,
                    name,
                    reason: plain_reason(&e),
                });
            }
        }
        if progress(i + 1, files.len(), bytes_done) == Go::Stop {
            receipt.stopped = i + 1 < files.len();
            break;
        }
    }
    Ok(receipt)
}

fn plain_reason(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull => "The destination ran out of space.".into(),
        io::ErrorKind::PermissionDenied => "Oopsie wasn't allowed to write there.".into(),
        io::ErrorKind::InvalidData => {
            "The saved copy didn't match what was read from the drive.".into()
        }
        io::ErrorKind::NotFound | io::ErrorKind::BrokenPipe => "The drive was disconnected.".into(),
        _ => format!("Something went wrong while copying ({e})."),
    }
}

/// Copies one found file to `path`, for a quick look rather than for keeping: no checks, no
/// receipt. Unreadable stretches become zeros. `done` counts bytes copied; setting `stop` ends
/// the copy early with an `Interrupted` error and removes the partial file.
pub fn copy_for_look(
    source: &dyn BlockSource,
    file: &Found,
    path: &Path,
    done: &std::sync::atomic::AtomicU64,
    stop: &std::sync::atomic::AtomicBool,
) -> io::Result<()> {
    use std::sync::atomic::Ordering;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let result = (|| {
        let mut out = BufWriter::new(File::create(path)?);
        let mut left = file.size;
        let mut buf = vec![0u8; CHUNK];
        for run in &file.runs {
            let mut off = run.offset;
            let mut run_left = run.len.min(left);
            while run_left > 0 {
                if stop.load(Ordering::SeqCst) {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                let want = run_left.min(CHUNK as u64) as usize;
                let Some(chunk) = buf.get_mut(..want) else {
                    break;
                };
                let got = source.read_at(off, chunk).unwrap_or_else(|_| {
                    chunk.fill(0);
                    want
                });
                if got == 0 {
                    return out.flush();
                }
                out.write_all(chunk.get(..got).unwrap_or_default())?;
                done.fetch_add(got as u64, Ordering::Relaxed);
                off = off.saturating_add(got as u64);
                run_left = run_left.saturating_sub(got as u64);
                left = left.saturating_sub(got as u64);
            }
        }
        out.flush()
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn save_one(source: &dyn BlockSource, file: &Found, dir: &Path, path: &Path) -> io::Result<Saved> {
    fs::create_dir_all(dir)?;
    let tmp = path.with_extension(format!(
        "{}.oopsie-part",
        path.extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let mut out = BufWriter::new(File::create(&tmp)?);
    let mut hasher = Sha256::new();
    let mut left = file.size;
    let mut written = 0u64;
    let mut has_gaps = false;
    let mut buf = vec![0u8; CHUNK];
    for run in &file.runs {
        if left == 0 {
            break;
        }
        let mut off = run.offset;
        let mut run_left = run.len.min(left);
        while run_left > 0 {
            let want = run_left.min(CHUNK as u64) as usize;
            let Some(chunk) = buf.get_mut(..want) else {
                break;
            };
            let got = match source.read_at(off, chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
                Err(_) => {
                    // Keep the file's shape: zeros where the drive couldn't be read.
                    chunk.fill(0);
                    has_gaps = true;
                    want
                }
            };
            if got == 0 {
                // The source ended early: the file is cut short.
                run_left = 0;
                left = 0;
                break;
            }
            let Some(data) = chunk.get(..got) else { break };
            hasher.update(data);
            out.write_all(data)?;
            written = written.saturating_add(got as u64);
            off = off.saturating_add(got as u64);
            run_left = run_left.saturating_sub(got as u64);
            left = left.saturating_sub(got as u64);
        }
    }
    out.flush()?;
    let file_handle = out.into_inner().map_err(|e| e.into_error())?;
    file_handle.sync_all()?;
    drop(file_handle);
    let expect = hex(&hasher.finalize());
    // Read it back and check.
    let mut back = File::open(&tmp)?;
    let mut check = Sha256::new();
    loop {
        let n = back.read(&mut buf)?;
        if n == 0 {
            break;
        }
        check.update(buf.get(..n).unwrap_or(&[]));
    }
    if hex(&check.finalize()) != expect {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "verify failed"));
    }
    fs::rename(&tmp, path)?;
    Ok(Saved {
        id: file.id,
        path: path.to_path_buf(),
        size: written,
        sha256: expect,
        has_gaps,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes in the units people use: "4.2 GB", "820 MB".
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    let unit = UNITS.get(u).copied().unwrap_or("bytes");
    if u == 0 {
        format!("{bytes} {unit}")
    } else if v < 10.0 {
        format!("{v:.1} {unit}")
    } else {
        format!("{v:.0} {unit}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Origin, Run, Verdict};
    use crate::source::MemSource;

    #[test]
    fn copy_for_look_joins_runs_and_can_stop() {
        use std::sync::atomic::{AtomicBool, AtomicU64};
        let disk: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        let f = found(
            1,
            "a.jpg",
            vec![
                Run {
                    offset: 2_000_000,
                    len: 900_000,
                },
                Run {
                    offset: 10,
                    len: 1_500_000,
                },
            ],
            2_400_000,
        );
        let dir = tempfile::tempdir().unwrap_or_else(|_| std::process::abort());
        let path = dir.path().join("look").join("a.jpg");
        let done = AtomicU64::new(0);
        let src = MemSource(disk.clone());
        assert!(copy_for_look(&src, &f, &path, &done, &AtomicBool::new(false)).is_ok());
        let want: Vec<u8> = disk[2_000_000..2_900_000]
            .iter()
            .chain(&disk[10..1_500_010])
            .copied()
            .collect();
        assert_eq!(fs::read(&path).unwrap_or_default(), want);
        assert_eq!(done.into_inner(), 2_400_000);

        let stopped = copy_for_look(&src, &f, &path, &AtomicU64::new(0), &AtomicBool::new(true));
        assert!(stopped.is_err());
        assert!(!path.exists());
    }

    fn found(id: u64, name: &str, runs: Vec<Run>, size: u64) -> Found {
        Found {
            id,
            name: name.into(),
            name_is_original: true,
            folder: Some("DCIM/100CANON".into()),
            ext: "jpg".into(),
            kind: Kind::Photo,
            size,
            runs,
            origin: Origin::FileSystem,
            deleted: true,
            modified: None,
            photo: None,
            verdict: Verdict::NotChecked,
            thumb: None,
        }
    }

    #[test]
    fn saves_runs_byte_exact_and_writes_receipt() {
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 256) as u8).collect();
        let src = MemSource(data.clone());
        // A fragmented file: two runs, the second shorter than its run (size cuts it).
        let a = found(
            1,
            "IMG_0001.JPG",
            vec![
                Run {
                    offset: 100,
                    len: 1_500_000,
                },
                Run {
                    offset: 2_000_000,
                    len: 900_000,
                },
            ],
            2_000_000,
        );
        let b = found(2, "IMG_0001.JPG", vec![Run { offset: 0, len: 10 }], 10);
        let dir = tempfile::tempdir().unwrap();
        let opts = RecoverOptions {
            dest: dir.path().to_path_buf(),
            layout: Layout::KeepFolders,
        };
        let receipt = recover(&src, &[&a, &b], &opts, &mut |_, _, _| Go::On).unwrap();
        assert_eq!(receipt.saved.len(), 2);
        let got = fs::read(&receipt.saved[0].path).unwrap();
        let mut want = data[100..1_500_100].to_vec();
        want.extend_from_slice(&data[2_000_000..2_500_000]);
        assert_eq!(got, want);
        assert!(
            receipt.saved[1]
                .path
                .ends_with("DCIM/100CANON/IMG_0001 (2).JPG")
        );
        let text = receipt.to_text("Card");
        assert!(text.contains("Saved 2 files"));
    }

    #[test]
    fn refuses_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let inside = dir.path().join("Recovered");
        let r = check_destination(&inside, &[dir.path().to_path_buf()], None, 0);
        assert_eq!(r, Err(DestProblem::OnSource));
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            check_destination(other.path(), &[dir.path().to_path_buf()], None, 0),
            Ok(())
        );
    }

    #[test]
    fn refuses_when_full() {
        let dir = tempfile::tempdir().unwrap();
        let r = check_destination(dir.path(), &[], None, u64::MAX / 2);
        assert!(matches!(r, Err(DestProblem::NoRoom(_, _))));
    }

    #[test]
    fn sizes_read_naturally() {
        assert_eq!(human_size(512), "512 bytes");
        assert_eq!(human_size(4_200_000_000), "4.2 GB");
        assert_eq!(human_size(820_000_000), "820 MB");
    }
}
