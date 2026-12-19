//! journal.c: the recovery journal, on this computer and as a copy in a
//! hidden file on the volume (U3). Formats unchanged (ADR-009).
//!
//! Ownership (U0): the open journal lives in `Vol::j`; it keeps no pointer
//! to the volume or the disk. Functions that need them take `&mut Vol` and
//! use `v.j` and `v.d` through field borrows.
//!
//! Every change xfdefrag makes to a volume is a "move": file data is copied
//! to free clusters, then a single commit (a directory entry or FAT entry
//! write) switches the file over, then the old clusters are freed. Before a
//! move touches the disk, a record is appended to a journal file on the
//! host: the commit sectors' contents before and after the commit, the
//! clusters being allocated and the clusters being released.
//!
//! After an interruption recovery
//!   1. rolls back the last commit if it was only partly written,
//!   2. frees any journaled cluster that no file owns any more,
//!   3. re-syncs FAT mirrors and marks the volume clean.
//!
//! Paths are kept as bytes (C strings): the directory may come from the
//! environment and need not be UTF-8. Messages show them as json.c would.

use std::os::fd::{AsRawFd, OwnedFd, RawFd};

use crate::copy::{journal_file_invalidate, journal_file_remove, journal_file_setup};
use crate::defrag::{MV_ERR, MV_FATAL, MV_OK, MV_UNRECOVERABLE};
use crate::disk::{disk_read, disk_sync, disk_write, Disk};
use crate::exfat::exfat_set_checksum;
use crate::out::{self, errcode};
use crate::plat;
use crate::util::{crc32_update, rd16, rd32, rd64, strerror, wr16, wr32, wr64, AlignedBuf};
use crate::vol::{
    boot_parse, cl_busy, cl_valid, fat1_dirty, fat_bad, fat_get, fat_read_copy, is_journal_attr,
    needs_recover, vol_close, vol_dirty_mark_written, vol_flush, vol_mark_clean, vol_open,
    vol_release, vol_set_dirty, Boot, Commit, Extent, Vol, ATTR_LFN, BOOT_STATE_DIRTY, DIRTY_KEPT,
    EXFAT_VOLFLAG_DIRTY, EX_FILE, EX_NAME, EX_STREAM, FAT16_CLEAN_BIT, FAT32_CLEAN_BIT, FS_EXFAT,
    FS_FAT12, FS_FAT16, FS_FAT32, FS_UNKNOWN, MAX_SPANS, OWNER_NONE, REPAIR_HINT,
};
use crate::{errmsg, msg, warnmsg};

/// `journal_t`
#[derive(Debug, Default)]
pub struct Journal {
    /// The journal file on this computer (C: fd, -1 = None).
    pub fd: Option<OwnedFd>,
    /// Its folder: the file is created and deleted through it (C: dfd).
    pub dfd: Option<OwnedFd>,
    pub path: String,
    pub seq: u32,
    pub since_reset: u32,
    /// bumped at each checkpoint; records carry it
    pub gen: u32,
    /// filesystem offset of the copy on the volume's data, 0 = none
    pub doff: u64,
    pub dcap: u32,
    pub dused: u32,
    /// a record did not fit: the copy is incomplete
    pub doverflow: bool,
    /// the header here says the run keeps that copy
    pub had_disk: bool,
}

/// In the root folder, hidden + system.
pub const JOURNAL_FILE_NAME: &str = "XFDEFRAG.JNL";
/// Its FAT short name, as stored (11 bytes).
pub const JOURNAL_FILE_SFN: &[u8; 11] = b"XFDEFRAGJNL";
/// Its size cap; recovery looks no further.
pub const JOURNAL_FILE_MAX: u64 = 16 << 20;
/// Its smallest usable size.
pub const JOURNAL_FILE_MIN: u32 = 4096;

/// Results of journal_recover: nothing to do.
pub const JR_NONE: i32 = 0;
/// Recovered.
pub const JR_DONE: i32 = 1;
/// Error ('recover' may succeed later).
pub const JR_ERR: i32 = -1;
/// Not confirmed because stdin is not a terminal (a usage error: exit 2).
pub const JR_UNCONFIRMED: i32 = -2;
/// 'recover' cannot do it: the volume needs fsck (said already).
pub const JR_NEEDS_FSCK: i32 = -3;

/// Journal header flags: on-volume copy: a record did not fit.
pub const JH_FLAG_INCOMPLETE: u32 = 0x01;
/// The volume was dirty before the run (--force).
pub const JH_FLAG_KEEP_DIRTY: u32 = 0x02;
/// Journal on this computer: the run keeps the copy on the volume.
pub const JH_FLAG_HAD_DISK: u32 = 0x04;

/// `jfacts_t`: what recovery finds: the journal on this computer (host) and
/// the copy on the drive, each when valid and for this volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JFacts {
    pub host: bool,
    pub drive: bool,
    pub hflags: u32,
    pub dflags: u32,
    pub hgen: u32,
    pub dgen: u32,
    /// reading the drive's copy failed
    pub drive_unreadable: bool,
    /// the volume is marked dirty, or cannot tell
    pub dirty: bool,
}

/// journal_decide's answers (see `journal_decide`).
pub const JD_NONE: i32 = 0;
pub const JD_DISCARD: i32 = 1;
pub const JD_UNREADABLE: i32 = 2;
pub const JD_STALE: i32 = 3;
pub const JD_INCOMPLETE: i32 = 4;
pub const JD_INCOMPLETE_CLEAN: i32 = 5;
pub const JD_APPLY_HOST: i32 = 6;
pub const JD_APPLY_DRIVE: i32 = 7;

/// `jstatus_t`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JStatus {
    /// journal_decide's answer (JD_*)
    pub act: i32,
    /// the volume is marked dirty, or cannot tell
    pub dirty: bool,
}

const J_MAGIC: &[u8; 8] = b"TDFRAGJ1";
const J_HDR_SIZE: usize = 64;
/// "JREC"
const J_REC_MAGIC: u32 = 0x4345_524A;

/// `ident_t`: what a journal's header says of its volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Ident {
    fs: u32,
    serial: u32,
    ncl: u32,
    cs: u32,
    heap_off: u64,
}

fn ident_of(v: &Vol) -> Ident {
    Ident {
        fs: v.fs as u32,
        serial: v.serial,
        ncl: v.ncl,
        cs: v.cs,
        heap_off: v.heap_off,
    }
}

// ------------------------------------------------------------------
// System calls, as journal.c makes them (errno is read where C reads it)
// ------------------------------------------------------------------

mod sys {
    use std::ffi::{CStr, CString};
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};

    /// A C string of `b` (up to a NUL, as C's "%s" would stop there).
    pub fn cstr(b: &[u8]) -> CString {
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
            let r =
                unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut res) };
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

    pub fn open(path: &[u8], flags: i32) -> Option<OwnedFd> {
        let p = cstr(path);
        // SAFETY: p is a NUL-terminated path.
        let fd = unsafe { libc::open(p.as_ptr(), flags) };
        // SAFETY: a new descriptor that nothing else owns.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn openat(dfd: RawFd, name: &[u8], flags: i32, mode: u32) -> Option<OwnedFd> {
        let p = cstr(name);
        // SAFETY: p is a NUL-terminated name; dfd is a descriptor number.
        let fd = unsafe { libc::openat(dfd, p.as_ptr(), flags, mode as libc::c_uint) };
        // SAFETY: a new descriptor that nothing else owns.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn unlinkat(dfd: RawFd, name: &[u8]) -> i32 {
        let p = cstr(name);
        // SAFETY: p is a NUL-terminated name; dfd is a descriptor number.
        unsafe { libc::unlinkat(dfd, p.as_ptr(), 0) }
    }

    pub fn renameat(dfd: RawFd, from: &[u8], to: &[u8]) -> i32 {
        let (a, b) = (cstr(from), cstr(to));
        // SAFETY: NUL-terminated names; dfd is a descriptor number.
        unsafe { libc::renameat(dfd, a.as_ptr(), dfd, b.as_ptr()) }
    }

    pub fn mkdir(path: &[u8], mode: u32) -> i32 {
        let p = cstr(path);
        // SAFETY: p is a NUL-terminated path.
        unsafe { libc::mkdir(p.as_ptr(), mode as libc::mode_t) }
    }

    fn is_dir(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    pub fn is_reg(st: &libc::stat) -> bool {
        st.st_mode & libc::S_IFMT == libc::S_IFREG
    }

    /// stat(path) == 0 && S_ISDIR
    pub fn stat_is_dir(path: &[u8]) -> bool {
        let p = cstr(path);
        // SAFETY: an all-zero stat is a valid value; stat fills it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: p is a NUL-terminated path, st a live local.
        let r = unsafe { libc::stat(p.as_ptr(), &mut st) };
        r == 0 && is_dir(&st)
    }

    pub fn fstat(fd: RawFd) -> Option<libc::stat> {
        // SAFETY: an all-zero stat is a valid value; fstat fills it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: st is a live local; fd is a descriptor number.
        (unsafe { libc::fstat(fd, &mut st) } == 0).then_some(st)
    }

    pub fn fstat_is_dir(st: &libc::stat) -> bool {
        is_dir(st)
    }

    /// fstatat(dfd, name, AT_SYMLINK_NOFOLLOW) == 0
    pub fn fstatat_exists(dfd: RawFd, name: &[u8]) -> bool {
        let p = cstr(name);
        // SAFETY: an all-zero stat is a valid value; fstatat fills it.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: p is NUL-terminated, st a live local, dfd a descriptor.
        let r = unsafe { libc::fstatat(dfd, p.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
        r == 0
    }

    /// access(path, F_OK) == 0
    pub fn exists(path: &[u8]) -> bool {
        let p = cstr(path);
        // SAFETY: p is a NUL-terminated path.
        let r = unsafe { libc::access(p.as_ptr(), libc::F_OK) };
        r == 0
    }

    pub fn lchown(path: &[u8], u: u32, g: u32) -> i32 {
        let p = cstr(path);
        // SAFETY: p is a NUL-terminated path.
        unsafe { libc::lchown(p.as_ptr(), u, g) }
    }

    pub fn fchown(fd: RawFd, u: u32, g: u32) -> i32 {
        // SAFETY: fd is a descriptor number.
        unsafe { libc::fchown(fd, u, g) }
    }

    pub fn pwrite(fd: RawFd, buf: &[u8], off: i64) -> isize {
        // SAFETY: buf is a live slice of buf.len() bytes.
        unsafe { libc::pwrite(fd, buf.as_ptr().cast(), buf.len(), off as libc::off_t) }
    }

    pub fn read(fd: RawFd, buf: &mut [u8]) -> isize {
        // SAFETY: buf is a live, writable slice of buf.len() bytes.
        unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }
    }

    pub fn lseek_end(fd: RawFd) -> i64 {
        // SAFETY: fd is a descriptor number.
        unsafe { libc::lseek(fd, 0, libc::SEEK_END) as i64 }
    }

    pub fn ftruncate(fd: RawFd, len: i64) -> i32 {
        // SAFETY: fd is a descriptor number.
        unsafe { libc::ftruncate(fd, len as libc::off_t) }
    }
}

use sys::errno;

/// The descriptor number, -1 for none (C's closed value: calls on it fail
/// with EBADF, as in C).
fn raw(fd: &Option<OwnedFd>) -> RawFd {
    fd.as_ref().map_or(-1, |f| f.as_raw_fd())
}

/// getenv, as bytes.
fn env(name: &str) -> Option<Vec<u8>> {
    use std::os::unix::ffi::OsStringExt;
    std::env::var_os(name).map(|s| s.into_vec())
}

fn env_set(name: &str) -> Option<Vec<u8>> {
    env(name).filter(|e| !e.is_empty())
}

/// snprintf(out, n, "%s", s): at most n-1 bytes.
fn snprintf(mut s: Vec<u8>, n: usize) -> Vec<u8> {
    s.truncate(n - 1);
    s
}

/// A path for a message: as json.c shows bytes that are not UTF-8.
fn disp(b: &[u8]) -> String {
    out::json_text(b)
}

/// `dir` as a C string (it stops at a NUL).
fn dir_bytes(dir: Option<&str>) -> &[u8] {
    let b = dir.map_or(&[][..], str::as_bytes);
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    &b[..n]
}

/// strtoul(s, &end, 10): its value and whether `end` reached the end of s.
fn strtoul(s: &[u8]) -> (u64, bool) {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        neg = s[i] == b'-';
        i += 1;
    }
    let start = i;
    let mut v: u64 = 0;
    let mut over = false;
    while i < s.len() && s[i].is_ascii_digit() {
        match v
            .checked_mul(10)
            .and_then(|x| x.checked_add(u64::from(s[i] - b'0')))
        {
            Some(x) => v = x,
            None => over = true,
        }
        i += 1;
    }
    if i == start {
        // no conversion: end is s itself
        return (0, s.is_empty());
    }
    if over {
        v = u64::MAX;
    } else if neg {
        v = v.wrapping_neg();
    }
    (v, i == s.len())
}

