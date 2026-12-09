//! exFAT: the boot sector, directory entry sets and the walk that reports live and deleted
//! files.

use super::cluster::{DirEntry, FatTable, Heap, Paged, TableKind};
use super::{
    FileRec, Scan, VolumeInfo, byte, clean_name, clip_runs, dos_datetime, join, le16, le32, le64,
    partly_damaged, read_exact_at, read_runs,
};
use crate::model::{Origin, Run, Verdict};
use std::collections::HashSet;

/// The most bytes read for one directory.
pub(crate) const DIR_CAP: usize = 32 * 1024 * 1024;
/// How deep the folder walk goes.
const MAX_DEPTH: u32 = 64;
/// The most folders walked on one volume.
const MAX_DIRS: usize = 1 << 20;

/// The layout of an exFAT volume, from its boot sector.
#[derive(Debug, Clone)]
pub(crate) struct ExfatGeom {
    pub offset: u64,
    pub size: u64,
    pub cluster_size: u32,
    pub fat_offset: u64,
    pub fat_bytes: u64,
    pub heap_offset: u64,
    pub cluster_count: u32,
    pub root_cluster: u32,
}

impl ExfatGeom {
    /// The heap, with its end clipped to the volume and the source.
    pub fn heap(&self, source_len: u64) -> Heap {
        Heap {
            start: self.heap_offset,
            cluster_size: u64::from(self.cluster_size),
            count: self.cluster_count,
            end: self.offset.saturating_add(self.size).min(source_len),
        }
    }
}

/// Parses an exFAT boot sector found at `offset`.
pub(crate) fn parse_boot(b: &[u8], offset: u64) -> Option<ExfatGeom> {
    if b.get(3..11) != Some(b"EXFAT   ") || byte(b, 510) != 0x55 || byte(b, 511) != 0xAA {
        return None;
    }
    if b.get(11..64).is_none_or(|z| z.iter().any(|&x| x != 0)) {
        return None;
    }
    let bps_shift = u32::from(byte(b, 108));
    let spc_shift = u32::from(byte(b, 109));
    if !(9..=12).contains(&bps_shift) || spc_shift > 25 - bps_shift {
        return None;
    }
    let bps = 1u64 << bps_shift;
    let cluster_size = 1u64 << (bps_shift + spc_shift);
    let fats = byte(b, 110);
    if !(1..=2).contains(&fats) {
        return None;
    }
    let volume_sectors = le64(b, 72);
    let fat_sector = u64::from(le32(b, 80));
    let fat_sectors = u64::from(le32(b, 84));
    let heap_sector = u64::from(le32(b, 88));
    let count = le32(b, 92);
    let root = le32(b, 96);
    if fat_sector < 24 || fat_sectors == 0 || heap_sector < fat_sector || count == 0 {
        return None;
    }
    if count > 0xFFFF_FFF5 || root < 2 || root - 2 >= count {
        return None;
    }
    let sector = |n: u64| n.checked_mul(bps).and_then(|x| x.checked_add(offset));
    Some(ExfatGeom {
        offset,
        size: volume_sectors.checked_mul(bps)?,
        cluster_size: u32::try_from(cluster_size).ok()?,
        fat_offset: sector(fat_sector)?,
        fat_bytes: fat_sectors.checked_mul(bps)?,
        heap_offset: sector(heap_sector)?,
        cluster_count: count,
        root_cluster: root,
    })
}

/// The checksum over a directory entry set, skipping the checksum field itself. Type bytes
/// are taken with the in-use bit set, so a deleted set checks out as it did when live.
pub(crate) fn set_checksum(set: &[u8]) -> u16 {
    let mut sum = 0u16;
    for (i, &b) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        let b = if i % 32 == 0 { b | 0x80 } else { b };
        sum = sum.rotate_right(1).wrapping_add(u16::from(b));
    }
    sum
}

