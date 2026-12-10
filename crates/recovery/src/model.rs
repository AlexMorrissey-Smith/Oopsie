//! The data every part of Oopsie shares: what was found, where its bytes are, and how sure we
//! are it will open.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A stretch of bytes on the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Run {
    /// Byte offset on the source.
    pub offset: u64,
    /// Length in bytes.
    pub len: u64,
}

impl Run {
    /// The byte just past the end of the run, saturating.
    pub fn end(&self) -> u64 {
        self.offset.saturating_add(self.len)
    }
}

/// How a file was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Origin {
    /// From the file system's own records: the name and folder are original.
    FileSystem,
    /// From the folders left behind after a quick format: the name is original, the folder may be.
    Orphan,
    /// From raw data by its signature: no original name.
    Carved,
}

/// What kind of file it is, in the words the UI uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, PartialOrd, Ord)]
pub enum Kind {
    /// A JPEG, HEIF, PNG or similar.
    Photo,
    /// A camera RAW file.
    Raw,
    /// A video.
    Video,
    /// Sound.
    Audio,
    /// PDF, office documents, text.
    Document,
    /// Zip and other archives.
    Archive,
    /// Anything else.
    Other,
}

impl Kind {
    /// Classifies a lower-case extension.
    pub fn from_ext(ext: &str) -> Self {
        let ext = ext.to_ascii_lowercase();
        match ext.as_str() {
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "heic" | "heif" | "webp" | "tif" | "tiff"
            | "psd" | "avif" | "jxl" => Self::Photo,
            "cr2" | "cr3" | "crw" | "nef" | "nrw" | "arw" | "srf" | "sr2" | "dng" | "raf"
            | "orf" | "rw2" | "pef" | "x3f" | "srw" | "erf" | "mrw" | "kdc" | "dcr" | "3fr"
            | "fff" | "iiq" | "mef" | "mos" | "rwl" | "raw" => Self::Raw,
            "mov" | "mp4" | "m4v" | "avi" | "mts" | "m2ts" | "mkv" | "3gp" | "mpg" | "mpeg"
            | "wmv" | "flv" | "webm" | "mxf" | "r3d" | "braw" | "insv" | "lrv" => Self::Video,
            "mp3" | "wav" | "aif" | "aiff" | "m4a" | "flac" | "ogg" | "wma" | "aac" => Self::Audio,
            "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "rtf"
            | "txt" | "key" | "pages" | "numbers" | "indd" => Self::Document,
            "zip" | "rar" | "7z" | "gz" | "tar" | "bz2" | "xz" | "dmg" => Self::Archive,
            _ => Self::Other,
        }
    }

    /// True for the kinds a photographer means by "my photos and videos".
    pub fn is_photo_or_video(self) -> bool {
        matches!(self, Self::Photo | Self::Raw | Self::Video)
    }
}

/// How likely a file is to open, with the reason. Earned by a check, not guessed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// A preview decoded and the file's structure checks out.
    OpensFine,
    /// Part of the file is missing or wrong.
    PartlyDamaged(String),
    /// The start of the file no longer looks like this kind of file.
    ProbablyDamaged(String),
    /// Not checked yet.
    NotChecked,
}

impl Verdict {
    /// True when the default "save what opens fine" should include the file.
    pub fn is_good(&self) -> bool {
        matches!(self, Self::OpensFine | Self::NotChecked)
    }
}

/// Photo details read from the file's metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoInfo {
    /// Camera make and model, e.g. "Canon EOS R6".
    pub camera: Option<String>,
    /// Lens model.
    pub lens: Option<String>,
    /// Capture time as `YYYY-MM-DD HH:MM:SS` local time, as the camera wrote it.
    pub taken: Option<String>,
    /// Pixel size.
    pub width: Option<u32>,
    /// Pixel size.
    pub height: Option<u32>,
    /// The camera's own file number, when it can be found.
    pub file_number: Option<u32>,
    /// The name the camera gave the file, rebuilt from its own file number when the original
    /// name is lost (see [`crate::camera_numbers`]).
    #[serde(default)]
    pub camera_name: Option<String>,
    /// The camera maker's private information block, kept while scanning so a lost photo's
    /// own number can be found in it. Not saved.
    #[serde(skip)]
    pub maker_block: Option<std::sync::Arc<[u8]>>,
}

