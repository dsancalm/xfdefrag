//! disk.c: device and image access.
//!
//! All filesystem I/O goes through `disk_read`/`disk_write`, which take
//! offsets relative to the start of the filesystem (`base`) and handle
//! alignment to the device block size. OS-specific parts are in `plat`.
//!
//! The engine never unmounts (ADR-003): a mounted volume opened for writing
//! is refused with `mounted`, as the C CLI does with `--fd`.

use std::ffi::CString;
use std::fs::{File, Metadata};
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt};
use std::os::unix::io::{AsRawFd, FromRawFd};

use crate::out::{self, errcode};
use crate::plat;
use crate::util::{human_size, rd32, rd64, strerror, AlignedBuf};
use crate::vol::{
    vol_probe, vol_probe_bytes, FS_EXFAT, FS_FAT12, FS_FAT16, FS_FAT32, FS_NTFS, FS_UNKNOWN,
};
use crate::{errmsg, vmsg, warnmsg};

/// Opened for reading only.
pub const DISK_RO: i32 = 0;
/// Opened for reading and writing.
pub const DISK_RW: i32 = 1;

/// What the drive is made of (event info); SOLID only when sure.
pub const MEDIA_UNKNOWN: i32 = 0;
pub const MEDIA_HDD: i32 = 1;
pub const MEDIA_SOLID: i32 = 2;

/// `disk_t`: an open device or image. Offsets of the I/O functions are
/// relative to the filesystem (`base`).
#[derive(Debug)]
pub struct Disk {
    /// The open device or image.
    pub fd: Option<File>,
    /// What the user typed.
    pub spec: String,
    /// What was opened (raw device on macOS).
    pub path: String,
    /// macOS BSD name (disk4s1) or "".
    pub bsd: String,
    /// Where it was mounted when the run started, or "".
    pub mountpoint: String,
    /// Block or character device.
    pub is_dev: bool,
    /// macOS: a whole disk (disk4, not disk4s1).
    pub whole: bool,
    pub writable: bool,
    /// Writes are silently dropped.
    pub dry_run: bool,
    /// Byte offset of the filesystem.
    pub base: u64,
    /// The filesystem disk_select_partition found there (FS_*).
    pub fs: i32,
    /// Size of the device/file in bytes (0: unknown).
    pub size: u64,
    /// Device logical block size (I/O alignment).
    pub blksz: u32,
    /// Testing: simulate power loss after N writes (-1: off).
    crash_after: i64,
    nwrites: i64,
    /// Testing: tear the crashing write.
    crash_torn: bool,
    /// Testing: data read back differs from what was written.
    corrupt_readback: bool,
    /// Testing: a read starting at this byte fails; -1 = none.
    pub(crate) fail_read_at: i64,
    /// Testing: a write starting at this byte fails; -1 = none.
    fail_write_at: i64,
    /// A stop interrupts the reads. It is set only while the volume is read for
    /// the first time and nothing has been written (open_first in commands.rs).
    pub stoppable: bool,
    /// A stop interrupted a read, which failed without a message.
    pub cut: bool,
    bounce: AlignedBuf,
}

impl Default for Disk {
    /// A closed disk, as `disk_open` starts it.
    fn default() -> Disk {
        Disk {
            fd: None,
            spec: String::new(),
            path: String::new(),
            bsd: String::new(),
            mountpoint: String::new(),
            is_dev: false,
            whole: false,
            writable: false,
            dry_run: false,
            base: 0,
            fs: FS_UNKNOWN,
            size: 0,
            blksz: 512,
            crash_after: -1,
            nwrites: 0,
            crash_torn: false,
            corrupt_readback: false,
            fail_read_at: -1,
            fail_write_at: -1,
            stoppable: false,
            cut: false,
            bounce: AlignedBuf::default(),
        }
    }
}

/// `atoll`: leading blanks, a sign, digits; stops at the first other
/// character; 0 if none (saturating like glibc's strtoll).
fn atoll(s: &str) -> i64 {
    let b = s
        .trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r'])
        .as_bytes();
    let (neg, digits) = match b.first() {
        Some(b'-') => (true, &b[1..]),
        Some(b'+') => (false, &b[1..]),
        _ => (false, b),
    };
    let mut v: i64 = 0;
    for &c in digits.iter().take_while(|c| c.is_ascii_digit()) {
        let d = i64::from(c - b'0');
        v = if neg {
            v.saturating_mul(10).saturating_sub(d)
        } else {
            v.saturating_mul(10).saturating_add(d)
        };
    }
    v
}

/// A testing variable, when set and not empty.
fn test_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.is_empty())
}

fn errno_of(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(libc::EIO)
}