/// When running under sudo (or pkexec), keep files owned by the invoking
/// user so that later runs without sudo can still use them. The state
/// directory is in that user's home, so never follow symbolic links here.
fn sudo_ids() -> Option<(u32, u32)> {
    if sys::geteuid() != 0 {
        return None;
    }
    if let (Some(u), Some(g)) = (env_set("SUDO_UID"), env_set("SUDO_GID")) {
        let (a, ea) = strtoul(&u);
        let (b, eb) = strtoul(&g);
        if !ea || !eb {
            return None;
        }
        return Some((a as u32, b as u32));
    }
    // pkexec gives only the user; the group is that user's own
    let u = env_set("PKEXEC_UID")?;
    let (a, full) = strtoul(&u);
    if !full {
        return None;
    }
    let (gid, _) = sys::getpw(a as u32)?;
    Some((a as u32, gid))
}

/// The journal lives in ~/.xfdefrag on Linux and macOS alike. Under sudo
/// (or pkexec) that is the home of the user who ran it, not root's.
fn default_dir() -> Vec<u8> {
    const N: usize = 900;
    if let Some(e) = env_set("XFDEFRAG_STATE_DIR") {
        return snprintf(e, N);
    }
    let nonempty =
        |d: Option<(u32, Option<Vec<u8>>)>| d.and_then(|(_, h)| h).filter(|h| !h.is_empty());
    let mut home = sudo_ids().and_then(|(u, _)| nonempty(sys::getpw(u)));
    if home.is_none() {
        home = env_set("HOME").or_else(|| nonempty(sys::getpw(sys::geteuid())));
    }
    match home {
        Some(mut h) => {
            h.extend_from_slice(b"/.xfdefrag");
            snprintf(h, N)
        }
        None => snprintf(plat::plat_old_state_dir().into_bytes(), N),
    }
}

fn fix_owner(path: &[u8]) {
    if let Some((u, g)) = sudo_ids() {
        // not fatal
        let _ = sys::lchown(path, u, g);
    }
}

fn fix_owner_fd(fd: RawFd) {
    if let Some((u, g)) = sudo_ids() {
        // not fatal
        let _ = sys::fchown(fd, u, g);
    }
}

fn mkdirs(dir: &[u8]) -> i32 {
    let mut tmp = snprintf(dir.to_vec(), 1024);
    // a trailing "/" would have the loop make the leaf 0755
    while tmp.len() > 1 && tmp[tmp.len() - 1] == b'/' {
        tmp.pop();
    }
    for p in 1..tmp.len() {
        if tmp[p] != b'/' {
            continue;
        }
        if sys::mkdir(&tmp[..p], 0o755) == 0 {
            fix_owner(&tmp[..p]);
        }
    }
    if sys::mkdir(&tmp, 0o700) == 0 {
        fix_owner(&tmp);
    }
    if sys::stat_is_dir(&tmp) {
        0
    } else {
        -1
    }
}

/// DIR/fs-SERIAL-NCL.journal in the folder `d`.
fn path_in(id: &Ident, d: &[u8]) -> Vec<u8> {
    const NAMES: [&str; 5] = ["unknown", "fat12", "fat16", "fat32", "exfat"];
    let mut out = d.to_vec();
    out.extend_from_slice(
        format!(
            "/{}-{:08X}-{}.journal",
            NAMES[if id.fs < 5 { id.fs as usize } else { 0 }],
            id.serial,
            id.ncl
        )
        .as_bytes(),
    );
    snprintf(out, 1024)
}

fn path_for(id: &Ident, dir: Option<&str>) -> Vec<u8> {
    let d = if dir_bytes(dir).is_empty() {
        default_dir()
    } else {
        snprintf(dir_bytes(dir).to_vec(), 900)
    };
    path_in(id, &d)
}

fn dir_chosen(dir: Option<&str>) -> bool {
    !dir_bytes(dir).is_empty() || env_set("XFDEFRAG_STATE_DIR").is_some()
}

/// open_journal_dir's refusal: unsafe under sudo (C: -2).
const UNSAFE: i32 = -2;

/// Open the journal directory d. Under sudo the default directory is in
/// the invoking user's home: it is used only if it is a real directory
/// that only its owner (that user or root) can write to. The test is made
/// on the open directory, and its files are then reached through it. Err:
/// -1 on error (errno), -2 if unsafe.
fn open_journal_dir(d: &[u8], dir: Option<&str>) -> Result<OwnedFd, i32> {
    let ids = if dir_chosen(dir) { None } else { sudo_ids() };
    let check = ids.is_some();
    let flags = libc::O_RDONLY
        | libc::O_DIRECTORY
        | libc::O_CLOEXEC
        | if check { libc::O_NOFOLLOW } else { 0 };
    let Some(fd) = sys::open(d, flags) else {
        let e = errno();
        return Err(if check && (e == libc::ELOOP || e == libc::ENOTDIR) {
            UNSAFE
        } else {
            -1
        });
    };
    if let Some((u, _)) = ids {
        let ok = sys::fstat(fd.as_raw_fd()).is_some_and(|st| {
            sys::fstat_is_dir(&st) && (st.st_uid == 0 || st.st_uid == u) && st.st_mode & 0o022 == 0
        });
        if !ok {
            return Err(UNSAFE);
        }
    }
    Ok(fd)
}

/// UNSAFE_DIR_MSG with its %s.
fn unsafe_dir_msg(d: &[u8]) -> String {
    format!(
        "{}:\n       it is a symbolic link, belongs to another user or others can write to\n       it. Fix it, or choose one with --journal-dir.\n",
        disp(d)
    )
}

/// The file name after the last '/'.
fn leaf(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&c| c == b'/') {
        Some(s) => &path[s + 1..],
        None => path,
    }
}

/// Where a pending journal for this volume is: in the journal directory,
/// else (when no directory was chosen) where earlier versions kept it.
/// Empty: no journal.
fn find_journal(id: &Ident, dir: Option<&str>) -> Vec<u8> {
    let out = path_for(id, dir);
    if dir_chosen(dir) {
        return out;
    }
    let d = default_dir();
    // it must pass open_journal_dir's test (only made under sudo)
    let mut safe = true;
    let found;
    if sudo_ids().is_some() {
        let r = open_journal_dir(&d, None);
        safe = r.is_ok();
        match r {
            Ok(fd) => found = sys::fstatat_exists(fd.as_raw_fd(), leaf(&out)),
            Err(e) => {
                found = false;
                if e == UNSAFE {
                    warnmsg!("not reading journal directory {}", unsafe_dir_msg(&d));
                } else {
                    let e = errno();
                    if e != libc::ENOENT {
                        warnmsg!(
                            "cannot open journal directory {}: {}\n",
                            disp(&d),
                            strerror(e)
                        );
                    }
                }
            }
        }
    } else {
        found = sys::exists(&out);
    }
    if safe && found {
        return out;
    }
    let d = snprintf(plat::plat_old_state_dir().into_bytes(), 900);
    // the same test as the default one
    match open_journal_dir(&d, dir) {
        Ok(_) => return path_in(id, &d),
        Err(UNSAFE) => warnmsg!("not reading journal directory {}", unsafe_dir_msg(&d)),
        Err(_) => {}
    }
    if !safe {
        return Vec::new(); // no journal
    }
    out
}

/// The directory of a journal file find_journal found, opened through
/// open_journal_dir, and the file's name in it. None if it cannot be opened.
fn journal_dir_of(dir: Option<&str>, path: &[u8]) -> Option<(OwnedFd, Vec<u8>)> {
    let slash = path.iter().rposition(|&c| c == b'/')?;
    let fd = open_journal_dir(&path[..slash], dir).ok()?;
    Some((fd, path[slash + 1..].to_vec()))
}

/// Delete a journal file find_journal found, through its directory.
fn remove_journal(dir: Option<&str>, path: &[u8]) {
    if let Some((dfd, name)) = journal_dir_of(dir, path) {
        sys::unlinkat(dfd.as_raw_fd(), &name);
    }
}

fn full_sync(fd: RawFd) -> i32 {
    if plat::plat_fsync_file(fd).is_ok() {
        0
    } else {
        -1
    }
}

/// Make a new name in the journal directory survive a crash. A directory
/// whose filesystem does not support syncing it (EINVAL, ENOTSUP) is
/// accepted: the file itself was synced.
fn sync_dir(dfd: RawFd) -> i32 {
    match plat::plat_fsync_file(dfd) {
        Err(e)
            if e.raw_os_error() != Some(libc::EINVAL)
                && e.raw_os_error() != Some(libc::ENOTSUP) =>
        {
            -1
        }
        _ => 0,
    }
}

fn write_all(fd: RawFd, buf: &[u8], mut off: i64) -> i32 {
    let mut p = 0;
    while p < buf.len() {
        let r = sys::pwrite(fd, &buf[p..], off);
        if r < 0 && errno() == libc::EINTR {
            continue;
        }
        if r <= 0 {
            return -1;
        }
        p += r as usize;
        off += r as i64;
    }
    0
}

/// A run identity: unpredictable, so a journal can tell its own records
/// from those another run left in the same place.
fn random_gen() -> u32 {
    use std::io::Read;
    let mut g = 0u32;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let mut b = [0u8; 4];
        if let Ok(4) = f.read(&mut b) {
            g = u32::from_ne_bytes(b);
        }
    }
    if g == 0 {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        g = ts.subsec_nanos()
            ^ (ts.as_secs() as u32).wrapping_mul(2_654_435_761)
            ^ std::process::id() << 16;
    }
    g
}

/// Header: magic, version, volume identity, generation, flags, CRC. Only
/// records carrying the header's generation belong to it.
fn encode_header(id: &Ident, gen: u32, flags: u32) -> [u8; J_HDR_SIZE] {
    let mut h = [0u8; J_HDR_SIZE];
    h[..8].copy_from_slice(J_MAGIC);
    wr32(&mut h[8..], 1);
    wr32(&mut h[12..], id.fs);
    wr32(&mut h[16..], id.serial);
    wr32(&mut h[20..], id.ncl);
    wr32(&mut h[24..], id.cs);
    wr64(&mut h[28..], id.heap_off);
    wr32(&mut h[36..], gen);
    wr32(&mut h[40..], flags);
    let crc = crc32_update(0, &h[..60]);
    wr32(&mut h[60..], crc);
    h
}

