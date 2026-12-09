//! Safe copy of a failing drive to an image file.
//!
//! The imager copies a source to an image file in phases, the way GNU ddrescue does, so that
//! the easy, healthy parts of a failing drive are saved before the drive gets any worse:
//!
//! 1. Copying: read forward in large blocks. When a block fails, mark it non-trimmed and skip
//!    ahead (the skip grows while errors continue), then make a second pass over what was
//!    skipped.
//! 2. Trimming: read each failed block one sector at a time from its leading edge until a read
//!    fails, then from its trailing edge backwards until a read fails. The failing edge
//!    sectors become bad sectors and the untouched middle becomes non-scraped.
//! 3. Scraping: read every non-scraped sector one at a time.
//! 4. Retrying (optional): read every bad sector again, a set number of times.
//!
//! Progress is kept in a mapfile that uses GNU ddrescue's documented text format, so a copy
//! can be stopped and resumed by Oopsie or by GNU ddrescue itself. The mapfile is written
//! atomically (temporary file, then rename) at intervals and at the end. The image data is
//! flushed to disk before each mapfile write, so the mapfile never claims more than the image
//! holds.
//!
//! Unreadable areas stay as zeros in the image. The source is only ever read
//! (`AGENTS.md §2.1`).

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use crate::source::BlockSource;

/// Largest mapfile Oopsie will read, in bytes. A real mapfile for a badly damaged drive is a
/// few megabytes; anything near this size is not a mapfile.
const MAX_MAPFILE_BYTES: u64 = 256 * 1024 * 1024;

/// Most entries a mapfile may hold.
const MAX_MAP_ENTRIES: usize = 1 << 22;

/// Largest copy block, so a hostile option cannot ask for a huge buffer.
const MAX_COPY_BLOCK: u32 = 64 * 1024 * 1024;

/// The state of one stretch of the source, as recorded in the mapfile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockStatus {
    /// `?`: not read yet.
    NonTried,
    /// `*`: a large read failed here; the edges have not been trimmed yet.
    NonTrimmed,
    /// `/`: trimmed; the sectors inside have not been read one at a time yet.
    NonScraped,
    /// `-`: a single sector that failed to read.
    BadSector,
    /// `+`: read and saved in the image.
    Finished,
}

impl BlockStatus {
    /// The mapfile character for this status.
    pub fn as_char(self) -> char {
        match self {
            Self::NonTried => '?',
            Self::NonTrimmed => '*',
            Self::NonScraped => '/',
            Self::BadSector => '-',
            Self::Finished => '+',
        }
    }

    /// Parses a mapfile status character.
    pub fn from_char(c: char) -> Option<Self> {
        Some(match c {
            '?' => Self::NonTried,
            '*' => Self::NonTrimmed,
            '/' => Self::NonScraped,
            '-' => Self::BadSector,
            '+' => Self::Finished,
            _ => return None,
        })
    }

    /// True for areas that were tried and could not be read yet (`*`, `/` and `-`).
    pub fn is_failed(self) -> bool {
        matches!(self, Self::NonTrimmed | Self::NonScraped | Self::BadSector)
    }
}

/// What the copy was doing when the mapfile was written (the mapfile's "current status").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// `?`: copying non-tried blocks.
    Copying,
    /// `*`: trimming non-trimmed blocks.
    Trimming,
    /// `/`: scraping non-scraped blocks.
    Scraping,
    /// `-`: retrying bad sectors.
    Retrying,
    /// `F`: GNU ddrescue's fill mode. Oopsie reads it but never writes it.
    Filling,
    /// `G`: GNU ddrescue's generate mode. Oopsie reads it but never writes it.
    Generating,
    /// `+`: finished.
    Finished,
}

impl Phase {
    /// The mapfile character for this phase.
    pub fn as_char(self) -> char {
        match self {
            Self::Copying => '?',
            Self::Trimming => '*',
            Self::Scraping => '/',
            Self::Retrying => '-',
            Self::Filling => 'F',
            Self::Generating => 'G',
            Self::Finished => '+',
        }
    }

    /// Parses a mapfile current-status character.
    pub fn from_char(c: char) -> Option<Self> {
        Some(match c {
            '?' => Self::Copying,
            '*' => Self::Trimming,
            '/' => Self::Scraping,
            '-' => Self::Retrying,
            'F' => Self::Filling,
            'G' => Self::Generating,
            '+' => Self::Finished,
            _ => return None,
        })
    }
}

/// One line of the mapfile's block list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MapEntry {
    /// Byte offset on the source.
    pub pos: u64,
    /// Length in bytes. Never zero.
    pub size: u64,
    /// What is known about these bytes.
    pub status: BlockStatus,
}

impl MapEntry {
    /// One past the last byte of the entry.
    pub fn end(&self) -> u64 {
        self.pos.saturating_add(self.size)
    }
}

/// A problem with a mapfile's text.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum MapfileError {
    /// The file is larger than any real mapfile.
    #[error("the mapfile is too large to be real")]
    TooLarge,
    /// The file has no current-position line.
    #[error("the mapfile has no status line")]
    MissingStatusLine,
    /// A line could not be read.
    #[error("mapfile line {line} is not valid: {reason}")]
    BadLine {
        /// 1-based line number.
        line: usize,
        /// What was wrong.
        reason: &'static str,
    },
    /// Blocks overlap or are out of order.
    #[error("mapfile line {line} overlaps the block before it")]
    Overlap {
        /// 1-based line number.
        line: usize,
    },
    /// The file holds more blocks than Oopsie will track.
    #[error("the mapfile holds too many blocks")]
    TooManyEntries,
}

/// The rescue map: what is known about every byte of the source.
///
/// Entries are sorted, contiguous, start at 0 and never have zero size, and neighbours never
/// share a status (they are merged).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapfile {
    /// Where the copy was reading when the map was saved.
    pub current_pos: u64,
    /// What the copy was doing when the map was saved.
    pub phase: Phase,
    /// Pass number within the phase, starting at 1.
    pub pass: u32,
    entries: Vec<MapEntry>,
}

impl Mapfile {
    /// A map for a source of `size` bytes, all non-tried.
    pub fn new(size: u64) -> Self {
        let entries = if size == 0 {
            Vec::new()
        } else {
            vec![MapEntry {
                pos: 0,
                size,
                status: BlockStatus::NonTried,
            }]
        };
        Self {
            current_pos: 0,
            phase: Phase::Copying,
            pass: 1,
            entries,
        }
    }

    /// The block list.
    pub fn entries(&self) -> &[MapEntry] {
        &self.entries
    }

    /// How many bytes the map covers.
    pub fn extent(&self) -> u64 {
        self.entries.last().map_or(0, MapEntry::end)
    }

    /// Total bytes with `status`.
    pub fn bytes_with(&self, status: BlockStatus) -> u64 {
        self.entries
            .iter()
            .filter(|e| e.status == status)
            .fold(0u64, |acc, e| acc.saturating_add(e.size))
    }