/// Two runs at once on one image would undo each other's moves, so a run that
/// writes keeps the others out (EBUSY). A device is opened exclusively instead
/// (plat_open, or the app). On a file system without locks, the image is not
/// locked.
fn lock_image(d: &Disk, f: File, mode: i32) -> std::io::Result<File> {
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
fn adopt_fd(d: &Disk, st: &Metadata, mode: i32) -> Option<File> {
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
    let same = if d.is_dev {
        (fmt == libc::S_IFBLK || fmt == libc::S_IFCHR) && fs.st_rdev as u64 == st.rdev()
    } else {
        fmt == libc::S_IFREG && fs.st_dev as u64 == st.dev() && fs.st_ino as u64 == st.ino()
    };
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

/// The testing hooks (ADR-008) that `env` (the environment) sets, reported as
/// warnings.
fn test_hooks(d: &mut Disk, env: impl Fn(&str) -> Option<std::ffi::OsString>) {
    // set and not empty, as test_env
    let var = |n: &str| {
        env(n)
            .and_then(|s| s.into_string().ok())
            .filter(|s| !s.is_empty())
    };
    if let Some(ca) = var("XFDEFRAG_CRASH_AFTER") {
        d.crash_after = atoll(&ca);
        d.crash_torn = env("XFDEFRAG_CRASH_TORN").is_some();
        warnmsg!(
            "XFDEFRAG_CRASH_AFTER is set: this run will stop after {} writes (testing only)\n",
            d.crash_after
        );
    }
    if let Some(fr) = var("XFDEFRAG_FAIL_READ_AT") {
        d.fail_read_at = atoll(&fr);
        warnmsg!(
            "XFDEFRAG_FAIL_READ_AT is set: a read starting at byte {} of the device will fail \
             (testing only)\n",
            d.fail_read_at
        );
    }
    if let Some(fw) = var("XFDEFRAG_FAIL_WRITE_AT") {
        d.fail_write_at = atoll(&fw);
        warnmsg!(
            "XFDEFRAG_FAIL_WRITE_AT is set: a write starting at byte {} of the device will \
             fail (testing only)\n",
            d.fail_write_at
        );
    }
    if var("XFDEFRAG_CORRUPT_READBACK").is_some() {
        d.corrupt_readback = true;
        warnmsg!(
            "XFDEFRAG_CORRUPT_READBACK is set: data read back to verify it will differ \
             (testing only)\n"
        );
    }
}

/// `disk_open`: open the device or image `spec` (DISK_RO/DISK_RW), with the
/// testing hooks of the environment (ADR-008). 0, or -1 (reported).
pub fn disk_open(d: &mut Disk, spec: &str, mode: i32) -> i32 {
    *d = Disk::default();
    d.spec = spec.to_string();
    d.path = spec.to_string();
    d.writable = mode == DISK_RW;

    test_hooks(d, |n| std::env::var_os(n));

    plat::plat_resolve(d);
    let st = match std::fs::metadata(&d.path) {
        Ok(st) => st,
        Err(e) => {
            let e = errno_of(&e);
            errcode(if e == libc::ENOENT || e == libc::ENOTDIR {
                "not_found"
            } else if e == libc::EACCES || e == libc::EPERM {
                "permission"
            } else {
                "io"
            });
            errmsg!("{}: {}\n", d.spec, strerror(e));
            return -1;
        }
    };
    let ft = st.file_type();
    d.is_dev = ft.is_block_device() || ft.is_char_device();
    if !d.is_dev && !ft.is_file() {
        errcode("not_device");
        errmsg!("{}: not a device or image file\n", d.spec);
        return -1;
    }

    // image files too: check and dry runs read a mounted one live, as a device
    let mut mnt = String::new();
    let mounted = plat::plat_mountpoint(d, &mut mnt);
    d.mountpoint = mnt;
    if mounted < 0 && mode == DISK_RW {
        // macOS: 'hdiutil info' failed
        errcode("io");
        errmsg!(
            "cannot tell whether {} is attached (hdiutil info failed); detach it in Finder or \
             try again\n",
            d.spec
        );
        return -1;
    }
    if mounted != 0 && mode == DISK_RW {
        errcode("mounted");
        errmsg!(
            "{} is mounted at {}; unmount it first\n",
            d.spec,
            d.mountpoint
        );
        return -1;
    }

    if out::fd() >= 0 {
        match adopt_fd(d, &st, mode) {
            Some(f) => d.fd = Some(f),
            None => return -1,
        }
    } else {
        match plat::plat_open(d, mode).and_then(|f| lock_image(d, f, mode)) {
            Ok(f) => d.fd = Some(f),
            Err(e) => {
                let e = errno_of(&e);
                errcode(if e == libc::EACCES || e == libc::EPERM {
                    "permission"
                } else if e == libc::EBUSY {
                    "busy"
                } else if e == libc::EROFS {
                    "read_only"
                } else {
                    "io"
                });
                errmsg!("cannot open {}: {}\n", d.path, strerror(e));
                if (e == libc::EACCES || e == libc::EPERM) && d.is_dev {
                    out::log(&format!("       {}\n", plat::plat_access_hint()));
                }
                if e == libc::EBUSY {
                    out::log("       The device is in use (mounted?).\n");
                }
                return -1;
            }
        }
    }

    if d.is_dev {
        if mode == DISK_RW && d.fd.as_ref().is_some_and(plat::plat_read_only) {
            errcode("read_only");
            errmsg!("{} is write-protected\n", d.path);
            return -1;
        }
        plat::plat_geometry(d);
        if d.size == 0 {
            // lseek(fd, 0, SEEK_END): a device whose size the ioctls did not give
            if let Some(f) = d.fd.as_ref() {
                use std::io::{Seek, SeekFrom};
                let mut fr: &File = f;
                if let Ok(e) = fr.seek(SeekFrom::End(0)) {
                    if e > 0 {
                        d.size = e;
                    }
                }
            }
        }
    } else {
        d.size = st.size();
    }
    if d.blksz < 512 || d.blksz > 65536 || (d.blksz & (d.blksz - 1)) != 0 {
        d.blksz = 512;
    }
    0
}

/// `disk_close`: release the device (the rest of `d` stays as it was).
pub fn disk_close(d: &mut Disk) {
    d.fd = None;
    d.bounce = AlignedBuf::default();
}

/// `media_name`: "unknown", "hdd", "solid".
pub fn media_name(media: i32) -> &'static str {
    match media {
        MEDIA_HDD => "hdd",
        MEDIA_SOLID => "solid",
        _ => "unknown",
    }
}

/// `disk_media`: MEDIA_*: is the drive one with moving heads? Testing:
/// XFDEFRAG_MEDIA=hdd|solid|unknown decides.
pub fn disk_media(d: &Disk) -> i32 {
    if let Some(e) = test_env("XFDEFRAG_MEDIA") {
        return match e.as_str() {
            "hdd" => MEDIA_HDD,
            "solid" => MEDIA_SOLID,
            _ => MEDIA_UNKNOWN,
        };
    }
    plat::plat_media(d)
}

// ------------------------------------------------------------------
// I/O
// ------------------------------------------------------------------

/// pread until `buf` is full (EINTR retried); hitting the end is EIO, as
/// the C (std's end-of-file error carries no errno).
fn full_pread(f: &File, buf: &mut [u8], off: u64) -> Result<(), i32> {
    #[cfg(test)]
    out::note_read(buf.len());
    f.read_exact_at(buf, off).map_err(|e| errno_of(&e))
}

/// pwrite all of `buf` (EINTR retried); a write of 0 bytes is EIO.
fn full_pwrite(f: &File, buf: &[u8], off: u64) -> Result<(), i32> {
    f.write_all_at(buf, off).map_err(|e| errno_of(&e))
}

/// The bounce buffer, at least `n` bytes (page aligned).
fn bounce(b: &mut AlignedBuf, n: usize) -> &mut [u8] {
    if b.as_slice().len() < n {
        *b = AlignedBuf::new(n);
    }
    &mut b.as_mut_slice()[..n]
}

/// The device offset of [off, off+len), None if it leaves the device
/// (abs < off: it wrapped).
fn abs_in_range(d: &Disk, off: u64, len: usize) -> Option<u64> {
    let abs = d.base.wrapping_add(off);
    let len = len as u64;
    if abs < off || (d.size != 0 && (abs > d.size || len > d.size - abs)) {
        None
    } else {
        Some(abs)
    }
}

/// How much is read between two checks of the stop, while it applies. It takes
/// well under a second, also on a USB 2.0 port.
const READ_PART: usize = 1 << 20;

/// disk_read without reporting anything: Ok, or Err((-1 = read error or
/// -2 = beyond the end of the device, errno)).
fn read_quiet(d: &mut Disk, off: u64, buf: &mut [u8]) -> Result<(), (i32, i32)> {
    if buf.is_empty() {
        return Ok(());
    }
    let Some(abs) = abs_in_range(d, off, buf.len()) else {
        return Err((-2, libc::EIO));
    };
    if d.fail_read_at >= 0 && abs == d.fail_read_at as u64 {
        return Err((-1, libc::EIO)); // simulated bad sector (testing)
    }
    // a closed disk: EBADF, as C's pread on fd -1
    let f = d.fd.as_ref().ok_or((-1, libc::EBADF))?;
    let bs = u64::from(d.blksz);
    let len = buf.len() as u64;
    if abs.is_multiple_of(bs) && len.is_multiple_of(bs) {
        let part = if d.stoppable { READ_PART } else { buf.len() };
        for (i, b) in buf.chunks_mut(part).enumerate() {
            d.cut = d.stoppable && out::stopped();
            if d.cut {
                return Err((-1, libc::ECANCELED));
            }
            full_pread(f, b, abs + (i * part) as u64).map_err(|e| (-1, e))?;
        }
        Ok(())
    } else {
        let a0 = abs / bs * bs;
        let a1 = (abs + len).div_ceil(bs) * bs;
        let b = bounce(&mut d.bounce, (a1 - a0) as usize);
        full_pread(f, b, a0).map_err(|e| (-1, e))?;
        let s = (abs - a0) as usize;
        buf.copy_from_slice(&b[s..s + buf.len()]);
        Ok(())
    }
}

/// Whether the system can be writing on the volume now: it is mounted, and not
/// read-only, which is how macOS always mounts NTFS.
pub fn disk_in_use(d: &Disk) -> bool {
    let Ok(at) = CString::new(d.mountpoint.as_str()) else {
        return true;
    };
    // SAFETY: an all-zero statvfs is a valid value for statvfs to overwrite.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `at` is NUL-terminated and `s` a statvfs to fill.
    let known = !at.is_empty() && unsafe { libc::statvfs(at.as_ptr(), &mut s) } == 0;
    !at.is_empty() && !(known && s.f_flag & libc::ST_RDONLY != 0)
}

/// `disk_read_quiet`: as disk_read without a message; Err(errno).
pub fn disk_read_quiet(d: &mut Disk, off: u64, buf: &mut [u8]) -> Result<(), i32> {
    read_quiet(d, off, buf).map_err(|(_, e)| e)
}

/// `disk_read`: read `buf.len()` bytes at filesystem offset `off`. 0, or -1
/// (reported, code "io"; not if a stop cut it).
pub fn disk_read(d: &mut Disk, off: u64, buf: &mut [u8]) -> i32 {
    match read_quiet(d, off, buf) {
        Ok(()) => 0,
        Err(_) if d.cut => -1,
        Err((r, e)) => {
            let abs = d.base.wrapping_add(off);
            errcode("io");
            if r == -2 {
                errmsg!("read beyond end of device (offset {})\n", abs);
            } else {
                errmsg!("read error at offset {}: {}\n", abs, strerror(e));
            }
            -1
        }
    }
}

/// A write of this size or larger returns when it has left the system's cache.
/// This way the bytes reported as written really are, the speed is the drive's,
/// and Stop does not wait for hundreds of MB to be flushed (ADR-024).
const WRITE_OUT: u64 = 1 << 20;

/// As read_quiet: -2 = beyond the end of the device, -3 = opened
/// read-only (a bug), -1 = errno.
fn write_quiet(d: &mut Disk, off: u64, buf: &[u8]) -> Result<(), (i32, i32)> {
    if buf.is_empty() || d.dry_run {
        return Ok(());
    }
    if !d.writable {
        return Err((-3, libc::EROFS));
    }
    let Some(abs) = abs_in_range(d, off, buf.len()) else {
        return Err((-2, libc::EIO));
    };
    let bs = u64::from(d.blksz);
    let len = buf.len() as u64;

    if d.crash_after >= 0 {
        d.nwrites += 1;
        if d.nwrites > d.crash_after {
            // Simulated power loss for crash-recovery testing.
            if let Some(f) = d.fd.as_ref() {
                if d.crash_torn && len > bs && abs.is_multiple_of(bs) {
                    let _ = full_pwrite(f, &buf[..d.blksz as usize], abs);
                }
                // SAFETY: fsync(2) itself (std's sync_all is F_FULLFSYNC on
                // macOS) on a descriptor this File owns.
                unsafe { libc::fsync(f.as_raw_fd()) };
            }
            out::log(&format!(
                "\n[test] simulated crash after {} writes\n",
                d.crash_after
            ));
            // ADR-014: _exit, as the C: no atexit handlers, no flushing
            // SAFETY: _exit ends the process at once; nothing runs after it.
            unsafe { libc::_exit(99) };
        }
    }
    if d.fail_write_at >= 0 && abs == d.fail_write_at as u64 {
        return Err((-1, libc::EIO)); // simulated bad sector (testing)
    }

    let f = d.fd.as_ref().ok_or((-1, libc::EBADF))?;
    if abs.is_multiple_of(bs) && len.is_multiple_of(bs) {
        full_pwrite(f, buf, abs).map_err(|e| (-1, e))?;
        if len >= WRITE_OUT {
            plat::plat_write_out(f, abs, len).map_err(|e| (-1, errno_of(&e)))?;
        }
        Ok(())
    } else {
        let a0 = abs / bs * bs;
        let a1 = (abs + len).div_ceil(bs) * bs;
        let b = bounce(&mut d.bounce, (a1 - a0) as usize);
        full_pread(f, b, a0).map_err(|e| (-1, e))?;
        let s = (abs - a0) as usize;
        b[s..s + buf.len()].copy_from_slice(buf);
        full_pwrite(f, b, a0).map_err(|e| (-1, e))
    }
}

/// `disk_write_quiet`: as disk_write without a message; Err(errno).
pub fn disk_write_quiet(d: &mut Disk, off: u64, buf: &[u8]) -> Result<(), i32> {
    write_quiet(d, off, buf).map_err(|(_, e)| e)
}

/// `disk_write`: write `buf` at filesystem offset `off` (nothing in a dry
/// run). 0, or -1 (reported, code "io").
pub fn disk_write(d: &mut Disk, off: u64, buf: &[u8]) -> i32 {
    match write_quiet(d, off, buf) {
        Ok(()) => 0,
        Err((r, e)) => {
            let abs = d.base.wrapping_add(off);
            if r == -3 {
                errmsg!("internal: write to read-only device\n");
            } else {
                errcode("io");
                if r == -2 {
                    errmsg!("write beyond end of device (offset {})\n", abs);
                } else {
                    errmsg!("write error at offset {}: {}\n", abs, strerror(e));
                }
            }
            -1
        }
    }
}

/// `disk_sync`: write barrier: everything written so far is on stable
/// storage. 0, or -1 (reported, code "io").
pub fn disk_sync(d: &mut Disk) -> i32 {
    if d.dry_run || !d.writable {
        return 0;
    }
    if let Err(e) = plat::plat_sync(d) {
        errcode("io");
        errmsg!("flushing {} failed: {}\n", d.path, strerror(errno_of(&e)));
        return -1;
    }
    0
}

/// `disk_drop_cache`: make sure a later read of [off, off+len) comes from
/// the media (verification). Testing (XFDEFRAG_CORRUPT_READBACK): the
/// first byte there is flipped on the media, a drive that did not keep it.
pub fn disk_drop_cache(d: &mut Disk, off: u64, len: u64) {
    if d.corrupt_readback && len != 0 && !d.dry_run {
        let bs = u64::from(d.blksz);
        let abs = d.base.wrapping_add(off);
        let a0 = abs / bs * bs;
        if let Some(f) = d.fd.as_ref() {
            let b = bounce(&mut d.bounce, d.blksz as usize);
            if full_pread(f, b, a0).is_ok() {
                b[(abs - a0) as usize] ^= 0xFF;
                let _ = full_pwrite(f, b, a0);
            }
        }
    }
    plat::plat_drop_cache(d, off, len);
}

// ------------------------------------------------------------------
// Partition tables
// ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct Part {
    no: i32,
    off: u64,
    size: u64,
    fs: i32,
    /// errno of a failed read of its boot sector, else 0
    err: i32,
    /// EFI system partition: FAT, but never what the user means
    esp: bool,
}

