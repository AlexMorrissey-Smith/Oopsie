//! Lost-volume finder and a guarded partition-table repair.
//!
//! [`find_lost`] looks through a source for FAT12/16/32, exFAT and NTFS boot sectors, checks
//! each one carefully, and reports where each volume starts, how big it is and what it is
//! called. It also reads the existing MBR or GPT so the caller can tell which volumes are
//! already listed and which are lost. Finding is read-only.
//!
//! Repair is the one place Oopsie writes to a drive (`AGENTS.md §2.1`). [`plan_repair`] builds
//! a new MBR in memory that lists one chosen volume. [`write_backup`] saves the current first
//! sector to a file. [`apply_repair`] refuses to run unless that backup exists and matches,
//! and then writes sector 0 only, through a [`RawWriter`]. Sources are read-only, so the
//! writer is a separate trait that only this module uses. The app must open the device for
//! writing explicitly, and only after the user has typed a confirmation.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{self, Write as _};
use std::path::Path;

use crate::source::BlockSource;

const MIB: u64 = 1024 * 1024;

/// The volume formats the finder recognises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VolumeFormat {
    /// FAT12 (small cards and floppies).
    Fat12,
    /// FAT16.
    Fat16,
    /// FAT32.
    Fat32,
    /// exFAT.
    ExFat,
    /// NTFS.
    Ntfs,
}

impl VolumeFormat {
    /// The usual name, such as `FAT32`.
    pub fn name(self) -> &'static str {
        match self {
            Self::Fat12 => "FAT12",
            Self::Fat16 => "FAT16",
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Ntfs => "NTFS",
        }
    }
}

/// A volume found on the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundVolume {
    /// Byte offset of the volume's boot sector on the source.
    pub offset: u64,
    /// Size in bytes, as the boot sector states it (for NTFS this includes the backup boot
    /// sector at the end, which is how partition tables list it).
    pub size: u64,
    /// The format.
    pub format: VolumeFormat,
    /// The volume label, if one was found.
    pub label: Option<String>,
    /// Cluster size in bytes.
    pub cluster_size: u32,
    /// True when the existing MBR or GPT lists a volume starting here, or when the volume
    /// starts at byte 0 (a card formatted without a partition table).
    pub listed: bool,
    /// Whether the backup boot sector agrees with the main one. `None` when the format has no
    /// backup (FAT12/16) or it could not be read.
    pub backup_agrees: Option<bool>,
    /// True when the structure behind the boot sector checks out too (the start of the FAT,
    /// or the first MFT record). False means the boot sector alone looked right.
    pub structure_ok: bool,
    /// True when the main boot sector was damaged and this volume was found through its
    /// backup copy.
    pub from_backup: bool,
}

impl FoundVolume {
    /// One past the last byte of the volume.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.size)
    }
}

/// What kind of partition table the source has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    /// No partition table and no volume at byte 0.
    None,
    /// A volume starts at byte 0 with no partition table (common on small cards).
    Superfloppy,
    /// A classic MBR partition table.
    Mbr,
    /// A GUID partition table.
    Gpt,
}

/// One entry in the existing partition table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableEntry {
    /// Byte offset of the partition.
    pub start: u64,
    /// Size in bytes.
    pub size: u64,
}

/// The existing partition table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionTable {
    /// What kind of table it is.
    pub kind: TableKind,
    /// The partitions it lists.
    pub entries: Vec<TableEntry>,
}

/// Limits for [`find_lost_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindOptions {
    /// Every 512-byte step is checked up to this offset.
    pub dense_limit: u64,
    /// Every 1 MiB boundary is checked up to this offset.
    pub mib_limit: u64,
    /// Past `mib_limit`, one boundary in this many bytes is checked.
    pub sample_step: u64,
}

impl Default for FindOptions {
    fn default() -> Self {
        Self {
            dense_limit: 64 * MIB,
            mib_limit: 8 * 1024 * MIB,
            sample_step: 256 * MIB,
        }
    }
}

/// Reads exactly `len` bytes at `offset`, or `None` on any error or short read.
fn read_exact(source: &dyn BlockSource, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; len];
    match source.read_at(offset, &mut buf) {
        Ok(n) if n == len => Some(buf),
        _ => None,
    }
}

fn le16(b: &[u8], at: usize) -> u16 {
    match b.get(at..at.saturating_add(2)) {
        Some(&[x, y]) => u16::from_le_bytes([x, y]),
        _ => 0,
    }
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at.saturating_add(4))
        .and_then(|s| <[u8; 4]>::try_from(s).ok())
        .map_or(0, u32::from_le_bytes)
}

fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at.saturating_add(8))
        .and_then(|s| <[u8; 8]>::try_from(s).ok())
        .map_or(0, u64::from_le_bytes)
}

fn byte(b: &[u8], at: usize) -> u8 {
    b.get(at).copied().unwrap_or(0)
}

fn has_signature(sector: &[u8]) -> bool {
    byte(sector, 510) == 0x55 && byte(sector, 511) == 0xAA
}

/// Turns raw label bytes into a tidy label, or `None` when empty or a placeholder.
fn clean_label(raw: &str) -> Option<String> {
    let label: String = raw
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{FFFD}')
        .collect();
    let label = label.trim().to_string();
    if label.is_empty() || label.eq_ignore_ascii_case("NO NAME") {
        None
    } else {
        Some(label)
    }
}

fn label_from_ascii(bytes: &[u8]) -> Option<String> {
    let s: String = bytes
        .iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                ' '
            }
        })
        .collect();
    clean_label(&s)
}

fn label_from_utf16(bytes: &[u8]) -> Option<String> {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .take_while(|u| *u != 0)
        .collect();
    clean_label(&String::from_utf16_lossy(&units))
}

/// A boot sector that passed the field checks, before the structure checks.
#[derive(Debug, Clone)]
struct Candidate {
    format: VolumeFormat,
    size: u64,
    cluster_size: u32,
    bytes_per_sector: u64,
    boot_label: Option<String>,
    /// Offset of the backup boot sector relative to the volume start.
    backup_rel: Option<u64>,
    /// Which bytes must match between main and backup boot sectors.
    detail: Detail,
}

#[derive(Debug, Clone)]
enum Detail {
    Fat {
        reserved: u64,
        fat_sectors: u64,
        fats: u64,
        root_entries: u64,
        root_cluster: u32,
        sectors_per_cluster: u64,
        media: u8,
    },
    ExFat {
        fat_offset: u64,
        heap_offset: u64,
        root_cluster: u32,
    },
    Ntfs {
        mft_offset: u64,
        record_size: u64,
    },
}

/// Checks a 512-byte boot sector and returns what it describes.
fn parse_boot_sector(s: &[u8]) -> Option<Candidate> {
    if s.len() < 512 || !has_signature(s) {
        return None;
    }
    if s.get(3..11) == Some(b"EXFAT   ") {
        return parse_exfat(s);
    }
    if s.get(3..11) == Some(b"NTFS    ") {
        return parse_ntfs(s);
    }
    parse_fat(s)
}

