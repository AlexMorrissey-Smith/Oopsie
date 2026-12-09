//! FAT12, FAT16 and FAT32: the boot sector, directories (long names included) and the walk
//! that reports live and deleted files.

use super::cluster::{DirEntry, FatTable, Heap, TableKind};
use super::{
    FileRec, Scan, VolumeInfo, byte, clean_name, clip_runs, dos_datetime, join, le16, le32,
    partly_damaged, read_exact_at, read_lossy, read_runs,
};
use crate::model::{Origin, Verdict};
use std::collections::HashSet;

/// The most bytes read for one directory. A FAT directory holds at most 65,536 entries.
pub(crate) const DIR_CAP: usize = 65_536 * 32;
/// How deep the folder walk goes.
pub(crate) const MAX_DEPTH: u32 = 64;
/// The most folders walked on one volume.
const MAX_DIRS: usize = 1 << 20;

/// The layout of a FAT volume, from its boot sector.
#[derive(Debug, Clone)]
pub(crate) struct FatGeom {
    pub kind: TableKind,
    pub offset: u64,
    pub size: u64,
    pub cluster_size: u32,
    pub fat_offset: u64,
    pub fat_bytes: u64,
    pub root_offset: u64,
    pub root_bytes: u64,
    pub root_cluster: u32,
    pub data_offset: u64,
    pub cluster_count: u32,
    pub label: Option<String>,
}

impl FatGeom {
    pub fn format(&self) -> &'static str {
        match self.kind {
            TableKind::Fat12 => "FAT12",
            TableKind::Fat16 => "FAT16",
            _ => "FAT32",
        }
    }

    pub fn is_fat32(&self) -> bool {
        self.kind == TableKind::Fat32
    }

    /// The heap, with its end clipped to the source.
    pub fn heap(&self, source_len: u64) -> Heap {
        let declared_end = self.offset.saturating_add(self.size);
        Heap {
            start: self.data_offset,
            cluster_size: u64::from(self.cluster_size),
            count: self.cluster_count,
            end: declared_end.min(source_len),
        }
    }
}

/// Parses a FAT boot sector found at `offset` on the source. Rejects anything whose fields
/// are not sane.
pub(crate) fn parse_boot(b: &[u8], offset: u64) -> Option<FatGeom> {
    if b.len() < 512 {
        return None;
    }
    let jump_ok = matches!(byte(b, 0), 0xEB | 0xE9);
    let sig_ok = byte(b, 510) == 0x55 && byte(b, 511) == 0xAA;
    if !jump_ok && !sig_ok {
        return None;
    }
    if b.get(3..11) == Some(b"NTFS    ") || b.get(3..11) == Some(b"EXFAT   ") {
        return None;
    }
    let bps = u64::from(le16(b, 11));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return None;
    }
    let spc = u64::from(byte(b, 13));
    if spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    let cluster_size = bps * spc;
    if cluster_size > 2 * 1024 * 1024 {
        return None;
    }
    let reserved = u64::from(le16(b, 14));
    let fats = u64::from(byte(b, 16));
    let root_entries = u64::from(le16(b, 17));
    let total16 = u64::from(le16(b, 19));
    let media = byte(b, 21);
    let fat16_size = u64::from(le16(b, 22));
    let total32 = u64::from(le32(b, 32));
    let fat32_size = u64::from(le32(b, 36));
    if reserved == 0 || !(1..=4).contains(&fats) || !(media == 0xF0 || media >= 0xF8) {
        return None;
    }
    let total = if total16 != 0 { total16 } else { total32 };
    let fat_size = if fat16_size != 0 {
        fat16_size
    } else {
        fat32_size
    };
    if total == 0 || fat_size == 0 {
        return None;
    }
    let root_sectors = (root_entries * 32).div_ceil(bps);
    let first_data = reserved + fats * fat_size + root_sectors;
    if first_data >= total {
        return None;
    }
    let clusters = (total - first_data) / spc;
    let bpb32 = fat16_size == 0 && root_entries == 0;
    let kind = if bpb32 {
        TableKind::Fat32
    } else if clusters < 4085 {
        TableKind::Fat12
    } else {
        TableKind::Fat16
    };
    // The table must be able to describe every cluster; trust the smaller of the two counts.
    let fat_bytes = fat_size * bps;
    let addressable = match kind {
        TableKind::Fat12 => fat_bytes * 2 / 3,
        TableKind::Fat16 => fat_bytes / 2,
        _ => fat_bytes / 4,
    }
    .saturating_sub(2);
    let max_clusters = match kind {
        TableKind::Fat12 => 4084,
        TableKind::Fat16 => 65_524,
        _ => 0x0FFF_FFF5,
    };
    let cluster_count = clusters.min(addressable).min(max_clusters);
    let cluster_count = u32::try_from(cluster_count).ok()?;
    if cluster_count == 0 {
        return None;
    }
    let root_cluster = if bpb32 { le32(b, 44) } else { 0 };
    if bpb32 && (root_cluster < 2 || root_cluster - 2 >= cluster_count) {
        return None;
    }
    let label_at = if bpb32 { 71 } else { 43 };
    let label = b
        .get(label_at..label_at + 11)
        .and_then(|raw| short_label(raw, byte(b, if bpb32 { 66 } else { 38 }) == 0x29));
    let sector = |n: u64| n.checked_mul(bps).and_then(|x| x.checked_add(offset));
    Some(FatGeom {
        kind,
        offset,
        size: total.checked_mul(bps)?,
        cluster_size: u32::try_from(cluster_size).ok()?,
        fat_offset: sector(reserved)?,
        fat_bytes,
        root_offset: sector(reserved + fats * fat_size)?,
        root_bytes: root_entries * 32,
        root_cluster,
        data_offset: sector(first_data)?,
        cluster_count,
        label,
    })
}

