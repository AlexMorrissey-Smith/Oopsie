//! Named-file recovery from file system records: FAT12/16/32, exFAT and NTFS.
//!
//! Finds files the file system still knows about, deleted ones included, with their original
//! names, folders and dates. After a quick format, the orphan-folder search finds directory
//! clusters left in the data area, which brings back camera folders such as `DCIM/100CANON`.
//!
//! Every number read from the source is treated as hostile (`AGENTS.md §2.2`): offsets use
//! checked maths, allocations are capped, and every loop and walk has a bound. Read errors in
//! the middle of a volume skip the damaged structure instead of failing the whole scan.
//!
//! Conventions for the [`Found`] values this module reports:
//!
//! - `folder` is `None` for files at the top level of a volume, and `Some(path)` otherwise.
//!   Folders whose names are lost are called `Found folder` (NTFS) or `Found folder N`
//!   (orphan search).
//! - `deleted` is true for files the file system marks as deleted, and for every file the
//!   orphan search finds, because the current file system no longer lists them.
//! - Deleted FAT and exFAT files are assumed to sit in contiguous clusters from their first
//!   cluster, because the cluster chain is cleared on delete. When those clusters run past the
//!   end of the volume, the runs are clipped and the verdict is `PartlyDamaged`.

mod cluster;
mod exfat;
mod fat;
mod ntfs;
mod orphan;
mod table;

use crate::model::{Found, Kind, Origin, Run, Verdict};
use crate::source::BlockSource;
use std::collections::{BTreeSet, HashSet};

/// What the named-file pass found out about the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FsReport {
    /// One entry per file system found (a card usually has one).
    pub volumes: Vec<VolumeInfo>,
    /// True when the pass ran to the end, false when it was cancelled.
    pub complete: bool,
}

/// One file system on the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    /// `FAT12`, `FAT16`, `FAT32`, `exFAT` or `NTFS`.
    pub format: String,
    /// Byte offset of the volume on the source.
    pub offset: u64,
    /// Volume size in bytes.
    pub size: u64,
    /// Cluster size in bytes.
    pub cluster_size: u32,
    /// Volume label, if any.
    pub label: Option<String>,
    /// Files reported from the file system's own records, live and deleted.
    pub files: u64,
    /// Files reported by the orphan-folder search (FAT and exFAT only).
    pub orphan_files: u64,
}

/// Reads every supported file system on `source` (whole-disk or inside an MBR/GPT partition
/// table) and reports each file found through `on_found`, deleted ones included. Stops early
/// when `cancelled` returns true. Never writes.
///
/// Returns an error only when the start of the source cannot be read at all. Damage further in
/// is skipped.
pub fn scan_names(
    source: &dyn BlockSource,
    cancelled: &dyn Fn() -> bool,
    on_found: &mut dyn FnMut(Found),
) -> std::io::Result<FsReport> {
    scan_volumes(source, None, cancelled, on_found)
}

/// Like [`scan_names`], but the search for orphaned folders visits only `folders`: byte
/// offsets where a folder may start, as [`looks_like_folder`] spotted while something else
/// (the deep search) read the whole source. This covers the whole drive without probing every
/// free cluster. Files [`scan_names`] already reported are reported again; callers drop them.
pub fn scan_names_at(
    source: &dyn BlockSource,
    folders: &BTreeSet<u64>,
    cancelled: &dyn Fn() -> bool,
    on_found: &mut dyn FnMut(Found),
) -> std::io::Result<FsReport> {
    scan_volumes(source, Some(folders), cancelled, on_found)
}

/// True when `sector` (512 bytes or more, read at a sector boundary) may start a FAT or exFAT
/// folder. Cheap enough to run on every sector the deep search reads; false matches are
/// weeded out later by reading the folder properly.
pub fn looks_like_folder(sector: &[u8]) -> bool {
    let b = |i: usize| byte(sector, i);
    if sector.len() < 96 {
        return false;
    }
    // FAT: `.` then `..`, both folders.
    let dot = sector.get(..11) == Some(b".          ".as_slice())
        && b(11) & 0x10 != 0
        && sector.get(32..43) == Some(b"..         ".as_slice());
    // FAT: a long name for `.` before it (some writers add one): the last long-name entry,
    // its attribute, type and cluster fields fixed.
    let long =
        (0x41..=0x54).contains(&b(0)) && b(11) == 0x0F && b(12) == 0 && b(26) == 0 && b(27) == 0;
    // exFAT: a file entry set (in use or deleted): file, stream extension, then a name.
    let exfat = b(0) & 0x7F == 0x05
        && (2..=18).contains(&b(1))
        && b(32) & 0x7F == 0x40
        && b(64) & 0x7F == 0x41;
    dot || long || exfat
}