    /// Bytes read and saved.
    pub fn rescued_bytes(&self) -> u64 {
        self.bytes_with(BlockStatus::Finished)
    }

    /// Bytes tried and not read yet (non-trimmed, non-scraped and bad sectors).
    pub fn failed_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| e.status.is_failed())
            .fold(0u64, |acc, e| acc.saturating_add(e.size))
    }

    /// The status of the byte at `pos`, or `None` past the end.
    pub fn status_at(&self, pos: u64) -> Option<BlockStatus> {
        let i = self.entries.partition_point(|e| e.end() <= pos);
        self.entries.get(i).map(|e| e.status)
    }

    /// Grows the map to `size` bytes by adding a non-tried area at the end. Does nothing when
    /// the map is already that large.
    pub fn extend_to(&mut self, size: u64) {
        let extent = self.extent();
        if size > extent {
            self.entries.push(MapEntry {
                pos: extent,
                size: size - extent,
                status: BlockStatus::NonTried,
            });
            self.merge_around(self.entries.len().saturating_sub(1));
        }
    }

    /// Marks `[pos, pos + size)` with `status`. The range is clipped to the map.
    pub fn set(&mut self, pos: u64, size: u64, status: BlockStatus) {
        let end = pos.saturating_add(size).min(self.extent());
        if pos >= end {
            return;
        }
        let i = self.entries.partition_point(|e| e.end() <= pos);
        let j = self.entries.partition_point(|e| e.end() < end);
        let (Some(first), Some(last)) =
            (self.entries.get(i).copied(), self.entries.get(j).copied())
        else {
            return;
        };
        let mut replacement = Vec::with_capacity(3);
        if first.pos < pos {
            replacement.push(MapEntry {
                pos: first.pos,
                size: pos - first.pos,
                status: first.status,
            });
        }
        replacement.push(MapEntry {
            pos,
            size: end - pos,
            status,
        });
        if last.end() > end {
            replacement.push(MapEntry {
                pos: end,
                size: last.end() - end,
                status: last.status,
            });
        }
        let added = replacement.len();
        self.entries.splice(i..=j, replacement);
        // Merge from the far end first so the earlier index stays valid.
        self.merge_around(i.saturating_add(added).saturating_sub(1));
        self.merge_around(i);
    }

    /// Merges the entry at `i` with neighbours of the same status.
    fn merge_around(&mut self, i: usize) {
        // Merge with the next entry.
        if let (Some(a), Some(b)) = (self.entries.get(i), self.entries.get(i.saturating_add(1)))
            && a.status == b.status
        {
            let size = a.size.saturating_add(b.size);
            if let Some(a) = self.entries.get_mut(i) {
                a.size = size;
            }
            self.entries.remove(i.saturating_add(1));
        }
        // Merge with the previous entry.
        if i > 0
            && let (Some(a), Some(b)) = (self.entries.get(i - 1), self.entries.get(i))
            && a.status == b.status
        {
            let size = a.size.saturating_add(b.size);
            if let Some(a) = self.entries.get_mut(i - 1) {
                a.size = size;
            }
            self.entries.remove(i);
        }
    }

    /// The first stretch with `status` that ends after `from`, clipped to start at `from` or
    /// later. Returns `(start, end)`.
    pub fn find(&self, from: u64, status: BlockStatus) -> Option<(u64, u64)> {
        let i = self.entries.partition_point(|e| e.end() <= from);
        self.entries
            .get(i..)?
            .iter()
            .find(|e| e.status == status)
            .map(|e| (e.pos.max(from), e.end()))
    }

    /// Writes the map in GNU ddrescue's mapfile format.
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(256 + self.entries.len() * 32);
        let _ = writeln!(
            out,
            "# Mapfile. Created by Oopsie {} in GNU ddrescue mapfile format",
            env!("CARGO_PKG_VERSION")
        );
        if self.phase == Phase::Finished {
            let _ = writeln!(out, "# Finished");
        }
        let _ = writeln!(out, "# current_pos  current_status  current_pass");
        let _ = writeln!(
            out,
            "0x{:08X}     {}               {}",
            self.current_pos,
            self.phase.as_char(),
            self.pass
        );
        let _ = writeln!(out, "#      pos        size  status");
        for e in &self.entries {
            let _ = writeln!(
                out,
                "0x{:08X}  0x{:08X}  {}",
                e.pos,
                e.size,
                e.status.as_char()
            );
        }
        out
    }

    /// Reads a map from mapfile text, written by Oopsie or by GNU ddrescue.
    ///
    /// Comment lines start with `#`. The first other line is the status line
    /// (`pos status [pass]`); the rest are blocks (`pos size status`). Numbers may be hex
    /// (`0x`), octal (leading `0`) or decimal. Gaps between blocks are treated as non-tried;
    /// overlapping or out-of-order blocks are an error. Neighbouring blocks with the same
    /// status are merged.
    pub fn parse(text: &str) -> Result<Self, MapfileError> {
        let mut status_line: Option<(u64, Phase, u32)> = None;
        let mut entries: Vec<MapEntry> = Vec::new();
        let mut covered = 0u64;
        for (index, raw) in text.lines().enumerate() {
            let line_no = index.saturating_add(1);
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let bad = |reason| MapfileError::BadLine {
                line: line_no,
                reason,
            };
            let mut tokens = line.split_whitespace();
            if status_line.is_none() {
                let pos = tokens
                    .next()
                    .and_then(parse_number)
                    .ok_or(bad("bad position"))?;
                let phase = tokens
                    .next()
                    .and_then(single_char)
                    .and_then(Phase::from_char)
                    .ok_or(bad("bad status"))?;
                let pass = match tokens.next() {
                    Some(t) => parse_number(t)
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or(bad("bad pass"))?,
                    None => 1,
                };
                if tokens.next().is_some() {
                    return Err(bad("extra text"));
                }
                status_line = Some((pos, phase, pass));
                continue;
            }
            let pos = tokens
                .next()
                .and_then(parse_number)
                .ok_or(bad("bad position"))?;
            let size = tokens
                .next()
                .and_then(parse_number)
                .ok_or(bad("bad size"))?;
            let status = tokens
                .next()
                .and_then(single_char)
                .and_then(BlockStatus::from_char)
                .ok_or(bad("bad status"))?;
            if tokens.next().is_some() {
                return Err(bad("extra text"));
            }
            if size == 0 {
                continue;
            }
            let end = pos
                .checked_add(size)
                .ok_or(bad("block runs past the end"))?;
            if pos < covered {
                return Err(MapfileError::Overlap { line: line_no });
            }
            if pos > covered {
                push_merged(
                    &mut entries,
                    MapEntry {
                        pos: covered,
                        size: pos - covered,
                        status: BlockStatus::NonTried,
                    },
                );
            }
            push_merged(&mut entries, MapEntry { pos, size, status });
            if entries.len() > MAX_MAP_ENTRIES {
                return Err(MapfileError::TooManyEntries);
            }
            covered = end;
        }
        let (current_pos, phase, pass) = status_line.ok_or(MapfileError::MissingStatusLine)?;
        Ok(Self {
            current_pos,
            phase,
            pass,
            entries,
        })
    }

    /// Reads a mapfile from disk.
    pub fn load(path: &Path) -> Result<Self, ImageError> {
        let len = std::fs::metadata(path)?.len();
        if len > MAX_MAPFILE_BYTES {
            return Err(MapfileError::TooLarge.into());
        }
        let bytes = std::fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(Self::parse(&text)?)
    }

    /// Writes the mapfile atomically: a temporary file next to `path`, flushed, then renamed
    /// over `path`.
    pub fn save_atomic(&self, path: &Path) -> io::Result<()> {
        let mut tmp_name = path
            .file_name()
            .map(|n| n.to_os_string())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mapfile has no name"))?;
        tmp_name.push(".tmp");
        let tmp = path.with_file_name(tmp_name);
        {
            let mut f = File::create(&tmp)?;
            f.write_all(self.to_text().as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, path)
    }
}