/// C12A7328-F81F-11D2-BA4B-00A0C93EC93B as stored on disk
const ESP_GUID: [u8; 16] = [
    0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B,
];

/// Quiet: a read error sets *ioerr (if not yet set) to its errno, so that
/// the caller reports an unreadable drive as such, not as "not FAT". Reads
/// beyond the end (a table pointing past it) are not read errors.
fn read_abs(d: &mut Disk, abs: u64, buf: &mut [u8], ioerr: &mut i32) -> i32 {
    let save = d.base;
    d.base = 0;
    let r = read_quiet(d, abs, buf);
    d.base = save;
    match r {
        Ok(()) => 0,
        Err((code, e)) => {
            if code == -1 && *ioerr == 0 {
                *ioerr = e;
            }
            -1
        }
    }
}

/// The filesystem at `off` and the size its boot sector claims (0 if none).
fn probe_at(d: &mut Disk, off: u64, ioerr: &mut i32) -> (i32, u64) {
    let mut b = AlignedBuf::new(4096);
    if (d.size == 0 || (off <= d.size && d.size - off >= 4096))
        && read_abs(d, off, b.as_mut_slice(), ioerr) == 0
    {
        let fs = vol_probe(b.as_slice());
        if fs != FS_UNKNOWN {
            return (fs, vol_probe_bytes(b.as_slice(), fs));
        }
    }
    (FS_UNKNOWN, 0)
}

