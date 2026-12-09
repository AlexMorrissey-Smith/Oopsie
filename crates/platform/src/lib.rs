//! Platform code for Oopsie: opening drives read-only, asking the system for permission when
//! needed, and handing an open drive to a worker process.
//!
//! This is one of the two crates allowed `unsafe` (`AGENTS.md §2.2`). Every block says why it
//! is sound.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs::File;
use std::io;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

/// What it took to open a drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Opened directly: we already had permission.
    Direct,
    /// The system asked the person for permission (an admin password) first.
    Elevated,
}

/// An open drive, read-only.
#[derive(Debug)]
pub struct Device {
    /// The open handle. Only ever read.
    pub file: File,
    /// Size in bytes.
    pub size: u64,
    /// Block size in bytes. Reads must be aligned to it.
    pub block_size: u32,
    /// How it was opened.
    pub access: Access,
}

/// Opens a raw drive (`/dev/disk4`, `/dev/sdb`, `\\.\PhysicalDrive1`) read-only. When the
/// process lacks permission, asks the system for it: on macOS through `authopen` (the standard
/// admin password prompt), on Linux through `pkexec`. On Windows the app must already run as
/// administrator.
pub fn open_device(path: &str, prompt: &str) -> io::Result<Device> {
    #[cfg(target_os = "macos")]
    {
        macos::open_device(path, prompt)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unix::open_device(path, prompt)
    }
    #[cfg(windows)]
    {
        let _ = prompt;
        windows::open_device(path)
    }
}

/// Size and block size of an already open drive or file.
pub fn device_geometry(file: &File) -> io::Result<(u64, u32)> {
    #[cfg(target_os = "macos")]
    {
        macos::geometry(file)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        unix::geometry(file)
    }
    #[cfg(windows)]
    {
        windows::geometry(file)
    }
}

/// Makes `file` survive into a child process and returns the handle number to pass on its
/// command line. Unix only; on Windows the child opens the drive itself.
#[cfg(unix)]
pub fn share_with_child(file: &File) -> io::Result<i32> {
    unix::clear_cloexec(file)
}

/// Takes ownership of a handle a parent process passed on.
#[cfg(unix)]
pub fn adopt_handle(fd: i32) -> io::Result<File> {
    unix::adopt(fd)
}

/// Linux: the helper mode `pkexec` runs. Opens `path` read-only and sends the handle back over
/// standard output, which must be a Unix socket.
#[cfg(unix)]
pub fn run_open_helper(path: &str) -> io::Result<()> {
    unix::run_open_helper(path)
}

/// True while a process with this id is running.
pub fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        unix::process_alive(pid)
    }
    #[cfg(windows)]
    {
        windows::process_alive(pid)
    }
}

/// True when the process runs with administrator rights (Windows) or as root (Unix).
pub fn is_elevated() -> bool {
    #[cfg(unix)]
    {
        unix::is_root()
    }
    #[cfg(windows)]
    {
        windows::is_elevated()
    }
}

/// Free space in bytes on the volume holding `path`.
pub fn free_space(path: &std::path::Path) -> io::Result<u64> {
    #[cfg(unix)]
    {
        unix::free_space(path)
    }
    #[cfg(windows)]
    {
        windows::free_space(path)
    }
}
