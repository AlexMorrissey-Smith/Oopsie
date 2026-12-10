//! Carving in a worker process.
//!
//! PhotoRec keeps global state and is C code, so each carve runs in its own process: the host
//! app starts itself again with [`WORKER_FLAG`], and [`worker_main`] takes over. The two talk
//! in JSON lines. The parent writes one [`WorkerConfig`] line, then control words (`pause`,
//! `resume`, `stop`); the worker answers with [`WorkerMsg`] lines.
//!
//! On Unix the parent passes the already-open drive to the worker, so the person is asked for
//! permission once. On Windows the app already runs as administrator and the worker opens the
//! drive itself.

use crate::device::DeviceSource;
use crate::model::Run;
use crate::source::{BlockSource, ImageSource};
use oopsie_engine_sys::{CarveEnd, CarveOptions, CarveSink, CarveSource, CarvedFile, Control};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The first argument that makes a host run as a carve worker.
pub const WORKER_FLAG: &str = "--carve-worker";

/// What the worker should read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WorkerSource {
    /// A disk image file.
    Image(PathBuf),
    /// A drive handle inherited from the parent (Unix).
    Handle {
        /// The handle number.
        fd: i32,
        /// Size in bytes.
        size: u64,
        /// Block size in bytes.
        block: u32,
    },
    /// A drive path the worker opens itself (Windows).
    Device(String),
}

/// The worker's job.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerConfig {
    /// What to read.
    pub source: WorkerSource,
    /// Staging folder prefix (PhotoRec adds `.1`, `.2`, …). Must not be on the source.
    pub stage: PathBuf,
    /// Extensions to look for; empty for every type.
    pub only_types: Vec<String>,
    /// Keep files that fail PhotoRec's checks.
    pub keep_corrupted: bool,
}

/// What the worker reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorkerMsg {
    /// Where the scan is.
    Progress {
        /// PhotoRec's pass: 0 measures the block size, later passes carve.
        pass: u32,
        /// Byte offset being read.
        offset: u64,
        /// Source size.
        total: u64,
        /// Files found so far in this pass.
        files: u32,
    },
    /// A file was carved and staged.
    File {
        /// The staged copy.
        staged: PathBuf,
        /// Extension.
        ext: String,
        /// Size in bytes.
        size: u64,
        /// Where the bytes are on the source.
        runs: Vec<Run>,
    },
    /// Areas that couldn't be read since the last report.
    BadAreas(Vec<(u64, u64)>),
    /// Sector offsets read since the last report that may start a folder
    /// ([`crate::fs::looks_like_folder`]). Used afterwards to bring back original names from
    /// anywhere on the drive without a separate pass over it.
    Folders(Vec<u64>),
    /// Places that look like the start of a JPEG, at any byte ([`crate::hidden`]). Used
    /// afterwards to find pictures the deep search can't see.
    Jpegs(Vec<u64>),
    /// The carve ended.
    Done {
        /// True if every pass ran to the end.
        finished: bool,
    },
    /// The carve could not run.
    Error(String),
}

/// Runs the worker: reads its config from standard input, carves, and reports on standard
/// output. Hosts call this when their first argument is [`WORKER_FLAG`]. Returns the exit code.
pub fn worker_main() -> i32 {
    let stdin = io::stdin();
    let mut lines = stdin.lock().lines();
    let config: WorkerConfig = match lines.next() {
        Some(Ok(line)) => match serde_json::from_str(&line) {
            Ok(c) => c,
            Err(e) => return fail(&format!("bad worker config: {e}")),
        },
        _ => return fail("no worker config"),
    };
    let control = Arc::new(Controls::default());
    {
        let control = Arc::clone(&control);
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                match line.trim() {
                    "pause" => control.paused.store(true, Ordering::SeqCst),
                    "resume" => control.paused.store(false, Ordering::SeqCst),
                    "stop" => control.stop.store(true, Ordering::SeqCst),
                    _ => {}
                }
            }
            // The parent went away: stop.
            control.stop.store(true, Ordering::SeqCst);
        });
    }
    match run_worker(&config, &control, &mut io::stdout()) {
        Ok(()) => 0,
        Err(e) => fail(&e.to_string()),
    }
}