/// On failure nothing is left open, and no file of this run behind. On
/// success the journal is `v.j`.
fn journal_begin(v: &mut Vol, dir: Option<&str>) -> i32 {
    let mut j = Journal {
        gen: random_gen(), // records of other runs can never match
        ..Journal::default()
    };
    let id = ident_of(v);
    let path = path_for(&id, dir);
    j.path = disp(&path);
    // path_for: always DIR/NAME
    let slash = path.iter().rposition(|&c| c == b'/').unwrap_or(0);
    let (d, name) = (&path[..slash], &path[slash + 1..]);
    if mkdirs(d) < 0 {
        let e = errno();
        errcode("journal");
        errmsg!(
            "cannot create journal directory {}: {}\n",
            disp(d),
            strerror(e)
        );
        return -1;
    }
    let dfd = match open_journal_dir(d, dir) {
        Ok(fd) => fd,
        Err(r) => {
            let e = errno();
            errcode("journal");
            if r == UNSAFE {
                errmsg!("not using journal directory {}", unsafe_dir_msg(d));
            } else {
                errmsg!(
                    "cannot open journal directory {}: {}\n",
                    disp(d),
                    strerror(e)
                );
            }
            return -1;
        }
    };
    let draw = dfd.as_raw_fd();
    // Any older journal has been dealt with by recovery. Remove it and
    // create a fresh file exclusively: opening an existing path with
    // O_TRUNC would follow a planted symlink or hard link.
    if sys::unlinkat(draw, name) < 0 && errno() != libc::ENOENT {
        let e = errno();
        errcode("journal");
        errmsg!("cannot replace journal {}: {}\n", j.path, strerror(e));
        return -1;
    }
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let Some(fd) = sys::openat(draw, name, flags, 0o600) else {
        let e = errno();
        errcode("journal");
        errmsg!("cannot create journal {}: {}\n", j.path, strerror(e));
        return -1;
    };
    fix_owner_fd(fd.as_raw_fd());
    let h = encode_header(&id, j.gen, if v.was_dirty { JH_FLAG_KEEP_DIRTY } else { 0 });
    if write_all(fd.as_raw_fd(), &h, 0) < 0 || full_sync(fd.as_raw_fd()) < 0 || sync_dir(draw) < 0 {
        let e = errno();
        errcode("journal");
        errmsg!("cannot write journal {}: {}\n", j.path, strerror(e));
        drop(fd);
        sys::unlinkat(draw, name);
        return -1;
    }
    j.fd = Some(fd);
    j.dfd = Some(dfd);
    v.j = Some(j);
    0
}

/// `journal_log`: append the record of one step (commit `c`, the new run
/// new_start/new_len, the old extents) to `v.j` (which must be open), and to
/// its copy on the volume. 0, or -1 (said).
pub fn journal_log(v: &mut Vol, c: &Commit, new_start: u32, new_len: u32, old: &[Extent]) -> i32 {
    let id = ident_of(v);
    let was_dirty = v.was_dirty;
    let d = &mut v.d;
    // INFALLIBLE: callers log only with a journal open (C dereferences it)
    let j = v.j.as_mut().expect("journal_log without a journal");
    let nold = old.len() as u32;
    let mut len: usize = 32;
    for s in &c.s {
        len += 16 + 2 * s.len as usize;
    }
    len += 8 * nold as usize + 4;
    let mut r = vec![0u8; len];
    j.seq = j.seq.wrapping_add(1);
    wr32(&mut r[0..], J_REC_MAGIC);
    wr32(&mut r[4..], len as u32);
    wr32(&mut r[8..], j.seq);
    wr32(&mut r[12..], c.s.len() as u32);
    wr32(&mut r[16..], new_start);
    wr32(&mut r[20..], new_len);
    wr32(&mut r[24..], nold);
    wr32(&mut r[28..], j.gen);
    let mut p = 32;
    for s in &c.s {
        let l = s.len as usize;
        wr64(&mut r[p..], s.off);
        wr32(&mut r[p + 8..], s.len);
        wr32(&mut r[p + 12..], 0);
        p += 16;
        r[p..p + l].copy_from_slice(&s.before[..l]);
        p += l;
        r[p..p + l].copy_from_slice(&s.after[..l]);
        p += l;
    }
    for e in old {
        wr32(&mut r[p..], e.pstart);
        wr32(&mut r[p + 4..], e.len);
        p += 8;
    }
    let crc = crc32_update(0, &r[..len - 4]);
    wr32(&mut r[p..], crc);
    let fd = raw(&j.fd);
    let end = sys::lseek_end(fd);
    let mut rc = 0;
    if end < 0 || write_all(fd, &r, end) < 0 || full_sync(fd) < 0 {
        let e = errno();
        errcode("journal");
        errmsg!("cannot write journal: {}\n", strerror(e));
        rc = -1;
    }
    if rc == 0 && j.doff != 0 && !j.doverflow {
        if len as u64 <= u64::from(j.dcap.wrapping_sub(j.dused)) {
            // the record must be on the media before the commit it
            // describes: callers write the commit later
            if disk_write(d, j.doff + u64::from(j.dused), &r) < 0 || disk_sync(d) < 0 {
                rc = -1;
            } else {
                j.dused = j.dused.wrapping_add(len as u32);
            }
        } else {
            // does not fit even after the last checkpoint: say so in the
            // on-volume header; the host journal still has everything
            j.doverflow = true;
            if write_disk_header(j, d, &id, was_dirty) < 0 {
                rc = -1;
            }
        }
    }
    j.since_reset = j.since_reset.wrapping_add(1);
    rc
}

fn write_disk_header(j: &Journal, d: &mut Disk, id: &Ident, was_dirty: bool) -> i32 {
    let h = encode_header(
        id,
        j.gen,
        (if j.doverflow { JH_FLAG_INCOMPLETE } else { 0 })
            | (if was_dirty { JH_FLAG_KEEP_DIRTY } else { 0 }),
    );
    if disk_write(d, j.doff, &h) < 0 || disk_sync(d) < 0 {
        return -1;
    }
    0
}

/// The flags of the header of the journal on this computer.
fn host_flags(j: &Journal, was_dirty: bool) -> u32 {
    (if was_dirty { JH_FLAG_KEEP_DIRTY } else { 0 })
        | (if j.had_disk { JH_FLAG_HAD_DISK } else { 0 })
}

/// `journal_note_disk`: say in the header of `v.j` whether the run keeps the
/// copy on the volume. 0 or -1 (said).
pub fn journal_note_disk(v: &mut Vol, on: bool) -> i32 {
    let id = ident_of(v);
    let was_dirty = v.was_dirty;
    // INFALLIBLE: called only while a journal is open (C dereferences it)
    let j = v.j.as_mut().expect("journal_note_disk without a journal");
    if j.had_disk == on {
        return 0;
    }
    j.had_disk = on;
    let h = encode_header(&id, j.gen, host_flags(j, was_dirty));
    let fd = raw(&j.fd);
    if write_all(fd, &h, 0) < 0 || full_sync(fd) < 0 {
        let e = errno();
        errcode("journal");
        errmsg!("cannot write journal {}: {}\n", j.path, strerror(e));
        return -1;
    }
    0
}

/// `journal_attach_disk`: start keeping the copy on the volume, in `cap`
/// bytes at filesystem offset `off`. 0 or -1.
pub fn journal_attach_disk(v: &mut Vol, off: u64, cap: u32) -> i32 {
    if cap < JOURNAL_FILE_MIN {
        return -1;
    }
    let id = ident_of(v);
    let was_dirty = v.was_dirty;
    let d = &mut v.d;
    // INFALLIBLE: called only while a journal is open (C dereferences it)
    let j = v.j.as_mut().expect("journal_attach_disk without a journal");
    j.doff = off;
    j.dcap = cap;
    j.dused = J_HDR_SIZE as u32;
    j.doverflow = false;
    // wipe what an earlier run left there (records of a run are also told
    // apart by its generation, but stale bytes should not even look valid).
    // The magic stays: a reused file cut off here is still known as ours.
    let z = vec![0u8; 1 << 20];
    let mut o: u32 = 0;
    while o < cap {
        let l = if cap - o < (1 << 20) {
            cap - o
        } else {
            1 << 20
        };
        let skip = if o != 0 { 0 } else { 8 };
        if disk_write(
            d,
            off + u64::from(o) + u64::from(skip),
            &z[..(l - skip) as usize],
        ) < 0
        {
            j.doff = 0;
            return -1;
        }
        o = o.wrapping_add(1 << 20);
    }
    if write_disk_header(j, d, &id, was_dirty) < 0 {
        j.doff = 0;
        return -1;
    }
    0
}

/// `journal_detach_disk`: stop keeping the copy on the volume.
pub fn journal_detach_disk(j: &mut Journal) {
    j.doff = 0;
}

/// Checkpoint early when the on-volume copy is half full.
fn journal_wants_checkpoint(j: &Journal) -> bool {
    j.since_reset >= 64 || (j.doff != 0 && (j.doverflow || j.dused > j.dcap / 2))
}

/// All logged moves are complete on disk: forget them.
fn journal_checkpoint(v: &mut Vol) -> i32 {
    let id = ident_of(v);
    let was_dirty = v.was_dirty;
    let d = &mut v.d;
    let Some(j) = v.j.as_mut() else { return 0 };
    if j.fd.is_none() {
        return 0;
    }
    j.gen = j.gen.wrapping_add(1);
    // The copy on the volume first: cut off between the two writes, it is
    // empty and the one here holds only complete steps, and recovery can
    // use either.
    if j.doff != 0 {
        j.doverflow = false;
        j.dused = J_HDR_SIZE as u32;
        if write_disk_header(j, d, &id, was_dirty) < 0 {
            return -1;
        }
    }
    let h = encode_header(&id, j.gen, host_flags(j, was_dirty));
    let fd = raw(&j.fd);
    if sys::ftruncate(fd, J_HDR_SIZE as i64) < 0 || write_all(fd, &h, 0) < 0 || full_sync(fd) < 0 {
        let e = errno();
        errcode("journal");
        errmsg!("cannot truncate journal: {}\n", strerror(e));
        return -1;
    }
    j.since_reset = 0;
    0
}

/// `journal_header_at`: does the data at `off` start with the journal magic
/// (ours, not a user's file)?
pub fn journal_header_at(d: &mut Disk, off: u64) -> bool {
    let mut b = AlignedBuf::new(512);
    disk_read(d, off, b.as_mut_slice()) == 0 && &b.as_slice()[..8] == J_MAGIC
}

/// `journal_end`: close the journal; with `remove_file`, delete it.
pub fn journal_end(j: &mut Journal, remove_file: bool) {
    j.fd = None;
    if remove_file {
        if let Some(dfd) = &j.dfd {
            sys::unlinkat(dfd.as_raw_fd(), leaf(j.path.as_bytes()));
        }
    }
    j.dfd = None;
}

// ------------------------------------------------------------------
// Recovery
// ------------------------------------------------------------------

/// One span of a record, pointing into the journal's bytes.
struct RSpan<'a> {
    off: u64,
    len: u32,
    before: &'a [u8],
    after: &'a [u8],
}

/// `rec_t`
struct Rec<'a> {
    s: Vec<RSpan<'a>>,
    new_start: u32,
    new_len: u32,
    old: Vec<Extent>,
}

/// Read a journal file find_journal found, through its directory.
fn read_journal(dir: Option<&str>, path: &[u8]) -> Option<Vec<u8>> {
    let (dfd, name) = journal_dir_of(dir, path)?;
    // O_NONBLOCK: a FIFO put there must not block (it is rejected below)
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let fd = sys::openat(dfd.as_raw_fd(), &name, flags, 0);
    drop(dfd);
    let fd = fd?;
    let st = sys::fstat(fd.as_raw_fd())?;
    if !sys::is_reg(&st) || st.st_size > 1 << 30 {
        return None;
    }
    let size = st.st_size as usize;
    let mut b = vec![0u8; size];
    let mut got = 0;
    while got < size {
        let r = sys::read(fd.as_raw_fd(), &mut b[got..]);
        if r < 0 && errno() == libc::EINTR {
            continue;
        }
        if r <= 0 {
            break;
        }
        got += r as usize;
    }
    b.truncate(got);
    Some(b)
}

