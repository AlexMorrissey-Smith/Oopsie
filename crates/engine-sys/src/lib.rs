//! TestDisk/PhotoRec's carving engine for Oopsie.
//!
//! [`carve`] runs PhotoRec's passes over a source that Rust reads. The engine never writes to
//! the source: the disk the shim builds rejects every write (`AGENTS.md §2.1`). Each file it
//! finds is reported with its byte runs on the source. On macOS and Linux nothing else is
//! written: when PhotoRec reads a found file back to check it, the bytes come from the source.
//! Elsewhere the file is also staged in a folder the caller chose, for the caller to delete.
//!
//! PhotoRec keeps global state, so only one carve can run in a process at a time. Oopsie runs
//! each carve in its own worker process.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

// zlib, which PhotoRec uses for compressed formats.
use libz_sys as _;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct RawRun {
    offset: u64,
    len: u64,
}

#[repr(C)]
struct RawCfg {
    ctx: *mut c_void,
    read: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint, u64) -> c_int>,
    size: u64,
    sector_size: c_uint,
    stage_dir: *const c_char,
    on_file: Option<
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, u64, *const RawRun, c_uint),
    >,
    on_progress: Option<unsafe extern "C" fn(*mut c_void, c_uint, u64, u64, c_uint) -> c_int>,
    only_types: *const c_char,
    keep_corrupted: c_int,
}

unsafe extern "C" {
    fn oopsie_carve(cfg: *const RawCfg) -> c_int;
    fn oopsie_type_count() -> c_uint;
    fn oopsie_type_ext(i: c_uint) -> *const c_char;
    fn oopsie_type_desc(i: c_uint) -> *const c_char;
}

/// A stretch of bytes on the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// Byte offset on the source.
    pub offset: u64,
    /// Length in bytes.
    pub len: u64,
}

/// One file the engine carved.
#[derive(Debug, Clone)]
pub struct CarvedFile {
    /// Where the staged copy would be. On macOS and Linux none is written (found files are
    /// read back from the source), so this path usually doesn't exist. Where it does, the
    /// caller owns it and should delete it once indexed.
    pub staged: PathBuf,
    /// The file type's extension, as PhotoRec names it (`jpg`, `cr2`, `mov`).
    pub ext: String,
    /// Size in bytes.
    pub size: u64,
    /// Where the file's bytes are on the source, in order.
    pub runs: Vec<Run>,
}

/// What the scan should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Keep going.
    Continue,
    /// Stop as soon as possible.
    Stop,
}

/// The bytes to carve. Read-only.
pub trait CarveSource {
    /// Size in bytes.
    fn size(&self) -> u64;
    /// Block size in bytes; 512 when unsure.
    fn sector_size(&self) -> u32 {
        512
    }
    /// Reads up to `buf.len()` bytes at `offset`.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
}

/// Receives what the engine finds.
pub trait CarveSink {
    /// A file was carved and staged.
    fn file(&mut self, file: CarvedFile);
    /// The scan moved. `pass` 0 measures the block size; later passes carve. Blocking here
    /// pauses the scan.
    fn progress(&mut self, pass: u32, offset: u64, total: u64, files: u32) -> Control;
}

/// Options for one carve.
#[derive(Debug, Clone, Default)]
pub struct CarveOptions {
    /// Extensions to look for, or empty for PhotoRec's defaults.
    pub only_types: Vec<String>,
    /// Keep files that fail PhotoRec's own checks.
    pub keep_corrupted: bool,
}

/// How a carve ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarveEnd {
    /// Every pass ran to the end.
    Finished,
    /// The sink asked to stop.
    Stopped,
}

/// Why a carve could not run.
#[derive(Debug)]
pub enum CarveError {
    /// Another carve is running in this process.
    Busy,
    /// The source is empty.
    EmptySource,
    /// The staging folder path can't be passed to C.
    BadStagePath,
    /// The engine failed (code from the shim).
    Engine(i32),
}

impl std::fmt::Display for CarveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => write!(f, "another carve is running in this process"),
            Self::EmptySource => write!(f, "the source is empty"),
            Self::BadStagePath => write!(f, "the staging folder path is not valid"),
            Self::Engine(code) => write!(f, "the carving engine failed (code {code})"),
        }
    }
}

impl std::error::Error for CarveError {}

static RUNNING: AtomicBool = AtomicBool::new(false);

struct Ctx<'a> {
    source: &'a dyn CarveSource,
    sink: &'a mut dyn CarveSink,
    read_errors: u64,
}

