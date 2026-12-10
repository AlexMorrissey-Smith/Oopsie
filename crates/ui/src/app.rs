//! The app's state and the work it runs in the background. Screens read this and ask for
//! changes through its methods; nothing here draws.

use crate::thumbs::Thumbs;
use crossbeam_channel::{Receiver, unbounded};
use oopsie_recovery::drives;
use oopsie_recovery::image::{CellStatus, ImageOptions, ImageProgress, Imager};
use oopsie_recovery::model::{Drive, DriveKind, Found, Kind, ScanEvent, Stage, Verdict};
use oopsie_recovery::naming::Layout;
use oopsie_recovery::partition::FoundVolume;
use oopsie_recovery::recover::{self, Go, Receipt, RecoverOptions};
use oopsie_recovery::scan::{Inspector, ScanJob, ScanOptions, ScanTarget};
use oopsie_ui_kit::draw::{Cell, MAP_CELLS};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Bad areas on a drive before Oopsie suggests a safe copy.
const STRUGGLING_AREAS: usize = 16;

/// Which screen is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// Where were your files?
    Start,
    /// My card isn't here.
    Help,
    /// What happened to the card?
    WhatHappened,
    /// Your Mac will ask for your password.
    Permission,
    /// Looking through the card.
    Scanning,
    /// The photos found.
    Results,
    /// Where to save.
    Save,
    /// Saved.
    Done,
    /// The card is struggling.
    Failing,
    /// Making a safe copy.
    Copying,
    /// Files deleted from this Mac.
    ThisComputer,
    /// More options.
    More,
    /// Lost parts of a drive.
    LostParts,
}

/// What the person said happened. Tunes the wording, not the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    /// Deleted by mistake.
    Deleted,
    /// Photos that should be there are missing.
    Missing,
    /// Formatted.
    Formatted,
    /// Won't open.
    WontOpen,
    /// Slow or freezing.
    Struggling,
    /// Not sure.
    NotSure,
}

/// The state of opening the drive (which may wait on a password prompt).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// Not started.
    Idle,
    /// Waiting for the system's permission prompt.
    Waiting,
    /// The person said no, or the system refused.
    Refused(String),
}

/// Saving progress.
#[derive(Debug, Clone, Default)]
pub struct SaveProgress {
    /// Files done.
    pub done: usize,
    /// Files in all.
    pub total: usize,
    /// Bytes saved.
    pub bytes: u64,
}

/// Everything on screen comes from here.
pub struct App {
    /// The screen showing.
    pub screen: Screen,
    /// Drives found, cards first.
    pub drives: Vec<Drive>,
    drives_rx: Option<Receiver<Vec<Drive>>>,
    drives_at: Option<Instant>,
    /// The chosen drive or image.
    pub chosen: Option<Drive>,
    /// What happened.
    pub what: Option<What>,
    /// Opening state.
    pub opening: Opening,
    open_rx: Option<Receiver<std::io::Result<ScanJob>>>,
    /// The scan running or finished.
    pub job: Option<ScanJob>,
    /// The folder the current scan keeps its thumbnails and working files in.
    work: Option<PathBuf>,
    /// A file being copied out for a quick look.
    pub looking: Option<Look>,
    /// The thumbnail clicked last, which Space looks at when the mouse isn't over one.
    pub last_clicked: Option<u64>,
    /// The file Space or a click last asked to look at, for tests.
    pub look_asked: Option<u64>,
    /// The quick look window open now.
    look_window: Option<std::process::Child>,
    /// Files found, by id.
    pub found: BTreeMap<u64, Found>,
    /// Learns each camera's own file numbering from named photos, to name lost ones.
    pub camera_numbers: oopsie_recovery::camera_numbers::CameraNumbers,
    /// Fraction of the drive looked through.
    pub fraction: f64,
    /// Where the scan is reading.
    pub offset: u64,
    /// Bytes in the source.
    pub total: u64,
    /// The current stage.
    pub stage: Option<Stage>,
    /// The scan finished.
    pub finished: bool,
    /// The scan ran to the end.
    pub complete: bool,
    /// A problem to show.
    pub problem: Option<String>,
    /// Squares of the drive with files.
    found_cells: Vec<bool>,
    /// Squares of the drive that couldn't be read.
    bad_cells: Vec<bool>,
    /// Bad areas seen.
    pub bad_areas: usize,
    failing_shown: bool,
    started: Option<Instant>,
    /// Thumbnails.
    pub thumbs: Thumbs,
    /// The files to save. Nothing is chosen at first: the person picks photos, a day or all.
    pub picked: std::collections::BTreeSet<u64>,
    /// Results grouping: 0 by day, 1 as on the card.
    pub grouping: usize,
    /// Where to save.
    pub dest: PathBuf,
    /// Folders by day.
    pub by_day: bool,
    /// Also show files that are still on the drive, not deleted. Off by default: results
    /// show only what was lost.
    pub show_on_card: bool,
    /// Why the destination can't be used, if it can't.
    pub dest_problem: Option<String>,
    save_rx: Option<Receiver<SaveMsg>>,
    save_stop: Arc<AtomicBool>,
    /// Saving progress, while saving.
    pub saving: Option<SaveProgress>,
    /// The receipt, once saved.
    pub receipt: Option<Receipt>,
    copy_rx: Option<Receiver<CopyMsg>>,
    copy_stop: Arc<AtomicBool>,
    /// Safe copy progress.
    pub copy: Option<ImageProgress>,
    /// Where the safe copy goes.
    pub copy_path: Option<PathBuf>,
    /// Lost parts of a drive, once looked for.
    pub lost: Option<Vec<FoundVolume>>,
    lost_rx: Option<Receiver<Result<Vec<FoundVolume>, String>>>,
    /// A repair being confirmed or done.
    pub repair: Option<Repair>,
    /// Show the computer's own drives on the start screen.
    pub show_all: bool,
    /// The inspector for found files.
    inspector: Inspector,
    /// The program to start as the deep-search worker.
    worker_exe: PathBuf,
}