fn parse_records(b: &[u8], gen: u32) -> Vec<Rec<'_>> {
    let len = b.len();
    let mut recs = Vec::new();
    let mut off = J_HDR_SIZE;
    while off + 36 <= len {
        let p = &b[off..];
        let rl = rd32(&p[4..]) as usize;
        if rd32(p) != J_REC_MAGIC
            || rl < 36
            || off + rl > len
            || crc32_update(0, &p[..rl - 4]) != rd32(&p[rl - 4..])
            || rd32(&p[28..]) != gen
        {
            break; // incomplete trailing record (that move never started),
                   // or one left over from before the last checkpoint
        }
        let nspans = rd32(&p[12..]);
        let new_start = rd32(&p[16..]);
        let new_len = rd32(&p[20..]);
        let nold = rd32(&p[24..]);
        if nspans as usize > MAX_SPANS {
            break;
        }
        let mut s = Vec::new();
        let mut q = 32usize;
        let mut ok = true;
        for _ in 0..nspans {
            // span header, then before + after images, all before the CRC
            if q + 16 + 4 > rl {
                ok = false;
                break;
            }
            let soff = rd64(&p[q..]);
            let slen = rd32(&p[q + 8..]);
            q += 16;
            if q as u64 + 2 * u64::from(slen) + 4 > rl as u64 {
                ok = false;
                break;
            }
            let l = slen as usize;
            s.push(RSpan {
                off: soff,
                len: slen,
                before: &p[q..q + l],
                after: &p[q + l..q + 2 * l],
            });
            q += 2 * l;
        }
        if !ok || q as u64 + 8 * u64::from(nold) + 4 != rl as u64 {
            break;
        }
        let mut old = Vec::with_capacity(nold as usize);
        for _ in 0..nold {
            old.push(Extent {
                lstart: 0,
                pstart: rd32(&p[q..]),
                len: rd32(&p[q + 4..]),
            });
            q += 8;
        }
        recs.push(Rec {
            s,
            new_start,
            new_len,
            old,
        });
        off += rl;
    }
    recs
}

fn free_cluster_range(v: &mut Vol, start: u32, len: u32, freed: &mut u32) {
    // only the part inside the volume (the journal may be damaged)
    let mut end = u64::from(start) + u64::from(len);
    if end > u64::from(v.ncl) + 2 {
        end = u64::from(v.ncl) + 2;
    }
    let mut k = u64::from(if start < 2 { 2 } else { start });
    while k < end {
        let c = k as u32;
        k += 1;
        if !cl_valid(v, c) {
            continue;
        }
        if cl_busy(v, c) && v.owner[(c - 2) as usize] == OWNER_NONE && fat_get(v, c) != fat_bad(v) {
            vol_release(v, c);
            *freed += 1;
        }
    }
}

// ------------------------------------------------------------------
// The copy of the journal kept on the volume
// ------------------------------------------------------------------

/// Mark the volume dirty straight on the disk, where vol_set_dirty would
/// (the FAT copies' FAT[1], else the boot sector).
fn raw_set_dirty(d: &mut Disk, g: &Boot, fs: i32) -> i32 {
    let mut e = [0u8; 4];
    if fs == FS_EXFAT {
        if disk_read(d, 106, &mut e[..2]) < 0 {
            return -1;
        }
        let w = rd16(&e) | EXFAT_VOLFLAG_DIRTY;
        wr16(&mut e, w);
        return disk_write(d, 106, &e[..2]);
    }
    if fs == FS_FAT12 {
        // the boot sector state byte, if there is one
        if disk_read(d, 37, &mut e[..2]) < 0 {
            return -1;
        }
        if e[1] != 0x29 && e[1] != 0x28 {
            return 0;
        }
        e[0] |= BOOT_STATE_DIRTY;
        return disk_write(d, 37, &e[..1]);
    }
    for c in 0..g.nfats {
        if g.one_fat && c != g.active {
            continue;
        }
        let off = g.fat_start + u64::from(c) * g.fat_bytes;
        if fs == FS_FAT32 {
            if disk_read(d, off + 4, &mut e) < 0 {
                return -1;
            }
            let w = rd32(&e) & !FAT32_CLEAN_BIT;
            wr32(&mut e, w);
            if disk_write(d, off + 4, &e) < 0 {
                return -1;
            }
        } else {
            if disk_read(d, off + 2, &mut e[..2]) < 0 {
                return -1;
            }
            let w = rd16(&e) & !(FAT16_CLEAN_BIT as u16);
            wr16(&mut e, w);
            if disk_write(d, off + 2, &e[..2]) < 0 {
                return -1;
            }
        }
    }
    0
}

/// Next cluster in a FAT chain, read straight from the active FAT.
fn raw_fat_next(d: &mut Disk, fs: i32, fat0: u64, c: u32, nx: &mut u32) -> i32 {
    let mut e = [0u8; 4];
    if fs == FS_FAT16 {
        if disk_read(d, fat0 + u64::from(c) * 2, &mut e[..2]) < 0 {
            return -1;
        }
        *nx = u32::from(rd16(&e));
        *nx = if *nx >= 0xFFF8 { 0xFFFF_FFFF } else { *nx };
        return 0;
    }
    if disk_read(d, fat0 + u64::from(c) * 4, &mut e) < 0 {
        return -1;
    }
    *nx = rd32(&e);
    if fs == FS_FAT32 {
        *nx &= 0x0FFF_FFFF;
        *nx = if *nx >= 0x0FFF_FFF8 { 0xFFFF_FFFF } else { *nx };
    }
    0
}

fn name_is_journal(u: &[u16]) -> bool {
    let want = JOURNAL_FILE_NAME.as_bytes();
    if u.len() != want.len() {
        return false;
    }
    u.iter().zip(want).all(|(&c, &w)| {
        let c = if (u16::from(b'a')..=u16::from(b'z')).contains(&c) {
            c - 32
        } else {
            c
        };
        c == u16::from(w)
    })
}

/// Find the on-volume journal by reading the root folder directly (a full
/// scan of the volume may fail while a step is half done) and read it.
/// `rerr`: a read failed, so None does not tell that there is none.
fn read_disk_journal(d: &mut Disk, g: &Boot, fs: i32, rerr: &mut bool) -> Option<Vec<u8>> {
    if g.active >= g.nfats {
        return None;
    }
    if fs == FS_FAT12 {
        return None; // FAT12 volumes are too small to get a journal file
    }
    let (cs, ncl) = (g.cs, g.ncl);
    let fat0 = g.fat_start + u64::from(g.active) * g.fat_bytes;

    // the root folder's bytes (at most JOURNAL_FILE_MAX)
    let mut rd: Vec<u8> = Vec::new();
    let mut rlen: usize = 0;
    if g.root_cl != 0 {
        let mut c = g.root_cl;
        let mut k = 0;
        while k < ncl && (rlen as u64) < JOURNAL_FILE_MAX {
            if c < 2 || c - 2 >= ncl {
                break;
            }
            // of a cluster larger than what is left: its start
            let left = JOURNAL_FILE_MAX - rlen as u64;
            let l = if u64::from(cs) < left {
                cs as usize
            } else {
                left as usize
            };
            rd.resize(rlen + l, 0);
            if disk_read(
                d,
                g.heap + u64::from(c - 2) * u64::from(cs),
                &mut rd[rlen..rlen + l],
            ) < 0
            {
                *rerr = true;
                break;
            }
            rlen += l;
            if raw_fat_next(d, fs, fat0, c, &mut c) < 0 {
                *rerr = true;
                break;
            }
            k += 1;
        }
    } else if g.root_len != 0 && g.root_len <= JOURNAL_FILE_MAX {
        rd = vec![0u8; g.root_len as usize];
        if disk_read(d, g.root_off, &mut rd) == 0 {
            rlen = g.root_len as usize;
        } else {
            *rerr = true;
        }
    }

    let mut fc: u32 = 0;
    let mut size: u64 = 0;
    let mut o = 0usize;
    while o + 32 <= rlen && fc == 0 {
        let e = &rd[o..rlen];
        if e[0] == 0 {
            break;
        }
        if fs == FS_EXFAT {
            let mut step = 32usize;
            if e[0] == EX_FILE {
                let sc = e[1];
                step = 32 * (1 + sc as usize);
                if sc >= 2
                    && o + step <= rlen
                    && e[32] == EX_STREAM
                    && e[32 + 3] == 12
                    && e[64] == EX_NAME
                {
                    let s = &e[32..];
                    let mut u = [0u16; 15];
                    for (i, x) in u.iter_mut().enumerate() {
                        *x = rd16(&e[66 + 2 * i..]);
                    }
                    if name_is_journal(&u[..12])
                        && is_journal_attr(rd16(&e[4..]))
                        && exfat_set_checksum(&e[..step]) == rd16(&e[2..])
                    {
                        fc = rd32(&s[20..]);
                        size = rd64(&s[24..]);
                    }
                }
            }
            o += step;
        } else {
            if e[0] != 0xE5
                && u16::from(e[11] & 0x3F) != ATTR_LFN
                && is_journal_attr(u16::from(e[11]))
                && &e[..11] == JOURNAL_FILE_SFN
            {
                fc = u32::from(rd16(&e[26..]))
                    | if fs == FS_FAT32 {
                        u32::from(rd16(&e[20..])) << 16
                    } else {
                        0
                    };
                size = u64::from(rd32(&e[28..]));
            }
            o += 32;
        }
    }
    drop(rd);
    if fc == 0
        || fc < 2
        || fc - 2 >= ncl
        || size < J_HDR_SIZE as u64
        || size > JOURNAL_FILE_MAX
        || size.div_ceil(u64::from(cs)) > u64::from(ncl) - u64::from(fc - 2)
    {
        return None;
    }
    let mut jb = vec![0u8; size as usize];
    if disk_read(d, g.heap + u64::from(fc - 2) * u64::from(cs), &mut jb) < 0 {
        *rerr = true;
        return None;
    }
    Some(jb)
}

/// The magic, and the CRC over the header's first 60 bytes.
fn header_ok(b: &[u8]) -> bool {
    &b[..8] == J_MAGIC && crc32_update(0, &b[..60]) == rd32(&b[60..])
}

/// Header valid and for this volume? Returns its generation, -1 if not.
fn check_header(jb: &[u8], id: &Ident, flags: &mut u32) -> i64 {
    if jb.len() < J_HDR_SIZE || !header_ok(jb) {
        return -1;
    }
    let jid = Ident {
        fs: rd32(&jb[12..]),
        serial: rd32(&jb[16..]),
        ncl: rd32(&jb[20..]),
        cs: rd32(&jb[24..]),
        heap_off: rd64(&jb[28..]),
    };
    if jid != *id {
        return -1;
    }
    *flags = rd32(&jb[40..]);
    i64::from(rd32(&jb[36..]))
}

/// FAT sectors where a mirror on disk differs from the FAT in memory are
/// marked for writing (to all copies). Returns how many.
fn resync_mirrors(v: &mut Vol) -> u32 {
    let mut n = 0;
    if v.fs == FS_EXFAT || !v.fat_mirror || v.nfats < 2 {
        return 0;
    }
    let mut other = AlignedBuf::new(v.fat_mem as usize);
    for k in 1..v.nfats {
        if fat_read_copy(v, k, other.as_mut_slice()) < 0 {
            break;
        }
        let ss = v.ss as usize;
        for s in 0..(v.fat_mem / v.ss) as usize {
            if other.as_slice()[s * ss..(s + 1) * ss] != v.fat[s * ss..(s + 1) * ss] {
                v.fat_dirty[s] = 1;
                n += 1;
            }
        }
    }
    n
}

/// Every record of the journal has been dealt with and the result is on
/// the volume: make a fresh journal on this computer, with only a header
/// (generation gen, flags), and return it (and its path) to journal the
/// removal of the journal file on the volume like any step. The file is
/// written under another name and renamed into place: an existing journal
/// stays until the new one is complete, and a planted link is replaced,
/// never followed. None: not done (said).
fn restart_journal(
    dir: Option<&str>,
    id: &Ident,
    gen: u32,
    flags: u32,
) -> Option<(Journal, Vec<u8>)> {
    let out = path_for(id, dir);
    // path_for: always DIR/NAME
    let slash = out.iter().rposition(|&c| c == b'/').unwrap_or(0);
    let (d, name) = (&out[..slash], &out[slash + 1..]);
    let mut tmp = name.to_vec();
    tmp.extend_from_slice(b".new");
    let tmp = snprintf(tmp, 300);
    let dfd = if mkdirs(d) < 0 {
        Err(-1)
    } else {
        open_journal_dir(d, dir)
    };
    let dfd = match dfd {
        Ok(fd) => fd,
        Err(r) => {
            if r == UNSAFE {
                warnmsg!("not using journal directory {}", unsafe_dir_msg(d));
            } else {
                let e = errno();
                warnmsg!(
                    "cannot open journal directory {}: {}\n",
                    disp(d),
                    strerror(e)
                );
            }
            return None;
        }
    };
    let draw = dfd.as_raw_fd();
    let h = encode_header(id, gen, flags);
    sys::unlinkat(draw, &tmp);
    let fl = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let fd = sys::openat(draw, &tmp, fl, 0o600);
    if let Some(f) = &fd {
        fix_owner_fd(f.as_raw_fd());
    }
    let fdr = raw(&fd);
    if fd.is_none()
        || write_all(fdr, &h, 0) < 0
        || full_sync(fdr) < 0
        || sys::renameat(draw, &tmp, name) < 0
        || sync_dir(draw) < 0
    {
        let e = errno();
        drop(fd);
        sys::unlinkat(draw, &tmp);
        drop(dfd);
        warnmsg!("cannot write journal {}: {}\n", disp(&out), strerror(e));
        return None;
    }
    drop(dfd);
    let j = Journal {
        fd,
        gen,
        path: disp(&out),
        ..Journal::default()
    };
    Some((j, out))
}