fn parse_fat(s: &[u8]) -> Option<Candidate> {
    let jump_ok = (byte(s, 0) == 0xEB && byte(s, 2) == 0x90) || byte(s, 0) == 0xE9;
    if !jump_ok {
        return None;
    }
    let bps = u64::from(le16(s, 11));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return None;
    }
    let spc = u64::from(byte(s, 13));
    if spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    let reserved = u64::from(le16(s, 14));
    let fats = u64::from(byte(s, 16));
    let root_entries = u64::from(le16(s, 17));
    let total16 = u64::from(le16(s, 19));
    let media = byte(s, 21);
    let fat16_size = u64::from(le16(s, 22));
    let total32 = u64::from(le32(s, 32));
    if reserved == 0 || !(1..=2).contains(&fats) || !(media == 0xF0 || media >= 0xF8) {
        return None;
    }
    let total = if total16 != 0 { total16 } else { total32 };
    let fat_size = if fat16_size != 0 {
        fat16_size
    } else {
        u64::from(le32(s, 36))
    };
    if total == 0 || fat_size == 0 {
        return None;
    }
    let root_sectors = root_entries.checked_mul(32)?.div_ceil(bps);
    let meta = reserved
        .checked_add(fats.checked_mul(fat_size)?)?
        .checked_add(root_sectors)?;
    let data = total.checked_sub(meta)?;
    let clusters = data / spc;
    if clusters == 0 {
        return None;
    }
    let format = if clusters < 4085 {
        VolumeFormat::Fat12
    } else if clusters < 65525 {
        VolumeFormat::Fat16
    } else {
        VolumeFormat::Fat32
    };
    // The FAT must be large enough to hold an entry for every cluster.
    let entry_bits: u64 = match format {
        VolumeFormat::Fat12 => 12,
        VolumeFormat::Fat16 => 16,
        _ => 32,
    };
    let needed_bits = clusters.checked_add(2)?.checked_mul(entry_bits)?;
    if fat_size.checked_mul(bps)?.checked_mul(8)? < needed_bits {
        return None;
    }
    let (label_at, root_cluster, backup_rel) = if format == VolumeFormat::Fat32 {
        if fat16_size != 0 || root_entries != 0 {
            return None;
        }
        let root_cluster = le32(s, 44);
        if root_cluster < 2 {
            return None;
        }
        let bk = u64::from(le16(s, 50));
        let backup = (bk != 0 && bk != 0xFFFF && bk < reserved).then(|| bk * bps);
        (
            if byte(s, 66) == 0x29 { Some(71) } else { None },
            root_cluster,
            backup,
        )
    } else {
        if root_entries == 0 {
            return None;
        }
        (if byte(s, 38) == 0x29 { Some(43) } else { None }, 0, None)
    };
    let boot_label = label_at.and_then(|at| s.get(at..at + 11).and_then(label_from_ascii));
    Some(Candidate {
        format,
        size: total.checked_mul(bps)?,
        cluster_size: u32::try_from(spc.checked_mul(bps)?).ok()?,
        bytes_per_sector: bps,
        boot_label,
        backup_rel,
        detail: Detail::Fat {
            reserved,
            fat_sectors: fat_size,
            fats,
            root_entries,
            root_cluster,
            sectors_per_cluster: spc,
            media,
        },
    })
}

fn parse_exfat(s: &[u8]) -> Option<Candidate> {
    if s.get(11..64).is_none_or(|z| z.iter().any(|b| *b != 0)) {
        return None;
    }
    let volume_length = le64(s, 72);
    let fat_offset = u64::from(le32(s, 80));
    let fat_length = u64::from(le32(s, 84));
    let heap_offset = u64::from(le32(s, 88));
    let cluster_count = u64::from(le32(s, 92));
    let root_cluster = le32(s, 96);
    let bps_shift = u32::from(byte(s, 108));
    let spc_shift = u32::from(byte(s, 109));
    let fats = byte(s, 110);
    if !(9..=12).contains(&bps_shift) || spc_shift > 25 - bps_shift || !(1..=2).contains(&fats) {
        return None;
    }
    if fat_offset < 24 || fat_length == 0 || root_cluster < 2 || cluster_count == 0 {
        return None;
    }
    let fat_end = fat_offset.checked_add(fat_length.checked_mul(u64::from(fats))?)?;
    if heap_offset < fat_end || heap_offset >= volume_length {
        return None;
    }
    let heap_sectors = cluster_count.checked_shl(spc_shift)?;
    if heap_offset.checked_add(heap_sectors)? > volume_length {
        return None;
    }
    if u64::from(root_cluster) > cluster_count.checked_add(1)? {
        return None;
    }
    let bps = 1u64 << bps_shift;
    Some(Candidate {
        format: VolumeFormat::ExFat,
        size: volume_length.checked_mul(bps)?,
        cluster_size: u32::try_from(bps.checked_shl(spc_shift)?).ok()?,
        bytes_per_sector: bps,
        boot_label: None,
        backup_rel: Some(12 * bps),
        detail: Detail::ExFat {
            fat_offset: fat_offset.checked_mul(bps)?,
            heap_offset: heap_offset.checked_mul(bps)?,
            root_cluster,
        },
    })
}

fn parse_ntfs(s: &[u8]) -> Option<Candidate> {
    let bps = u64::from(le16(s, 11));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return None;
    }
    let raw_spc = byte(s, 13);
    let spc: u64 = match raw_spc {
        1..=128 if raw_spc.is_power_of_two() => u64::from(raw_spc),
        // Values above 0x80 mean 2^(256 - value) sectors per cluster.
        0xF4..=0xFF => 1u64 << (256 - u32::from(raw_spc)),
        _ => return None,
    };
    let cluster = spc.checked_mul(bps)?;
    if cluster > 2 * MIB {
        return None;
    }
    if le16(s, 14) != 0 || byte(s, 16) != 0 {
        return None;
    }
    let total_sectors = le64(s, 40);
    let mft = le64(s, 48);
    let mft_mirror = le64(s, 56);
    if total_sectors == 0 {
        return None;
    }
    let total_clusters = total_sectors / spc;
    if mft == 0 || mft >= total_clusters || mft_mirror >= total_clusters {
        return None;
    }
    let raw_rec = byte(s, 64) as i8;
    let record_size = if raw_rec > 0 {
        u64::from(raw_rec.unsigned_abs()).checked_mul(cluster)?
    } else {
        let shift = u32::from(raw_rec.unsigned_abs());
        if !(9..=16).contains(&shift) {
            return None;
        }
        1u64 << shift
    };
    if !(256..=64 * 1024).contains(&record_size) {
        return None;
    }
    Some(Candidate {
        format: VolumeFormat::Ntfs,
        // The partition also holds the backup boot sector after the last counted sector.
        size: total_sectors.checked_add(1)?.checked_mul(bps)?,
        cluster_size: u32::try_from(cluster).ok()?,
        bytes_per_sector: bps,
        boot_label: None,
        backup_rel: Some(total_sectors.checked_mul(bps)?),
        detail: Detail::Ntfs {
            mft_offset: mft.checked_mul(cluster)?,
            record_size,
        },
    })
}

