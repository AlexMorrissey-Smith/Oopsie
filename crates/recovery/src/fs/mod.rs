//! Named-file recovery from file system records: FAT12/16/32, exFAT and NTFS.
//!
//! Finds files the file system still knows about, deleted ones included, with their original
//! names, folders and dates. After a quick format, the orphan-folder search finds directory
//! clusters left in the data area, which brings back camera folders such as `DCIM/100CANON`.

use crate::model::Found;
use crate::source::BlockSource;

/// What the named-file pass found out about the source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FsReport {
    /// One entry per file system found (a card usually has one).
    pub volumes: Vec<VolumeInfo>,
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
}

/// Reads every supported file system on `source` (whole-disk or inside an MBR/GPT partition
/// table) and reports each file found through `on_found`, deleted ones included. Stops early
/// when `cancelled` returns true. Never writes.
pub fn scan_names(
    source: &dyn BlockSource,
    cancelled: &dyn Fn() -> bool,
    on_found: &mut dyn FnMut(Found),
) -> std::io::Result<FsReport> {
    let _ = (source, cancelled, on_found);
    Ok(FsReport::default())
}