fn scan_volumes(
    source: &dyn BlockSource,
    folders: Option<&BTreeSet<u64>>,
    cancelled: &dyn Fn() -> bool,
    on_found: &mut dyn FnMut(Found),
) -> std::io::Result<FsReport> {
    let volumes = table::find_volumes(source)?;
    let mut scan = Scan::new(source, cancelled, on_found);
    scan.folders = folders;
    let mut report = FsReport::default();
    for volume in volumes {
        if scan.stop() {
            break;
        }
        let info = match volume.kind {
            table::FsKind::Fat => fat::scan(&mut scan, volume.offset, volume.boot_at),
            table::FsKind::Exfat => exfat::scan(&mut scan, volume.offset),
            table::FsKind::Ntfs => ntfs::scan(&mut scan, volume.offset, volume.boot_at),
        };
        if let Some(info) = info {
            report.volumes.push(info);
        }
    }
    report.complete = !scan.stop();
    Ok(report)
}

/// A file ready to report, before it gets an id.
#[derive(Debug, Clone)]
pub(crate) struct FileRec {
    pub name: String,
    pub folder: Option<String>,
    pub size: u64,
    pub runs: Vec<Run>,
    pub origin: Origin,
    pub deleted: bool,
    pub modified: Option<String>,
    pub verdict: Verdict,
}

/// Deleted files held back so a live file at the same place wins. Past this many, deleted
/// files are reported straight away to keep memory bounded.
const MAX_DEFERRED: usize = 1 << 20;

/// The state of one `scan_names` call: the source, the callbacks, ids and what was reported.
pub(crate) struct Scan<'a> {
    source: &'a dyn BlockSource,
    cancelled: &'a dyn Fn() -> bool,
    on_found: &'a mut dyn FnMut(Found),
    next_id: u64,
    seen: HashSet<u64>,
    deferred: Vec<FileRec>,
    stopped: bool,
    emitted: u64,
    /// Where orphaned folders may start, when known (see [`scan_names_at`]).
    folders: Option<&'a BTreeSet<u64>>,
}

impl<'a> Scan<'a> {
    fn new(
        source: &'a dyn BlockSource,
        cancelled: &'a dyn Fn() -> bool,
        on_found: &'a mut dyn FnMut(Found),
    ) -> Self {
        Self {
            source,
            cancelled,
            on_found,
            next_id: 0,
            seen: HashSet::new(),
            deferred: Vec::new(),
            stopped: false,
            emitted: 0,
            folders: None,
        }
    }

    pub(crate) fn source(&self) -> &'a dyn BlockSource {
        self.source
    }

    /// Where orphaned folders may start, when known.
    pub(crate) fn folders(&self) -> Option<&'a BTreeSet<u64>> {
        self.folders
    }

    /// True once the caller has asked to stop. Latches, so the callback runs until it says yes.
    pub(crate) fn stop(&mut self) -> bool {
        if !self.stopped && (self.cancelled)() {
            self.stopped = true;
        }
        self.stopped
    }

    /// How many files were reported so far.
    pub(crate) fn emitted(&self) -> u64 {
        self.emitted
    }

    /// Reports a file the file system lists as live.
    pub(crate) fn emit_live(&mut self, rec: FileRec) {
        self.push(rec);
    }

    /// Holds a deleted file until [`Scan::flush_deferred`], so a live file at the same place
    /// is reported first and the stale copy is dropped.
    pub(crate) fn defer_deleted(&mut self, rec: FileRec) {
        if self.deferred.len() >= MAX_DEFERRED {
            self.emit_if_new(rec);
        } else {
            self.deferred.push(rec);
        }
    }

    /// Reports the held-back deleted files that do not start where another file does.
    pub(crate) fn flush_deferred(&mut self) {
        let deferred = std::mem::take(&mut self.deferred);
        for rec in deferred {
            self.emit_if_new(rec);
        }
    }

    /// Reports a file unless one starting at the same byte was already reported.
    pub(crate) fn emit_if_new(&mut self, rec: FileRec) -> bool {
        if let Some(first) = rec.runs.first()
            && self.seen.contains(&first.offset)
        {
            return false;
        }
        self.push(rec);
        true
    }

    fn push(&mut self, rec: FileRec) {
        if let Some(first) = rec.runs.first() {
            self.seen.insert(first.offset);
        }
        let ext = extension(&rec.name);
        let found = Found {
            id: self.next_id,
            name: rec.name,
            name_is_original: true,
            folder: rec.folder,
            kind: Kind::from_ext(&ext),
            ext,
            size: rec.size,
            runs: rec.runs,
            origin: rec.origin,
            deleted: rec.deleted,
            modified: rec.modified,
            photo: None,
            verdict: rec.verdict,
            thumb: None,
        };
        self.next_id = self.next_id.saturating_add(1);
        self.emitted = self.emitted.saturating_add(1);
        (self.on_found)(found);
    }
}

