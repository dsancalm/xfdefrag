//! platform_macos.c: device names, raw devices, disk ioctls and, through
//! CoreFoundation/IOKit/DiskArbitration, hdiutil's plist, the medium type and
//! the volume list. Authorization Services and authopen are not ported
//! (ADR-003), because the app opens the drive and passes `--fd`.

use std::ffi::{c_char, c_int, c_void, CStr, CString, OsStr};
use std::fs::{File, OpenOptions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};

use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex};
use core_foundation_sys::base::{
    kCFAllocatorDefault, CFAllocatorRef, CFComparisonResult, CFGetTypeID, CFIndex, CFRelease,
    CFTypeID, CFTypeRef,
};
use core_foundation_sys::data::CFDataCreate;
use core_foundation_sys::dictionary::{
    CFDictionaryGetTypeID, CFDictionaryGetValue, CFDictionaryRef, CFMutableDictionaryRef,
};
use core_foundation_sys::number::{
    kCFNumberLongLongType, CFBooleanGetTypeID, CFBooleanGetValue, CFNumberGetTypeID,
    CFNumberGetValue,
};
use core_foundation_sys::propertylist::{kCFPropertyListImmutable, CFPropertyListCreateWithData};
use core_foundation_sys::string::{
    kCFCompareCaseInsensitive, kCFCompareNonliteral, kCFStringEncodingUTF8,
    kCFStringNormalizationFormC, CFStringCompare, CFStringCreateMutableCopy,
    CFStringCreateWithBytes, CFStringGetCString, CFStringGetFileSystemRepresentation,
    CFStringGetTypeID, CFStringNormalize, CFStringRef,
};
use core_foundation_sys::url::{CFURLGetFileSystemRepresentation, CFURLGetTypeID};

use super::VolInfo;
use crate::disk::{Disk, DISK_RW, MEDIA_HDD, MEDIA_SOLID, MEDIA_UNKNOWN};
use crate::out::json_text;
use crate::util::until_nul;

// <sys/disk.h>: _IOR('d', 24, uint32_t), _IOR('d', 25, uint64_t),
// _IOW('d', 22, dk_synchronize_t) (24 bytes). Computed from the macros, not
// taken from a header; nothing checks them on a Mac (an ioctl error is
// ignored, HANDOFF.md).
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

// ------------------------------------------------------------------
// CoreFoundation, IOKit and DiskArbitration (research/macos-ffi.md)
// ------------------------------------------------------------------

/// `io_object_t` (= `mach_port_t`, IOTypes.h); 0 is none.
type IoObject = u32;
/// `MACH_PORT_NULL`: the default main port (IOKitLib.h).
const MAIN_PORT: u32 = 0;
/// `KERN_SUCCESS`
const KERN_SUCCESS: c_int = 0;
/// `kIORegistryIterateRecursively | kIORegistryIterateParents` (IOKitKeys.h)
const ITERATE_RECURSIVELY_PARENTS: u32 = 1 | 2;

#[repr(C)]
struct DASession(c_void);
#[repr(C)]
struct DADisk(c_void);

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOBSDNameMatching(
        main_port: u32,
        options: u32,
        bsd_name: *const c_char,
    ) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingService(main_port: u32, matching: CFDictionaryRef) -> IoObject;
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: CFDictionaryRef,
        existing: *mut IoObject,
    ) -> c_int;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> c_int;
    fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
    fn IORegistryEntrySearchCFProperty(
        entry: IoObject,
        plane: *const c_char,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
}

#[link(name = "DiskArbitration", kind = "framework")]
extern "C" {
    fn DASessionCreate(allocator: CFAllocatorRef) -> *const DASession;
    fn DADiskCreateFromBSDName(
        allocator: CFAllocatorRef,
        session: *const DASession,
        name: *const c_char,
    ) -> *const DADisk;
    fn DADiskCopyDescription(disk: *const DADisk) -> CFDictionaryRef;
    static kDADiskDescriptionVolumeKindKey: CFStringRef;
    static kDADiskDescriptionMediaContentKey: CFStringRef;
    static kDADiskDescriptionVolumeNameKey: CFStringRef;
    static kDADiskDescriptionMediaSizeKey: CFStringRef;
    static kDADiskDescriptionVolumePathKey: CFStringRef;
    static kDADiskDescriptionDeviceInternalKey: CFStringRef;
    static kDADiskDescriptionMediaRemovableKey: CFStringRef;
    static kDADiskDescriptionMediaEjectableKey: CFStringRef;
}

