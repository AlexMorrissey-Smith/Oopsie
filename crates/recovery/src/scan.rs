//! A whole scan: named files first, then a deep search of the raw data, merged into one list
//! as they arrive.
//!
//! The scan runs on its own threads and reports [`ScanEvent`]s through a channel. Files found
//! by name are checked (preview, details, verdict) on a small pool of threads while the deep
//! search runs in a worker process (see [`crate::carve`]).

use crate::carve::{CarveProcess, WorkerConfig, WorkerMsg, WorkerSource};
use crate::device::DeviceSource;
use crate::model::{Found, Kind, Origin, PhotoInfo, Run, ScanEvent, Stage, Verdict};
use crate::source::{BlockSource, ImageSource};
use crossbeam_channel::{Receiver, Sender};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most bytes of one file read for checking it.
pub const CHECK_LIMIT: u64 = 96 * 1024 * 1024;
/// For big files found by name, only the start is read when checking, to keep scans quick.
pub const CHECK_HEAD: u64 = 8 * 1024 * 1024;

/// Checks one file: `(bytes, file on disk if any, extension, where to write a thumbnail)` in,
/// `(verdict, photo details, thumbnail)` out.
pub type Inspector = Arc<
    dyn Fn(&[u8], Option<&Path>, &str, &Path) -> (Verdict, Option<PhotoInfo>, Option<PathBuf>)
        + Send
        + Sync,
>;

/// What to scan.
#[derive(Debug, Clone)]
pub enum ScanTarget {
    /// A disk image file.
    Image(PathBuf),
    /// A drive, by path. Opening it may ask the person for permission.
    Drive {
        /// `/dev/disk4`, `\\.\PhysicalDrive1`.
        path: String,
        /// Why we're asking, for the permission prompt.
        prompt: String,
    },
}

/// How to scan.
#[derive(Clone)]
pub struct ScanOptions {
    /// The program to start as the deep-search worker (usually the app itself).
    pub worker_exe: PathBuf,
    /// Where to keep staged files and thumbnails. Must not be on the source.
    pub work_dir: PathBuf,
    /// Skip the deep search.
    pub names_only: bool,
    /// Look only for these extensions in the deep search; empty for all.
    pub only_types: Vec<String>,
    /// Checks found files.
    pub inspector: Inspector,
}

impl std::fmt::Debug for ScanOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanOptions")
            .field("worker_exe", &self.worker_exe)
            .field("work_dir", &self.work_dir)
            .field("names_only", &self.names_only)
            .finish()
    }
}

/// An inspector that checks nothing, for tests and for front ends without previews.
pub fn no_inspector() -> Inspector {
    Arc::new(|_, _, _, _| (Verdict::NotChecked, None, None))
}

#[derive(Debug, Default)]
struct Flags {
    paused: AtomicBool,
    stop: AtomicBool,
}

/// A running scan.
pub struct ScanJob {
    events: Receiver<ScanEvent>,
    flags: Arc<Flags>,
    carve: Arc<Mutex<Option<CarveProcess>>>,
    source: Arc<Mutex<Option<Arc<dyn BlockSource>>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for ScanJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanJob").finish_non_exhaustive()
    }
}

impl ScanJob {
    /// Opens the target and starts scanning. Opening happens here, so a refused permission
    /// prompt comes back as an error straight away.
    pub fn start(target: &ScanTarget, options: ScanOptions) -> std::io::Result<Self> {
        let (source, worker_source): (Arc<dyn BlockSource>, WorkerSource) = match target {
            ScanTarget::Image(path) => (
                Arc::new(ImageSource::open(path)?),
                WorkerSource::Image(path.clone()),
            ),
            ScanTarget::Drive { path, prompt } => {
                let dev = DeviceSource::open(path, prompt)?;
                #[cfg(unix)]
                let ws = WorkerSource::Handle {
                    fd: oopsie_platform::share_with_child(dev.file())?,
                    size: dev.len(),
                    block: dev.block_size(),
                };
                #[cfg(not(unix))]
                let ws = WorkerSource::Device(path.clone());
                (Arc::new(dev), ws)
            }
        };
        Ok(Self::start_with(source, worker_source, options))
    }