/// A label from an 11-byte space-padded field, when the boot sector says it has one.
fn short_label(raw: &[u8], present: bool) -> Option<String> {
    if !present {
        return None;
    }
    let text: String = raw.iter().map(|&c| char::from(c)).collect();
    let text = text.trim_end().to_string();
    if text.is_empty() || text == "NO NAME" || text.chars().any(char::is_control) {
        None
    } else {
        Some(text)
    }
}

/// What a FAT directory holds.
#[derive(Debug, Default)]
pub(crate) struct FatDir {
    pub entries: Vec<DirEntry>,
    /// The cluster the `.` entry points at, if the directory starts with one.
    pub dot: Option<u32>,
    /// The cluster the `..` entry points at (0 means the root), if present.
    pub dotdot: Option<u32>,
    pub label: Option<String>,
}

/// A long-name run being collected before its short entry.
struct Lfn {
    parts: Vec<[u16; 13]>,
    sum: u8,
    deleted: bool,
    next_seq: u8,
}

/// The checksum of an 11-byte short name, stored in each of its long-name entries.
pub(crate) fn sfn_checksum(name: &[u8]) -> u8 {
    name.iter()
        .take(11)
        .fold(0u8, |sum, &c| sum.rotate_right(1).wrapping_add(c))
}

fn lfn_chars(e: &[u8]) -> [u16; 13] {
    const AT: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
    let mut out = [0u16; 13];
    for (slot, &at) in out.iter_mut().zip(AT.iter()) {
        *slot = le16(e, at);
    }
    out
}

fn lfn_name(parts: &[[u16; 13]]) -> Option<String> {
    let units = parts.iter().rev().flat_map(|p| p.iter().copied());
    let name = super::utf16_until_nul(units);
    clean_name(&name)
}

/// True for a byte that may appear in a short name.
fn sfn_byte_ok(c: u8) -> bool {
    c >= 0x20 && !b"\"*+,./:;<=>?[\\]|".contains(&c)
}

/// The short name with its first byte as stored (0xE5 when deleted).
fn sfn_valid(name: &[u8]) -> bool {
    let first_ok = matches!(name.first(), Some(0x05 | 0xE5))
        || name.first().is_some_and(|&c| sfn_byte_ok(c) && c != b' ');
    first_ok && name.iter().skip(1).all(|&c| sfn_byte_ok(c))
}

fn sfn_name(e: &[u8], deleted: bool) -> Option<String> {
    let flags = byte(e, 12);
    let decode = |bytes: &[u8], lower: bool| -> String {
        let s: String = bytes.iter().map(|&c| char::from(c)).collect();
        let s = s.trim_end().to_string();
        if lower { s.to_ascii_lowercase() } else { s }
    };
    let mut base_bytes = e.get(0..8)?.to_vec();
    if let Some(first) = base_bytes.first_mut() {
        if deleted {
            *first = b'_';
        } else if *first == 0x05 {
            *first = 0xE5;
        }
    }
    let base = decode(&base_bytes, flags & 0x08 != 0);
    let ext = decode(e.get(8..11)?, flags & 0x10 != 0);
    let name = if ext.is_empty() {
        base
    } else {
        format!("{base}.{ext}")
    };
    clean_name(&name)
}

