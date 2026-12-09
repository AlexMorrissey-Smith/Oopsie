//! Read-only access to whatever is being recovered: a drive or a disk image.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// Something Oopsie can read bytes from. Read-only by design: there is no write method.
pub trait BlockSource: Send + Sync {
    /// Total size in bytes.
    fn len(&self) -> u64;
    /// True when the source holds no bytes.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The size of one block on the device, in bytes (512 for most cards and images).
    fn block_size(&self) -> u32 {
        512
    }
    /// Read up to `buf.len()` bytes at `offset`. Returns how many were read; fewer than asked
    /// only at the end of the source.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;
    /// A short description for logs.
    fn describe(&self) -> String;
}

/// A disk image file (`.img`, `.dd`, `.dmg` without compression).
#[derive(Debug)]
pub struct ImageSource {
    file: File,
    len: u64,
    path: PathBuf,
}

impl ImageSource {
    /// Opens `path` read-only.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Self {
            file,
            len,
            path: path.to_path_buf(),
        })
    }
}

impl BlockSource for ImageSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        read_full_at(&self.file, offset, buf)
    }

    fn describe(&self) -> String {
        self.path.display().to_string()
    }
}

/// Reads until `buf` is full or the end of the file is reached.
pub(crate) fn read_full_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    let mut done = 0usize;
    while done < buf.len() {
        let Some(pos) = offset.checked_add(done as u64) else {
            break;
        };
        let Some(rest) = buf.get_mut(done..) else {
            break;
        };
        let n = pread(file, rest, pos)?;
        if n == 0 {
            break;
        }
        done += n;
    }
    Ok(done)
}

#[cfg(unix)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    file.read_at(buf, offset)
}

#[cfg(windows)]
fn pread(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::windows::fs::FileExt;
    file.seek_read(buf, offset)
}

/// An in-memory source, for tests.
#[derive(Debug, Clone)]
pub struct MemSource(pub Vec<u8>);

impl BlockSource for MemSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Ok(start) = usize::try_from(offset) else {
            return Ok(0);
        };
        let Some(src) = self.0.get(start..) else {
            return Ok(0);
        };
        let n = src.len().min(buf.len());
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), src.get(..n)) {
            dst.copy_from_slice(src);
        }
        Ok(n)
    }

    fn describe(&self) -> String {
        format!("memory ({} bytes)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn image_reads_and_stops_at_end() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(&[1, 2, 3, 4, 5]).unwrap();
        let src = ImageSource::open(f.path()).unwrap();
        assert_eq!(src.len(), 5);
        let mut buf = [0u8; 4];
        assert_eq!(src.read_at(3, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], &[4, 5]);
        assert_eq!(src.read_at(10, &mut buf).unwrap(), 0);
    }

    #[test]
    fn mem_source_handles_huge_offsets() {
        let src = MemSource(vec![9; 8]);
        let mut buf = [0u8; 4];
        assert_eq!(src.read_at(u64::MAX, &mut buf).unwrap(), 0);
    }
}