/// Checks the structure behind a boot sector at `base`: the media marker at the start of the
/// FAT, or the `FILE` signature of the first MFT record.
fn structure_ok(source: &dyn BlockSource, base: u64, c: &Candidate) -> bool {
    match &c.detail {
        Detail::Fat {
            reserved, media, ..
        } => {
            let Some(at) = reserved
                .checked_mul(c.bytes_per_sector)
                .and_then(|o| base.checked_add(o))
            else {
                return false;
            };
            let Some(fat) = read_exact(source, at, 4) else {
                return false;
            };
            let filled = match c.format {
                VolumeFormat::Fat12 => fat.get(1..3) == Some(&[0xFF, 0xFF]),
                VolumeFormat::Fat16 => fat.get(1..4) == Some(&[0xFF, 0xFF, 0xFF]),
                _ => fat.get(1..3) == Some(&[0xFF, 0xFF]) && byte(&fat, 3) & 0x0F == 0x0F,
            };
            byte(&fat, 0) == *media && filled
        }
        Detail::ExFat { fat_offset, .. } => base
            .checked_add(*fat_offset)
            .and_then(|at| read_exact(source, at, 8))
            .is_some_and(|f| f == [0xF8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]),
        Detail::Ntfs { mft_offset, .. } => base
            .checked_add(*mft_offset)
            .and_then(|at| read_exact(source, at, 4))
            .is_some_and(|r| r == b"FILE"),
    }
}

/// The bytes of a boot sector that must match its backup. exFAT excludes the volume flags
/// and percent-in-use fields, which change while mounted.
fn backup_matches(main: &[u8], backup: &[u8], format: VolumeFormat) -> bool {
    if main.len() != backup.len() {
        return false;
    }
    if format == VolumeFormat::ExFat {
        main.iter()
            .zip(backup)
            .enumerate()
            .all(|(i, (a, b))| matches!(i, 106 | 107 | 112) || a == b)
    } else {
        main == backup
    }
}

/// Reads the label from the root folder (FAT, exFAT) or the `$Volume` record (NTFS).
fn read_label(source: &dyn BlockSource, base: u64, c: &Candidate) -> Option<String> {
    const MAX_READ: u64 = 16 * 1024;
    match &c.detail {
        Detail::Fat {
            reserved,
            fat_sectors,
            fats,
            root_entries,
            root_cluster,
            sectors_per_cluster,
            ..
        } => {
            let bps = c.bytes_per_sector;
            let fat_end = reserved.checked_add(fats.checked_mul(*fat_sectors)?)?;
            let (root_sector, root_len) = if c.format == VolumeFormat::Fat32 {
                let root_sectors = 0u64;
                let first = u64::from(*root_cluster).checked_sub(2)?;
                (
                    fat_end
                        .checked_add(root_sectors)?
                        .checked_add(first.checked_mul(*sectors_per_cluster)?)?,
                    sectors_per_cluster.checked_mul(bps)?,
                )
            } else {
                (fat_end, root_entries.checked_mul(32)?)
            };
            let at = base.checked_add(root_sector.checked_mul(bps)?)?;
            let len = usize::try_from(root_len.min(MAX_READ)).ok()?;
            let dir = read_exact(source, at, len)?;
            for entry in dir.as_chunks::<32>().0 {
                let first = byte(entry, 0);
                if first == 0 {
                    break;
                }
                let attr = byte(entry, 11);
                if first != 0xE5 && attr & 0x08 != 0 && attr & 0x0F != 0x0F {
                    return entry.get(..11).and_then(label_from_ascii);
                }
            }
            None
        }
        Detail::ExFat {
            heap_offset,
            root_cluster,
            ..
        } => {
            let first = u64::from(*root_cluster).checked_sub(2)?;
            let at = base
                .checked_add(*heap_offset)?
                .checked_add(first.checked_mul(u64::from(c.cluster_size))?)?;
            let len = usize::try_from(u64::from(c.cluster_size).min(MAX_READ)).ok()?;
            let dir = read_exact(source, at, len)?;
            for entry in dir.as_chunks::<32>().0 {
                match byte(entry, 0) {
                    0x00 => break,
                    0x83 => {
                        let chars = usize::from(byte(entry, 1)).min(11);
                        return entry.get(2..2 + chars * 2).and_then(label_from_utf16);
                    }
                    _ => {}
                }
            }
            None
        }
        Detail::Ntfs {
            mft_offset,
            record_size,
        } => {
            // Record 3 of the MFT is `$Volume`.
            let at = base
                .checked_add(*mft_offset)?
                .checked_add(record_size.checked_mul(3)?)?;
            let mut rec = read_exact(source, at, usize::try_from(*record_size).ok()?)?;
            if rec.get(..4) != Some(b"FILE") || !apply_fixups(&mut rec, c.bytes_per_sector) {
                return None;
            }
            let mut pos = usize::from(le16(&rec, 20));
            for _ in 0..64 {
                let kind = le32(&rec, pos);
                let len = usize::try_from(le32(&rec, pos.checked_add(4)?)).ok()?;
                if kind == 0xFFFF_FFFF || len < 24 {
                    break;
                }
                // 0x60 is $VOLUME_NAME; it is always resident.
                if kind == 0x60 && byte(&rec, pos.checked_add(8)?) == 0 {
                    let value_len = usize::try_from(le32(&rec, pos.checked_add(16)?)).ok()?;
                    let value_at =
                        pos.checked_add(usize::from(le16(&rec, pos.checked_add(20)?)))?;
                    let value = rec.get(value_at..value_at.checked_add(value_len.min(512))?)?;
                    return label_from_utf16(value);
                }
                pos = pos.checked_add(len)?;
            }
            None
        }
    }
}

/// Applies an NTFS record's update-sequence fixups in place. False when they do not check
/// out.
fn apply_fixups(rec: &mut [u8], sector: u64) -> bool {
    let usa_offset = usize::from(le16(rec, 4));
    let usa_count = usize::from(le16(rec, 6));
    let Ok(stride) = usize::try_from(sector.min(4096)) else {
        return false;
    };
    if usa_count == 0 || stride < 512 {
        return false;
    }
    let usn = [byte(rec, usa_offset), byte(rec, usa_offset + 1)];
    for i in 1..usa_count {
        let Some(end) = i.checked_mul(stride) else {
            return false;
        };
        let fix_at = usa_offset.saturating_add(i * 2);
        let fix = [byte(rec, fix_at), byte(rec, fix_at + 1)];
        match rec.get_mut(end.saturating_sub(2)..end) {
            Some(tail) if tail == usn => tail.copy_from_slice(&fix),
            _ => return false,
        }
    }
    true
}

/// Checks the boot sector at `offset` (whose first 512 bytes are `sector`) and builds a
/// [`FoundVolume`] if it is real. Also detects a backup boot sector whose main copy is
/// damaged and reports the volume at its true start.
fn probe(source: &dyn BlockSource, offset: u64, sector: &[u8]) -> Option<FoundVolume> {
    let c = parse_boot_sector(sector)?;
    let mut base = offset;
    let mut from_backup = false;
    let mut ok = structure_ok(source, base, &c);
    if !ok
        && let Some(rel) = c.backup_rel
        && let Some(start) = offset.checked_sub(rel)
        && structure_ok(source, start, &c)
    {
        base = start;
        from_backup = true;
        ok = true;
    }
    let len = source.len();
    if base
        .checked_add(c.size)
        .is_none_or(|end| end > len.saturating_add(c.size / 2))
    {
        // A volume reaching far past the end of the source is not a real volume here.
        // (A little overhang is allowed: images are sometimes cut short.)
        return None;
    }
    let backup_agrees = if from_backup {
        // The sector we read is the backup; compare it with what is left of the main copy.
        read_exact(source, base, 512).map(|main| backup_matches(&main, sector, c.format))
    } else {
        c.backup_rel.and_then(|rel| {
            let at = base.checked_add(rel)?;
            let backup = read_exact(source, at, 512)?;
            Some(backup_matches(sector, &backup, c.format))
        })
    };
    let label = read_label(source, base, &c).or_else(|| c.boot_label.clone());
    Some(FoundVolume {
        offset: base,
        size: c.size,
        format: c.format,
        label,
        cluster_size: c.cluster_size,
        listed: false,
        backup_agrees,
        structure_ok: ok,
        from_backup,
    })
}