/// Does MBR entry (lba, cnt), read with `sc`-byte LBAs, hold the
/// filesystem `fs` of `vbytes` bytes found at its start, all inside the
/// image file?
fn mbr_entry_fits(d: &Disk, lba: u64, cnt: u64, sc: u64, fs: i32, vbytes: u64) -> bool {
    // u64 as in C: lba and cnt are 32-bit, sc at most 4096, so no overflow
    fs != FS_UNKNOWN && (lba + cnt) * sc <= d.size && vbytes <= cnt * sc
}

/// An MBR partition type that holds FAT, exFAT or NTFS (0x07: exFAT or NTFS).
fn mbr_fat_type(t: u8) -> bool {
    matches!(t, 0x01 | 0x04 | 0x06 | 0x07 | 0x0B | 0x0C | 0x0E | 0xEF)
}

/// An inclusive LBA range in bytes, without wrapping (partition tables are
/// untrusted), inside the device when its size is known: (offset, size).
fn lba_range(d: &Disk, first: u64, last: u64, lb: u32) -> Option<(u64, u64)> {
    let lb = u64::from(lb);
    if lb == 0 || last < first {
        return None;
    }
    let start = first.checked_mul(lb)?;
    let bytes = (last - first).checked_add(1)?.checked_mul(lb)?;
    start.checked_add(bytes)?;
    if d.size != 0 && (start > d.size || bytes > d.size - start) {
        return None;
    }
    Some((start, bytes))
}