fn fail(msg: &str) -> i32 {
    let _ = send(&mut io::stdout(), &WorkerMsg::Error(msg.to_string()));
    2
}

fn send(out: &mut dyn Write, msg: &WorkerMsg) -> io::Result<()> {
    let line = serde_json::to_string(msg).map_err(io::Error::other)?;
    writeln!(out, "{line}")?;
    out.flush()
}

#[derive(Debug, Default)]
struct Controls {
    paused: AtomicBool,
    stop: AtomicBool,
}

/// The most folder marks one worker keeps; past this the rest are dropped (a drive that full of
/// folder-like sectors is not a camera card).
const MAX_FOLDER_MARKS: usize = 2_000_000;

/// The most JPEG marks one worker keeps.
const MAX_JPEG_MARKS: usize = 4_000_000;

struct Adapter<'a> {
    source: &'a dyn BlockSource,
    /// Folder marks not yet sent, and how many were found in all.
    folders: std::sync::Mutex<(Vec<u64>, usize)>,
    /// JPEG marks not yet sent, and how many were found in all.
    jpegs: std::sync::Mutex<(Vec<u64>, usize)>,
}

impl CarveSource for Adapter<'_> {
    fn size(&self) -> u64 {
        self.source.len()
    }
    fn sector_size(&self) -> u32 {
        self.source.block_size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read_at(offset, buf)?;
        let data = buf.get(..n).unwrap_or_default();
        self.mark_folders(offset, data);
        self.mark_jpegs(offset, data);
        Ok(n)
    }
}

impl Adapter<'_> {
    /// Notes each 512-byte sector in `data` (read at `offset`) that may start a folder.
    fn mark_folders(&self, offset: u64, data: &[u8]) {
        const SECTOR: u64 = 512;
        let first = offset.next_multiple_of(SECTOR);
        let Ok(mut skip) = usize::try_from(first - offset) else {
            return;
        };
        let mut found = Vec::new();
        while let Some(sector) = data.get(skip..skip.saturating_add(SECTOR as usize)) {
            if crate::fs::looks_like_folder(sector) {
                found.push(offset + skip as u64);
            }
            skip += SECTOR as usize;
        }
        if found.is_empty() {
            return;
        }
        if let Ok(mut f) = self.folders.lock() {
            let room = MAX_FOLDER_MARKS.saturating_sub(f.1);
            found.truncate(room);
            f.1 += found.len();
            f.0.extend(found);
        }
    }

    /// Notes every place in `data` (read at `offset`) that looks like a JPEG start.
    fn mark_jpegs(&self, offset: u64, data: &[u8]) {
        let mut found: Vec<u64> = crate::hidden::starts(data)
            .map(|i| offset + i as u64)
            .collect();
        if found.is_empty() {
            return;
        }
        if let Ok(mut j) = self.jpegs.lock() {
            let room = MAX_JPEG_MARKS.saturating_sub(j.1);
            found.truncate(room);
            j.1 += found.len();
            j.0.extend(found);
        }
    }

    fn take_jpegs(&self) -> Vec<u64> {
        self.jpegs
            .lock()
            .map(|mut j| std::mem::take(&mut j.0))
            .unwrap_or_default()
    }

    fn take_folders(&self) -> Vec<u64> {
        self.folders
            .lock()
            .map(|mut f| std::mem::take(&mut f.0))
            .unwrap_or_default()
    }
}

struct Reporter<'a> {
    out: &'a mut dyn Write,
    control: &'a Controls,
    last: Instant,
    device: Option<&'a DeviceSource>,
    bad_sent: usize,
    adapter: &'a Adapter<'a>,
}