    /// Starts scanning an already open source.
    pub fn start_with(
        source: Arc<dyn BlockSource>,
        worker_source: WorkerSource,
        options: ScanOptions,
    ) -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let flags = Arc::new(Flags::default());
        let carve = Arc::new(Mutex::new(None));
        let shared_source = Arc::new(Mutex::new(Some(Arc::clone(&source))));
        let thread = {
            let flags = Arc::clone(&flags);
            let carve = Arc::clone(&carve);
            std::thread::Builder::new()
                .name("oopsie-scan".into())
                .spawn(move || run(source, worker_source, options, tx, flags, carve))
                .ok()
        };
        Self {
            events: rx,
            flags,
            carve,
            source: shared_source,
            thread,
        }
    }

    /// The scan's events. Drain it often; it ends after `Done` or `Failed`.
    pub fn events(&self) -> &Receiver<ScanEvent> {
        &self.events
    }

    /// The open source, for previews and saving while or after scanning.
    pub fn source(&self) -> Option<Arc<dyn BlockSource>> {
        self.source.lock().ok().and_then(|s| s.clone())
    }

    /// Pauses the scan.
    pub fn pause(&self) {
        self.flags.paused.store(true, Ordering::SeqCst);
        if let Ok(c) = self.carve.lock()
            && let Some(c) = c.as_ref()
        {
            c.pause();
        }
    }

    /// Resumes a paused scan.
    pub fn resume(&self) {
        self.flags.paused.store(false, Ordering::SeqCst);
        if let Ok(c) = self.carve.lock()
            && let Some(c) = c.as_ref()
        {
            c.resume();
        }
    }

    /// True while paused.
    pub fn is_paused(&self) -> bool {
        self.flags.paused.load(Ordering::SeqCst)
    }

    /// Stops the scan. What was found so far stays found.
    pub fn stop(&self) {
        self.flags.stop.store(true, Ordering::SeqCst);
        self.flags.paused.store(false, Ordering::SeqCst);
        if let Ok(c) = self.carve.lock()
            && let Some(c) = c.as_ref()
        {
            c.stop();
        }
    }
}