/// The partitions (at most 128). `ioerr`: a failed read of the table
/// itself; each entry's own read error is in its `err`. `ext`: an MBR
/// extended partition was skipped.
fn collect_partitions(d: &mut Disk, ioerr: &mut i32, ext: &mut bool) -> Vec<Part> {
    const MAX: usize = 128;
    let mut sb = AlignedBuf::new(4096);
    let mut p: Vec<Part> = Vec::new();
    if read_abs(d, 0, sb.as_mut_slice(), ioerr) < 0 {
        return p;
    }
    let s = sb.as_slice();
    if s[510] != 0x55 || s[511] != 0xAA {
        return p;
    }
    let gpt = (0..4).any(|i| s[446 + 16 * i + 4] == 0xEE);
    if !gpt {
        let mut vb512 = [0u64; 4];
        for i in 0..4 {
            let e = &s[446 + 16 * i..446 + 16 * i + 16];
            let lba = rd32(&e[8..]);
            let cnt = rd32(&e[12..]);
            if e[4] == 0 || lba == 0 || cnt == 0 {
                continue;
            }
            if e[4] == 0x05 || e[4] == 0x0F || e[4] == 0x85 {
                *ext = true; // extended partitions are not supported
                continue;
            }
            let n = p.len();
            // LBAs count the drive's logical sectors (4096 bytes on 4Kn)
            let mut part = Part {
                no: i as i32 + 1,
                off: u64::from(lba) * u64::from(d.blksz),
                size: u64::from(cnt) * u64::from(d.blksz),
                fs: FS_UNKNOWN,
                err: 0,
                esp: e[4] == 0xEF,
            };
            (part.fs, vb512[n]) = probe_at(d, part.off, &mut part.err);
            p.push(part);
        }
        // An image file of a 4Kn drive (its block size is not known): use
        // 4096-byte LBAs for the whole table when more entries hold a
        // FAT/exFAT/NTFS filesystem that fits them (and the file) at 4096 than
        // at 512, or when no entry holds one at 512 and some entry does at
        // 4096. On a tie the entries' types decide: the scale at which more
        // of the fitting entries have a FAT/exFAT/NTFS type wins, else 512 stays.
        if !d.is_dev && d.blksz == 512 {
            let n = p.len();
            let mut fs4k = [FS_UNKNOWN; 4];
            let mut err4k = [0i32; 4];
            let (mut fit512, mut fit4k, mut typed512, mut typed4k) = (0, 0, 0, 0);
            let (mut any512, mut any4k) = (false, false);
            for i in 0..n {
                let k = (p[i].no - 1) as usize;
                let e = &s[446 + 16 * k..446 + 16 * k + 16];
                let lba = u64::from(rd32(&e[8..]));
                let cnt = u64::from(rd32(&e[12..]));
                let (fs, vb4k) = probe_at(d, lba * 4096, &mut err4k[i]);
                fs4k[i] = fs;
                any512 |= p[i].fs != FS_UNKNOWN;
                any4k |= fs4k[i] != FS_UNKNOWN;
                let f512 = mbr_entry_fits(d, lba, cnt, 512, p[i].fs, vb512[i]);
                let f4k = mbr_entry_fits(d, lba, cnt, 4096, fs4k[i], vb4k);
                fit512 += i32::from(f512);
                fit4k += i32::from(f4k);
                typed512 += i32::from(f512 && mbr_fat_type(e[4]));
                typed4k += i32::from(f4k && mbr_fat_type(e[4]));
            }
            let use4k =
                fit4k > fit512 || (fit4k == fit512 && typed4k > typed512) || (!any512 && any4k);
            if use4k {
                for i in 0..n {
                    let k = (p[i].no - 1) as usize;
                    let e = &s[446 + 16 * k..446 + 16 * k + 16];
                    p[i].off = u64::from(rd32(&e[8..])) * 4096;
                    p[i].size = u64::from(rd32(&e[12..])) * 4096;
                    p[i].fs = fs4k[i];
                    p[i].err = err4k[i];
                }
            }
        }
        return p;
    }
    // GPT: the header is in LBA 1; try 512 and 4096 byte sectors.
    for lb in [512u32, 4096] {
        if !p.is_empty() {
            break;
        }
        if read_abs(d, u64::from(lb), sb.as_mut_slice(), ioerr) < 0 {
            continue;
        }
        let h = sb.as_slice();
        if &h[..8] != b"EFI PART" {
            continue;
        }
        let hsz = rd32(&h[12..]);
        let current = rd64(&h[24..]);
        let first_usable = rd64(&h[40..]);
        let last_usable = rd64(&h[48..]);
        let elba = rd64(&h[72..]);
        let ecnt = rd32(&h[80..]);
        let esz = rd32(&h[84..]);
        if hsz < 92
            || hsz > lb
            || current != 1
            || lba_range(d, first_usable, last_usable, lb).is_none()
            || !(128..=4096).contains(&esz)
            || (esz & 7) != 0
            || ecnt == 0
            || ecnt > 1024
        {
            continue;
        }
        let bytes = u64::from(ecnt) * u64::from(esz);
        let abytes = bytes.div_ceil(4096) * 4096;
        // The primary partition array must not be in the protective MBR or
        // GPT header, nor wrap back into the image (a corrupt LBA). Like
        // Linux, its place relative to the usable range is not checked.
        let Some(table_off) = elba.checked_mul(u64::from(lb)) else {
            continue;
        };
        if elba <= 1
            || table_off.checked_add(abytes).is_none()
            || (d.size != 0 && (table_off > d.size || abytes > d.size - table_off))
        {
            continue;
        }
        let mut tab = AlignedBuf::new(abytes as usize);
        if read_abs(d, table_off, tab.as_mut_slice(), ioerr) == 0 {
            let tab = tab.as_slice();
            for i in 0..ecnt as usize {
                if p.len() >= MAX {
                    break;
                }
                let e = &tab[i * esz as usize..];
                if e[..16].iter().all(|&b| b == 0) {
                    continue;
                }
                let first = rd64(&e[32..]);
                let last = rd64(&e[40..]);
                // Like Linux, an entry outside the usable range is kept as
                // long as it is inside the device.
                let Some((off, size)) = lba_range(d, first, last, lb) else {
                    continue;
                };
                let mut part = Part {
                    no: i as i32 + 1,
                    off,
                    size,
                    fs: FS_UNKNOWN,
                    err: 0,
                    esp: e[..16] == ESP_GUID,
                };
                part.fs = probe_at(d, part.off, &mut part.err).0;
                p.push(part);
            }
        }
    }
    p
}

/// Whether sector 0 has a partition table, whatever the partitions hold. In an
/// NTFS boot sector there may be code or text in its place.
fn has_table(d: &mut Disk) -> bool {
    let mut b = AlignedBuf::new(4096);
    if read_abs(d, 0, b.as_mut_slice(), &mut 0) < 0 {
        return false;
    }
    let states = [446, 462, 478, 494].map(|at| b.as_slice()[at]);
    let mut ext = false;
    let parts = collect_partitions(d, &mut 0, &mut ext);
    let inside = |p: &Part| p.off.saturating_add(p.size) <= d.size;
    states.iter().all(|s| matches!(s, 0 | 0x80)) && (ext || parts.iter().any(inside))
}

fn fs_name(fs: i32) -> &'static str {
    match fs {
        FS_FAT12 => "FAT12",
        FS_FAT16 => "FAT16",
        FS_FAT32 => "FAT32",
        FS_EXFAT => "exFAT",
        FS_NTFS => "NTFS",
        _ => "other",
    }
}

