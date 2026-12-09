//! Unix pieces shared by macOS and Linux.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

pub(crate) fn clear_cloexec(file: &File) -> io::Result<i32> {
    let fd = file.as_raw_fd();
    // SAFETY: `fd` is an open descriptor owned by `file`; F_GETFD/F_SETFD only change its
    // close-on-exec flag.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

pub(crate) fn adopt(fd: i32) -> io::Result<File> {
    if fd < 3 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a passed handle",
        ));
    }
    // SAFETY: F_GETFD checks the descriptor is open before we take ownership of it.
    if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the parent passed this descriptor to us for our exclusive use, and it is open.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = File::from(owned);
    // Don't pass it further on.
    // SAFETY: as in clear_cloexec.
    unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    Ok(file)
}

pub(crate) fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill with signal 0 sends nothing; it only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    // EPERM means it exists but belongs to someone else.
    r == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub(crate) fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Receives one file descriptor sent with SCM_RIGHTS over `sock`.
pub(crate) fn recv_fd(sock: &UnixStream) -> io::Result<File> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    // Room for one descriptor's control message, generously sized and aligned.
    let mut cmsg_buf = [0u64; 8];
    // SAFETY: msghdr is plain data; zeroed is a valid empty header.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cmsg_buf.as_mut_ptr().cast();
    msg.msg_controllen = std::mem::size_of_val(&cmsg_buf) as _;
    // SAFETY: every pointer in `msg` points at live buffers of the stated sizes.
    let n = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CMSG_FIRSTHDR/CMSG_DATA walk the control buffer the kernel just filled, within
    // msg_controllen.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null()
            || (*cmsg).cmsg_level != libc::SOL_SOCKET
            || (*cmsg).cmsg_type != libc::SCM_RIGHTS
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "no access was given",
            ));
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(cmsg) as *const libc::c_int);
        if fd < 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "no access was given",
            ));
        }
        Ok(File::from(OwnedFd::from_raw_fd(fd)))
    }
}

/// Sends `file`'s descriptor over `sock` with SCM_RIGHTS.
#[cfg(not(target_os = "macos"))]
pub(crate) fn send_fd(sock: &UnixStream, file: &File) -> io::Result<()> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut cmsg_buf = [0u64; 8];
    // SAFETY: as in recv_fd; we fill one SCM_RIGHTS message holding one descriptor.
    unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cmsg_buf.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) as _;
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::other("no room for the control message"));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<libc::c_int>() as u32) as _;
        std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::c_int, file.as_raw_fd());
        if libc::sendmsg(sock.as_raw_fd(), &msg, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn run_open_helper(_path: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "macOS uses authopen",
    ))
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn run_open_helper(path: &str) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: standard output was set up by our parent as one end of a socket pair; we borrow
    // it as a UnixStream and forget it afterwards so it is not closed twice.
    let sock = unsafe { UnixStream::from_raw_fd(1) };
    let result = send_fd(&sock, &file);
    std::mem::forget(sock);
    result
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn open_device(path: &str, _prompt: &str) -> io::Result<crate::Device> {
    use std::process::{Command, Stdio};
    match File::open(path) {
        Ok(file) => {
            let (size, block_size) = geometry(&file)?;
            Ok(crate::Device {
                file,
                size,
                block_size,
                access: crate::Access::Direct,
            })
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied) => {
            let (ours, theirs) = UnixStream::pair()?;
            let exe = std::env::current_exe()?;
            let mut child = Command::new("pkexec")
                .arg(exe)
                .arg("--open-helper")
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::from(OwnedFd::from(theirs)))
                .spawn()?;
            let got = recv_fd(&ours);
            let _ = child.wait();
            let file = got?;
            let (size, block_size) = geometry(&file)?;
            Ok(crate::Device {
                file,
                size,
                block_size,
                access: crate::Access::Elevated,
            })
        }
        Err(e) => Err(e),
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn geometry(file: &File) -> io::Result<(u64, u32)> {
    let meta = file.metadata()?;
    if meta.is_file() {
        return Ok((meta.len(), 512));
    }
    #[cfg(target_os = "linux")]
    {
        const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
        const BLKSSZGET: libc::c_ulong = 0x1268;
        let mut size: u64 = 0;
        let mut ssz: libc::c_int = 0;
        // SAFETY: both ioctls write one value of the given type through the pointer.
        unsafe {
            if libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut size) < 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::ioctl(file.as_raw_fd(), BLKSSZGET as _, &mut ssz) < 0 {
                ssz = 512;
            }
        }
        let block = u32::try_from(ssz).ok().filter(|b| *b >= 512).unwrap_or(512);
        Ok((size, block))
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::io::{Seek, SeekFrom};
        let mut f = file.try_clone()?;
        let size = f.seek(SeekFrom::End(0))?;
        Ok((size, 512))
    }
}

pub(crate) fn free_space(path: &std::path::Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path has a NUL byte"))?;
    // SAFETY: statvfs is plain data; zeroed is valid and the call fills it.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a valid C string and `st` a valid out pointer.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    #[allow(clippy::unnecessary_cast)]
    Ok((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}