impl Reporter<'_> {
    fn flush_folders(&mut self) {
        let marks = self.adapter.take_folders();
        if !marks.is_empty() {
            let _ = send(self.out, &WorkerMsg::Folders(marks));
        }
        let marks = self.adapter.take_jpegs();
        if !marks.is_empty() {
            let _ = send(self.out, &WorkerMsg::Jpegs(marks));
        }
    }

    fn flush_bad(&mut self) {
        let Some(dev) = self.device else { return };
        let areas = dev.bad_areas();
        if areas.len() > self.bad_sent {
            let new = areas
                .get(self.bad_sent..)
                .map(<[_]>::to_vec)
                .unwrap_or_default();
            self.bad_sent = areas.len();
            let _ = send(self.out, &WorkerMsg::BadAreas(new));
        }
    }
}

impl CarveSink for Reporter<'_> {
    fn file(&mut self, file: CarvedFile) {
        let msg = WorkerMsg::File {
            staged: file.staged,
            ext: file.ext,
            size: file.size,
            runs: file
                .runs
                .iter()
                .map(|r| Run {
                    offset: r.offset,
                    len: r.len,
                })
                .collect(),
        };
        if send(self.out, &msg).is_err() {
            self.control.stop.store(true, Ordering::SeqCst);
        }
    }

    fn progress(&mut self, pass: u32, offset: u64, total: u64, files: u32) -> Control {
        if self.last.elapsed() >= Duration::from_millis(150) {
            self.last = Instant::now();
            self.flush_bad();
            self.flush_folders();
            if send(
                self.out,
                &WorkerMsg::Progress {
                    pass,
                    offset,
                    total,
                    files,
                },
            )
            .is_err()
            {
                return Control::Stop;
            }
        }
        while self.control.paused.load(Ordering::SeqCst)
            && !self.control.stop.load(Ordering::SeqCst)
        {
            std::thread::sleep(Duration::from_millis(100));
        }
        if self.control.stop.load(Ordering::SeqCst) {
            Control::Stop
        } else {
            Control::Continue
        }
    }
}

fn run_worker(config: &WorkerConfig, control: &Controls, out: &mut dyn Write) -> io::Result<()> {
    let mut device: Option<DeviceSource> = None;
    let mut image: Option<ImageSource> = None;
    match &config.source {
        WorkerSource::Image(path) => image = Some(ImageSource::open(path)?),
        #[cfg(unix)]
        WorkerSource::Handle { fd, size, block } => {
            let file = oopsie_platform::adopt_handle(*fd)?;
            device = Some(DeviceSource::new(file, *size, *block, "drive".into()));
        }
        #[cfg(not(unix))]
        WorkerSource::Handle { .. } => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "handles are Unix only",
            ));
        }
        WorkerSource::Device(path) => device = Some(DeviceSource::open(path, "")?),
    }
    let source: &dyn BlockSource = match (&device, &image) {
        (Some(d), _) => d,
        (None, Some(i)) => i,
        (None, None) => return Err(io::Error::other("no source")),
    };
    let dev_ref = device.as_ref();
    let options = CarveOptions {
        only_types: config.only_types.clone(),
        keep_corrupted: config.keep_corrupted,
    };
    if let Some(parent) = config.stage.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let adapter = Adapter {
        source,
        folders: std::sync::Mutex::new((Vec::new(), 0)),
        jpegs: std::sync::Mutex::new((Vec::new(), 0)),
    };
    let mut reporter = Reporter {
        out,
        control,
        last: Instant::now(),
        device: dev_ref,
        bad_sent: 0,
        adapter: &adapter,
    };
    let result = oopsie_engine_sys::carve(&adapter, &mut reporter, &config.stage, &options);
    reporter.flush_bad();
    reporter.flush_folders();
    match result {
        Ok(end) => send(
            reporter.out,
            &WorkerMsg::Done {
                finished: end == CarveEnd::Finished,
            },
        ),
        Err(e) => send(reporter.out, &WorkerMsg::Error(e.to_string())),
    }
}

/// A running carve worker, seen from the parent.
#[derive(Debug)]
pub struct CarveProcess {
    child: Child,
    stdin: Mutex<Option<ChildStdin>>,
}

