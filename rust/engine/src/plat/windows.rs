//! What differs on Windows. A drive is named by its letter ("E:"), or by its
//! volume name if it has none, and is opened as a volume (\\.\E:). To write on
//! it, the handle locks the volume: from then on nobody else can use it, and
//! Windows mounts it again by itself once the handle is closed (ADR-034).
//!
//! Errors are errno, as in the rest of the engine: `errno_of` translates the
//! ones the engine tells apart, and any other is its Win32 code, negative.

#![allow(non_upper_case_globals)] // Windows' own names, in patterns

use std::borrow::Cow;
use std::ffi::CStr;
use std::fs::{File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io::{Error, ErrorKind, Result};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::time::Duration;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_DISK_CORRUPT,
    ERROR_DISK_FULL, ERROR_FILE_CORRUPT, ERROR_FILE_ENCRYPTED, ERROR_FILE_NOT_FOUND,
    ERROR_HANDLE_DISK_FULL, ERROR_INVALID_DRIVE, ERROR_INVALID_FUNCTION, ERROR_INVALID_NAME,
    ERROR_INVALID_PARAMETER, ERROR_IO_PENDING, ERROR_LOCK_VIOLATION, ERROR_NOT_SUPPORTED,
    ERROR_PATH_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_UNRECOGNIZED_VOLUME, ERROR_WRITE_PROTECT,
    GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};