/// Reads the MBR or GPT at the start of `source`. Never fails: an unreadable or unknown first
/// sector gives [`TableKind::None`].
pub fn read_table(source: &dyn BlockSource) -> PartitionTable {
    let none = PartitionTable {
        kind: TableKind::None,
        entries: Vec::new(),
    };
    let Some(s0) = read_exact(source, 0, 512) else {
        return none;
    };
    if parse_boot_sector(&s0).is_some() {
        return PartitionTable {
            kind: TableKind::Superfloppy,
            entries: vec![TableEntry {
                start: 0,
                size: source.len(),
            }],
        };
    }
    let Some(mbr) = parse_mbr(&s0) else {
        return none;
    };
    let lba = u64::from(match source.block_size() {
        0 => 512,
        b => b,
    });
    if mbr.iter().any(|e| e.kind == 0xEE)
        && let Some(entries) = read_gpt(source, lba)
    {
        return PartitionTable {
            kind: TableKind::Gpt,
            entries,
        };
    }
    PartitionTable {
        kind: TableKind::Mbr,
        entries: mbr
            .iter()
            .filter(|e| e.kind != 0 && e.kind != 0xEE && e.count != 0)
            .filter_map(|e| {
                Some(TableEntry {
                    start: u64::from(e.start).checked_mul(lba)?,
                    size: u64::from(e.count).checked_mul(lba)?,
                })
            })
            .collect(),
    }
}

#[derive(Debug, Clone, Copy)]
struct MbrEntry {
    kind: u8,
    start: u32,
    count: u32,
}

/// Parses the four MBR entries. `None` when the signature is missing, a status byte is
/// invalid, or no entry is in use.
fn parse_mbr(s: &[u8]) -> Option<[MbrEntry; 4]> {
    if !has_signature(s) {
        return None;
    }
    let mut out = [MbrEntry {
        kind: 0,
        start: 0,
        count: 0,
    }; 4];
    for (i, slot) in out.iter_mut().enumerate() {
        let at = 446 + i * 16;
        if !matches!(byte(s, at), 0x00 | 0x80) {
            return None;
        }
        *slot = MbrEntry {
            kind: byte(s, at + 4),
            start: le32(s, at + 8),
            count: le32(s, at + 12),
        };
    }
    out.iter().any(|e| e.kind != 0).then_some(out)
}

fn read_gpt(source: &dyn BlockSource, lba: u64) -> Option<Vec<TableEntry>> {
    let header = read_exact(source, lba, 512)?;
    if header.get(..8) != Some(b"EFI PART") {
        return None;
    }
    let entries_lba = le64(&header, 72);
    let count = u64::from(le32(&header, 80)).min(1024);
    let size = u64::from(le32(&header, 84));
    if !(128..=4096).contains(&size) || size % 8 != 0 {
        return None;
    }
    let total = usize::try_from(count.checked_mul(size)?.min(MIB)).ok()?;
    let table = read_exact(source, entries_lba.checked_mul(lba)?, total)?;
    let step = usize::try_from(size).ok()?;
    Some(
        table
            .chunks_exact(step)
            .filter(|e| e.get(..16).is_some_and(|t| t.iter().any(|b| *b != 0)))
            .filter_map(|e| {
                let first = le64(e, 32);
                let last = le64(e, 40);
                let sectors = last.checked_sub(first)?.checked_add(1)?;
                Some(TableEntry {
                    start: first.checked_mul(lba)?,
                    size: sectors.checked_mul(lba)?,
                })
            })
            .collect(),
    )
}

/// Finds volumes on `source` with the default limits. See [`find_lost_with`].
pub fn find_lost(source: &dyn BlockSource) -> Vec<FoundVolume> {
    find_lost_with(source, &FindOptions::default(), &|| false)
}

/// Finds volumes on `source`, listed or lost, sorted by offset.
///
/// Checks every 512-byte step up to `dense_limit`, every 1 MiB boundary up to `mib_limit`,
/// then one boundary every `sample_step`, plus the byte right after each volume found and the
/// next 1 MiB boundary after it, where a following volume usually starts. On a 128 GB card
/// that is about 9,000 small reads. Unreadable areas are skipped. Read-only.
pub fn find_lost_with(
    source: &dyn BlockSource,
    opts: &FindOptions,
    cancelled: &dyn Fn() -> bool,
) -> Vec<FoundVolume> {
    let len = source.len();
    let mut found: Vec<FoundVolume> = Vec::new();
    let mut backups: BTreeSet<u64> = BTreeSet::new();
    let mut probed: BTreeSet<u64> = BTreeSet::new();

    let mut consider = |offset: u64, sector: &[u8], found: &mut Vec<FoundVolume>| {
        if !has_signature(sector) || backups.contains(&offset) {
            return;
        }
        let Some(v) = probe(source, offset, sector) else {
            return;
        };
        if found
            .iter()
            .any(|f| f.offset == v.offset && f.format == v.format)
        {
            if v.from_backup {
                backups.insert(offset);
            }
            return;
        }
        if let Some(c) = parse_boot_sector(sector)
            && let Some(rel) = c.backup_rel
            && let Some(at) = v.offset.checked_add(rel)
        {
            backups.insert(at);
        }
        found.push(v);
    };

    // Dense: every 512 bytes in the first part, read 1 MiB at a time.
    let dense_end = opts.dense_limit.min(len);
    let mut chunk_at = 0u64;
    while chunk_at < dense_end && !cancelled() {
        let chunk_len = (dense_end - chunk_at).min(MIB);
        if let Ok(n) = usize::try_from(chunk_len)
            && let Some(chunk) = read_exact(source, chunk_at, n)
        {
            for (i, sector) in chunk.as_chunks::<512>().0.iter().enumerate() {
                let offset = chunk_at.saturating_add((i as u64) * 512);
                consider(offset, sector, &mut found);
            }
        }
        chunk_at = chunk_at.saturating_add(chunk_len);
    }

    // Sparse: 1 MiB boundaries, then samples.
    let mut offsets: Vec<u64> = Vec::new();
    let mut at = dense_end.div_ceil(MIB).saturating_mul(MIB);
    while at < opts.mib_limit.min(len) {
        offsets.push(at);
        at = at.saturating_add(MIB);
    }
    let step = opts.sample_step.max(MIB);
    let mut at = opts
        .mib_limit
        .max(dense_end)
        .div_ceil(step)
        .saturating_mul(step);
    while at < len {
        offsets.push(at);
        at = at.saturating_add(step);
    }
    for offset in offsets {
        if cancelled() {
            break;
        }
        probed.insert(offset);
        if let Some(sector) = read_exact(source, offset, 512) {
            consider(offset, &sector, &mut found);
        }
    }

    // Follow-ups: right after each volume, where the next one usually starts.
    let mut i = 0usize;
    while i < found.len() && i < 256 && !cancelled() {
        let end = found.get(i).map_or(0, FoundVolume::end);
        for offset in [end, end.div_ceil(MIB).saturating_mul(MIB)] {
            let in_dense = offset < dense_end;
            if in_dense || offset >= len || !probed.insert(offset) {
                continue;
            }
            if let Some(sector) = read_exact(source, offset, 512) {
                consider(offset, &sector, &mut found);
            }
        }
        i += 1;
    }

    // Drop backup boot sectors that were taken for volumes before their main copy was seen.
    let backup_set = backups;
    found.retain(|v| !(backup_set.contains(&v.offset) && !v.from_backup));

    let table = read_table(source);
    for v in &mut found {
        v.listed = v.offset == 0 || table.entries.iter().any(|e| e.start == v.offset);
    }
    found.sort_by_key(|v| (v.offset, v.format));
    found
}