/// Rewrite the header of a journal file find_journal found, in place.
fn rewrite_header(dir: Option<&str>, path: &[u8], id: &Ident, gen: u32, flags: u32) -> i32 {
    let Some((dfd, name)) = journal_dir_of(dir, path) else {
        return -1;
    };
    let fd = sys::openat(
        dfd.as_raw_fd(),
        &name,
        libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        0,
    );
    drop(dfd);
    let Some(fd) = fd else { return -1 };
    let h = encode_header(id, gen, flags);
    let f = fd.as_raw_fd();
    let ok = sys::fstat(f).is_some_and(|st| sys::is_reg(&st))
        && write_all(f, &h, 0) == 0
        && full_sync(f) == 0;
    if ok {
        0
    } else {
        -1
    }
}

/// Whether sector a equals b, but for the `mask` bits of byte `at` (-1: none).
fn same_sector(a: &[u8], b: &[u8], len: u32, at: i32, mask: u8) -> bool {
    (0..len as usize).all(|k| (a[k] ^ b[k]) & (if k as i32 == at { !mask } else { 0xFF }) == 0)
}

/// `journal_decide`: the one decision, pure. `*older_host`: the host's
/// journal is of an older run than the drive's copy.
pub fn journal_decide(f: &JFacts, older_host: &mut bool) -> i32 {
    *older_host = false;
    if !f.drive {
        // a read failed: the copy may still be there
        if f.drive_unreadable && f.host && (f.hflags & JH_FLAG_HAD_DISK) != 0 {
            return JD_UNREADABLE;
        }
        // marked clean since, and the run's copy on the drive is gone: it
        // was recovered elsewhere
        if !f.dirty && (!f.host || (f.hflags & JH_FLAG_HAD_DISK) != 0) {
            return if f.host { JD_DISCARD } else { JD_NONE };
        }
        // The run that wrote the journal here kept a copy on the drive
        // until it finished, and that copy is gone: the run was recovered
        // elsewhere, and the volume (dirty) was written again since.
        if f.host && (f.hflags & JH_FLAG_HAD_DISK) != 0 {
            return JD_STALE;
        }
        return if f.host { JD_APPLY_HOST } else { JD_NONE };
    }
    // Both copies of the same run carry the same generation: then the host
    // copy is used. One generation ahead, it is the same run, cut off in a
    // checkpoint: its empty copy on the drive is used.
    if f.host && f.dgen == f.hgen {
        return JD_APPLY_HOST;
    }
    *older_host = f.host && f.dgen != f.hgen.wrapping_add(1);
    // A record did not fit in the drive's copy.
    if f.dflags & JH_FLAG_INCOMPLETE != 0 {
        return if f.dirty {
            JD_INCOMPLETE
        } else {
            JD_INCOMPLETE_CLEAN
        };
    }
    JD_APPLY_DRIVE
}

/// journal_recover; dry: only decides, without a word or a write. `st`, if
/// given, gets journal_decide's answer and whether the volume is marked
/// dirty (JD_NONE when no volume or journal is found).
fn recover(
    d: &mut Disk,
    dir: Option<&str>,
    interactive: bool,
    dry: bool,
    mut st: Option<&mut JStatus>,
) -> i32 {
    if let Some(s) = st.as_deref_mut() {
        s.act = JD_NONE;
        s.dirty = false;
    }
    // Identify the volume from its boot sector only: a torn directory
    // entry would make a full scan fail.
    let mut b = AlignedBuf::new(4096);
    if disk_read(d, 0, b.as_mut_slice()) < 0 {
        return JR_ERR;
    }
    let g = boot_parse(b.as_slice());
    let fs = g.fs;
    let mut id = Ident {
        serial: g.serial,
        ..Ident::default()
    };
    let mut dirty = g.marked_dirty;
    if fs == FS_FAT12 {
        dirty |= g.dirty_unknown; // cannot tell
    } else if fs == FS_FAT16 || fs == FS_FAT32 {
        if g.active >= g.nfats {
            dirty = true; // damaged: keep the journal, never discard it
        } else {
            let mut fsec = AlignedBuf::new(g.ss as usize);
            if disk_read(
                d,
                g.fat_start + u64::from(g.active) * g.fat_bytes,
                fsec.as_mut_slice(),
            ) == 0
            {
                let f = fsec.as_slice();
                dirty |= fat1_dirty(
                    fs,
                    if fs == FS_FAT32 {
                        rd32(&f[4..])
                    } else {
                        u32::from(rd16(&f[2..]))
                    },
                );
            } else {
                dirty = true; // cannot tell: keep the journal
            }
        }
    }
    if fs == FS_UNKNOWN {
        return JR_NONE;
    }
    id.fs = fs as u32;
    id.ncl = g.ncl;
    id.cs = g.cs;
    id.heap_off = g.heap;

    // The journal on this computer, else the copy on the volume (written by
    // the same steps: it lets any computer finish the recovery).
    let path = find_journal(&id, dir);
    let mut jflags: u32 = 0;
    let mut gen: i64 = -1;
    let mut jb = read_journal(dir, &path);
    if let Some(bytes) = &jb {
        gen = check_header(bytes, &id, &mut jflags);
        if gen < 0 {
            if !dry {
                warnmsg!("ignoring unreadable or foreign journal {}\n", disp(&path));
            }
            jb = None;
        }
    }
    // The copy on the drive: read here, judged with the host's by
    // journal_decide (the single place that says what is applied).
    let mut f = JFacts {
        host: jb.is_some(),
        dirty,
        ..JFacts::default()
    };
    if jb.is_some() {
        f.hflags = jflags;
        f.hgen = gen as u32;
    }
    let mut dflags: u32 = 0;
    let mut dgen: i64 = -1;
    let mut db = read_disk_journal(d, &g, fs, &mut f.drive_unreadable);
    if let Some(bytes) = &db {
        dgen = check_header(bytes, &id, &mut dflags);
        if dgen < 0 {
            db = None;
        }
    }
    if db.is_some() {
        f.drive = true;
        f.dflags = dflags;
        f.dgen = dgen as u32;
    }
    drop(b);
    let mut older_host = false;
    let act = journal_decide(&f, &mut older_host);
    if older_host && !dry {
        warnmsg!("the journal on this computer is from an older run; using the one on the drive\n");
    }
    let on_disk = act == JD_APPLY_DRIVE || act == JD_INCOMPLETE || act == JD_INCOMPLETE_CLEAN;
    if on_disk {
        jb = db;
        gen = dgen;
        jflags = dflags;
    }
    if let Some(s) = st {
        s.act = act;
        s.dirty = dirty;
    }
    match act {
        JD_UNREADABLE => {
            // a read failed: the copy may still be there, so the journal
            // here is neither refused nor applied ('recover' may succeed
            // later)
            return JR_ERR;
        }
        JD_DISCARD => {
            if !dry {
                warnmsg!(
                    "found an old journal for this volume, but the volume has been cleanly\n         unmounted since; discarding it ({})\n",
                    disp(&path)
                );
                remove_journal(dir, &path);
            }
            return JR_NONE;
        }
        JD_STALE => {
            if !dry {
                errcode("inconsistent");
                errmsg!(
                    "the journal on this computer is from a run that was recovered elsewhere,\n       and the volume was changed since, so the journal cannot be applied\n       safely. Run xfdefrag recover on the computer that last ran it on this\n       volume, or repair the volume ({REPAIR_HINT}). Journal: {}\n",
                    disp(&path)
                );
            }
            return JR_NEEDS_FSCK;
        }
        JD_INCOMPLETE_CLEAN => {
            if !dry {
                warnmsg!(
                    "the journal kept on the drive is incomplete, and the volume has been\n         marked clean since; it is not applied. If files look wrong,\n         repair the volume ({REPAIR_HINT}).\n"
                );
            }
            return JR_NONE;
        }
        JD_INCOMPLETE => {
            if !dry {
                errcode("journal");
                errmsg!(
                    "the journal kept on the drive is incomplete (the interrupted step was too\n       large for it) and the one on the computer that ran it is not here.\n       Run XFDefrag on that computer, or repair the volume\n       ({REPAIR_HINT}).\n"
                );
            }
            return JR_NEEDS_FSCK;
        }
        JD_NONE => return JR_NONE,
        _ => {}
    }
    if dry {
        return JR_DONE;
    }
    if on_disk {
        msg!("Using the recovery journal stored on the drive.\n");
    }
    // JD_APPLY_HOST / JD_APPLY_DRIVE: jb is the journal applied
    let jb = jb.unwrap_or_default();

    let recs = parse_records(&jb, gen as u32);
    let nrec = recs.len();

    msg!(
        "An interrupted XFDefrag run was found for this volume ({} pending step{}).\n",
        nrec,
        if nrec == 1 { "" } else { "s" }
    );
    if !dirty {
        msg!("The volume has been marked clean since (the system checked or mounted it).\n");
    }
    // ask_yes_no is not ported (ADR-003): with --json it says no without
    // asking, and stdin is not a terminal to it.
    if interactive {
        errcode("usage");
        errmsg!("not running interactively; run 'xfdefrag recover' or add --yes\n");
        return JR_UNCONFIRMED;
    }

    let mut rolled_back = false;
    let mut any_after = false;
    let mut system_changed = false;
    // marked clean since: dirty again before anything is written (a cut
    // then leaves it to a check; marked clean at the end)
    if !dirty && (raw_set_dirty(d, &g, fs) < 0 || disk_sync(d) < 0) {
        return JR_ERR;
    }
    // 1. The last commit may be torn (partly written): then undo it.
    //
    //    Directory sectors do not change between journaling and commit, so
    //    each must match its before- or after-image; anything else means
    //    the volume was modified since and the journal must not be applied
    //    (on a volume marked clean since, the system did it: the step is
    //    then left as it is, see below). FAT sectors are judged on the
    //    active FAT copy only (mirrors are re-synchronised from it below).
    if let Some(r) = recs.last() {
        let mut all_after = true;
        let mut foreign = false;
        let mut fat_changed = false;
        let ss: u32 = 512;
        for s in &r.s {
            if foreign {
                break;
            }
            let off = s.off;
            let slen = s.len;
            // commits only ever touch the FATs and folders: at least never
            // write before the FAT or past the volume's end
            if off < g.fat_start
                || off > g.vol_bytes
                || slen == 0
                || u64::from(slen) > g.vol_bytes - off
            {
                foreign = true;
                break;
            }
            let fat_end = g
                .fat_start
                .wrapping_add(g.fat_bytes.wrapping_mul(u64::from(g.nfats)));
            let is_fat = off >= g.fat_start && off < fat_end;
            if is_fat
                && g.fat_bytes != 0
                && (off - g.fat_start) / g.fat_bytes != u64::from(g.active)
            {
                continue;
            }
            let mut cur = AlignedBuf::new(slen as usize);
            if disk_read(d, off, cur.as_mut_slice()) < 0 {
                return JR_ERR;
            }
            let cur = cur.as_slice();
            if is_fat {
                // only the bits the commit changes: the rest of a FAT sector
                // may change right after it (old clusters freed)
                let mut o: u32 = 0;
                while o < slen {
                    let l = if slen - o < ss { slen - o } else { ss };
                    let (ou, lu) = (o as usize, l as usize);
                    // On a volume marked clean since, the system may also
                    // have written there: it is rolled back only as a whole
                    // before- or after-image. FAT[1]'s clean and error bits
                    // are left out: whoever marked the volume clean changed
                    // them.
                    if !dirty {
                        let mut at = -1;
                        let mut mask = 0u8;
                        if off + u64::from(o) == g.fat_start + u64::from(g.active) * g.fat_bytes {
                            at = if fs == FS_FAT32 {
                                7
                            } else if fs == FS_FAT16 {
                                3
                            } else {
                                -1
                            };
                            mask = if fs == FS_FAT32 { 0x0C } else { 0xC0 }; // bits 27-26, 15-14
                        }
                        if !same_sector(&cur[ou..], &s.after[ou..], l, at, mask)
                            && !same_sector(&cur[ou..], &s.before[ou..], l, at, mask)
                        {
                            fat_changed = true;
                        }
                    }
                    let mut ch = false;
                    let mut is_after = true;
                    let r = ou..ou + lu;
                    for ((&c, &b), &a) in cur[r.clone()]
                        .iter()
                        .zip(&s.before[r.clone()])
                        .zip(&s.after[r])
                    {
                        let m = b ^ a;
                        ch |= m != 0;
                        is_after &= (c ^ a) & m == 0;
                    }
                    o += ss;
                    if !ch {
                        continue;
                    }
                    if is_after {
                        any_after = true;
                    } else {
                        all_after = false;
                    }
                }
                continue;
            }
            let mut o: u32 = 0;
            while o < slen {
                let l = if slen - o < ss { slen - o } else { ss };
                let (ou, lu) = (o as usize, l as usize);
                o += ss;
                let is_after = cur[ou..ou + lu] == s.after[ou..ou + lu];
                let is_before = cur[ou..ou + lu] == s.before[ou..ou + lu];
                // one the step does not change tells nothing about whether
                // it was written (4 KiB sectors: most of a folder span),
                // only whether someone else did
                if s.before[ou..ou + lu] == s.after[ou..ou + lu] {
                    foreign |= !is_after;
                    continue;
                }
                if is_after {
                    any_after = true;
                } else {
                    all_after = false;
                }
                if !is_after && !is_before {
                    foreign = true;
                }
            }
        }
        if !dirty && (foreign || (fat_changed && any_after && !all_after)) {
            // changed by the system since, where the step would be rolled
            // back: it is left as it is (the full scan below checks the
            // volume)
            system_changed = true;
        } else if foreign {
            errcode("inconsistent");
            let what = if on_disk {
                format!("the copy stored on the drive ({JOURNAL_FILE_NAME})")
            } else {
                disp(&path)
            };
            errmsg!(
                "the volume was changed after the interrupted run, so the journal\n       cannot be applied safely. Repair the volume\n       ({REPAIR_HINT}). Journal: {what}\n"
            );
            return JR_NEEDS_FSCK;
        }
        if !system_changed && any_after && !all_after {
            for s in &r.s {
                if disk_write(d, s.off, &s.before[..s.len as usize]) < 0 {
                    return JR_ERR;
                }
            }
            if disk_sync(d) < 0 {
                return JR_ERR;
            }
            rolled_back = true;
        }
    }

    // 2. full scan, then free journaled clusters nobody owns. The volume
    // owns its disk (U0): it is lent to it and given back.
    let mut v = Vol::new(std::mem::take(d));
    let rc = 'apply: {
        if vol_open(&mut v, true) < 0 {
            errcode("inconsistent");
            errmsg!(
                "the volume could not be read{}.\n       Repair it ({REPAIR_HINT}).\n",
                if rolled_back {
                    " after rolling back the last step"
                } else {
                    ""
                }
            );
            break 'apply JR_NEEDS_FSCK;
        }
        // FAT mirrors may be one write behind the active FAT: compared
        // first, while the FAT in memory still equals the active copy
        let resynced = resync_mirrors(&mut v);
        let mut freed: u32 = 0;
        for r in &recs {
            free_cluster_range(&mut v, r.new_start, r.new_len, &mut freed);
            for e in &r.old {
                free_cluster_range(&mut v, e.pstart, e.len, &mut freed);
            }
        }

        // dirty before the run, but marked clean since: it stays clean
        let keep_dirty = (jflags & JH_FLAG_KEEP_DIRTY) != 0 && dirty;
        // 3. the journal file goes last: cut off before that, recovery runs
        //    again from the same journal; its removal is journaled
        //    (restart_journal; without that journal it is only
        //    invalidated), then the volume is marked clean
        let mut jpath: Vec<u8> = Vec::new();
        let mut fail = vol_flush(&mut v) < 0 || disk_sync(&mut v.d) < 0;
        if !fail {
            match restart_journal(dir, &id, gen as u32, jflags & JH_FLAG_KEEP_DIRTY) {
                Some((jr, p)) => {
                    jpath = p;
                    v.j = Some(jr);
                    if path != jpath {
                        // superseded: never to be found again
                        remove_journal(dir, &path);
                    }
                }
                None => {
                    // the journal here first stops claiming the copy it is
                    // about to wipe: cut off after that, recovery would take
                    // it for a run recovered elsewhere and refuse it. If it
                    // cannot, as before (the copy is wiped all the same).
                    if !on_disk && (jflags & JH_FLAG_HAD_DISK) != 0 {
                        rewrite_header(dir, &path, &id, gen as u32, jflags & !JH_FLAG_HAD_DISK);
                    }
                }
            }
            fail = (if v.j.is_some() {
                journal_file_remove(&mut v)
            } else {
                journal_file_invalidate(&mut v)
            }) < 0;
            if let Some(mut jr) = v.j.take() {
                journal_end(&mut jr, false);
            }
        }
        if !fail {
            fail = vol_flush(&mut v) < 0
                || disk_sync(&mut v.d) < 0
                || vol_mark_clean(&mut v, keep_dirty) < 0
                || disk_sync(&mut v.d) < 0;
        }
        vol_close(&mut v);
        if fail {
            break 'apply JR_ERR;
        }
        remove_journal(dir, if jpath.is_empty() { &path } else { &jpath });
        if nrec == 0 && freed == 0 && resynced == 0 {
            msg!(
                "Recovered: no step was pending{}.\n",
                if keep_dirty {
                    ""
                } else {
                    "; the volume is marked clean again"
                }
            );
        } else {
            msg!(
                "Recovered: {}; released {} orphaned cluster{}{}.\n",
                if system_changed {
                    "the system had changed the volume since the interruption, so the interrupted step was left as it is (the volume checks out)"
                } else if rolled_back {
                    "rolled back the interrupted step"
                } else if nrec != 0 && !any_after {
                    "discarded the interrupted step (it had not been committed)"
                } else if nrec != 0 {
                    "the last step had completed"
                } else {
                    "no step had been started"
                },
                freed,
                if freed == 1 { "" } else { "s" },
                if resynced != 0 {
                    "; re-synchronised the FAT copies"
                } else {
                    ""
                }
            );
        }
        if out::json() {
            out::Event::new("recover")
                .bool("found", true)
                .u64("steps", nrec as u64)
                .bool("rolled_back", rolled_back)
                .u64("released_clusters", u64::from(freed))
                .bool("resynced", resynced != 0)
                .bool("system_changed", system_changed)
                .bool("dirty", keep_dirty)
                .emit();
        }
        if keep_dirty {
            errcode("dirty_kept");
            warnmsg!("{}", DIRTY_KEPT);
        }
        JR_DONE
    };
    *d = std::mem::take(&mut v.d);
    rc
}

