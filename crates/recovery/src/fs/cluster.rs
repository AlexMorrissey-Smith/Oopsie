//! What FAT and exFAT share: the cluster heap, the allocation table and directory entries.

use super::{push_run, read_lossy};
use crate::model::Run;
use crate::source::BlockSource;

/// The cluster heap (data area) of a FAT or exFAT volume.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Heap {
    /// Byte offset of cluster 2 on the source.
    pub start: u64,
    /// Cluster size in bytes, never zero.
    pub cluster_size: u64,
    /// Number of data clusters. Valid cluster numbers are `2..count + 2`.
    pub count: u32,
    /// Byte offset where usable data ends: the end of the volume or the source, whichever is
    /// first.
    pub end: u64,
}

impl Heap {
    /// True when `cluster` names a data cluster.
    pub fn valid(&self, cluster: u32) -> bool {
        cluster >= 2 && cluster - 2 < self.count
    }

    /// Byte offset of `cluster` on the source.
    pub fn offset(&self, cluster: u32) -> Option<u64> {
        if !self.valid(cluster) {
            return None;
        }
        u64::from(cluster - 2)
            .checked_mul(self.cluster_size)
            .and_then(|o| o.checked_add(self.start))
    }

    /// Clusters needed to hold `bytes`.
    pub fn clusters_for(&self, bytes: u64) -> u64 {
        bytes.div_ceil(self.cluster_size.max(1))
    }

    /// Runs for `size` bytes in contiguous clusters from `first`. The flag is true when the
    /// clusters run past the end of the volume and the runs were cut short.
    pub fn contiguous(&self, first: u32, size: u64) -> (Vec<Run>, bool) {
        if size == 0 {
            return (Vec::new(), false);
        }
        let Some(offset) = self.offset(first) else {
            return (Vec::new(), true);
        };
        let len = size.min(self.end.saturating_sub(offset));
        let runs = if len > 0 {
            vec![Run { offset, len }]
        } else {
            Vec::new()
        };
        (runs, len < size)
    }

    /// Runs for `size` bytes following the cluster chain from `first`. The flag is true when
    /// the chain held all the bytes.
    pub fn chain(&self, fat: &mut FatTable<'_>, first: u32, size: u64) -> (Vec<Run>, bool) {
        let mut runs = Vec::new();
        if size == 0 {
            return (runs, true);
        }
        let mut cluster = first;
        let mut got = 0u64;
        // A chain can't be longer than the readable part of the heap has clusters; this also
        // stops loops in a damaged table quickly.
        let readable = self.end.saturating_sub(self.start) / self.cluster_size.max(1);
        let max_steps = readable.min(u64::from(self.count)).saturating_add(1);
        for _ in 0..max_steps {
            let Some(offset) = self.offset(cluster) else {
                return (runs, false);
            };
            let take = self
                .cluster_size
                .min(size - got)
                .min(self.end.saturating_sub(offset));
            if take == 0 {
                return (runs, false);
            }
            push_run(&mut runs, Run { offset, len: take });
            got += take;
            if got >= size {
                return (runs, true);
            }
            if take < self.cluster_size {
                return (runs, false);
            }
            match fat.next(cluster) {
                Next::Cluster(n) => cluster = n,
                Next::End | Next::Free | Next::Bad => return (runs, false),
            }
        }
        (runs, false)
    }

    /// Reads a directory stored in contiguous clusters from `first`, one cluster at a time,
    /// until a cluster holds the end-of-directory marker, `cap` bytes were read, or the volume
    /// ends. Returns the bytes and how many clusters they cover.
    pub fn read_dir_contiguous(
        &self,
        source: &dyn BlockSource,
        first: u32,
        cap: usize,
    ) -> (Vec<u8>, u32) {
        let mut out = Vec::new();
        let mut clusters = 0u32;
        let cs = usize::try_from(self.cluster_size).unwrap_or(usize::MAX);
        let mut cluster = first;
        while out.len() < cap {
            let Some(offset) = self.offset(cluster) else {
                break;
            };
            if offset.saturating_add(self.cluster_size) > self.end {
                break;
            }
            let chunk = read_lossy(source, offset, cs.min(cap - out.len()));
            let ended = has_end_marker(&chunk);
            out.extend_from_slice(&chunk);
            clusters = clusters.saturating_add(1);
            if ended {
                break;
            }
            let Some(next) = cluster.checked_add(1) else {
                break;
            };
            cluster = next;
        }
        (out, clusters)
    }
}

