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

pub(crate) fn open_device(path: &str, prompt: &str) -> io::Result<Device> {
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
    // Ask for the right ourselves, so the password prompt names Oopsie and shows `prompt`,
    // then hand the granted right to authopen (`-extauth`), which opens the disk read-only.
    let auth = auth::Authorization::read_only(&raw, prompt)?;
    let (ours, theirs) = UnixStream::pair()?;
    let mut child = Command::new(AUTHOPEN)
        .arg("-stdoutpipe")
        .arg("-extauth")
        .arg("-o")
        .arg(libc::O_RDONLY.to_string())
        .arg(&raw)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        stdin.write_all(&auth.external_form()?)?;
    }
    let got = crate::unix::recv_fd(&ours);
    let status = child.wait()?;
    drop(auth);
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

/// Authorization Services, the part of Security.framework that shows the password prompt.
mod auth {
    use std::ffi::{CString, c_char, c_void};
    use std::io;

    type AuthorizationRef = *mut c_void;
    type OsStatus = i32;

    #[repr(C)]
    struct AuthorizationItem {
        name: *const c_char,
        value_length: usize,
        value: *mut c_void,
        flags: u32,
    }

    #[repr(C)]
    struct AuthorizationItemSet {
        count: u32,
        items: *mut AuthorizationItem,
    }

    const FLAG_INTERACTION_ALLOWED: u32 = 1 << 0;
    const FLAG_EXTEND_RIGHTS: u32 = 1 << 1;
    const FLAG_PREAUTHORIZE: u32 = 1 << 4;
    const ERR_CANCELED: OsStatus = -60006;
    const ERR_DENIED: OsStatus = -60005;
    const EXTERNAL_FORM_LEN: usize = 32;

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn AuthorizationCreate(
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: u32,
            authorization: *mut AuthorizationRef,
        ) -> OsStatus;
        fn AuthorizationCopyRights(
            authorization: AuthorizationRef,
            rights: *const AuthorizationItemSet,
            environment: *const AuthorizationItemSet,
            flags: u32,
            authorized_rights: *mut *mut AuthorizationItemSet,
        ) -> OsStatus;
        fn AuthorizationMakeExternalForm(
            authorization: AuthorizationRef,
            external_form: *mut [u8; EXTERNAL_FORM_LEN],
        ) -> OsStatus;
        fn AuthorizationFree(authorization: AuthorizationRef, flags: u32) -> OsStatus;
    }

    /// A granted right to open one disk read-only. Freed on drop.
    pub(super) struct Authorization(AuthorizationRef);

    fn status_error(status: OsStatus) -> io::Error {
        match status {
            ERR_CANCELED | ERR_DENIED => {
                io::Error::new(io::ErrorKind::PermissionDenied, "permission was not given")
            }
            other => io::Error::other(format!("authorization failed ({other})")),
        }
    }

    impl Authorization {
        /// Shows the system password prompt, naming this app and showing `prompt`, for the
        /// right authopen checks before opening `raw` read-only.
        pub(super) fn read_only(raw: &str, prompt: &str) -> io::Result<Self> {
            let right = CString::new(format!("sys.openfile.readonly.{raw}"))
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let prompt_key = c"prompt";
            let prompt_text = CString::new(prompt).unwrap_or_default();
            let mut right_item = AuthorizationItem {
                name: right.as_ptr(),
                value_length: 0,
                value: std::ptr::null_mut(),
                flags: 0,
            };
            let rights = AuthorizationItemSet {
                count: 1,
                items: &mut right_item,
            };
            let mut prompt_item = AuthorizationItem {
                name: prompt_key.as_ptr(),
                value_length: prompt_text.as_bytes().len(),
                value: prompt_text.as_ptr().cast_mut().cast(),
                flags: 0,
            };
            let environment = AuthorizationItemSet {
                count: u32::from(!prompt.is_empty()),
                items: &mut prompt_item,
            };
            let mut auth: AuthorizationRef = std::ptr::null_mut();
            // SAFETY: no rights or environment are passed, and `auth` is a valid out-pointer.
            let status =
                unsafe { AuthorizationCreate(std::ptr::null(), std::ptr::null(), 0, &mut auth) };
            if status != 0 || auth.is_null() {
                return Err(status_error(status));
            }
            let this = Self(auth);
            let flags = FLAG_INTERACTION_ALLOWED | FLAG_EXTEND_RIGHTS | FLAG_PREAUTHORIZE;
            // SAFETY: `auth` is live; the item sets and the strings they point to outlive the
            // call; a null out-pointer asks for no copy of the granted rights.
            let status = unsafe {
                AuthorizationCopyRights(this.0, &rights, &environment, flags, std::ptr::null_mut())
            };
            if status != 0 {
                return Err(status_error(status));
            }
            Ok(this)
        }

        /// The 32-byte form authopen reads from its standard input with `-extauth`.
        pub(super) fn external_form(&self) -> io::Result<[u8; EXTERNAL_FORM_LEN]> {
            let mut out = [0u8; EXTERNAL_FORM_LEN];
            // SAFETY: `self.0` is live and `out` is exactly the 32 bytes the call writes.
            let status = unsafe { AuthorizationMakeExternalForm(self.0, &mut out) };
            if status != 0 {
                return Err(status_error(status));
            }
            Ok(out)
        }
    }

    impl Drop for Authorization {
        fn drop(&mut self) {
            // SAFETY: `self.0` came from AuthorizationCreate and is freed once, here.
            unsafe {
                AuthorizationFree(self.0, 0);
            }
        }
    }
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