/// A new first sector that lists one volume, ready to be written after a backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairPlan {
    /// Sector size used for the MBR's sector numbers.
    pub sector_size: u32,
    /// The first sector as it is now. The backup must hold exactly these bytes.
    pub old_sector0: Vec<u8>,
    /// The first sector to write.
    pub new_sector0: Vec<u8>,
    /// The volume the new MBR lists.
    pub volume: FoundVolume,
    /// The MBR partition type byte used.
    pub partition_type: u8,
}

/// Why a repair cannot be planned or applied.
#[derive(Debug, thiserror::Error)]
pub enum RepairError {
    /// Reading or writing failed.
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The first sector could not be read.
    #[error("the first sector could not be read")]
    Unreadable,
    /// The volume starts at byte 0, so an MBR would overwrite its boot sector.
    #[error("the volume starts at the first sector, so it needs no partition table")]
    VolumeAtStart,
    /// The drive has a GPT; writing an MBR would damage it.
    #[error("the drive uses a GUID partition table, which this repair does not change")]
    GptPresent,
    /// The volume does not fit in an MBR entry, or does not line up with sectors.
    #[error("the volume cannot be described by an MBR entry")]
    DoesNotFit,
    /// The volume runs past the end of the drive.
    #[error("the volume runs past the end of the drive")]
    PastEnd,
    /// The backup file is missing or does not hold the current first sector.
    #[error("the backup of the first sector is missing or does not match")]
    BackupMissing,
    /// The first sector changed since the plan was made.
    #[error("the first sector changed since the repair was planned")]
    ChangedSincePlan,
    /// Reading back after the write did not show the new sector.
    #[error("the new first sector did not read back correctly")]
    VerifyFailed,
}

/// Plans an MBR that lists `volume` as its only partition. Read-only.
///
/// The old boot code and disk signature are kept when sector 0 is an MBR; when sector 0 is a
/// stale volume boot sector it is replaced entirely, so the drive is no longer mistaken for a
/// card without a partition table.
pub fn plan_repair(
    source: &dyn BlockSource,
    volume: &FoundVolume,
) -> Result<RepairPlan, RepairError> {
    let sector_size = match source.block_size() {
        0 => 512,
        b => b,
    };
    let ss = u64::from(sector_size);
    let len_bytes = usize::try_from(ss).map_err(|_| RepairError::DoesNotFit)?;
    if !(512..=4096).contains(&ss) {
        return Err(RepairError::DoesNotFit);
    }
    let old = read_exact(source, 0, len_bytes).ok_or(RepairError::Unreadable)?;
    if volume.offset == 0 {
        return Err(RepairError::VolumeAtStart);
    }
    if read_table(source).kind == TableKind::Gpt {
        return Err(RepairError::GptPresent);
    }
    if volume.end() > source.len() {
        return Err(RepairError::PastEnd);
    }
    if !volume.offset.is_multiple_of(ss) || volume.size < ss {
        return Err(RepairError::DoesNotFit);
    }
    let start = u32::try_from(volume.offset / ss).map_err(|_| RepairError::DoesNotFit)?;
    let count = u32::try_from(volume.size / ss).map_err(|_| RepairError::DoesNotFit)?;
    let last = start
        .checked_add(count - 1)
        .ok_or(RepairError::DoesNotFit)?;

    let partition_type = match volume.format {
        VolumeFormat::Fat12 => 0x01,
        VolumeFormat::Fat16 if volume.size < 32 * MIB => 0x04,
        VolumeFormat::Fat16 => 0x06,
        VolumeFormat::Fat32 => 0x0C,
        VolumeFormat::ExFat | VolumeFormat::Ntfs => 0x07,
    };

    let mut new = vec![0u8; len_bytes];
    let old_is_mbr = parse_boot_sector(&old).is_none() && has_signature(&old);
    if old_is_mbr && let (Some(dst), Some(src)) = (new.get_mut(..446), old.get(..446)) {
        dst.copy_from_slice(src);
    }
    let mut entry = [0u8; 16];
    entry[0] = 0x00;
    entry[1..4].copy_from_slice(&lba_to_chs(start));
    entry[4] = partition_type;
    entry[5..8].copy_from_slice(&lba_to_chs(last));
    entry[8..12].copy_from_slice(&start.to_le_bytes());
    entry[12..16].copy_from_slice(&count.to_le_bytes());
    if let Some(dst) = new.get_mut(446..462) {
        dst.copy_from_slice(&entry);
    }
    if let Some(sig) = new.get_mut(510..512) {
        sig.copy_from_slice(&[0x55, 0xAA]);
    }
    Ok(RepairPlan {
        sector_size,
        old_sector0: old,
        new_sector0: new,
        volume: volume.clone(),
        partition_type,
    })
}

/// Cylinder-head-sector address for an MBR entry, using the usual 255 heads and 63 sectors per
/// track. Addresses past cylinder 1023 use the conventional maximum.
fn lba_to_chs(lba: u32) -> [u8; 3] {
    let lba = u64::from(lba);
    let cylinder = lba / (255 * 63);
    if cylinder > 1023 {
        return [0xFE, 0xFF, 0xFF];
    }
    let head = (lba / 63) % 255;
    let sector = lba % 63 + 1;
    [
        head as u8,
        (sector as u8 & 0x3F) | (((cylinder >> 2) as u8) & 0xC0),
        cylinder as u8,
    ]
}

/// Saves the current first sector to `backup_path`. Refuses to overwrite an existing file, so
/// an older backup is never lost.
pub fn write_backup(plan: &RepairPlan, backup_path: &Path) -> io::Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(backup_path)?;
    f.write_all(&plan.old_sector0)?;
    f.sync_all()
}

/// Write access to a raw drive, used only by partition repair.
///
/// Sources are read-only ([`BlockSource`] has no write method). This trait exists so the one
/// write Oopsie ever makes to a drive goes through a separate, explicit path. The app must
/// open the device for writing itself, only after the user has typed a confirmation, and close
/// it straight after [`apply_repair`].
pub trait RawWriter {
    /// Reads up to `buf.len()` bytes at `offset`.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
    /// Writes all of `buf` at `offset`.
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()>;
    /// Makes sure written bytes reach the device.
    fn flush(&mut self) -> io::Result<()>;
}

