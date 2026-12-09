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
    fn drop(&mut self) {
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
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
            keep_corrupted: false,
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
                            if dup {
                                let _ = std::fs::remove_file(&staged);
                                continue;
                            }
                            let id = next_id.fetch_add(1, Ordering::SeqCst);
                            let mut f = carved(id, &ext, size, runs);
                            let _ = tx.send(ScanEvent::Found(Box::new(f.clone())));
                            check_staged(&mut f, &staged, &options.inspector, &thumbs);
                            let _ = std::fs::remove_file(&staged);
                            if let Some(o) = f.first_offset() {
                                carved_at.insert(o, f.clone());
                            }
                            let _ = tx.send(ScanEvent::Updated(Box::new(f)));
                        }
                        WorkerMsg::Folders(marks) => folders.extend(marks),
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
