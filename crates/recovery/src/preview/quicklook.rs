//! Thumbnails from the operating system, for kinds Oopsie can't decode itself (HEIC, video,
//! documents). On macOS this runs Quick Look's `qlmanage`, and for videos `avconvert` first;
//! elsewhere there is none.

use std::path::Path;

/// Set when the app quits, so running thumbnailers stop at once.
static QUITTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Stops every running system thumbnailer, now and from here on. For quitting.
pub fn quit() {
    QUITTING.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// How long one system tool may run before it is stopped.
#[cfg(target_os = "macos")]
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// A fresh, empty temporary folder, removed when dropped.
#[cfg(target_os = "macos")]
struct TempDir(std::path::PathBuf);

#[cfg(target_os = "macos")]
impl TempDir {
    fn new() -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let dir =
            std::env::temp_dir().join(format!("oopsie-ql-{}-{n}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        Some(Self(dir))
    }
}

#[cfg(target_os = "macos")]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs `cmd` quietly, stopping it after [`TIMEOUT`] or when the app quits. True if it ran to
/// the end and succeeded.
#[cfg(target_os = "macos")]
fn run(cmd: &mut std::process::Command) -> bool {
    use std::process::Stdio;
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    if QUITTING.load(Ordering::SeqCst) {
        return false;
    }
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < TIMEOUT && !QUITTING.load(Ordering::SeqCst) => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Asks the system for a thumbnail of `file`, at most `size` pixels on its longest side.
#[cfg(target_os = "macos")]
pub(crate) fn thumbnail(file: &Path, size: u32) -> Option<image::DynamicImage> {
    let dir = TempDir::new()?;
    run(std::process::Command::new("/usr/bin/qlmanage")
        .arg("-t")
        .arg("-s")
        .arg(size.to_string())
        .arg("-o")
        .arg(&dir.0)
        .arg(file));
    // qlmanage names its output after the input, plus `.png`. Take whatever image it wrote.
    let made = std::fs::read_dir(&dir.0)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")))?;
    let bytes = std::fs::read(made).ok()?;
    image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()
}

/// A picture of a video's opening frame, at most `size` pixels on its longest side.
///
/// Quick Look takes its video thumbnails from the middle of the clip, which means reading the
/// whole file. Instead the first fifth of a second is cut out with `avconvert` (which needs
/// only the start of the file and its index), and Quick Look pictures that short clip. So a
/// file that holds just its first and last few megabytes, with nothing in between, still gets
/// a thumbnail.
#[cfg(target_os = "macos")]
pub(crate) fn video_frame(file: &Path, size: u32) -> Option<image::DynamicImage> {
    let dir = TempDir::new()?;
    let clip = dir.0.join("opening.mov");
    let made = run(std::process::Command::new("/usr/bin/avconvert")
        .arg("--source")
        .arg(file)
        .arg("--preset")
        .arg("Preset640x480")
        .arg("--duration")
        .arg("0.2")
        .arg("--replace")
        .arg("--output")
        .arg(&clip));
    if !made || !clip.exists() {
        return None;
    }
    thumbnail(&clip, size)
}

/// No system thumbnailer on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn thumbnail(_file: &Path, _size: u32) -> Option<image::DynamicImage> {
    None
}

/// No system video tools on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn video_frame(_file: &Path, _size: u32) -> Option<image::DynamicImage> {
    None
}
