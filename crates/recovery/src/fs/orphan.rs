//! The orphan-folder search for FAT and exFAT.
//!
//! A quick format rewrites the boot sector, the allocation table and the root directory, but
//! leaves the data area alone. Folders below the root (a camera's `DCIM/100CANON`, say) still
//! sit in their clusters with their entries intact. This search visits every free cluster,
//! recognises the ones that start a directory, and reports the files they list. Files are
//! assumed to be contiguous from their first cluster, as for any deleted file.
//!
//! Folder names come from the parent folder's entry when the parent was found too. A top-level
//! folder whose own entry was in the wiped root has no name; it is called `DCIM` when it holds
//! camera folders (`100CANON`, `101MSDCF` and so on), and `Found folder N` otherwise.

use super::cluster::{DirEntry, FatTable, Heap, Paged};
use super::fat::FatGeom;
use super::{FileRec, Scan, clip_runs, partly_damaged};
use crate::model::{Origin, Verdict};
use std::collections::{HashMap, HashSet};

/// The most directory bytes read for one orphan folder.
const DIR_CAP: usize = 4 * 1024 * 1024;
/// The most orphan folders kept from one volume.
const MAX_DIRS: usize = 100_000;
/// The most entries kept from all orphan folders of one volume.
const MAX_ENTRIES: usize = 4_000_000;
/// How many bytes of each cluster are read to decide whether it starts a directory: enough
/// for the longest exFAT entry set, and for FAT's `.` and `..` with long names before them.
const PROBE: usize = 19 * 32;
/// How far into the data area the first, quick folder search looks. Probing every free
/// cluster of a large card takes millions of small reads (tens of minutes on a card reader).
/// Cameras make their folders (`DCIM`, `100CANON`) right after formatting, so most sit near
/// the start. The rest of the card is covered after the deep search, which spots folders as
/// it reads (see `scan_names_at`).
const QUICK_SPAN: u64 = 2 * 1024 * 1024 * 1024;

struct OrphanDir {
    cluster: u32,
    entries: Vec<DirEntry>,
    /// FAT only: the `..` entry's cluster, 0 for the root.
    dotdot: Option<u32>,
}

/// Searches the free clusters of a FAT volume for directories and reports their files.
pub(crate) fn scan_fat(
    scan: &mut Scan<'_>,
    geom: &FatGeom,
    heap: &Heap,
    fat: &mut FatTable<'_>,
    walked: &HashSet<u32>,
    covered: &HashSet<u32>,
) {
    let fat32 = geom.is_fat32();
    let source = scan.source();
    let free = |c: u32| fat.is_free(c);
    let dirs = find_dirs(scan, heap, walked, covered, free, |c, probe| {
        // A directory starts with `.` and `..`, perhaps after long-name entries for them
        // (some writers add those). Check the first eight entries.
        let start = probe.get(..256.min(probe.len()))?;
        let first = super::byte(start, 0);
        if !(first == b'.' || super::byte(start, 11) == 0x0F) {
            return None;
        }
        let dir = super::fat::parse_dir(start, fat32);
        (dir.dot == Some(c) && dir.dotdot.is_some()).then(|| {
            let (bytes, clusters) = heap.read_dir_contiguous(source, c, DIR_CAP);
            let dir = super::fat::parse_dir(&bytes, fat32);
            // Some writers point `..` at the FAT32 root cluster instead of 0.
            let dotdot = dir.dotdot.map(|p| {
                if fat32 && p == geom.root_cluster {
                    0
                } else {
                    p
                }
            });
            (
                OrphanDir {
                    cluster: c,
                    entries: dir.entries,
                    dotdot,
                },
                clusters,
            )
        })
    });
    report(scan, heap, dirs);
}

/// Searches the free clusters of an exFAT volume for directories and reports their files.
/// Without the allocation bitmap every cluster is searched.
pub(crate) fn scan_exfat(
    scan: &mut Scan<'_>,
    heap: &Heap,
    mut bitmap: Option<&mut Paged<'_>>,
    walked: &HashSet<u32>,
    covered: &HashSet<u32>,
) {
    let source = scan.source();
    let free = |c: u32| {
        let Some(bits) = bitmap.as_deref_mut() else {
            return true;
        };
        let index = u64::from(c.saturating_sub(2));
        !bits
            .byte(index / 8)
            .is_some_and(|b| b & (1 << (index % 8)) != 0)
    };
    let dirs = find_dirs(scan, heap, walked, covered, free, |c, probe| {
        if super::byte(probe, 0) & 0x7F != 0x05 {
            return None;
        }
        super::exfat::parse_set(probe, 0)?;
        let cap = DIR_CAP.min(super::exfat::DIR_CAP);
        let (bytes, clusters) = heap.read_dir_contiguous(source, c, cap);
        let dir = super::exfat::parse_dir(&bytes);
        Some((
            OrphanDir {
                cluster: c,
                entries: dir.entries,
                dotdot: None,
            },
            clusters,
        ))
    });
    report(scan, heap, dirs);
}