/// True when any 32-byte entry in `buf` starts with 0, the end-of-directory marker of both FAT
/// and exFAT.
pub(crate) fn has_end_marker(buf: &[u8]) -> bool {
    buf.as_chunks::<32>()
        .0
        .iter()
        .any(|e| e.first() == Some(&0))
}

/// Which allocation table format a volume uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableKind {
    Fat12,
    Fat16,
    Fat32,
    Exfat,
}

/// What the allocation table says follows a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Next {
    Cluster(u32),
    End,
    Free,
    Bad,
}

/// Reads a stream stored in `runs` on demand, a page at a time, with a small cache. Used for
/// allocation tables and the exFAT allocation bitmap, which can be far too big to load whole.
pub(crate) struct Paged<'a> {
    source: &'a dyn BlockSource,
    runs: Vec<Run>,
    len: u64,
    pages: Vec<(u64, Vec<u8>)>,
    clock: usize,
}

const PAGE: u64 = 64 * 1024;
const PAGES: usize = 8;

impl<'a> Paged<'a> {
    pub fn new(source: &'a dyn BlockSource, runs: Vec<Run>) -> Self {
        let len = super::runs_len(&runs);
        Self {
            source,
            runs,
            len,
            pages: Vec::new(),
            clock: 0,
        }
    }

    /// The byte at `pos` in the stream, or `None` past its end.
    pub fn byte(&mut self, pos: u64) -> Option<u8> {
        if pos >= self.len {
            return None;
        }
        let page = pos / PAGE;
        let within = usize::try_from(pos % PAGE).ok()?;
        if let Some((_, data)) = self.pages.iter().find(|(p, _)| *p == page) {
            return data.get(within).copied();
        }
        let data = self.load(page);
        let value = data.get(within).copied();
        if self.pages.len() < PAGES {
            self.pages.push((page, data));
        } else if let Some(slot) = self.pages.get_mut(self.clock % PAGES) {
            *slot = (page, data);
            self.clock = self.clock.wrapping_add(1);
        }
        value
    }

    fn load(&self, page: u64) -> Vec<u8> {
        let start = page.saturating_mul(PAGE);
        let len = PAGE.min(self.len.saturating_sub(start));
        let mut out = Vec::new();
        let mut stream_pos = 0u64;
        for run in &self.runs {
            let run_end = stream_pos.saturating_add(run.len);
            let want_start = start.saturating_add(out.len() as u64);
            if out.len() as u64 >= len {
                break;
            }
            if want_start < run_end && want_start >= stream_pos {
                let within = want_start - stream_pos;
                let take = (run.len - within).min(len - out.len() as u64);
                let take = usize::try_from(take).unwrap_or(0);
                out.extend_from_slice(&read_lossy(
                    self.source,
                    run.offset.saturating_add(within),
                    take,
                ));
            }
            stream_pos = run_end;
        }
        out
    }
}

/// The allocation table (FAT) of a FAT or exFAT volume.
pub(crate) struct FatTable<'a> {
    pages: Paged<'a>,
    kind: TableKind,
    heap: Heap,
}

impl<'a> FatTable<'a> {
    pub fn new(
        source: &'a dyn BlockSource,
        offset: u64,
        len: u64,
        kind: TableKind,
        heap: Heap,
    ) -> Self {
        Self {
            pages: Paged::new(source, vec![Run { offset, len }]),
            kind,
            heap,
        }
    }

    /// The raw table entry for `cluster`.
    pub fn entry(&mut self, cluster: u32) -> Option<u32> {
        let c = u64::from(cluster);
        match self.kind {
            TableKind::Fat12 => {
                let at = c + c / 2;
                let lo = u32::from(self.pages.byte(at)?);
                let hi = u32::from(self.pages.byte(at + 1)?);
                let both = lo | (hi << 8);
                Some(if cluster & 1 == 1 {
                    both >> 4
                } else {
                    both & 0xFFF
                })
            }
            TableKind::Fat16 => {
                let at = c * 2;
                let lo = u32::from(self.pages.byte(at)?);
                let hi = u32::from(self.pages.byte(at + 1)?);
                Some(lo | (hi << 8))
            }
            TableKind::Fat32 | TableKind::Exfat => {
                let at = c * 4;
                let mut v = 0u32;
                for i in 0..4 {
                    v |= u32::from(self.pages.byte(at + i)?) << (8 * i);
                }
                Some(if self.kind == TableKind::Fat32 {
                    v & 0x0FFF_FFFF
                } else {
                    v
                })
            }
        }
    }

