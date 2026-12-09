//! macOS: raw disks through `authopen`, sizes through DiskArbitration-free ioctls.

use crate::{Access, Device};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

const AUTHOPEN: &str = "/usr/libexec/authopen";
// _IOR('d', 24, uint32_t) and _IOR('d', 25, uint64_t) from <sys/disk.h>.
const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;

pub(crate) fn open_device(path: &str, _prompt: &str) -> io::Result<Device> {
    // Prefer the raw node: /dev/rdiskN reads far faster than /dev/diskN.
    let raw = to_raw(path);
    match File::open(&raw) {
        Ok(file) => {
            let (size, block_size) = geometry(&file)?;
            return Ok(Device {
                file,
                size,
                block_size,
                access: Access::Direct,
            });
        }
        Err(e) if !matches!(e.kind(), io::ErrorKind::PermissionDenied) => return Err(e),
        Err(_) => {}
    }
    let (ours, theirs) = UnixStream::pair()?;
    let mut child = Command::new(AUTHOPEN)
        .arg("-stdoutpipe")
        .arg("-o")
        .arg(libc::O_RDONLY.to_string())
        .arg(&raw)
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::null())
        .spawn()?;
    let got = crate::unix::recv_fd(&ours);
    let status = child.wait()?;
    let file = match got {
        Ok(f) => f,
        Err(_) if !status.success() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "permission was not given",
            ));
        }
        Err(e) => return Err(e),
    };
    let (size, block_size) = geometry(&file)?;
    Ok(Device {
        file,
        size,
        block_size,
        access: Access::Elevated,
    })
}

fn to_raw(path: &str) -> String {
    match path.strip_prefix("/dev/disk") {
        Some(rest) => format!("/dev/rdisk{rest}"),
        None => path.to_string(),
    }
}

pub(crate) fn geometry(file: &File) -> io::Result<(u64, u32)> {
    let meta = file.metadata()?;
    if meta.is_file() {
        return Ok((meta.len(), 512));
    }
    let mut block: u32 = 0;
    let mut count: u64 = 0;
    // SAFETY: each ioctl writes one value of the stated type through the pointer.
    unsafe {
        if libc::ioctl(file.as_raw_fd(), DKIOCGETBLOCKSIZE, &mut block) < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::ioctl(file.as_raw_fd(), DKIOCGETBLOCKCOUNT, &mut count) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let block = if block >= 512 { block } else { 512 };
    Ok((count.saturating_mul(u64::from(block)), block))
}

#[cfg(test)]
mod tests {
    #[test]
    fn raw_node_names() {
        assert_eq!(super::to_raw("/dev/disk4"), "/dev/rdisk4");
        assert_eq!(super::to_raw("/dev/disk4s1"), "/dev/rdisk4s1");
        assert_eq!(super::to_raw("/tmp/card.img"), "/tmp/card.img");
    }
}
