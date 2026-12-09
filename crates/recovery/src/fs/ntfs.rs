//! NTFS: reads every record of the master file table (MFT), in use or not, and reports the
//! files they describe with their names, folders and data runs.
//!
//! Records are parsed by hand because deleted (not-in-use) records have to be read too, and
//! because data stored inside a record (resident data) is reported as runs pointing at the
//! record on disk, which needs the record's update-sequence fixups.
//!
//! Not handled: compressed and encrypted files (skipped), and an MFT so fragmented that its
//! own extents spill into extension records (only the extents in record 0 are followed).

use super::{
    FileRec, Scan, VolumeInfo, byte, clean_name, clip_runs, filetime, join, le16, le32, le64,
    partly_damaged, push_run, read_exact_at, read_runs, runs_len,
};
use crate::model::{Origin, Run, Verdict};
use std::collections::HashMap;

/// The most MFT records read.
const MAX_RECORDS: u64 = 1 << 25;
/// The most attributes looked at in one record.
const MAX_ATTRS: usize = 256;
/// The most runs decoded from one run list.
const MAX_RUNS: usize = 65_536;
/// The most extension-record data pieces kept.
const MAX_PIECES: usize = 1 << 20;
/// How deep folder paths are followed.
const MAX_DEPTH: usize = 64;
/// MFT bytes read at a time.
const CHUNK: u64 = 1024 * 1024;
/// The root folder's record number.
const ROOT: u64 = 5;
/// The `$Extend` folder's record number.
const EXTEND: u64 = 11;
/// Records below this are NTFS's own metadata.
const FIRST_USER_RECORD: u64 = 16;

/// The layout of an NTFS volume, from its boot sector.
#[derive(Debug, Clone)]
pub(crate) struct NtfsBoot {
    pub offset: u64,
    pub size: u64,
    pub cluster_size: u64,
    pub mft_lcn: u64,
    pub mirror_lcn: u64,
    pub record_size: u64,
}

/// Parses an NTFS boot sector found at `offset`.
pub(crate) fn parse_boot(b: &[u8], offset: u64) -> Option<NtfsBoot> {
    if b.get(3..11) != Some(b"NTFS    ") || byte(b, 510) != 0x55 || byte(b, 511) != 0xAA {
        return None;
    }
    let bps = u64::from(le16(b, 11));
    if !matches!(bps, 512 | 1024 | 2048 | 4096) {
        return None;
    }
    let raw = byte(b, 13);
    let spc = if raw <= 0x80 {
        u64::from(raw)
    } else {
        1u64.checked_shl(256 - u32::from(raw))?
    };
    if spc == 0 || !spc.is_power_of_two() {
        return None;
    }
    let cluster_size = bps.checked_mul(spc)?;
    if cluster_size > 2 * 1024 * 1024 {
        return None;
    }
    let per_record = byte(b, 64) as i8;
    let record_size = if per_record > 0 {
        u64::try_from(per_record).ok()?.checked_mul(cluster_size)?
    } else {
        1u64.checked_shl(u32::from(per_record.unsigned_abs()))?
    };
    if !(512..=65_536).contains(&record_size) || !record_size.is_power_of_two() {
        return None;
    }
    Some(NtfsBoot {
        offset,
        size: le64(b, 40).checked_mul(bps)?,
        cluster_size,
        mft_lcn: le64(b, 48),
        mirror_lcn: le64(b, 56),
        record_size,
    })
}

/// Undoes the update-sequence fixups of a record in place: the last two bytes of each
/// 512-byte stride hold the sequence number on disk, and the real bytes sit in the update
/// sequence array. Returns the array's offset, or `None` when the record is torn or broken.
pub(crate) fn apply_fixups(rec: &mut [u8]) -> Option<usize> {
    let usa_ofs = usize::from(le16(rec, 4));
    let usa_count = usize::from(le16(rec, 6));
    let strides = rec.len() / 512;
    if strides == 0 || usa_count != strides + 1 || usa_ofs % 2 != 0 {
        return None;
    }
    if usa_ofs.checked_add(usa_count * 2)? > rec.len() {
        return None;
    }
    let usn = le16(rec, usa_ofs);
    for i in 0..strides {
        let pos = i * 512 + 510;
        if le16(rec, pos) != usn {
            return None;
        }
        let real = le16(rec, usa_ofs + 2 * (i + 1)).to_le_bytes();
        rec.get_mut(pos..pos + 2)?.copy_from_slice(&real);
    }
    Some(usa_ofs)
}