    /// What follows `cluster` in its chain.
    pub fn next(&mut self, cluster: u32) -> Next {
        let Some(v) = self.entry(cluster) else {
            return Next::Bad;
        };
        let (bad, end_from) = match self.kind {
            TableKind::Fat12 => (0xFF7, 0xFF8),
            TableKind::Fat16 => (0xFFF7, 0xFFF8),
            TableKind::Fat32 => (0x0FFF_FFF7, 0x0FFF_FFF8),
            TableKind::Exfat => (0xFFFF_FFF7, 0xFFFF_FFF8),
        };
        if v >= end_from {
            Next::End
        } else if v == bad {
            Next::Bad
        } else if v == 0 {
            Next::Free
        } else if self.heap.valid(v) {
            Next::Cluster(v)
        } else {
            Next::Bad
        }
    }

    /// True when the table marks `cluster` as free. Only meaningful for FAT; exFAT keeps
    /// allocation in its bitmap.
    pub fn is_free(&mut self, cluster: u32) -> bool {
        self.entry(cluster) == Some(0)
    }
}

/// One entry from a FAT or exFAT directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub deleted: bool,
    pub first_cluster: u32,
    pub size: u64,
    pub modified: Option<String>,
    /// exFAT only: the data sits in contiguous clusters and the table is not used.
    pub no_fat_chain: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    fn heap() -> Heap {
        Heap {
            start: 1000,
            cluster_size: 100,
            count: 10,
            end: 2000,
        }
    }

    #[test]
    fn contiguous_clips_at_the_end() {
        let h = heap();
        let (runs, clipped) = h.contiguous(2, 250);
        assert_eq!(
            runs,
            vec![Run {
                offset: 1000,
                len: 250
            }]
        );
        assert!(!clipped);
        let (runs, clipped) = h.contiguous(11, 250);
        assert_eq!(
            runs,
            vec![Run {
                offset: 1900,
                len: 100
            }]
        );
        assert!(clipped);
        let (runs, clipped) = h.contiguous(12, 5);
        assert!(runs.is_empty() && clipped);
    }

    #[test]
    fn fat12_entries_and_chain_loops_stop() {
        // FAT12 table: cluster 2 -> 3, cluster 3 -> 2 (a loop).
        let mut table = vec![0u8; 512];
        // entry 2 at byte 3 (even): low 12 bits of bytes 3..5
        table[3] = 0x03;
        table[4] = 0x20; // entry 3 (odd) = high 12 bits of bytes 4..6 => 0x002
        table[5] = 0x00;
        let src = MemSource(table);
        let h = heap();
        let mut fat = FatTable::new(&src, 0, 512, TableKind::Fat12, h);
        assert_eq!(fat.entry(2), Some(3));
        assert_eq!(fat.entry(3), Some(2));
        let (runs, complete) = h.chain(&mut fat, 2, 1_000_000);
        assert!(!complete);
        assert!(runs_len_ok(&runs));
    }

    fn runs_len_ok(runs: &[Run]) -> bool {
        super::super::runs_len(runs) <= 100 * 11
    }

    #[test]
    fn paged_reads_across_runs() {
        let data: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
        let src = MemSource(data.clone());
        let mut p = Paged::new(
            &src,
            vec![
                Run {
                    offset: 100,
                    len: 70_000,
                },
                Run {
                    offset: 200_000,
                    len: 50_000,
                },
            ],
        );
        assert_eq!(p.byte(0), Some(data[100]));
        assert_eq!(p.byte(69_999), Some(data[70_099]));
        assert_eq!(p.byte(70_000), Some(data[200_000]));
        assert_eq!(p.byte(119_999), Some(data[249_999]));
        assert_eq!(p.byte(120_000), None);
    }
}
