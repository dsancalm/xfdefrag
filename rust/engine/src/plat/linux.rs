//! platform_linux.c: mount detection through /proc, exclusive opens, block
//! device ioctls and volume discovery through sysfs.

use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use super::VolInfo;
use crate::disk::{Disk, DISK_RW, MEDIA_HDD, MEDIA_SOLID, MEDIA_UNKNOWN};
use crate::out::json_text;
use crate::util::{sanitize_display, until_nul, utf8_decode, AlignedBuf};
use crate::vol::{vol_probe, FS_EXFAT, FS_NTFS, FS_UNKNOWN};

/// `_IOR(0x12, 114, size_t)` from <linux/fs.h> (libc does not have it);
/// the same number on x86_64 and arm64.
const BLKGETSIZE64: libc::Ioctl = 0x8008_1272;
/// `_IO(0x12, 94)`, likewise.
const BLKROGET: libc::Ioctl = 0x125E;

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
/// skipped (research/linux-sys.md, point 3).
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

/// `PATH_MAX` (<limits.h>): the size of C's path buffers.
const PATH_MAX: usize = libc::PATH_MAX as usize;

/// `realpath(p, buf)` into a buffer of PATH_MAX bytes.
fn realpath(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p)
        .ok()
        .filter(|r| r.as_os_str().len() < PATH_MAX)
}

/// The first `n - 1` bytes of `b`: what `snprintf` keeps in a buffer of
/// `n` bytes.
fn cut(b: &[u8], n: usize) -> &[u8] {
    &b[..b.len().min(n.saturating_sub(1))]
}

/// Is the device, or (for a whole disk) any of its partitions, mounted?
/// `mnt` gets the mount point as a buffer of `n` bytes holds it.
fn mountpoint_of(spec: &Path, mnt: &mut String, n: usize) -> bool {
    mnt.clear();
    let Some(real) = realpath(spec) else {
        return false;
    };
    let Ok(st) = std::fs::metadata(&real) else {
        return false;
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
            *mnt = json_text(cut(&me.dir, n));
            return true;
        }
    }
    false
}

/// Is a device mounted, or one stacked on it (kpartx/device-mapper)?
fn dev_or_holder_mounted(name: &[u8], mnt: &mut String, n: usize) -> bool {
    let mut p = b"/dev/".to_vec();
    p.extend_from_slice(name);
    if mountpoint_of(path_of(&p), mnt, n) {
        return true;
    }
    let mut h = b"/sys/block/".to_vec();
    h.extend_from_slice(name);
    h.extend_from_slice(b"/holders");
    let Ok(dir) = std::fs::read_dir(path_of(&h)) else {
        return false;
    };
    dir.flatten().any(|de| {
        let name = de.file_name();
        !name.as_bytes().starts_with(b".") && dev_or_holder_mounted(name.as_bytes(), mnt, n)
    })
}

/// An image file: mounted through a loop device (or something stacked on
/// it), or directly by a driver that names the file as its source (FUSE)?
fn image_mountpoint(path: &Path, mnt: &mut String, n: usize) -> bool {
    mnt.clear();
    let Ok(st) = std::fs::metadata(path) else {
        return false;
    };
    let same_file =
        |s2: &std::fs::Metadata| s2.is_file() && s2.dev() == st.dev() && s2.ino() == st.ino();
    for me in mounts() {
        if me.fsname.first() == Some(&b'/')
            && std::fs::metadata(path_of(&me.fsname)).is_ok_and(|s2| same_file(&s2))
        {
            *mnt = json_text(cut(&me.dir, n));
            return true;
        }
    }
    let Ok(dir) = std::fs::read_dir("/sys/block") else {
        return false;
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
        let Some(back) = read_line(path_of(&p), PATH_MAX) else {
            continue;
        };
        // another loop device of the same image may be the mounted one
        if std::fs::metadata(path_of(&back))
            .is_ok_and(|s2| s2.dev() == st.dev() && s2.ino() == st.ino())
            && dev_or_holder_mounted(name, mnt, n)
        {
            return true;
        }
    }
    false
}

/// `disk_t.mountpoint`'s size in C.
const MOUNTPOINT_SIZE: usize = 1024;