/// A run list entry: a cluster number (or `None` for a sparse hole) and a length in clusters.
type Extent = (Option<u64>, u64);

/// Decodes an NTFS run list (mapping pairs). Returns `None` on anything malformed.
pub(crate) fn decode_runs(b: &[u8]) -> Option<Vec<Extent>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut lcn: i64 = 0;
    while out.len() < MAX_RUNS {
        let head = byte(b, pos);
        if head == 0 {
            return Some(out);
        }
        let len_size = usize::from(head & 0x0F);
        let off_size = usize::from(head >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return None;
        }
        pos += 1;
        let len_bytes = b.get(pos..pos.checked_add(len_size)?)?;
        let len = len_bytes
            .iter()
            .rev()
            .fold(0u64, |acc, &x| (acc << 8) | u64::from(x));
        pos += len_size;
        if off_size == 0 {
            out.push((None, len));
            continue;
        }
        let off_bytes = b.get(pos..pos.checked_add(off_size)?)?;
        let negative = off_bytes.last().is_some_and(|&x| x & 0x80 != 0);
        let mut raw = if negative { u64::MAX } else { 0 };
        for &x in off_bytes.iter().rev() {
            raw = (raw << 8) | u64::from(x);
        }
        pos += off_size;
        lcn = lcn.checked_add(raw as i64)?;
        out.push((Some(u64::try_from(lcn).ok()?), len));
    }
    None
}

/// One piece of a non-resident `$DATA` attribute: its first virtual cluster and its runs.
#[derive(Debug, Clone)]
struct Piece {
    start_vcn: u64,
    extents: Vec<Extent>,
}

/// What one MFT record says, as far as recovery cares.
#[derive(Debug, Default)]
struct RecInfo {
    in_use: bool,
    is_dir: bool,
    seq: u16,
    /// The base record when this is an extension record, else 0.
    base: u64,
    /// Best name, its parent record and the parent's sequence number.
    name: Option<(String, u64, u16)>,
    name_space: u8,
    modified: Option<u64>,
    name_modified: Option<u64>,
    /// The unnamed `$DATA` attribute's size, if this record holds its first piece.
    data_size: Option<u64>,
    /// Resident data: offset and length within the record.
    resident: Option<(usize, usize)>,
    /// Non-resident pieces of the unnamed `$DATA` attribute held in this record.
    pieces: Vec<Piece>,
    /// True when the data is compressed or encrypted, so runs would not give its bytes.
    unreadable: bool,
    /// `$VOLUME_NAME`, for record 3.
    volume_name: Option<String>,
}

/// Name spaces in order of preference: Win32, Win32 and DOS, POSIX, DOS.
fn name_rank(space: u8) -> u8 {
    match space {
        1 | 3 => 3,
        0 => 2,
        _ => 1,
    }
}