/// A [`RawWriter`] over a file or device the app opened for writing.
#[derive(Debug)]
pub struct FileWriter(pub std::fs::File);

impl RawWriter for FileWriter {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        crate::source::read_full_at(&self.0, offset, buf)
    }

    #[cfg(unix)]
    fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
        use std::os::unix::fs::FileExt;
        self.0.write_all_at(buf, offset)
    }

    #[cfg(windows)]
    fn write_at(&mut self, offset: u64, mut buf: &[u8]) -> io::Result<()> {
        use std::os::windows::fs::FileExt;
        let mut offset = offset;
        while !buf.is_empty() {
            let n = self.0.seek_write(buf, offset)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            buf = buf.get(n..).unwrap_or(&[]);
            offset = offset.saturating_add(n as u64);
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.sync_all()
    }
}

/// Writes the planned first sector, and nothing else.
///
/// Refuses unless `backup_path` exists and holds exactly the current first sector, and unless
/// the drive's first sector still matches the plan. Reads the sector back afterwards to
/// confirm the write.
pub fn apply_repair(
    writer: &mut dyn RawWriter,
    plan: &RepairPlan,
    backup_path: &Path,
) -> Result<(), RepairError> {
    let len = plan.old_sector0.len();
    if len == 0 || plan.new_sector0.len() != len {
        return Err(RepairError::DoesNotFit);
    }
    match std::fs::read(backup_path) {
        Ok(saved) if saved == plan.old_sector0 => {}
        _ => return Err(RepairError::BackupMissing),
    }
    let mut current = vec![0u8; len];
    if writer.read_at(0, &mut current)? != len || current != plan.old_sector0 {
        return Err(RepairError::ChangedSincePlan);
    }
    writer.write_at(0, &plan.new_sector0)?;
    writer.flush()?;
    let mut check = vec![0u8; len];
    if writer.read_at(0, &mut check)? != len || check != plan.new_sector0 {
        return Err(RepairError::VerifyFailed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use std::sync::atomic::{AtomicU64, Ordering};

    /// An in-memory drive the repair can write to.
    struct MemWriter(Vec<u8>);

    impl RawWriter for MemWriter {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let start = offset as usize;
            let n = buf.len().min(self.0.len().saturating_sub(start));
            buf[..n].copy_from_slice(&self.0[start..start + n]);
            Ok(n)
        }
        fn write_at(&mut self, offset: u64, buf: &[u8]) -> io::Result<()> {
            let start = offset as usize;
            self.0[start..start + buf.len()].copy_from_slice(buf);
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const BPS: usize = 512;

    /// Writes a FAT32 volume of `total` sectors at `at` into `disk`: boot sector, FSInfo,
    /// backup boot sector, both FATs and a root folder holding a volume label.
    fn put_fat32(disk: &mut [u8], at: usize, total: u32, label: &[u8; 11]) {
        let reserved = 32u16;
        let fat_size = 618u32;
        let mut bs = [0u8; 512];
        bs[0..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        bs[3..11].copy_from_slice(b"MSWIN4.1");
        bs[11..13].copy_from_slice(&512u16.to_le_bytes());
        bs[13] = 1;
        bs[14..16].copy_from_slice(&reserved.to_le_bytes());
        bs[16] = 2;
        bs[21] = 0xF8;
        bs[24..26].copy_from_slice(&63u16.to_le_bytes());
        bs[26..28].copy_from_slice(&255u16.to_le_bytes());
        bs[28..32].copy_from_slice(&((at / BPS) as u32).to_le_bytes());
        bs[32..36].copy_from_slice(&total.to_le_bytes());
        bs[36..40].copy_from_slice(&fat_size.to_le_bytes());
        bs[44..48].copy_from_slice(&2u32.to_le_bytes());
        bs[48..50].copy_from_slice(&1u16.to_le_bytes());
        bs[50..52].copy_from_slice(&6u16.to_le_bytes());
        bs[64] = 0x80;
        bs[66] = 0x29;
        bs[67..71].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        bs[71..82].copy_from_slice(b"NO NAME    ");
        bs[82..90].copy_from_slice(b"FAT32   ");
        bs[510] = 0x55;
        bs[511] = 0xAA;
        disk[at..at + 512].copy_from_slice(&bs);
        disk[at + 6 * BPS..at + 7 * BPS].copy_from_slice(&bs);
        for f in 0..2 {
            let fat = at + (reserved as usize + f * fat_size as usize) * BPS;
            disk[fat..fat + 12].copy_from_slice(&[
                0xF8, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF, 0xFF, 0x0F,
            ]);
        }
        let root = at + (reserved as usize + 2 * fat_size as usize) * BPS;
        disk[root..root + 11].copy_from_slice(label);
        disk[root + 11] = 0x08;
    }

    fn put_fat16(disk: &mut [u8], at: usize, total: u16, label: &[u8; 11]) {
        let mut bs = [0u8; 512];
        bs[0..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        bs[11..13].copy_from_slice(&512u16.to_le_bytes());
        bs[13] = 2;
        bs[14..16].copy_from_slice(&1u16.to_le_bytes());
        bs[16] = 2;
        bs[17..19].copy_from_slice(&512u16.to_le_bytes());
        bs[19..21].copy_from_slice(&total.to_le_bytes());
        bs[21] = 0xF8;
        bs[22..24].copy_from_slice(&64u16.to_le_bytes());
        bs[38] = 0x29;
        bs[43..54].copy_from_slice(label);
        bs[54..62].copy_from_slice(b"FAT16   ");
        bs[510] = 0x55;
        bs[511] = 0xAA;
        disk[at..at + 512].copy_from_slice(&bs);
        let fat = at + BPS;
        disk[fat..fat + 4].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF]);
    }

    fn put_exfat(disk: &mut [u8], at: usize, sectors: u64, label: &str) {
        let mut bs = [0u8; 512];
        bs[0..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        bs[3..11].copy_from_slice(b"EXFAT   ");
        bs[64..72].copy_from_slice(&((at / BPS) as u64).to_le_bytes());
        bs[72..80].copy_from_slice(&sectors.to_le_bytes());
        let fat_offset = 128u32;
        let fat_length = 64u32;
        let heap = 256u32;
        let spc_shift = 3u8;
        let clusters = ((sectors as u32) - heap) >> spc_shift;
        bs[80..84].copy_from_slice(&fat_offset.to_le_bytes());
        bs[84..88].copy_from_slice(&fat_length.to_le_bytes());
        bs[88..92].copy_from_slice(&heap.to_le_bytes());
        bs[92..96].copy_from_slice(&clusters.to_le_bytes());
        bs[96..100].copy_from_slice(&4u32.to_le_bytes());
        bs[104..106].copy_from_slice(&0x0100u16.to_le_bytes());
        bs[108] = 9;
        bs[109] = spc_shift;
        bs[110] = 1;
        bs[510] = 0x55;
        bs[511] = 0xAA;
        disk[at..at + 512].copy_from_slice(&bs);
        disk[at + 12 * BPS..at + 13 * BPS].copy_from_slice(&bs);
        let fat = at + fat_offset as usize * BPS;
        disk[fat..fat + 8].copy_from_slice(&[0xF8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let root = at + heap as usize * BPS + 2 * (BPS << spc_shift);
        disk[root] = 0x83;
        let units: Vec<u16> = label.encode_utf16().collect();
        disk[root + 1] = units.len() as u8;
        for (i, u) in units.iter().enumerate() {
            disk[root + 2 + i * 2..root + 4 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
    }

    fn put_ntfs(disk: &mut [u8], at: usize, total_sectors: u64, label: &str) {
        let mut bs = [0u8; 512];
        bs[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
        bs[3..11].copy_from_slice(b"NTFS    ");
        bs[11..13].copy_from_slice(&512u16.to_le_bytes());
        bs[13] = 8;
        bs[21] = 0xF8;
        bs[40..48].copy_from_slice(&total_sectors.to_le_bytes());
        bs[48..56].copy_from_slice(&4u64.to_le_bytes());
        bs[56..64].copy_from_slice(&8u64.to_le_bytes());
        bs[64] = 0xF6; // -10: 1024-byte records
        bs[68] = 1;
        bs[510] = 0x55;
        bs[511] = 0xAA;
        disk[at..at + 512].copy_from_slice(&bs);
        let backup = at + total_sectors as usize * BPS;
        disk[backup..backup + 512].copy_from_slice(&bs);

        let mft = at + 4 * 4096;
        for r in 0..4 {
            let rec = mft + r * 1024;
            disk[rec..rec + 4].copy_from_slice(b"FILE");
            disk[rec + 4..rec + 6].copy_from_slice(&48u16.to_le_bytes());
            disk[rec + 6..rec + 8].copy_from_slice(&3u16.to_le_bytes());
            disk[rec + 20..rec + 22].copy_from_slice(&56u16.to_le_bytes());
            // Update sequence number 0x0001 at the end of each 512-byte stride.
            disk[rec + 48..rec + 50].copy_from_slice(&1u16.to_le_bytes());
            disk[rec + 510..rec + 512].copy_from_slice(&1u16.to_le_bytes());
            disk[rec + 1022..rec + 1024].copy_from_slice(&1u16.to_le_bytes());
            let a = rec + 56;
            if r == 3 {
                let units: Vec<u16> = label.encode_utf16().collect();
                let value_len = units.len() * 2;
                let attr_len = (24 + value_len).div_ceil(8) * 8;
                disk[a..a + 4].copy_from_slice(&0x60u32.to_le_bytes());
                disk[a + 4..a + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
                disk[a + 16..a + 20].copy_from_slice(&(value_len as u32).to_le_bytes());
                disk[a + 20..a + 22].copy_from_slice(&24u16.to_le_bytes());
                for (i, u) in units.iter().enumerate() {
                    disk[a + 24 + i * 2..a + 26 + i * 2].copy_from_slice(&u.to_le_bytes());
                }
                disk[a + attr_len..a + attr_len + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            } else {
                disk[a..a + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            }
        }
    }

    #[test]
    fn finds_fat32_after_mbr_wipe_and_repairs_it() {
        let mut disk = vec![0u8; 48 * MIB as usize];
        put_fat32(&mut disk, MIB as usize, 80_000, b"OOPSIECARD ");
        let src = MemSource(disk.clone());

        let found = find_lost(&src);
        assert_eq!(found.len(), 1, "{found:?}");
        let v = &found[0];
        assert_eq!(v.offset, MIB);
        assert_eq!(v.size, 80_000 * 512);
        assert_eq!(v.format, VolumeFormat::Fat32);
        assert_eq!(v.label.as_deref(), Some("OOPSIECARD"));
        assert_eq!(v.cluster_size, 512);
        assert!(!v.listed);
        assert_eq!(v.backup_agrees, Some(true));
        assert!(v.structure_ok && !v.from_backup);
        assert_eq!(read_table(&src).kind, TableKind::None);

        let plan = plan_repair(&src, v).unwrap();
        assert_eq!(plan.partition_type, 0x0C);
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("sector0.bak");

        // No backup yet: the repair refuses.
        let mut drive = MemWriter(disk.clone());
        assert!(matches!(
            apply_repair(&mut drive, &plan, &backup),
            Err(RepairError::BackupMissing)
        ));
        assert_eq!(drive.0, disk);

        write_backup(&plan, &backup).unwrap();
        assert_eq!(std::fs::read(&backup).unwrap(), disk[..512]);
        // A second backup never overwrites the first.
        assert!(write_backup(&plan, &backup).is_err());

        apply_repair(&mut drive, &plan, &backup).unwrap();
        assert_eq!(drive.0[..512], plan.new_sector0[..]);
        assert_eq!(drive.0[512..], disk[512..], "only sector 0 changes");

        let repaired = MemSource(drive.0.clone());
        let table = read_table(&repaired);
        assert_eq!(table.kind, TableKind::Mbr);
        assert_eq!(
            table.entries,
            vec![TableEntry {
                start: MIB,
                size: 80_000 * 512
            }]
        );
        let again = find_lost(&repaired);
        assert_eq!(again.len(), 1);
        assert!(again[0].listed);
    }

    #[test]
    fn repair_refuses_when_sector0_changed_or_volume_at_start() {
        let mut disk = vec![0u8; 48 * MIB as usize];
        put_fat32(&mut disk, MIB as usize, 80_000, b"CARD       ");
        let src = MemSource(disk.clone());
        let v = find_lost(&src).remove(0);
        let plan = plan_repair(&src, &v).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let backup = dir.path().join("b");
        write_backup(&plan, &backup).unwrap();
        let mut changed = disk.clone();
        changed[0] = 1;
        let mut drive = MemWriter(changed);
        assert!(matches!(
            apply_repair(&mut drive, &plan, &backup),
            Err(RepairError::ChangedSincePlan)
        ));

        // A wrong backup is refused too.
        let wrong = dir.path().join("wrong");
        std::fs::write(&wrong, [7u8; 512]).unwrap();
        let mut drive = MemWriter(disk.clone());
        assert!(matches!(
            apply_repair(&mut drive, &plan, &wrong),
            Err(RepairError::BackupMissing)
        ));

        let mut at_start = v.clone();
        at_start.offset = 0;
        assert!(matches!(
            plan_repair(&src, &at_start),
            Err(RepairError::VolumeAtStart)
        ));
        let mut too_big = v;
        too_big.size = 1 << 40;
        assert!(matches!(
            plan_repair(&src, &too_big),
            Err(RepairError::PastEnd)
        ));
    }

    #[test]
    fn keeps_boot_code_of_an_existing_mbr() {
        let mut disk = vec![0u8; 48 * MIB as usize];
        put_fat32(&mut disk, 2 * MIB as usize, 80_000, b"CARD       ");
        // An MBR whose only entry points at the wrong place.
        disk[0..4].copy_from_slice(&[0xFA, 0x33, 0xC0, 0x8E]);
        disk[440..444].copy_from_slice(&0xCAFE_F00Du32.to_le_bytes());
        disk[446 + 4] = 0x0C;
        disk[446 + 8..446 + 12].copy_from_slice(&63u32.to_le_bytes());
        disk[446 + 12..446 + 16].copy_from_slice(&1000u32.to_le_bytes());
        disk[510] = 0x55;
        disk[511] = 0xAA;
        let src = MemSource(disk.clone());
        let table = read_table(&src);
        assert_eq!(table.kind, TableKind::Mbr);
        let found = find_lost(&src);
        assert_eq!(found.len(), 1);
        assert!(!found[0].listed);
        let plan = plan_repair(&src, &found[0]).unwrap();
        assert_eq!(plan.new_sector0[..446], disk[..446]);
        assert_eq!(le32(&plan.new_sector0, 446 + 8), 4096);
        assert_eq!(plan.new_sector0[462..510], [0u8; 48]);
    }

    #[test]
    fn superfloppy_volume_is_listed() {
        let mut disk = vec![0u8; 8 * MIB as usize];
        put_fat16(&mut disk, 0, 16_000, b"SMALLCARD  ");
        let src = MemSource(disk);
        assert_eq!(read_table(&src).kind, TableKind::Superfloppy);
        let found = find_lost(&src);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].format, VolumeFormat::Fat16);
        assert_eq!(found[0].label.as_deref(), Some("SMALLCARD"));
        assert!(found[0].listed);
        assert_eq!(found[0].backup_agrees, None);
    }

    #[test]
    fn finds_exfat_and_ntfs_with_labels() {
        let mut disk = vec![0u8; 96 * MIB as usize];
        put_exfat(&mut disk, MIB as usize, 40_000, "EOS_DIGITAL");
        put_ntfs(&mut disk, 70 * MIB as usize, 40_000, "Backup");
        let src = MemSource(disk);
        let found = find_lost(&src);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].format, VolumeFormat::ExFat);
        assert_eq!(found[0].offset, MIB);
        assert_eq!(found[0].size, 40_000 * 512);
        assert_eq!(found[0].label.as_deref(), Some("EOS_DIGITAL"));
        assert_eq!(found[0].backup_agrees, Some(true));
        assert!(found[0].structure_ok);
        assert_eq!(found[1].format, VolumeFormat::Ntfs);
        assert_eq!(found[1].offset, 70 * MIB);
        assert_eq!(found[1].size, 40_001 * 512);
        assert_eq!(found[1].label.as_deref(), Some("Backup"));
        assert_eq!(found[1].backup_agrees, Some(true));
        assert_eq!(found[1].cluster_size, 4096);
    }

    #[test]
    fn damaged_main_boot_sector_is_found_through_backup() {
        let mut disk = vec![0u8; 48 * MIB as usize];
        put_fat32(&mut disk, MIB as usize, 80_000, b"CARD       ");
        let main = MIB as usize;
        disk[main..main + 512].fill(0);
        let found = find_lost(&MemSource(disk));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].offset, MIB);
        assert!(found[0].from_backup);
        assert_eq!(found[0].backup_agrees, Some(false));
    }

    #[test]
    fn reads_gpt_entries() {
        let mut disk = vec![0u8; 4 * MIB as usize];
        disk[446 + 4] = 0xEE;
        disk[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        disk[446 + 12..446 + 16].copy_from_slice(&u32::MAX.to_le_bytes());
        disk[510] = 0x55;
        disk[511] = 0xAA;
        let h = 512;
        disk[h..h + 8].copy_from_slice(b"EFI PART");
        disk[h + 72..h + 80].copy_from_slice(&2u64.to_le_bytes());
        disk[h + 80..h + 84].copy_from_slice(&128u32.to_le_bytes());
        disk[h + 84..h + 88].copy_from_slice(&128u32.to_le_bytes());
        let e = 1024;
        disk[e..e + 16].fill(0xAB);
        disk[e + 32..e + 40].copy_from_slice(&2048u64.to_le_bytes());
        disk[e + 40..e + 48].copy_from_slice(&4095u64.to_le_bytes());
        let src = MemSource(disk);
        let table = read_table(&src);
        assert_eq!(table.kind, TableKind::Gpt);
        assert_eq!(
            table.entries,
            vec![TableEntry {
                start: MIB,
                size: MIB
            }]
        );
        let v = FoundVolume {
            offset: MIB,
            size: MIB,
            format: VolumeFormat::Fat16,
            label: None,
            cluster_size: 2048,
            listed: true,
            backup_agrees: None,
            structure_ok: true,
            from_backup: false,
        };
        assert!(matches!(
            plan_repair(&src, &v),
            Err(RepairError::GptPresent)
        ));
    }

    /// A 128 GB source of zeros that counts reads.
    struct HugeZeros {
        reads: AtomicU64,
    }

    impl BlockSource for HugeZeros {
        fn len(&self) -> u64 {
            128 * 1000 * 1000 * 1000
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let n = (self.len().saturating_sub(offset)).min(buf.len() as u64) as usize;
            buf[..n].fill(0);
            Ok(n)
        }
        fn describe(&self) -> String {
            "zeros".into()
        }
    }

    #[test]
    fn scan_of_128_gb_is_bounded() {
        let src = HugeZeros {
            reads: AtomicU64::new(0),
        };
        let start = std::time::Instant::now();
        assert!(find_lost(&src).is_empty());
        let reads = src.reads.load(Ordering::Relaxed);
        assert!(reads < 10_000, "{reads} reads");
        assert!(start.elapsed() < std::time::Duration::from_secs(20));
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
    }

    #[test]
    fn fuzz_random_bytes_never_panic() {
        let mut rng = Rng(0x0005_EED5);
        let headers: [&[u8]; 4] = [b"EXFAT   ", b"NTFS    ", b"MSWIN4.1", b"EFI PART"];
        for round in 0..6 {
            let mut disk: Vec<u8> = (0..(8 * MIB as usize)).map(|_| rng.next() as u8).collect();
            // Plant many plausible-looking boot sectors with random fields.
            for _ in 0..400 {
                let at = (rng.next() % (8 * 2048 - 1)) as usize * 512;
                let s = &mut disk[at..at + 512];
                s[0] = 0xEB;
                s[2] = 0x90;
                let h = headers[(rng.next() % 4) as usize];
                s[3..11].copy_from_slice(h);
                if rng.next().is_multiple_of(2) {
                    s[11..64].fill(0);
                    s[11] = 0;
                    s[12] = 2;
                    s[13] = 1 << (rng.next() % 8);
                    s[16] = 1 + (rng.next() % 2) as u8;
                    s[21] = 0xF8;
                }
                s[108] = 9 + (rng.next() % 4) as u8;
                s[510] = 0x55;
                s[511] = 0xAA;
            }
            if round % 2 == 0 {
                disk[510] = 0x55;
                disk[511] = 0xAA;
                disk[446 + 4] = 0xEE;
                disk[512..520].copy_from_slice(b"EFI PART");
            }
            let src = MemSource(disk);
            let found = find_lost(&src);
            for v in &found {
                let _ = plan_repair(&src, v);
            }
            let _ = read_table(&src);
        }
        // Every boot-sector parser on fully random sectors.
        for _ in 0..20_000 {
            let mut s: Vec<u8> = (0..512).map(|_| rng.next() as u8).collect();
            s[510] = 0x55;
            s[511] = 0xAA;
            let _ = parse_boot_sector(&s);
            let _ = parse_mbr(&s);
            let mut rec = s.clone();
            let _ = apply_fixups(&mut rec, 512);
        }
    }
}