/// A partition-table repair on a disk image, from confirmation to result.
#[derive(Debug, Clone)]
pub struct Repair {
    /// The volume the new table will list.
    pub volume: FoundVolume,
    /// What the person has typed to confirm.
    pub typed: String,
    /// Where the current first sector is saved before anything changes.
    pub backup: PathBuf,
    /// The outcome, once tried.
    pub result: Option<Result<(), String>>,
}

enum SaveMsg {
    Progress(SaveProgress),
    Done(std::io::Result<Receipt>),
}

enum CopyMsg {
    Progress(ImageProgress),
    Done(Result<PathBuf, String>),
}

impl App {
    /// A new app. `worker_exe` is started for deep searches (usually the app itself).
    pub fn new(worker_exe: PathBuf, inspector: Inspector) -> Self {
        Self {
            screen: Screen::Start,
            drives: Vec::new(),
            drives_rx: None,
            drives_at: None,
            chosen: None,
            what: None,
            opening: Opening::Idle,
            open_rx: None,
            job: None,
            work: None,
            looking: None,
            last_clicked: None,
            look_asked: None,
            look_window: None,
            found: BTreeMap::new(),
            camera_numbers: Default::default(),
            fraction: 0.0,
            offset: 0,
            total: 0,
            stage: None,
            finished: false,
            complete: false,
            problem: None,
            found_cells: vec![false; MAP_CELLS],
            bad_cells: vec![false; MAP_CELLS],
            bad_areas: 0,
            failing_shown: false,
            started: None,
            thumbs: Thumbs::new(),
            picked: Default::default(),
            grouping: 0,
            dest: default_dest(),
            by_day: true,
            show_on_card: false,
            dest_problem: None,
            save_rx: None,
            save_stop: Arc::new(AtomicBool::new(false)),
            saving: None,
            receipt: None,
            copy_rx: None,
            copy_stop: Arc::new(AtomicBool::new(false)),
            copy: None,
            copy_path: None,
            lost: None,
            lost_rx: None,
            repair: None,
            show_all: false,
            inspector,
            worker_exe,
        }
    }

    /// A drive list for tests and screenshots, with no background refresh.
    pub fn set_drives(&mut self, drives: Vec<Drive>) {
        self.drives = drives;
        self.drives_at = Some(Instant::now() + Duration::from_secs(3600 * 24));
    }