/// Parses a record whose fixups were applied.
fn parse_record(rec: &[u8]) -> Option<RecInfo> {
    if rec.get(0..4) != Some(b"FILE") {
        return None;
    }
    let flags = le16(rec, 22);
    let used = usize::try_from(le32(rec, 24)).ok()?.min(rec.len());
    let mut info = RecInfo {
        in_use: flags & 0x01 != 0,
        is_dir: flags & 0x02 != 0,
        seq: le16(rec, 16),
        base: le64(rec, 32) & 0xFFFF_FFFF_FFFF,
        ..RecInfo::default()
    };
    let mut pos = usize::from(le16(rec, 20));
    for _ in 0..MAX_ATTRS {
        let kind = le32(rec, pos);
        if kind == 0xFFFF_FFFF || kind == 0 {
            break;
        }
        let len = usize::try_from(le32(rec, pos + 4)).ok()?;
        let end = pos.checked_add(len)?;
        if len < 24 || end > used {
            break;
        }
        let attr = rec.get(pos..end)?;
        let non_resident = byte(attr, 8) != 0;
        let named = byte(attr, 9) != 0;
        let resident_value = || -> Option<(usize, &[u8])> {
            let vlen = usize::try_from(le32(attr, 16)).ok()?;
            let voff = usize::from(le16(attr, 20));
            let v = attr.get(voff..voff.checked_add(vlen)?)?;
            Some((pos + voff, v))
        };
        match kind {
            0x10 if !non_resident => {
                if let Some((_, v)) = resident_value() {
                    info.modified = Some(le64(v, 8)).filter(|&t| t != 0);
                }
            }
            0x30 if !non_resident => {
                if let Some((_, v)) = resident_value() {
                    read_file_name(v, &mut info);
                }
            }
            0x60 if !non_resident => {
                if let Some((_, v)) = resident_value() {
                    let units = v.as_chunks::<2>().0.iter().map(|c| le16(c, 0));
                    info.volume_name =
                        Some(super::utf16_until_nul(units)).filter(|s| !s.is_empty());
                }
            }
            0x80 if !named => {
                let attr_flags = le16(attr, 12);
                if attr_flags & 0x00FF != 0 || attr_flags & 0x4000 != 0 {
                    info.unreadable = true;
                }
                if non_resident {
                    let start_vcn = le64(attr, 16);
                    if start_vcn == 0 {
                        info.data_size = Some(le64(attr, 48));
                    }
                    let runs_at = usize::from(le16(attr, 32));
                    if let Some(extents) = attr.get(runs_at..).and_then(decode_runs) {
                        info.pieces.push(Piece { start_vcn, extents });
                    }
                } else if let Some((at, v)) = resident_value() {
                    info.data_size = Some(v.len() as u64);
                    info.resident = Some((at, v.len()));
                }
            }
            _ => {}
        }
        pos = end;
    }
    Some(info)
}

fn read_file_name(v: &[u8], info: &mut RecInfo) {
    let parent = le64(v, 0);
    let len = usize::from(byte(v, 64));
    let space = byte(v, 65);
    let Some(raw) = v.get(66..66 + len * 2) else {
        return;
    };
    let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| le16(c, 0)).collect();
    let Some(name) = clean_name(&String::from_utf16_lossy(&units)) else {
        return;
    };
    if info.name.is_none() || name_rank(space) > name_rank(info.name_space) {
        info.name = Some((name, parent & 0xFFFF_FFFF_FFFF, (parent >> 48) as u16));
        info.name_space = space;
        info.name_modified = Some(le64(v, 16)).filter(|&t| t != 0);
    }
}

/// Byte runs on the source for the stretch `start..start + len` of a stream stored in `runs`.
/// `None` when the runs do not cover it.
fn map_stream(runs: &[Run], start: u64, len: u64) -> Option<Vec<Run>> {
    let end = start.checked_add(len)?;
    let mut out = Vec::new();
    let mut pos = 0u64;
    for run in runs {
        let run_end = pos.checked_add(run.len)?;
        if run_end > start && pos < end {
            let s = start.max(pos);
            let e = end.min(run_end);
            push_run(
                &mut out,
                Run {
                    offset: run.offset.checked_add(s - pos)?,
                    len: e - s,
                },
            );
        }
        pos = run_end;
        if pos >= end {
            break;
        }
    }
    (runs_len(&out) == len).then_some(out)
}

/// Byte runs on the source for resident data at `start..start + len` in a record stored at
/// `record_runs`. The last two bytes of each 512-byte stride are taken from the update
/// sequence array, where NTFS keeps the real values.
fn resident_runs(
    record_runs: &[Run],
    usa_ofs: usize,
    start: usize,
    len: usize,
) -> Option<Vec<Run>> {
    let mut out = Vec::new();
    let end = start.checked_add(len)?;
    let mut pos = start;
    while pos < end {
        let stride = pos / 512;
        let fix = stride * 512 + 510;
        let (from, to) = if pos < fix {
            let seg_end = end.min(fix);
            let piece = (pos, seg_end);
            pos = seg_end;
            piece
        } else {
            let seg_end = end.min(stride * 512 + 512);
            let src = usa_ofs + 2 * (stride + 1) + (pos - fix);
            let piece = (src, src + (seg_end - pos));
            pos = seg_end;
            piece
        };
        for run in map_stream(record_runs, from as u64, (to - from) as u64)? {
            push_run(&mut out, run);
        }
    }
    Some(out)
}

