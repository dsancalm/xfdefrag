//! platform_linux.c: mount detection through /proc, exclusive opens, block
//! device ioctls and volume discovery through sysfs.

use std::cell::Cell;
use std::ffi::{CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

use super::VolInfo;
use crate::disk::{Disk, DISK_RW, MEDIA_HDD, MEDIA_SOLID, MEDIA_UNKNOWN};
use crate::out::json_text;
use crate::util::{sanitize_display, utf8_decode, AlignedBuf};
use crate::vol::{vol_probe, FS_EXFAT, FS_UNKNOWN};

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
fn mountpoint_of(spec: &Path, mnt: &mut String, n: usize) -> i32 {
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
            *mnt = json_text(cut(&me.dir, n));
            return 1;
        }
    }
    0
}

/// Is a device mounted, or one stacked on it (kpartx/device-mapper)?
fn dev_or_holder_mounted(name: &[u8], mnt: &mut String, n: usize) -> i32 {
    let mut p = b"/dev/".to_vec();
    p.extend_from_slice(name);
    if mountpoint_of(path_of(&p), mnt, n) != 0 {
        return 1;
    }
    let mut h = b"/sys/block/".to_vec();
    h.extend_from_slice(name);
    h.extend_from_slice(b"/holders");
    let Ok(dir) = std::fs::read_dir(path_of(&h)) else {
        return 0;
    };
    for de in dir.flatten() {
        let name = de.file_name();
        if !name.as_bytes().starts_with(b".") && dev_or_holder_mounted(name.as_bytes(), mnt, n) != 0
        {
            return 1;
        }
    }
    0
}

/// An image file: mounted through a loop device (or something stacked on
/// it), or directly by a driver that names the file as its source (FUSE)?
fn image_mountpoint(path: &Path, mnt: &mut String, n: usize) -> i32 {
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
            *mnt = json_text(cut(&me.dir, n));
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
        let Some(back) = read_line(path_of(&p), PATH_MAX) else {
            continue;
        };
        if std::fs::metadata(path_of(&back))
            .is_ok_and(|s2| s2.dev() == st.dev() && s2.ino() == st.ino())
        {
            // as the C: another loop device of the same image may be the
            // mounted one
            let found = dev_or_holder_mounted(name, mnt, n);
            if found != 0 {
                return found;
            }
        }
    }
    0
}

/// `disk_t.mountpoint`'s size in C.
const MOUNTPOINT_SIZE: usize = 1024;

