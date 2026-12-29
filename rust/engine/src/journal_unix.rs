//! The system calls of journal.c on Linux and macOS (errno is read where C
//! reads it).

use std::ffi::{CStr, CString, OsStr};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::plat::plat_fsync_file;

/// The journal's folder, open: its files are reached through it.
pub type Dir = File;

/// The variable with the user's home folder.
pub const HOME: &str = "HOME";

/// getenv, as bytes; None also when empty.
pub fn env_set(name: &str) -> Option<Vec<u8>> {
    std::env::var_os(name)
        .map(|s| s.into_vec())
        .filter(|e| !e.is_empty())
}

/// A path of bytes (not always UTF-8).
fn bytes_path(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}

pub fn exists(path: &[u8]) -> bool {
    bytes_path(path).exists()
}

/// Not fatal.
pub fn lchown(path: &[u8], u: u32, g: u32) {
    let _ = std::os::unix::fs::lchown(bytes_path(path), Some(u), Some(g));
}

/// Not fatal.
pub fn fchown(f: &File, u: u32, g: u32) {
    let _ = std::os::unix::fs::fchown(f, Some(u), Some(g));
}

/// A directory that only its owner, root or the user `u`, can write to.
pub fn owner_only(d: &Dir, u: u32) -> bool {
    d.metadata()
        .is_ok_and(|m| m.is_dir() && (m.uid() == 0 || m.uid() == u) && m.mode() & 0o022 == 0)
}

/// A C string of `b` (up to a NUL, as C's "%s" would stop there).
fn cstr(b: &[u8]) -> CString {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    // cut at the first NUL: CString::new cannot fail
    CString::new(&b[..n]).unwrap_or_default()
}

/// `errno`, as the last failed call left it.
pub fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn geteuid() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

/// getpwuid: the user's group and home folder (None: no pw_dir).
pub fn getpw(uid: u32) -> Option<(u32, Option<Vec<u8>>)> {
    let mut len = 16384usize;
    loop {
        let mut buf = vec![0 as libc::c_char; len];
        // SAFETY: an all-zero passwd is a valid value (null pointers,
        // zero ids); getpwuid_r fills it.
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to a live local of the size given.
        let r = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
        if r == libc::ERANGE && len < (1 << 24) {
            len *= 4;
            continue;
        }
        if r != 0 || res.is_null() {
            return None;
        }
        let dir = if pw.pw_dir.is_null() {
            None
        } else {
            // SAFETY: pw_dir points into buf, NUL-terminated by getpwuid_r.
            Some(unsafe { CStr::from_ptr(pw.pw_dir) }.to_bytes().to_vec())
        };
        return Some((pw.pw_gid, dir));
    }
}

/// The folder `path`; with `follow`, also through a symbolic link.
pub fn open_dir(path: &[u8], follow: bool) -> Option<Dir> {
    let p = cstr(path);
    let flags = libc::O_RDONLY
        | libc::O_DIRECTORY
        | libc::O_CLOEXEC
        | if follow { 0 } else { libc::O_NOFOLLOW };
    // SAFETY: p is a NUL-terminated path.
    let fd = unsafe { libc::open(p.as_ptr(), flags) };
    // SAFETY: a new descriptor that nothing else owns.
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}

fn openat(d: &Dir, name: &[u8], flags: i32, mode: u32) -> Option<File> {
    let p = cstr(name);
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: p is a NUL-terminated name; d is open.
    let fd = unsafe { libc::openat(d.as_raw_fd(), p.as_ptr(), flags, mode as libc::c_uint) };
    // SAFETY: a new descriptor that nothing else owns.
    (fd >= 0).then(|| unsafe { File::from_raw_fd(fd) })
}

/// The new file `name`, to read and write.
pub fn create_new(d: &Dir, name: &[u8]) -> Option<File> {
    openat(d, name, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600)
}

/// The file `name`, to read or to write. O_NONBLOCK: a FIFO put there must
/// not block (the callers reject it).
pub fn open_file(d: &Dir, name: &[u8], write: bool) -> Option<File> {
    let how = if write {
        libc::O_WRONLY
    } else {
        libc::O_RDONLY
    };
    openat(d, name, how | libc::O_NONBLOCK, 0)
}

pub fn unlinkat(d: &Dir, name: &[u8]) -> i32 {
    let p = cstr(name);
    // SAFETY: p is a NUL-terminated name; d is open.
    unsafe { libc::unlinkat(d.as_raw_fd(), p.as_ptr(), 0) }
}

pub fn renameat(d: &Dir, from: &[u8], to: &[u8]) -> i32 {
    let (a, b) = (cstr(from), cstr(to));
    // SAFETY: NUL-terminated names; d is open.
    unsafe { libc::renameat(d.as_raw_fd(), a.as_ptr(), d.as_raw_fd(), b.as_ptr()) }
}

pub fn mkdir(path: &[u8], mode: u32) -> i32 {
    let p = cstr(path);
    // SAFETY: p is a NUL-terminated path.
    unsafe { libc::mkdir(p.as_ptr(), mode as libc::mode_t) }
}

/// stat(path) == 0 && S_ISDIR
pub fn stat_is_dir(path: &[u8]) -> bool {
    let p = cstr(path);
    // SAFETY: an all-zero stat is a valid value; stat fills it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: p is a NUL-terminated path, st a live local.
    let r = unsafe { libc::stat(p.as_ptr(), &mut st) };
    r == 0 && st.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// fstatat(d, name, AT_SYMLINK_NOFOLLOW) == 0
pub fn fstatat_exists(d: &Dir, name: &[u8]) -> bool {
    let p = cstr(name);
    // SAFETY: an all-zero stat is a valid value; fstatat fills it.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: p is NUL-terminated, st a live local, d open.
    let r = unsafe {
        libc::fstatat(
            d.as_raw_fd(),
            p.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    r == 0
}

/// Make a new name in the journal directory survive a crash. A directory
/// whose filesystem does not support syncing it (EINVAL, ENOTSUP) is
/// accepted: the file itself was synced.
pub fn sync_dir(d: &Dir) -> i32 {
    match plat_fsync_file(d) {
        Err(e)
            if e.raw_os_error() != Some(libc::EINVAL)
                && e.raw_os_error() != Some(libc::ENOTSUP) =>
        {
            -1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// Under sudo the journal folder is in the user's home: one that someone
    /// else can write to could hold a journal planted for root to apply.
    #[test]
    fn under_sudo_only_a_folder_its_owner_alone_can_write_is_used() {
        let d = std::env::temp_dir().join(format!("xfd-owner-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let set = |mode| std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode));
        let dir = || File::open(&d).unwrap();
        let me = dir().metadata().unwrap().uid();
        set(0o755).unwrap();
        assert!(owner_only(&dir(), me));
        for mode in [0o775, 0o757, 0o777] {
            set(mode).unwrap();
            assert!(!owner_only(&dir(), me), "{mode:o}");
        }
        set(0o700).unwrap();
        // another user's folder: only root's is trusted
        assert_eq!(owner_only(&dir(), me.wrapping_add(1)), me == 0);
        let f = d.join("f");
        std::fs::write(&f, b"").unwrap();
        assert!(!owner_only(&File::open(&f).unwrap(), me), "a file");
        let _ = std::fs::remove_dir_all(&d);
    }
}