/// `plat_mountpoint`: is `d` (or, for a whole disk, one of its partitions;
/// for an image, the image) mounted? 1 and `mnt`, 0, or -1: cannot tell
/// (macOS only).
pub fn plat_mountpoint(d: &Disk, mnt: &mut String) -> i32 {
    let found = if d.is_dev {
        mountpoint_of(Path::new(&d.path), mnt, MOUNTPOINT_SIZE)
    } else {
        image_mountpoint(Path::new(&d.path), mnt, MOUNTPOINT_SIZE)
    };
    i32::from(found)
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
    "Allow access when the system asks for it, or add yourself to the 'disk' group."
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

/// Whether the device refuses writes (the switch of an SD card). It can still
/// be opened for writing, but each write fails.
pub fn plat_read_only(f: &File) -> bool {
    let mut ro: libc::c_int = 0;
    // SAFETY: BLKROGET writes one int to `ro`.
    unsafe {
        libc::ioctl(f.as_raw_fd(), BLKROGET as _, &mut ro as *mut libc::c_int) == 0 && ro != 0
    }
}

/// `plat_sync`: write barrier including the device's cache (fsync does it
/// for block devices).
pub fn plat_sync(d: &Disk) -> std::io::Result<()> {
    d.fd.as_ref().map_or_else(
        || Err(std::io::Error::from_raw_os_error(libc::EBADF)),
        plat_fsync_file,
    )
}

/// `plat_write_out`: wait until [abs, abs+len) of `f` has been written from
/// the page cache to the drive (not a barrier: plat_sync is).
pub fn plat_write_out(f: &File, abs: u64, len: u64) -> std::io::Result<()> {
    let how = libc::SYNC_FILE_RANGE_WAIT_BEFORE
        | libc::SYNC_FILE_RANGE_WRITE
        | libc::SYNC_FILE_RANGE_WAIT_AFTER;
    // SAFETY: sync_file_range on a descriptor this File owns.
    let r = unsafe {
        libc::sync_file_range(
            f.as_raw_fd(),
            abs as libc::off64_t,
            len as libc::off64_t,
            how,
        )
    };
    let e = std::io::Error::last_os_error();
    match (r, e.raw_os_error()) {
        // a file system without it: plat_sync does the work
        (0, _) | (_, Some(libc::EINVAL | libc::ENOSYS | libc::ESPIPE)) => Ok(()),
        _ => Err(e),
    }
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

/// The image opened again to read it from the media: not needed.
pub fn plat_open_media(_d: &Disk) -> std::io::Result<Option<File>> {
    Ok(None)
}

/// Reads from the media. None, for the usual read: plat_drop_cache has dropped
/// what was cached.
pub fn plat_read_media(_d: &Disk, _buf: &mut [u8], _off: u64) -> Option<std::io::Result<()>> {
    None
}

/// `plat_fsync_file`: durable fsync (the journal).
pub fn plat_fsync_file(f: &File) -> std::io::Result<()> {
    // SAFETY: fsync on a descriptor this File owns.
    if unsafe { libc::fsync(f.as_raw_fd()) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `read_line`: the first line of a file as `fgets` into `n` bytes reads
/// it, without its newline; None if it cannot be read or is empty.
fn read_line(path: &Path, n: usize) -> Option<Vec<u8>> {
    let b = std::fs::read(path).ok()?;
    let line = fgets_chunks(&b, n)
        .next()
        .map(|l| until_newline(l).to_vec());
    line
}

/// The pieces successive `fgets` calls into a buffer of `n` bytes return:
/// a line with its newline, or its next `n - 1` bytes.
fn fgets_chunks(b: &[u8], n: usize) -> impl Iterator<Item = &[u8]> {
    let max = n.saturating_sub(1).max(1);
    let mut rest = b;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut k = rest.len().min(max);
        if let Some(i) = rest[..k].iter().position(|&c| c == b'\n') {
            k = i + 1;
        }
        let (chunk, r) = rest.split_at(k);
        rest = r;
        Some(chunk)
    })
}

/// What C sees of `s` as a string: up to its first NUL.
fn c_str(s: &[u8]) -> &[u8] {
    let e = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    &s[..e]
}

/// `s[strcspn(s, "\n")] = 0`, of a C string.
fn until_newline(s: &[u8]) -> &[u8] {
    let s = c_str(s);
    let e = s.iter().position(|&c| c == b'\n').unwrap_or(s.len());
    &s[..e]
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
    let (major, minor) = (libc::major(st.rdev()), libc::minor(st.rdev()));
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
    let Some(buf) = read_line(&sys.join("queue/rotational"), 8) else {
        return MEDIA_UNKNOWN;
    };
    match buf.first() {
        Some(b'0') => MEDIA_SOLID,
        Some(b'1') if !sys.as_os_str().as_bytes().windows(4).any(|w| w == b"/usb") => MEDIA_HDD,
        _ => MEDIA_UNKNOWN,
    }
}

/// `getenv(k)` when set and not empty.
fn env_nonempty(k: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(k).filter(|v| !v.is_empty())
}

/// `plat_old_state_dir`: where earlier versions kept the journal
/// ($XDG_STATE_HOME/xfdefrag or ~/.local/state/xfdefrag); only read.
pub fn plat_old_state_dir() -> String {
    old_state_dir(env_nonempty("XDG_STATE_HOME"), env_nonempty("HOME"))
}

/// `plat_old_state_dir` for these $XDG_STATE_HOME and $HOME (None: unset
/// or empty).
fn old_state_dir(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> String {
    if let Some(x) = xdg {
        format!("{}/xfdefrag", json_text(x.as_bytes()))
    } else if let Some(h) = home {
        format!("{}/.local/state/xfdefrag", json_text(h.as_bytes()))
    } else {
        "/var/lib/xfdefrag".to_string()
    }
}

/// /proc/self/mountinfo escapes ' ', '\t', '\n' and '\\' as \NNN (octal).
/// What C then sees of the field: up to its first NUL.
fn unescape_octal(s: &[u8]) -> Vec<u8> {
    let s = c_str(s);
    let mut o = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let d = |k: usize, hi: u8| {
            s.get(i + k)
                .filter(|&&c| (b'0'..=hi).contains(&c))
                .map(|&c| c - b'0')
        };
        if s[i] == b'\\' {
            if let (Some(x), Some(y), Some(z)) = (d(1, b'3'), d(2, b'7'), d(3, b'7')) {
                o.push(x << 6 | y << 3 | z);
                i += 4;
                continue;
            }
        }
        o.push(s[i]);
        i += 1;
    }
    let e = o.iter().position(|&c| c == 0).unwrap_or(o.len());
    o.truncate(e);
    o
}

/// `minfo_t`: one mount from /proc/self/mountinfo.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MInfo {
    /// the file system's device number
    maj: u32,
    min: u32,
    /// the folder of the file system mounted there ("/": all of it)
    root: Vec<u8>,
    dir: Vec<u8>,
    ty: Vec<u8>,
    src: Vec<u8>,
}

/// `sscanf(s, "%u:%u", ...)` of the kernel's "MAJ:MIN".
fn scan_majmin(s: &[u8]) -> Option<(u32, u32)> {
    let (ma, mi) = std::str::from_utf8(s).ok()?.split_once(':')?;
    Some((ma.parse().ok()?, mi.parse().ok()?))
}

/// `mount_of` on the text of /proc/self/mountinfo, for the file system with
/// device number `dmaj:dmin` and the resolved path `real`: the last mount
/// listed (the topmost) whose mount point holds the path.
fn mount_in(info: &[u8], dmaj: u32, dmin: u32, real: &[u8]) -> Option<MInfo> {
    let mut found = None;
    for line in info.split_inclusive(|&c| c == b'\n') {
        // ID PARENT MAJ:MIN ROOT DIR OPTIONS [OPTIONAL...] - TYPE SOURCE SUPEROPTIONS
        let line = c_str(line);
        let mut tok = line
            .split(|&c| c == b' ' || c == b'\n')
            .filter(|t| !t.is_empty());
        let fld: Vec<&[u8]> = tok.by_ref().take(6).collect();
        if fld.len() < 6 {
            continue;
        }
        let mut t = tok.next();
        while let Some(x) = t {
            if x == b"-" {
                break;
            }
            t = tok.next(); // optional fields
        }
        let ty = t.and_then(|_| tok.next());
        let src = ty.and_then(|_| tok.next());
        let (Some(ty), Some(src)) = (ty, src) else {
            continue;
        };
        match scan_majmin(fld[2]) {
            Some((ma, mi)) if ma == dmaj && mi == dmin => {}
            _ => continue,
        }
        let dir = unescape_octal(fld[4]);
        let dl = dir.len();
        if !real.starts_with(&dir) || (dl > 1 && real.get(dl).is_some_and(|&c| c != b'/')) {
            continue;
        }
        found = Some(MInfo {
            maj: dmaj,
            min: dmin,
            root: cut(&unescape_octal(fld[3]), PATH_MAX).to_vec(),
            dir: cut(&dir, PATH_MAX).to_vec(),
            ty: cut(ty, 64).to_vec(),
            src: cut(&unescape_octal(src), PATH_MAX).to_vec(),
        });
    }
    found
}

/// The mount holding `path`. /proc/self/mountinfo gives each mount's device
/// number, so no mount point needs a stat() (which could set off an
/// automount, hang on a dead network server, or, for a mount hidden under
/// another one, give the device of the one on top).
fn mount_of(path: &str) -> Option<MInfo> {
    let st = std::fs::metadata(path).ok()?;
    let real = realpath(Path::new(path))?;
    let info = std::fs::read("/proc/self/mountinfo").ok()?;
    mount_in(
        &info,
        libc::major(st.dev()),
        libc::minor(st.dev()),
        real.as_os_str().as_bytes(),
    )
}

/// The udev property `key` of the block device `majmin` ("8:17"), if udev
/// recorded it (the last one listed), as a buffer of `n` bytes holds it.
fn udev_prop(majmin: &[u8], key: &[u8], n: usize) -> Option<Vec<u8>> {
    let mut p = b"/run/udev/data/b".to_vec();
    p.extend_from_slice(majmin);
    let data = std::fs::read(path_of(&p)).ok()?;
    let kl = key.len();
    let mut out = None;
    for line in fgets_chunks(&data, 256) {
        let line = c_str(line);
        if line.starts_with(b"E:") && line[2..].starts_with(key) && line.get(2 + kl) == Some(&b'=')
        {
            let l = until_newline(line);
            out = Some(cut(l.get(3 + kl..).unwrap_or(&[]), n).to_vec());
        }
    }
    out
}

/// What the start of the device holds (FS_*); FS_UNKNOWN if it cannot be
/// read.
fn probe_fs(dev: &Path) -> i32 {
    let Ok(f) = File::open(dev) else {
        return FS_UNKNOWN;
    };
    let mut b = AlignedBuf::new(4096);
    match f.read_at(b.as_mut_slice(), 0) {
        Ok(4096) => vol_probe(b.as_slice()),
        _ => FS_UNKNOWN,
    }
}

/// A FUSE driver's mount says only "fuseblk", for exfat-fuse as for ntfs-3g.
/// This asks udev what the device contains (ID_FS_TYPE), or else reads it. None
/// if neither gives an answer.
fn fuseblk_type(m: &MInfo) -> Option<Vec<u8>> {
    let majmin = format!("{}:{}", m.maj, m.min);
    if let Some(t) = udev_prop(majmin.as_bytes(), b"ID_FS_TYPE", 256).filter(|t| !t.is_empty()) {
        return Some(t);
    }
    match probe_fs(path_of(&m.src)) {
        FS_UNKNOWN => None,
        FS_EXFAT => Some(b"exfat".to_vec()),
        FS_NTFS => Some(b"ntfs".to_vec()),
        _ => Some(b"vfat".to_vec()),
    }
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume: its device
/// node, mount point and the folder of the volume mounted there ("/" unless
/// a folder is bind-mounted). Not on NTFS: it takes no copies, and an image that
/// is there has always been opened as an image.
pub fn plat_volume_of(path: &str) -> Option<(String, String, String)> {
    let m = mount_of(path)?;
    if !m.src.starts_with(b"/dev/") {
        return None;
    }
    let t = m.ty.as_slice();
    let fat = |t: &[u8]| t == b"vfat" || t == b"exfat";
    if !fat(t) && t != b"msdos" && (t != b"fuseblk" || !fuseblk_type(&m).is_some_and(|x| fat(&x))) {
        return None;
    }
    Some((json_text(&m.src), json_text(&m.dir), json_text(&m.root)))
}

/// `plat_device_of`: the device node of the mounted volume holding `path`,
/// whatever its file system.
pub fn plat_device_of(path: &str) -> Option<String> {
    mount_of(path)
        .filter(|m| m.src.starts_with(b"/dev/"))
        .map(|m| json_text(&m.src))
}

/// `plat_partition_of`: is the device node `part` a partition of the
/// whole-disk node `disk`?
pub fn plat_partition_of(part: &str, disk: &str) -> bool {
    let (Some(rp), Some(rd)) = (realpath(Path::new(part)), realpath(Path::new(disk))) else {
        return false;
    };
    partition_name_of(rp.as_os_str().as_bytes(), rd.as_os_str().as_bytes())
}

/// `BTRFS_SUPER_MAGIC` (<linux/magic.h>)
const BTRFS_SUPER_MAGIC: u32 = 0x9123_683E;

/// `plat_fstype_of`: file system type name ("ext4", "ntfs", ...) of the
/// volume holding `path`.
pub fn plat_fstype_of(path: &str) -> Option<String> {
    if let Some(m) = mount_of(path) {
        // "fuseblk" says nothing: ntfs-3g, exfat-fuse, ... (None: cannot tell)
        let ty = if m.ty == b"fuseblk" {
            fuseblk_type(&m)?
        } else {
            m.ty
        };
        return Some(json_text(&ty));
    }
    // a device number no mount has (btrfs subvolumes): ask the file system
    // of the path itself; no mount point is stat()ed (see mount_of)
    let c = CString::new(path).ok()?;
    // SAFETY: an all-zero statfs is a valid value for statfs to overwrite.
    let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `sf` a statfs to fill.
    if unsafe { libc::statfs(c.as_ptr(), &mut sf) } != 0 || sf.f_type as u32 != BTRFS_SUPER_MAGIC {
        return None;
    }
    Some("btrfs".to_string())
}

/// Simple uppercase mapping for the scripts people name files in most
/// often: Latin-1, Latin Extended-A, Greek and Cyrillic.
fn fold_upper(c: u32) -> u32 {
    if (u32::from(b'a')..=u32::from(b'z')).contains(&c) {
        return c - 32;
    }
    if c < 0x80 {
        return c;
    }
    if (0xE0..=0xFE).contains(&c) && c != 0xF7 {
        return c - 32;
    }
    if c == 0xFF {
        return 0x178;
    }
    if (0x100..=0x17F).contains(&c) {
        if c == 0x131 {
            return u32::from(b'I');
        }
        if c == 0x17F {
            return u32::from(b'S');
        }
        if (0x139..=0x148).contains(&c) || (0x179..=0x17E).contains(&c) {
            return if c & 1 != 0 { c } else { c - 1 };
        }
        if c == 0x130 || c == 0x138 || c == 0x149 || c == 0x178 {
            return c;
        }
        return c & !1u32;
    }
    if c == 0x3C2 {
        return 0x3A3;
    }
    if (0x3B1..=0x3CB).contains(&c) {
        return c - 32;
    }
    if c == 0x3AC {
        return 0x386;
    }
    if (0x3AD..=0x3AF).contains(&c) {
        return c - 37;
    }
    if c == 0x3CC {
        return 0x38C;
    }
    if c == 0x3CD || c == 0x3CE {
        return c - 63;
    }
    if (0x430..=0x44F).contains(&c) {
        return c - 32;
    }
    if (0x450..=0x45F).contains(&c) {
        return c - 80;
    }
    c
}

/// `plat_names_equal`: file names equal, ignoring case (Latin-1, Greek and
/// Cyrillic case folding as fold_upper)? `a` is a name of the volume, `b`
/// what the user typed (a C string: up to its first NUL). Linux hands out
/// names precomposed, so no Unicode normalization is needed.
pub fn plat_names_equal(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = until_nul(b).as_bytes();
    let (mut p, mut q) = (0, 0);
    while p < a.len() && q < b.len() {
        if fold_upper(utf8_decode(a, &mut p)) != fold_upper(utf8_decode(b, &mut q)) {
            return false;
        }
    }
    p == a.len() && q == b.len()
}

/// Linux hands names out as they are and looks them up the same way.
pub fn plat_composed(name: &str) -> String {
    name.to_string()
}

/// `geteuid() == 0`
pub fn plat_is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// `plat_list_hint`: a hint when `list` finds nothing, or None.
pub fn plat_list_hint() -> Option<&'static str> {
    Some("drives this user cannot read are not listed")
}

/// EFI system partitions are FAT but never what the user means; udev
/// records the partition type GUID.
fn is_esp(name: &[u8]) -> bool {
    let Some(dev) = read_line(&class_block(name, b"/dev"), 32) else {
        return false;
    };
    let Some(t) = udev_prop(&dev, b"ID_PART_ENTRY_TYPE", 64) else {
        return false;
    };
    (t.len() >= 36 && t[..36].eq_ignore_ascii_case(b"c12a7328-f81f-11d2-ba4b-00a0c93ec93b"))
        || t.starts_with(b"0xef")
}

/// The label udev gives the block device `name` (/dev/disk/by-label), as a
/// buffer of `n` bytes holds it, made safe to show.
fn label_for(name: &[u8], n: usize) -> String {
    let Ok(d) = std::fs::read_dir("/dev/disk/by-label") else {
        return String::new();
    };
    for e in d.flatten() {
        let en = e.file_name();
        let en = en.as_bytes();
        if en.starts_with(b".") {
            continue;
        }
        let Ok(t) = std::fs::read_link(e.path()) else {
            continue;
        };
        let t = cut(t.as_os_str().as_bytes(), PATH_MAX);
        if t.is_empty() {
            continue;
        }
        let base = t.rsplit(|&c| c == b'/').next().unwrap_or(t);
        if base != name {
            continue;
        }
        let mut out = Vec::new(); // udev escapes characters as \xNN
        let mut i = 0;
        while i < en.len() && out.len() + 1 < n {
            let hex = |k: usize| en.get(i + k).and_then(|&c| (c as char).to_digit(16));
            match (en[i], en.get(i + 1), hex(2), hex(3)) {
                (b'\\', Some(b'x'), Some(h), Some(l)) => {
                    out.push((h << 4 | l) as u8);
                    i += 4;
                }
                (c, ..) => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        let mut out = json_text(&out);
        sanitize_display(&mut out);
        return out;
    }
    String::new()
}

/// "/sys/class/block/" + `name` + `rest`
fn class_block(name: &[u8], rest: &[u8]) -> PathBuf {
    let mut p = b"/sys/class/block/".to_vec();
    p.extend_from_slice(name);
    p.extend_from_slice(rest);
    PathBuf::from(OsStr::from_bytes(&p))
}

/// `volinfo_t`'s field sizes in C.
const VI_DEV: usize = 128;
const VI_LABEL: usize = 128;
const VI_MOUNT: usize = 512;

/// `list_volumes`: the FAT, exFAT and NTFS volumes (removable ones unless `all`), in
/// the order sysfs lists them.
pub fn list_volumes(all: bool) -> Vec<VolInfo> {
    let mut arr = Vec::new();
    let Ok(d) = std::fs::read_dir("/sys/class/block") else {
        return arr;
    };
    for e in d.flatten() {
        let name = e.file_name();
        let name = name.as_bytes();
        if name.starts_with(b".")
            || name.starts_with(b"ram")
            || name.starts_with(b"zram")
            || name.starts_with(b"dm-")
            || name.starts_with(b"sr")
            || (!all && name.starts_with(b"loop"))
        {
            continue;
        }
        if name.len() + 5 >= VI_DEV {
            continue; // not a name the kernel gives block devices
        }
        let mut devp = b"/dev/".to_vec();
        devp.extend_from_slice(name);
        let mut vi = VolInfo {
            dev: json_text(&devp),
            ..VolInfo::default()
        };
        if let Some(buf) = read_line(&class_block(name, b"/size"), 64) {
            let sectors = std::str::from_utf8(&buf).ok().and_then(|t| t.parse().ok());
            vi.size = sectors.unwrap_or(0u64).wrapping_mul(512);
        }
        if vi.size == 0 {
            continue;
        }
        let buf = read_line(&class_block(name, b"/removable"), 64)
            .or_else(|| read_line(&class_block(name, b"/../removable"), 64))
            .unwrap_or_else(|| b"0".to_vec());
        vi.media_removable = buf.first() == Some(&b'1') || name.starts_with(b"mmcblk");
        vi.removable = vi.media_removable;
        // USB disks whose removable bit is 0 (as udisks, see gui/src/udisks.rs)
        if !vi.removable
            && realpath(&class_block(name, b""))
                .is_some_and(|s| s.as_os_str().as_bytes().windows(4).any(|w| w == b"/usb"))
        {
            vi.removable = true;
        }
        vi.internal = !vi.removable;
        let fs = probe_fs(path_of(&devp));
        if fs == FS_UNKNOWN || is_esp(name) {
            continue;
        }
        vi.fstype = match fs {
            FS_EXFAT => "exFAT",
            FS_NTFS => "NTFS",
            _ => "FAT",
        }
        .to_string();
        vi.label = label_for(name, VI_LABEL);
        mountpoint_of(path_of(&devp), &mut vi.mount, VI_MOUNT);
        if all || vi.removable {
            arr.push(vi);
        }
    }
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The window shows what is written. If it stayed in the page cache, a slow
    /// drive would seem fast and then stand still at 99 %.
    #[test]
    fn a_write_out_leaves_nothing_in_the_page_cache() {
        let p = std::env::temp_dir().join(format!("xfd-writeout-{}", std::process::id()));
        let f = File::create(&p).unwrap();
        f.write_all_at(&vec![7u8; 4 << 20], 0).unwrap();
        plat_write_out(&f, 0, 4 << 20).unwrap();
        // struct cachestat_range { off, len }; struct cachestat { nr_cache,
        // nr_dirty, nr_writeback, nr_evicted, nr_recently_evicted }
        let (range, mut st) = ([0u64, 4 << 20], [0u64; 5]);
        // SAFETY: cachestat(2) (Linux 6.5; 451 on every architecture) reads
        // the first and fills the second.
        let r = unsafe { libc::syscall(451, f.as_raw_fd(), &range, &mut st, 0) };
        std::fs::remove_file(&p).unwrap();
        if r == 0 {
            assert_eq!(st[1..3], [0, 0], "dirty, in writeback");
        }
        // an error is reported, because the fsync after it may not see it
        let f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open("/")
            .unwrap();
        assert!(plat_write_out(&f, 0, 4 << 20).is_err());
    }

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

    #[test]
    fn mountinfo_fields_are_unescaped_like_the_c() {
        assert_eq!(unescape_octal(b"/media/a\\040b\\011c"), b"/media/a b\tc");
        assert_eq!(unescape_octal(b"\\134x\\0"), b"\\x\\0");
        // not octal, or past \377: left as is
        assert_eq!(unescape_octal(b"\\400\\08"), b"\\400\\08");
        // a decoded NUL ends the string C sees
        assert_eq!(unescape_octal(b"ab\\000cd"), b"ab");
    }

    const INFO: &[u8] = b"22 29 0:21 / /proc rw,relatime - proc proc rw\n\
        30 1 8:17 / /media/u/MY\\040USB rw,relatime shared:1 - vfat /dev/sdb1 rw\n\
        31 1 8:17 /sub /mnt/bind rw master:2 - vfat /dev/sdb1 rw\n\
        32 1 8:17 / /media/u/MY\\040USB/x rw - exfat /dev/sdb1 rw\n\
        33 1 8:18 / /media/u/other rw - fuseblk /dev/sdb2 rw\n\
        34 1 8:19 / /broken rw no-dash fields\n";

    #[test]
    fn the_topmost_mount_holding_the_path_is_taken() {
        let m = mount_in(INFO, 8, 17, b"/media/u/MY USB/dir/f.txt").expect("mount");
        assert_eq!(m.dir, b"/media/u/MY USB");
        assert_eq!(
            (m.ty.as_slice(), m.src.as_slice()),
            (&b"vfat"[..], &b"/dev/sdb1"[..])
        );
        assert_eq!(m.root, b"/");
        // a later mount of the same device further in wins
        let m = mount_in(INFO, 8, 17, b"/media/u/MY USB/x/y").expect("mount");
        assert_eq!(m.ty, b"exfat");
        // a bind mount gives the folder of the volume mounted there
        let m = mount_in(INFO, 8, 17, b"/mnt/bind/z").expect("mount");
        assert_eq!(
            (m.root.as_slice(), m.dir.as_slice()),
            (&b"/sub"[..], &b"/mnt/bind"[..])
        );
        // "/media/u/MY USBX" is not under "/media/u/MY USB"
        assert!(mount_in(INFO, 8, 17, b"/media/u/MY USBX").is_none());
        // another device number, or a line without "-"
        assert!(mount_in(INFO, 8, 99, b"/media/u/MY USB").is_none());
        assert!(mount_in(INFO, 8, 19, b"/broken").is_none());
        assert_eq!(
            mount_in(INFO, 0, 21, b"/proc/1").map(|m| m.ty),
            Some(b"proc".to_vec())
        );
    }

    #[test]
    fn device_numbers_scan_like_sscanf() {
        assert_eq!(scan_majmin(b"8:17"), Some((8, 17)));
        assert_eq!(scan_majmin(b"259:3"), Some((259, 3)));
        assert_eq!(scan_majmin(b"8"), None);
        assert_eq!(scan_majmin(b":1"), None);
        assert_eq!(scan_majmin(b"8:"), None);
    }

    #[test]
    fn fgets_pieces_and_first_lines_are_cut_like_the_c() {
        let v: Vec<&[u8]> = fgets_chunks(b"abcdef\ngh", 4).collect();
        assert_eq!(v, [&b"abc"[..], b"def", b"\n", b"gh"]);
        let v: Vec<&[u8]> = fgets_chunks(b"E:A=1\nE:B=2\n", 256).collect();
        assert_eq!(v, [&b"E:A=1\n"[..], b"E:B=2\n"]);
        let dir = std::env::temp_dir().join(format!("xfdefrag-plat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let f = dir.join("rotational");
        std::fs::write(&f, b"1\n").expect("write");
        assert_eq!(read_line(&f, 8), Some(b"1".to_vec()));
        std::fs::write(&f, b"123456789\n").expect("write");
        assert_eq!(read_line(&f, 8), Some(b"1234567".to_vec()));
        std::fs::write(&f, b"").expect("write");
        assert_eq!(read_line(&f, 8), None); // fgets gives nothing
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn names_fold_like_fold_upper_and_nothing_more() {
        assert!(plat_names_equal("Readme.TXT", "README.txt"));
        assert!(plat_names_equal("ÉTÉ", "été"));
        assert!(plat_names_equal("ΣΊΣΥΦΟΣ", "σίσυφος")); // final sigma too
        assert!(plat_names_equal("ПРИВЕТ", "привет"));
        assert!(plat_names_equal("ŁÓDŹ", "łódź"));
        // no full Unicode folding: ß is not SS, and lengths must match
        assert!(!plat_names_equal("STRASSE", "straße"));
        assert!(!plat_names_equal("abc", "abcd"));
        // what the user typed is a C string
        assert!(plat_names_equal("ab", "AB\0cd"));
        assert_eq!(fold_upper(0xFF), 0x178);
        assert_eq!(fold_upper(0x131), u32::from(b'I'));
        assert_eq!(fold_upper(0x13A), 0x139);
        assert_eq!(fold_upper(0x101), 0x100);
    }

    #[test]
    fn partitions_are_judged_on_the_resolved_names() {
        let dir = std::env::temp_dir().join(format!("xfdefrag-part-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dev")).expect("mkdir");
        for n in ["sdb", "sdb1", "loop1", "loop10"] {
            std::fs::write(dir.join("dev").join(n), b"").expect("touch");
        }
        std::os::unix::fs::symlink(dir.join("dev/sdb1"), dir.join("by-label")).expect("link");
        let p = |n: &str| dir.join(n).to_string_lossy().into_owned();
        assert!(plat_partition_of(&p("by-label"), &p("dev/sdb")));
        assert!(!plat_partition_of(&p("dev/loop10"), &p("dev/loop1")));
        assert!(!plat_partition_of(&p("dev/nothing1"), &p("dev/nothing")));
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn the_system_is_asked_through_proc() {
        // /proc is mounted on every Linux this runs on
        assert_eq!(plat_fstype_of("/proc/self").as_deref(), Some("proc"));
        assert_eq!(plat_device_of("/proc"), None); // "proc" is no device node
        assert_eq!(plat_volume_of("/proc"), None);
        assert_eq!(plat_fstype_of("/no/such/path"), None);
        // every volume listed is FAT or exFAT
        for v in list_volumes(true) {
            assert!(["FAT", "exFAT", "NTFS"].contains(&&*v.fstype), "{v:?}");
            assert!(v.dev.starts_with("/dev/") && v.size > 0, "{v:?}");
        }
        assert_eq!(
            plat_list_hint(),
            Some("drives this user cannot read are not listed")
        );
    }

    #[test]
    fn the_old_state_dir_follows_xdg_then_home() {
        let s = |v: &str| Some(std::ffi::OsString::from(v));
        assert_eq!(old_state_dir(s("/s"), s("/h")), "/s/xfdefrag");
        assert_eq!(old_state_dir(None, s("/h")), "/h/.local/state/xfdefrag");
        assert_eq!(old_state_dir(None, None), "/var/lib/xfdefrag");
    }
}
