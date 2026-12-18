//! platform_macos.c: device names, raw devices, disk ioctls.
//!
//! What needs CoreFoundation/IOKit/DiskArbitration (hdiutil's plist, the
//! medium type, the volume list) is U1's (MAP.md). Not ported (ADR-003):
//! Authorization Services and authopen: the app opens the drive and passes
//! `--fd`.

use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::os::unix::io::{AsRawFd, RawFd};

use super::VolInfo;
use crate::disk::{Disk, DISK_RW, MEDIA_UNKNOWN};
use crate::out::json_text;

// <sys/disk.h>: _IOR('d', 24, uint32_t), _IOR('d', 25, uint64_t),
// _IOW('d', 22, dk_synchronize_t) (24 bytes). Computed from the macros, not
// taken from a header here: U1 checks them on a Mac (MAP.md).
const DKIOCGETBLOCKSIZE: libc::c_ulong = 0x4004_6418;
const DKIOCGETBLOCKCOUNT: libc::c_ulong = 0x4008_6419;
const DKIOCSYNCHRONIZE: libc::c_ulong = 0x8018_6416;

/// `dk_synchronize_t` (<sys/disk.h>).
#[repr(C)]
#[derive(Default)]
struct DkSynchronize {
    offset: u64,
    length: u64,
    options: u32,
    reserved: [u8; 4],
}

/// "disk4s1", "/dev/disk4s1", "/dev/rdisk4s1" -> "disk4s1"
fn bsd_name(spec: &str) -> Option<String> {
    let mut p = spec.strip_prefix("/dev/").unwrap_or(spec);
    if p.starts_with("rdisk") {
        p = &p[1..];
    }
    let q = p.strip_prefix("disk")?.as_bytes();
    let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
    let n = digits(q);
    if n == 0 {
        return None;
    }
    let mut rest = &q[n..];
    if rest.first() == Some(&b's') {
        let m = digits(&rest[1..]);
        if m == 0 {
            return None;
        }
        rest = &rest[1 + m..];
    }
    if !rest.is_empty() {
        return None;
    }
    Some(p.to_string())
}

/// `plat_resolve`: "disk4s1" (without /dev/ only if no such file exists
/// here) -> the raw node /dev/rdisk4s1, uncached and fast.
pub fn plat_resolve(d: &mut Disk) {
    if let Some(bsd) = bsd_name(&d.spec) {
        if d.spec.starts_with("/dev/") || std::fs::metadata(&d.spec).is_err() {
            d.whole = !bsd[4..].contains('s');
            d.path = format!("/dev/r{bsd}");
            d.bsd = bsd;
        }
    }
}

/// An image file attached with hdiutil: is one of its volumes mounted?
/// (asks 'hdiutil info -plist'; -1 for a write when it cannot tell)
fn image_mountpoint(_path: &str, _writable: bool, _mnt: &mut String) -> i32 {
    todo!("U1")
}

/// What getmntinfo(MNT_NOWAIT) gives, in a buffer of our own (getmntinfo
/// shares a static one, not thread-safe: research/macos-ffi.md, trap 4):
/// count with getfsstat(NULL), then fill, again while the buffer is short.
fn mounted_list() -> Vec<libc::statfs> {
    loop {
        // SAFETY: with a null buffer getfsstat only returns the count.
        let n = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
        if n <= 0 {
            return Vec::new();
        }
        let cap = n as usize + 1;
        // SAFETY: an all-zero statfs is a valid value to be overwritten.
        let mut v: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
        let bytes = (cap * std::mem::size_of::<libc::statfs>()) as libc::c_int;
        // SAFETY: the buffer holds `cap` statfs, `bytes` long.
        let got = unsafe { libc::getfsstat(v.as_mut_ptr(), bytes, libc::MNT_NOWAIT) };
        if got < 0 {
            return Vec::new();
        }
        if (got as usize) < cap {
            v.truncate(got as usize);
            return v;
        }
    }
}

/// `plat_mountpoint`: is `d` (or, for a whole disk, one of its partitions;
/// for an image, the image) mounted? 1 and `mnt`, 0, or -1: cannot tell
/// ('hdiutil info' failed) for a write.
pub fn plat_mountpoint(d: &Disk, mnt: &mut String) -> i32 {
    mnt.clear();
    if d.bsd.is_empty() {
        return if d.is_dev {
            0
        } else {
            image_mountpoint(&d.path, d.writable, mnt)
        };
    }
    let all = mounted_list();
    let bsd = d.bsd.as_bytes();
    for e in &all {
        // SAFETY: the names in a statfs are NUL-terminated C strings.
        let from = unsafe { CStr::from_ptr(e.f_mntfromname.as_ptr()) }.to_bytes();
        let Some(from) = from.strip_prefix(b"/dev/") else {
            continue;
        };
        let part = d.whole && from.starts_with(bsd) && from.get(bsd.len()) == Some(&b's');
        if from == bsd || part {
            // SAFETY: as above.
            let on = unsafe { CStr::from_ptr(e.f_mntonname.as_ptr()) }.to_bytes();
            *mnt = json_text(on);
            return 1;
        }
    }
    0
}