unsafe extern "C" fn read_cb(
    ctx: *mut c_void,
    buf: *mut c_void,
    count: c_uint,
    offset: u64,
) -> c_int {
    if ctx.is_null() || buf.is_null() {
        return -1;
    }
    // SAFETY: `ctx` is the `Ctx` that `carve` passed in and keeps alive for the whole call;
    // `buf` is a buffer of at least `count` bytes owned by the C caller.
    let ctx = unsafe { &mut *(ctx as *mut Ctx<'_>) };
    let slice = unsafe { std::slice::from_raw_parts_mut(buf as *mut u8, count as usize) };
    let result = catch_unwind(AssertUnwindSafe(|| ctx.source.read_at(offset, slice)));
    match result {
        Ok(Ok(n)) => c_int::try_from(n).unwrap_or(c_int::MAX),
        _ => {
            ctx.read_errors = ctx.read_errors.saturating_add(1);
            -1
        }
    }
}

unsafe extern "C" fn file_cb(
    ctx: *mut c_void,
    path: *const c_char,
    ext: *const c_char,
    size: u64,
    runs: *const RawRun,
    nruns: c_uint,
) {
    if ctx.is_null() || path.is_null() {
        return;
    }
    // SAFETY: as in `read_cb`; `path` and `ext` are NUL-terminated strings and `runs` holds
    // `nruns` entries, all owned by the C caller for the length of this call.
    let ctx = unsafe { &mut *(ctx as *mut Ctx<'_>) };
    let staged = PathBuf::from(
        unsafe { CStr::from_ptr(path) }
            .to_string_lossy()
            .into_owned(),
    );
    let ext = if ext.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ext) }
            .to_string_lossy()
            .into_owned()
    };
    let runs = if runs.is_null() || nruns == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(runs, nruns as usize) }
            .iter()
            .map(|r| Run {
                offset: r.offset,
                len: r.len,
            })
            .collect()
    };
    let file = CarvedFile {
        staged,
        ext,
        size,
        runs,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| ctx.sink.file(file)));
}

unsafe extern "C" fn progress_cb(
    ctx: *mut c_void,
    pass: c_uint,
    offset: u64,
    total: u64,
    files: c_uint,
) -> c_int {
    if ctx.is_null() {
        return 1;
    }
    // SAFETY: as in `read_cb`.
    let ctx = unsafe { &mut *(ctx as *mut Ctx<'_>) };
    match catch_unwind(AssertUnwindSafe(|| {
        ctx.sink.progress(pass, offset, total, files)
    })) {
        Ok(Control::Continue) => 0,
        _ => 1,
    }
}

/// Runs PhotoRec over `source`, staging files under `stage_prefix` (PhotoRec appends `.1`,
/// `.2`, … to make folders). The caller must make sure the staging folder is not on the
/// source.
pub fn carve(
    source: &dyn CarveSource,
    sink: &mut dyn CarveSink,
    stage_prefix: &Path,
    options: &CarveOptions,
) -> Result<CarveEnd, CarveError> {
    if source.size() == 0 {
        return Err(CarveError::EmptySource);
    }
    let stage = CString::new(stage_prefix.to_string_lossy().as_bytes())
        .map_err(|_| CarveError::BadStagePath)?;
    let only = if options.only_types.is_empty() {
        None
    } else {
        CString::new(options.only_types.join(",")).ok()
    };
    if RUNNING.swap(true, Ordering::SeqCst) {
        return Err(CarveError::Busy);
    }
    let mut ctx = Ctx {
        source,
        sink,
        read_errors: 0,
    };
    let cfg = RawCfg {
        ctx: &mut ctx as *mut Ctx<'_> as *mut c_void,
        read: Some(read_cb),
        size: source.size(),
        sector_size: source.sector_size(),
        stage_dir: stage.as_ptr(),
        on_file: Some(file_cb),
        on_progress: Some(progress_cb),
        only_types: only.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
        keep_corrupted: c_int::from(options.keep_corrupted),
    };
    // SAFETY: `cfg` and everything it points to (ctx, stage, only) outlive the call; the shim
    // only calls our callbacks during it.
    let code = unsafe { oopsie_carve(&cfg) };
    RUNNING.store(false, Ordering::SeqCst);
    match code {
        0 => Ok(CarveEnd::Finished),
        1 => Ok(CarveEnd::Stopped),
        -2 => Err(CarveError::Busy),
        other => Err(CarveError::Engine(other)),
    }
}

/// A file type the engine can find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileType {
    /// Extension, such as `jpg`.
    pub ext: String,
    /// PhotoRec's short description.
    pub description: String,
}

/// Every file type the engine knows.
pub fn file_types() -> Vec<FileType> {
    // SAFETY: these read a static table in the C library; the strings are static.
    let n = unsafe { oopsie_type_count() };
    (0..n)
        .filter_map(|i| {
            let ext = unsafe { oopsie_type_ext(i) };
            let desc = unsafe { oopsie_type_desc(i) };
            if ext.is_null() {
                return None;
            }
            let ext = unsafe { CStr::from_ptr(ext) }
                .to_string_lossy()
                .into_owned();
            let description = if desc.is_null() {
                String::new()
            } else {
                unsafe { CStr::from_ptr(desc) }
                    .to_string_lossy()
                    .into_owned()
            };
            Some(FileType { ext, description })
        })
        .collect()
}
