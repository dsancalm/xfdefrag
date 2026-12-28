//! What Linux and macOS do alike: descriptors, positioned reads and writes, and
//! the clock.

use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::Path;

use super::{LocalTime, Node};
use crate::disk::{Disk, DISK_RW};
use crate::errmsg;
use crate::out::{self, errcode};
use crate::util::strerror;

/// The errno of a failed call, None if it has none.
pub fn plat_errno(e: &std::io::Error) -> Option<i32> {
    e.raw_os_error()
}

fn errno_of(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

/// `strerror(e)`
pub fn plat_strerror(e: i32) -> String {
    // std formats it as "<strerror text> (os error N)" with the C library's text
    let s = std::io::Error::from_raw_os_error(e).to_string();
    let tail = format!(" (os error {e})");
    match s.strip_suffix(&tail) {
        Some(t) => t.to_string(),
        None => s,
    }
}

/// `PATH_MAX` (<limits.h>): the size of C's path buffers.
pub const PATH_MAX: usize = libc::PATH_MAX as usize;

/// Where the ":/" of DEVICE:/PATH is.
pub fn plat_dev_colon(s: &str) -> Option<usize> {
    s.find(":/")
}

/// Whether `path` names a device by its form alone.
pub fn plat_dev_path(path: &str) -> bool {
    path.starts_with("/dev/")
}

/// Whether `path` can be a path of this computer.
pub fn plat_host_path(_path: &str) -> bool {
    true
}

/// `path` with '/' between its folders.
pub fn plat_slashes(path: &str) -> std::borrow::Cow<'_, str> {
    path.into()
}

/// What is at `path`.
pub fn plat_node(path: &str) -> std::io::Result<Node> {
    let ft = std::fs::metadata(path)?.file_type();
    Ok(if ft.is_block_device() || ft.is_char_device() {
        Node::Device
    } else if ft.is_file() {
        Node::File
    } else {
        Node::Other
    })
}

/// Whether the two paths are nodes of one device.
pub fn plat_same_node(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (std::fs::metadata(a), std::fs::metadata(b)) else {
        return false;
    };
    let (ta, tb) = (a.file_type(), b.file_type());
    ((ta.is_block_device() && tb.is_block_device()) || (ta.is_char_device() && tb.is_char_device()))
        && a.rdev() == b.rdev()
}

/// `realpath(p, buf)` into a buffer of PATH_MAX bytes: the path, or errno.
pub fn plat_realpath(p: &[u8]) -> Result<Vec<u8>, i32> {
    match std::fs::canonicalize(Path::new(OsStr::from_bytes(p))) {
        Ok(r) if r.as_os_str().len() < PATH_MAX => Ok(r.into_os_string().into_vec()),
        Ok(_) => Err(libc::ENAMETOOLONG),
        Err(e) => Err(errno_of(&e)),
    }
}

/// The file name in a path of this computer.
pub fn plat_file_name(path: &str) -> &str {
    path.rfind('/').map_or(path, |i| &path[i + 1..])
}

/// pread until `buf` is full (EINTR retried). std's end-of-file error carries
/// no errno.
pub fn plat_read_at(f: &File, buf: &mut [u8], off: u64) -> std::io::Result<()> {
    f.read_exact_at(buf, off)
}

/// pwrite all of `buf` (EINTR retried).
pub fn plat_write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    f.write_all_at(buf, off)
}

/// Whether what is mounted at `at` is mounted read-only, as macOS always mounts
/// NTFS.
pub fn plat_mounted_read_only(at: &str) -> bool {
    let Ok(at) = CString::new(at) else {
        return false;
    };
    // SAFETY: an all-zero statvfs is a valid value for statvfs to overwrite.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `at` is NUL-terminated and `s` a statvfs to fill.
    let known = unsafe { libc::statvfs(at.as_ptr(), &mut s) } == 0;
    known && s.f_flag & libc::ST_RDONLY != 0
}

/// Called before `d.fd` closes.
pub fn plat_close(_d: &Disk) {}

