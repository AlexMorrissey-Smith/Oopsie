//! Thumbnails from the operating system, for kinds Oopsie can't decode itself (HEIC, video,
//! documents). On macOS this runs Quick Look's `qlmanage`; elsewhere there is none.

use std::path::Path;

/// How long `qlmanage` may run before it is stopped.
#[cfg(target_os = "macos")]
const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Asks the system for a thumbnail of `file`, at most `size` pixels on its longest side.
#[cfg(target_os = "macos")]
pub(crate) fn thumbnail(file: &Path, size: u32) -> Option<image::DynamicImage> {
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!("oopsie-ql-{}-{n}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).ok()?;
    let result = (|| {
        let mut child = Command::new("/usr/bin/qlmanage")
            .arg("-t")
            .arg("-s")
            .arg(size.to_string())
            .arg("-o")
            .arg(&dir)
            .arg(file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if started.elapsed() < TIMEOUT => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        // qlmanage names its output after the input, plus `.png`. Take whatever image it wrote.
        let made = std::fs::read_dir(&dir)
            .ok()?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")))?;
        let bytes = std::fs::read(made).ok()?;
        image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).ok()
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// No system thumbnailer on this platform.
#[cfg(not(target_os = "macos"))]
pub(crate) fn thumbnail(_file: &Path, _size: u32) -> Option<image::DynamicImage> {
    None
}
