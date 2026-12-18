//! platform_linux.c: mount detection through /proc, exclusive opens, block
//! device ioctls and volume discovery through sysfs.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

use super::VolInfo;
use crate::disk::{Disk, DISK_RW, MEDIA_HDD, MEDIA_SOLID, MEDIA_UNKNOWN};
use crate::out::json_text;

/// `_IOR(0x12, 114, size_t)` from <linux/fs.h> (libc does not have it);
/// the same number on x86_64 and arm64.
const BLKGETSIZE64: libc::Ioctl = 0x8008_1272;
const _: () = assert!(BLKGETSIZE64 == 0x8008_1272);

/// `plat_resolve`: map the user's spec to the node to open (Linux: as given).
pub fn plat_resolve(_d: &mut Disk) {}

/// Is `name` a partition of the whole-disk node `disk`? The kernel names
/// partitions disk + N, or disk + "p" + N when the disk name ends in a
/// digit (nvme0n1p1, mmcblk0p1, loop0p1). So /dev/loop10 is not part of
/// /dev/loop1 and /dev/sdb10 is not part of /dev/sdb1.
fn partition_name_of(name: &[u8], disk: &[u8]) -> bool {
    let dl = disk.len();
    if dl == 0 || !name.starts_with(disk) {
        return false;
    }
    let mut p = &name[dl..];
    if disk[dl - 1].is_ascii_digit() {
        if p.first() != Some(&b'p') {
            return false;
        }
        p = &p[1..];
    }
    if !p.first().is_some_and(u8::is_ascii_digit) {
        return false;
    }
    p.iter().all(u8::is_ascii_digit)
}