/// `journal_recover`: finish or undo an interrupted run on `d` (journal
/// folder `dir`, None = the default). JR_*.
pub fn journal_recover(d: &mut Disk, dir: Option<&str>, interactive: bool) -> i32 {
    recover(d, dir, interactive, false, None)
}

/// `journal_status`: what journal_recover would do with this volume,
/// without a word or a write.
pub fn journal_status(d: &mut Disk, dir: Option<&str>) -> JStatus {
    let mut st = JStatus::default();
    recover(d, dir, false, true, Some(&mut st));
    st
}

// ------------------------------------------------------------------
// A journaled run, start to end
// ------------------------------------------------------------------

/// `v.j = NULL; journal_end(j, remove_file)`
fn end_run_journal(v: &mut Vol, remove_file: bool) {
    if let Some(mut j) = v.j.take() {
        journal_end(&mut j, remove_file);
    }
}

/// `journal_start`: start a journaled run: the journal on this computer (in
/// `v.j`), the volume marked dirty, then (if on_volume) the journal file on
/// the volume (`keep`: see journal_file_setup). MV_OK; MV_ERR: failed, the
/// volume as before; MV_FATAL: needs 'recover'; MV_UNRECOVERABLE: fsck.
pub fn journal_start(v: &mut Vol, jdir: Option<&str>, on_volume: bool, keep: u32) -> i32 {
    if journal_begin(v, jdir) < 0 {
        return MV_ERR;
    }
    out::set_writing(true);
    out::set_changed();
    if journal_file_invalidate(v) < 0 {
        // the volume was not marked dirty yet: nothing to recover
        out::set_writing(false);
        end_run_journal(v, true);
        return MV_ERR;
    }
    if vol_set_dirty(v, true) < 0 || disk_sync(&mut v.d) < 0 {
        if !v.was_dirty && !vol_dirty_mark_written(v) {
            // the mark never reached the disk: nothing to recover
            out::set_writing(false);
            end_run_journal(v, true);
            return MV_ERR;
        }
        return journal_abort(v, jdir);
    }
    let r = if on_volume {
        journal_file_setup(v, keep)
    } else {
        MV_OK
    };
    if r == MV_FATAL {
        return journal_fail(v);
    }
    if r < 0 {
        errcode("journal");
        errmsg!("could not set up the recovery journal on the volume\n");
        return journal_abort(v, jdir);
    }
    MV_OK
}

/// `journal_finish`: end a journaled run whose steps are all complete: the
/// journal file removed, the volume marked clean, the journal here
/// deleted; `v.j` becomes None. MV_OK or MV_FATAL (said).
pub fn journal_finish(v: &mut Vol) -> i32 {
    let mut rc = MV_OK;
    // the journal here stops claiming a copy on the drive before that copy
    // goes: cut off after its removal, recovery must still accept it
    if vol_flush(v) < 0
        || disk_sync(&mut v.d) < 0
        || journal_note_disk(v, false) < 0
        || journal_file_remove(v) < 0
        || vol_flush(v) < 0
        || disk_sync(&mut v.d) < 0
        || vol_mark_clean(v, v.was_dirty) < 0
        || disk_sync(&mut v.d) < 0
    {
        errcode("io");
        errmsg!("could not finish writing; {}", needs_recover(&v.d.spec));
        rc = MV_FATAL;
    }
    end_run_journal(v, rc == MV_OK);
    if rc == MV_OK {
        out::set_writing(false);
    }
    rc
}

/// `journal_abort`: something failed or was stopped after journal_start:
/// keep the journal and let recovery undo the run now. MV_ERR, MV_FATAL or
/// MV_UNRECOVERABLE (said).
pub fn journal_abort(v: &mut Vol, jdir: Option<&str>) -> i32 {
    end_run_journal(v, false);
    let r = journal_recover(&mut v.d, jdir, false);
    if r == JR_NEEDS_FSCK {
        return MV_UNRECOVERABLE;
    }
    if r < 0 {
        errcode("io");
        errmsg!("automatic recovery failed; {}", needs_recover(&v.d.spec));
        return MV_FATAL;
    }
    out::set_writing(false);
    MV_ERR
}

/// `journal_fail`: a commit write failed: keep the journal and leave the
/// volume to 'xfdefrag recover'. MV_FATAL (said).
pub fn journal_fail(v: &mut Vol) -> i32 {
    errcode("io");
    errmsg!("failed while committing; {}", needs_recover(&v.d.spec));
    end_run_journal(v, false);
    MV_FATAL
}