/// `plat_mountpoint`: is `d` (or, for a whole disk, one of its partitions;
/// for an image, the image) mounted? 1 and `mnt`, 0, or -1: cannot tell
/// (macOS only).
pub fn plat_mountpoint(d: &Disk, mnt: &mut String) -> i32 {
    if d.is_dev {
        mountpoint_of(Path::new(&d.path), mnt, MOUNTPOINT_SIZE)
    } else {
        image_mountpoint(Path::new(&d.path), mnt, MOUNTPOINT_SIZE)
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

/// `s[strcspn(s, "\n")] = 0`, of a C string (which ends at a NUL).
fn until_newline(s: &[u8]) -> &[u8] {
    until_newline_or_nul(s, true)
}

/// What C sees of `s` as a string: up to its first NUL (and, with
/// `newline`, its first newline).
fn until_newline_or_nul(s: &[u8], newline: bool) -> &[u8] {
    let e = s
        .iter()
        .position(|&c| c == 0 || (newline && c == b'\n'))
        .unwrap_or(s.len());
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
    let s = until_newline_or_nul(s, false);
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

/// C's isspace in the "C" locale.
fn is_c_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

/// `strtoul`'s number at the start of `s` (after blanks, with a sign), and
/// what follows it; None if there are no digits. Too big: the maximum.
fn strtou64(s: &[u8]) -> Option<(u64, &[u8])> {
    let mut i = 0;
    while i < s.len() && is_c_space(s[i]) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let start = i;
    let mut v: u64 = 0;
    let mut over = false;
    while let Some(&c) = s.get(i).filter(|c| c.is_ascii_digit()) {
        match v
            .checked_mul(10)
            .and_then(|x| x.checked_add(u64::from(c - b'0')))
        {
            Some(x) => v = x,
            None => over = true,
        }
        i += 1;
    }
    if i == start {
        return None;
    }
    let v = if over {
        u64::MAX
    } else if neg {
        v.wrapping_neg()
    } else {
        v
    };
    Some((v, &s[i..]))
}

/// `sscanf(s, "%u:%u", &ma, &mi) == 2`
fn scan_majmin(s: &[u8]) -> Option<(u32, u32)> {
    let (ma, rest) = strtou64(s)?;
    let rest = rest.strip_prefix(b":")?;
    let (mi, _) = strtou64(rest)?;
    // %u keeps the low 32 bits of strtoul's value
    Some((ma as u32, mi as u32))
}

/// `mount_of` on the text of /proc/self/mountinfo, for the file system with
/// device number `dmaj:dmin` and the resolved path `real`: the last mount
/// listed (the topmost) whose mount point holds the path.
fn mount_in(info: &[u8], dmaj: u32, dmin: u32, real: &[u8]) -> Option<MInfo> {
    let mut found = None;
    for line in info.split_inclusive(|&c| c == b'\n') {
        // ID PARENT MAJ:MIN ROOT DIR OPTIONS [OPTIONAL...] - TYPE SOURCE SUPEROPTIONS
        let line = until_newline_or_nul(line, false);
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
        let line = until_newline_or_nul(line, false);
        if line.starts_with(b"E:") && line[2..].starts_with(key) && line.get(2 + kl) == Some(&b'=')
        {
            let l = until_newline(line);
            out = Some(cut(l.get(3 + kl..).unwrap_or(&[]), n).to_vec());
        }
    }
    out
}

/// What udev says the device holds (ID_FS_TYPE), if it knows.
fn udev_fstype(m: &MInfo, n: usize) -> Option<Vec<u8>> {
    let mm = format!("{}:{}", m.maj, m.min);
    udev_prop(mm.as_bytes(), b"ID_FS_TYPE", n)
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

/// A FUSE driver's mount says only "fuseblk", for exfat-fuse as for
/// ntfs-3g: ask udev what the device holds, or else look at it. None if
/// neither tells.
fn fuseblk_type(m: &MInfo) -> Option<Vec<u8>> {
    if let Some(t) = udev_fstype(m, 256).filter(|t| !t.is_empty()) {
        return Some(t);
    }
    match probe_fs(path_of(&m.src)) {
        FS_UNKNOWN => None,
        FS_EXFAT => Some(b"exfat".to_vec()),
        _ => Some(b"vfat".to_vec()),
    }
}

fn fuseblk_is_fat(m: &MInfo) -> bool {
    fuseblk_type(m).is_some_and(|x| x == b"vfat" || x == b"exfat")
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume: its device
/// node, mount point and the folder of the volume mounted there ("/" unless
/// a folder is bind-mounted).
pub fn plat_volume_of(path: &str, dev: &mut String, mnt: &mut String, root: &mut String) -> bool {
    let Some(m) = mount_of(path) else {
        return false;
    };
    if !m.src.starts_with(b"/dev/") {
        return false;
    }
    let t = m.ty.as_slice();
    if t != b"vfat" && t != b"exfat" && t != b"msdos" && (t != b"fuseblk" || !fuseblk_is_fat(&m)) {
        return false;
    }
    *dev = json_text(&m.src);
    *mnt = json_text(&m.dir);
    *root = json_text(&m.root);
    true
}

/// `plat_device_of`: the device node of the mounted volume holding `path`,
/// whatever its file system.
pub fn plat_device_of(path: &str, dev: &mut String) -> bool {
    match mount_of(path) {
        Some(m) if m.src.starts_with(b"/dev/") => {
            *dev = json_text(&m.src);
            true
        }
        _ => false,
    }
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
pub fn plat_fstype_of(path: &str, out: &mut String) -> bool {
    if let Some(m) = mount_of(path) {
        // "fuseblk" says nothing: ntfs-3g, exfat-fuse, ...
        let ty = if m.ty == b"fuseblk" {
            match fuseblk_type(&m) {
                Some(t) => t,
                None => return false, // cannot tell
            }
        } else {
            m.ty
        };
        *out = json_text(&ty);
        return true;
    }
    // a device number no mount has (btrfs subvolumes): ask the file system
    // of the path itself; no mount point is stat()ed (see mount_of)
    let Ok(c) = CString::new(path) else {
        return false;
    };
    // SAFETY: an all-zero statfs is a valid value for statfs to overwrite.
    let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `sf` a statfs to fill.
    if unsafe { libc::statfs(c.as_ptr(), &mut sf) } != 0 || sf.f_type as u32 != BTRFS_SUPER_MAGIC {
        return false;
    }
    *out = "btrfs".to_string();
    true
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
    let b = until_newline_or_nul(b.as_bytes(), false);
    let (mut p, mut q) = (0, 0);
    while p < a.len() && q < b.len() {
        if fold_upper(utf8_decode(a, &mut p)) != fold_upper(utf8_decode(b, &mut q)) {
            return false;
        }
    }
    p == a.len() && q == b.len()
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

thread_local! {
    /// C's `static bool list_denied`, per run: each run has its own thread
    /// (ADR-006).
    static LIST_DENIED: Cell<bool> = const { Cell::new(false) };
}

/// `plat_list_denied`: the last `list_volumes` skipped devices this user
/// cannot read.
pub fn plat_list_denied() -> bool {
    LIST_DENIED.with(Cell::get)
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

/// `access(p, R_OK)` fails with EACCES or EPERM.
fn read_denied(p: &[u8]) -> bool {
    let Ok(c) = CString::new(p) else {
        return false;
    };
    // SAFETY: `c` is a NUL-terminated path.
    if unsafe { libc::access(c.as_ptr(), libc::R_OK) } == 0 {
        return false;
    }
    let e = std::io::Error::last_os_error().raw_os_error();
    e == Some(libc::EACCES) || e == Some(libc::EPERM)
}

/// `volinfo_t`'s field sizes in C.
const VI_DEV: usize = 128;
const VI_LABEL: usize = 128;
const VI_MOUNT: usize = 512;

/// `list_volumes`: the FAT/exFAT volumes (removable ones unless `all`), in
/// the order sysfs lists them.
pub fn list_volumes(all: bool) -> Vec<VolInfo> {
    let mut arr = Vec::new();
    LIST_DENIED.with(|c| c.set(false));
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
            vi.size = strtou64(&buf).map_or(0, |(v, _)| v).wrapping_mul(512);
        }
        if vi.size == 0 {
            continue;
        }
        let buf = read_line(&class_block(name, b"/removable"), 64)
            .or_else(|| read_line(&class_block(name, b"/../removable"), 64))
            .unwrap_or_else(|| b"0".to_vec());
        vi.removable = buf.first() == Some(&b'1') || name.starts_with(b"mmcblk");
        // USB disks whose removable bit is 0 (as udisks, see gui/src-tauri/src/udisks.rs)
        if !vi.removable
            && realpath(&class_block(name, b""))
                .is_some_and(|s| s.as_os_str().as_bytes().windows(4).any(|w| w == b"/usb"))
        {
            vi.removable = true;
        }
        vi.internal = !vi.removable;
        let fs = probe_fs(path_of(&devp));
        if fs == FS_UNKNOWN && (all || vi.removable) && read_denied(&devp) {
            LIST_DENIED.with(|c| c.set(true));
        }
        if fs == FS_UNKNOWN || is_esp(name) {
            continue;
        }
        vi.fstype = if fs == FS_EXFAT { "exFAT" } else { "FAT" }.to_string();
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
        assert_eq!(scan_majmin(b" 259:3x"), Some((259, 3)));
        assert_eq!(scan_majmin(b"8"), None);
        assert_eq!(scan_majmin(b":1"), None);
        assert_eq!(strtou64(b" 123\n").map(|r| r.0), Some(123));
        assert_eq!(
            strtou64(b"99999999999999999999").map(|r| r.0),
            Some(u64::MAX)
        );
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
        let mut t = String::new();
        assert!(plat_fstype_of("/proc/self", &mut t));
        assert_eq!(t, "proc");
        let (mut d, mut m, mut r) = (String::new(), String::new(), String::new());
        assert!(!plat_device_of("/proc", &mut d)); // "proc" is no device node
        assert!(!plat_volume_of("/proc", &mut d, &mut m, &mut r));
        assert!(!plat_fstype_of("/no/such/path", &mut t));
        // every volume listed is FAT or exFAT
        for v in list_volumes(true) {
            assert!(v.fstype == "FAT" || v.fstype == "exFAT", "{v:?}");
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