/// A CoreFoundation object this code owns (from a Create or Copy call),
/// released when dropped; may be null.
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: we own one reference to this object.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// A CFString of `s` (UTF-8), null if CF rejects the bytes (CFSTR in C).
fn cfstring(s: &[u8]) -> Cf {
    // SAFETY: `s` is valid for `s.len()` bytes; the result is owned by Cf.
    Cf(unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as CFIndex,
            kCFStringEncodingUTF8,
            0,
        )
    } as CFTypeRef)
}

/// `x` is a CF object of type `id`.
fn type_is(x: CFTypeRef, id: CFTypeID) -> bool {
    // SAFETY: `x` is a live CF object (checked not null).
    !x.is_null() && unsafe { CFGetTypeID(x) } == id
}

/// The value of `key` in the dictionary `d` (not owned), or null.
fn dict_get(d: CFTypeRef, key: CFTypeRef) -> CFTypeRef {
    if key.is_null() {
        return std::ptr::null();
    }
    // SAFETY: `d` is a live CFDictionary (callers check its type) and `key`
    // a live CF object.
    unsafe { CFDictionaryGetValue(d as CFDictionaryRef, key) }
}

/// The C string in `buf`: up to its first NUL.
fn c_bytes(buf: &[c_char]) -> Vec<u8> {
    buf.iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect()
}

/// `CFStringGetCString(s, buf, n, UTF-8)` into a zeroed buffer of `n`
/// bytes, and what C then reads there.
fn cf_cstring(s: CFTypeRef, n: usize) -> (bool, Vec<u8>) {
    let mut buf = vec![0 as c_char; n];
    // SAFETY: `s` is a live CFString (callers check) and `buf` holds `n` bytes.
    let ok = unsafe {
        CFStringGetCString(
            s as CFStringRef,
            buf.as_mut_ptr(),
            n as CFIndex,
            kCFStringEncodingUTF8,
        )
    } != 0;
    (ok, c_bytes(&buf))
}

/// `cfstr`: a CFString as a buffer of `n` bytes holds it, "" if `s` is not
/// one.
fn cfstr(s: CFTypeRef, n: usize) -> String {
    // SAFETY: a type id query has no preconditions.
    if !type_is(s, unsafe { CFStringGetTypeID() }) {
        return String::new();
    }
    json_text(&cf_cstring(s, n).1)
}

/// `cfbool`: a CFBoolean that is true.
fn cfbool(b: CFTypeRef) -> bool {
    // SAFETY: `b` is a live CFBoolean once its type is checked.
    type_is(b, unsafe { CFBooleanGetTypeID() }) && unsafe { CFBooleanGetValue(b as _) }
}

/// `same_file`: the CFString `path` names the file of `st`.
fn same_file(path: CFTypeRef, st: &std::fs::Metadata) -> bool {
    // SAFETY: a type id query has no preconditions.
    if !type_is(path, unsafe { CFStringGetTypeID() }) {
        return false;
    }
    let mut p = vec![0 as c_char; libc::PATH_MAX as usize];
    // SAFETY: `path` is a live CFString and `p` holds PATH_MAX bytes.
    let ok = unsafe {
        CFStringGetFileSystemRepresentation(path as CFStringRef, p.as_mut_ptr(), p.len() as CFIndex)
    } != 0;
    let p = c_bytes(&p);
    ok && std::fs::metadata(OsStr::from_bytes(&p))
        .is_ok_and(|s2| s2.dev() == st.dev() && s2.ino() == st.ino())
}

/// `disk_t.mountpoint`'s size in C.
const MOUNTPOINT_SIZE: usize = 1024;