/// The lower-case extension of `name` without the dot, or an empty string.
pub(crate) fn extension(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((base, ext)) if !base.is_empty() && !ext.is_empty() && ext.len() <= 16 => {
            ext.to_ascii_lowercase()
        }
        _ => String::new(),
    }
}

/// Makes a name read from disk safe to show and to use as a path part: no `/`, no control
/// characters, not `.` or `..`, and not empty.
pub(crate) fn clean_name(raw: &str) -> Option<String> {
    let name: String = raw
        .chars()
        .map(|c| if c == '/' || c.is_control() { '_' } else { c })
        .collect();
    if name.is_empty() || name == "." || name == ".." {
        None
    } else {
        Some(name)
    }
}

/// Joins a folder path and a name; `None` is the top level.
pub(crate) fn join(folder: Option<&str>, name: &str) -> String {
    match folder {
        Some(f) if !f.is_empty() => format!("{f}/{name}"),
        _ => name.to_string(),
    }
}

/// The verdict for a file whose bytes could not all be placed.
pub(crate) fn partly_damaged() -> Verdict {
    Verdict::PartlyDamaged("Part of the file could not be found.".to_string())
}

/// Fills `buf` from `offset`. False on a read error or when the source ends first.
pub(crate) fn read_exact_at(source: &dyn BlockSource, offset: u64, buf: &mut [u8]) -> bool {
    matches!(source.read_at(offset, buf), Ok(n) if n == buf.len())
}

/// Reads `len` bytes at `offset`. Bytes past the end of the source, or in an area that cannot
/// be read, come back as zeros. The caller caps `len`.
pub(crate) fn read_lossy(source: &dyn BlockSource, offset: u64, len: usize) -> Vec<u8> {
    let mut buf = vec![0u8; len];
    if source.read_at(offset, &mut buf).is_err() {
        buf.fill(0);
    }
    buf
}

/// Little-endian `u16` at `at`, or 0 when out of range.
pub(crate) fn le16(b: &[u8], at: usize) -> u16 {
    at.checked_add(2)
        .and_then(|end| b.get(at..end))
        .and_then(|s| s.try_into().ok())
        .map(u16::from_le_bytes)
        .unwrap_or(0)
}

/// Little-endian `u32` at `at`, or 0 when out of range.
pub(crate) fn le32(b: &[u8], at: usize) -> u32 {
    at.checked_add(4)
        .and_then(|end| b.get(at..end))
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

/// Little-endian `u64` at `at`, or 0 when out of range.
pub(crate) fn le64(b: &[u8], at: usize) -> u64 {
    at.checked_add(8)
        .and_then(|end| b.get(at..end))
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

/// Byte at `at`, or 0 when out of range.
pub(crate) fn byte(b: &[u8], at: usize) -> u8 {
    b.get(at).copied().unwrap_or(0)
}

/// Decodes UTF-16LE code units from `b`, stopping at the first NUL.
pub(crate) fn utf16_until_nul(units: impl IntoIterator<Item = u16>) -> String {
    let units: Vec<u16> = units.into_iter().take_while(|&u| u != 0).collect();
    String::from_utf16_lossy(&units)
}

/// Formats a DOS date and time (FAT, and exFAT timestamps split in two) as
/// `YYYY-MM-DD HH:MM:SS`. `centis` adds hundredths of a second (exFAT's 10 ms field).
pub(crate) fn dos_datetime(date: u16, time: u16, centis: u8) -> Option<String> {
    let day = u32::from(date & 0x1F);
    let month = u32::from((date >> 5) & 0x0F);
    let year = 1980 + u32::from(date >> 9);
    let sec = u32::from(time & 0x1F) * 2 + u32::from(centis.min(199)) / 100;
    let min = u32::from((time >> 5) & 0x3F);
    let hour = u32::from(time >> 11);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}"
    ))
}

