//! Reading a real drive: aligned reads, and salvaging what can be read around bad areas.

use crate::source::{BlockSource, read_full_at};
use std::fs::File;
use std::io;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// The most bad areas remembered; a dying drive can report millions.
const MAX_BAD_AREAS: usize = 100_000;

/// A drive opened read-only. Reads are aligned to the block size, as raw devices need. When a
/// read fails, the readable blocks around the bad ones are still returned (bad blocks read as
/// zeros) and the bad area is remembered.
#[derive(Debug)]
pub struct DeviceSource {
    file: File,
    size: u64,
    block: u32,
    label: String,
    bad_blocks: AtomicU64,
    bad_areas: Mutex<Vec<(u64, u64)>>,
}

impl DeviceSource {
    /// Wraps an open drive.
    pub fn new(file: File, size: u64, block: u32, label: String) -> Self {
        let block = if block.is_power_of_two() && block >= 512 {
            block
        } else {
            512
        };
        Self {
            file,
            size,
            block,
            label,
            bad_blocks: AtomicU64::new(0),
            bad_areas: Mutex::new(Vec::new()),
        }
    }

    /// Opens a drive by path, asking for permission if needed (see `oopsie_platform`).
    pub fn open(path: &str, prompt: &str) -> io::Result<Self> {
        let dev = oopsie_platform::open_device(path, prompt)?;
        Ok(Self::new(
            dev.file,
            dev.size,
            dev.block_size,
            path.to_string(),
        ))
    }

    /// The underlying handle, for passing to a worker process.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// How many blocks failed to read so far.
    pub fn bad_block_count(&self) -> u64 {
        self.bad_blocks.load(Ordering::Relaxed)
    }

    /// The bad areas seen so far, as (offset, length).
    pub fn bad_areas(&self) -> Vec<(u64, u64)> {
        self.bad_areas.lock().map(|v| v.clone()).unwrap_or_default()
    }

    fn note_bad(&self, offset: u64, len: u64) {
        self.bad_blocks
            .fetch_add(len / u64::from(self.block).max(1), Ordering::Relaxed);
        if let Ok(mut v) = self.bad_areas.lock() {
            if let Some(last) = v.last_mut() {
                if last.0.saturating_add(last.1) == offset {
                    last.1 = last.1.saturating_add(len);
                    return;
                }
            }
            if v.len() < MAX_BAD_AREAS {
                v.push((offset, len));
            }
        }
    }

    /// Reads an aligned span. On error, retries block by block and zero-fills the bad ones.
    fn read_aligned(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        match read_full_at(&self.file, offset, buf) {
            Ok(n) => Ok(n),
            Err(_) => {
                let block = self.block as usize;
                let mut done = 0usize;
                while done < buf.len() {
                    let end = (done + block).min(buf.len());
                    let Some(chunk) = buf.get_mut(done..end) else {
                        break;
                    };
                    let pos = offset.saturating_add(done as u64);
                    match read_full_at(&self.file, pos, chunk) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(_) => {
                            chunk.fill(0);
                            self.note_bad(pos, chunk.len() as u64);
                        }
                    }
                    done = end;
                }
                Ok(done)
            }
        }
    }
}

impl BlockSource for DeviceSource {
    fn len(&self) -> u64 {
        self.size
    }

    fn block_size(&self) -> u32 {
        self.block
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.size || buf.is_empty() {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.size - offset) as usize;
        let block = u64::from(self.block);
        let start = offset - offset % block;
        let end = offset.saturating_add(want as u64);
        let end_aligned = end
            .div_ceil(block)
            .saturating_mul(block)
            .min(self.size.div_ceil(block) * block);
        if start == offset && end_aligned == end {
            let Some(dst) = buf.get_mut(..want) else {
                return Ok(0);
            };
            return self.read_aligned(offset, dst);
        }
        let span = usize::try_from(end_aligned - start)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "read too large"))?;
        let mut tmp = vec![0u8; span];
        let got = self.read_aligned(start, &mut tmp)?;
        let skip = (offset - start) as usize;
        let n = got.saturating_sub(skip).min(want);
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), tmp.get(skip..skip + n)) {
            dst.copy_from_slice(src);
        }
        Ok(n)
    }

    fn describe(&self) -> String {
        self.label.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn unaligned_reads_match_the_file() {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let data: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        f.write_all(&data).unwrap();
        let src = DeviceSource::new(File::open(f.path()).unwrap(), 5000, 512, "t".into());
        let mut buf = [0u8; 700];
        assert_eq!(src.read_at(1000, &mut buf).unwrap(), 700);
        assert_eq!(&buf[..], &data[1000..1700]);
        let mut tail = [0u8; 100];
        assert_eq!(src.read_at(4950, &mut tail).unwrap(), 50);
        assert_eq!(&tail[..50], &data[4950..]);
    }
}