impl CarveProcess {
    /// Starts `exe` as a worker for `config`. Each message it sends goes to `on_msg`, on a
    /// reader thread, until the worker exits.
    pub fn start(
        exe: &Path,
        config: &WorkerConfig,
        on_msg: impl FnMut(WorkerMsg) + Send + 'static,
    ) -> io::Result<Self> {
        let mut child = Command::new(exe)
            .arg(WORKER_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no worker stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no worker stdout"))?;
        let line = serde_json::to_string(config).map_err(io::Error::other)?;
        writeln!(stdin, "{line}")?;
        stdin.flush()?;
        let mut on_msg = on_msg;
        std::thread::spawn(move || {
            let mut ended = false;
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if let Ok(msg) = serde_json::from_str::<WorkerMsg>(&line) {
                    ended |= matches!(msg, WorkerMsg::Done { .. } | WorkerMsg::Error(_));
                    on_msg(msg);
                }
            }
            if !ended {
                on_msg(WorkerMsg::Error("the search stopped unexpectedly".into()));
            }
        });
        Ok(Self {
            child,
            stdin: Mutex::new(Some(stdin)),
        })
    }

    fn say(&self, word: &str) {
        if let Ok(mut guard) = self.stdin.lock()
            && let Some(stdin) = guard.as_mut()
        {
            let _ = writeln!(stdin, "{word}");
            let _ = stdin.flush();
        }
    }

    /// Pauses the carve.
    pub fn pause(&self) {
        self.say("pause");
    }

    /// Resumes a paused carve.
    pub fn resume(&self) {
        self.say("resume");
    }

    /// Asks the carve to stop; it reports `Done` soon after.
    pub fn stop(&self) {
        self.say("resume");
        self.say("stop");
    }

    /// Ends the worker at once, without waiting for it to wind down. For quitting.
    pub fn kill(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// Waits for the worker to exit.
    pub fn wait(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.stdin.lock() {
            guard.take();
        }
        self.child.wait().map(|_| ())
    }
}

impl Drop for CarveProcess {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.stop();
            std::thread::sleep(Duration::from_millis(200));
            if let Ok(None) = self.child.try_wait() {
                let _ = self.child.kill();
            }
            let _ = self.child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_config_round_trips() {
        let c = WorkerConfig {
            source: WorkerSource::Handle {
                fd: 5,
                size: 64,
                block: 512,
            },
            stage: PathBuf::from("/tmp/x/recup"),
            only_types: vec!["jpg".into()],
            keep_corrupted: false,
        };
        let s = serde_json::to_string(&c).unwrap();
        let back: WorkerConfig = serde_json::from_str(&s).unwrap();
        assert_eq!(back.stage, c.stage);
    }

    #[test]
    fn worker_carves_an_image_in_process() {
        // Run the worker logic in this process against an image with one PNG in it.
        let mut img = image::RgbImage::new(64, 48);
        for (i, p) in img.pixels_mut().enumerate() {
            *p = image::Rgb([(i % 256) as u8, 30, 200]);
        }
        let mut png = std::io::Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        let mut disk = vec![0u8; 2 * 1024 * 1024];
        disk[65536..65536 + png.len()].copy_from_slice(&png);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.img");
        std::fs::write(&path, &disk).unwrap();
        let config = WorkerConfig {
            source: WorkerSource::Image(path),
            stage: dir.path().join("stage/recup"),
            only_types: vec![],
            keep_corrupted: false,
        };
        let mut out = Vec::new();
        run_worker(&config, &Controls::default(), &mut out).unwrap();
        let msgs: Vec<WorkerMsg> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(
            msgs.iter()
                .any(|m| matches!(m, WorkerMsg::File { ext, runs, .. }
            if ext == "png" && runs.first().map(|r| r.offset) == Some(65536)))
        );
        assert!(matches!(
            msgs.last(),
            Some(WorkerMsg::Done { finished: true })
        ));
    }
}
