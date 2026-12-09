//! Finds the volumes on a source: a whole-disk file system (most camera cards and plain disk
//! images), or the partitions of an MBR or GPT partition table.

use super::{byte, le32, le64, read_exact_at};
use crate::source::BlockSource;
use std::io;

/// A file system format this module can read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FsKind {
    Fat,
    Exfat,
    Ntfs,
}

/// A volume found on the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Volume {
    pub kind: FsKind,
    /// Byte offset of the volume on the source.
    pub offset: u64,
    /// Byte offset of the boot sector to use: the volume's first sector, or a backup copy
    /// when the first one is damaged.
    pub boot_at: u64,
}

/// The most partitions looked at.
const MAX_PARTITIONS: usize = 256;
/// The most logical partitions followed in an extended partition chain.
const MAX_LOGICAL: usize = 128;

/// Recognises the boot sector of a supported file system.
pub(crate) fn probe(sector: &[u8], offset: u64) -> Option<FsKind> {
    if super::ntfs::parse_boot(sector, offset).is_some() {
        Some(FsKind::Ntfs)
    } else if super::exfat::parse_boot(sector, offset).is_some() {
        Some(FsKind::Exfat)
    } else if super::fat::parse_boot(sector, offset).is_some() {
        Some(FsKind::Fat)
    } else {
        None
    }
}

/// Lists the volumes on `source`. Fails only when the first sector cannot be read.
pub(crate) fn find_volumes(source: &dyn BlockSource) -> io::Result<Vec<Volume>> {
    let mut first = [0u8; 512];
    let n = source.read_at(0, &mut first)?;
    if n < first.len() {
        return Ok(Vec::new());
    }
    if let Some(kind) = probe(&first, 0) {
        return Ok(vec![Volume {
            kind,
            offset: 0,
            boot_at: 0,
        }]);
    }
    let mut spans = gpt_partitions(source);
    if spans.is_empty() {
        spans = mbr_partitions(source, &first);
    }
    let mut volumes: Vec<Volume> = Vec::new();
    for (start, len) in spans.into_iter().take(MAX_PARTITIONS) {
        if let Some(v) = probe_partition(source, start, len)
            && !volumes.iter().any(|known| known.offset == v.offset)
        {
            volumes.push(v);
        }
    }
    Ok(volumes)
}

/// Looks for a file system at the start of a partition, then at the backup boot sectors
/// FAT32 (sector 6) and NTFS (the last sector) keep, for when the first sector is damaged.
fn probe_partition(source: &dyn BlockSource, start: u64, len: u64) -> Option<Volume> {
    let mut sector = [0u8; 512];
    if read_exact_at(source, start, &mut sector)
        && let Some(kind) = probe(&sector, start)
    {
        return Some(Volume {
            kind,
            offset: start,
            boot_at: start,
        });
    }
    if let Some(at) = start.checked_add(6 * 512)
        && read_exact_at(source, at, &mut sector)
        && super::fat::parse_boot(&sector, start).is_some_and(|g| g.is_fat32())
    {
        return Some(Volume {
            kind: FsKind::Fat,
            offset: start,
            boot_at: at,
        });
    }
    if let Some(at) = start.checked_add(len).and_then(|end| end.checked_sub(512))
        && at > start
        && read_exact_at(source, at, &mut sector)
        && super::ntfs::parse_boot(&sector, start).is_some()
    {
        return Some(Volume {
            kind: FsKind::Ntfs,
            offset: start,
            boot_at: at,
        });
    }
    None
}

/// Partitions from a GPT, as `(byte offset, byte length)`. Tries 512 and 4096-byte blocks.
fn gpt_partitions(source: &dyn BlockSource) -> Vec<(u64, u64)> {
    for block in [512u64, 4096] {
        let mut header = [0u8; 512];
        if !read_exact_at(source, block, &mut header) || header.get(0..8) != Some(b"EFI PART") {
            continue;
        }
        let entries_lba = le64(&header, 72);
        let count = usize::try_from(le32(&header, 80)).unwrap_or(0).min(1024);
        let size = usize::try_from(le32(&header, 84)).unwrap_or(0);
        if !(128..=4096).contains(&size) || size % 8 != 0 {
            continue;
        }
        let Some(at) = entries_lba.checked_mul(block) else {
            continue;
        };
        let table = super::read_lossy(source, at, count * size);
        let mut out = Vec::new();
        for e in table.chunks_exact(size) {
            if e.get(0..16).is_none_or(|g| g.iter().all(|&x| x == 0)) {
                continue;
            }
            let first = le64(e, 32);
            let last = le64(e, 40);
            if last < first {
                continue;
            }
            let (Some(start), Some(len)) = (
                first.checked_mul(block),
                (last - first)
                    .checked_add(1)
                    .and_then(|n| n.checked_mul(block)),
            ) else {
                continue;
            };
            out.push((start, len));
        }
        return out;
    }
    Vec::new()
}