    /// Takes in background results. Call once a frame. Returns true while work is running.
    pub fn tick(&mut self) -> bool {
        let mut busy = false;
        // Drive list: refresh every two seconds on the start screens.
        if let Some(rx) = &self.drives_rx {
            if let Ok(list) = rx.try_recv() {
                self.drives = list;
                self.drives_rx = None;
            }
        } else if matches!(self.screen, Screen::Start | Screen::Help)
            && self
                .drives_at
                .is_none_or(|t| t.elapsed() > Duration::from_secs(2))
        {
            let (tx, rx) = unbounded();
            std::thread::spawn(move || {
                let _ = tx.send(drives::list().unwrap_or_default());
            });
            self.drives_rx = Some(rx);
            self.drives_at = Some(Instant::now());
        }
        if matches!(self.screen, Screen::Start | Screen::Help) {
            busy = true;
        }
        // Opening the drive.
        if let Some(rx) = &self.open_rx {
            busy = true;
            if let Ok(result) = rx.try_recv() {
                self.open_rx = None;
                match result {
                    Ok(job) => {
                        self.opening = Opening::Idle;
                        self.job = Some(job);
                        self.started = Some(Instant::now());
                        self.screen = Screen::Scanning;
                    }
                    Err(e) => {
                        self.opening = Opening::Refused(refused_reason(&e));
                    }
                }
            }
        }
        // Scan events.
        let mut events = Vec::new();
        if let Some(job) = &self.job {
            busy |= !self.finished;
            for _ in 0..5000 {
                match job.events().try_recv() {
                    Ok(ev) => events.push(ev),
                    Err(_) => break,
                }
            }
        }
        for ev in events {
            self.take(ev);
        }
        // Saving.
        if let Some(rx) = &self.save_rx {
            busy = true;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    SaveMsg::Progress(p) => self.saving = Some(p),
                    SaveMsg::Done(r) => {
                        self.saving = None;
                        self.save_rx = None;
                        match r {
                            Ok(receipt) => {
                                let source = self
                                    .chosen
                                    .as_ref()
                                    .map(|d| d.name.clone())
                                    .unwrap_or_default();
                                let _ = std::fs::write(
                                    receipt.dest.join("Oopsie receipt.txt"),
                                    receipt.to_text(&source),
                                );
                                self.receipt = Some(receipt);
                                self.screen = Screen::Done;
                            }
                            Err(e) => {
                                self.dest_problem = Some(format!(
                                    "Saving stopped: {e}. Choose another place and try again."
                                ))
                            }
                        }
                        break;
                    }
                }
            }
        }
        // Looking for lost parts.
        if let Some(rx) = &self.lost_rx {
            busy = true;
            if let Ok(result) = rx.try_recv() {
                self.lost_rx = None;
                match result {
                    Ok(v) => self.lost = Some(v),
                    Err(e) => self.problem = Some(e),
                }
            }
        }
        // Safe copy.
        if let Some(rx) = &self.copy_rx {
            busy = true;
            while let Ok(msg) = rx.try_recv() {
                match msg {
                    CopyMsg::Progress(p) => self.copy = Some(p),
                    CopyMsg::Done(r) => {
                        self.copy_rx = None;
                        match r {
                            Ok(path) => {
                                if let Ok(d) = drives::from_image(&path) {
                                    let name = self.chosen.as_ref().map(|c| c.name.clone());
                                    let mut d = d;
                                    if let Some(n) = name {
                                        d.name = format!("Copy of {n}");
                                    }
                                    self.chosen = Some(d);
                                    self.start_scan();
                                }
                            }
                            Err(e) => self.problem = Some(e),
                        }
                        break;
                    }
                }
            }
        }
        if let Some(look) = &self.looking {
            busy = true;
            match look.rx.try_recv() {
                Ok(Some(path)) => {
                    self.looking = None;
                    self.open_look(&path);
                }
                Ok(None) | Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.looking = None;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
        }
        busy
    }

    /// Shows a found file in a quick look window. It is copied off the drive first (into the
    /// scan's working folder, never onto the drive); big videos take a moment, shown on the
    /// thumbnail by [`App::look_progress`].
    pub fn look(&mut self, id: u64) {
        self.look_asked = Some(id);
        if self.looking.as_ref().is_some_and(|l| l.id == id) {
            return;
        }
        if let Some(old) = self.looking.take() {
            old.stop.store(true, Ordering::SeqCst);
        }
        let Some(f) = self.found.get(&id).cloned() else {
            return;
        };
        let Some(source) = self.job.as_ref().and_then(ScanJob::source) else {
            return;
        };
        let work = self
            .work
            .clone()
            .unwrap_or_else(|| std::env::temp_dir().join("Oopsie"));
        let path = work.join("look").join(id.to_string()).join(look_name(&f));
        if path.exists() {
            self.open_look(&path);
            return;
        }
        let done = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = unbounded();
        {
            let done = Arc::clone(&done);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let ok = recover::copy_for_look(source.as_ref(), &f, &path, &done, &stop).is_ok();
                let _ = tx.send(ok.then_some(path));
            });
        }
        self.looking = Some(Look {
            id,
            done,
            total: self.found.get(&id).map_or(0, |f| f.size),
            stop,
            rx,
        });
    }

    /// How far the copy for a quick look of `id` has got, from 0 to 1, while it runs.
    pub fn look_progress(&self, id: u64) -> Option<f32> {
        let l = self.looking.as_ref().filter(|l| l.id == id)?;
        let done = l.done.load(Ordering::Relaxed) as f64;
        Some((done / l.total.max(1) as f64).clamp(0.0, 1.0) as f32)
    }

    fn open_look(&mut self, path: &std::path::Path) {
        use std::process::{Command, Stdio};
        if let Some(mut old) = self.look_window.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        #[cfg(target_os = "macos")]
        let mut cmd = {
            let mut c = Command::new("/usr/bin/qlmanage");
            c.arg("-p").arg(path);
            c
        };
        #[cfg(target_os = "windows")]
        let mut cmd = {
            let mut c = Command::new("explorer");
            c.arg(path);
            c
        };
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let mut cmd = {
            let mut c = Command::new("xdg-open");
            c.arg(path);
            c
        };
        self.look_window = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();
    }

    fn cell_of(&self, offset: u64) -> usize {
        let total = if self.total > 0 {
            self.total
        } else {
            self.chosen.as_ref().map_or(0, |d| d.size)
        };
        if total == 0 {
            return 0;
        }
        let i = (offset as u128 * MAP_CELLS as u128 / total as u128) as usize;
        i.min(MAP_CELLS - 1)
    }

    /// Feeds a scan event as if a scan had sent it. For tests and screenshots.
    pub fn feed(&mut self, ev: ScanEvent) {
        self.take(ev);
    }

    fn take(&mut self, ev: ScanEvent) {
        match ev {
            ScanEvent::Stage(s) => self.stage = Some(s),
            ScanEvent::Progress {
                fraction,
                offset,
                total,
            } => {
                self.fraction = self.fraction.max(fraction);
                self.offset = offset;
                self.total = total;
            }
            ScanEvent::Found(f) | ScanEvent::Updated(f) => {
                if f.kind.is_photo_or_video()
                    && let Some(o) = f.first_offset()
                {
                    let c = self.cell_of(o);
                    if let Some(cell) = self.found_cells.get_mut(c) {
                        *cell = true;
                    }
                }
                if let Some(t) = &f.thumb {
                    self.thumbs.want(f.id, t.clone());
                }
                let mut f = *f;
                if self.camera_numbers.learn(&f) {
                    // Now Oopsie knows where this camera keeps its count: name the lost photos
                    // already found.
                    for other in self.found.values_mut() {
                        self.camera_numbers.apply(other);
                    }
                }
                self.camera_numbers.apply(&mut f);
                self.found.insert(f.id, f);
            }
            ScanEvent::ReadError { offset, len } => {
                self.bad_areas += 1;
                let a = self.cell_of(offset);
                let b = self.cell_of(offset.saturating_add(len.saturating_sub(1)));
                for i in a..=b {
                    if let Some(cell) = self.bad_cells.get_mut(i) {
                        *cell = true;
                    }
                }
                if self.bad_areas >= STRUGGLING_AREAS
                    && !self.failing_shown
                    && self
                        .chosen
                        .as_ref()
                        .is_some_and(|d| d.kind != DriveKind::DiskImage)
                {
                    self.failing_shown = true;
                    if self.screen == Screen::Scanning {
                        self.screen = Screen::Failing;
                    }
                }
            }
            ScanEvent::Done { complete } => {
                self.finished = true;
                self.complete = complete;
                self.fraction = 1.0f64.min(if complete { 1.0 } else { self.fraction });
            }
            ScanEvent::Failed(e) => self.problem = Some(e),
        }
    }

    /// The card map squares.
    pub fn cells(&self) -> Vec<Cell> {
        let read_to = if self.finished && self.complete {
            MAP_CELLS
        } else if self.stage == Some(Stage::Deep) || self.stage == Some(Stage::Checking) {
            (self.fraction.clamp(0.0, 1.0) * MAP_CELLS as f64) as usize
        } else {
            0
        };
        (0..MAP_CELLS)
            .map(|i| {
                if self.bad_cells.get(i).copied().unwrap_or(false) {
                    Cell::Bad
                } else if self.found_cells.get(i).copied().unwrap_or(false) {
                    Cell::Found
                } else if i == read_to && !self.finished {
                    Cell::Now
                } else if i < read_to {
                    Cell::Checked
                } else {
                    Cell::Unread
                }
            })
            .collect()
    }

    /// The safe copy map squares.
    pub fn copy_cells(&self) -> Vec<Cell> {
        match &self.copy {
            Some(p) => p
                .map
                .cells
                .iter()
                .map(|c| match c {
                    CellStatus::Unread => Cell::Unread,
                    CellStatus::Good => Cell::Checked,
                    CellStatus::Bad => Cell::Bad,
                    CellStatus::Partial => Cell::Found,
                })
                .collect(),
            None => vec![Cell::Unread; MAP_CELLS],
        }
    }

    /// The found files the results show: only lost ones, unless files still on the drive
    /// are shown too.
    pub fn shown(&self) -> impl Iterator<Item = &Found> {
        self.found
            .values()
            .filter(|f| f.deleted || self.show_on_card)
    }

    /// Files still on the drive, not deleted, which the results hide by default.
    pub fn on_card(&self) -> usize {
        self.found.values().filter(|f| !f.deleted).count()
    }

    /// Photos (including RAW) and videos the results show.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut photos = 0;
        let mut videos = 0;
        let mut other = 0;
        for f in self.shown() {
            match f.kind {
                Kind::Photo | Kind::Raw => photos += 1,
                Kind::Video => videos += 1,
                _ => other += 1,
            }
        }
        (photos, videos, other)
    }

    /// A time-left estimate once the scan has run a while.
    pub fn time_left(&self) -> Option<String> {
        let started = self.started?;
        let secs = started.elapsed().as_secs_f64();
        if secs < 20.0 || self.fraction < 0.05 || self.finished {
            return None;
        }
        let done = self.fraction * self.total as f64;
        let rate = done / secs;
        crate::words::time_left(((1.0 - self.fraction) * self.total as f64) as u64, rate)
    }

    /// The files "Get my photos back" saves.
    pub fn to_save(&self) -> Vec<&Found> {
        self.shown()
            .filter(|f| self.picked.contains(&f.id))
            .collect()
    }

    /// Files that open fine and aren't chosen yet.
    pub fn good_not_picked(&self) -> usize {
        self.shown()
            .filter(|f| f.verdict.is_good() && !self.picked.contains(&f.id))
            .count()
    }

    /// Chooses every file that opens fine.
    pub fn pick_all_good(&mut self) {
        let good: Vec<u64> = self
            .shown()
            .filter(|f| f.verdict.is_good())
            .map(|f| f.id)
            .collect();
        self.picked.extend(good);
    }

    /// Files that might not open.
    pub fn damaged(&self) -> usize {
        self.shown().filter(|f| !f.verdict.is_good()).count()
    }

    /// Picks a drive and moves to the next question.
    pub fn choose(&mut self, d: Drive) {
        self.reset_scan();
        let kind = d.kind;
        let low = d.chance == oopsie_recovery::model::Chance::Low;
        self.chosen = Some(d);
        self.screen = if low {
            Screen::ThisComputer
        } else if kind == DriveKind::DiskImage {
            self.start_scan();
            Screen::Scanning
        } else {
            Screen::WhatHappened
        };
    }

    /// After the question: the permission screen when the drive needs it, else start.
    pub fn answered(&mut self, what: What) {
        self.what = Some(what);
        if what == What::Struggling {
            self.screen = Screen::Failing;
            return;
        }
        self.next_after_question();
    }

    /// The permission screen when needed, else start scanning.
    pub fn next_after_question(&mut self) {
        let needs = self
            .chosen
            .as_ref()
            .is_some_and(|d| d.kind != DriveKind::DiskImage && !can_read(&d.path));
        if needs {
            self.screen = Screen::Permission;
        } else {
            self.start_scan();
        }
    }

    /// Opens the chosen drive (which may show the system's password prompt) and starts.
    pub fn start_scan(&mut self) {
        let Some(d) = self.chosen.clone() else { return };
        self.reset_scan();
        let target = if d.kind == DriveKind::DiskImage {
            ScanTarget::Image(PathBuf::from(&d.path))
        } else {
            ScanTarget::Drive {
                path: d.path.clone(),
                prompt: permission_prompt(d.kind, false),
            }
        };
        let work = work_dir();
        claim_work_dir(&work);
        self.work = Some(work.clone());
        let options = ScanOptions {
            worker_exe: self.worker_exe.clone(),
            work_dir: work,
            names_only: false,
            only_types: Vec::new(),
            inspector: Arc::clone(&self.inspector),
        };
        let (tx, rx) = unbounded();
        std::thread::spawn(move || {
            let _ = tx.send(ScanJob::start(&target, options));
        });
        self.open_rx = Some(rx);
        self.opening = Opening::Waiting;
        if d.kind == DriveKind::DiskImage {
            self.screen = Screen::Scanning;
        }
    }

    fn reset_scan(&mut self) {
        self.job = None;
        self.found.clear();
        self.camera_numbers = Default::default();
        self.fraction = 0.0;
        self.offset = 0;
        self.total = self.chosen.as_ref().map_or(0, |d| d.size);
        self.stage = None;
        self.finished = false;
        self.complete = false;
        self.problem = None;
        self.found_cells = vec![false; MAP_CELLS];
        self.bad_cells = vec![false; MAP_CELLS];
        self.bad_areas = 0;
        self.failing_shown = false;
        self.started = None;
        self.picked.clear();
        self.last_clicked = None;
        self.receipt = None;
        self.thumbs.clear();
    }

    /// Pauses or resumes.
    pub fn toggle_pause(&mut self) {
        if let Some(job) = &self.job {
            if job.is_paused() {
                job.resume()
            } else {
                job.pause()
            }
        }
    }

    /// True while paused.
    pub fn paused(&self) -> bool {
        self.job.as_ref().is_some_and(ScanJob::is_paused)
    }

    /// Quits: ends the scan and its helpers at once and removes the scan's working files.
    /// Never waits more than a moment, so the app closes when asked.
    pub fn quit(&mut self) {
        oopsie_recovery::preview::stop_system_thumbnails();
        if let Some(look) = self.looking.take() {
            look.stop.store(true, Ordering::SeqCst);
        }
        if let Some(mut w) = self.look_window.take() {
            let _ = w.kill();
            let _ = w.wait();
        }
        self.stop_saving();
        self.stop_copy();
        self.job = None;
        if let Some(work) = self.work.take() {
            let _ = std::fs::remove_dir_all(work);
        }
    }

    /// Stops looking; what's found stays.
    pub fn stop(&mut self) {
        if let Some(job) = &self.job {
            job.stop();
        }
    }

    /// Back to the start, dropping the scan.
    pub fn start_over(&mut self) {
        self.reset_scan();
        self.chosen = None;
        self.what = None;
        self.opening = Opening::Idle;
        self.screen = Screen::Start;
        self.dest = default_dest();
        self.dest_problem = None;
    }

    /// Checks the destination for the files to save.
    pub fn check_dest(&mut self) {
        let need: u64 = self.to_save().iter().map(|f| f.size).sum();
        let (mounts, disk) = match &self.chosen {
            Some(d) if d.kind != DriveKind::DiskImage => (
                d.mount_point.iter().map(PathBuf::from).collect::<Vec<_>>(),
                Some(d.path.clone()),
            ),
            _ => (Vec::new(), None),
        };
        self.dest_problem = recover::check_destination(&self.dest, &mounts, disk.as_deref(), need)
            .err()
            .map(|p| p.to_string());
    }

    /// Saves the chosen files in the background.
    pub fn save(&mut self) {
        self.check_dest();
        if self.dest_problem.is_some() {
            return;
        }
        let Some(source) = self.job.as_ref().and_then(ScanJob::source) else {
            self.dest_problem =
                Some("The card was unplugged. Plug it back in, then start again.".into());
            return;
        };
        let files: Vec<Found> = self.to_save().into_iter().cloned().collect();
        let opts = RecoverOptions {
            dest: self.dest.clone(),
            layout: if self.by_day {
                Layout::ByDate
            } else {
                Layout::KeepFolders
            },
        };
        let (tx, rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        self.save_stop = Arc::clone(&stop);
        self.saving = Some(SaveProgress {
            done: 0,
            total: files.len(),
            bytes: 0,
        });
        std::thread::spawn(move || {
            let refs: Vec<&Found> = files.iter().collect();
            let ptx = tx.clone();
            let r = recover::recover(source.as_ref(), &refs, &opts, &mut |done, total, bytes| {
                let _ = ptx.send(SaveMsg::Progress(SaveProgress { done, total, bytes }));
                if stop.load(Ordering::SeqCst) {
                    Go::Stop
                } else {
                    Go::On
                }
            });
            let _ = tx.send(SaveMsg::Done(r));
        });
        self.save_rx = Some(rx);
    }

    /// Stops saving after the current file.
    pub fn stop_saving(&self) {
        self.save_stop.store(true, Ordering::SeqCst);
    }

    /// Starts a safe copy of the chosen drive into `dest`.
    pub fn start_copy(&mut self, dest: PathBuf) {
        let Some(d) = self.chosen.clone() else { return };
        self.reset_scan();
        let (tx, rx) = unbounded();
        let stop = Arc::new(AtomicBool::new(false));
        self.copy_stop = Arc::clone(&stop);
        self.copy_path = Some(dest.clone());
        self.copy = None;
        std::thread::spawn(move || {
            let result = (|| -> Result<PathBuf, String> {
                let source = oopsie_recovery::device::DeviceSource::open(
                    &d.path,
                    &permission_prompt(d.kind, true),
                )
                .map_err(|e| refused_reason(&e))?;
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                let map = dest.with_extension("map");
                let mut imager = Imager::new(&source, dest.clone(), map, ImageOptions::default())
                    .map_err(|e| e.to_string())?;
                let ptx = tx.clone();
                let mut last = Instant::now();
                imager
                    .run(&mut |p: &ImageProgress| {
                        if last.elapsed() > Duration::from_millis(150) {
                            last = Instant::now();
                            let _ = ptx.send(CopyMsg::Progress(p.clone()));
                        }
                        if stop.load(Ordering::SeqCst) {
                            oopsie_recovery::image::Flow::Stop
                        } else {
                            oopsie_recovery::image::Flow::Continue
                        }
                    })
                    .map_err(|e| e.to_string())?;
                let _ = ptx.send(CopyMsg::Progress(imager.progress()));
                if stop.load(Ordering::SeqCst) {
                    return Err("You stopped the copy. Start it again later and it carries on from where it stopped.".into());
                }
                Ok(dest)
            })();
            let _ = tx.send(CopyMsg::Done(result));
        });
        self.copy_rx = Some(rx);
        self.screen = Screen::Copying;
    }

    /// Stops the safe copy; it can carry on later.
    pub fn stop_copy(&self) {
        self.copy_stop.store(true, Ordering::SeqCst);
    }

    /// True while copying.
    pub fn copying(&self) -> bool {
        self.copy_rx.is_some()
    }

    /// Looks for lost parts of the chosen drive, on a background thread.
    pub fn find_lost(&mut self) {
        let Some(d) = self.chosen.clone() else { return };
        self.problem = None;
        self.lost = None;
        self.repair = None;
        let (tx, rx) = unbounded();
        std::thread::spawn(move || {
            let result = if d.kind == DriveKind::DiskImage {
                oopsie_recovery::source::ImageSource::open(std::path::Path::new(&d.path))
                    .map(|s| oopsie_recovery::partition::find_lost(&s))
            } else {
                oopsie_recovery::device::DeviceSource::open(
                    &d.path,
                    &permission_prompt(d.kind, false),
                )
                .map(|s| oopsie_recovery::partition::find_lost(&s))
            };
            let _ = tx.send(result.map_err(|e| refused_reason(&e)));
        });
        self.lost_rx = Some(rx);
    }

    /// True while looking for lost parts.
    pub fn finding_lost(&self) -> bool {
        self.lost_rx.is_some()
    }

    /// True when the chosen drive can be repaired here. Only disk images (including safe
    /// copies) can: Oopsie never writes to a card or drive (`AGENTS.md §2.1`).
    pub fn can_repair(&self) -> bool {
        self.chosen
            .as_ref()
            .is_some_and(|d| d.kind == DriveKind::DiskImage)
    }

    /// Starts confirming a repair that lists `volume`.
    pub fn begin_repair(&mut self, volume: FoundVolume) {
        let name = self
            .chosen
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let file = format!(
            "{} first sector {stamp}.bin", // copy-lint: not shown (expert repair only)
            oopsie_recovery::naming::sanitize(&name)
        );
        self.repair = Some(Repair {
            volume,
            typed: String::new(),
            backup: home().join("Oopsie backups").join(file),
            result: None,
        });
    }

    /// Writes the repair after the person typed the name: saves the current first sector,
    /// then writes the new one and reads it back.
    pub fn apply_repair(&mut self) {
        let Some(d) = self.chosen.clone() else { return };
        let Some(r) = self.repair.as_mut() else {
            return;
        };
        if d.kind != DriveKind::DiskImage || r.typed.trim() != d.name {
            return;
        }
        let path = std::path::Path::new(&d.path);
        let result = (|| -> Result<(), String> {
            use oopsie_recovery::partition::{FileWriter, apply_repair, plan_repair, write_backup};
            let source =
                oopsie_recovery::source::ImageSource::open(path).map_err(|e| e.to_string())?;
            let plan = plan_repair(&source, &r.volume).map_err(|e| e.to_string())?;
            drop(source);
            if let Some(parent) = r.backup.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            write_backup(&plan, &r.backup).map_err(|e| e.to_string())?;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|e| e.to_string())?;
            apply_repair(&mut FileWriter(file), &plan, &r.backup).map_err(|e| e.to_string())
        })();
        r.result = Some(result);
    }
}