use windows_sys::Win32::Storage::FileSystem::{
    BusType1394, BusTypeMmc, BusTypeNvme, BusTypeSd, BusTypeUsb, FindFirstVolumeW, FindNextVolumeW,
    FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, GetVolumePathNamesForVolumeNameW,
    LockFileEx, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_NO_BUFFERING, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, PARTITION_BASIC_DATA_GUID,
    PARTITION_MSFT_RECOVERY_GUID, PARTITION_SYSTEM_GUID,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::Ioctl::{
    PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
    DEVICE_SEEK_PENALTY_DESCRIPTOR, DISK_EXTENT, DISK_GEOMETRY, FSCTL_ALLOW_EXTENDED_DASD_IO,
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GET_LENGTH_INFORMATION,
    IOCTL_DISK_GET_DRIVE_GEOMETRY, IOCTL_DISK_GET_LENGTH_INFO, IOCTL_DISK_GET_PARTITION_INFO_EX,
    IOCTL_DISK_IS_WRITABLE, IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
    PARTITION_INFORMATION_EX, PARTITION_STYLE_GPT, PARTITION_STYLE_MBR, STORAGE_DEVICE_DESCRIPTOR,
    STORAGE_DEVICE_NUMBER, STORAGE_PROPERTY_ID, STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows_sys::Win32::System::SystemServices::FILE_READ_ONLY_VOLUME;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::System::WindowsProgramming::{DRIVE_CDROM, DRIVE_REMOVABLE};
use windows_sys::Win32::System::IO::{DeviceIoControl, OVERLAPPED};

use super::{LocalTime, Node, VolInfo};
use crate::disk::{Disk, DISK_RW, MEDIA_HDD, MEDIA_SOLID, MEDIA_UNKNOWN};
use crate::errmsg;
use crate::out::{self, errcode};
use crate::util::{sanitize_display, strerror, until_nul, AlignedBuf};

/// The longest path Windows takes (32767 characters).
pub const PATH_MAX: usize = 32768;

/// What memory and file offsets are aligned to for unbuffered reads and writes.
const ALIGN: usize = 4096;

// ------------------------------------------------------------------
// Errors
// ------------------------------------------------------------------

/// The errno of a failed call, None if it has none.
pub fn plat_errno(e: &Error) -> Option<i32> {
    e.raw_os_error().map(|w| match w as u32 {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_INVALID_DRIVE | ERROR_INVALID_NAME => {
            libc::ENOENT
        }
        ERROR_ACCESS_DENIED => libc::EACCES,
        ERROR_WRITE_PROTECT => libc::EROFS,
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_BUSY => libc::EBUSY,
        ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL => libc::ENOSPC,
        _ => -w,
    })
}

fn errno_of(e: &Error) -> i32 {
    plat_errno(e).unwrap_or(libc::EIO)
}

fn win32(code: u32) -> Error {
    Error::from_raw_os_error(code as i32)
}

/// `strerror(e)`, or what Windows says of a negative `e` (its own code).
pub fn plat_strerror(e: i32) -> String {
    if e >= 0 {
        // SAFETY: strerror returns a NUL-terminated string that stays valid
        // until this thread calls it again.
        return unsafe { CStr::from_ptr(libc::strerror(e)) }
            .to_string_lossy()
            .into_owned();
    }
    let s = Error::from_raw_os_error(-e).to_string();
    s.strip_suffix(&format!(" (os error {})", -e))
        .unwrap_or(&s)
        .to_string()
}

// ------------------------------------------------------------------
// Names
// ------------------------------------------------------------------

/// `s` as Windows takes it: UTF-16, ended by a NUL.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// The text of a buffer Windows filled, up to its NUL.
fn text(b: &[u16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf16_lossy(&b[..n])
}

/// Whether `s` is a drive letter with its colon.
fn is_letter(s: &str) -> bool {
    matches!(s.as_bytes(), [c, b':'] if c.is_ascii_alphabetic())
}

/// Whether `path` names a device by its form alone.
pub fn plat_dev_path(path: &str) -> bool {
    is_letter(path) || path.starts_with(r"\\.\") || path.starts_with(r"\\?\Volume{")
}

/// Where the ":/" of DEVICE:/PATH is: not the one of a drive letter ("C:/x").
pub fn plat_dev_colon(s: &str) -> Option<usize> {
    s.match_indices(":/").map(|(i, _)| i).find(|&i| i > 1)
}

/// Whether `path` can be a path of this computer: one that starts with '/' is
/// inside a volume.
pub fn plat_host_path(path: &str) -> bool {
    !path.starts_with('/')
}

/// `path` with '/' between its folders.
pub fn plat_slashes(path: &str) -> Cow<'_, str> {
    path.replace('\\', "/").into()
}

/// `realpath(p, buf)`: the path, with '/' between its folders, or errno.
pub fn plat_realpath(p: &[u8]) -> std::result::Result<Vec<u8>, i32> {
    let mut p = String::from_utf8_lossy(p).into_owned();
    if is_letter(&p) {
        p.push('/'); // not the current folder of that drive
    }
    let r = std::fs::canonicalize(p).map_err(|e| errno_of(&e))?;
    let r = r.to_string_lossy();
    let r = match r.strip_prefix(r"\\?\") {
        Some(t) => match t.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => t.to_string(),
        },
        None => r.into_owned(),
    };
    Ok(plat_slashes(&r).into_owned().into_bytes())
}

/// The file name in a path of this computer.
pub fn plat_file_name(path: &str) -> &str {
    path.rfind(['/', '\\']).map_or(path, |i| &path[i + 1..])
}

/// `plat_names_equal`: file names equal, ignoring case as Windows does? `b` is
/// what the user typed.
pub fn plat_names_equal(a: &str, b: &str) -> bool {
    let a: Vec<u16> = a.encode_utf16().collect();
    let b: Vec<u16> = until_nul(b).encode_utf16().collect();
    // SAFETY: both strings are given with their length.
    let r =
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) };
    r == CSTR_EQUAL
}

/// Windows hands names out as they are and looks them up the same way.
pub fn plat_composed(name: &str) -> String {
    name.to_string()
}

/// `plat_resolve`: "E:" is opened as \\.\E:.
pub fn plat_resolve(d: &mut Disk) {
    d.path = device_path(&d.spec);
}

fn device_path(dev: &str) -> String {
    if is_letter(dev) {
        format!(r"\\.\{dev}")
    } else {
        dev.to_string()
    }
}

// ------------------------------------------------------------------
// Devices
// ------------------------------------------------------------------

/// DeviceIoControl with `input` (None: nothing) and an answer of type `O`.
/// `O` must be one of the plain C structs of Windows, or () for no answer.
fn ioctl<I, O: Default>(f: &File, code: u32, input: Option<&I>) -> Result<O> {
    let mut o = O::default();
    let mut n = 0;
    let (i, ilen) = input.map_or((std::ptr::null(), 0), |i| {
        (std::ptr::from_ref(i).cast(), size_of::<I>() as u32)
    });
    // SAFETY: both buffers are live locals of the size given, and any bytes
    // that Windows writes are a valid `O` (see above).
    let ok = unsafe {
        DeviceIoControl(
            f.as_raw_handle(),
            code,
            i,
            ilen,
            std::ptr::from_mut(&mut o).cast(),
            size_of::<O>() as u32,
            &mut n,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(Error::last_os_error());
    }
    Ok(o)
}

/// An ioctl with neither input nor answer.
fn control(f: &File, code: u32) -> Result<()> {
    ioctl::<(), ()>(f, code, None)
}

fn property<O: Default>(f: &File, id: STORAGE_PROPERTY_ID) -> Result<O> {
    let q = STORAGE_PROPERTY_QUERY {
        PropertyId: id,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    ioctl(f, IOCTL_STORAGE_QUERY_PROPERTY, Some(&q))
}

/// The device `path` open only to ask about it. That needs no permission, and
/// it works while another handle has the volume locked.
fn open_to_ask(path: &str) -> Result<File> {
    OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(path)
}

/// Which device and partition it is.
fn device_number(f: &File) -> Option<(u32, u32, u32)> {
    let n: STORAGE_DEVICE_NUMBER = ioctl::<(), _>(f, IOCTL_STORAGE_GET_DEVICE_NUMBER, None).ok()?;
    Some((n.DeviceType, n.DeviceNumber, n.PartitionNumber))
}

/// What is at `path`.
pub fn plat_node(path: &str) -> Result<Node> {
    if plat_dev_path(path) {
        return open_to_ask(path).map(|_| Node::Device);
    }
    Ok(if std::fs::metadata(path)?.is_file() {
        Node::File
    } else {
        Node::Other
    })
}

/// Whether the two paths name one device.
pub fn plat_same_node(a: &str, b: &str) -> bool {
    plat_dev_path(a) && a.eq_ignore_ascii_case(b)
}

/// `plat_mountpoint`: where the volume is mounted, if it is going to be read
/// while Windows uses it. Not when the handle has locked it, or is about to
/// (`plat_open`).
pub fn plat_mountpoint(d: &Disk, mnt: &mut String) -> i32 {
    if !d.is_dev || d.writable || out::fd() >= 0 {
        return 0;
    }
    let dev = d.spec.trim_start_matches(r"\\.\");
    match volume_info(&format!(r"{dev}\")) {
        Some(_) => {
            *mnt = dev.to_string();
            1
        }
        None => 0,
    }
}

/// `plat_open`: open `d.path`. A volume to write on is locked.
pub fn plat_open(d: &Disk, mode: i32) -> Result<File> {
    let rw = mode == DISK_RW;
    if !d.is_dev {
        // no other program writes on it meanwhile, such as one that mounts it
        let share = if rw { 0 } else { FILE_SHARE_WRITE };
        return OpenOptions::new()
            .read(true)
            .write(rw)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE | share)
            .open(&d.path);
    }
    if rw {
        plat_open_volume(&d.spec)
    } else {
        open_raw(&d.path, false)
    }
}

fn open_raw(path: &str, write: bool) -> Result<File> {
    let f = OpenOptions::new()
        .access_mode(GENERIC_READ | if write { GENERIC_WRITE } else { 0 })
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(path)?;
    // the sectors of the partition after the end of its file system too; not
    // every file system knows the request
    let _ = control(&f, FSCTL_ALLOW_EXTENDED_DASD_IO);
    Ok(f)
}

/// Opens the volume `dev` to write on it, locked, so that nobody else is using
/// it. It is not dismounted until the end (`plat_dismount`), because with FAT
/// and exFAT a dismounted volume takes writes but refuses to empty the drive's
/// cache (ERROR_NOT_READY). Refused with ERROR_FILE_ENCRYPTED if it is
/// encrypted.
pub fn plat_open_volume(dev: &str) -> Result<File> {
    let f = open_raw(&device_path(dev), true)?;
    if plat_read_only(&f) {
        return Err(win32(ERROR_WRITE_PROTECT));
    }
    // never by force, which would cut off whoever is writing on it. An
    // antivirus or the indexer looks at a drive for a moment and lets it go.
    let mut tries = 10;
    while let Err(e) = control(&f, FSCTL_LOCK_VOLUME) {
        tries -= 1;
        if e.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
            return Err(e);
        }
        if tries == 0 {
            return Err(win32(ERROR_BUSY));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    if encrypted(&f)? {
        return Err(win32(ERROR_FILE_ENCRYPTED));
    }
    Ok(f)
}

/// Makes Windows forget what it knows of the volume `f`, which is about to be
/// closed after being written on. Without this (the process was killed) Windows
/// notices the writes when the handle closes; this does not depend on it.
pub fn plat_dismount(f: &File) {
    let _ = control(f, FSCTL_DISMOUNT_VOLUME);
}

/// Called before `d.fd` closes. The volume of --fd stays with whoever opened it.
pub fn plat_close(d: &Disk) {
    if let Some(f) = d.fd.as_ref() {
        if d.is_dev && d.writable && out::fd() < 0 {
            plat_dismount(f);
        }
    }
}

/// Whether the volume `f` is encrypted (BitLocker): its first sectors are not
/// those on the disk. BitLocker keeps its own data in clusters that look like
/// those of a file, and moving them would lose the whole drive.
fn encrypted(f: &File) -> Result<bool> {
    #[repr(C)]
    #[derive(Default)]
    struct Extents(VOLUME_DISK_EXTENTS, [DISK_EXTENT; 31]);
    let (disk, start) = match ioctl::<(), Extents>(f, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None) {
        Ok(Extents(x, _)) => (x.Extents[0].DiskNumber, x.Extents[0].StartingOffset as u64),
        // a drive without partitions may not know the request
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_FUNCTION as i32) => {
            (device_number(f).ok_or(e)?.1, 0)
        }
        Err(e) => return Err(e),
    };
    let disk = open_raw(&format!(r"\\.\PhysicalDrive{disk}"), false)?;
    let (mut a, mut b) = (AlignedBuf::new(ALIGN), AlignedBuf::new(ALIGN));
    plat_read_at(f, a.as_mut_slice(), 0)?;
    plat_read_at(&disk, b.as_mut_slice(), start)?;
    Ok(a.as_slice() != b.as_slice())
}

/// Two runs at once on one image would undo each other's work: many can read
/// it, or only one if it writes. As with `flock`, nobody else is stopped: the
/// byte that is locked is one no image reaches. Devices have FSCTL_LOCK_VOLUME.
pub fn plat_lock_image(d: &Disk, f: File, mode: i32) -> Result<File> {
    if d.is_dev {
        return Ok(f);
    }
    let how = LOCKFILE_FAIL_IMMEDIATELY
        | if mode == DISK_RW {
            LOCKFILE_EXCLUSIVE_LOCK
        } else {
            0
        };
    // SAFETY: an all-zero OVERLAPPED is valid, and here it only gives the offset.
    let mut at: OVERLAPPED = unsafe { std::mem::zeroed() };
    at.Anonymous.Anonymous.Offset = u32::MAX - 1;
    at.Anonymous.Anonymous.OffsetHigh = i32::MAX as u32;
    // SAFETY: a handle this File owns, and a live local that the call does not
    // keep, since the file is not open for overlapped use.
    if unsafe { LockFileEx(f.as_raw_handle(), how, 0, 1, 0, &mut at) } == 0 {
        let e = Error::last_os_error();
        // where files cannot be locked, it goes on without it, as with `flock`
        if let Some(ERROR_LOCK_VIOLATION | ERROR_IO_PENDING) = e.raw_os_error().map(|e| e as u32) {
            return Err(e);
        }
    }
    Ok(f)
}

/// `--fd N`: use the volume the caller opened with `plat_open_volume` (N is its
/// handle), after checking that it is DEVICE. A copy is used.
pub fn plat_adopt(d: &Disk, _mode: i32) -> Option<File> {
    let given = out::fd();
    // a handle fits in 32 bits, also in a 64-bit program
    let h = given as isize as RawHandle;
    let mut copy: RawHandle = std::ptr::null_mut();
    // SAFETY: both processes are this one, and `copy` is a live local; a number
    // that is no handle fails.
    let ok = unsafe {
        let me = GetCurrentProcess();
        DuplicateHandle(me, h, me, &mut copy, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        let e = Error::last_os_error();
        errcode("fd_mismatch");
        errmsg!("--fd {}: {}\n", given, strerror(errno_of(&e)));
        return None;
    }
    // SAFETY: a new handle that nothing else owns.
    let f = unsafe { File::from_raw_handle(copy) };
    let same = d.is_dev
        && device_number(&f)
            .is_some_and(|n| open_to_ask(&d.path).is_ok_and(|p| device_number(&p) == Some(n)));
    if !same {
        errcode("fd_mismatch");
        errmsg!("--fd {} is not {}\n", given, d.path);
        return None;
    }
    Some(f)
}

/// `plat_access_hint`: what to do when the device cannot be opened.
pub fn plat_access_hint() -> &'static str {
    "Allow access when Windows asks for it, or run XFDefrag as an administrator."
}

/// `plat_geometry`: block size and device size from the device.
pub fn plat_geometry(d: &mut Disk) {
    let Some(f) = d.fd.as_ref() else { return };
    if let Ok(g) = ioctl::<(), DISK_GEOMETRY>(f, IOCTL_DISK_GET_DRIVE_GEOMETRY, None) {
        d.blksz = g.BytesPerSector;
    }
    if let Ok(l) = ioctl::<(), GET_LENGTH_INFORMATION>(f, IOCTL_DISK_GET_LENGTH_INFO, None) {
        d.size = l.Length as u64;
    }
}

/// Whether the device refuses writes (the switch of an SD card).
pub fn plat_read_only(f: &File) -> bool {
    control(f, IOCTL_DISK_IS_WRITABLE)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_WRITE_PROTECT as i32))
}

/// `plat_media`: MEDIA_*. That the heads take time to move is not trusted over
/// USB, where flash sticks and card readers usually say it too.
pub fn plat_media(d: &Disk) -> i32 {
    let Some(f) = d.fd.as_ref().filter(|_| d.is_dev) else {
        return MEDIA_UNKNOWN;
    };
    let bus = property::<STORAGE_DEVICE_DESCRIPTOR>(f, StorageDeviceProperty).map(|p| p.BusType);
    if let Ok(BusTypeSd | BusTypeMmc | BusTypeNvme) = bus {
        return MEDIA_SOLID;
    }
    match property::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(f, StorageDeviceSeekPenaltyProperty) {
        Ok(p) if !p.IncursSeekPenalty => MEDIA_SOLID,
        Ok(_) if !matches!(bus, Ok(BusTypeUsb) | Err(_)) => MEDIA_HDD,
        _ => MEDIA_UNKNOWN,
    }
}

// ------------------------------------------------------------------
// Reads and writes
// ------------------------------------------------------------------

/// Reads until `buf` is full. An unbuffered handle takes only aligned memory.
pub fn plat_read_at(f: &File, buf: &mut [u8], off: u64) -> Result<()> {
    if buf.as_ptr().align_offset(ALIGN) != 0 {
        let mut b = AlignedBuf::new(buf.len().min(1 << 20));
        for (i, part) in buf.chunks_mut(1 << 20).enumerate() {
            let b = &mut b.as_mut_slice()[..part.len()];
            plat_read_at(f, b, off + ((i as u64) << 20))?;
            part.copy_from_slice(b);
        }
        return Ok(());
    }
    let mut n = 0;
    while n < buf.len() {
        match f.seek_read(&mut buf[n..], off + n as u64)? {
            0 => return Err(ErrorKind::UnexpectedEof.into()),
            r => n += r,
        }
    }
    Ok(())
}

/// Writes all of `buf`. An unbuffered handle takes only aligned memory.
pub fn plat_write_at(f: &File, buf: &[u8], off: u64) -> Result<()> {
    if buf.as_ptr().align_offset(ALIGN) != 0 {
        let mut b = AlignedBuf::new(buf.len().min(1 << 20));
        for (i, part) in buf.chunks(1 << 20).enumerate() {
            let b = &mut b.as_mut_slice()[..part.len()];
            b.copy_from_slice(part);
            plat_write_at(f, b, off + ((i as u64) << 20))?;
        }
        return Ok(());
    }
    let mut n = 0;
    while n < buf.len() {
        match f.seek_write(&buf[n..], off + n as u64)? {
            0 => return Err(ErrorKind::WriteZero.into()),
            r => n += r,
        }
    }
    Ok(())
}

/// `plat_sync`: write barrier including the device's cache.
pub fn plat_sync(d: &Disk) -> Result<()> {
    d.fd.as_ref().map_or_else(
        || Err(win32(windows_sys::Win32::Foundation::ERROR_INVALID_HANDLE)),
        plat_fsync_file,
    )
}

/// `plat_write_out`: volumes are written unbuffered, so nothing is waiting.
pub fn plat_write_out(_f: &File, _abs: u64, _len: u64) -> Result<()> {
    Ok(())
}

/// `plat_drop_cache`: volumes are read unbuffered, so nothing is cached. For
/// images, see plat_read_media.
pub fn plat_drop_cache(_d: &Disk, _off: u64, _len: u64) {}

/// The image to write on, opened again to read back what was written. It is not
/// opened later, because its path may be another file by then. None: a volume, or
/// a file system that has no unbuffered files.
pub fn plat_open_media(d: &Disk) -> Result<Option<File>> {
    if d.is_dev || !d.writable {
        return Ok(None);
    }
    let f = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(&d.path);
    match f {
        Err(e) if no_unbuffered(&e) => Ok(None),
        f => f.map(Some),
    }
}

/// What a file system says if it has no unbuffered files, or none for sectors of
/// up to ALIGN bytes.
fn no_unbuffered(e: &Error) -> bool {
    let e = e.raw_os_error().unwrap_or(0) as u32;
    [
        ERROR_INVALID_PARAMETER,
        ERROR_NOT_SUPPORTED,
        ERROR_INVALID_FUNCTION,
    ]
    .contains(&e)
}

/// Reads part of an image from the disk that holds it. Windows writes there
/// first what it still has in its cache. None, for the usual read: see
/// plat_open_media.
pub fn plat_read_media(d: &Disk, buf: &mut [u8], off: u64) -> Option<Result<()>> {
    match read_unbuffered(d.media.as_ref()?, buf, off) {
        Err(e) if no_unbuffered(&e) => None,
        r => Some(r),
    }
}

fn read_unbuffered(f: &File, buf: &mut [u8], off: u64) -> Result<()> {
    // whole sectors, whatever their size; the last read may end with the file
    let from = off / ALIGN as u64 * ALIGN as u64;
    let skip = (off - from) as usize;
    let need = skip + buf.len();
    let mut b = AlignedBuf::new(need.next_multiple_of(ALIGN));
    let mut n = 0;
    while n < need {
        match f.seek_read(&mut b.as_mut_slice()[n..], from + n as u64)? {
            0 => return Err(ErrorKind::UnexpectedEof.into()),
            r => n += r,
        }
    }
    buf.copy_from_slice(&b.as_slice()[skip..need]);
    Ok(())
}

/// `plat_fsync_file`: durable fsync (the journal).
pub fn plat_fsync_file(f: &File) -> Result<()> {
    f.sync_all()
}

/// Opens a file to copy. A folder opens too, so that the caller can say what it
/// is.
pub fn plat_open_source(path: &str) -> Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

/// The end of a simulated power loss: what was written goes to the drive and
/// the process ends at once.
pub fn plat_crash(f: Option<&File>) -> ! {
    if let Some(f) = f {
        let _ = f.sync_all();
    }
    // SAFETY: it ends this process; nothing runs after it.
    unsafe { TerminateProcess(GetCurrentProcess(), 99) };
    std::process::abort()
}

// ------------------------------------------------------------------
// The computer
// ------------------------------------------------------------------

/// `localtime_r(&t, &tm)`; on failure the fields stay zero.
pub fn plat_local_time(t: i64) -> LocalTime {
    // SAFETY: an all-zero struct tm is valid (integers).
    let (mut l, mut g): (libc::tm, libc::tm) = unsafe { std::mem::zeroed() };
    // SAFETY: every pointer is to a live local.
    if unsafe { libc::localtime_s(&mut l, &t) != 0 || libc::gmtime_s(&mut g, &t) != 0 } {
        return LocalTime::default();
    }
    // the two dates are at most a day apart
    let days = match l.tm_year - g.tm_year {
        0 => l.tm_yday - g.tm_yday,
        y => y,
    };
    let secs = ((days * 24 + l.tm_hour - g.tm_hour) * 60 + l.tm_min - g.tm_min) * 60;
    LocalTime {
        year: l.tm_year,
        mon: l.tm_mon,
        mday: l.tm_mday,
        hour: l.tm_hour,
        min: l.tm_min,
        sec: l.tm_sec,
        gmtoff: i64::from(secs),
    }
}

/// Four random bytes: the standard library seeds its hashers with the
/// system's.
pub fn plat_random() -> u32 {
    std::hash::RandomState::new().build_hasher().finish() as u32
}

/// Earlier versions did not run on Windows.
pub fn plat_old_state_dir() -> String {
    String::new()
}

/// Listing the drives needs no permission.
pub fn plat_is_root() -> bool {
    true
}

/// `plat_list_hint`: a hint when `list` finds nothing, or None.
pub fn plat_list_hint() -> Option<&'static str> {
    None
}

// ------------------------------------------------------------------
// Volumes
// ------------------------------------------------------------------

struct Info {
    label: String,
    /// "FAT", "FAT32", "exFAT", "NTFS"...
    fs: String,
    flags: u32,
}

/// Whether a volume gives the error `e` because Windows does not know its file
/// system, or finds it too damaged to mount it.
pub fn plat_is_raw(e: &Error) -> bool {
    matches!(
        e.raw_os_error().map(|e| e as u32),
        Some(ERROR_UNRECOGNIZED_VOLUME | ERROR_FILE_CORRUPT | ERROR_DISK_CORRUPT)
    )
}

/// What Windows says of the volume mounted at `root` ("E:\"), None if it cannot
/// read it. "RAW" is its own word for one without a file system it knows, such as
/// one whose format was cut.
fn volume_info(root: &str) -> Option<Info> {
    let (mut label, mut fs, mut flags) = ([0u16; 64], [0u16; 64], 0);
    // SAFETY: a NUL-terminated path, and live locals of the sizes given.
    let ok = unsafe {
        GetVolumeInformationW(
            wide(root).as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut flags,
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return plat_is_raw(&Error::last_os_error()).then(|| Info {
            label: String::new(),
            fs: "RAW".into(),
            flags: 0,
        });
    }
    Some(Info {
        label: text(&label),
        fs: text(&fs),
        flags,
    })
}

/// Whether the volume mounted at `at` is mounted read-only.
pub fn plat_mounted_read_only(at: &str) -> bool {
    volume_info(&format!(r"{at}\")).is_some_and(|i| i.flags & FILE_READ_ONLY_VOLUME != 0)
}

/// Where the volume holding `path` is mounted ("E:\", or a folder).
fn root_of(path: &str) -> Option<String> {
    let real = String::from_utf8(plat_realpath(path.as_bytes()).ok()?).ok()?;
    let mut b = vec![0u16; PATH_MAX];
    // SAFETY: a NUL-terminated path and a buffer of the size given.
    let ok = unsafe { GetVolumePathNameW(wide(&real).as_ptr(), b.as_mut_ptr(), b.len() as u32) };
    (ok != 0).then(|| text(&b).replace('/', r"\"))
}

/// The device mounted at `root`: its letter, or its volume name if it is
/// mounted in a folder.
fn dev_at(root: &str) -> Option<String> {
    let bare = root.trim_end_matches('\\');
    if is_letter(bare) {
        return Some(bare.to_string());
    }
    let mut b = [0u16; 64];
    // SAFETY: a NUL-terminated path and a buffer of the size given.
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(wide(root).as_ptr(), b.as_mut_ptr(), b.len() as u32)
    };
    (ok != 0).then(|| text(&b).trim_end_matches('\\').to_string())
}

/// `plat_volume_of`: if `path` is on a mounted FAT/exFAT volume: its device,
/// mount point and "/". Not on NTFS, as on the other systems: it takes no
/// copies, and an image that is there is opened as an image.
pub fn plat_volume_of(path: &str) -> Option<(String, String, String)> {
    let root = root_of(path)?;
    let fs = volume_info(&root)?.fs;
    if !matches!(&*fs, "FAT" | "FAT32" | "exFAT") {
        return None;
    }
    let mnt = plat_slashes(root.trim_end_matches('\\')).into_owned();
    Some((dev_at(&root)?, mnt, "/".to_string()))
}

/// `plat_device_of`: the device holding `path`, whatever its file system.
pub fn plat_device_of(path: &str) -> Option<String> {
    dev_at(&root_of(path)?)
}

/// A drive here is always one volume, never a whole disk.
pub fn plat_partition_of(_part: &str, _disk: &str) -> bool {
    false
}

/// `plat_fstype_of`: the file system type of the volume holding `path`, by the
/// names Linux gives them.
pub fn plat_fstype_of(path: &str) -> Option<String> {
    let fs = volume_info(&root_of(path)?)?.fs;
    Some(match &*fs {
        "FAT" | "FAT32" => "vfat".to_string(),
        _ => fs.to_lowercase(),
    })
}

/// The names of the volumes, as `\\?\Volume{...}\`.
fn volume_names() -> Vec<String> {
    let mut out = Vec::new();
    let mut b = [0u16; 64];
    // SAFETY: a buffer of the size given.
    let h = unsafe { FindFirstVolumeW(b.as_mut_ptr(), b.len() as u32) };
    if h == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        out.push(text(&b));
        // SAFETY: `h` is an open search, and the buffer has the size given.
        if unsafe { FindNextVolumeW(h, b.as_mut_ptr(), b.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: an open search, closed once.
    unsafe { FindVolumeClose(h) };
    out
}

/// Where the volume `name` is mounted, its letter first ("E:\"), or "".
fn mount_of(name: &str) -> String {
    let mut b = vec![0u16; PATH_MAX];
    let mut n = 0;
    // SAFETY: a NUL-terminated name, a buffer of the size given and a local.
    let ok = unsafe {
        GetVolumePathNamesForVolumeNameW(
            wide(name).as_ptr(),
            b.as_mut_ptr(),
            b.len() as u32,
            &mut n,
        )
    };
    if ok == 0 {
        return String::new();
    }
    let all: Vec<String> = b
        .split(|&c| c == 0)
        .map(text)
        .take_while(|p| !p.is_empty())
        .collect();
    let letter = all.iter().find(|p| is_letter(p.trim_end_matches('\\')));
    letter.or(all.first()).cloned().unwrap_or_default()
}

fn same_guid(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

/// The partitions a computer starts and repairs itself with, which are never
/// what the user means.
fn is_system_partition(p: &PARTITION_INFORMATION_EX) -> bool {
    match p.PartitionStyle {
        PARTITION_STYLE_MBR => {
            // SAFETY: the style says which of the two it is; both are plain data.
            let m = unsafe { p.Anonymous.Mbr };
            matches!(m.PartitionType, 0xEF | 0x27)
        }
        PARTITION_STYLE_GPT => {
            // SAFETY: as above.
            let g = unsafe { p.Anonymous.Gpt };
            same_guid(&g.PartitionType, &PARTITION_SYSTEM_GUID)
                || same_guid(&g.PartitionType, &PARTITION_MSFT_RECOVERY_GUID)
        }
        _ => false,
    }
}

/// Those that Windows formats, so that one of Linux is not taken for a drive to
/// format again. A stick without partitions is a volume from its first byte.
fn is_data_partition(p: &PARTITION_INFORMATION_EX) -> bool {
    p.StartingOffset == 0
        || match p.PartitionStyle {
            PARTITION_STYLE_MBR => {
                // SAFETY: as in is_system_partition.
                let m = unsafe { p.Anonymous.Mbr };
                // FAT12, FAT16 and FAT32, or exFAT and NTFS
                matches!(m.PartitionType, 1 | 4 | 6 | 7 | 0x0B | 0x0C | 0x0E)
            }
            PARTITION_STYLE_GPT => {
                // SAFETY: as above.
                let g = unsafe { p.Anonymous.Gpt };
                same_guid(&g.PartitionType, &PARTITION_BASIC_DATA_GUID)
            }
            _ => false,
        }
}

/// The size of the volume mounted at `root` as its file system counts it.
fn total_bytes(root: &str) -> u64 {
    let mut n = 0;
    // SAFETY: a NUL-terminated path and a live local; the other answers are
    // not asked for.
    unsafe {
        GetDiskFreeSpaceExW(
            wide(root).as_ptr(),
            std::ptr::null_mut(),
            &mut n,
            std::ptr::null_mut(),
        )
    };
    n
}

/// Where Windows itself is ("C:\").
fn windows_root() -> Option<String> {
    let mut b = [0u16; 512];
    // SAFETY: a buffer of the size given.
    unsafe { GetWindowsDirectoryW(b.as_mut_ptr(), b.len() as u32) };
    root_of(&text(&b))
}

/// `list_volumes`: the FAT, exFAT and NTFS volumes, and those whose format was
/// cut ("RAW") (removable ones unless `all`), but never the one Windows runs from.
pub fn list_volumes(all: bool) -> Vec<VolInfo> {
    // an empty card reader is an error, not a window asking for a disk
    // SAFETY: it only changes how this thread's errors are shown.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, std::ptr::null_mut()) };
    let windows = windows_root();
    let mut arr = Vec::new();
    for name in volume_names() {
        // SAFETY: a NUL-terminated path.
        let kind = unsafe { GetDriveTypeW(wide(&name).as_ptr()) };
        let mount = mount_of(&name);
        if kind == DRIVE_CDROM || Some(&mount) == windows.as_ref() {
            continue;
        }
        let Some(info) = volume_info(&name) else {
            continue; // empty or locked
        };
        let fstype = match &*info.fs {
            "FAT" | "FAT32" => "FAT",
            "exFAT" => "exFAT",
            "NTFS" => "NTFS",
            "RAW" => "RAW",
            _ => continue,
        };
        let vol = name.trim_end_matches('\\');
        let Ok(f) = open_to_ask(vol) else { continue };
        let part: Option<PARTITION_INFORMATION_EX> =
            ioctl::<(), _>(&f, IOCTL_DISK_GET_PARTITION_INFO_EX, None).ok();
        if part.as_ref().is_some_and(is_system_partition)
            || fstype == "RAW" && !part.as_ref().is_none_or(is_data_partition)
            || device_number(&f).is_none()
        // not a plain partition: see plat_adopt
        {
            continue;
        }
        let desc: STORAGE_DEVICE_DESCRIPTOR =
            property(&f, StorageDeviceProperty).unwrap_or_default();
        let card = matches!(desc.BusType, BusTypeSd | BusTypeMmc);
        let media_removable = kind == DRIVE_REMOVABLE || desc.RemovableMedia || card;
        let removable = media_removable || matches!(desc.BusType, BusTypeUsb | BusType1394);
        if !(removable || all && !mount.is_empty()) {
            continue;
        }
        let mut label = info.label;
        sanitize_display(&mut label);
        arr.push(VolInfo {
            dev: dev_at(&mount).unwrap_or_else(|| vol.to_string()),
            fstype: fstype.to_string(),
            label,
            size: part.map_or_else(|| total_bytes(&name), |p| p.PartitionLength as u64),
            mount,
            removable,
            media_removable,
            internal: !removable,
        });
    }
    arr
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine tells these apart to say what happened, and shows the rest in
    /// Windows' words.
    #[test]
    fn windows_errors_are_told_apart() {
        for (code, errno) in [
            (ERROR_PATH_NOT_FOUND, libc::ENOENT),
            (ERROR_ACCESS_DENIED, libc::EACCES),
            (ERROR_WRITE_PROTECT, libc::EROFS),
            (ERROR_LOCK_VIOLATION, libc::EBUSY),
            (ERROR_FILE_ENCRYPTED, -6002),
        ] {
            assert_eq!(plat_errno(&win32(code)), Some(errno));
        }
        assert_eq!(plat_strerror(libc::EACCES), "Permission denied");
        assert!(!plat_strerror(-6002).contains("os error"));
    }

    #[test]
    fn only_letters_and_volume_names_are_devices() {
        for dev in ["E:", "e:", r"\\.\E:", r"\\?\Volume{0}"] {
            assert!(plat_dev_path(dev), "{dev}");
        }
        for path in ["E:/", r"E:\a.img", "EE:", ":", "E", "/dev/sdb1"] {
            assert!(!plat_dev_path(path), "{path}");
        }
        assert_eq!(plat_dev_colon("E::/a"), Some(2));
        assert_eq!(plat_dev_colon("C:/a.img:/b"), Some(8));
        assert_eq!(plat_dev_colon("C:/a"), None);
    }

    /// What a copy keeps as its date: the offset is that of the date itself,
    /// also over the change of a day or a year.
    #[test]
    fn local_time_and_its_offset_give_the_time_back() {
        for t in [1_767_225_599i64, 1_767_225_601, 1_751_000_000] {
            let l = plat_local_time(t);
            // SAFETY: an all-zero struct tm is valid, and a live local.
            let mut g: libc::tm = unsafe { std::mem::zeroed() };
            unsafe { libc::gmtime_s(&mut g, &(t + l.gmtoff)) };
            assert_eq!(
                (l.year, l.mon, l.mday, l.hour, l.min, l.sec),
                (g.tm_year, g.tm_mon, g.tm_mday, g.tm_hour, g.tm_min, g.tm_sec)
            );
        }
    }

    /// Unbuffered handles refuse memory that is not aligned; the journal and the
    /// commits are written from anywhere.
    #[test]
    fn memory_that_is_not_aligned_goes_through_a_copy() {
        let p = std::env::temp_dir().join(format!("xfd-align-{}", std::process::id()));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(&p)
            .unwrap();
        let n = (1 << 20) + 8192;
        let data: Vec<u8> = (0..=n as u32).map(|i| (i % 251) as u8).collect();
        plat_write_at(&f, &data[1..], 4096).unwrap();
        let mut back = vec![0u8; n + 1];
        plat_read_at(&f, &mut back[1..], 4096).unwrap();
        assert!(back[1..] == data[1..]);
        let end = plat_read_at(&f, &mut back[1..4097], 4096 + n as u64).unwrap_err();
        assert_eq!(end.kind(), ErrorKind::UnexpectedEof);
        drop(f);
        std::fs::remove_file(&p).unwrap();
    }

    /// Read-back verification of an image has to come from the disk that holds
    /// it, because from the cache it would always be right. The image does not
    /// have to be made of whole sectors.
    #[test]
    fn what_was_written_on_an_image_is_read_from_its_disk() {
        let p = std::env::temp_dir().join(format!("xfd-media-{}", std::process::id()));
        let mut want: Vec<u8> = (0..10240u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &want).unwrap();
        let mut d = Disk::default();
        d.path = p.to_string_lossy().into();
        d.writable = true;
        let f = plat_open(&d, DISK_RW).unwrap();
        d.media = plat_open_media(&d).unwrap();
        plat_write_at(&f, &[9; 1024], 9216).unwrap(); // in the cache
                                                      // it is the same file, whatever is now at its path
        std::fs::rename(&p, p.with_extension("old")).unwrap();
        std::fs::write(&p, [0; 10240]).unwrap();
        want[9216..].fill(9);
        for (off, len) in [(0, 4096), (512, 9728), (9728, 512)] {
            let mut got = vec![0; len];
            plat_read_media(&d, &mut got, off as u64).unwrap().unwrap();
            assert!(got == want[off..off + len], "{off} {len}");
        }
        let past = plat_read_media(&d, &mut [0; 1024], 9728).unwrap();
        assert_eq!(past.unwrap_err().kind(), ErrorKind::UnexpectedEof);
        drop((f, d.media));
        std::fs::remove_file(p.with_extension("old")).unwrap();
        std::fs::remove_file(&p).unwrap();
    }
}