/// 'hdiutil info' could not tell (it failed): -1 for a write, which
/// disk_open refuses; a read goes ahead.
fn image_unknown(writable: bool) -> i32 {
    if writable {
        -1
    } else {
        0
    }
}

/// An image file attached with hdiutil (Finder does it on a double-click):
/// is one of its volumes mounted? Asks 'hdiutil info -plist'; -1 for a
/// write when it cannot tell.
fn image_mountpoint(path: &str, writable: bool, mnt: &mut String) -> i32 {
    let Ok(st) = std::fs::metadata(path) else {
        return 0;
    };
    // popen("/usr/bin/hdiutil info -plist 2>/dev/null") and pclose() == 0
    let out = Command::new("/usr/bin/hdiutil")
        .args(["info", "-plist"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        return image_unknown(writable);
    };
    // SAFETY: the bytes are valid for their length; the result is owned.
    let data = Cf(unsafe {
        CFDataCreate(
            kCFAllocatorDefault,
            out.stdout.as_ptr(),
            out.stdout.len() as CFIndex,
        )
    } as CFTypeRef);
    if data.0.is_null() {
        return image_unknown(writable);
    }
    // SAFETY: `data` is a live CFData; no format or error is asked for.
    let pl = Cf(unsafe {
        CFPropertyListCreateWithData(
            kCFAllocatorDefault,
            data.0 as _,
            kCFPropertyListImmutable,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    });
    drop(data);
    // SAFETY: type id queries have no preconditions.
    let (dict_id, array_id, string_id) = unsafe {
        (
            CFDictionaryGetTypeID(),
            CFArrayGetTypeID(),
            CFStringGetTypeID(),
        )
    };
    if !type_is(pl.0, dict_id) {
        return image_unknown(writable);
    }
    let (k_images, k_path, k_ents, k_mp) = (
        cfstring(b"images"),
        cfstring(b"image-path"),
        cfstring(b"system-entities"),
        cfstring(b"mount-point"),
    );
    // the CFArray `a`'s length, 0 if it is not an array
    let count = |a: CFTypeRef| -> CFIndex {
        if type_is(a, array_id) {
            // SAFETY: `a` is a live CFArray.
            unsafe { CFArrayGetCount(a as _) }
        } else {
            0
        }
    };
    // SAFETY (for `at`): `a` is a live CFArray and `i` below its count.
    let at =
        |a: CFTypeRef, i: CFIndex| -> CFTypeRef { unsafe { CFArrayGetValueAtIndex(a as _, i) } };
    let imgs = dict_get(pl.0, k_images.0);
    let ni = count(imgs);
    for i in 0..ni {
        let im = at(imgs, i);
        if !type_is(im, dict_id) || !same_file(dict_get(im, k_path.0), &st) {
            continue;
        }
        let ents = dict_get(im, k_ents.0);
        let ne = count(ents);
        for e in 0..ne {
            let en = at(ents, e);
            let mp = if type_is(en, dict_id) {
                dict_get(en, k_mp.0)
            } else {
                std::ptr::null()
            };
            if type_is(mp, string_id) {
                let (ok, m) = cf_cstring(mp, MOUNTPOINT_SIZE);
                *mnt = if ok { json_text(&m) } else { "?".to_string() };
                return 1;
            }
        }
    }
    0
}

/// What getmntinfo(MNT_NOWAIT) gives, in a buffer of our own (getmntinfo
/// shares a static one, not thread-safe: research/macos-ffi.md, point 4):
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
/// not open fails (EACCES): authopen is the app's (ADR-015).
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
    "Try again and allow access when the system asks for it."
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

/// This never happens here, because macOS does not open for writing a device
/// that refuses writes (EACCES, dkopen in IOMediaBSDClient.cpp).
pub fn plat_read_only(_: &File) -> bool {
    false
}

/// `plat_sync`: write barrier including the drive's cache.
pub fn plat_sync(d: &Disk) -> std::io::Result<()> {
    let Some(f) = d.fd.as_ref() else {
        return Err(std::io::Error::from_raw_os_error(libc::EBADF));
    };
    if !d.is_dev {
        return plat_fsync_file(f);
    }
    let fd = f.as_raw_fd();
    // SAFETY: fsync on a descriptor this File owns.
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

/// `plat_write_out`: nothing to do, the raw device has no cache.
pub fn plat_write_out(_f: &File, _abs: u64, _len: u64) -> std::io::Result<()> {
    Ok(())
}

/// The image opened again to read it from the media: not needed.
pub fn plat_open_media(_d: &Disk) -> std::io::Result<Option<File>> {
    Ok(None)
}

/// Reads from the media. None, for the usual read: nothing is cached.
pub fn plat_read_media(_d: &Disk, _buf: &mut [u8], _off: u64) -> Option<std::io::Result<()>> {
    None
}

/// `plat_fsync_file`: durable fsync (F_FULLFSYNC, else fsync).
pub fn plat_fsync_file(f: &File) -> std::io::Result<()> {
    let fd = f.as_raw_fd();
    // SAFETY: F_FULLFSYNC on a descriptor this File owns.
    if unsafe { libc::fcntl(fd, libc::F_FULLFSYNC) } == 0 {
        return Ok(());
    }
    // SAFETY: as above.
    if unsafe { libc::fsync(fd) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// `characteristic`: a string from the first dictionary `dict` found on
/// the device or above it, e.g. "Device Characteristics" / "Medium Type"
/// (IOStorageDeviceCharacteristics.h), as a buffer of `n` bytes holds it.
fn characteristic(media: IoObject, dict: &[u8], key: &[u8], n: usize) -> String {
    let (dk, kk) = (cfstring(dict), cfstring(key));
    // SAFETY: `media` is a live registry entry and `dk` a CFString; the
    // result is owned.
    let c = Cf(unsafe {
        IORegistryEntrySearchCFProperty(
            media,
            c"IOService".as_ptr(),
            dk.0 as CFStringRef,
            kCFAllocatorDefault,
            ITERATE_RECURSIVELY_PARENTS,
        )
    });
    // SAFETY: a type id query has no preconditions.
    if type_is(c.0, unsafe { CFDictionaryGetTypeID() }) {
        cfstr(dict_get(c.0, kk.0), n)
    } else {
        String::new()
    }
}

/// `plat_media`: MEDIA_*: the drive's "Medium Type" (Solid State /
/// Rotational), and its interconnect: an SD slot is flash, a "Virtual
/// Interface" or a "File" is a disk image. Images are MEDIA_UNKNOWN.
pub fn plat_media(d: &Disk) -> i32 {
    if !d.is_dev || d.bsd.is_empty() {
        return MEDIA_UNKNOWN;
    }
    let Ok(bsd) = CString::new(d.bsd.as_bytes()) else {
        return MEDIA_UNKNOWN;
    };
    // SAFETY: `bsd` is a C string; IOServiceGetMatchingService consumes the
    // matching dictionary.
    let media = unsafe {
        IOServiceGetMatchingService(
            MAIN_PORT,
            IOBSDNameMatching(MAIN_PORT, 0, bsd.as_ptr()) as CFDictionaryRef,
        )
    };
    if media == 0 {
        return MEDIA_UNKNOWN;
    }
    let link = characteristic(
        media,
        b"Protocol Characteristics",
        b"Physical Interconnect",
        64,
    );
    let place = characteristic(
        media,
        b"Protocol Characteristics",
        b"Physical Interconnect Location",
        64,
    );
    let kind = characteristic(media, b"Device Characteristics", b"Medium Type", 64);
    // SAFETY: we own `media`.
    unsafe { IOObjectRelease(media) };
    if link == "Virtual Interface" || place == "File" {
        return MEDIA_UNKNOWN;
    }
    if link == "Secure Digital" || kind == "Solid State" {
        return MEDIA_SOLID;
    }
    if kind == "Rotational" {
        MEDIA_HDD
    } else {
        MEDIA_UNKNOWN
    }
}

/// `plat_old_state_dir`: where earlier versions kept the journal; only read.
pub fn plat_old_state_dir() -> String {
    match std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        Some(h) => format!(
            "{}/Library/Application Support/xfdefrag",
            json_text(h.as_bytes())
        ),
        None => "/var/db/xfdefrag".to_string(),
    }
}

/// `statfs(path, &sf) == 0`
fn statfs_of(path: &str) -> Option<libc::statfs> {
    let c = CString::new(path).ok()?;
    // SAFETY: an all-zero statfs is a valid value for statfs to overwrite.
    let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `sf` a statfs to fill
    // (libc links statfs$INODE64 on x86_64, research/macos-ffi.md point 3).
    (unsafe { libc::statfs(c.as_ptr(), &mut sf) } == 0).then_some(sf)
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume (not NTFS, as
/// on Linux): its device node, mount point and the folder of the volume mounted
/// there ("/").
pub fn plat_volume_of(path: &str) -> Option<(String, String, String)> {
    let sf = statfs_of(path)?;
    let ty = c_bytes(&sf.f_fstypename);
    if ty != b"exfat" && ty != b"msdos" {
        return None;
    }
    let from = c_bytes(&sf.f_mntfromname);
    if !from.starts_with(b"/dev/disk") {
        return None;
    }
    Some((
        json_text(&from),
        json_text(&c_bytes(&sf.f_mntonname)),
        "/".to_string(),
    ))
}

/// `plat_device_of`: the device node of the mounted volume holding `path`.
pub fn plat_device_of(path: &str) -> Option<String> {
    let from = c_bytes(&statfs_of(path)?.f_mntfromname);
    from.starts_with(b"/dev/disk").then(|| json_text(&from))
}

/// `plat_partition_of`: is the device node `part` a partition of `disk`
/// (disk4s1 of disk4)?
pub fn plat_partition_of(part: &str, disk: &str) -> bool {
    // the names as C's 64-byte buffers hold them (they are ASCII)
    let (Some(mut p), Some(mut w)) = (bsd_name(part), bsd_name(disk)) else {
        return false;
    };
    p.truncate(63);
    w.truncate(63);
    if w[4..].contains('s') {
        return false;
    }
    p.starts_with(&w) && p.as_bytes().get(w.len()) == Some(&b's')
}

/// `plat_fstype_of`: file system type name of the volume holding `path`.
pub fn plat_fstype_of(path: &str) -> Option<String> {
    Some(json_text(&c_bytes(&statfs_of(path)?.f_fstypename)))
}

/// `plat_names_equal`: names equal ignoring case and Unicode composition
/// (CoreFoundation's comparison, research/macos-ffi.md point 10)? `a` is a
/// name of the volume, `b` what the user typed (a C string: up to its first
/// NUL).
pub fn plat_names_equal(a: &str, b: &str) -> bool {
    let x = cfstring(a.as_bytes());
    let y = cfstring(until_nul(b).as_bytes());
    if x.0.is_null() || y.0.is_null() {
        return false;
    }
    // SAFETY: both are live CFStrings.
    let r = unsafe {
        CFStringCompare(
            x.0 as CFStringRef,
            y.0 as CFStringRef,
            kCFCompareCaseInsensitive | kCFCompareNonliteral,
        )
    };
    r == CFComparisonResult::EqualTo
}

/// `name` with its accents precomposed, as FAT and exFAT keep names: macOS
/// hands them out decomposed, and its FAT driver looks them up precomposed
/// (msdosfs_lookup.c), so a file left decomposed could not be opened.
pub fn plat_composed(name: &str) -> String {
    let x = cfstring(name.as_bytes());
    if x.0.is_null() {
        return name.to_string();
    }
    // SAFETY: `x` is a live CFString; the copy is owned by Cf.
    let m = unsafe { CFStringCreateMutableCopy(kCFAllocatorDefault, 0, x.0 as CFStringRef) };
    let owned = Cf(m as CFTypeRef);
    if owned.0.is_null() {
        return name.to_string();
    }
    // SAFETY: `m` is the live mutable CFString of `owned`.
    unsafe { CFStringNormalize(m, kCFStringNormalizationFormC) };
    // composed is never longer than 3 times the bytes given
    let (ok, b) = cf_cstring(owned.0, name.len() * 3 + 1);
    String::from_utf8(b)
        .ok()
        .filter(|_| ok)
        .unwrap_or_else(|| name.to_string())
}

/// `geteuid() == 0`
pub fn plat_is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// `plat_list_hint`: None: DiskArbitration sees every disk.
pub fn plat_list_hint() -> Option<&'static str> {
    None
}

/// `volinfo_t`'s field sizes in C.
const VI_DEV: usize = 128;
const VI_LABEL: usize = 128;
const VI_MOUNT: usize = 512;

/// `list_volumes`: the FAT/exFAT volumes (removable ones unless `all`), in
/// the order IOKit lists the media.
pub fn list_volumes(all: bool) -> Vec<VolInfo> {
    let mut arr = Vec::new();
    // SAFETY: the result is owned by Cf.
    let s = Cf(unsafe { DASessionCreate(kCFAllocatorDefault) } as CFTypeRef);
    if s.0.is_null() {
        return arr;
    }
    let mut it: IoObject = 0;
    // SAFETY: IOServiceGetMatchingServices consumes the matching dictionary
    // and writes the iterator to `it`.
    if unsafe {
        IOServiceGetMatchingServices(
            MAIN_PORT,
            IOServiceMatching(c"IOMedia".as_ptr()) as CFDictionaryRef,
            &mut it,
        )
    } != KERN_SUCCESS
    {
        return arr;
    }
    // SAFETY: type id queries have no preconditions.
    let (number_id, url_id) = unsafe { (CFNumberGetTypeID(), CFURLGetTypeID()) };
    let bsd_key = cfstring(b"BSD Name"); // kIOBSDNameKey
    let key = |k: &CFStringRef| -> CFTypeRef { *k as CFTypeRef };
    loop {
        // SAFETY: `it` is our iterator (0 if there were no matches: then
        // IOIteratorNext gives 0, as in C).
        let o = unsafe { IOIteratorNext(it) };
        if o == 0 {
            break;
        }
        // SAFETY: `o` is a live registry entry; the result is owned.
        let bsd = Cf(unsafe {
            IORegistryEntryCreateCFProperty(o, bsd_key.0 as CFStringRef, kCFAllocatorDefault, 0)
        });
        // the name as C's 64-byte buffer holds it (bytes: it is passed on)
        // SAFETY: a type id query has no preconditions.
        let name = if type_is(bsd.0, unsafe { CFStringGetTypeID() }) {
            cf_cstring(bsd.0, 64).1
        } else {
            Vec::new()
        };
        let cname = CString::new(name.as_slice())
            .ok()
            .filter(|_| !name.is_empty());
        let dk = Cf(match &cname {
            // SAFETY: `s` is our session and `c` a C string; owned result.
            Some(c) => {
                (unsafe { DADiskCreateFromBSDName(kCFAllocatorDefault, s.0 as _, c.as_ptr()) })
                    as CFTypeRef
            }
            None => std::ptr::null(),
        });
        let d = Cf(if dk.0.is_null() {
            std::ptr::null()
        } else {
            // SAFETY: `dk` is a live DADisk; owned result.
            unsafe { DADiskCopyDescription(dk.0 as _) as CFTypeRef }
        });
        // SAFETY: DiskArbitration's keys are constant CFStrings.
        let k = unsafe {
            [
                key(&kDADiskDescriptionVolumeKindKey),
                key(&kDADiskDescriptionMediaContentKey),
                key(&kDADiskDescriptionVolumeNameKey),
                key(&kDADiskDescriptionMediaSizeKey),
                key(&kDADiskDescriptionVolumePathKey),
                key(&kDADiskDescriptionDeviceInternalKey),
                key(&kDADiskDescriptionMediaRemovableKey),
                key(&kDADiskDescriptionMediaEjectableKey),
            ]
        };
        let get = |i: usize| -> CFTypeRef {
            if d.0.is_null() {
                std::ptr::null()
            } else {
                dict_get(d.0, k[i])
            }
        };
        let fs = match &*cfstr(get(0), 32) {
            "exfat" => Some("exFAT"),
            "msdos" => Some("FAT"),
            "ntfs" => Some("NTFS"),
            _ => None,
        };
        let content = cfstr(get(1), 64);
        let esp = content == "C12A7328-F81F-11D2-BA4B-00A0C93EC93B" || content == "EFI";
        if let (false, Some(fs)) = (esp, fs) {
            let mut dev = b"/dev/".to_vec();
            dev.extend_from_slice(&name);
            dev.truncate(VI_DEV - 1);
            let dev = json_text(&dev);
            let mut vi = VolInfo {
                dev,
                fstype: fs.to_string(),
                label: cfstr(get(2), VI_LABEL),
                ..VolInfo::default()
            };
            let sz = get(3);
            if type_is(sz, number_id) {
                let mut x: i64 = 0;
                // SAFETY: `sz` is a live CFNumber and `x` a long long.
                unsafe {
                    CFNumberGetValue(sz as _, kCFNumberLongLongType, &mut x as *mut i64 as _)
                };
                vi.size = x as u64;
            }
            let url = get(4);
            if type_is(url, url_id) {
                let mut m = vec![0 as c_char; VI_MOUNT];
                // SAFETY: `url` is a live CFURL and `m` holds VI_MOUNT bytes.
                unsafe {
                    CFURLGetFileSystemRepresentation(
                        url as _,
                        1,
                        m.as_mut_ptr() as *mut u8,
                        VI_MOUNT as CFIndex,
                    )
                };
                vi.mount = json_text(&c_bytes(&m));
            }
            vi.internal = cfbool(get(5));
            vi.media_removable = cfbool(get(6));
            vi.removable = !vi.internal || vi.media_removable || cfbool(get(7));
            if all || vi.removable {
                arr.push(vi);
            }
        }
        drop(d);
        drop(dk);
        drop(bsd);
        // SAFETY: we own `o`.
        unsafe { IOObjectRelease(o) };
    }
    // SAFETY: we own the iterator.
    unsafe { IOObjectRelease(it) };
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partitions_are_judged_on_bsd_names() {
        assert!(plat_partition_of("/dev/rdisk4s1", "disk4"));
        assert!(plat_partition_of("disk4s12", "/dev/disk4"));
        assert!(!plat_partition_of("disk41s1", "disk4"));
        assert!(!plat_partition_of("disk4s1", "disk4s1"));
        assert!(!plat_partition_of("/dev/sdb1", "/dev/sdb"));
    }

    #[test]
    fn names_compare_like_core_foundation() {
        assert!(plat_names_equal("Readme.TXT", "README.txt"));
        // composed and decomposed forms are the same name
        assert!(plat_names_equal("e\u{301}te\u{301}", "ÉTÉ"));
        assert!(!plat_names_equal("abc", "abcd"));
        assert!(plat_names_equal("ab", "AB\0cd"));
    }

    #[test]
    fn a_name_is_written_as_the_mac_looks_it_up_on_fat() {
        assert_eq!(plat_composed("cancio\u{301}n.mp4"), "canci\u{f3}n.mp4");
        assert_eq!(plat_composed("canci\u{f3}n.mp4"), "canci\u{f3}n.mp4");
        // no composed form: left as it is
        assert_eq!(plat_composed("x\u{301}"), "x\u{301}");
    }

    #[test]
    fn the_system_is_asked_through_statfs_and_disk_arbitration() {
        assert!(plat_fstype_of("/").is_some_and(|t| !t.is_empty()));
        for v in list_volumes(true) {
            assert!(["FAT", "exFAT", "NTFS"].contains(&&*v.fstype), "{v:?}");
            assert!(v.dev.starts_with("/dev/disk"), "{v:?}");
        }
        assert_eq!(plat_list_hint(), None);
    }
}