/// Converts run list extents to byte runs on the source. Sparse holes are skipped; the flag
/// is false when one was.
fn extents_to_runs(boot: &NtfsBoot, extents: &[Extent], out: &mut Vec<Run>) -> Option<bool> {
    let mut complete = true;
    for &(lcn, len) in extents {
        let Some(lcn) = lcn else {
            complete = false;
            continue;
        };
        let offset = lcn
            .checked_mul(boot.cluster_size)?
            .checked_add(boot.offset)?;
        let len = len.checked_mul(boot.cluster_size)?;
        push_run(out, Run { offset, len });
    }
    Some(complete)
}

/// A folder in the MFT, for building paths.
struct DirInfo {
    name: String,
    parent: u64,
    parent_seq: u16,
    seq: u16,
    in_use: bool,
}

/// The MFT as a stream on the source.
struct Mft {
    runs: Vec<Run>,
    records: u64,
    record_size: u64,
}

impl Mft {
    /// Reads MFT record 0 (or its mirror) and works out where the MFT lives.
    fn locate(source: &dyn crate::source::BlockSource, boot: &NtfsBoot) -> Option<Self> {
        for lcn in [boot.mft_lcn, boot.mirror_lcn] {
            let Some(at) = lcn
                .checked_mul(boot.cluster_size)
                .and_then(|o| o.checked_add(boot.offset))
            else {
                continue;
            };
            let mut rec = vec![0u8; usize::try_from(boot.record_size).ok()?];
            if !read_exact_at(source, at, &mut rec) || apply_fixups(&mut rec).is_none() {
                continue;
            }
            let Some(info) = parse_record(&rec) else {
                continue;
            };
            let Some(size) = info.data_size else { continue };
            let mut pieces = info.pieces;
            pieces.sort_by_key(|p| p.start_vcn);
            let mut runs = Vec::new();
            for piece in &pieces {
                if extents_to_runs(boot, &piece.extents, &mut runs) != Some(true) {
                    runs.clear();
                    break;
                }
            }
            // Never read MFT records past the end of the volume or the source.
            let limit = boot.offset.saturating_add(boot.size).min(source.len());
            clip_runs(&mut runs, size, limit);
            let covered = runs_len(&runs);
            if covered == 0 {
                continue;
            }
            return Some(Self {
                runs,
                records: (covered / boot.record_size).min(MAX_RECORDS),
                record_size: boot.record_size,
            });
        }
        None
    }

    /// Reads records `first..first + n` into one buffer. Unreadable parts come back as zeros
    /// and fail the signature check later.
    fn read(&self, source: &dyn crate::source::BlockSource, first: u64, n: u64) -> Vec<u8> {
        let start = first.saturating_mul(self.record_size);
        let len = n.saturating_mul(self.record_size);
        let cap = usize::try_from(len).unwrap_or(0);
        match map_stream(&self.runs, start, len) {
            Some(runs) => read_runs(source, &runs, cap),
            None => vec![0u8; cap],
        }
    }
}

/// Builds a folder path for a parent reference, `""` for the root. Folders whose chain breaks
/// (a missing or reused parent) start from `Found folder`.
fn folder_path(
    dirs: &HashMap<u64, DirInfo>,
    memo: &mut HashMap<u64, String>,
    parent: u64,
    parent_seq: u16,
) -> String {
    let seq_ok = |info: &DirInfo, seq: u16| {
        seq == 0 || info.seq == seq || (!info.in_use && info.seq == seq.wrapping_add(1))
    };
    let mut chain: Vec<u64> = Vec::new();
    let mut cur = (parent, parent_seq);
    let mut base = String::from("Found folder");
    for _ in 0..MAX_DEPTH {
        if cur.0 == ROOT {
            base = String::new();
            break;
        }
        let Some(info) = dirs.get(&cur.0) else { break };
        if !seq_ok(info, cur.1) || chain.contains(&cur.0) {
            break;
        }
        if let Some(known) = memo.get(&cur.0) {
            base = known.clone();
            break;
        }
        chain.push(cur.0);
        cur = (info.parent, info.parent_seq);
    }
    let mut path = base;
    for rec in chain.iter().rev() {
        if let Some(info) = dirs.get(rec) {
            path = if path.is_empty() {
                info.name.clone()
            } else {
                join(Some(&path), &info.name)
            };
            memo.insert(*rec, path.clone());
        }
    }
    path
}