/// `journal_maybe_checkpoint`: between steps: once the journal is long
/// enough (or its copy half full), flush the volume and forget the steps
/// logged so far. 0 or -1.
pub fn journal_maybe_checkpoint(v: &mut Vol) -> i32 {
    match &v.j {
        Some(j) if journal_wants_checkpoint(j) => {}
        _ => return 0,
    }
    if vol_flush(v) < 0 || disk_sync(&mut v.d) < 0 {
        return -1;
    }
    journal_checkpoint(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::{disk_open, DISK_RW};
    use crate::vol::Span;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A fresh folder of this test's own.
    fn tmpdir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!(
            "xfd-u3-{}-{}-{}",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn vol() -> Vol {
        let mut v = Vol::new(Disk::default());
        v.fs = FS_EXFAT;
        v.serial = 0x1234_ABCD;
        v.ncl = 1000;
        v.cs = 4096;
        v.heap_off = 0x8000;
        v
    }

    fn span(off: u64, before: &[u8], after: &[u8]) -> Span {
        Span {
            off,
            len: before.len() as u32,
            before: before.to_vec(),
            after: after.to_vec(),
        }
    }

    fn ext(pstart: u32, len: u32) -> Extent {
        Extent {
            lstart: 0,
            pstart,
            len,
        }
    }

    /// An image file of `size` bytes opened for writing.
    fn image(dir: &Path, size: usize, fill: u8) -> Disk {
        let p = dir.join("v.img");
        std::fs::write(&p, vec![fill; size]).unwrap();
        let mut d = Disk::default();
        assert_eq!(disk_open(&mut d, p.to_str().unwrap(), DISK_RW), 0);
        d
    }

    fn header_of(b: &[u8]) -> (Ident, u32, u32) {
        assert!(header_ok(b), "magic and CRC");
        let id = Ident {
            fs: rd32(&b[12..]),
            serial: rd32(&b[16..]),
            ncl: rd32(&b[20..]),
            cs: rd32(&b[24..]),
            heap_off: rd64(&b[28..]),
        };
        (id, rd32(&b[36..]), rd32(&b[40..]))
    }

    fn name(a: i32) -> &'static str {
        [
            "NONE",
            "DISCARD",
            "UNREADABLE",
            "STALE",
            "INCOMPLETE",
            "INCOMPLETE_CLEAN",
            "APPLY_HOST",
            "APPLY_DRIVE",
        ]
        .get(a as usize)
        .copied()
        .unwrap_or("?")
    }

    /// tests/unit/journal_decide.c, case by case: journal_decide is the one
    /// place that says what happens to a volume's journals ('recover' acts
    /// on it, 'check' warns from it), so both always agree.
    #[test]
    fn decide_table_as_the_c_unit_test() {
        let h = JH_FLAG_HAD_DISK;
        let inc = JH_FLAG_INCOMPLETE;
        let f = JFacts::default;
        #[rustfmt::skip]
        let cases: Vec<(i32, bool, JFacts, &str)> = vec![
            // no journal anywhere: nothing to do, dirty or not
            (JD_NONE, false, JFacts { dirty: true, ..f() }, "nothing, dirty"),
            (JD_NONE, false, JFacts { dirty: false, ..f() }, "nothing, clean"),
            // a run that never had a copy on the drive (FAT12, root full): its
            // journal here is applied, also once macOS marked the volume clean
            (JD_APPLY_HOST, false, JFacts { host: true, hgen: 3, dirty: true, ..f() }, "host only, dirty"),
            (JD_APPLY_HOST, false, JFacts { host: true, hgen: 3, dirty: false, ..f() }, "host only, clean"),
            // the run kept a copy on the drive, and it is gone: recovered on
            // another computer. Clean: thrown away. Dirty: written since by a
            // run only that computer can recover: refused
            (JD_DISCARD, false, JFacts { host: true, hflags: h, dirty: false, ..f() }, "copy gone, clean"),
            (JD_STALE, false, JFacts { host: true, hflags: h, dirty: true, ..f() }, "copy gone, dirty"),
            // the drive's copy could not be read: neither refused nor applied
            (JD_UNREADABLE, false, JFacts { host: true, hflags: h, drive_unreadable: true, dirty: true, ..f() }, "unreadable, dirty"),
            (JD_UNREADABLE, false, JFacts { host: true, hflags: h, drive_unreadable: true, dirty: false, ..f() }, "unreadable, clean"),
            // a read error says nothing when the run never kept a copy there
            (JD_APPLY_HOST, false, JFacts { host: true, drive_unreadable: true, dirty: true, ..f() }, "unreadable, never had one"),
            (JD_NONE, false, JFacts { drive_unreadable: true, dirty: true, ..f() }, "unreadable, no host"),
            // only the drive's copy (cut off on another computer): applied
            (JD_APPLY_DRIVE, false, JFacts { drive: true, dgen: 1, dirty: true, ..f() }, "drive only, dirty"),
            (JD_APPLY_DRIVE, false, JFacts { drive: true, dgen: 1, dirty: false, ..f() }, "drive only, clean"),
            // only the drive's copy, missing the last step: dirty needs a
            // repair; clean may have been repaired already
            (JD_INCOMPLETE, false, JFacts { drive: true, dflags: inc, dgen: 1, dirty: true, ..f() }, "incomplete, dirty"),
            (JD_INCOMPLETE_CLEAN, false, JFacts { drive: true, dflags: inc, dgen: 1, dirty: false, ..f() }, "incomplete, clean"),
            // both copies of the same run: the one here, never incomplete
            (JD_APPLY_HOST, false, JFacts { host: true, hgen: 7, hflags: h, drive: true, dgen: 7, dflags: inc, dirty: true, ..f() }, "same run"),
            // the drive one generation ahead: the same run cut off in a checkpoint
            (JD_APPLY_DRIVE, false, JFacts { host: true, hgen: 7, hflags: h, drive: true, dgen: 8, dirty: true, ..f() }, "checkpoint"),
            // any other generation: the journal here is from an older run
            (JD_APPLY_DRIVE, true, JFacts { host: true, hgen: 7, drive: true, dgen: 2, dirty: true, ..f() }, "older host"),
            (JD_INCOMPLETE, true, JFacts { host: true, hgen: 7, drive: true, dgen: 2, dflags: inc, dirty: true, ..f() }, "older host, incomplete"),
            // generations wrap around like the 32-bit counters they are
            (JD_APPLY_DRIVE, false, JFacts { host: true, hgen: 0xFFFF_FFFF, drive: true, dgen: 0, dirty: true, ..f() }, "wraps"),
        ];
        for (want, want_older, facts, what) in cases {
            let mut older = !want_older;
            let got = journal_decide(&facts, &mut older);
            assert!(
                got == want && older == want_older,
                "{what}: got {}{}, want {}{}",
                name(got),
                if older { " (older host)" } else { "" },
                name(want),
                if want_older { " (older host)" } else { "" }
            );
        }
    }

    /// The journal's file name says which volume it is for: a journal must
    /// never be applied to another volume, and v1.3 must find v1.4's.
    #[test]
    fn journal_file_name_as_v13() {
        let mut id = ident_of(&vol());
        assert_eq!(path_in(&id, b"/s"), b"/s/exfat-1234ABCD-1000.journal");
        id.fs = 9;
        id.serial = 0xAB;
        assert_eq!(path_in(&id, b"/s"), b"/s/unknown-000000AB-1000.journal");
        assert_eq!(
            path_for(&id, Some("/x/y")),
            b"/x/y/unknown-000000AB-1000.journal"
        );
    }

    /// SUDO_UID and friends are parsed by strtoul: a value with junk is
    /// refused rather than taken for another user.
    #[test]
    fn strtoul_like_glibc() {
        assert_eq!(strtoul(b"1000"), (1000, true));
        assert_eq!(strtoul(b" +7"), (7, true));
        assert_eq!(strtoul(b"-1"), (u64::MAX, true));
        assert_eq!(strtoul(b"12x"), (12, false));
        assert_eq!(strtoul(b"x"), (0, false));
        assert_eq!(strtoul(b"99999999999999999999999"), (u64::MAX, true));
    }

    /// FAT[1]'s clean bits may be changed by whoever marked the volume
    /// clean: they must not make a step look foreign.
    #[test]
    fn same_sector_ignores_only_the_masked_bits() {
        let a = [0u8, 0x0C, 0];
        let b = [0u8, 0x00, 0];
        assert!(same_sector(&a, &b, 3, 1, 0x0C));
        assert!(!same_sector(&a, &b, 3, 1, 0x04));
        assert!(!same_sector(&a, &b, 3, -1, 0x0C));
    }

    /// The copy on the volume is found by name, in any case, as FAT and
    /// exFAT compare names.
    #[test]
    fn journal_file_name_any_case() {
        let u: Vec<u16> = "xfdefrag.Jnl".encode_utf16().collect();
        assert!(name_is_journal(&u));
        let u: Vec<u16> = "XFDEFRAG.JNK".encode_utf16().collect();
        assert!(!name_is_journal(&u));
    }

    /// What journal_log writes is what recovery reads: every span's before
    /// and after images and the old extents, record by record, and only the
    /// records of the header's generation (a checkpoint forgets the rest).
    #[test]
    fn host_journal_round_trip_and_checkpoint() {
        let dir = tmpdir("host");
        let ds = dir.to_str().unwrap().to_string();
        let mut v = vol();
        v.was_dirty = true;
        assert_eq!(journal_begin(&mut v, Some(&ds)), 0);
        let id = ident_of(&v);
        let path = path_for(&id, Some(&ds));
        let gen = v.j.as_ref().unwrap().gen;
        assert_eq!(v.j.as_ref().unwrap().path.as_bytes(), &path[..]);

        let c1 = Commit {
            s: vec![
                span(0x9000, &[1, 2, 3, 4], &[5, 6, 7, 8]),
                span(0x200, &[9; 512], &[10; 512]),
            ],
        };
        let c2 = Commit::default();
        assert_eq!(
            journal_log(&mut v, &c1, 100, 7, &[ext(40, 3), ext(90, 4)]),
            0
        );
        assert_eq!(journal_log(&mut v, &c2, 0, 0, &[]), 0);

        let b = read_journal(Some(&ds), &path).unwrap();
        let mut flags = 0;
        assert_eq!(check_header(&b, &id, &mut flags), i64::from(gen));
        assert_eq!(flags, JH_FLAG_KEEP_DIRTY);
        // another volume's journal is not this one's
        let mut other = id;
        other.serial ^= 1;
        assert_eq!(check_header(&b, &other, &mut flags), -1);
        let recs = parse_records(&b, gen);
        assert_eq!(recs.len(), 2);
        assert_eq!((recs[0].new_start, recs[0].new_len), (100, 7));
        assert_eq!(recs[0].old, vec![ext(40, 3), ext(90, 4)]);
        assert_eq!(recs[0].s.len(), 2);
        assert_eq!((recs[0].s[0].off, recs[0].s[0].len), (0x9000, 4));
        assert_eq!(
            (recs[0].s[0].before, recs[0].s[0].after),
            (&[1, 2, 3, 4][..], &[5, 6, 7, 8][..])
        );
        assert_eq!(
            (recs[0].s[1].before, recs[0].s[1].after),
            (&[9u8; 512][..], &[10u8; 512][..])
        );
        assert!(recs[1].s.is_empty() && recs[1].old.is_empty());
        // records are numbered from 1
        assert_eq!(rd32(&b[64 + 8..]), 1);
        assert!(parse_records(&b, gen.wrapping_add(1)).is_empty());

        // a record cut short (the move never started) is not replayed
        let mut cut = b.clone();
        cut.extend_from_slice(&b[64..100]);
        assert_eq!(parse_records(&cut, gen).len(), 2);

        // the header says when the run keeps a copy on the volume
        assert_eq!(journal_note_disk(&mut v, true), 0);
        let b = read_journal(Some(&ds), &path).unwrap();
        assert_eq!(header_of(&b).2, JH_FLAG_KEEP_DIRTY | JH_FLAG_HAD_DISK);
        assert_eq!(parse_records(&b, gen).len(), 2);

        // a checkpoint forgets every step so far
        assert_eq!(journal_checkpoint(&mut v), 0);
        let b = read_journal(Some(&ds), &path).unwrap();
        assert_eq!(b.len(), 64);
        assert_eq!(header_of(&b).1, gen.wrapping_add(1));

        let mut j = v.j.take().unwrap();
        journal_end(&mut j, true);
        assert!(!Path::new(std::str::from_utf8(&path).unwrap()).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The copy on the volume holds the same records as the journal here,
    /// until one does not fit: then its header says it is incomplete (so
    /// no other computer applies half a step) and a checkpoint is due.
    #[test]
    fn volume_copy_follows_the_host_until_full() {
        let dir = tmpdir("drive");
        let ds = dir.to_str().unwrap().to_string();
        let mut v = vol();
        v.d = image(&dir, 64 << 10, 0xAA);
        assert_eq!(journal_begin(&mut v, Some(&ds)), 0);
        let id = ident_of(&v);
        let gen = v.j.as_ref().unwrap().gen;
        assert_eq!(
            journal_attach_disk(&mut v, 4096, 1000),
            -1,
            "smaller than JOURNAL_FILE_MIN"
        );
        assert_eq!(journal_attach_disk(&mut v, 4096, 8192), 0);
        assert!(journal_header_at(&mut v.d, 4096));
        assert!(!journal_header_at(&mut v.d, 0));

        let c = Commit {
            s: vec![span(0x200, &[1; 100], &[2; 100])],
        };
        assert_eq!(journal_log(&mut v, &c, 5, 1, &[ext(9, 1)]), 0);
        let host = read_journal(Some(&ds), &path_for(&id, Some(&ds))).unwrap();
        let mut copy = vec![0u8; 8192];
        assert_eq!(disk_read(&mut v.d, 4096, &mut copy), 0);
        let (cid, cgen, cflags) = header_of(&copy);
        assert_eq!((cid, cgen, cflags), (id, gen, 0));
        // the same bytes as the record here, then the wiped rest
        assert_eq!(&copy[64..host.len()], &host[64..]);
        assert!(copy[host.len()..].iter().all(|&x| x == 0));
        assert!(!journal_wants_checkpoint(v.j.as_ref().unwrap()));

        // a step too large for what is left
        let big = Commit {
            s: vec![span(0x200, &[3; 4000], &[4; 4000])],
        };
        assert_eq!(journal_log(&mut v, &big, 6, 1, &[]), 0);
        assert!(v.j.as_ref().unwrap().doverflow);
        assert_eq!(disk_read(&mut v.d, 4096, &mut copy), 0);
        assert_eq!(header_of(&copy).2, JH_FLAG_INCOMPLETE);
        assert_eq!(parse_records(&copy, gen).len(), 1);
        let host = read_journal(Some(&ds), &path_for(&id, Some(&ds))).unwrap();
        assert_eq!(
            parse_records(&host, gen).len(),
            2,
            "the journal here has every step"
        );
        assert!(journal_wants_checkpoint(v.j.as_ref().unwrap()));

        // the checkpoint empties both, the volume's copy first
        assert_eq!(journal_checkpoint(&mut v), 0);
        assert_eq!(disk_read(&mut v.d, 4096, &mut copy), 0);
        assert_eq!(header_of(&copy).1, gen.wrapping_add(1));
        assert_eq!(header_of(&copy).2, 0);
        assert_eq!(v.j.as_ref().unwrap().dused, 64);

        journal_detach_disk(v.j.as_mut().unwrap());
        assert_eq!(v.j.as_ref().unwrap().doff, 0);
        let mut j = v.j.take().unwrap();
        journal_end(&mut j, true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The identity of a journal's header.
    fn ident_in(b: &[u8]) -> Ident {
        Ident {
            fs: rd32(&b[12..]),
            serial: rd32(&b[16..]),
            ncl: rd32(&b[20..]),
            cs: rd32(&b[24..]),
            heap_off: rd64(&b[28..]),
        }
    }

    /// The records of `b` (generation `gen`) as journal_log takes them.
    fn commits(b: &[u8], gen: u32) -> Vec<(Commit, u32, u32, Vec<Extent>)> {
        parse_records(b, gen)
            .into_iter()
            .map(|r| {
                let s = r.s.iter().map(|s| span(s.off, s.before, s.after)).collect();
                (Commit { s }, r.new_start, r.new_len, r.old)
            })
            .collect()
    }

    /// Journals written by the C v1.3 (XFDEFRAG_CRASH_AFTER runs): read and
    /// decided as the C does ('check' warnings, 'recover' steps), and
    /// written again byte for byte (ADR-009: either version recovers the
    /// other's). XFD_U3_CASES: a folder with one folder per case, each with
    /// `host.journal` (the journal here, if any), `drive.jnl` (the bytes of
    /// XFDEFRAG.JNL, if any) and `facts.json` (`dirty`; `warnings` and
    /// `errors`: the codes of 'check --json'; `recover`: the `recover` event
    /// of 'recover -y --json', or null; `recover_msgs`: its warning/error
    /// codes), after `defrag -y --json` with XFDEFRAG_CRASH_AFTER=N (U3
    /// used images with room for the copy on the volume, and variants
    /// without the journal here, marked clean, with the copy's CRC broken,
    /// or with the journal of another run).
    #[test]
    #[ignore = "needs journals made by the C v1.3 (XFD_U3_CASES)"]
    fn reads_decides_and_writes_like_c() {
        let root = std::env::var("XFD_U3_CASES").expect("XFD_U3_CASES");
        let mut n = 0;
        let mut seen = std::collections::BTreeMap::new();
        let mut dirs: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        dirs.sort();
        for d in dirs {
            let what = d.file_name().unwrap().to_string_lossy().to_string();
            let facts: serde_json::Value =
                serde_json::from_slice(&std::fs::read(d.join("facts.json")).unwrap()).unwrap();
            let host = std::fs::read(d.join("host.journal")).ok();
            let drive = std::fs::read(d.join("drive.jnl")).ok();
            let Some(id) = host.as_deref().or(drive.as_deref()).map(ident_in) else {
                assert!(facts["recover"].is_null(), "{what}");
                continue;
            };
            let dirty = facts["dirty"].as_bool().unwrap();
            let mut f = JFacts {
                dirty,
                ..JFacts::default()
            };
            let (mut hflags, mut dflags) = (0, 0);
            let hgen = host
                .as_deref()
                .map_or(-1, |b| check_header(b, &id, &mut hflags));
            let dgen = drive
                .as_deref()
                .map_or(-1, |b| check_header(b, &id, &mut dflags));
            if hgen >= 0 {
                (f.host, f.hgen, f.hflags) = (true, hgen as u32, hflags);
            }
            if dgen >= 0 {
                (f.drive, f.dgen, f.dflags) = (true, dgen as u32, dflags);
            }
            let mut older = false;
            let act = journal_decide(&f, &mut older);
            let apply = act == JD_APPLY_HOST || act == JD_APPLY_DRIVE;
            *seen.entry((name(act), dirty, older)).or_insert(0) += 1;

            // 'check' warns from the same decision (main.c journal_hint, or
            // journal_hint_unreadable when the volume cannot be read)
            let unreadable = !facts["errors"].as_array().unwrap().is_empty();
            let hint = if dirty {
                "interrupted_run"
            } else {
                "interrupted_clean"
            };
            let want: Vec<&str> = match act {
                _ if unreadable => {
                    if apply {
                        vec![hint]
                    } else {
                        vec![]
                    }
                }
                JD_APPLY_HOST | JD_APPLY_DRIVE => vec![hint],
                JD_UNREADABLE if dirty => vec![hint],
                JD_STALE => vec!["inconsistent"],
                JD_INCOMPLETE => vec!["journal"],
                _ => vec![],
            };
            let got: Vec<&str> = facts["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_str().unwrap())
                .filter(|c| {
                    [
                        "interrupted_run",
                        "interrupted_clean",
                        "inconsistent",
                        "journal",
                    ]
                    .contains(c)
                })
                .collect();
            assert_eq!(got, want, "{what}: check warnings for {}", name(act));

            // 'recover' applies the journal decided, with as many steps
            let chosen = if act == JD_APPLY_HOST {
                (&host, hgen)
            } else {
                (&drive, dgen)
            };
            if apply {
                let steps = parse_records(chosen.0.as_deref().unwrap(), chosen.1 as u32).len();
                assert_eq!(
                    facts["recover"]["steps"].as_u64(),
                    Some(steps as u64),
                    "{what}: steps"
                );
            } else {
                assert!(
                    facts["recover"].is_null(),
                    "{what}: recover acted on {}",
                    name(act)
                );
            }

            // the journal here from an older run: 'recover' said so (its
            // only warning in these cases)
            let rmsgs = facts["recover_msgs"].as_array().unwrap();
            if apply {
                assert_eq!(
                    rmsgs.iter().any(|c| c == "warning"),
                    older,
                    "{what}: older host"
                );
            }

            // the journal here, written again by journal_log
            let tmp = tmpdir("c");
            if let (Some(b), true) = (&host, f.host) {
                let mut v = Vol::new(Disk::default());
                (v.fs, v.serial, v.ncl, v.cs, v.heap_off) =
                    (id.fs as i32, id.serial, id.ncl, id.cs, id.heap_off);
                v.was_dirty = hflags & JH_FLAG_KEEP_DIRTY != 0;
                let p = tmp.join("h");
                std::fs::write(&p, encode_header(&id, f.hgen, hflags)).unwrap();
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&p)
                    .unwrap();
                let first = if b.len() > 72 { rd32(&b[72..]) } else { 1 };
                v.j = Some(Journal {
                    fd: Some(file.into()),
                    gen: f.hgen,
                    seq: first.wrapping_sub(1),
                    ..Journal::default()
                });
                for (c, s, l, old) in commits(b, f.hgen) {
                    assert_eq!(journal_log(&mut v, &c, s, l, &old), 0);
                }
                assert!(
                    std::fs::read(&p).unwrap() == *b,
                    "{what}: host journal bytes"
                );
                n += 1;
            }
            // the copy on the drive, written again by attach + journal_log
            if let (Some(b), true) = (&drive, f.drive) {
                let mut v = Vol::new(image(&tmp, 4096 + b.len(), 0x55));
                (v.fs, v.serial, v.ncl, v.cs, v.heap_off) =
                    (id.fs as i32, id.serial, id.ncl, id.cs, id.heap_off);
                v.was_dirty = dflags & JH_FLAG_KEEP_DIRTY != 0;
                let p = tmp.join("d");
                let file = std::fs::File::create(&p).unwrap();
                v.j = Some(Journal {
                    fd: Some(file.into()),
                    gen: f.dgen,
                    ..Journal::default()
                });
                assert_eq!(journal_attach_disk(&mut v, 4096, b.len() as u32), 0);
                // its records; one more from the journal here when the copy
                // ran out of room (a cut can also come before a record
                // reaches the drive: the journal here then has one more)
                let mut recs = commits(b, f.dgen);
                if dflags & JH_FLAG_INCOMPLETE != 0 && f.host && f.hgen == f.dgen {
                    recs = commits(host.as_deref().unwrap(), f.hgen);
                    recs.truncate(parse_records(b, f.dgen).len() + 1);
                }
                let first = if b.len() > 72 { rd32(&b[72..]) } else { 1 };
                v.j.as_mut().unwrap().seq = first.wrapping_sub(1);
                for (c, s, l, old) in recs {
                    assert_eq!(journal_log(&mut v, &c, s, l, &old), 0);
                }
                let used = v.j.as_ref().unwrap().dused as usize;
                let mut copy = vec![0u8; used];
                assert_eq!(disk_read(&mut v.d, 4096, &mut copy), 0);
                assert!(copy[..] == b[..used], "{what}: drive copy bytes");
                n += 1;
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }
        assert!(n > 0, "no journals in {root}");
        eprintln!("{n} journals written again byte for byte; decisions (act, dirty, older host): {seen:?}");
    }
}