/// The sentence the system password prompt shows under "Oopsie wants to make changes".
pub fn permission_prompt(kind: DriveKind, copy: bool) -> String {
    let noun = crate::words::noun(kind);
    if copy {
        format!(
            "Oopsie wants to read your {noun} to make a safe copy of it. Nothing on the {noun} will change."
        )
    } else {
        format!(
            "Oopsie wants to read your {noun} to find your photos. Nothing on the {noun} will change."
        )
    }
}

/// True when the process can open the drive without asking.
fn can_read(path: &str) -> bool {
    let raw = path.replace("/dev/disk", "/dev/rdisk"); // copy-lint: not shown
    std::fs::File::open(if cfg!(target_os = "macos") {
        &raw
    } else {
        path
    })
    .is_ok()
}

fn refused_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => {
            if cfg!(windows) {
                "Oopsie needs to run as administrator to read the card. Close it, right-click Oopsie and choose Run as administrator.".into()
            } else {
                "Oopsie wasn't given permission to read the card. Try again, and type your password when asked.".into()
            }
        }
        std::io::ErrorKind::NotFound => {
            "The card isn't there any more. Plug it back in, then try again.".into()
        }
        _ => format!(
            "Oopsie couldn't open the card ({e}). Unplug it, plug it back in, then try again."
        ),
    }
}