/// Parses the file entry set starting at entry `index` of `buf`. Returns the entry and how
/// many 32-byte entries the set covers, or `None` if no valid set starts there.
pub(crate) fn parse_set(buf: &[u8], index: usize) -> Option<(DirEntry, usize)> {
    let at = index.checked_mul(32)?;
    let first = buf.get(at..at.checked_add(32)?)?;
    let t = byte(first, 0);
    if t & 0x7F != 0x05 {
        return None;
    }
    let deleted = t & 0x80 == 0;
    let secondary = usize::from(byte(first, 1));
    if !(2..=18).contains(&secondary) {
        return None;
    }
    let set = buf.get(at..at.checked_add((secondary + 1) * 32)?)?;
    let stream = set.get(32..64)?;
    if byte(stream, 0) & 0x7F != 0x40 {
        return None;
    }
    let name_len = usize::from(byte(stream, 3));
    let name_entries = name_len.div_ceil(15);
    if name_len == 0 || name_entries > secondary - 1 {
        return None;
    }
    let mut units = Vec::with_capacity(name_len);
    for n in 0..name_entries {
        let e = set.get(64 + n * 32..96 + n * 32)?;
        if byte(e, 0) & 0x7F != 0x41 {
            return None;
        }
        for k in 0..15 {
            if units.len() < name_len {
                units.push(le16(e, 2 + k * 2));
            }
        }
    }
    if set_checksum(set) != le16(first, 2) {
        return None;
    }
    let name = clean_name(&String::from_utf16_lossy(&units))?;
    let ts = le32(first, 12);
    let data_len = le64(stream, 24);
    Some((
        DirEntry {
            name,
            is_dir: le16(first, 4) & 0x10 != 0,
            deleted,
            first_cluster: le32(stream, 20),
            size: data_len,
            modified: dos_datetime((ts >> 16) as u16, (ts & 0xFFFF) as u16, byte(first, 21)),
            no_fat_chain: byte(stream, 1) & 0x02 != 0,
        },
        secondary + 1,
    ))
}

/// What an exFAT directory holds.
#[derive(Debug, Default)]
pub(crate) struct ExDir {
    pub entries: Vec<DirEntry>,
    pub label: Option<String>,
    /// The allocation bitmap's first cluster and length (root directory only).
    pub bitmap: Option<(u32, u64)>,
}

/// Parses the entries of an exFAT directory. Stops at the end-of-directory marker.
pub(crate) fn parse_dir(buf: &[u8]) -> ExDir {
    let mut dir = ExDir::default();
    let count = buf.len() / 32;
    let mut i = 0usize;
    while i < count {
        let at = i * 32;
        let Some(e) = buf.get(at..at + 32) else { break };
        match byte(e, 0) {
            0x00 => break,
            0x81 => {
                if dir.bitmap.is_none() {
                    dir.bitmap = Some((le32(e, 20), le64(e, 24)));
                }
            }
            0x83 => {
                let n = usize::from(byte(e, 1)).min(11);
                let units = (0..n).map(|k| le16(e, 2 + k * 2));
                let label = super::utf16_until_nul(units);
                if !label.is_empty() {
                    dir.label = Some(label);
                }
            }
            0x85 | 0x05 => {
                if let Some((entry, n)) = parse_set(buf, i) {
                    dir.entries.push(entry);
                    i += n;
                    continue;
                }
            }
            _ => {}
        }
        i += 1;
    }
    dir
}

struct Job {
    first: u32,
    /// `None` for the root, whose length comes from its chain.
    len: Option<u64>,
    contiguous: bool,
    path: Option<String>,
    depth: u32,
    deleted: bool,
}