/// Formats an NTFS time (100 ns ticks since 1601, UTC) as `YYYY-MM-DD HH:MM:SS`.
pub(crate) fn filetime(ticks: u64) -> Option<String> {
    const UNIX_EPOCH_SECS: u64 = 11_644_473_600;
    let secs = (ticks / 10_000_000).checked_sub(UNIX_EPOCH_SECS)?;
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(i64::try_from(days).ok()?);
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        (rem / 60) % 60,
        rem % 60
    ))
}

/// Converts days since 1970-01-01 to a calendar date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days.saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

/// Appends `run` to `runs`, merging it into the last run when they touch.
pub(crate) fn push_run(runs: &mut Vec<Run>, run: Run) {
    if run.len == 0 {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.end() == run.offset
    {
        last.len = last.len.saturating_add(run.len);
        return;
    }
    runs.push(run);
}

/// Total length of `runs`, saturating.
pub(crate) fn runs_len(runs: &[Run]) -> u64 {
    runs.iter().fold(0u64, |acc, r| acc.saturating_add(r.len))
}

/// Cuts `runs` down so they end at or before `limit` on the source and add up to at most
/// `size` bytes. Everything after the first run that crosses `limit` is dropped too, so the
/// runs that remain still hold the start of the file in order. Returns true when anything was
/// cut because of `limit`.
pub(crate) fn clip_runs(runs: &mut Vec<Run>, size: u64, limit: u64) -> bool {
    let mut out = Vec::with_capacity(runs.len());
    let mut total = 0u64;
    let mut clipped = false;
    for run in runs.iter() {
        if total >= size {
            break;
        }
        let want = run.len.min(size - total);
        let avail = limit.saturating_sub(run.offset);
        let len = want.min(avail);
        if len > 0 {
            push_run(
                &mut out,
                Run {
                    offset: run.offset,
                    len,
                },
            );
            total += len;
        }
        if len < want {
            clipped = true;
            break;
        }
    }
    *runs = out;
    clipped
}

/// Reads the bytes `runs` point at, up to `cap` bytes in all. Unreadable parts come back as
/// zeros.
pub(crate) fn read_runs(source: &dyn BlockSource, runs: &[Run], cap: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for run in runs {
        let room = cap.saturating_sub(out.len());
        if room == 0 {
            break;
        }
        let len = usize::try_from(run.len).unwrap_or(usize::MAX).min(room);
        out.extend_from_slice(&read_lossy(source, run.offset, len));
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::source::MemSource;

    /// A small, fast pseudo-random generator for the robustness tests.
    pub(crate) struct XorShift(pub u64);

    impl XorShift {
        pub(crate) fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
    }

    /// Overwrites a few random bytes in the first `region` bytes of `img`, scans the result,
    /// and repeats `rounds` times. Every scan must return.
    pub(crate) fn fuzz_scan(img: &[u8], region: usize, rounds: usize, seed: u64) {
        let mut rng = XorShift(seed | 1);
        let region = region.min(img.len()).max(1);
        for _ in 0..rounds {
            let mut m = img.to_vec();
            for _ in 0..1 + rng.next() % 24 {
                let at = (rng.next() % region as u64) as usize;
                m[at] = rng.next() as u8;
            }
            let src = MemSource(m);
            let mut n = 0u64;
            let report = scan_names(&src, &|| false, &mut |_| n += 1).unwrap();
            assert!(report.complete);
        }
    }

    #[test]
    fn cancelling_stops_at_once() {
        let (img, _) = ntfs::tests::image();
        let src = MemSource(img);
        let mut n = 0;
        let report = scan_names(&src, &|| true, &mut |_| n += 1).unwrap();
        assert!(!report.complete);
        assert_eq!(n, 0);
    }

    #[test]
    fn random_bytes_never_panic() {
        let mut rng = XorShift(0x0005_EED5);
        for round in 0..400 {
            let len = (rng.next() % 70_000) as usize;
            let mut buf: Vec<u8> = (0..len).map(|_| rng.next() as u8).collect();
            // Make some rounds look like a boot sector or a partition table so the parsers
            // get past their first checks.
            if buf.len() >= 512 {
                match round % 5 {
                    0 => buf[3..11].copy_from_slice(b"NTFS    "),
                    1 => buf[3..11].copy_from_slice(b"EXFAT   "),
                    2 => {
                        buf[0] = 0xEB;
                        buf[11..13].copy_from_slice(&512u16.to_le_bytes());
                    }
                    3 => buf[446..462].fill(0),
                    _ => {}
                }
                buf[510] = 0x55;
                buf[511] = 0xAA;
            }
            let src = MemSource(buf);
            let _ = scan_names(&src, &|| false, &mut |_| {}).unwrap();
        }
    }

    #[test]
    fn truncated_images_never_panic() {
        let (img, _) = exfat::tests::image();
        let (ntfs_img, _) = ntfs::tests::image();
        for cut in [0usize, 1, 100, 511, 512, 600, 4096, 20_000, 40_000, 100_000] {
            for source in [&img, &ntfs_img] {
                let src = MemSource(source[..cut.min(source.len())].to_vec());
                let report = scan_names(&src, &|| false, &mut |_| {}).unwrap();
                assert!(report.complete);
            }
        }
    }

    #[test]
    fn dos_dates_decode_and_reject_nonsense() {
        // 2024-03-15 13:45:30
        let date = ((2024 - 1980) << 9) | (3 << 5) | 15;
        let time = (13 << 11) | (45 << 5) | 15;
        assert_eq!(
            dos_datetime(date, time, 0).as_deref(),
            Some("2024-03-15 13:45:30")
        );
        assert_eq!(
            dos_datetime(date, time, 150).as_deref(),
            Some("2024-03-15 13:45:31")
        );
        assert_eq!(dos_datetime(0, 0, 0), None);
        assert_eq!(dos_datetime(date, 0xFFFF, 0), None);
    }

    #[test]
    fn filetimes_decode() {
        // 2021-01-01 00:00:00 UTC.
        let ticks = (1_609_459_200u64 + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime(ticks).as_deref(), Some("2021-01-01 00:00:00"));
        assert_eq!(filetime(0), None);
        assert_eq!(filetime(u64::MAX), None);
    }

    #[test]
    fn extensions_and_names() {
        assert_eq!(extension("IMG_0001.JPG"), "jpg");
        assert_eq!(extension(".hidden"), "");
        assert_eq!(extension("noext"), "");
        assert_eq!(clean_name("a/b").as_deref(), Some("a_b"));
        assert_eq!(clean_name(".."), None);
        assert_eq!(join(None, "x"), "x");
        assert_eq!(join(Some("a"), "x"), "a/x");
    }

    #[test]
    fn runs_merge_and_clip() {
        let mut runs = Vec::new();
        push_run(&mut runs, Run { offset: 0, len: 10 });
        push_run(
            &mut runs,
            Run {
                offset: 10,
                len: 10,
            },
        );
        push_run(
            &mut runs,
            Run {
                offset: 40,
                len: 10,
            },
        );
        assert_eq!(runs.len(), 2);
        assert!(!clip_runs(&mut runs, 25, 100));
        assert_eq!(runs_len(&runs), 25);
        let mut runs = vec![Run {
            offset: 90,
            len: 20,
        }];
        assert!(clip_runs(&mut runs, 20, 100));
        assert_eq!(
            runs,
            vec![Run {
                offset: 90,
                len: 10
            }]
        );
    }

    #[test]
    fn little_endian_reads_are_bounded() {
        let b = [1u8, 2, 3];
        assert_eq!(le16(&b, 0), 0x0201);
        assert_eq!(le16(&b, 2), 0);
        assert_eq!(le32(&b, usize::MAX), 0);
        assert_eq!(le64(&b, 0), 0);
    }
}