impl Drop for ScanJob {
    /// Stops the scan without making the caller wait long: the worker is ended at once, and
    /// the scan thread gets two seconds to finish before it is left to end on its own. (On
    /// quit, the process exit ends it.)
    fn drop(&mut self) {
        self.stop();
        if let Ok(mut slot) = self.carve.lock()
            && let Some(p) = slot.as_mut()
        {
            p.kill();
        }
        if let Some(t) = self.thread.take() {
            let until = std::time::Instant::now() + Duration::from_secs(2);
            while !t.is_finished() && std::time::Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

/// Byte ranges already claimed by found files, to spot the same file found twice and pieces
/// of a file (such as the preview inside a RAW) found on their own.
#[derive(Debug, Default)]
pub struct Claimed {
    ranges: BTreeMap<u64, u64>,
}

impl Claimed {
    /// Records a file's runs.
    pub fn claim(&mut self, runs: &[Run]) {
        for r in runs {
            if r.len > 0 {
                let end = self.ranges.entry(r.offset).or_insert(0);
                *end = (*end).max(r.end());
            }
        }
    }

    /// True when `offset` falls inside a claimed range.
    pub fn contains(&self, offset: u64) -> bool {
        // Ranges may overlap; the nearest few starts at or below the offset are enough.
        self.ranges
            .range(..=offset)
            .rev()
            .take(64)
            .any(|(_, end)| offset < *end)
    }
}

fn run(
    source: Arc<dyn BlockSource>,
    worker_source: WorkerSource,
    options: ScanOptions,
    tx: Sender<ScanEvent>,
    flags: Arc<Flags>,
    carve_slot: Arc<Mutex<Option<CarveProcess>>>,
) {
    let total = source.len();
    let thumbs = options.work_dir.join("thumbs");
    if let Err(e) = std::fs::create_dir_all(&thumbs) {
        let _ = tx.send(ScanEvent::Failed(format!(
            "Oopsie couldn't make its working folder: {e}"
        )));
        return;
    }
    let next_id = Arc::new(AtomicU64::new(1));
    let claimed = Arc::new(Mutex::new(Claimed::default()));

    // Checking pool: files found by name are read back from the source and inspected.
    let (check_tx, check_rx) = crossbeam_channel::unbounded::<Found>();
    let mut checkers = Vec::new();
    for _ in 0..2 {
        let rx = check_rx.clone();
        let tx = tx.clone();
        let source = Arc::clone(&source);
        let inspector = Arc::clone(&options.inspector);
        let thumbs = thumbs.clone();
        let flags = Arc::clone(&flags);
        checkers.push(std::thread::spawn(move || {
            for mut f in rx {
                if flags.stop.load(Ordering::SeqCst) {
                    break;
                }
                while flags.paused.load(Ordering::SeqCst) && !flags.stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                check_from_source(&mut f, source.as_ref(), &inspector, &thumbs);
                let _ = tx.send(ScanEvent::Updated(Box::new(f)));
            }
        }));
    }
    drop(check_rx);

    // Stage 1: named files.
    let _ = tx.send(ScanEvent::Stage(Stage::Names));
    let cancelled = || flags.stop.load(Ordering::SeqCst);
    let mut on_found = |mut f: Found| {
        f.id = next_id.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut c) = claimed.lock() {
            if f.first_offset().is_some_and(|o| c.contains(o)) {
                return;
            }
            c.claim(&f.runs);
        }
        let _ = tx.send(ScanEvent::Found(Box::new(f.clone())));
        let _ = check_tx.send(f);
    };
    if let Err(e) = crate::fs::scan_names(source.as_ref(), &cancelled, &mut on_found) {
        let _ = tx.send(ScanEvent::Failed(format!(
            "Oopsie couldn't read the drive: {e}"
        )));
    }
    let names_share = if options.names_only { 1.0 } else { 0.03 };
    let _ = tx.send(ScanEvent::Progress {
        fraction: names_share,
        offset: 0,
        total,
    });

    // Stage 2: deep search in a worker process.
    let mut complete = !flags.stop.load(Ordering::SeqCst);
    if !options.names_only && !flags.stop.load(Ordering::SeqCst) {
        let _ = tx.send(ScanEvent::Stage(Stage::Deep));
        let (msg_tx, msg_rx) = crossbeam_channel::unbounded::<WorkerMsg>();
        let config = WorkerConfig {
            source: worker_source,
            stage: options.work_dir.join("staging").join("found"),
            only_types: options.only_types.clone(),
            keep_corrupted: true,
        };
        match CarveProcess::start(&options.worker_exe, &config, move |m| {
            let _ = msg_tx.send(m);
        }) {
            Ok(p) => {
                if let Ok(mut slot) = carve_slot.lock() {
                    *slot = Some(p);
                }
                if flags.paused.load(Ordering::SeqCst)
                    && let Ok(slot) = carve_slot.lock()
                    && let Some(p) = slot.as_ref()
                {
                    p.pause();
                }
                let mut best = names_share;
                let mut folders: BTreeSet<u64> = BTreeSet::new();
                let mut jpegs: BTreeSet<u64> = BTreeSet::new();
                let mut damaged_jpegs: Vec<Found> = Vec::new();
                let mut carved_at: HashMap<u64, Found> = HashMap::new();
                for msg in msg_rx {
                    match msg {
                        WorkerMsg::Progress {
                            pass,
                            offset,
                            total: t,
                            ..
                        } => {
                            if pass >= 1 && t > 0 {
                                let f =
                                    names_share + (1.0 - names_share) * (offset as f64 / t as f64);
                                best = best.max(f.min(0.999));
                            }
                            let _ = tx.send(ScanEvent::Progress {
                                fraction: best,
                                offset,
                                total,
                            });
                        }
                        WorkerMsg::File {
                            staged,
                            ext,
                            size,
                            runs,
                        } => {
                            let first = runs.first().map(|r| r.offset);
                            let dup = match claimed.lock() {
                                Ok(mut c) => {
                                    let d = first.is_some_and(|o| c.contains(o));
                                    if !d {
                                        c.claim(&runs);
                                    }
                                    d
                                }
                                Err(_) => false,
                            };
                            if dup || flags.stop.load(Ordering::SeqCst) {
                                let _ = std::fs::remove_file(&staged);
                                continue;
                            }
                            let id = next_id.fetch_add(1, Ordering::SeqCst);
                            let mut f = carved(id, &ext, size, runs);
                            let _ = tx.send(ScanEvent::Found(Box::new(f.clone())));
                            if staged.exists() {
                                check_staged(&mut f, &staged, &options.inspector, &thumbs);
                                let _ = std::fs::remove_file(&staged);
                            } else {
                                // The usual case: the engine kept no copy (see engine-sys), so
                                // check the file where it sits on the drive.
                                check_from_source(
                                    &mut f,
                                    source.as_ref(),
                                    &options.inspector,
                                    &thumbs,
                                );
                            }
                            if let Some(o) = f.first_offset() {
                                carved_at.insert(o, f.clone());
                            }
                            if f.ext == "jpg" && f.verdict != Verdict::OpensFine {
                                damaged_jpegs.push(f.clone());
                            }
                            let _ = tx.send(ScanEvent::Updated(Box::new(f)));
                        }
                        WorkerMsg::Folders(marks) => folders.extend(marks),
                        WorkerMsg::Jpegs(marks) => jpegs.extend(marks),
                        WorkerMsg::BadAreas(areas) => {
                            for (offset, len) in areas {
                                let _ = tx.send(ScanEvent::ReadError { offset, len });
                            }
                        }
                        WorkerMsg::Done { finished } => {
                            complete = finished && !flags.stop.load(Ordering::SeqCst);
                        }
                        WorkerMsg::Error(e) => {
                            complete = false;
                            if !flags.stop.load(Ordering::SeqCst) {
                                let _ = tx.send(ScanEvent::Failed(format!(
                                    "The deep search stopped: {e}"
                                )));
                            }
                        }
                    }
                }
                if let Ok(mut slot) = carve_slot.lock()
                    && let Some(mut p) = slot.take()
                {
                    let _ = p.wait();
                }
                // Folders anywhere on the drive, spotted during the deep search: give files
                // their original names and folders back.
                if !folders.is_empty() && !flags.stop.load(Ordering::SeqCst) {
                    let mut on_named = |named: Found| {
                        let Some(o) = named.first_offset() else {
                            return;
                        };
                        if let Some(mut f) = carved_at.remove(&o) {
                            f.name = named.name;
                            f.name_is_original = named.name_is_original;
                            f.folder = named.folder;
                            f.origin = named.origin;
                            f.deleted = named.deleted;
                            f.modified = named.modified.or(f.modified);
                            let _ = tx.send(ScanEvent::Updated(Box::new(f)));
                            return;
                        }
                        let mut f = named;
                        if let Ok(mut c) = claimed.lock() {
                            if c.contains(o) {
                                return;
                            }
                            c.claim(&f.runs);
                        }
                        f.id = next_id.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(ScanEvent::Found(Box::new(f.clone())));
                        let _ = check_tx.send(f);
                    };
                    let _ = crate::fs::scan_names_at(
                        source.as_ref(),
                        &folders,
                        &cancelled,
                        &mut on_named,
                    );
                }
                // Photos saved in two pieces: put them back together.
                for f in damaged_jpegs {
                    if flags.stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Some(o) = f.first_offset() else { continue };
                    let data = read_at_most(source.as_ref(), o, crate::hidden::MAX_LEN);
                    if let Some(fixed) =
                        rejoin(source.as_ref(), &data, o, f.id, &options.inspector, &thumbs)
                    {
                        let _ = tx.send(ScanEvent::Updated(Box::new(fixed)));
                    }
                }
                // Pictures partway through a block, which the deep search can't see.
                if !jpegs.is_empty() && !flags.stop.load(Ordering::SeqCst) {
                    find_hidden_jpegs(
                        source.as_ref(),
                        &jpegs,
                        &claimed,
                        &next_id,
                        &options.inspector,
                        &thumbs,
                        &flags.stop,
                        &tx,
                    );
                }
            }
            Err(e) => {
                complete = false;
                let _ = tx.send(ScanEvent::Failed(format!(
                    "The deep search couldn't start: {e}"
                )));
            }
        }
        let _ = std::fs::remove_dir_all(options.work_dir.join("staging"));
        // PhotoRec names its folders prefix.1, prefix.2 and so on next to the prefix.
        if let Ok(entries) = std::fs::read_dir(&options.work_dir) {
            for e in entries.flatten() {
                if e.file_name().to_string_lossy().starts_with("staging") {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
    }

    // Stage 3: finish checking.
    let _ = tx.send(ScanEvent::Stage(Stage::Checking));
    drop(check_tx);
    for c in checkers {
        let _ = c.join();
    }
    let _ = tx.send(ScanEvent::Progress {
        fraction: 1.0,
        offset: total,
        total,
    });
    let _ = tx.send(ScanEvent::Done { complete });
}

fn carved(id: u64, ext: &str, size: u64, runs: Vec<Run>) -> Found {
    let ext = ext.to_ascii_lowercase();
    let kind = Kind::from_ext(&ext);
    Found {
        id,
        name: String::new(),
        name_is_original: false,
        folder: None,
        ext,
        kind,
        size,
        runs,
        origin: Origin::Carved,
        deleted: true,
        modified: None,
        photo: None,
        verdict: Verdict::NotChecked,
        thumb: None,
    }
}

fn apply(f: &mut Found, result: (Verdict, Option<PhotoInfo>, Option<PathBuf>)) {
    let (verdict, photo, thumb) = result;
    f.verdict = verdict;
    if photo.is_some() {
        f.photo = photo;
    }
    f.thumb = thumb;
    if !f.name_is_original {
        f.name = crate::naming::file_name(f);
    }
}

fn check_staged(f: &mut Found, staged: &Path, inspector: &Inspector, thumbs: &Path) {
    let data = read_capped(staged, CHECK_LIMIT).unwrap_or_default();
    let thumb = thumbs.join(format!("{}.jpg", f.id));
    let result = inspector(&data, Some(staged), &f.ext, &thumb);
    apply(f, result);
}

/// Reads a found file's bytes from the source, up to `limit`.
pub fn read_found(source: &dyn BlockSource, f: &Found, limit: u64) -> Vec<u8> {
    let want = f.size.min(limit);
    let Ok(cap) = usize::try_from(want) else {
        return Vec::new();
    };
    let mut out = vec![0u8; cap];
    let mut done = 0usize;
    for r in &f.runs {
        if done >= cap {
            break;
        }
        let take = (r.len.min((cap - done) as u64)) as usize;
        let Some(dst) = out.get_mut(done..done + take) else {
            break;
        };
        match source.read_at(r.offset, dst) {
            Ok(n) => done += n,
            Err(_) => break,
        }
    }
    out.truncate(done);
    out
}

fn check_from_source(
    f: &mut Found,
    source: &dyn BlockSource,
    inspector: &Inspector,
    thumbs: &Path,
) {
    let limit = if f.size > 4 * CHECK_HEAD {
        CHECK_HEAD
    } else {
        CHECK_LIMIT
    };
    let data = read_found(source, f, limit);
    let partial = (data.len() as u64) < f.size;
    let thumb = thumbs.join(format!("{}.jpg", f.id));
    let mut result = inspector(&data, None, &f.ext, &thumb);
    if result.2.is_none() && f.kind == Kind::Video {
        // Videos need the system's help for a picture, and it wants a file. Copying a whole
        // video off the drive is slow, so make a stand-in of the same size holding only the
        // start and the end (where the index often is); the gap reads as zeros and costs no
        // disk space. That's enough for the opening frame.
        if let Some(peek) = peek_file(source, f, &data, thumbs) {
            let again = inspector(&data, Some(&peek), &f.ext, &thumb);
            result.2 = again.2;
            let _ = std::fs::remove_file(&peek);
        }
    }
    if f.ext == "cr3"
        && let Some(photo) = result.1.as_mut()
    {
        // Some cameras keep their counts in the timed-metadata sample near the end.
        add_cr3_metadata(source, f, &data, photo);
    }
    if partial && matches!(result.0, Verdict::PartlyDamaged(_)) {
        // We only read the start, so a missing end proves nothing.
        result.0 = if result.2.is_some() {
            Verdict::OpensFine
        } else {
            Verdict::NotChecked
        };
    }
    apply(f, result);
}

/// Measures each JPEG mark no found file covers, and offers the full-size pictures that open
/// (see [`crate::hidden`]).
#[allow(clippy::too_many_arguments)]
fn find_hidden_jpegs(
    source: &dyn BlockSource,
    marks: &BTreeSet<u64>,
    claimed: &Mutex<Claimed>,
    next_id: &AtomicU64,
    inspector: &Inspector,
    thumbs: &Path,
    stop: &AtomicBool,
    tx: &Sender<ScanEvent>,
) {
    use crate::hidden::{FIRST_READ, MAX_LEN, MIN_SIDE, Measure, extent};
    let mut covered_until = 0u64;
    for &o in marks {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        // Inside a picture already offered (its own small preview, say), or a found file.
        if o < covered_until || claimed.lock().map(|c| c.contains(o)).unwrap_or(true) {
            continue;
        }
        let mut data = read_at_most(source, o, FIRST_READ);
        let mut m = extent(&data);
        if m == Measure::Short {
            data = read_at_most(source, o, MAX_LEN);
            m = extent(&data);
        }
        let f = match m {
            Measure::Whole(e) => {
                if e.width.min(e.height) < MIN_SIDE {
                    continue;
                }
                let id = next_id.fetch_add(1, Ordering::SeqCst);
                let run = Run {
                    offset: o,
                    len: e.len,
                };
                let mut f = carved(id, "jpg", e.len, vec![run]);
                check_from_source(&mut f, source, inspector, thumbs);
                if f.verdict != Verdict::OpensFine || f.thumb.is_none() {
                    if let Some(t) = &f.thumb {
                        let _ = std::fs::remove_file(t);
                    }
                    continue;
                }
                f
            }
            // Perhaps saved in two pieces.
            Measure::Bad => {
                if (data.len() as u64) < MAX_LEN {
                    data = read_at_most(source, o, MAX_LEN);
                }
                let id = next_id.fetch_add(1, Ordering::SeqCst);
                match rejoin(source, &data, o, id, inspector, thumbs) {
                    Some(f) => f,
                    None => continue,
                }
            }
            Measure::Short => continue,
        };
        if let Ok(mut c) = claimed.lock() {
            if c.contains(o) {
                continue;
            }
            c.claim(&f.runs);
        }
        covered_until = f.runs.last().map_or(o, |r| r.offset.saturating_add(r.len));
        let _ = tx.send(ScanEvent::Found(Box::new(f)));
    }
}

/// Bytes from the drive at `offset`, up to `len`.
fn read_at_most(source: &dyn BlockSource, offset: u64, len: u64) -> Vec<u8> {
    let Ok(n) = usize::try_from(len.min(source.len().saturating_sub(offset))) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; n];
    match source.read_at(offset, &mut buf) {
        Ok(got) => {
            buf.truncate(got);
            buf
        }
        Err(_) => Vec::new(),
    }
}

/// The step, in bytes, between places a second piece may start. Every common card cluster
/// size is a multiple of it.
const PIECE_STEP: usize = 4096;

/// Tries to put back together a JPEG that starts at `offset` (with `data` read from there)
/// and was saved in two pieces. Returns the file, with id `id`, if the rebuilt picture opens
/// fine.
fn rejoin(
    source: &dyn BlockSource,
    data: &[u8],
    offset: u64,
    id: u64,
    inspector: &Inspector,
    thumbs: &Path,
) -> Option<Found> {
    let p = crate::repair::two_pieces(data, PIECE_STEP)?;
    let first = Run {
        offset,
        len: u64::try_from(p.cut).ok()?,
    };
    let second = Run {
        offset: offset.checked_add(u64::try_from(p.resume).ok()?)?,
        len: u64::try_from(p.end.checked_sub(p.resume)?).ok()?,
    };
    let size = first.len.checked_add(second.len)?;
    let mut f = carved(id, "jpg", size, vec![first, second]);
    check_from_source(&mut f, source, inspector, thumbs);
    (f.verdict == Verdict::OpensFine && f.thumb.is_some()).then_some(f)
}

/// Adds the camera-info blocks from a CR3's timed-metadata sample to `photo`'s maker block,
/// reading them from the drive when they lie past `head`.
fn add_cr3_metadata(
    source: &dyn BlockSource,
    f: &Found,
    head: &[u8],
    photo: &mut crate::model::PhotoInfo,
) {
    let Some((offset, len)) = crate::preview::cr3_metadata_track(head) else {
        return;
    };
    let in_head = usize::try_from(offset)
        .ok()
        .zip(usize::try_from(offset.saturating_add(len)).ok())
        .and_then(|(a, b)| head.get(a..b));
    let ctmd = match in_head {
        Some(b) => b.to_vec(),
        None => read_found_at(source, f, offset, len),
    };
    let Some(extra) = crate::preview::cr3_metadata_block(&ctmd) else {
        return;
    };
    let mut block = photo
        .maker_block
        .as_deref()
        .map(<[u8]>::to_vec)
        .unwrap_or_default();
    block.extend_from_slice(&extra);
    photo.maker_block = Some(std::sync::Arc::from(block.as_slice()));
}

/// How much of a video's end goes into its stand-in file (see [`check_from_source`]).
const PEEK_TAIL: u64 = 4 * 1024 * 1024;

/// Reads `len` bytes of a found file from `start` (counted within the file), following its
/// runs. Returns fewer bytes when the file or the drive ends.
pub fn read_found_at(source: &dyn BlockSource, f: &Found, start: u64, len: u64) -> Vec<u8> {
    let end = start.saturating_add(len).min(f.size);
    let Ok(cap) = usize::try_from(end.saturating_sub(start)) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(cap);
    let mut pos = 0u64;
    for r in &f.runs {
        if pos >= end {
            break;
        }
        let r_end = pos.saturating_add(r.len);
        if r_end > start {
            let from = start.max(pos);
            let to = end.min(r_end);
            let Ok(n) = usize::try_from(to - from) else {
                break;
            };
            let mut buf = vec![0u8; n];
            match source.read_at(r.offset.saturating_add(from - pos), &mut buf) {
                Ok(got) if got == n => out.extend_from_slice(&buf),
                Ok(got) => {
                    out.extend_from_slice(buf.get(..got).unwrap_or_default());
                    break;
                }
                Err(_) => break,
            }
        }
        pos = r_end;
    }
    out
}

/// Writes a sparse stand-in for a found file: its full size, with `head` at the start and the
/// last [`PEEK_TAIL`] bytes at the end. Returns its path.
fn peek_file(source: &dyn BlockSource, f: &Found, head: &[u8], dir: &Path) -> Option<PathBuf> {
    use std::io::{Seek, SeekFrom, Write};
    let tail_start = f.size.saturating_sub(PEEK_TAIL).max(head.len() as u64);
    let tail = read_found_at(source, f, tail_start, PEEK_TAIL);
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{}-peek.{}", f.id, f.ext));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&path)?;
        file.set_len(f.size)?;
        file.write_all(head)?;
        file.seek(SeekFrom::Start(tail_start))?;
        file.write_all(&tail)?;
        Ok(())
    };
    if write().is_err() {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path)
}

fn read_capped(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut out = Vec::new();
    file.take(limit).read_to_end(&mut out)?;
    Ok(out)
}

/// The inspector this library offers: checks whether each file opens, reads its photo details
/// and writes a thumbnail (see [`crate::preview::inspect`]).
pub fn default_inspector() -> Inspector {
    Arc::new(|data, file, ext, thumb_path| {
        let r = crate::preview::inspect(data, file, ext, thumb_path);
        (r.verdict, r.photo, r.thumb)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::MemSource;

    #[test]
    fn read_found_at_follows_runs() {
        let disk: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
        // The file: 100 bytes at 500, then 50 bytes at 100.
        let f = carved(
            1,
            "bin",
            150,
            vec![
                Run {
                    offset: 500,
                    len: 100,
                },
                Run {
                    offset: 100,
                    len: 50,
                },
            ],
        );
        let src = MemSource(disk.clone());
        let whole: Vec<u8> = disk[500..600]
            .iter()
            .chain(&disk[100..150])
            .copied()
            .collect();
        assert_eq!(read_found_at(&src, &f, 0, 150), whole);
        assert_eq!(read_found_at(&src, &f, 90, 20), whole[90..110]);
        assert_eq!(read_found_at(&src, &f, 140, 100), whole[140..]);
        assert!(read_found_at(&src, &f, 150, 10).is_empty());
        assert!(read_found_at(&src, &f, u64::MAX, u64::MAX).is_empty());
    }

    /// A video found by name, read straight from the drive, gets its opening frame as a
    /// thumbnail without being copied off whole. Needs macOS, and ffmpeg to make the video.
    #[cfg(target_os = "macos")]
    #[test]
    fn videos_read_from_the_drive_get_a_frame() {
        let dir = tempfile::tempdir().unwrap_or_else(|_| std::process::abort());
        let video = dir.path().join("v.mp4");
        let made = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1280x720:rate=25")
            // Noise keeps it from compressing, so it's far bigger than what is read.
            .args(["-vf", "noise=alls=60:allf=t", "-t", "6"])
            .args(["-c:v", "libx264", "-preset", "ultrafast"])
            .arg(&video)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipped: ffmpeg missing");
            return;
        }
        let bytes = std::fs::read(&video).unwrap_or_default();
        assert!(
            bytes.len() as u64 > 4 * CHECK_HEAD + PEEK_TAIL,
            "the video should be bigger than the reads"
        );
        let mut disk = vec![0u8; 4096];
        disk.extend_from_slice(&bytes);
        let mut f = carved(
            7,
            "mp4",
            bytes.len() as u64,
            vec![Run {
                offset: 4096,
                len: bytes.len() as u64,
            }],
        );
        let thumbs = dir.path().join("thumbs");
        std::fs::create_dir_all(&thumbs).unwrap_or_default();
        check_from_source(&mut f, &MemSource(disk), &default_inspector(), &thumbs);
        let thumb = f.thumb.clone();
        assert!(thumb.as_ref().is_some_and(|p| p.exists()), "no thumbnail");
        // The stand-in file is gone afterwards.
        let left: Vec<_> = std::fs::read_dir(&thumbs)
            .map(|d| d.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[test]
    fn claimed_ranges() {
        let mut c = Claimed::default();
        c.claim(&[
            Run {
                offset: 1000,
                len: 500,
            },
            Run {
                offset: 4000,
                len: 10,
            },
        ]);
        assert!(c.contains(1000));
        assert!(c.contains(1499));
        assert!(!c.contains(1500));
        assert!(!c.contains(999));
        assert!(c.contains(4005));
        c.claim(&[Run {
            offset: 0,
            len: 10_000,
        }]);
        assert!(c.contains(2000));
    }

    #[test]
    fn names_only_scan_of_an_empty_image_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("blank.img");
        std::fs::write(&img, vec![0u8; 1 << 20]).unwrap();
        let job = ScanJob::start(
            &ScanTarget::Image(img),
            ScanOptions {
                worker_exe: PathBuf::from("/nonexistent"),
                work_dir: dir.path().join("work"),
                names_only: true,
                only_types: vec![],
                inspector: no_inspector(),
            },
        )
        .unwrap();
        let mut done = false;
        while let Ok(ev) = job.events().recv_timeout(Duration::from_secs(10)) {
            if let ScanEvent::Done { complete } = ev {
                assert!(complete);
                done = true;
                break;
            }
        }
        assert!(done);
    }
}