/// Appends `entry`, merging it into the last entry when the status matches.
fn push_merged(entries: &mut Vec<MapEntry>, entry: MapEntry) {
    if let Some(last) = entries.last_mut()
        && last.status == entry.status
        && last.end() == entry.pos
    {
        last.size = last.size.saturating_add(entry.size);
        return;
    }
    entries.push(entry);
}

/// A token that is exactly one character.
fn single_char(token: &str) -> Option<char> {
    let mut chars = token.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// Parses a non-negative integer the way C's `strtoull` does with base 0: `0x` hex, leading
/// `0` octal, otherwise decimal.
fn parse_number(token: &str) -> Option<u64> {
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        if hex.is_empty() {
            return None;
        }
        return u64::from_str_radix(hex, 16).ok();
    }
    if token.len() > 1
        && let Some(oct) = token.strip_prefix('0')
    {
        return u64::from_str_radix(oct, 8).ok();
    }
    if token.starts_with('+') || token.starts_with('-') {
        return None;
    }
    token.parse::<u64>().ok()
}

/// Settings for a safe copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageOptions {
    /// Bytes per read during the copying phase. Rounded up to a whole number of sectors and
    /// capped at 64 MiB.
    pub copy_block: u32,
    /// Sector size in bytes. `None` uses the source's block size.
    pub sector_size: Option<u32>,
    /// How far to skip ahead after the first read error in a row, in bytes. Doubles with each
    /// error in a row. Zero turns skipping off.
    pub skip_min: u64,
    /// Largest skip in bytes. `None` uses 1% of the source, and never less than `skip_min`.
    pub skip_max: Option<u64>,
    /// How many times to retry bad sectors after scraping.
    pub retry_passes: u32,
    /// How often to save the mapfile while working.
    pub save_interval: Duration,
    /// How often to report progress. Zero reports after every read.
    pub progress_interval: Duration,
    /// How many cells the coarse map has.
    pub map_cells: usize,
}

impl Default for ImageOptions {
    fn default() -> Self {
        Self {
            copy_block: 1024 * 1024,
            sector_size: None,
            skip_min: 64 * 1024,
            skip_max: None,
            retry_passes: 0,
            save_interval: Duration::from_secs(10),
            progress_interval: Duration::from_millis(200),
            map_cells: 288,
        }
    }
}

/// What the progress callback wants next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep going.
    Continue,
    /// Save the mapfile and stop. The copy can be resumed later.
    Stop,
}

/// How one cell of the coarse map looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CellStatus {
    /// Nothing in this slice has been read yet.
    Unread,
    /// Every byte in this slice is saved.
    Good,
    /// Reads in this slice failed and nothing in it is saved.
    Bad,
    /// Some of this slice is saved and some is not.
    Partial,
}

/// A coarse picture of the rescue map: a fixed number of equal slices of the source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MapSummary {
    /// One status per slice, in order from the start of the source.
    pub cells: Vec<CellStatus>,
}

impl MapSummary {
    /// Summarises `map` (covering `total` bytes) into `cells` slices.
    pub fn from_map(map: &Mapfile, total: u64, cells: usize) -> Self {
        const GOOD: u8 = 1;
        const BAD: u8 = 2;
        const UNREAD: u8 = 4;
        let n = cells.min(1 << 20);
        if n == 0 {
            return Self::default();
        }
        if total == 0 {
            return Self {
                cells: vec![CellStatus::Unread; n],
            };
        }
        let mut flags = vec![0u8; n];
        let n128 = n as u128;
        let total128 = u128::from(total);
        // Cell `c` covers bytes `[c * total / n, (c + 1) * total / n)`; a byte at `p` is in
        // cell `p * n / total`.
        let cell_of = |p: u64| -> usize {
            let c = u128::from(p) * n128 / total128;
            usize::try_from(c).unwrap_or(n - 1).min(n - 1)
        };
        for e in map.entries() {
            if e.pos >= total {
                break;
            }
            let last = e.end().min(total).saturating_sub(1);
            let bit = match e.status {
                BlockStatus::Finished => GOOD,
                BlockStatus::NonTried => UNREAD,
                _ => BAD,
            };
            for f in flags
                .get_mut(cell_of(e.pos)..=cell_of(last))
                .into_iter()
                .flatten()
            {
                *f |= bit;
            }
        }
        // A source smaller than the cell count leaves some cells without bytes; show them like
        // the byte they sit on.
        let mut out = Vec::with_capacity(n);
        for (c, f) in flags.iter().enumerate() {
            let f = if *f == 0 {
                let byte = u128::from(c as u64) * total128 / n128;
                let byte = u64::try_from(byte).unwrap_or(u64::MAX);
                match map.status_at(byte) {
                    Some(BlockStatus::Finished) => GOOD,
                    Some(BlockStatus::NonTried) | None => UNREAD,
                    Some(_) => BAD,
                }
            } else {
                *f
            };
            out.push(if f == GOOD {
                CellStatus::Good
            } else if f == UNREAD {
                CellStatus::Unread
            } else if f & GOOD != 0 {
                CellStatus::Partial
            } else if f & BAD != 0 {
                CellStatus::Bad
            } else {
                CellStatus::Unread
            });
        }
        Self { cells: out }
    }
}

/// A progress report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageProgress {
    /// What the copy is doing.
    pub phase: Phase,
    /// Pass number within the phase, starting at 1.
    pub pass: u32,
    /// Bytes read and saved so far.
    pub rescued_bytes: u64,
    /// Bytes tried and not read so far (non-trimmed, non-scraped and bad sectors).
    pub bad_bytes: u64,
    /// Where the copy is reading now.
    pub pos: u64,
    /// Size of the source in bytes.
    pub total: u64,
    /// The coarse map for the UI.
    pub map: MapSummary,
}

