//! What journal_unix.rs does, on Windows: the journal is in the user's own
//! folder, and no run is another user's (there is no sudo), so nothing here
//! looks at owners. Paths are UTF-8 with '/' between folders. A failed call
//! leaves its reason where `errno` finds it.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    SetLastError, ERROR_ACCESS_DENIED, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::plat::{plat_errno, plat_slashes};

/// The journal's folder.
#[derive(Debug)]
pub struct Dir(PathBuf);

/// The variable with the user's home folder.
pub const HOME: &str = "USERPROFILE";

/// `errno`, as the last failed call left it.
pub fn errno() -> i32 {
    plat_errno(&std::io::Error::last_os_error()).unwrap_or(0)
}

/// `r`, with its error left for `errno`.
fn keep<T>(r: std::io::Result<T>) -> Option<T> {
    r.map_err(|e| {
        let code = e.raw_os_error().unwrap_or(ERROR_INVALID_FUNCTION as i32);
        // SAFETY: it only sets this thread's last error.
        unsafe { SetLastError(code as u32) }
    })
    .ok()
}

fn rc(r: std::io::Result<()>) -> i32 {
    keep(r).map_or(-1, |()| 0)
}

/// A path of the bytes journal.rs keeps, up to a NUL.
fn path_of(b: &[u8]) -> PathBuf {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    PathBuf::from(String::from_utf8_lossy(&b[..n]).into_owned())
}

/// getenv, as bytes; None also when empty.
pub fn env_set(name: &str) -> Option<Vec<u8>> {
    std::env::var_os(name)
        .map(|s| plat_slashes(&s.to_string_lossy()).into_owned().into_bytes())
        .filter(|e| !e.is_empty())
}

pub fn exists(path: &[u8]) -> bool {
    path_of(path).exists()
}

pub fn geteuid() -> u32 {
    1 // never root under sudo
}

pub fn getpw(_uid: u32) -> Option<(u32, Option<Vec<u8>>)> {
    None
}

pub fn lchown(_path: &[u8], _u: u32, _g: u32) {}

pub fn fchown(_f: &File, _u: u32, _g: u32) {}

pub fn owner_only(_d: &Dir, _u: u32) -> bool {
    false
}

/// The folder `path`.
pub fn open_dir(path: &[u8], _follow: bool) -> Option<Dir> {
    let p = path_of(path);
    keep(std::fs::read_dir(&p)).map(|_| Dir(p))
}

fn at(d: &Dir, name: &[u8]) -> PathBuf {
    d.0.join(path_of(name))
}

/// The new file `name`, to read and write.
pub fn create_new(d: &Dir, name: &[u8]) -> Option<File> {
    let mut o = OpenOptions::new();
    keep(o.read(true).write(true).create_new(true).open(at(d, name)))
}

/// The file `name`, to read or to write; a link is opened itself.
pub fn open_file(d: &Dir, name: &[u8], write: bool) -> Option<File> {
    let mut o = OpenOptions::new();
    o.read(!write)
        .write(write)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    keep(o.open(at(d, name)))
}

pub fn unlinkat(d: &Dir, name: &[u8]) -> i32 {
    rc(std::fs::remove_file(at(d, name)))
}

pub fn renameat(d: &Dir, from: &[u8], to: &[u8]) -> i32 {
    rc(std::fs::rename(at(d, from), at(d, to)))
}

pub fn mkdir(path: &[u8], _mode: u32) -> i32 {
    rc(std::fs::create_dir(path_of(path)))
}

pub fn stat_is_dir(path: &[u8]) -> bool {
    keep(std::fs::metadata(path_of(path))).is_some_and(|m| m.is_dir())
}

pub fn fstatat_exists(d: &Dir, name: &[u8]) -> bool {
    std::fs::symlink_metadata(at(d, name)).is_ok()
}

/// Make a new name in the journal directory survive a crash. A file system
/// that cannot is accepted: the file itself was synced.
pub fn sync_dir(d: &Dir) -> i32 {
    let mut o = OpenOptions::new();
    o.write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
    match o.open::<&Path>(&d.0).and_then(|f| f.sync_all()) {
        Err(e)
            if ![
                ERROR_ACCESS_DENIED,
                ERROR_INVALID_FUNCTION,
                ERROR_NOT_SUPPORTED,
            ]
            .contains(&(e.raw_os_error().unwrap_or(0) as u32)) =>
        {
            rc(Err(e))
        }
        _ => 0,
    }
}