/// glibc's getmntent `decode_name`: \040 \011 \012 \134 and \\.
fn decode_name(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let r = &s[i..];
        if r.starts_with(b"\\040") {
            out.push(b' ');
            i += 4;
        } else if r.starts_with(b"\\011") {
            out.push(b'\t');
            i += 4;
        } else if r.starts_with(b"\\012") {
            out.push(b'\n');
            i += 4;
        } else if r.starts_with(b"\\\\") {
            out.push(b'\\');
            i += 2;
        } else if r.starts_with(b"\\134") {
            out.push(b'\\');
            i += 4;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// One entry of /proc/self/mounts, as getmntent gives it.
struct MntEnt {
    fsname: Vec<u8>,
    dir: Vec<u8>,
}

/// getmntent's reading of one line (glibc misc/mntent_r.c): trailing
/// blanks go, blank and '#' lines are skipped, fields are separated by
/// spaces/tabs, a missing field is "", autofs entries with "ignore" are
/// skipped (research/linux-sys.md, trap 3).
fn parse_mount_line(line: &[u8]) -> Option<MntEnt> {
    let mut end = line.len();
    while end > 0 && (line[end - 1] == b' ' || line[end - 1] == b'\t') {
        end -= 1;
    }
    let line = &line[..end];
    let start = line.iter().position(|&c| c != b' ' && c != b'\t')?;
    if line[start] == b'#' {
        return None;
    }
    let mut f = line[start..]
        .split(|&c| c == b' ' || c == b'\t')
        .filter(|x| !x.is_empty());
    let fsname = decode_name(f.next().unwrap_or_default());
    let dir = decode_name(f.next().unwrap_or_default());
    let ty = decode_name(f.next().unwrap_or_default());
    let opts = decode_name(f.next().unwrap_or_default());
    if ty == b"autofs" && opts.split(|&c| c == b',').any(|o| o == b"ignore") {
        return None;
    }
    Some(MntEnt { fsname, dir })
}

/// The entries of /proc/self/mounts. Like getmntent's 4096-byte buffer, a
/// line longer than 4095 bytes is cut there and the rest is dropped.
fn mounts() -> Vec<MntEnt> {
    let Ok(text) = std::fs::read("/proc/self/mounts") else {
        return Vec::new();
    };
    text.split(|&c| c == b'\n')
        .filter_map(|line| parse_mount_line(&line[..line.len().min(4095)]))
        .collect()
}

fn path_of(b: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(b))
}

fn realpath(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// Is the device, or (for a whole disk) any of its partitions, mounted?
fn mountpoint_of(spec: &Path, mnt: &mut String) -> i32 {
    mnt.clear();
    let Some(real) = realpath(spec) else { return 0 };
    let Ok(st) = std::fs::metadata(&real) else {
        return 0;
    };
    for me in mounts() {
        if !me.fsname.starts_with(b"/dev/") {
            continue;
        }
        let Some(r2) = realpath(path_of(&me.fsname)) else {
            continue;
        };
        let same = st.file_type().is_block_device()
            && std::fs::metadata(&r2)
                .is_ok_and(|s2| s2.file_type().is_block_device() && s2.rdev() == st.rdev());
        // whole disk: /dev/sdb vs /dev/sdb1, /dev/mmcblk0 vs /dev/mmcblk0p1
        let part = partition_name_of(r2.as_os_str().as_bytes(), real.as_os_str().as_bytes());
        if same || part {
            *mnt = json_text(&me.dir);
            return 1;
        }
    }
    0
}

/// Is a device mounted, or one stacked on it (kpartx/device-mapper)?
fn dev_or_holder_mounted(name: &[u8], mnt: &mut String) -> i32 {
    let mut p = b"/dev/".to_vec();
    p.extend_from_slice(name);
    if mountpoint_of(path_of(&p), mnt) != 0 {
        return 1;
    }
    let mut h = b"/sys/block/".to_vec();
    h.extend_from_slice(name);
    h.extend_from_slice(b"/holders");
    let Ok(dir) = std::fs::read_dir(path_of(&h)) else {
        return 0;
    };
    for de in dir.flatten() {
        let n = de.file_name();
        if !n.as_bytes().starts_with(b".") && dev_or_holder_mounted(n.as_bytes(), mnt) != 0 {
            return 1;
        }
    }
    0
}

/// An image file: mounted through a loop device (or something stacked on
/// it), or directly by a driver that names the file as its source (FUSE)?
fn image_mountpoint(path: &Path, mnt: &mut String) -> i32 {
    mnt.clear();
    let Ok(st) = std::fs::metadata(path) else {
        return 0;
    };
    let same_file =
        |s2: &std::fs::Metadata| s2.is_file() && s2.dev() == st.dev() && s2.ino() == st.ino();
    for me in mounts() {
        if me.fsname.first() == Some(&b'/')
            && std::fs::metadata(path_of(&me.fsname)).is_ok_and(|s2| same_file(&s2))
        {
            *mnt = json_text(&me.dir);
            return 1;
        }
    }
    let Ok(dir) = std::fs::read_dir("/sys/block") else {
        return 0;
    };
    for de in dir.flatten() {
        let name = de.file_name();
        let name = name.as_bytes();
        if !name.starts_with(b"loop") {
            continue;
        }
        let mut p = b"/sys/block/".to_vec();
        p.extend_from_slice(name);
        p.extend_from_slice(b"/loop/backing_file");
        let Some(back) = read_line(path_of(&p)) else {
            continue;
        };
        if std::fs::metadata(path_of(&back))
            .is_ok_and(|s2| s2.dev() == st.dev() && s2.ino() == st.ino())
        {
            return dev_or_holder_mounted(name, mnt);
        }
    }
    0
}

/// `plat_mountpoint`: is `d` (or, for a whole disk, one of its partitions;
/// for an image, the image) mounted? 1 and `mnt`, 0, or -1: cannot tell
/// (macOS only).
pub fn plat_mountpoint(d: &Disk, mnt: &mut String) -> i32 {
    if d.is_dev {
        mountpoint_of(Path::new(&d.path), mnt)
    } else {
        image_mountpoint(Path::new(&d.path), mnt)
    }
}

/// `plat_open`: open `d.path` (close-on-exec); for writing, a block device
/// exclusively (O_EXCL fails with EBUSY while it is mounted).
pub fn plat_open(d: &Disk, mode: i32) -> std::io::Result<File> {
    let rw = mode == DISK_RW;
    let mut o = OpenOptions::new();
    o.read(true).write(rw);
    if rw && std::fs::metadata(&d.path).is_ok_and(|st| st.file_type().is_block_device()) {
        o.custom_flags(libc::O_EXCL);
    }
    o.open(&d.path)
}

/// `plat_access_hint`: what to do when the device cannot be opened.
pub fn plat_access_hint() -> &'static str {
    "Run with sudo, or add yourself to the 'disk' group."
}

/// `plat_geometry`: block size and device size from the device.
pub fn plat_geometry(d: &mut Disk) {
    let Some(f) = d.fd.as_ref() else { return };
    let fd = f.as_raw_fd();
    let mut bs: libc::c_int = 0;
    let mut sz: u64 = 0;
    // SAFETY: BLKSSZGET writes one int to `bs`.
    if unsafe { libc::ioctl(fd, libc::BLKSSZGET as _, &mut bs as *mut libc::c_int) } == 0 && bs > 0
    {
        d.blksz = bs as u32;
    }
    // SAFETY: BLKGETSIZE64 writes one u64 to `sz`.
    if unsafe { libc::ioctl(fd, BLKGETSIZE64 as _, &mut sz as *mut u64) } == 0 {
        d.size = sz;
    }
}

/// `plat_sync`: write barrier including the device's cache (fsync does it
/// for block devices).
pub fn plat_sync(d: &Disk) -> std::io::Result<()> {
    let fd = d.fd.as_ref().map_or(-1, |f| f.as_raw_fd());
    plat_fsync_file(fd)
}

/// `plat_drop_cache`: drop cached pages of [off, off+len) of the filesystem.
pub fn plat_drop_cache(d: &Disk, off: u64, len: u64) {
    let Some(f) = d.fd.as_ref() else { return };
    // SAFETY: posix_fadvise only advises the kernel about this descriptor.
    unsafe {
        libc::posix_fadvise(
            f.as_raw_fd(),
            d.base.wrapping_add(off) as libc::off_t,
            len as libc::off_t,
            libc::POSIX_FADV_DONTNEED,
        )
    };
}

/// `plat_fsync_file`: durable fsync (the journal).
pub fn plat_fsync_file(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: fsync on a descriptor number; an invalid one gives EBADF.
    if unsafe { libc::fsync(fd) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The first line of a small file, without its newline.
fn read_line(path: &Path) -> Option<Vec<u8>> {
    let b = std::fs::read(path).ok()?;
    let line = b.split(|&c| c == b'\n').next().unwrap_or(&[]);
    Some(line.to_vec())
}

/// `plat_media`: MEDIA_*: the kernel's queue/rotational of the whole disk,
/// for real disks only (sd*, hd*): loop, device-mapper, md, nbd, virtio...
/// pass on the flag of whatever is below them, which may be an image file
/// on an SSD. 1 is not trusted over USB, where flash sticks and card
/// readers usually report 1 too. Images are MEDIA_UNKNOWN.
pub fn plat_media(d: &Disk) -> i32 {
    if !d.is_dev {
        return MEDIA_UNKNOWN;
    }
    let Some(st) = d.fd.as_ref().and_then(|f| f.metadata().ok()) else {
        return MEDIA_UNKNOWN;
    };
    if !st.file_type().is_block_device() {
        return MEDIA_UNKNOWN;
    }
    // glibc's major()/minor()
    let dev = st.rdev();
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let Some(mut sys) = realpath(Path::new(&format!("/sys/dev/block/{major}:{minor}"))) else {
        return MEDIA_UNKNOWN;
    };
    if sys.join("partition").exists() {
        sys.pop(); // the disk holding the partition
    }
    let name = sys
        .file_name()
        .map(|n| n.as_bytes().to_vec())
        .unwrap_or_default();
    if name.starts_with(b"mmcblk") || name.starts_with(b"nvme") {
        return MEDIA_SOLID; // SD card / eMMC, NVMe
    }
    if !name.starts_with(b"sd") && !name.starts_with(b"hd") {
        return MEDIA_UNKNOWN;
    }
    let Some(buf) = read_line(&sys.join("queue/rotational")) else {
        return MEDIA_UNKNOWN;
    };
    match buf.first() {
        Some(b'0') => MEDIA_SOLID,
        Some(b'1') if !sys.as_os_str().as_bytes().windows(4).any(|w| w == b"/usb") => MEDIA_HDD,
        _ => MEDIA_UNKNOWN,
    }
}

/// `plat_old_state_dir`: where earlier versions kept the journal
/// ($XDG_STATE_HOME/xfdefrag or ~/.local/state/xfdefrag); only read.
pub fn plat_old_state_dir() -> String {
    todo!("U1")
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume: its device
/// node, mount point and the folder of the volume mounted there ("/" unless
/// a folder is bind-mounted).
pub fn plat_volume_of(
    _path: &str,
    _dev: &mut String,
    _mnt: &mut String,
    _root: &mut String,
) -> bool {
    todo!("U1")
}

/// `plat_device_of`: the device node of the mounted volume holding `path`,
/// whatever its file system.
pub fn plat_device_of(_path: &str, _dev: &mut String) -> bool {
    todo!("U1")
}

/// `plat_partition_of`: is the device node `part` a partition of the
/// whole-disk node `disk`?
pub fn plat_partition_of(_part: &str, _disk: &str) -> bool {
    todo!("U1")
}

/// `plat_fstype_of`: file system type name ("apfs", "ntfs", ...) of the
/// volume holding `path`.
pub fn plat_fstype_of(_path: &str, _out: &mut String) -> bool {
    todo!("U1")
}

/// `plat_names_equal`: file names equal, ignoring case (Linux: Latin-1,
/// Greek and Cyrillic case folding as fold_upper; macOS also Unicode
/// composition)?
pub fn plat_names_equal(_a: &str, _b: &str) -> bool {
    todo!("U1")
}

/// `plat_list_hint`: a hint when `list` finds nothing, or None.
pub fn plat_list_hint() -> Option<&'static str> {
    todo!("U1")
}

/// `plat_list_denied`: the last `list_volumes` skipped devices this user
/// cannot read.
pub fn plat_list_denied() -> bool {
    todo!("U1")
}

/// `list_volumes`: the FAT/exFAT volumes (removable ones unless `all`).
pub fn list_volumes(_all: bool) -> Vec<VolInfo> {
    todo!("U1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partition_names_follow_the_kernel() {
        assert!(partition_name_of(b"/dev/sdb1", b"/dev/sdb"));
        assert!(partition_name_of(b"/dev/sdb10", b"/dev/sdb"));
        assert!(partition_name_of(b"/dev/mmcblk0p1", b"/dev/mmcblk0"));
        // a disk name ending in a digit needs the "p"
        assert!(!partition_name_of(b"/dev/loop10", b"/dev/loop1"));
        assert!(!partition_name_of(b"/dev/sdb10", b"/dev/sdb1"));
        assert!(!partition_name_of(b"/dev/sdb", b"/dev/sdb"));
        assert!(!partition_name_of(b"/dev/sdbx", b"/dev/sdb"));
    }

    #[test]
    fn mount_names_are_decoded_like_getmntent() {
        assert_eq!(decode_name(b"/media/my\\040disk"), b"/media/my disk");
        assert_eq!(decode_name(b"a\\011b\\012c\\134d\\\\e"), b"a\tb\nc\\d\\e");
        assert_eq!(decode_name(b"\\041"), b"\\041");
        // the kernel's \043 for '#' is left alone, as getmntent does
        assert_eq!(decode_name(b"a\\043b"), b"a\\043b");
    }

    #[test]
    fn mount_lines_follow_getmntent_rules() {
        let e = parse_mount_line(b"/dev/sdb1 /media/x\\040y vfat rw 0 0  ").expect("entry");
        assert_eq!(e.fsname, b"/dev/sdb1");
        assert_eq!(e.dir, b"/media/x y");
        assert!(parse_mount_line(b"  # comment").is_none());
        assert!(parse_mount_line(b"   ").is_none());
        assert!(parse_mount_line(b"x /net autofs rw,ignore 0 0").is_none());
        let e = parse_mount_line(b"/dev/sdc").expect("entry");
        assert_eq!(e.dir, b"");
    }
}