/// Reads an NTFS volume at `offset` and reports its files, live and deleted.
pub(crate) fn scan(scan: &mut Scan<'_>, offset: u64, boot_at: u64) -> Option<VolumeInfo> {
    let source = scan.source();
    let mut sector = [0u8; 512];
    if !read_exact_at(source, boot_at, &mut sector) {
        return None;
    }
    let boot = parse_boot(&sector, offset)?;
    let mft = Mft::locate(source, &boot)?;
    let before = scan.emitted();
    let per_chunk = (CHUNK / mft.record_size).max(1);
    let rs = usize::try_from(mft.record_size).ok()?;

    // Pass 1: folders, extension-record data pieces and the volume name.
    let mut dirs: HashMap<u64, DirInfo> = HashMap::new();
    let mut extra: HashMap<u64, Vec<Piece>> = HashMap::new();
    let mut extra_count = 0usize;
    let mut label = None;
    let mut first = 0u64;
    while first < mft.records {
        if scan.stop() {
            break;
        }
        let n = per_chunk.min(mft.records - first);
        let mut chunk = mft.read(source, first, n);
        for (i, rec) in chunk.chunks_exact_mut(rs).enumerate() {
            let index = first + i as u64;
            if apply_fixups(rec).is_none() {
                continue;
            }
            let Some(info) = parse_record(rec) else {
                continue;
            };
            if index == 3 {
                label = info.volume_name.clone();
            }
            if info.base != 0 {
                if !info.pieces.is_empty() && extra_count < MAX_PIECES {
                    extra_count += info.pieces.len();
                    extra.entry(info.base).or_default().extend(info.pieces);
                }
                continue;
            }
            if info.is_dir
                && let Some((name, parent, parent_seq)) = info.name
            {
                dirs.insert(
                    index,
                    DirInfo {
                        name,
                        parent,
                        parent_seq,
                        seq: info.seq,
                        in_use: info.in_use,
                    },
                );
            }
        }
        first += n;
    }

    // Pass 2: files.
    let vol_end = boot.offset.saturating_add(boot.size).min(source.len());
    let mut memo: HashMap<u64, String> = HashMap::new();
    let mut first = FIRST_USER_RECORD.min(mft.records);
    while first < mft.records {
        if scan.stop() {
            break;
        }
        let n = per_chunk.min(mft.records - first);
        let mut chunk = mft.read(source, first, n);
        for (i, rec) in chunk.chunks_exact_mut(rs).enumerate() {
            let index = first + i as u64;
            let Some(usa_ofs) = apply_fixups(rec) else {
                continue;
            };
            let Some(info) = parse_record(rec) else {
                continue;
            };
            if info.base != 0 || info.is_dir || info.unreadable {
                continue;
            }
            let Some((name, parent, parent_seq)) = info.name.clone() else {
                continue;
            };
            if parent == EXTEND || (parent == ROOT && name.starts_with('$')) {
                continue;
            }
            let Some(size) = info.data_size.filter(|&s| s > 0) else {
                continue;
            };
            let (mut runs, mut ok) = if let Some((at, len)) = info.resident {
                let record_runs = map_stream(
                    &mft.runs,
                    index.saturating_mul(mft.record_size),
                    mft.record_size,
                );
                match record_runs.and_then(|r| resident_runs(&r, usa_ofs, at, len)) {
                    Some(runs) => (runs, true),
                    None => continue,
                }
            } else {
                let mut pieces = info.pieces.clone();
                if let Some(more) = extra.get(&index) {
                    pieces.extend(more.iter().cloned());
                }
                pieces.sort_by_key(|p| p.start_vcn);
                let mut runs = Vec::new();
                let mut ok = true;
                let mut vcn = 0u64;
                for piece in &pieces {
                    if piece.start_vcn != vcn {
                        ok = false;
                        break;
                    }
                    match extents_to_runs(&boot, &piece.extents, &mut runs) {
                        Some(complete) => ok &= complete,
                        None => {
                            ok = false;
                            break;
                        }
                    }
                    vcn = piece
                        .extents
                        .iter()
                        .fold(vcn, |acc, (_, len)| acc.saturating_add(*len));
                }
                (runs, ok)
            };
            let clipped = clip_runs(&mut runs, size, vol_end);
            ok &= !clipped && runs_len(&runs) == size;
            let path = folder_path(&dirs, &mut memo, parent, parent_seq);
            let rec = FileRec {
                name,
                folder: (!path.is_empty()).then_some(path),
                size,
                runs,
                origin: Origin::FileSystem,
                deleted: !info.in_use,
                modified: info.modified.or(info.name_modified).and_then(filetime),
                verdict: if ok {
                    Verdict::NotChecked
                } else {
                    partly_damaged()
                },
            };
            if info.in_use {
                scan.emit_live(rec);
            } else {
                scan.defer_deleted(rec);
            }
        }
        first += n;
    }
    scan.flush_deferred();
    Some(VolumeInfo {
        format: "NTFS".to_string(),
        offset,
        size: boot.size,
        cluster_size: u32::try_from(boot.cluster_size).unwrap_or(u32::MAX),
        label,
        files: scan.emitted().saturating_sub(before),
        orphan_files: 0,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Expected files: name, folder, deleted, content.
    pub(crate) type Expect = Vec<(&'static str, Option<&'static str>, bool, Vec<u8>)>;

    pub(crate) const CS: usize = 4096;
    pub(crate) const RS: usize = 1024;
    const MFT_LCN: usize = 4;
    const MFT_RECORDS: usize = 64;

    fn resident(kind: u32, value: &[u8]) -> Vec<u8> {
        let len = (24 + value.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&kind.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[16..20].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[20..22].copy_from_slice(&24u16.to_le_bytes());
        a[24..24 + value.len()].copy_from_slice(value);
        a
    }

    fn runlist(extents: &[(i64, u16)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut prev = 0i64;
        for &(lcn, len) in extents {
            out.push(0x42);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&((lcn - prev) as i32).to_le_bytes());
            prev = lcn;
        }
        out.push(0);
        out
    }

    fn non_resident(extents: &[(i64, u16)], size: u64) -> Vec<u8> {
        let runs = runlist(extents);
        let clusters: u64 = extents.iter().map(|e| u64::from(e.1)).sum();
        let len = (64 + runs.len()).div_ceil(8) * 8;
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&0x80u32.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[24..32].copy_from_slice(&clusters.saturating_sub(1).to_le_bytes());
        a[32..34].copy_from_slice(&64u16.to_le_bytes());
        a[40..48].copy_from_slice(&(clusters * CS as u64).to_le_bytes());
        a[48..56].copy_from_slice(&size.to_le_bytes());
        a[56..64].copy_from_slice(&size.to_le_bytes());
        a[64..64 + runs.len()].copy_from_slice(&runs);
        a
    }

    fn file_name(name: &str, parent: u64, parent_seq: u16, space: u8) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut v = vec![0u8; 66 + units.len() * 2];
        v[0..8].copy_from_slice(&(parent | (u64::from(parent_seq) << 48)).to_le_bytes());
        // Modified 2021-01-01 00:00:00 UTC.
        let t = (1_609_459_200u64 + 11_644_473_600) * 10_000_000;
        v[16..24].copy_from_slice(&t.to_le_bytes());
        v[64] = units.len() as u8;
        v[65] = space;
        for (i, u) in units.iter().enumerate() {
            v[66 + i * 2..68 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        resident(0x30, &v)
    }

    /// A 1 KiB MFT record with fixups applied, as it would be on disk.
    pub(crate) fn record(seq: u16, flags: u16, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; RS];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&48u16.to_le_bytes());
        r[6..8].copy_from_slice(&3u16.to_le_bytes());
        r[16..18].copy_from_slice(&seq.to_le_bytes());
        r[18..20].copy_from_slice(&1u16.to_le_bytes());
        r[20..22].copy_from_slice(&56u16.to_le_bytes());
        r[22..24].copy_from_slice(&flags.to_le_bytes());
        r[28..32].copy_from_slice(&(RS as u32).to_le_bytes());
        let mut pos = 56;
        for a in attrs {
            r[pos..pos + a.len()].copy_from_slice(a);
            pos += a.len();
        }
        r[pos..pos + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        r[24..28].copy_from_slice(&((pos + 8) as u32).to_le_bytes());
        let usn: u16 = 0x0007;
        r[48..50].copy_from_slice(&usn.to_le_bytes());
        for i in 0..2 {
            let p = i * 512 + 510;
            let orig = [r[p], r[p + 1]];
            r[50 + i * 2..52 + i * 2].copy_from_slice(&orig);
            r[p..p + 2].copy_from_slice(&usn.to_le_bytes());
        }
        r
    }

    pub(crate) fn pattern(seed: u8, len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u32).wrapping_mul(31).wrapping_add(u32::from(seed)) as u8)
            .collect()
    }

    /// A small NTFS image: `DCIM/100CANON/IMG_0001.JPG` in two fragments, a deleted resident
    /// file that straddles a fixup, a deleted file in a deleted folder, and a file whose parent
    /// is gone.
    pub(crate) fn image() -> (Vec<u8>, Expect) {
        let mut img = vec![0u8; 256 * CS];
        let b = &mut img[0..512];
        b[0] = 0xEB;
        b[3..11].copy_from_slice(b"NTFS    ");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 8;
        b[40..48].copy_from_slice(&(256u64 * 8).to_le_bytes());
        b[48..56].copy_from_slice(&(MFT_LCN as u64).to_le_bytes());
        b[56..64].copy_from_slice(&2u64.to_le_bytes());
        b[64] = 0xF6; // 2^10 = 1024-byte records
        b[510] = 0x55;
        b[511] = 0xAA;

        let mft_clusters = (MFT_RECORDS * RS / CS) as u16;
        let jpg = pattern(1, 2 * CS + 1000);
        let small = pattern(2, 600);
        let lost = pattern(3, 3000);
        let orphaned = pattern(4, 500);
        let volname: Vec<u8> = "TESTVOL"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();

        let mut records: Vec<(usize, Vec<u8>)> = vec![
            (
                0,
                record(
                    1,
                    1,
                    &[
                        file_name("$MFT", ROOT, 5, 3),
                        non_resident(&[(MFT_LCN as i64, mft_clusters)], (MFT_RECORDS * RS) as u64),
                    ],
                ),
            ),
            (
                3,
                record(
                    3,
                    1,
                    &[file_name("$Volume", ROOT, 5, 3), resident(0x60, &volname)],
                ),
            ),
            (5, record(5, 3, &[file_name(".", ROOT, 5, 3)])),
            (30, record(1, 3, &[file_name("DCIM", ROOT, 5, 3)])),
            (31, record(1, 3, &[file_name("100CANON", 30, 1, 3)])),
            (
                32,
                record(
                    1,
                    1,
                    &[
                        file_name("IMG_0001.JPG", 31, 1, 3),
                        non_resident(&[(40, 2), (100, 1)], jpg.len() as u64),
                    ],
                ),
            ),
            (
                33,
                record(
                    2,
                    0,
                    &[file_name("small.txt", ROOT, 5, 1), resident(0x80, &small)],
                ),
            ),
            (34, record(2, 2, &[file_name("Old", ROOT, 5, 1)])),
            (
                35,
                record(
                    2,
                    0,
                    &[
                        file_name("lost.jpg", 34, 1, 1),
                        non_resident(&[(150, 1)], lost.len() as u64),
                    ],
                ),
            ),
            (
                36,
                record(
                    1,
                    1,
                    &[
                        file_name("orphan.dat", 99, 1, 1),
                        non_resident(&[(160, 1)], orphaned.len() as u64),
                    ],
                ),
            ),
        ];
        for (n, r) in records.drain(..) {
            let at = MFT_LCN * CS + n * RS;
            img[at..at + RS].copy_from_slice(&r);
        }
        img[40 * CS..40 * CS + 2 * CS].copy_from_slice(&jpg[..2 * CS]);
        img[100 * CS..100 * CS + 1000].copy_from_slice(&jpg[2 * CS..]);
        img[150 * CS..150 * CS + lost.len()].copy_from_slice(&lost);
        img[160 * CS..160 * CS + orphaned.len()].copy_from_slice(&orphaned);
        let expect = vec![
            ("IMG_0001.JPG", Some("DCIM/100CANON"), false, jpg),
            ("small.txt", None, true, small),
            ("lost.jpg", Some("Old"), true, lost),
            ("orphan.dat", Some("Found folder"), false, orphaned),
        ];
        (img, expect)
    }

    #[test]
    fn fixups_restore_and_reject_torn_records() {
        let mut r = record(1, 1, &[file_name("x", ROOT, 5, 1)]);
        let mut torn = r.clone();
        assert_eq!(apply_fixups(&mut r), Some(48));
        assert_eq!(&r[510..512], &[0, 0]);
        torn[1022] ^= 0xFF;
        assert_eq!(apply_fixups(&mut torn), None);
    }

    #[test]
    fn run_lists_decode_including_negative_and_sparse() {
        // 0x21: 1-byte length, 2-byte offset. Then a sparse run, then a backwards jump.
        let b = [0x21, 0x10, 0x00, 0x01, 0x01, 0x05, 0x11, 0x04, 0xF0, 0x00];
        let runs = decode_runs(&b).unwrap();
        assert_eq!(
            runs,
            vec![(Some(0x100), 0x10), (None, 5), (Some(0x100 - 16), 4)]
        );
        assert!(decode_runs(&[0x09]).is_none());
        assert!(decode_runs(&[0x11, 0x01, 0x80, 0x00]).is_none()); // negative cluster
    }

    #[test]
    fn resident_runs_take_fixup_bytes_from_the_array() {
        let record_runs = vec![Run {
            offset: 10_000,
            len: 1024,
        }];
        let runs = resident_runs(&record_runs, 48, 500, 20).unwrap();
        assert_eq!(
            runs,
            vec![
                Run {
                    offset: 10_500,
                    len: 10
                },
                Run {
                    offset: 10_050,
                    len: 2
                },
                Run {
                    offset: 10_512,
                    len: 8
                },
            ]
        );
    }

    #[test]
    fn reads_live_and_deleted_files_from_a_built_image() {
        let (img, expect) = image();
        let src = crate::source::MemSource(img.clone());
        let mut found = Vec::new();
        let report = super::super::scan_names(&src, &|| false, &mut |f| found.push(f)).unwrap();
        assert_eq!(report.volumes.len(), 1);
        assert_eq!(report.volumes[0].format, "NTFS");
        assert_eq!(report.volumes[0].label.as_deref(), Some("TESTVOL"));
        for (name, folder, deleted, bytes) in expect {
            let f = found
                .iter()
                .find(|f| f.name == name)
                .unwrap_or_else(|| panic!("{name} not found in {found:?}"));
            assert_eq!(f.folder.as_deref(), folder, "{name}");
            assert_eq!(f.deleted, deleted, "{name}");
            assert_eq!(f.verdict, Verdict::NotChecked, "{name}");
            assert_eq!(f.modified.as_deref(), Some("2021-01-01 00:00:00"));
            let mut got = Vec::new();
            for r in &f.runs {
                got.extend_from_slice(&img[r.offset as usize..r.end() as usize]);
            }
            assert_eq!(got, bytes, "{name}");
        }
        assert!(!found.iter().any(|f| f.name.starts_with('$')));
    }

    #[test]
    fn mangled_images_never_panic() {
        let (img, _) = image();
        super::super::tests::fuzz_scan(&img, MFT_LCN * CS + MFT_RECORDS * RS, 400, 0x7F5);
        // Mangle only the records, so the scan gets past the boot sector every time.
        let mut rng = super::super::tests::XorShift(99);
        for _ in 0..400 {
            let mut m = img.clone();
            for _ in 0..8 {
                let at = MFT_LCN * CS + (rng.next() % (40 * RS as u64)) as usize;
                m[at] = rng.next() as u8;
            }
            let src = crate::source::MemSource(m);
            let report = super::super::scan_names(&src, &|| false, &mut |_| {}).unwrap();
            assert!(report.complete);
        }
    }

    #[test]
    fn backup_boot_sector_is_used_inside_a_partition() {
        let (vol, _) = image();
        let start = 2048 * 512;
        let mut disk = vec![0u8; start + vol.len()];
        disk[start..].copy_from_slice(&vol);
        // Back up the boot sector to the volume's last sector, then wipe the first one.
        let last = disk.len() - 512;
        let boot: Vec<u8> = disk[start..start + 512].to_vec();
        disk[last..].copy_from_slice(&boot);
        disk[start..start + 512].fill(0);
        let mbr = &mut disk[0..512];
        mbr[446 + 4] = 0x07;
        mbr[446 + 8..446 + 12].copy_from_slice(&2048u32.to_le_bytes());
        mbr[446 + 12..446 + 16].copy_from_slice(&((vol.len() / 512) as u32).to_le_bytes());
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        let src = crate::source::MemSource(disk);
        let mut found = Vec::new();
        let report = super::super::scan_names(&src, &|| false, &mut |f| found.push(f)).unwrap();
        assert_eq!(report.volumes.len(), 1);
        assert_eq!(report.volumes[0].offset, start as u64);
        assert!(found.iter().any(|f| f.name == "IMG_0001.JPG"));
    }
}