/// Visits each free data cluster not already accounted for and asks `probe` whether a
/// directory starts there. `probe` gets the cluster number and its first bytes, and returns
/// the directory and how many clusters it covers. Allocated clusters belong to live files and
/// folders, so they are skipped without reading them.
fn find_dirs(
    scan: &mut Scan<'_>,
    heap: &Heap,
    walked: &HashSet<u32>,
    covered: &HashSet<u32>,
    mut is_free: impl FnMut(u32) -> bool,
    mut probe: impl FnMut(u32, &[u8]) -> Option<(OrphanDir, u32)>,
) -> Vec<OrphanDir> {
    let source = scan.source();
    let mut dirs = Vec::new();
    let mut entries = 0usize;
    let probe_len = PROBE.min(usize::try_from(heap.cluster_size).unwrap_or(PROBE));
    let mut buf = vec![0u8; probe_len];
    if let Some(folders) = scan.folders() {
        // Only the places the deep search marked, anywhere in the volume.
        let mut steps = 0u32;
        // A folder longer than a cluster: its later clusters look like folders too.
        let mut inside_until = 0u64;
        for &offset in folders.range(heap.start..heap.end) {
            if offset < inside_until {
                continue;
            }
            steps = steps.wrapping_add(1);
            if steps.is_multiple_of(1024) && scan.stop() {
                break;
            }
            if dirs.len() >= MAX_DIRS || entries >= MAX_ENTRIES {
                break;
            }
            let rel = offset - heap.start;
            if !rel.is_multiple_of(heap.cluster_size) {
                continue;
            }
            let Some(cluster) = u32::try_from(rel / heap.cluster_size)
                .ok()
                .and_then(|c| c.checked_add(2))
            else {
                continue;
            };
            if !heap.valid(cluster)
                || walked.contains(&cluster)
                || covered.contains(&cluster)
                || !is_free(cluster)
            {
                continue;
            }
            buf.fill(0);
            let read = matches!(source.read_at(offset, &mut buf), Ok(n) if n == buf.len());
            if read && let Some((dir, clusters)) = probe(cluster, &buf) {
                entries = entries.saturating_add(dir.entries.len());
                dirs.push(dir);
                inside_until = offset
                    .saturating_add(u64::from(clusters.max(1)).saturating_mul(heap.cluster_size));
            }
        }
        return dirs;
    }
    let mut cluster = 2u32;
    let mut steps = 0u32;
    let limit = heap
        .offset(cluster)
        .map_or(0, |start| start.saturating_add(QUICK_SPAN));
    while heap.valid(cluster) {
        steps = steps.wrapping_add(1);
        if steps.is_multiple_of(1024) && scan.stop() {
            break;
        }
        if dirs.len() >= MAX_DIRS || entries >= MAX_ENTRIES {
            break;
        }
        let Some(offset) = heap.offset(cluster) else {
            break;
        };
        if offset.saturating_add(heap.cluster_size) > heap.end || offset >= limit {
            break;
        }
        let mut advance = 1u32;
        if !walked.contains(&cluster) && !covered.contains(&cluster) && is_free(cluster) {
            buf.fill(0);
            let read = matches!(source.read_at(offset, &mut buf), Ok(n) if n == buf.len());
            if read && let Some((dir, clusters)) = probe(cluster, &buf) {
                entries = entries.saturating_add(dir.entries.len());
                dirs.push(dir);
                advance = clusters.max(1);
            }
        }
        let Some(next) = cluster.checked_add(advance) else {
            break;
        };
        cluster = next;
    }
    dirs
}

/// True for a camera folder name under `DCIM` (DCF): three digits then five letters, digits
/// or underscores.
fn is_dcf_folder(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 8
        && b.iter().take(3).all(u8::is_ascii_digit)
        && b.iter()
            .skip(3)
            .all(|&c| c.is_ascii_alphanumeric() || c == b'_')
}