/// Opens a file to copy, without blocking on a FIFO.
pub fn plat_open_source(path: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// `localtime_r(&t, &tm)`; on failure the fields stay zero (C left them
/// undefined).
// tm_gmtoff is a C long (i64 on the 64-bit targets we build for)
#[allow(clippy::useless_conversion)]
pub fn plat_local_time(t: i64) -> LocalTime {
    let tt = t as libc::time_t;
    // SAFETY: an all-zero struct tm is valid (integers and a null tm_zone).
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live locals; localtime_r is thread-safe.
    unsafe { libc::localtime_r(&tt, &mut tm) };
    LocalTime {
        year: tm.tm_year,
        mon: tm.tm_mon,
        mday: tm.tm_mday,
        hour: tm.tm_hour,
        min: tm.tm_min,
        sec: tm.tm_sec,
        gmtoff: i64::from(tm.tm_gmtoff),
    }
}

/// Four random bytes from the system, 0 if it gives none.
pub fn plat_random() -> u32 {
    let mut b = [0u8; 4];
    match File::open("/dev/urandom").and_then(|mut f| std::io::Read::read(&mut f, &mut b)) {
        Ok(4) => u32::from_ne_bytes(b),
        _ => 0,
    }
}

/// The end of a simulated power loss: what was written goes to the drive and
/// the process ends (ADR-014: _exit, as the C, with no atexit handlers and no
/// flushing).
pub fn plat_crash(f: Option<&File>) -> ! {
    if let Some(f) = f {
        // SAFETY: fsync(2) itself (std's sync_all is F_FULLFSYNC on
        // macOS) on a descriptor this File owns.
        unsafe { libc::fsync(f.as_raw_fd()) };
    }
    // SAFETY: _exit ends the process at once; nothing runs after it.
    unsafe { libc::_exit(99) }
}

/// Two runs at once on one image would undo each other's moves, so a run that
/// writes keeps the others out (EBUSY). A device is opened exclusively instead
/// (plat_open, or the app). On a file system without locks, the image is not
/// locked.
pub fn plat_lock_image(d: &Disk, f: File, mode: i32) -> std::io::Result<File> {
    let how = if mode == DISK_RW {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: flock on a descriptor we own. The lock is released when f is
    // closed.
    if !d.is_dev && unsafe { libc::flock(f.as_raw_fd(), how | libc::LOCK_NB) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err(std::io::Error::from_raw_os_error(libc::EBUSY));
        }
    }
    Ok(f)
}

/// `--fd N`: use the descriptor the caller opened (the app gets it from
/// udisks or authopen) instead of opening DEVICE, after checking that it is
/// DEVICE and open as needed. A copy is used (close-on-exec, like ours).
pub fn plat_adopt(d: &Disk, mode: i32) -> Option<File> {
    let gfd = out::fd();
    // SAFETY: an all-zero `struct stat` is a valid value to be filled in.
    let mut fs: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat only writes to `fs`; an fd that is not open gives EBADF.
    if unsafe { libc::fstat(gfd, &mut fs) } < 0 {
        let e = std::io::Error::last_os_error();
        errcode("fd_mismatch");
        errmsg!("--fd {}: {}\n", gfd, strerror(errno_of(&e)));
        return None;
    }
    let fmt = fs.st_mode & libc::S_IFMT;
    let same = std::fs::metadata(&d.path).is_ok_and(|st| {
        if d.is_dev {
            (fmt == libc::S_IFBLK || fmt == libc::S_IFCHR) && fs.st_rdev as u64 == st.rdev()
        } else {
            fmt == libc::S_IFREG && fs.st_dev as u64 == st.dev() && fs.st_ino as u64 == st.ino()
        }
    });
    if !same {
        errcode("fd_mismatch");
        errmsg!("--fd {} is not {}\n", gfd, d.path);
        return None;
    }
    // SAFETY: F_GETFL reads the descriptor's flags; gfd was checked by fstat.
    let acc = unsafe { libc::fcntl(gfd, libc::F_GETFL) } & libc::O_ACCMODE;
    let bad = if mode == DISK_RW {
        acc != libc::O_RDWR
    } else {
        acc == libc::O_WRONLY
    };
    if bad {
        errcode("fd_mismatch");
        errmsg!(
            "--fd {} is not open for {}\n",
            gfd,
            if mode == DISK_RW {
                "reading and writing"
            } else {
                "reading"
            }
        );
        return None;
    }
    // SAFETY: sets FD_CLOEXEC on the caller's descriptor (not for helpers we
    // might start), as the C does; it changes nothing else.
    unsafe { libc::fcntl(gfd, libc::F_SETFD, libc::FD_CLOEXEC) };
    // SAFETY: duplicates gfd to a new descriptor >= 3 that only we own.
    let fd = unsafe { libc::fcntl(gfd, libc::F_DUPFD_CLOEXEC, 3) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        errcode("io");
        errmsg!("--fd {}: {}\n", gfd, strerror(errno_of(&e)));
        return None;
    }
    // SAFETY: fd is a fresh descriptor from F_DUPFD_CLOEXEC, owned by nothing else.
    Some(unsafe { File::from_raw_fd(fd) })
}