/// `plat_open`: open `d.path` (close-on-exec); images uncached (F_NOCACHE)
/// because read-back verification reads the file. A device this user may
/// not open fails (EACCES): authopen is the app's (ADR-003).
pub fn plat_open(d: &Disk, mode: i32) -> std::io::Result<File> {
    let rw = mode == DISK_RW;
    let f = OpenOptions::new().read(true).write(rw).open(&d.path)?;
    if !d.is_dev {
        // SAFETY: F_NOCACHE only changes caching of this descriptor.
        unsafe { libc::fcntl(f.as_raw_fd(), libc::F_NOCACHE, 1) };
    }
    Ok(f)
}

/// `plat_access_hint`: what to do when the device cannot be opened.
pub fn plat_access_hint() -> &'static str {
    "Try again and allow access, or run with sudo."
}

/// `plat_geometry`: block size and device size from the device.
pub fn plat_geometry(d: &mut Disk) {
    let Some(f) = d.fd.as_ref() else { return };
    let fd = f.as_raw_fd();
    let mut bs: u32 = 0;
    let mut cnt: u64 = 0;
    // SAFETY: DKIOCGETBLOCKSIZE writes one uint32_t to `bs`.
    if unsafe { libc::ioctl(fd, DKIOCGETBLOCKSIZE, &mut bs) } == 0 && bs != 0 {
        d.blksz = bs;
    }
    // SAFETY: DKIOCGETBLOCKCOUNT writes one uint64_t to `cnt`.
    if unsafe { libc::ioctl(fd, DKIOCGETBLOCKCOUNT, &mut cnt) } == 0 {
        d.size = cnt.wrapping_mul(u64::from(d.blksz));
    }
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// `plat_sync`: write barrier including the drive's cache.
pub fn plat_sync(d: &Disk) -> std::io::Result<()> {
    let fd = d.fd.as_ref().map_or(-1, |f| f.as_raw_fd());
    if !d.is_dev {
        return plat_fsync_file(fd);
    }
    // SAFETY: fsync on a descriptor number; an invalid one gives EBADF.
    if unsafe { libc::fsync(fd) } < 0 {
        let e = errno();
        if e != libc::ENOTSUP && e != libc::EINVAL && e != libc::ENOTTY {
            return Err(std::io::Error::from_raw_os_error(e));
        }
    }
    let mut s = DkSynchronize::default();
    // SAFETY: DKIOCSYNCHRONIZE reads one dk_synchronize_t.
    if unsafe { libc::ioctl(fd, DKIOCSYNCHRONIZE, &mut s) } < 0 {
        let e = errno();
        if e != libc::ENOTTY && e != libc::ENOTSUP && e != libc::EINVAL {
            return Err(std::io::Error::from_raw_os_error(e));
        }
    }
    Ok(())
}

/// `plat_drop_cache`: nothing: raw devices are not cached; image files are
/// opened with F_NOCACHE.
pub fn plat_drop_cache(_d: &Disk, _off: u64, _len: u64) {}

/// `plat_fsync_file`: durable fsync (F_FULLFSYNC, else fsync).
pub fn plat_fsync_file(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: F_FULLFSYNC on a descriptor number; an invalid one fails.
    if unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) } == 0 {
        return Ok(());
    }
    // SAFETY: as above.
    if unsafe { libc::fsync(fd) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `plat_media`: MEDIA_*: the drive's "Medium Type" and interconnect
/// (IOKit); images are MEDIA_UNKNOWN.
pub fn plat_media(d: &Disk) -> i32 {
    if !d.is_dev || d.bsd.is_empty() {
        return MEDIA_UNKNOWN;
    }
    todo!("U1")
}

/// `plat_old_state_dir`: where earlier versions kept the journal; only read.
pub fn plat_old_state_dir() -> String {
    todo!("U1")
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume: its device
/// node, mount point and the folder of the volume mounted there.
pub fn plat_volume_of(
    _path: &str,
    _dev: &mut String,
    _mnt: &mut String,
    _root: &mut String,
) -> bool {
    todo!("U1")
}

/// `plat_device_of`: the device node of the mounted volume holding `path`.
pub fn plat_device_of(_path: &str, _dev: &mut String) -> bool {
    todo!("U1")
}

/// `plat_partition_of`: is the device node `part` a partition of `disk`?
pub fn plat_partition_of(_part: &str, _disk: &str) -> bool {
    todo!("U1")
}

/// `plat_fstype_of`: file system type name of the volume holding `path`.
pub fn plat_fstype_of(_path: &str, _out: &mut String) -> bool {
    todo!("U1")
}

/// `plat_names_equal`: names equal ignoring case and Unicode composition?
pub fn plat_names_equal(_a: &str, _b: &str) -> bool {
    todo!("U1")
}

/// `plat_list_hint`: a hint when `list` finds nothing, or None.
pub fn plat_list_hint() -> Option<&'static str> {
    todo!("U1")
}

/// `plat_list_denied`: always false (DiskArbitration lists without opening).
pub fn plat_list_denied() -> bool {
    todo!("U1")
}

/// `list_volumes`: the FAT/exFAT volumes (removable ones unless `all`).
pub fn list_volumes(_all: bool) -> Vec<VolInfo> {
    todo!("U1")
}