/// `disk_select_partition`: find the FAT/exFAT/NTFS filesystem (the whole
/// device, or partition `partno` > 0, or the only FAT/exFAT partition, or the
/// only NTFS one if there is none of those) and
/// set `base` (and `size` to the partition's end). 0, or -1 (reported).
pub fn disk_select_partition(d: &mut Disk, partno: i32) -> i32 {
    d.base = 0;
    let mut ioerr = 0;
    if partno <= 0 {
        d.fs = probe_at(d, 0, &mut ioerr).0;
        // The tools that make partitions can leave there the start of an NTFS
        // volume that took the whole disk before.
        if d.fs != FS_UNKNOWN && !(d.fs == FS_NTFS && has_table(d)) {
            return 0;
        }
    }

    let mut ext = false;
    let p = collect_partitions(d, &mut ioerr, &mut ext);
    let n = p.len();
    let mut pick: Option<usize> = None;
    let (mut cand, mut unread) = (0, 0);
    for (i, pi) in p.iter().enumerate() {
        if partno > 0 && pi.no == partno {
            pick = Some(i);
        }
        if partno <= 0 && pi.fs != FS_UNKNOWN && !pi.esp {
            cand += 1;
            if pick.is_none() {
                pick = Some(i);
            }
        }
        // an unreadable entry may hold the FAT the user means
        if partno <= 0 && pi.err != 0 && !pi.esp {
            unread += 1;
            if ioerr == 0 {
                ioerr = pi.err;
            }
        }
    }
    if partno > 0 {
        if let Some(k) = pick {
            if p[k].err != 0 {
                ioerr = p[k].err;
            }
        }
    }
    // The app cannot choose a partition of an image, so NTFS is only a candidate
    // if there is no other one, as before it was supported.
    let mut others = (0..n).filter(|&i| !p[i].esp && ![FS_UNKNOWN, FS_NTFS].contains(&p[i].fs));
    if let (true, Some(i), None) = (cand > 1, others.next(), others.next()) {
        (pick, cand) = (Some(i), 1);
    }
    let picked_unknown = pick.is_none_or(|k| p[k].fs == FS_UNKNOWN);
    if ioerr != 0
        && (if partno > 0 {
            picked_unknown
        } else {
            cand == 0
        })
    {
        errcode("io");
        errmsg!("cannot read {}: {}\n", d.spec, strerror(ioerr));
        return -1;
    }
    if partno > 4 && ext {
        errcode("not_fat");
        errmsg!(
            "partition {} of {} is a logical partition inside an extended partition, which is \
             not supported on a whole disk; use the partition's own device (e.g. /dev/sdb5, \
             disk4s5)\n",
            partno,
            d.spec
        );
        return -1;
    }
    if n == 0 && !ext {
        errcode("not_fat");
        errmsg!(
            "{} does not contain a FAT, exFAT or NTFS filesystem\n",
            d.spec
        );
        return -1;
    }
    if partno > 0 && picked_unknown {
        errcode("not_fat");
        errmsg!(
            "partition {} of {} is not a FAT/exFAT/NTFS filesystem\n",
            partno,
            d.spec
        );
        return -1;
    }
    if partno <= 0 && (cand != 1 || unread != 0) {
        errcode(if cand == 0 {
            "not_fat"
        } else {
            "several_partitions"
        });
        if cand == 0 && ext {
            errmsg!(
                "no FAT, exFAT or NTFS partition found on {}\n       Logical partitions inside an \
                 extended partition are not supported on a whole disk; use the partition's own \
                 device (e.g. /dev/sdb5, disk4s5)\n",
                d.spec
            );
        } else if cand == 0 {
            errmsg!("no FAT, exFAT or NTFS partition found on {}\n", d.spec);
        } else if cand == 1 {
            errmsg!(
                "{} has partitions that could not be read; choose a partition, not the whole disk:\n",
                d.spec
            );
        } else {
            errmsg!(
                "{} has several FAT/exFAT/NTFS partitions; choose a partition, not the whole disk:\n",
                d.spec
            );
        }
        for pi in &p {
            out::log(&format!(
                "    partition {}: {}, {}{}\n",
                pi.no,
                if pi.err != 0 {
                    "unreadable"
                } else {
                    fs_name(pi.fs)
                },
                human_size(pi.size),
                if pi.esp {
                    " (EFI system partition)"
                } else {
                    ""
                }
            ));
        }
        return -1;
    }
    // INFALLIBLE: every case without a pick returned above
    let Some(k) = pick else { return -1 };
    let pk = p[k];
    d.base = pk.off;
    d.fs = pk.fs;
    // every read and write stays inside the partition, whatever the
    // (untrusted) filesystem in it claims about its own size
    // wrapping as in C: an MBR entry is not checked against the size
    if pk.size != 0 && (d.size == 0 || d.size.wrapping_sub(d.base) > pk.size) {
        d.size = d.base.wrapping_add(pk.size);
    }
    if !d.base.is_multiple_of(u64::from(d.blksz)) {
        warnmsg!(
            "partition {} is not aligned to the device block size\n",
            pk.no
        );
    }
    vmsg!(
        "Using partition {} ({}) at offset {}\n",
        pk.no,
        fs_name(pk.fs),
        d.base
    );
    0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::out::{install, uninstall, Run};
    use serde_json::Value;
    use std::io::Write;

    struct TempImg(std::path::PathBuf);

    impl Drop for TempImg {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn temp_img(tag: &str, bytes: &[u8]) -> TempImg {
        let p = std::env::temp_dir().join(format!(
            "xfdefrag-disk-{}-{}-{}.img",
            tag,
            std::process::id(),
            bytes.len()
        ));
        let mut f = File::create(&p).expect("create temp image");
        f.write_all(bytes).expect("write temp image");
        TempImg(p)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    fn events() -> Vec<Value> {
        uninstall().unwrap_or_default().events()
    }

    pub fn open(path: &std::path::Path, mode: i32) -> Disk {
        let mut d = Disk::default();
        assert_eq!(disk_open(&mut d, path.to_str().unwrap_or(""), mode), 0);
        d
    }

    #[test]
    fn unaligned_io_reads_and_writes_only_the_bytes_asked() {
        install(Run::default());
        let data = pattern(8192);
        let img = temp_img("io", &data);
        let mut d = open(&img.0, DISK_RW);
        assert!(!d.is_dev);
        assert_eq!(d.size, 8192);
        assert_eq!(d.blksz, 512);
        // a read across a block boundary through the bounce buffer
        let mut b = vec![0u8; 700];
        assert_eq!(disk_read(&mut d, 300, &mut b), 0);
        assert_eq!(b, data[300..1000]);
        // an unaligned write keeps the bytes around it (read-modify-write)
        assert_eq!(disk_write(&mut d, 510, &[0xAA; 5]), 0);
        // offsets are relative to base
        d.base = 1024;
        let mut a = vec![0u8; 512];
        assert_eq!(disk_read(&mut d, 0, &mut a), 0);
        assert_eq!(a, data[1024..1536]);
        disk_close(&mut d);
        let now = std::fs::read(&img.0).unwrap_or_default();
        assert_eq!(now[..510], data[..510]);
        assert_eq!(now[510..515], [0xAA; 5]);
        assert_eq!(now[515..], data[515..]);
        assert!(events().is_empty());
    }

    #[test]
    fn out_of_range_and_read_only_are_reported_like_c() {
        install(Run::default());
        let img = temp_img("range", &pattern(4096));
        let mut d = open(&img.0, DISK_RO);
        let mut b = [0u8; 16];
        assert_eq!(disk_read(&mut d, 4090, &mut b), -1);
        assert_eq!(disk_read_quiet(&mut d, 4090, &mut b), Err(libc::EIO));
        assert_eq!(disk_write(&mut d, 0, &b), -1);
        // a dry run drops writes silently, even read-only
        d.dry_run = true;
        assert_eq!(disk_write(&mut d, 0, &b), 0);
        assert_eq!(disk_sync(&mut d), 0);
        let ev = events();
        assert_eq!(ev.len(), 2); // the quiet read says nothing
        assert_eq!(ev[0]["code"], "io");
        assert_eq!(ev[0]["message"], "read beyond end of device (offset 4090)");
        // the C sets no errcode for this one
        assert_eq!(ev[1]["code"], "error");
        assert_eq!(ev[1]["message"], "internal: write to read-only device");
    }

    #[test]
    fn env_hooks_warn_and_fail_the_named_offsets() {
        install(Run::default());
        let img = temp_img("hooks", &pattern(8192));
        let mut d = open(&img.0, DISK_RW);
        // not the process environment: tests elsewhere open disks meanwhile
        test_hooks(&mut d, |n| {
            match n {
                "XFDEFRAG_FAIL_READ_AT" => Some("1024"),
                "XFDEFRAG_FAIL_WRITE_AT" => Some(" 2048x"),
                "XFDEFRAG_CORRUPT_READBACK" => Some("1"),
                "XFDEFRAG_CRASH_AFTER" => Some(""), // empty: not set
                _ => None,
            }
            .map(Into::into)
        });
        assert_eq!(d.crash_after, -1);
        assert_eq!(d.fail_read_at, 1024);
        assert_eq!(d.fail_write_at, 2048); // atoll stops at the 'x'
        let mut b = [0u8; 512];
        // only a read that starts exactly there fails
        assert_eq!(disk_read(&mut d, 512, &mut b[..]), 0);
        assert_eq!(disk_read(&mut d, 1024, &mut b), -1);
        assert_eq!(disk_write(&mut d, 2048, &b), -1);
        assert_eq!(disk_write(&mut d, 2560, &b), 0);
        // read-back of a "failing drive": the first byte changed on the media
        let mut before = [0u8; 1];
        assert_eq!(disk_read(&mut d, 3000, &mut before), 0);
        disk_drop_cache(&mut d, 3000, 1);
        let mut after = [0u8; 1];
        assert_eq!(disk_read(&mut d, 3000, &mut after), 0);
        assert_eq!(after[0], before[0] ^ 0xFF);
        let ev = events();
        let msgs: Vec<&str> = ev
            .iter()
            .map(|e| e["message"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            msgs,
            vec![
                "XFDEFRAG_FAIL_READ_AT is set: a read starting at byte 1024 of the device will \
                 fail (testing only)",
                "XFDEFRAG_FAIL_WRITE_AT is set: a write starting at byte 2048 of the device will \
                 fail (testing only)",
                "XFDEFRAG_CORRUPT_READBACK is set: data read back to verify it will differ \
                 (testing only)",
                "read error at offset 1024: Input/output error",
                "write error at offset 2048: Input/output error",
            ]
        );
        assert_eq!(ev[0]["event"], "warning");
        assert_eq!(ev[0]["code"], "warning");
        assert_eq!(ev[3]["code"], "io");
    }

    #[test]
    fn open_errors_carry_their_codes() {
        install(Run::default());
        let mut d = Disk::default();
        assert_eq!(disk_open(&mut d, "/nonexistent/x.img", DISK_RO), -1);
        assert_eq!(disk_open(&mut d, "/", DISK_RO), -1);
        let ev = events();
        assert_eq!(ev[0]["code"], "not_found");
        assert_eq!(
            ev[0]["message"],
            "/nonexistent/x.img: No such file or directory"
        );
        assert_eq!(ev[1]["code"], "not_device");
        assert_eq!(ev[1]["message"], "/: not a device or image file");
    }

    #[test]
    fn fd_must_be_the_device_and_open_as_needed() {
        let img = temp_img("fd", &pattern(4096));
        let other = temp_img("fd-other", &pattern(1024));
        let ro = File::open(&img.0).expect("open ro");
        let wrong = File::open(&other.0).expect("open other");
        let rw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&img.0)
            .expect("open rw");
        let path = img.0.to_str().unwrap_or("").to_string();
        let try_fd = |fd: i32, mode: i32| {
            install(Run::default());
            crate::out::with_run(|r| r.fd = fd);
            let mut d = Disk::default();
            let r = disk_open(&mut d, &path, mode);
            // our copy is another descriptor; the caller's stays open
            let other_fd = d.fd.as_ref().map(|f| f.as_raw_fd());
            (r, other_fd, events())
        };
        let (r, copy, _) = try_fd(ro.as_raw_fd(), DISK_RO);
        assert_eq!(r, 0);
        assert!(copy.is_some_and(|c| c >= 3 && c != ro.as_raw_fd()));
        let (r, _, ev) = try_fd(ro.as_raw_fd(), DISK_RW);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["code"], "fd_mismatch");
        assert_eq!(
            ev[0]["message"],
            format!(
                "--fd {} is not open for reading and writing",
                ro.as_raw_fd()
            )
        );
        let (r, _, ev) = try_fd(wrong.as_raw_fd(), DISK_RO);
        assert_eq!(r, -1);
        assert_eq!(
            ev[0]["message"],
            format!("--fd {} is not {}", wrong.as_raw_fd(), path)
        );
        let (r, _, _) = try_fd(rw.as_raw_fd(), DISK_RW);
        assert_eq!(r, 0);
        let (r, _, ev) = try_fd(9999, DISK_RO);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["message"], "--fd 9999: Bad file descriptor");
        // the caller's descriptor is still usable
        let mut b = [0u8; 4];
        assert!(ro.read_at(&mut b, 0).is_ok());
    }

    /// A FAT16 boot sector for a volume of `sectors` 512-byte sectors.
    fn fat16_boot(sectors: u32) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[0] = 0xEB;
        b[510] = 0x55;
        b[511] = 0xAA;
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 1;
        b[14..16].copy_from_slice(&1u16.to_le_bytes());
        b[16] = 2;
        b[17..19].copy_from_slice(&512u16.to_le_bytes());
        b[22..24].copy_from_slice(&32u16.to_le_bytes());
        b[32..36].copy_from_slice(&sectors.to_le_bytes());
        b
    }

    fn mbr_entry(img: &mut [u8], i: usize, ty: u8, lba: u32, cnt: u32) {
        let e = &mut img[446 + 16 * i..446 + 16 * i + 16];
        e[4] = ty;
        e[8..12].copy_from_slice(&lba.to_le_bytes());
        e[12..16].copy_from_slice(&cnt.to_le_bytes());
        img[510] = 0x55;
        img[511] = 0xAA;
    }

    fn select(img: &[u8], partno: i32) -> (i32, u64, u64, Vec<Value>) {
        install(Run::default());
        let t = temp_img(&format!("part{partno}"), img);
        let mut d = open(&t.0, DISK_RO);
        let r = disk_select_partition(&mut d, partno);
        (r, d.base, d.size, events())
    }

    #[test]
    fn mbr_partition_is_found_and_bounds_the_io() {
        let sectors = 10000u32; // > 4085 clusters: FAT16
        let mut img = vec![0u8; (2048 + sectors as usize + 100) * 512];
        mbr_entry(&mut img, 0, 0x06, 2048, sectors);
        img[2048 * 512..2048 * 512 + 512].copy_from_slice(&fat16_boot(sectors));
        let (r, base, size, ev) = select(&img, 0);
        assert_eq!((r, base), (0, 2048 * 512));
        // reads and writes stay inside the partition
        assert_eq!(size, (2048 + u64::from(sectors)) * 512);
        assert!(ev.is_empty());
        // asked by number
        assert_eq!(select(&img, 1).0, 0);
        let (r, _, _, ev) = select(&img, 2);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["code"], "not_fat");
        let m = ev[0]["message"].as_str().unwrap_or("");
        assert!(
            m.starts_with("partition 2 of ") && m.ends_with(" is not a FAT/exFAT/NTFS filesystem")
        );
    }

    #[test]
    fn several_fat_partitions_need_a_choice() {
        let mut img = vec![0u8; 30000 * 512];
        mbr_entry(&mut img, 0, 0x06, 100, 10000);
        mbr_entry(&mut img, 1, 0x06, 12000, 10000);
        img[100 * 512..101 * 512].copy_from_slice(&fat16_boot(10000));
        img[12000 * 512..12001 * 512].copy_from_slice(&fat16_boot(10000));
        let (r, _, _, ev) = select(&img, 0);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["code"], "several_partitions");
        let (r, base, _, _) = select(&img, 2);
        assert_eq!((r, base), (0, 12000 * 512));
        // With an NTFS one next to it, the only FAT one is still found: the app
        // cannot ask which partition of an image to open.
        mbr_entry(&mut img, 1, 0x07, 12000, 10000);
        let ntfs = crate::format_ntfs::tests::volume(16 << 20, 512, 4096, &[]);
        img[12000 * 512..12001 * 512].copy_from_slice(&ntfs[..512]);
        for (no, at) in [(0, 100), (2, 12000)] {
            let (r, base, _, ev) = select(&img, no);
            assert_eq!((r, base), (0, at * 512), "{ev:?}");
        }
        // Before it was partitioned, the whole disk was NTFS, and the code of
        // sector 0 was kept: a format would take the partitions with it.
        let table = img[446..512].to_vec();
        img[..446].copy_from_slice(&ntfs[..446]);
        assert_eq!(select(&img, 0).1, 100 * 512);
        // also if what they hold is not known here
        let boots = [100, 12000].map(|at| img[at * 512..][..512].to_vec());
        for at in [100, 12000] {
            img[at * 512..][..512].fill(0);
        }
        assert_eq!(select(&img, 0).0, -1);
        for (at, b) in [100, 12000].into_iter().zip(boots) {
            img[at * 512..][..512].copy_from_slice(&b);
        }
        // without partitions, or with a text there, it is still the volume
        for x in [0, b'e'] {
            img[446..510].fill(0);
            if x != 0 {
                mbr_entry(&mut img, 0, x, 100, 1000);
                img[446] = x;
            }
            assert_eq!(select(&img, 0), (0, 0, img.len() as u64, vec![]));
        }
        img[..446].fill(0);
        img[446..512].copy_from_slice(&table);
        // and the NTFS one, if it is alone
        img[100 * 512..101 * 512].fill(0);
        assert_eq!(select(&img, 0).1, 12000 * 512);
    }

    #[test]
    fn nothing_fat_and_extended_partitions() {
        let (r, _, _, ev) = select(&vec![0u8; 8192], 0);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["code"], "not_fat");
        assert!(ev[0]["message"]
            .as_str()
            .is_some_and(|m| m.ends_with(" does not contain a FAT, exFAT or NTFS filesystem")));
        let mut img = vec![0u8; 8192];
        mbr_entry(&mut img, 0, 0x05, 4, 8);
        let (r, _, _, ev) = select(&img, 5);
        assert_eq!(r, -1);
        assert_eq!(ev[0]["code"], "not_fat");
        assert!(ev[0]["message"]
            .as_str()
            .is_some_and(|m| m.contains("logical partition")));
    }

    #[test]
    fn gpt_partitions_are_read_and_the_esp_is_skipped() {
        let lb = 512usize;
        let mut img = vec![0u8; 40000 * lb];
        mbr_entry(&mut img, 0, 0xEE, 1, 39999);
        let h = &mut img[lb..2 * lb];
        h[..8].copy_from_slice(b"EFI PART");
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&1u64.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&39966u64.to_le_bytes());
        h[72..80].copy_from_slice(&2u64.to_le_bytes());
        h[80..84].copy_from_slice(&4u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        let mut put = |i: usize, guid: &[u8; 16], first: u64, last: u64| {
            let e = &mut img[2 * lb + 128 * i..2 * lb + 128 * (i + 1)];
            e[..16].copy_from_slice(guid);
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&last.to_le_bytes());
        };
        put(0, &ESP_GUID, 100, 10099);
        put(1, &[1u8; 16], 12000, 21999);
        img[100 * lb..101 * lb].copy_from_slice(&fat16_boot(10000));
        img[12000 * lb..12001 * lb].copy_from_slice(&fat16_boot(10000));
        // the EFI system partition is FAT but never the one meant
        let (r, base, size, _) = select(&img, 0);
        assert_eq!((r, base, size), (0, 12000 * 512, 22000 * 512));
        let (r, base, _, _) = select(&img, 1);
        assert_eq!((r, base), (0, 100 * 512));
    }
}