/// How a safe copy ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageReport {
    /// Bytes read and saved.
    pub rescued_bytes: u64,
    /// Bytes that could not be read; they are zeros in the image.
    pub bad_bytes: u64,
    /// Size of the source in bytes.
    pub total: u64,
    /// True when every phase ran; false when the progress callback stopped the copy.
    pub finished: bool,
    /// How many reads failed during this run.
    pub read_errors: u64,
    /// True when an earlier mapfile was picked up.
    pub resumed: bool,
}

/// Why a safe copy could not run.
#[derive(Debug, thiserror::Error)]
pub enum ImageError {
    /// Reading or writing the image or mapfile failed. (Read errors on the source are not
    /// errors; they are recorded in the map.)
    #[error(transparent)]
    Io(#[from] io::Error),
    /// The mapfile could not be read.
    #[error(transparent)]
    Mapfile(#[from] MapfileError),
    /// The mapfile describes a larger source than this one, so it belongs to another drive.
    #[error("the mapfile covers {mapfile} bytes but the source has only {source_len}")]
    SizeMismatch {
        /// Bytes covered by the mapfile.
        mapfile: u64,
        /// Bytes in the source.
        source_len: u64,
    },
    /// The image and mapfile paths are the same file.
    #[error("the image and the mapfile must be different files")]
    SamePath,
}

/// Copies a source to an image file, phase by phase, keeping a resumable mapfile.
pub struct Imager<'a> {
    source: &'a dyn BlockSource,
    map_path: PathBuf,
    opts: ImageOptions,
    map: Mapfile,
    dest: File,
    total: u64,
    sector: u64,
    block: u64,
    skip_min: u64,
    skip_max: u64,
    buf: Vec<u8>,
    last_save: Instant,
    last_progress: Option<Instant>,
    read_errors: u64,
    resumed: bool,
}

impl std::fmt::Debug for Imager<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Imager")
            .field("source", &self.source.describe())
            .field("map_path", &self.map_path)
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

impl<'a> Imager<'a> {
    /// Prepares a safe copy of `source` into `dest_image`, tracked by `mapfile`.
    ///
    /// When `mapfile` exists the copy resumes from it: finished areas are never read again.
    /// Otherwise a new map is started and `dest_image` is created (or emptied) and sized to
    /// the source, so unread areas read back as zeros.
    ///
    /// The caller must make sure `dest_image` is not on the source drive; see
    /// [`same_volume`].
    pub fn new(
        source: &'a dyn BlockSource,
        dest_image: PathBuf,
        mapfile: PathBuf,
        opts: ImageOptions,
    ) -> Result<Self, ImageError> {
        if dest_image == mapfile {
            return Err(ImageError::SamePath);
        }
        let total = source.len();
        let (map, resumed) = if mapfile.exists() {
            let mut map = Mapfile::load(&mapfile)?;
            let extent = map.extent();
            if extent > total {
                return Err(ImageError::SizeMismatch {
                    mapfile: extent,
                    source_len: total,
                });
            }
            map.extend_to(total);
            (map, true)
        } else {
            (Mapfile::new(total), false)
        };
        let dest = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&dest_image)?;
        if !resumed {
            // A fresh copy starts from an empty file so skipped areas are zeros.
            dest.set_len(0)?;
        }
        if dest.metadata()?.len() < total {
            dest.set_len(total)?;
        }

        let sector = u64::from(
            match opts.sector_size.unwrap_or_else(|| source.block_size()) {
                0 => 512,
                s => s,
            },
        );
        let block = u64::from(opts.copy_block.clamp(1, MAX_COPY_BLOCK));
        let block = round_up(block, sector).max(sector);
        let skip_min = round_up(opts.skip_min, sector);
        let skip_max = opts
            .skip_max
            .unwrap_or(total / 100)
            .max(skip_min)
            .min(round_up(total, sector).max(skip_min));
        let buf_len = usize::try_from(block)
            .unwrap_or(usize::MAX)
            .min(MAX_COPY_BLOCK as usize);
        Ok(Self {
            source,
            map_path: mapfile,
            opts,
            map,
            dest,
            total,
            sector,
            block,
            skip_min,
            skip_max,
            buf: vec![0u8; buf_len],
            last_save: Instant::now(),
            last_progress: None,
            read_errors: 0,
            resumed,
        })
    }

    /// The current rescue map.
    pub fn map(&self) -> &Mapfile {
        &self.map
    }

    /// True when an earlier mapfile was picked up.
    pub fn resumed(&self) -> bool {
        self.resumed
    }

    /// A progress report for the current state.
    pub fn progress(&self) -> ImageProgress {
        ImageProgress {
            phase: self.map.phase,
            pass: self.map.pass,
            rescued_bytes: self.map.rescued_bytes(),
            bad_bytes: self.map.failed_bytes(),
            pos: self.map.current_pos,
            total: self.total,
            map: MapSummary::from_map(&self.map, self.total, self.opts.map_cells),
        }
    }

    /// Runs every phase in turn. `progress` is called at the configured interval and can stop
    /// the copy; the mapfile is saved either way.
    pub fn run(
        &mut self,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
    ) -> Result<ImageReport, ImageError> {
        let finished = self.run_phases(progress)?;
        if finished {
            self.map.phase = Phase::Finished;
            self.map.pass = 1;
            self.map.current_pos = self.total;
        }
        self.save()?;
        let report = self.progress();
        let _ = progress(&report);
        Ok(ImageReport {
            rescued_bytes: report.rescued_bytes,
            bad_bytes: report.bad_bytes,
            total: self.total,
            finished,
            read_errors: self.read_errors,
            resumed: self.resumed,
        })
    }