/// Works out each orphan folder's path and reports its files.
fn report(scan: &mut Scan<'_>, heap: &Heap, dirs: Vec<OrphanDir>) {
    if dirs.is_empty() {
        return;
    }
    let index: HashMap<u32, usize> = dirs
        .iter()
        .enumerate()
        .map(|(i, d)| (d.cluster, i))
        .collect();
    // Which orphan folder each orphan folder's entry was found in, and its name there.
    let mut names: HashMap<u32, (String, usize)> = HashMap::new();
    for (i, dir) in dirs.iter().enumerate() {
        for e in dir.entries.iter().filter(|e| e.is_dir) {
            if index.contains_key(&e.first_cluster) && e.first_cluster != dir.cluster {
                names
                    .entry(e.first_cluster)
                    .or_insert_with(|| (e.name.clone(), i));
            }
        }
    }
    let mut found_folders = 0u32;
    let labels: Vec<Option<String>> = dirs
        .iter()
        .map(|d| {
            if names.contains_key(&d.cluster) {
                return None;
            }
            let at_root = d.dotdot.is_none_or(|p| p == 0);
            let camera = d.entries.iter().any(|e| e.is_dir && is_dcf_folder(&e.name));
            if at_root && camera {
                Some("DCIM".to_string())
            } else {
                found_folders = found_folders.saturating_add(1);
                Some(format!("Found folder {found_folders}"))
            }
        })
        .collect();
    for (i, dir) in dirs.iter().enumerate() {
        if scan.stop() {
            return;
        }
        let path = path_of(i, &dirs, &names, &labels);
        for e in dir.entries.iter().filter(|e| !e.is_dir) {
            if e.size == 0 || !heap.valid(e.first_cluster) {
                continue;
            }
            let (mut runs, clipped) = heap.contiguous(e.first_cluster, e.size);
            let cut = clip_runs(&mut runs, e.size, heap.end);
            scan.emit_if_new(FileRec {
                name: e.name.clone(),
                folder: Some(path.clone()),
                size: e.size,
                runs,
                origin: Origin::Orphan,
                deleted: true,
                modified: e.modified.clone(),
                verdict: if clipped || cut {
                    partly_damaged()
                } else {
                    Verdict::NotChecked
                },
            });
        }
    }
}

/// The path of orphan folder `i`, built by walking up through the folders that name it.
fn path_of(
    i: usize,
    dirs: &[OrphanDir],
    names: &HashMap<u32, (String, usize)>,
    labels: &[Option<String>],
) -> String {
    let mut parts = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = i;
    while parts.len() < super::fat::MAX_DEPTH as usize && seen.insert(cur) {
        let Some(dir) = dirs.get(cur) else { break };
        if let Some((name, parent)) = names.get(&dir.cluster) {
            parts.push(name.clone());
            cur = *parent;
        } else {
            if let Some(Some(label)) = labels.get(cur) {
                parts.push(label.clone());
            }
            break;
        }
    }
    parts.reverse();
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_folder_names() {
        assert!(is_dcf_folder("100CANON"));
        assert!(is_dcf_folder("101MSDCF"));
        assert!(is_dcf_folder("100_FUJI"));
        assert!(!is_dcf_folder("DCIM"));
        assert!(!is_dcf_folder("10CANON1"));
    }

    fn dir(cluster: u32, entries: Vec<(&str, bool, u32)>, dotdot: Option<u32>) -> OrphanDir {
        OrphanDir {
            cluster,
            entries: entries
                .into_iter()
                .map(|(name, is_dir, first)| DirEntry {
                    name: name.to_string(),
                    is_dir,
                    deleted: false,
                    first_cluster: first,
                    size: 1,
                    modified: None,
                    no_fat_chain: false,
                })
                .collect(),
            dotdot,
        }
    }

    #[test]
    fn paths_follow_parents_and_survive_loops() {
        let dirs = vec![
            dir(5, vec![("100CANON", true, 6)], Some(0)),
            dir(6, vec![("IMG_0001.JPG", false, 9)], Some(5)),
            // Two folders naming each other: a loop.
            dir(20, vec![("B", true, 21)], Some(21)),
            dir(21, vec![("A", true, 20)], Some(20)),
        ];
        let index: HashMap<u32, usize> = dirs
            .iter()
            .enumerate()
            .map(|(i, d)| (d.cluster, i))
            .collect();
        let mut names = HashMap::new();
        for (i, d) in dirs.iter().enumerate() {
            for e in d.entries.iter().filter(|e| e.is_dir) {
                if index.contains_key(&e.first_cluster) {
                    names.entry(e.first_cluster).or_insert((e.name.clone(), i));
                }
            }
        }
        let labels = vec![Some("DCIM".to_string()), None, None, None];
        assert_eq!(path_of(1, &dirs, &names, &labels), "DCIM/100CANON");
        assert_eq!(path_of(0, &dirs, &names, &labels), "DCIM");
        assert_eq!(path_of(2, &dirs, &names, &labels), "B/A");
    }
}