/// One file Oopsie found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// Stable id within a scan.
    pub id: u64,
    /// Original name if known, else a name Oopsie made.
    pub name: String,
    /// True when `name` is the file's real name.
    pub name_is_original: bool,
    /// Original folder path on the drive, `/`-separated, if known (`DCIM/100CANON`).
    pub folder: Option<String>,
    /// Lower-case extension without the dot.
    pub ext: String,
    /// What kind of file.
    pub kind: Kind,
    /// Size in bytes.
    pub size: u64,
    /// Where the bytes are on the source, in order.
    pub runs: Vec<Run>,
    /// How it was found.
    pub origin: Origin,
    /// True if the file system says it was deleted.
    pub deleted: bool,
    /// Modified time from the file system, as `YYYY-MM-DD HH:MM:SS`, if any.
    pub modified: Option<String>,
    /// Photo details, once read.
    pub photo: Option<PhotoInfo>,
    /// How likely it is to open.
    pub verdict: Verdict,
    /// Path to a cached thumbnail (JPEG), once made.
    pub thumb: Option<PathBuf>,
}

impl Found {
    /// The first byte on the source, used to spot the same file found twice.
    pub fn first_offset(&self) -> Option<u64> {
        self.runs.first().map(|r| r.offset)
    }

    /// The day it was taken or last changed, `YYYY-MM-DD`, for grouping.
    pub fn day(&self) -> Option<String> {
        self.photo
            .as_ref()
            .and_then(|p| p.taken.clone())
            .or_else(|| self.modified.clone())
            .and_then(|t| t.get(..10).map(str::to_string))
    }
}

/// What kind of place a drive is, for the start screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DriveKind {
    /// An SD, CFexpress or other memory card.
    MemoryCard,
    /// A USB stick or external drive.
    UsbDrive,
    /// The computer's own drive.
    ThisComputer,
    /// A disk image file.
    DiskImage,
    /// Something else.
    Other,
}

/// The honest chance of getting deleted files back from a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Chance {
    /// Cards, USB drives and hard drives usually keep deleted data.
    Good,
    /// Internal SSDs clear deleted data quickly, and some are encrypted.
    Low,
}

/// A drive or image Oopsie can look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drive {
    /// Where to open it: `/dev/disk4`, `\\.\PhysicalDrive1`, or an image path.
    pub path: String,
    /// The name people know it by (the volume label, or the model).
    pub name: String,
    /// What it is.
    pub kind: DriveKind,
    /// Size in bytes.
    pub size: u64,
    /// The file system as the OS reports it (`exFAT`, `MS-DOS FAT32`, `APFS`). Never shown on
    /// the main path.
    pub format: Option<String>,
    /// Where it is mounted, if it is.
    pub mount_point: Option<String>,
    /// The honest chance.
    pub chance: Chance,
    /// True when this is the drive the computer started from.
    pub is_boot: bool,
}

/// What a scan reports as it goes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ScanEvent {
    /// A new stage started.
    Stage(Stage),
    /// How far through the source the scan is, 0.0 to 1.0, and where it is reading.
    Progress {
        /// Fraction of the whole scan done.
        fraction: f64,
        /// Byte offset being read.
        offset: u64,
        /// Size of the source.
        total: u64,
    },
    /// A file was found.
    Found(Box<Found>),
    /// A found file was checked or its details read.
    Updated(Box<Found>),
    /// A part of the source couldn't be read.
    ReadError {
        /// Byte offset of the bad area.
        offset: u64,
        /// Length of the bad area.
        len: u64,
    },
    /// The scan finished or stopped.
    Done {
        /// True if it ran to the end.
        complete: bool,
    },
    /// The scan could not go on.
    Failed(String),
}

/// The stages of a scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    /// Reading the file system's records for named files.
    Names,
    /// Searching raw data for anything else.
    Deep,
    /// Checking found files and making previews.
    Checking,
}