/// Parses the 32-byte entries of a FAT directory. Stops at the end-of-directory marker.
pub(crate) fn parse_dir(buf: &[u8], fat32: bool) -> FatDir {
    let mut dir = FatDir::default();
    let mut lfn: Option<Lfn> = None;
    for e in buf.as_chunks::<32>().0 {
        let b0 = byte(e, 0);
        let attr = byte(e, 11);
        if b0 == 0 {
            break;
        }
        if attr & 0x3F == 0x0F {
            let sum = byte(e, 13);
            let chars = lfn_chars(e);
            if b0 == 0xE5 {
                match lfn.as_mut() {
                    Some(l) if l.deleted && l.sum == sum && l.parts.len() < 20 => {
                        l.parts.push(chars)
                    }
                    _ => {
                        lfn = Some(Lfn {
                            parts: vec![chars],
                            sum,
                            deleted: true,
                            next_seq: 0,
                        })
                    }
                }
            } else {
                let seq = b0 & 0x1F;
                if b0 & 0x40 != 0 {
                    lfn = (1..=20).contains(&seq).then(|| Lfn {
                        parts: vec![chars],
                        sum,
                        deleted: false,
                        next_seq: seq - 1,
                    });
                } else {
                    lfn = match lfn.take() {
                        Some(mut l)
                            if !l.deleted && l.sum == sum && seq >= 1 && seq == l.next_seq =>
                        {
                            l.parts.push(chars);
                            l.next_seq = seq - 1;
                            Some(l)
                        }
                        _ => None,
                    };
                }
            }
            continue;
        }
        let pending = lfn.take();
        let Some(short) = e.get(0..11) else { continue };
        if attr & 0xC0 != 0 {
            continue;
        }
        let cluster_lo = u32::from(le16(e, 26));
        let cluster_hi = if fat32 { u32::from(le16(e, 20)) } else { 0 };
        let cluster = cluster_lo | (cluster_hi << 16);
        if attr & 0x10 != 0 && short == b".          " {
            dir.dot = Some(cluster);
            continue;
        }
        if attr & 0x10 != 0 && short == b"..         " {
            dir.dotdot = Some(cluster);
            continue;
        }
        if !sfn_valid(short) {
            continue;
        }
        let deleted = b0 == 0xE5;
        if attr & 0x08 != 0 && attr & 0x10 == 0 {
            if !deleted && dir.label.is_none() {
                dir.label = short_label(short, true);
            }
            continue;
        }
        let long = pending.and_then(|l| {
            let matches = if deleted {
                // The first byte of a deleted short name is lost, so the checksum can't be
                // checked directly. Some first byte always fits it; insist that it is one a
                // short name could have held.
                l.deleted
                    && recover_first_byte(short, l.sum)
                        .is_some_and(|c| sfn_byte_ok(c) && c != b' ' && !c.is_ascii_lowercase())
            } else {
                !l.deleted && l.next_seq == 0 && l.sum == sfn_checksum(short)
            };
            if matches { lfn_name(&l.parts) } else { None }
        });
        let Some(name) = long.or_else(|| sfn_name(e, deleted)) else {
            continue;
        };
        dir.entries.push(DirEntry {
            name,
            is_dir: attr & 0x10 != 0,
            deleted,
            first_cluster: cluster,
            size: u64::from(le32(e, 28)),
            modified: dos_datetime(le16(e, 24), le16(e, 22), 0),
            no_fat_chain: false,
        });
    }
    dir
}

/// The first byte of a short name whose other ten bytes are `short[1..]` and whose checksum
/// is `sum`. Exactly one byte fits, because each step of the checksum is a bijection.
fn recover_first_byte(short: &[u8], sum: u8) -> Option<u8> {
    let mut name = [0u8; 11];
    name.get_mut(1..)?.copy_from_slice(short.get(1..11)?);
    (0..=255u8).find(|&c| {
        name[0] = c;
        sfn_checksum(&name) == sum
    })
}