    fn run_phases(
        &mut self,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
    ) -> Result<bool, ImageError> {
        if self.tick(progress, true)? == Flow::Stop {
            return Ok(false);
        }
        if !self.copy_pass(1, true, progress)? || !self.copy_pass(2, false, progress)? {
            return Ok(false);
        }
        self.save()?;
        if !self.trim(progress)? {
            return Ok(false);
        }
        self.save()?;
        if !self.sector_pass(Phase::Scraping, 1, BlockStatus::NonScraped, progress)? {
            return Ok(false);
        }
        for pass in 1..=self.opts.retry_passes {
            self.save()?;
            if !self.sector_pass(Phase::Retrying, pass, BlockStatus::BadSector, progress)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// One forward pass over non-tried areas in large blocks. Returns false when stopped.
    fn copy_pass(
        &mut self,
        pass: u32,
        skipping: bool,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
    ) -> Result<bool, ImageError> {
        self.map.phase = Phase::Copying;
        self.map.pass = pass;
        let mut pos = 0u64;
        let mut skip = self.skip_min;
        while let Some((start, end)) = self.map.find(pos, BlockStatus::NonTried) {
            let len = (end - start).min(self.block);
            self.map.current_pos = start;
            let after = start.saturating_add(len);
            if self.read_and_store(start, len)? {
                self.map.set(start, len, BlockStatus::Finished);
                skip = self.skip_min;
                pos = after;
            } else {
                self.map.set(start, len, BlockStatus::NonTrimmed);
                if skipping && skip > 0 {
                    pos = after.saturating_add(skip).min(end);
                    skip = skip.saturating_mul(2).min(self.skip_max);
                } else {
                    pos = after;
                }
            }
            if self.tick(progress, false)? == Flow::Stop {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Trims every non-trimmed area from both edges. Returns false when stopped.
    fn trim(
        &mut self,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
    ) -> Result<bool, ImageError> {
        self.map.phase = Phase::Trimming;
        self.map.pass = 1;
        let mut pos = 0u64;
        while let Some((start, end)) = self.map.find(pos, BlockStatus::NonTrimmed) {
            pos = end;
            // Forward from the leading edge.
            let mut front = start;
            let mut middle_start = end;
            while front < end {
                let n = self.sector_len(front, end);
                self.map.current_pos = front;
                let ok = self.read_and_store(front, n)?;
                let next = front.saturating_add(n);
                if ok {
                    self.map.set(front, n, BlockStatus::Finished);
                    front = next;
                } else {
                    self.map.set(front, n, BlockStatus::BadSector);
                    middle_start = next;
                    front = end;
                }
                if self.tick(progress, false)? == Flow::Stop {
                    return Ok(false);
                }
            }
            if middle_start >= end {
                continue;
            }
            // Backward from the trailing edge.
            let mut back = end;
            while back > middle_start {
                let sector_start = self.prev_boundary(back).max(middle_start);
                let n = back - sector_start;
                self.map.current_pos = sector_start;
                if self.read_and_store(sector_start, n)? {
                    self.map.set(sector_start, n, BlockStatus::Finished);
                    back = sector_start;
                } else {
                    self.map.set(sector_start, n, BlockStatus::BadSector);
                    back = sector_start;
                    break;
                }
                if self.tick(progress, false)? == Flow::Stop {
                    return Ok(false);
                }
            }
            if back > middle_start {
                self.map
                    .set(middle_start, back - middle_start, BlockStatus::NonScraped);
            }
        }
        Ok(true)
    }

    /// Reads every area with `status` one sector at a time; good sectors become finished and
    /// failures become bad sectors. Used for scraping and retrying. Returns false when
    /// stopped.
    fn sector_pass(
        &mut self,
        phase: Phase,
        pass: u32,
        status: BlockStatus,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
    ) -> Result<bool, ImageError> {
        self.map.phase = phase;
        self.map.pass = pass;
        let mut pos = 0u64;
        while let Some((start, end)) = self.map.find(pos, status) {
            pos = end;
            let mut at = start;
            while at < end {
                let n = self.sector_len(at, end);
                self.map.current_pos = at;
                let new_status = if self.read_and_store(at, n)? {
                    BlockStatus::Finished
                } else {
                    BlockStatus::BadSector
                };
                self.map.set(at, n, new_status);
                at = at.saturating_add(n);
                if self.tick(progress, false)? == Flow::Stop {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Bytes from `pos` to the next sector boundary, capped at `limit`.
    fn sector_len(&self, pos: u64, limit: u64) -> u64 {
        let next = (pos / self.sector)
            .saturating_add(1)
            .saturating_mul(self.sector);
        next.min(limit)
            .saturating_sub(pos)
            .max(1)
            .min(limit.saturating_sub(pos))
    }

    /// The sector boundary strictly before `pos` (or the one `pos` sits in).
    fn prev_boundary(&self, pos: u64) -> u64 {
        let rem = pos % self.sector;
        if rem == 0 {
            pos.saturating_sub(self.sector)
        } else {
            pos - rem
        }
    }

    /// Reads `len` bytes at `pos` from the source and writes them to the image. Returns
    /// false when the source read fails or comes up short. Errors only when the image cannot
    /// be written.
    fn read_and_store(&mut self, pos: u64, len: u64) -> io::Result<bool> {
        let Ok(len) = usize::try_from(len) else {
            return Ok(false);
        };
        let Some(buf) = self.buf.get_mut(..len) else {
            return Ok(false);
        };
        match self.source.read_at(pos, buf) {
            Ok(n) if n == len => {
                write_all_at(&self.dest, buf, pos)?;
                Ok(true)
            }
            Ok(_) | Err(_) => {
                self.read_errors = self.read_errors.saturating_add(1);
                Ok(false)
            }
        }
    }

    /// Saves the map when due and reports progress when due.
    fn tick(
        &mut self,
        progress: &mut dyn FnMut(&ImageProgress) -> Flow,
        force: bool,
    ) -> Result<Flow, ImageError> {
        let now = Instant::now();
        if now.duration_since(self.last_save) >= self.opts.save_interval {
            self.save()?;
        }
        let due = force
            || self.opts.progress_interval.is_zero()
            || self
                .last_progress
                .is_none_or(|t| now.duration_since(t) >= self.opts.progress_interval);
        if !due {
            return Ok(Flow::Continue);
        }
        self.last_progress = Some(now);
        let report = self.progress();
        let flow = progress(&report);
        if flow == Flow::Stop {
            self.save()?;
        }
        Ok(flow)
    }

    /// Flushes the image, then writes the mapfile atomically.
    fn save(&mut self) -> io::Result<()> {
        self.dest.sync_data()?;
        self.map.save_atomic(&self.map_path)?;
        self.last_save = Instant::now();
        Ok(())
    }
}

/// Rounds `value` up to a multiple of `unit` (saturating).
fn round_up(value: u64, unit: u64) -> u64 {
    if unit == 0 {
        return value;
    }
    match value % unit {
        0 => value,
        rem => value.saturating_add(unit - rem),
    }
}

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = buf.get(n..).unwrap_or(&[]);
        offset = offset.saturating_add(n as u64);
    }
    Ok(())
}

/// True when `a` and `b` live on the same volume.
///
/// Paths that do not exist yet (such as an image about to be created) are judged by their
/// nearest existing parent folder. On Unix this compares device ids; when `a` is a device node
/// (such as `/dev/rdisk4`) its own device number is compared with the volume holding `b`.
/// Comparing a whole-disk node with a volume on one of its partitions needs the caller's
/// knowledge of the disk layout. Elsewhere it compares the root of the canonical paths
/// (for example the drive letter on Windows).
pub fn same_volume(a: &Path, b: &Path) -> io::Result<bool> {
    let a = nearest_existing(a)?;
    let b = nearest_existing(b)?;
    same_volume_existing(&a, &b)
}

#[cfg(unix)]
fn same_volume_existing(a: &Path, b: &Path) -> io::Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let ma = std::fs::metadata(a)?;
    let mb = std::fs::metadata(b)?;
    let id = |m: &std::fs::Metadata| {
        let t = m.file_type();
        if t.is_block_device() || t.is_char_device() {
            m.rdev()
        } else {
            m.dev()
        }
    };
    Ok(id(&ma) == id(&mb))
}

#[cfg(not(unix))]
fn same_volume_existing(a: &Path, b: &Path) -> io::Result<bool> {
    let a = std::fs::canonicalize(a)?;
    let b = std::fs::canonicalize(b)?;
    Ok(path_root(&a) == path_root(&b))
}

/// The prefix and root of a path, such as `\\?\C:\`.
#[cfg_attr(unix, allow(dead_code))]
fn path_root(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        .collect()
}

/// `path` if it exists, otherwise its nearest existing ancestor.
fn nearest_existing(path: &Path) -> io::Result<PathBuf> {
    let mut current = if path.is_relative() {
        std::env::current_dir()?.join(path)
    } else {
        path.to_path_buf()
    };
    loop {
        if current.exists() {
            return Ok(current);
        }
        if !current.pop() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "no part of the path exists",
            ));
        }
    }
}

#[cfg(test)]
// Byte ranges are the natural way to name bad areas in these tests.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use crate::source::MemSource;
    use std::ops::Range;
    use std::sync::Mutex;

    /// Wraps a [`MemSource`] and fails reads that touch configured byte ranges. Flaky ranges
    /// fail a set number of times and then read normally. Every read is recorded.
    struct FaultSource {
        inner: MemSource,
        bad: Vec<Range<u64>>,
        flaky: Mutex<Vec<(Range<u64>, u32)>>,
        reads: Mutex<Vec<Range<u64>>>,
        block: u32,
    }

    impl FaultSource {
        fn new(data: Vec<u8>, bad: Vec<Range<u64>>) -> Self {
            Self {
                inner: MemSource(data),
                bad,
                flaky: Mutex::new(Vec::new()),
                reads: Mutex::new(Vec::new()),
                block: 512,
            }
        }

        fn take_reads(&self) -> Vec<Range<u64>> {
            std::mem::take(&mut *self.reads.lock().unwrap())
        }
    }

    fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
        a.start < b.end && b.start < a.end
    }

    impl BlockSource for FaultSource {
        fn len(&self) -> u64 {
            self.inner.len()
        }
        fn block_size(&self) -> u32 {
            self.block
        }
        fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
            let r = offset..offset + buf.len() as u64;
            self.reads.lock().unwrap().push(r.clone());
            if self.bad.iter().any(|b| overlaps(b, &r)) {
                return Err(io::Error::other("injected bad sector"));
            }
            let mut flaky = self.flaky.lock().unwrap();
            let mut fail = false;
            for (range, left) in flaky.iter_mut() {
                if overlaps(range, &r) && *left > 0 {
                    *left -= 1;
                    fail = true;
                }
            }
            if fail {
                return Err(io::Error::other("injected flaky read"));
            }
            self.inner.read_at(offset, buf)
        }
        fn describe(&self) -> String {
            "fault source".into()
        }
    }