/// `Pictures/Recovered by Oopsie/<today>`.
pub fn default_dest() -> PathBuf {
    let (y, m, d) = crate::words::today();
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let month = MONTHS
        .get((m as usize).saturating_sub(1))
        .copied()
        .unwrap_or("");
    let day = format!("{d} {month} {y}");
    home()
        .join("Pictures")
        .join("Recovered by Oopsie")
        .join(day)
}

/// Where safe copies go by default.
pub fn default_copy_dest(name: &str) -> PathBuf {
    let safe = oopsie_recovery::naming::sanitize(name);
    home()
        .join("Oopsie safe copies")
        .join(format!("{safe}.img"))
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

/// Oopsie's working folder for one scan, on the computer's own drive.
/// How a scan's working folder name starts.
const WORK_PREFIX: &str = "scan-"; // copy-lint: not shown

/// The file in a working folder that names the process using it.
const OWNER_FILE: &str = "owner"; // copy-lint: not shown

/// Marks `dir` as this process's working folder, for [`clean_old_work_dirs`].
fn claim_work_dir(dir: &std::path::Path) {
    if std::fs::create_dir_all(dir).is_ok() {
        let _ = std::fs::write(dir.join(OWNER_FILE), std::process::id().to_string());
    }
}

/// Removes working folders left by earlier runs that ended without cleaning up (a crash, a
/// forced quit): those whose owner has stopped running, and any older than a day.
pub fn clean_old_work_dirs() {
    clean_work_dirs_in(&std::env::temp_dir().join("Oopsie"));
}

fn clean_work_dirs_in(root: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for e in entries.flatten() {
        let owner_gone = std::fs::read_to_string(e.path().join(OWNER_FILE))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .is_some_and(|pid| pid != std::process::id() && !oopsie_platform::process_alive(pid));
        let old = owner_gone
            || e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > Duration::from_secs(24 * 3600));
        let ours = e.file_name().to_string_lossy().starts_with(WORK_PREFIX);
        if old && ours {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// A file being copied off the drive for a quick look.
#[derive(Debug)]
pub struct Look {
    /// The file.
    pub id: u64,
    done: Arc<std::sync::atomic::AtomicU64>,
    total: u64,
    stop: Arc<AtomicBool>,
    rx: Receiver<Option<PathBuf>>,
}

/// The name a quick look copy gets: the file's own name, or the one Oopsie gives it, made
/// safe as a single file name.
fn look_name(f: &Found) -> String {
    let name = if f.name.is_empty() {
        oopsie_recovery::naming::file_name(f)
    } else {
        f.name.clone()
    };
    let safe: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if safe.trim_matches('.').is_empty() {
        format!("file.{}", f.ext) // copy-lint: not shown
    } else {
        safe
    }
}

pub fn work_dir() -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    std::env::temp_dir()
        .join("Oopsie")
        .join(format!("{WORK_PREFIX}{stamp}"))
}

/// Verdict words for the results.
pub fn verdict_words(v: &Verdict) -> Option<&str> {
    match v {
        Verdict::PartlyDamaged(why) | Verdict::ProbablyDamaged(why) => Some(why.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_removes_folders_whose_owner_is_gone() {
        let root = tempfile::tempdir().unwrap_or_else(|_| std::process::abort());
        let mine = root.path().join(format!("{WORK_PREFIX}1"));
        let gone = root.path().join(format!("{WORK_PREFIX}2"));
        let unknown = root.path().join(format!("{WORK_PREFIX}3"));
        let other = root.path().join("not-a-scan");
        claim_work_dir(&mine);
        let _ = std::fs::create_dir_all(&gone);
        // No process has this id: ids are far smaller.
        let _ = std::fs::write(gone.join(OWNER_FILE), "4000000000");
        let _ = std::fs::create_dir_all(&unknown);
        let _ = std::fs::create_dir_all(&other);
        let _ = std::fs::write(other.join(OWNER_FILE), "4000000000");
        clean_work_dirs_in(root.path());
        assert!(mine.exists(), "this process's folder stays");
        assert!(!gone.exists(), "a dead owner's folder goes");
        assert!(unknown.exists(), "a recent folder with no owner stays");
        assert!(other.exists(), "folders that aren't Oopsie's scans stay");
    }
}