/// Partitions from an MBR, logical ones in an extended partition included.
fn mbr_partitions(source: &dyn BlockSource, mbr: &[u8]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let Some(entries) = mbr_entries(mbr) else {
        return out;
    };
    for (kind, start, len) in entries {
        if matches!(kind, 0x05 | 0x0F | 0x85) {
            logical_partitions(source, start, &mut out);
        } else if kind != 0xEE {
            push_span(&mut out, start, len);
        }
    }
    out
}

/// The four entries of an MBR or extended boot record as `(type, first sector, sectors)`.
/// `None` when the sector is not a partition table.
fn mbr_entries(sector: &[u8]) -> Option<Vec<(u8, u64, u64)>> {
    if byte(sector, 510) != 0x55 || byte(sector, 511) != 0xAA {
        return None;
    }
    let mut out = Vec::new();
    for i in 0..4 {
        let e = sector.get(446 + i * 16..462 + i * 16)?;
        let status = byte(e, 0);
        if status != 0 && status != 0x80 {
            return None;
        }
        let kind = byte(e, 4);
        let start = u64::from(le32(e, 8));
        let len = u64::from(le32(e, 12));
        if kind != 0 && start != 0 && len != 0 {
            out.push((kind, start, len));
        }
    }
    Some(out)
}

/// Follows an extended partition's chain of boot records.
fn logical_partitions(source: &dyn BlockSource, ext_start: u64, out: &mut Vec<(u64, u64)>) {
    let mut next = ext_start;
    let mut sector = [0u8; 512];
    for _ in 0..MAX_LOGICAL {
        let Some(at) = next.checked_mul(512) else {
            return;
        };
        if !read_exact_at(source, at, &mut sector) {
            return;
        }
        let Some(entries) = mbr_entries(&sector) else {
            return;
        };
        let mut link = None;
        for (kind, start, len) in entries {
            if matches!(kind, 0x05 | 0x0F | 0x85) {
                link = ext_start.checked_add(start);
            } else if let Some(abs) = next.checked_add(start) {
                push_span(out, abs, len);
            }
        }
        match link {
            Some(l) if l > next => next = l,
            _ => return,
        }
    }
}

fn push_span(out: &mut Vec<(u64, u64)>, start_sector: u64, sectors: u64) {
    if let (Some(start), Some(len)) = (start_sector.checked_mul(512), sectors.checked_mul(512)) {
        out.push((start, len));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn empty_and_tiny_sources_have_no_volumes() {
        assert!(find_volumes(&MemSource(Vec::new())).unwrap().is_empty());
        assert!(find_volumes(&MemSource(vec![0; 100])).unwrap().is_empty());
        assert!(find_volumes(&MemSource(vec![0; 4096])).unwrap().is_empty());
    }

    #[test]
    fn mbr_entries_reject_boot_code_garbage() {
        let mut s = [0u8; 512];
        s[510] = 0x55;
        s[511] = 0xAA;
        s[446] = 0x12; // not a valid status byte
        assert!(mbr_entries(&s).is_none());
        s[446] = 0x80;
        s[450] = 0x0C;
        s[454..458].copy_from_slice(&2048u32.to_le_bytes());
        s[458..462].copy_from_slice(&1000u32.to_le_bytes());
        assert_eq!(mbr_entries(&s), Some(vec![(0x0C, 2048, 1000)]));
    }

    #[test]
    fn extended_chains_stop_on_loops() {
        // An EBR whose link points back at itself.
        let mut img = vec![0u8; 4096];
        let ebr = &mut img[512..1024];
        ebr[510] = 0x55;
        ebr[511] = 0xAA;
        ebr[446 + 4] = 0x05;
        ebr[446 + 8..446 + 12].copy_from_slice(&0u32.to_le_bytes());
        ebr[446 + 12..446 + 16].copy_from_slice(&1u32.to_le_bytes());
        let mut out = Vec::new();
        logical_partitions(&MemSource(img), 1, &mut out);
        assert!(out.is_empty());
    }
}