    /// Small deterministic pseudo-random generator (xorshift64*).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            if n == 0 { 0 } else { self.next() % n }
        }
        fn bytes(&mut self, n: usize) -> Vec<u8> {
            (0..n).map(|_| self.next() as u8).collect()
        }
    }

    fn test_opts() -> ImageOptions {
        ImageOptions {
            copy_block: 64 * 1024,
            progress_interval: Duration::ZERO,
            save_interval: Duration::from_secs(3600),
            ..ImageOptions::default()
        }
    }

    fn run_to_end(src: &dyn BlockSource, dir: &Path, opts: ImageOptions) -> ImageReport {
        let mut imager = Imager::new(src, dir.join("card.img"), dir.join("card.map"), opts)
            .expect("imager starts");
        imager.run(&mut |_| Flow::Continue).expect("copy runs")
    }

    fn bad_ranges(map: &Mapfile) -> Vec<Range<u64>> {
        map.entries()
            .iter()
            .filter(|e| e.status == BlockStatus::BadSector)
            .map(|e| e.pos..e.end())
            .collect()
    }

    #[test]
    fn healthy_source_copies_byte_exact() {
        let data = Rng(1).bytes(3 * 1024 * 1024 + 700);
        let src = FaultSource::new(data.clone(), vec![]);
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        assert!(report.finished);
        assert_eq!(report.rescued_bytes, data.len() as u64);
        assert_eq!(report.bad_bytes, 0);
        assert_eq!(std::fs::read(dir.path().join("card.img")).unwrap(), data);
        let map = Mapfile::load(&dir.path().join("card.map")).unwrap();
        assert_eq!(map.phase, Phase::Finished);
        assert_eq!(map.entries().len(), 1);
    }

    #[test]
    fn bad_sectors_are_marked_exactly_and_left_as_zeros() {
        let data = Rng(2).bytes(4 * 1024 * 1024);
        let bad = vec![
            1000 * 512..1003 * 512,
            5000 * 512..5001 * 512,
            7000 * 512..7002 * 512,
        ];
        let src = FaultSource::new(data.clone(), bad.clone());
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        assert!(report.finished);
        assert_eq!(report.bad_bytes, 6 * 512);
        assert_eq!(report.rescued_bytes, data.len() as u64 - 6 * 512);

        let map = Mapfile::load(&dir.path().join("card.map")).unwrap();
        assert_eq!(bad_ranges(&map), bad);
        assert!(
            map.entries()
                .iter()
                .all(|e| matches!(e.status, BlockStatus::Finished | BlockStatus::BadSector))
        );

        let image = std::fs::read(dir.path().join("card.img")).unwrap();
        assert_eq!(image.len(), data.len());
        for (i, (got, want)) in image.iter().zip(&data).enumerate() {
            let i = i as u64;
            if bad.iter().any(|b| b.contains(&i)) {
                assert_eq!(*got, 0, "byte {i} in a bad sector should be zero");
            } else {
                assert_eq!(got, want, "byte {i} should match the source");
            }
        }
    }

    #[test]
    fn retry_pass_rescues_flaky_sectors() {
        let data = Rng(3).bytes(1024 * 1024);
        let flaky = 300 * 512..301 * 512;

        // Without a retry pass the flaky sector ends up bad.
        let src = FaultSource::new(data.clone(), vec![]);
        *src.flaky.lock().unwrap() = vec![(flaky.clone(), 2)];
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        assert_eq!(report.bad_bytes, 512);

        // With one retry pass it is rescued: copy and trim fail, the retry succeeds.
        let src = FaultSource::new(data.clone(), vec![]);
        *src.flaky.lock().unwrap() = vec![(flaky, 2)];
        let dir = tempfile::tempdir().unwrap();
        let opts = ImageOptions {
            retry_passes: 1,
            ..test_opts()
        };
        let report = run_to_end(&src, dir.path(), opts);
        assert!(report.finished);
        assert_eq!(report.bad_bytes, 0);
        assert_eq!(std::fs::read(dir.path().join("card.img")).unwrap(), data);
    }

    #[test]
    fn large_bad_area_is_trimmed_and_scraped() {
        // A bad area wider than a copy block, with good sectors scattered inside it that only
        // scraping reaches.
        let data = Rng(4).bytes(2 * 1024 * 1024);
        let bad = vec![
            200 * 512..260 * 512,
            262 * 512..400 * 512,
            401 * 512..600 * 512,
        ];
        let src = FaultSource::new(data.clone(), bad.clone());
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        let map = Mapfile::load(&dir.path().join("card.map")).unwrap();
        assert_eq!(bad_ranges(&map), bad);
        assert_eq!(report.rescued_bytes, data.len() as u64 - 397 * 512);
        let image = std::fs::read(dir.path().join("card.img")).unwrap();
        assert_eq!(&image[260 * 512..262 * 512], &data[260 * 512..262 * 512]);
        assert_eq!(&image[400 * 512..401 * 512], &data[400 * 512..401 * 512]);
    }

    #[test]
    fn resume_after_stop_does_not_reread_finished_areas() {
        let data = Rng(5).bytes(4 * 1024 * 1024);
        let bad = vec![2000 * 512..2004 * 512];
        let src = FaultSource::new(data.clone(), bad.clone());
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("card.img");
        let map_path = dir.path().join("card.map");

        let mut imager = Imager::new(&src, img.clone(), map_path.clone(), test_opts()).unwrap();
        let report = imager
            .run(&mut |p| {
                if p.rescued_bytes >= 2 * 1024 * 1024 {
                    Flow::Stop
                } else {
                    Flow::Continue
                }
            })
            .unwrap();
        assert!(!report.finished);
        let saved = Mapfile::load(&map_path).unwrap();
        assert_eq!(saved, *imager.map());
        let done_first: Vec<Range<u64>> = saved
            .entries()
            .iter()
            .filter(|e| e.status == BlockStatus::Finished)
            .map(|e| e.pos..e.end())
            .collect();
        assert!(!done_first.is_empty());
        src.take_reads();

        let mut imager = Imager::new(&src, img.clone(), map_path.clone(), test_opts()).unwrap();
        assert!(imager.resumed());
        let report = imager.run(&mut |_| Flow::Continue).unwrap();
        assert!(report.finished && report.resumed);
        let second_reads = src.take_reads();
        assert!(!second_reads.is_empty());
        for r in &second_reads {
            assert!(
                !done_first.iter().any(|d| overlaps(d, r)),
                "read {r:?} touched an area finished before the stop"
            );
        }
        let total_second: u64 = second_reads.iter().map(|r| r.end - r.start).sum();
        assert!(total_second < data.len() as u64);

        let map = Mapfile::load(&map_path).unwrap();
        assert_eq!(bad_ranges(&map), bad);
        let image = std::fs::read(&img).unwrap();
        assert_eq!(&image[..2000 * 512], &data[..2000 * 512]);
        assert_eq!(&image[2004 * 512..], &data[2004 * 512..]);
    }

    #[test]
    fn mapfile_round_trips() {
        let mut map = Mapfile::new(10_000_000);
        map.set(0, 1_000_000, BlockStatus::Finished);
        map.set(1_000_000, 65_536, BlockStatus::NonTrimmed);
        map.set(2_000_000, 512, BlockStatus::BadSector);
        map.set(2_000_512, 4096, BlockStatus::NonScraped);
        map.set(9_999_000, 1000, BlockStatus::Finished);
        map.current_pos = 2_000_000;
        map.phase = Phase::Trimming;
        map.pass = 3;
        let text = map.to_text();
        assert_eq!(Mapfile::parse(&text).unwrap(), map);
        // Merging keeps the map minimal: setting a range back merges it with neighbours.
        map.set(1_000_000, 1_000_000, BlockStatus::Finished);
        assert_eq!(map.entries()[0].size, 2_000_000);
        assert_eq!(Mapfile::parse(&map.to_text()).unwrap(), map);
    }

    #[test]
    fn mapfile_uses_gnu_syntax() {
        let mut map = Mapfile::new(0x10000);
        map.set(0x1000, 0x200, BlockStatus::BadSector);
        map.set(0, 0x1000, BlockStatus::Finished);
        map.current_pos = 0x1200;
        map.phase = Phase::Scraping;
        map.pass = 1;
        let text = map.to_text();
        let lines: Vec<&str> = text.lines().collect();

        let first_data = lines.iter().position(|l| !l.starts_with('#')).unwrap();
        assert!(first_data >= 1, "comment lines come first");
        assert!(lines[..first_data].iter().all(|l| l.starts_with("# ")));

        let status: Vec<&str> = lines[first_data].split_whitespace().collect();
        assert_eq!(status, ["0x00001200", "/", "1"]);
        assert!(lines[first_data + 1].starts_with('#'));
        let blocks: Vec<Vec<&str>> = lines[first_data + 2..]
            .iter()
            .map(|l| l.split_whitespace().collect())
            .collect();
        assert_eq!(
            blocks,
            [
                ["0x00000000", "0x00001000", "+"],
                ["0x00001000", "0x00000200", "-"],
                ["0x00001200", "0x0000EE00", "?"],
            ]
        );
        assert!(lines[first_data + 2].starts_with("0x00000000  0x00001000  +"));
    }

    #[test]
    fn parses_a_gnu_ddrescue_mapfile() {
        let text = "\
# Mapfile. Created by GNU ddrescue version 1.27
# Command line: ddrescue -d /dev/sdb card.img card.map
# Start time:   2026-01-01 10:00:00
# Current time: 2026-01-01 10:05:00
# Copying non-tried blocks... Pass 1 (forwards)
# current_pos  current_status  current_pass
0x00120000     ?               1
#      pos        size  status
0x00000000  0x00100000  +
0x00100000  0x00010000  *
0x00110000  0x00010000  ?
0x00120000  0x00000200  -
0x00120200  0x00000E00  ?
";
        let map = Mapfile::parse(text).unwrap();
        assert_eq!(map.current_pos, 0x120000);
        assert_eq!(map.phase, Phase::Copying);
        assert_eq!(map.pass, 1);
        assert_eq!(map.extent(), 0x121000);
        assert_eq!(map.entries().len(), 5);
        assert_eq!(map.bytes_with(BlockStatus::BadSector), 0x200);

        // Older mapfiles have no pass number; decimal and octal numbers are accepted.
        let old = "0 + \n0 1024 +\n1024 0100 -\n";
        let map = Mapfile::parse(old).unwrap();
        assert_eq!(map.pass, 1);
        assert_eq!(map.entries()[1].size, 64);

        // A gap before a block becomes non-tried; overlaps are refused.
        let gap = Mapfile::parse("0 ?\n0x200 0x200 +\n").unwrap();
        assert_eq!(gap.entries()[0].status, BlockStatus::NonTried);
        assert_eq!(
            Mapfile::parse("0 ?\n0 0x400 +\n0x200 0x200 -\n"),
            Err(MapfileError::Overlap { line: 3 })
        );
        assert_eq!(
            Mapfile::parse("# nothing\n"),
            Err(MapfileError::MissingStatusLine)
        );
        assert!(Mapfile::parse("0 ?\n0xFFFFFFFFFFFFFFFF 2 +\n").is_err());
        assert!(Mapfile::parse("0 X\n").is_err());
        assert!(Mapfile::parse("0 ? 1\n0 10 +x\n").is_err());
    }

    #[test]
    fn mapfile_larger_than_source_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let map_path = dir.path().join("card.map");
        Mapfile::new(1 << 20).save_atomic(&map_path).unwrap();
        let src = MemSource(vec![0; 4096]);
        let err = Imager::new(&src, dir.path().join("card.img"), map_path, test_opts());
        assert!(matches!(err, Err(ImageError::SizeMismatch { .. })));
    }

    #[test]
    fn same_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x");
        let src = MemSource(vec![0; 4096]);
        assert!(matches!(
            Imager::new(&src, p.clone(), p, test_opts()),
            Err(ImageError::SamePath)
        ));
    }

    #[test]
    fn summary_has_fixed_cells_with_statuses() {
        let total = 288 * 4096u64;
        let mut map = Mapfile::new(total);
        map.set(0, 100 * 4096, BlockStatus::Finished);
        map.set(100 * 4096, 4096, BlockStatus::BadSector);
        map.set(101 * 4096, 2048, BlockStatus::Finished);
        let s = MapSummary::from_map(&map, total, 288);
        assert_eq!(s.cells.len(), 288);
        assert!(s.cells[..100].iter().all(|c| *c == CellStatus::Good));
        assert_eq!(s.cells[100], CellStatus::Bad);
        assert_eq!(s.cells[101], CellStatus::Partial);
        assert!(s.cells[102..].iter().all(|c| *c == CellStatus::Unread));

        // A source smaller than the cell count still fills every cell.
        let mut tiny = Mapfile::new(10);
        tiny.set(0, 5, BlockStatus::Finished);
        let s = MapSummary::from_map(&tiny, 10, 288);
        assert_eq!(s.cells.len(), 288);
        assert_eq!(s.cells[0], CellStatus::Good);
        assert_eq!(s.cells[287], CellStatus::Unread);
        assert_eq!(MapSummary::from_map(&Mapfile::new(0), 0, 8).cells.len(), 8);
    }

    #[test]
    fn progress_reports_card_map() {
        let data = Rng(6).bytes(512 * 1024);
        let src = FaultSource::new(data, vec![0..512]);
        let dir = tempfile::tempdir().unwrap();
        let mut imager = Imager::new(
            &src,
            dir.path().join("a.img"),
            dir.path().join("a.map"),
            test_opts(),
        )
        .unwrap();
        let mut last = None;
        imager
            .run(&mut |p| {
                last = Some(p.clone());
                Flow::Continue
            })
            .unwrap();
        let last = last.unwrap();
        assert_eq!(last.phase, Phase::Finished);
        assert_eq!(last.map.cells.len(), 288);
        assert_eq!(last.map.cells[0], CellStatus::Partial);
        assert_eq!(last.map.cells[287], CellStatus::Good);
        assert_eq!(last.rescued_bytes + last.bad_bytes, last.total);
    }

    #[test]
    fn odd_sized_source_with_bad_tail() {
        let data = Rng(7).bytes(10_000);
        let src = FaultSource::new(data.clone(), vec![9_990..10_000]);
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        assert!(report.finished);
        // The bad bytes sit in the short last sector (9728..10000).
        let map = Mapfile::load(&dir.path().join("card.map")).unwrap();
        assert_eq!(bad_ranges(&map), vec![9728..10_000]);
        let image = std::fs::read(dir.path().join("card.img")).unwrap();
        assert_eq!(&image[..9728], &data[..9728]);
    }

    #[test]
    fn empty_source_finishes() {
        let src = MemSource(Vec::new());
        let dir = tempfile::tempdir().unwrap();
        let report = run_to_end(&src, dir.path(), test_opts());
        assert!(report.finished);
        assert_eq!(report.total, 0);
    }

    #[test]
    fn same_volume_compares_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        std::fs::write(&a, b"x").unwrap();
        assert!(same_volume(&a, &dir.path().join("not-yet/b.img")).unwrap());
        assert!(same_volume(&a, dir.path()).unwrap());
        assert_eq!(path_root(Path::new("/a/b")), vec![Component::RootDir]);
    }

    #[test]
    fn fuzz_mapfile_text_never_panics() {
        let mut rng = Rng(0xDEAD_BEEF);
        let alphabet = b"0123456789abcdefxX?*/-+FG# \n\t\r";
        for _ in 0..3000 {
            let len = rng.below(400) as usize;
            let text: String = (0..len)
                .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize] as char)
                .collect();
            if let Ok(map) = Mapfile::parse(&text) {
                // Whatever parses must write and parse back to the same map.
                assert_eq!(Mapfile::parse(&map.to_text()).unwrap(), map);
            }
            let raw = rng.bytes(len);
            let _ = Mapfile::parse(&String::from_utf8_lossy(&raw));
        }
    }

    #[test]
    fn fuzz_random_faults_keep_invariants() {
        let mut rng = Rng(42);
        for round in 0..25 {
            let len = 4096 + rng.below(300_000) as usize;
            let data = rng.bytes(len);
            let bad: Vec<Range<u64>> = (0..rng.below(6))
                .map(|_| {
                    let s = rng.below(len as u64);
                    s..(s + 1 + rng.below(20_000)).min(len as u64)
                })
                .collect();
            let src = FaultSource::new(data.clone(), bad.clone());
            *src.flaky.lock().unwrap() = (0..rng.below(4))
                .map(|_| {
                    let s = rng.below(len as u64);
                    (s..s + 1 + rng.below(2000), rng.below(4) as u32)
                })
                .collect();
            let dir = tempfile::tempdir().unwrap();
            let opts = ImageOptions {
                copy_block: 512 + rng.below(70_000) as u32,
                skip_min: rng.below(50_000),
                retry_passes: rng.below(3) as u32,
                ..test_opts()
            };
            let report = run_to_end(&src, dir.path(), opts);
            assert!(report.finished, "round {round}");
            assert_eq!(report.rescued_bytes + report.bad_bytes, len as u64);
            let map = Mapfile::load(&dir.path().join("card.map")).unwrap();
            let image = std::fs::read(dir.path().join("card.img")).unwrap();
            for e in map.entries() {
                let r = e.pos as usize..e.end() as usize;
                match e.status {
                    BlockStatus::Finished => assert_eq!(&image[r.clone()], &data[r]),
                    BlockStatus::BadSector => {
                        assert!(image[r].iter().all(|b| *b == 0));
                    }
                    other => panic!("unexpected status {other:?} after a full run"),
                }
            }
        }
    }
}