/// Where a directory's bytes are.
#[derive(Debug, Clone, Copy)]
enum Loc {
    /// The fixed root directory region of FAT12/16.
    FixedRoot,
    /// Follow the cluster chain (live directories).
    Chain(u32),
    /// Contiguous clusters (deleted directories).
    Contiguous(u32),
}

struct Job {
    loc: Loc,
    path: Option<String>,
    depth: u32,
    deleted: bool,
}

/// Walks a FAT volume at `offset`, reports its files, then runs the orphan-folder search.
pub(crate) fn scan(scan: &mut Scan<'_>, offset: u64, boot_at: u64) -> Option<VolumeInfo> {
    let source = scan.source();
    let mut boot = [0u8; 512];
    if !read_exact_at(source, boot_at, &mut boot) {
        return None;
    }
    let geom = parse_boot(&boot, offset)?;
    let heap = geom.heap(source.len());
    let mut fat = FatTable::new(source, geom.fat_offset, geom.fat_bytes, geom.kind, heap);
    let before = scan.emitted();
    let mut label = None;
    let mut walked: HashSet<u32> = HashSet::new();
    let mut covered: HashSet<u32> = HashSet::new();
    let root = if geom.is_fat32() {
        walked.insert(geom.root_cluster);
        Loc::Chain(geom.root_cluster)
    } else {
        Loc::FixedRoot
    };
    let mut stack = vec![Job {
        loc: root,
        path: None,
        depth: 0,
        deleted: false,
    }];
    while let Some(job) = stack.pop() {
        if scan.stop() {
            break;
        }
        let bytes = match job.loc {
            Loc::FixedRoot => {
                let len = usize::try_from(geom.root_bytes).unwrap_or(0).min(DIR_CAP);
                read_lossy(source, geom.root_offset, len)
            }
            Loc::Chain(first) => {
                let (runs, _) = heap.chain(&mut fat, first, DIR_CAP as u64);
                read_runs(source, &runs, DIR_CAP)
            }
            Loc::Contiguous(first) => {
                let (bytes, clusters) = heap.read_dir_contiguous(source, first, DIR_CAP);
                for i in 0..clusters {
                    if let Some(c) = first.checked_add(i) {
                        covered.insert(c);
                    }
                }
                bytes
            }
        };
        let dir = parse_dir(&bytes, geom.is_fat32());
        if let Loc::Contiguous(first) = job.loc {
            // A deleted directory's clusters may have been reused; trust them only if they
            // still start with a `.` entry pointing back at themselves.
            if dir.dot != Some(first) {
                continue;
            }
        }
        if job.path.is_none() && label.is_none() {
            label = dir.label.clone();
        }
        for entry in dir.entries {
            let deleted = entry.deleted || job.deleted;
            if entry.is_dir {
                let first = entry.first_cluster;
                if job.depth + 1 >= MAX_DEPTH
                    || !heap.valid(first)
                    || walked.len() >= MAX_DIRS
                    || !walked.insert(first)
                {
                    continue;
                }
                stack.push(Job {
                    loc: if deleted {
                        Loc::Contiguous(first)
                    } else {
                        Loc::Chain(first)
                    },
                    path: Some(join(job.path.as_deref(), &entry.name)),
                    depth: job.depth + 1,
                    deleted,
                });
                continue;
            }
            if entry.size == 0 || !heap.valid(entry.first_cluster) {
                continue;
            }
            let (mut runs, ok) = if deleted {
                let (runs, clipped) = heap.contiguous(entry.first_cluster, entry.size);
                (runs, !clipped)
            } else {
                heap.chain(&mut fat, entry.first_cluster, entry.size)
            };
            let clipped = clip_runs(&mut runs, entry.size, heap.end);
            let rec = FileRec {
                name: entry.name,
                folder: job.path.clone(),
                size: entry.size,
                runs,
                origin: Origin::FileSystem,
                deleted,
                modified: entry.modified,
                verdict: if ok && !clipped {
                    Verdict::NotChecked
                } else {
                    partly_damaged()
                },
            };
            if deleted {
                scan.defer_deleted(rec);
            } else {
                scan.emit_live(rec);
            }
        }
    }
    scan.flush_deferred();
    let files = scan.emitted().saturating_sub(before);
    let orphan_before = scan.emitted();
    super::orphan::scan_fat(scan, &geom, &heap, &mut fat, &walked, &covered);
    Some(VolumeInfo {
        format: geom.format().to_string(),
        offset,
        size: geom.size,
        cluster_size: geom.cluster_size,
        label: label.or(geom.label.clone()),
        files,
        orphan_files: scan.emitted().saturating_sub(orphan_before),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sfn(name: &[u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[..11].copy_from_slice(name);
        e[11] = attr;
        e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
        e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
        e[28..32].copy_from_slice(&size.to_le_bytes());
        e
    }

    fn lfn_entries(long: &str, short: &[u8; 11]) -> Vec<[u8; 32]> {
        let mut units: Vec<u16> = long.encode_utf16().collect();
        if !units.len().is_multiple_of(13) {
            units.push(0);
        }
        while !units.len().is_multiple_of(13) {
            units.push(0xFFFF);
        }
        let sum = sfn_checksum(short);
        let n = units.len() / 13;
        let mut out = Vec::new();
        for i in (0..n).rev() {
            let mut e = [0u8; 32];
            e[0] = (i as u8 + 1) | if i == n - 1 { 0x40 } else { 0 };
            e[11] = 0x0F;
            e[13] = sum;
            const AT: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
            for (j, at) in AT.iter().enumerate() {
                e[*at..*at + 2].copy_from_slice(&units[i * 13 + j].to_le_bytes());
            }
            out.push(e);
        }
        out
    }

    #[test]
    fn long_names_live_and_deleted() {
        let short = *b"HOLIDA~1JPG";
        let mut buf = Vec::new();
        for e in lfn_entries("Holiday photo number one.jpg", &short) {
            buf.extend_from_slice(&e);
        }
        buf.extend_from_slice(&sfn(&short, 0x20, 5, 1234));
        // A deleted pair: every entry starts with 0xE5.
        let short2 = *b"SUNSET~1JPG";
        for mut e in lfn_entries("Sunset over the bay.jpg", &short2) {
            e[0] = 0xE5;
            buf.extend_from_slice(&e);
        }
        let mut s2 = sfn(&short2, 0x20, 9, 99);
        s2[0] = 0xE5;
        buf.extend_from_slice(&s2);
        // A deleted short name with no long name loses its first character.
        let mut s3 = sfn(b"IMG_0001JPG", 0x20, 12, 10);
        s3[0] = 0xE5;
        buf.extend_from_slice(&s3);
        // A live long name whose checksum does not match is ignored.
        for e in lfn_entries("wrong.txt", b"OTHER   TXT") {
            buf.extend_from_slice(&e);
        }
        buf.extend_from_slice(&sfn(b"README  TXT", 0x20, 14, 5));
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&sfn(b"AFTEREND   ", 0x20, 20, 5));

        let dir = parse_dir(&buf, true);
        let names: Vec<_> = dir
            .entries
            .iter()
            .map(|e| (e.name.as_str(), e.deleted))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Holiday photo number one.jpg", false),
                ("Sunset over the bay.jpg", true),
                ("_MG_0001.JPG", true),
                ("README.TXT", false),
            ]
        );
        assert_eq!(dir.entries[1].first_cluster, 9);
        assert_eq!(dir.entries[1].size, 99);
    }

    #[test]
    fn dot_entries_and_label() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&sfn(b".          ", 0x10, 0x0001_0007, 0));
        buf.extend_from_slice(&sfn(b"..         ", 0x10, 0, 0));
        buf.extend_from_slice(&sfn(b"MYCARD     ", 0x08, 0, 0));
        let dir = parse_dir(&buf, true);
        assert_eq!(dir.dot, Some(0x0001_0007));
        assert_eq!(dir.dotdot, Some(0));
        assert_eq!(dir.label.as_deref(), Some("MYCARD"));
        let dir16 = parse_dir(&buf, false);
        assert_eq!(dir16.dot, Some(7));
    }

    #[test]
    fn first_byte_recovery_matches_checksum() {
        let name = *b"IMG_0001JPG";
        let sum = sfn_checksum(&name);
        assert_eq!(recover_first_byte(&name, sum), Some(b'I'));
    }

    #[test]
    fn boot_sector_rejects_nonsense() {
        assert!(parse_boot(&[0u8; 512], 0).is_none());
        let mut b = [0u8; 512];
        b[0] = 0xEB;
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 3; // not a power of two
        assert!(parse_boot(&b, 0).is_none());
    }
}
