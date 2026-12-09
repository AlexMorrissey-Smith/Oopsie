//! Bounds-checked byte readers. Every number read from a recovered file is hostile, so each
//! read returns `None` instead of indexing past the end.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Byte order of a TIFF structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Endian {
    Little,
    Big,
}

/// `len` bytes at `off`, or `None` when any of them lie outside `d`.
pub(crate) fn slice(d: &[u8], off: usize, len: usize) -> Option<&[u8]> {
    d.get(off..off.checked_add(len)?)
}

/// A fixed-size array at `off`.
pub(crate) fn array<const N: usize>(d: &[u8], off: usize) -> Option<[u8; N]> {
    slice(d, off, N)?.try_into().ok()
}

pub(crate) fn be_u16(d: &[u8], off: usize) -> Option<u16> {
    array(d, off).map(u16::from_be_bytes)
}

pub(crate) fn be_u32(d: &[u8], off: usize) -> Option<u32> {
    array(d, off).map(u32::from_be_bytes)
}

pub(crate) fn be_u64(d: &[u8], off: usize) -> Option<u64> {
    array(d, off).map(u64::from_be_bytes)
}

pub(crate) fn u16_at(d: &[u8], off: usize, e: Endian) -> Option<u16> {
    let b = array(d, off)?;
    Some(match e {
        Endian::Little => u16::from_le_bytes(b),
        Endian::Big => u16::from_be_bytes(b),
    })
}

pub(crate) fn u32_at(d: &[u8], off: usize, e: Endian) -> Option<u32> {
    let b = array(d, off)?;
    Some(match e {
        Endian::Little => u32::from_le_bytes(b),
        Endian::Big => u32::from_be_bytes(b),
    })
}

/// True when `d` starts with `prefix`.
pub(crate) fn starts(d: &[u8], prefix: &[u8]) -> bool {
    d.starts_with(prefix)
}

/// The bytes of a file: the in-memory copy the caller gave us, plus the file on disk when there
/// is one, so checks can look past the in-memory cap (a video's index at the end of a 4 GB
/// file, say) without loading everything.
pub(crate) struct Src<'a> {
    data: &'a [u8],
    file: Option<File>,
    len: u64,
}

impl<'a> Src<'a> {
    /// Wraps `data`, and opens `file` read-only when given. The length is the larger of the two,
    /// because the caller may have capped `data`.
    pub(crate) fn new(data: &'a [u8], file: Option<&Path>) -> Self {
        let data_len = u64::try_from(data.len()).unwrap_or(u64::MAX);
        let file = file.and_then(|p| File::open(p).ok());
        let file_len = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map_or(0, |m| m.len());
        Self {
            data,
            file,
            len: data_len.max(file_len),
        }
    }

    /// The bytes held in memory.
    pub(crate) fn data(&self) -> &'a [u8] {
        self.data
    }

    /// The full length of the file.
    pub(crate) fn len(&self) -> u64 {
        self.len
    }

    /// True when the in-memory copy is shorter than the file, so a missing end in `data` does
    /// not mean the file itself is cut short.
    pub(crate) fn capped(&self) -> bool {
        u64::try_from(self.data.len()).map_or(true, |n| n < self.len)
    }

    /// Reads up to `buf.len()` bytes at `off`. Returns how many were read.
    pub(crate) fn read_at(&mut self, off: u64, buf: &mut [u8]) -> usize {
        if let Ok(start) = usize::try_from(off)
            && let Some(src) = slice(self.data, start, buf.len())
        {
            buf.copy_from_slice(src);
            return buf.len();
        }
        if let Some(f) = self.file.as_mut() {
            if f.seek(SeekFrom::Start(off)).is_err() {
                return 0;
            }
            let mut done = 0;
            // Bounded: each pass reads at least one byte or stops.
            while done < buf.len() {
                match buf.get_mut(done..).map(|rest| f.read(rest)) {
                    Some(Ok(0)) | None | Some(Err(_)) => break,
                    Some(Ok(n)) => done = done.saturating_add(n),
                }
            }
            return done;
        }
        // No file: copy what the in-memory part has.
        let Ok(start) = usize::try_from(off) else {
            return 0;
        };
        let Some(rest) = self.data.get(start..) else {
            return 0;
        };
        let n = rest.len().min(buf.len());
        if let (Some(dst), Some(src)) = (buf.get_mut(..n), rest.get(..n)) {
            dst.copy_from_slice(src);
        }
        n
    }

    /// Reads up to `max` bytes at `off` into a new buffer.
    pub(crate) fn read_vec(&mut self, off: u64, max: usize) -> Vec<u8> {
        let avail = usize::try_from(self.len.saturating_sub(off)).unwrap_or(usize::MAX);
        let mut buf = vec![0; max.min(avail)];
        let n = self.read_at(off, &mut buf);
        buf.truncate(n);
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_refuse_out_of_range() {
        let d = [1u8, 2, 3];
        assert_eq!(be_u16(&d, 1), Some(0x0203));
        assert_eq!(be_u16(&d, 2), None);
        assert_eq!(be_u32(&d, 0), None);
        assert_eq!(u16_at(&d, usize::MAX, Endian::Little), None);
        assert_eq!(slice(&d, usize::MAX, 2), None);
    }

    #[test]
    fn src_reads_past_the_cap_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        std::fs::write(&path, [0u8, 1, 2, 3, 4, 5, 6, 7]).unwrap();
        let data = [0u8, 1, 2, 3];
        let mut src = Src::new(&data, Some(&path));
        assert_eq!(src.len(), 8);
        assert!(src.capped());
        assert_eq!(src.read_vec(6, 10), vec![6, 7]);
        let mut mem = Src::new(&data, None);
        assert!(!mem.capped());
        assert_eq!(mem.read_vec(2, 10), vec![2, 3]);
        assert_eq!(mem.read_vec(9, 10), Vec::<u8>::new());
    }
}