/// Runs for an entry's data: contiguous for deleted entries and `NoFatChain` ones, else the
/// chain. The flag is true when every byte was placed.
fn data_runs(
    heap: &Heap,
    fat: &mut FatTable<'_>,
    entry: &DirEntry,
    deleted: bool,
) -> (Vec<Run>, bool) {
    if deleted || entry.no_fat_chain {
        let (runs, clipped) = heap.contiguous(entry.first_cluster, entry.size);
        (runs, !clipped)
    } else {
        heap.chain(fat, entry.first_cluster, entry.size)
    }
}

/// Walks an exFAT volume at `offset`, reports its files, then runs the orphan-folder search.
pub(crate) fn scan(scan: &mut Scan<'_>, offset: u64) -> Option<VolumeInfo> {
    let source = scan.source();
    let mut boot = [0u8; 512];
    if !read_exact_at(source, offset, &mut boot) {
        return None;
    }
    let geom = parse_boot(&boot, offset)?;
    let heap = geom.heap(source.len());
    let mut fat = FatTable::new(
        source,
        geom.fat_offset,
        geom.fat_bytes,
        TableKind::Exfat,
        heap,
    );
    let before = scan.emitted();
    let mut label = None;
    let mut bitmap_runs = None;
    let mut walked: HashSet<u32> = HashSet::new();
    let mut covered: HashSet<u32> = HashSet::new();
    walked.insert(geom.root_cluster);
    let mut stack = vec![Job {
        first: geom.root_cluster,
        len: None,
        contiguous: false,
        path: None,
        depth: 0,
        deleted: false,
    }];
    while let Some(job) = stack.pop() {
        if scan.stop() {
            break;
        }
        let cap = job.len.map_or(DIR_CAP as u64, |l| l.min(DIR_CAP as u64));
        let runs = if job.contiguous {
            let (runs, _) = heap.contiguous(job.first, cap);
            if job.deleted {
                for i in 0..heap.clusters_for(super::runs_len(&runs)) {
                    if let Some(c) = u32::try_from(i).ok().and_then(|i| job.first.checked_add(i)) {
                        covered.insert(c);
                    }
                }
            }
            runs
        } else {
            heap.chain(&mut fat, job.first, cap).0
        };
        let bytes = read_runs(source, &runs, DIR_CAP);
        let dir = parse_dir(&bytes);
        if job.path.is_none() {
            label = dir.label.clone();
            if let Some((first, len)) = dir.bitmap {
                let (runs, _) = heap.chain(&mut fat, first, len);
                bitmap_runs = Some(runs);
            }
        }
        for entry in dir.entries {
            let deleted = entry.deleted || job.deleted;
            if entry.is_dir {
                if job.depth + 1 >= MAX_DEPTH
                    || entry.size == 0
                    || !heap.valid(entry.first_cluster)
                    || walked.len() >= MAX_DIRS
                    || !walked.insert(entry.first_cluster)
                {
                    continue;
                }
                stack.push(Job {
                    first: entry.first_cluster,
                    len: Some(entry.size),
                    contiguous: deleted || entry.no_fat_chain,
                    path: Some(join(job.path.as_deref(), &entry.name)),
                    depth: job.depth + 1,
                    deleted,
                });
                continue;
            }
            if entry.size == 0 || !heap.valid(entry.first_cluster) {
                continue;
            }
            let (mut runs, ok) = data_runs(&heap, &mut fat, &entry, deleted);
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
    let mut bitmap = bitmap_runs.map(|runs| Paged::new(source, runs));
    super::orphan::scan_exfat(scan, &heap, bitmap.as_mut(), &walked, &covered);
    Some(VolumeInfo {
        format: "exFAT".to_string(),
        offset,
        size: geom.size,
        cluster_size: geom.cluster_size,
        label,
        files,
        orphan_files: scan.emitted().saturating_sub(orphan_before),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Builds an exFAT file entry set: file entry, stream extension and name entries.
    pub(crate) fn entry_set(
        name: &str,
        attrs: u16,
        first_cluster: u32,
        size: u64,
        no_fat_chain: bool,
        deleted: bool,
    ) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let name_entries = units.len().div_ceil(15);
        let secondary = 1 + name_entries;
        let mut set = vec![0u8; (secondary + 1) * 32];
        set[0] = 0x85;
        set[1] = secondary as u8;
        set[4..6].copy_from_slice(&attrs.to_le_bytes());
        // Modified 2023-07-04 10:20:30.
        let date: u32 = ((2023 - 1980) << 9) | (7 << 5) | 4;
        let time: u32 = (10 << 11) | (20 << 5) | 15;
        set[12..16].copy_from_slice(&((date << 16) | time).to_le_bytes());
        set[32] = 0xC0;
        set[33] = 0x01 | if no_fat_chain { 0x02 } else { 0 };
        set[35] = units.len() as u8;
        set[40..48].copy_from_slice(&size.to_le_bytes());
        set[52..56].copy_from_slice(&first_cluster.to_le_bytes());
        set[56..64].copy_from_slice(&size.to_le_bytes());
        for n in 0..name_entries {
            let at = 64 + n * 32;
            set[at] = 0xC1;
            for k in 0..15 {
                if let Some(u) = units.get(n * 15 + k) {
                    set[at + 2 + k * 2..at + 4 + k * 2].copy_from_slice(&u.to_le_bytes());
                }
            }
        }
        let sum = set_checksum(&set);
        set[2..4].copy_from_slice(&sum.to_le_bytes());
        if deleted {
            for e in set.as_chunks_mut::<32>().0 {
                e[0] &= 0x7F;
            }
        }
        set
    }

    #[test]
    fn entry_sets_live_and_deleted() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&entry_set(
            "A rather long photo name.CR3",
            0x20,
            7,
            5000,
            true,
            false,
        ));
        buf.extend_from_slice(&entry_set("gone.jpg", 0x20, 20, 100, false, true));
        buf.extend_from_slice(&entry_set("Folder", 0x10, 30, 4096, true, true));
        // A corrupted set (bad checksum) is skipped.
        let mut bad = entry_set("bad.jpg", 0x20, 40, 1, false, false);
        bad[70] ^= 0xFF;
        buf.extend_from_slice(&bad);
        buf.extend_from_slice(&[0u8; 32]);
        buf.extend_from_slice(&entry_set("after.jpg", 0x20, 50, 1, false, false));
        let dir = parse_dir(&buf);
        let got: Vec<_> = dir
            .entries
            .iter()
            .map(|e| {
                (
                    e.name.as_str(),
                    e.deleted,
                    e.is_dir,
                    e.first_cluster,
                    e.size,
                    e.no_fat_chain,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("A rather long photo name.CR3", false, false, 7, 5000, true),
                ("gone.jpg", true, false, 20, 100, false),
                ("Folder", true, true, 30, 4096, true),
            ]
        );
        assert_eq!(
            dir.entries[0].modified.as_deref(),
            Some("2023-07-04 10:20:30")
        );
    }

    #[test]
    fn sets_that_run_off_the_buffer_are_rejected() {
        let set = entry_set("x.jpg", 0x20, 7, 1, false, false);
        assert!(parse_set(&set[..64], 0).is_none());
        assert!(parse_set(&set, 0).is_some());
        assert!(parse_set(&set, usize::MAX).is_none());
    }

    const CS: usize = 4096;
    const FAT_AT: usize = 32 * 512;
    const HEAP_AT: usize = 64 * 512;
    const ROOT: u32 = 4;

    fn cluster_at(c: u32) -> usize {
        HEAP_AT + (c as usize - 2) * CS
    }

    fn put(img: &mut [u8], at: usize, bytes: &[u8]) {
        img[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn set_fat(img: &mut [u8], c: u32, v: u32) {
        put(img, FAT_AT + c as usize * 4, &v.to_le_bytes());
    }

    /// Writes a fresh root directory, FAT and bitmap, as a format would.
    fn write_system_area(img: &mut [u8], used: &[u32]) {
        img[FAT_AT..HEAP_AT].fill(0);
        set_fat(img, 0, 0xFFFF_FFF8);
        set_fat(img, 1, 0xFFFF_FFFF);
        for c in [2, 3, ROOT] {
            set_fat(img, c, 0xFFFF_FFFF);
        }
        let bitmap = cluster_at(2);
        img[bitmap..bitmap + CS].fill(0);
        for &c in used {
            let i = (c - 2) as usize;
            img[bitmap + i / 8] |= 1 << (i % 8);
        }
        let root = cluster_at(ROOT);
        img[root..root + CS].fill(0);
        let mut label = [0u8; 32];
        label[0] = 0x83;
        label[1] = 4;
        for (i, u) in "CARD".encode_utf16().enumerate() {
            label[2 + i * 2..4 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        put(img, root, &label);
        let mut bm = [0u8; 32];
        bm[0] = 0x81;
        bm[20..24].copy_from_slice(&2u32.to_le_bytes());
        bm[24..32].copy_from_slice(&63u64.to_le_bytes());
        put(img, root + 32, &bm);
        let mut up = [0u8; 32];
        up[0] = 0x82;
        up[20..24].copy_from_slice(&3u32.to_le_bytes());
        put(img, root + 64, &up);
    }

    use super::super::ntfs::tests::Expect;

    /// A 2 MiB exFAT image with nested folders, a fragmented file, a deleted file and a
    /// deleted folder.
    pub(crate) fn image() -> (Vec<u8>, Expect) {
        let pattern = super::super::ntfs::tests::pattern;
        let mut img = vec![0u8; 4096 * 512];
        img[0] = 0xEB;
        img[1] = 0x76;
        img[2] = 0x90;
        put(&mut img, 3, b"EXFAT   ");
        put(&mut img, 72, &4096u64.to_le_bytes());
        put(&mut img, 80, &32u32.to_le_bytes());
        put(&mut img, 84, &8u32.to_le_bytes());
        put(&mut img, 88, &64u32.to_le_bytes());
        put(&mut img, 92, &504u32.to_le_bytes());
        put(&mut img, 96, &ROOT.to_le_bytes());
        put(&mut img, 104, &0x0100u16.to_le_bytes());
        img[108] = 9;
        img[109] = 3;
        img[110] = 1;
        img[510] = 0x55;
        img[511] = 0xAA;
        write_system_area(&mut img, &[2, 3, 4, 5, 6, 7, 8, 9, 10, 12]);

        let jpg = pattern(1, 10_000);
        let frag = pattern(2, 6000);
        let gone = pattern(3, 5000);
        let x = pattern(4, 100);

        let root = cluster_at(ROOT);
        let mut at = root + 96;
        for set in [
            entry_set("DCIM", 0x10, 5, CS as u64, true, false),
            entry_set("frag.bin", 0x20, 10, frag.len() as u64, false, false),
            entry_set("Old", 0x10, 30, CS as u64, true, true),
        ] {
            put(&mut img, at, &set);
            at += set.len();
        }
        put(
            &mut img,
            cluster_at(5),
            &entry_set("100CANON", 0x10, 6, CS as u64, true, false),
        );
        let mut at = cluster_at(6);
        for set in [
            entry_set("IMG_0001.JPG", 0x20, 7, jpg.len() as u64, true, false),
            entry_set("IMG_0002.JPG", 0x20, 20, gone.len() as u64, false, true),
        ] {
            put(&mut img, at, &set);
            at += set.len();
        }
        put(
            &mut img,
            cluster_at(30),
            &entry_set("x.txt", 0x20, 31, x.len() as u64, false, true),
        );
        set_fat(&mut img, 10, 12);
        set_fat(&mut img, 12, 0xFFFF_FFFF);
        put(&mut img, cluster_at(7), &jpg);
        put(&mut img, cluster_at(10), &frag[..CS]);
        put(&mut img, cluster_at(12), &frag[CS..]);
        put(&mut img, cluster_at(20), &gone);
        put(&mut img, cluster_at(31), &x);
        let expect = vec![
            ("IMG_0001.JPG", Some("DCIM/100CANON"), false, jpg),
            ("frag.bin", None, false, frag),
            ("IMG_0002.JPG", Some("DCIM/100CANON"), true, gone),
            ("x.txt", Some("Old"), true, x),
        ];
        (img, expect)
    }

    fn scan_all(img: &[u8]) -> (super::super::FsReport, Vec<crate::model::Found>) {
        let src = crate::source::MemSource(img.to_vec());
        let mut found = Vec::new();
        let report = super::super::scan_names(&src, &|| false, &mut |f| found.push(f)).unwrap();
        (report, found)
    }

    fn bytes_of(img: &[u8], f: &crate::model::Found) -> Vec<u8> {
        f.runs
            .iter()
            .flat_map(|r| img[r.offset as usize..r.end() as usize].iter().copied())
            .collect()
    }

    #[test]
    fn reads_a_built_image() {
        let (img, expect) = image();
        let (report, found) = scan_all(&img);
        assert_eq!(report.volumes.len(), 1);
        let v = &report.volumes[0];
        assert_eq!(
            (v.format.as_str(), v.label.as_deref()),
            ("exFAT", Some("CARD"))
        );
        assert_eq!((v.files, v.orphan_files), (4, 0));
        for (name, folder, deleted, bytes) in expect {
            let f = found.iter().find(|f| f.name == name).unwrap();
            assert_eq!(f.folder.as_deref(), folder, "{name}");
            assert_eq!(f.deleted, deleted, "{name}");
            assert_eq!(f.origin, Origin::FileSystem, "{name}");
            assert_eq!(f.verdict, Verdict::NotChecked, "{name}");
            assert_eq!(f.modified.as_deref(), Some("2023-07-04 10:20:30"));
            assert_eq!(bytes_of(&img, f), bytes, "{name}");
        }
        let ids: HashSet<u64> = found.iter().map(|f| f.id).collect();
        assert_eq!(ids.len(), found.len());
    }

    #[test]
    fn orphan_search_after_a_quick_format() {
        let (mut img, expect) = image();
        write_system_area(&mut img, &[2, 3, 4]);
        let (report, found) = scan_all(&img);
        assert_eq!(report.volumes[0].files, 0);
        let want = [
            ("IMG_0001.JPG", "DCIM/100CANON"),
            ("IMG_0002.JPG", "DCIM/100CANON"),
            ("x.txt", "Found folder 1"),
        ];
        for (name, folder) in want {
            let f = found.iter().find(|f| f.name == name).unwrap();
            assert_eq!(f.folder.as_deref(), Some(folder), "{name}");
            assert_eq!(f.origin, Origin::Orphan);
            assert!(f.deleted);
            let (_, _, _, bytes) = expect.iter().find(|e| e.0 == name).unwrap();
            assert_eq!(&bytes_of(&img, f), bytes, "{name}");
        }
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn deleted_files_past_the_end_are_clipped() {
        let (mut img, _) = image();
        // Point the deleted file near the last cluster with a size that runs off the volume.
        let set = entry_set("big.mov", 0x20, 505, 3 * CS as u64, false, true);
        put(&mut img, cluster_at(6) + 192, &set);
        let (_, found) = scan_all(&img);
        let f = found.iter().find(|f| f.name == "big.mov").unwrap();
        assert!(matches!(f.verdict, Verdict::PartlyDamaged(_)));
        assert_eq!(super::super::runs_len(&f.runs), CS as u64);
    }

    #[test]
    fn mangled_images_never_panic() {
        let (img, _) = image();
        super::super::tests::fuzz_scan(&img, HEAP_AT + 13 * CS, 300, 0xE5FA7);
    }
}
