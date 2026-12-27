// SPDX-License-Identifier: MIT
//! On macOS the app opens the drive itself, once, as on Linux. It asks the
//! system for the right to open the device (Authorization Services, which shows
//! the administrator window with the app's name), unmounts it with diskutil and
//! makes authopen open it with that right (-extauth), so that authopen asks
//! nothing on its own. The descriptor goes to the engine with --fd, and the app
//! mounts the drive again when it releases it. The interface is the same as in
//! udisks::Held.

use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::Mutex;

pub use crate::engine::list;

/// A block or character device, by the same criteria as
/// rust/engine/src/disk.rs. Anything else is an image file.
pub fn is_device(path: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(path)
        .is_ok_and(|m| m.file_type().is_block_device() || m.file_type().is_char_device())
}

/// "disk4s1", "/dev/disk4s1" and "/dev/rdisk4s1" -> "disk4s1", as bsd_name in
/// rust/engine/src/plat/macos.rs reads them. None for anything else.
pub fn bsd_name(dev: &str) -> Option<String> {
    let p = dev.strip_prefix("/dev/").unwrap_or(dev);
    let p = p
        .strip_prefix('r')
        .filter(|q| q.starts_with("disk"))
        .unwrap_or(p);
    let rest = p.strip_prefix("disk")?;
    let (n, tail) = split_digits(rest);
    if n.is_empty() {
        return None;
    }
    if let Some(s) = tail.strip_prefix('s') {
        let (m, end) = split_digits(s);
        if m.is_empty() || !end.is_empty() {
            return None;
        }
    } else if !tail.is_empty() {
        return None;
    }
    Some(p.to_string())
}

fn split_digits(s: &str) -> (&str, &str) {
    let i = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(i)
}

/// A whole disk ("disk4"), not one of its partitions ("disk4s1").
fn whole(bsd: &str) -> bool {
    !bsd[4..].contains('s')
}

/// The mounted volumes of `bsd`. For a whole disk they include its partitions.
fn mounted(bsd: &str) -> Vec<String> {
    // getmntinfo reuses one static buffer (it is not thread-safe), and
    // release_all on the main thread can coincide with a release_drive, so only
    // one call is allowed at a time. The engine, in this process, uses
    // getfsstat instead.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut fs: *mut libc::statfs = std::ptr::null_mut();
    // SAFETY: getmntinfo points fs at its own array of n entries, valid until
    // the next call, which ONE prevents meanwhile.
    let n = unsafe { libc::getmntinfo(&mut fs, libc::MNT_NOWAIT) };
    let mut out = Vec::new();
    for i in 0..n.max(0) as usize {
        // SAFETY: i < n, and f_mntfromname is a NUL-terminated array.
        let from = unsafe { CStr::from_ptr((*fs.add(i)).f_mntfromname.as_ptr()) };
        let Some(from) = from.to_str().ok().and_then(|f| f.strip_prefix("/dev/")) else {
            continue;
        };
        let part = from.strip_prefix(bsd).is_some_and(|r| r.starts_with('s'));
        if from == bsd || (whole(bsd) && part) {
            out.push(from.to_string());
        }
    }
    out
}

fn diskutil(verb: &str, bsd: &str) -> Result<(), String> {
    let out = Command::new("/usr/sbin/diskutil")
        .args([verb, &format!("/dev/{bsd}")])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        // the reason may be in either of the two outputs
        let said = [out.stderr, out.stdout].concat();
        Err(String::from_utf8_lossy(&said).trim().to_string())
    }
}

/// Mounts again each of `names` that is not mounted.
fn mount_again(names: &[String]) -> Result<(), String> {
    let mut failed = None;
    for n in names {
        if mounted(n).iter().any(|m| m == n) {
            continue;
        }
        let verb = if whole(n) { "mountDisk" } else { "mount" };
        if let Err(e) = diskutil(verb, n) {
            failed = Some(e);
        }
    }
    failed.map_or(Ok(()), |e| Err(format!("remount_failed: {e}")))
}

// ---- Authorization Services (Security.framework) ----------------------

#[repr(C)]
struct AuthItem {
    name: *const c_char,
    value_length: usize,
    value: *mut c_void,
    flags: u32,
}
#[repr(C)]
struct AuthItemSet {
    count: u32,
    items: *mut AuthItem,
}
#[repr(C)]
struct ExternalForm {
    bytes: [u8; 32],
}

const FLAG_DEFAULTS: u32 = 0;
const FLAG_INTERACTION_ALLOWED: u32 = 1 << 0;
const FLAG_EXTEND_RIGHTS: u32 = 1 << 1;
const ERR_SUCCESS: i32 = 0;
const ERR_DENIED: i32 = -60005;
const ERR_CANCELED: i32 = -60006;

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn AuthorizationCreate(
        rights: *const AuthItemSet,
        env: *const AuthItemSet,
        flags: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn AuthorizationCopyRights(
        auth: *mut c_void,
        rights: *const AuthItemSet,
        env: *const AuthItemSet,
        flags: u32,
        out: *mut *mut AuthItemSet,
    ) -> i32;
    fn AuthorizationMakeExternalForm(auth: *mut c_void, ext: *mut ExternalForm) -> i32;
    fn AuthorizationFree(auth: *mut c_void, flags: u32) -> i32;
}

/// An authorization that holds the right to open one device. It is freed on
/// drop.
struct Auth(*mut c_void);

impl Drop for Auth {
    fn drop(&mut self) {
        // SAFETY: self.0 came from AuthorizationCreate and is freed only here.
        unsafe { AuthorizationFree(self.0, FLAG_DEFAULTS) };
    }
}

/// Shows the system's administrator window, once, to get the right that
/// authopen checks to open `raw` for reading and writing
/// (sys.openfile.readwrite.<path>, as named in `man authopen`). The question
/// names the drive by `name` and also by its device. The error is "permission"
/// if the user cancels or is refused.
fn authorize(raw: &str, name: &str) -> Result<Auth, String> {
    let right = CString::new(format!("sys.openfile.readwrite.{raw}")).map_err(|e| e.to_string())?;
    let bsd = raw.trim_start_matches("/dev/r");
    // a drive without a name is named by its device
    let drive = match name.is_empty() || name.ends_with(bsd) {
        true => bsd.to_string(),
        false => format!("{name} ({bsd})"),
    };
    let text = if crate::spanish() {
        format!("XFDefrag necesita permiso para leer y escribir en la unidad {drive}.")
    } else {
        format!("XFDefrag needs permission to read and write the drive {drive}.")
    };
    let mut prompt = CString::new(text).map_err(|e| e.to_string())?.into_bytes();
    let mut item = AuthItem {
        name: right.as_ptr(),
        value_length: 0,
        value: std::ptr::null_mut(),
        flags: 0,
    };
    let rights = AuthItemSet {
        count: 1,
        items: &mut item,
    };
    let mut pitem = AuthItem {
        name: c"prompt".as_ptr(), // kAuthorizationEnvironmentPrompt
        value_length: prompt.len(),
        value: prompt.as_mut_ptr().cast(),
        flags: 0,
    };
    let env = AuthItemSet {
        count: 1,
        items: &mut pitem,
    };
    let mut a: *mut c_void = std::ptr::null_mut();
    // SAFETY: null rights and environment are allowed, and a receives the
    // handle.
    let st =
        unsafe { AuthorizationCreate(std::ptr::null(), std::ptr::null(), FLAG_DEFAULTS, &mut a) };
    if st != ERR_SUCCESS {
        return Err(format!("open_failed: AuthorizationCreate {st}"));
    }
    let auth = Auth(a);
    let flags = FLAG_INTERACTION_ALLOWED | FLAG_EXTEND_RIGHTS;
    // SAFETY: rights and env point at items whose strings (right, prompt)
    // outlive the call, and a null out asks for no copy of the rights.
    let st = unsafe { AuthorizationCopyRights(auth.0, &rights, &env, flags, std::ptr::null_mut()) };
    match st {
        ERR_SUCCESS => Ok(auth),
        ERR_CANCELED => Err("cancelled".into()),
        ERR_DENIED => Err("permission".into()),
        _ => Err(format!("open_failed: AuthorizationCopyRights {st}")),
    }
}

/// Makes authopen open `raw` with the right in `auth` (read from its stdin,
/// -extauth) and send the descriptor back over a socket (-stdoutpipe).
fn authopen(raw: &str, auth: &Auth) -> Result<OwnedFd, String> {
    let mut ext = ExternalForm { bytes: [0; 32] };
    // SAFETY: auth is live and ext has the 32 bytes the external form takes.
    if unsafe { AuthorizationMakeExternalForm(auth.0, &mut ext) } != ERR_SUCCESS {
        return Err("open_failed: AuthorizationMakeExternalForm".into());
    }
    let (mine, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    let mut child = Command::new("/usr/libexec/authopen")
        .args([
            "-stdoutpipe",
            "-extauth",
            "-o",
            &(libc::O_RDWR | libc::O_EXLOCK).to_string(),
            raw,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::from(OwnedFd::from(theirs)))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("open_failed: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&ext.bytes);
    }
    let fd = recv_fd(&mine);
    drop(mine);
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    fd.ok_or_else(|| {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        // authopen refuses when the right was not granted in the end
        if why.is_empty() {
            "permission".to_string()
        } else {
            format!("open_failed: {why}")
        }
    })
}

/// Receives one descriptor sent with SCM_RIGHTS (authopen -stdoutpipe).
fn recv_fd(sock: &UnixStream) -> Option<OwnedFd> {
    let mut data = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: data.as_mut_ptr().cast(),
        iov_len: data.len(),
    };
    // SAFETY: CMSG_SPACE only computes a size.
    let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<libc::c_int>() as u32) } as usize;
    let mut cbuf = vec![0u64; space.div_ceil(8)];
    // SAFETY: an all-zero msghdr is valid (null pointers, zero lengths).
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    m.msg_iov = &mut iov;
    m.msg_iovlen = 1;
    m.msg_control = cbuf.as_mut_ptr().cast();
    m.msg_controllen = space as _;
    let r = loop {
        // SAFETY: m points at iov and cbuf, which live through the call.
        let r = unsafe { libc::recvmsg(sock.as_raw_fd(), &mut m, 0) };
        if r >= 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            break r;
        }
    };
    if r <= 0 {
        return None;
    }
    // SAFETY: m was filled by recvmsg, c is checked for null before use, and a
    // SCM_RIGHTS header carries at least one int.
    let c = unsafe { libc::CMSG_FIRSTHDR(&m) };
    if c.is_null()
        || unsafe { (*c).cmsg_level != libc::SOL_SOCKET || (*c).cmsg_type != libc::SCM_RIGHTS }
    {
        return None;
    }
    let mut fd: libc::c_int = -1;
    // SAFETY: see CMSG_FIRSTHDR above.
    unsafe {
        std::ptr::copy_nonoverlapping(libc::CMSG_DATA(c), (&mut fd as *mut libc::c_int).cast(), 4)
    };
    // SAFETY: the descriptor just received is ours alone.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Whether the descriptor still reads. A drive that is unplugged and plugged in
/// again keeps its name, but the old descriptor fails every read. Raw devices
/// read whole sectors into an aligned buffer, and 4096 bytes cover both 512-
/// and 4096-byte sectors.
fn reads(fd: &File) -> bool {
    #[repr(C, align(4096))]
    struct Sectors([u8; 4096]);
    let mut buf = Sectors([0; 4096]);
    fd.read_at(&mut buf.0, 0).is_ok_and(|n| n == 4096)
}

/// Devices the app holds open (and unmounted) from choosing the drive until
/// going back to the list, so that the password is asked once. It also keeps
/// the volumes the app unmounted for each device (`ours`) and those it must not
/// mount (`keep`), under the device's BSD name.
#[derive(Default)]
pub struct Held {
    open: Mutex<HashMap<String, File>>,
    ours: Mutex<HashMap<String, Vec<String>>>,
    keep: Mutex<HashSet<String>>,
}

impl Held {
    /// Opens `dev` read-write and returns the raw descriptor (kept open here).
    /// If the user cannot open it, the right is requested first and the drive
    /// is unmounted afterwards, so that a refusal changes nothing. It does
    /// nothing if the drive is already open and still reads. `name` is for the
    /// question.
    pub fn acquire(&self, dev: &str, name: &str) -> Result<i32, String> {
        let bsd = bsd_name(dev).ok_or_else(|| "not_found".to_string())?;
        let mut held = self.open.lock().unwrap();
        if let Some(fd) = held.get(&bsd) {
            if reads(fd) {
                return Ok(fd.as_raw_fd());
            }
            held.remove(&bsd);
        }
        let raw = format!("/dev/r{bsd}");
        if !std::path::Path::new(&raw).exists() {
            return Err("not_found".into());
        }
        let craw = CString::new(raw.clone()).map_err(|e| e.to_string())?;
        // A disk image attached by the user opens without a password.
        // SAFETY: craw is a NUL-terminated path that outlives the call.
        let auth = if unsafe { libc::access(craw.as_ptr(), libc::R_OK | libc::W_OK) } != 0 {
            Some(authorize(&raw, name)?)
        } else {
            None
        };
        let vols = mounted(&bsd);
        if !vols.is_empty() {
            let verb = if whole(&bsd) {
                "unmountDisk"
            } else {
                "unmount"
            };
            let wait = std::time::Duration::from_secs(2);
            if let Err(e) = crate::system::unmount_patiently(|| diskutil(verb, &bsd), wait) {
                // unmountDisk can fail halfway, so whatever was unmounted is
                // mounted again
                let _ = mount_again(&vols);
                return Err(e);
            }
            self.ours.lock().unwrap().insert(bsd.clone(), vols.clone());
            // the system opened it, so what was noted for the last drive with
            // this name does not apply to this one
            self.keep.lock().unwrap().remove(&bsd);
        }
        let fd = match &auth {
            Some(a) => authopen(&raw, a),
            None => std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_EXLOCK)
                .open(&raw)
                .map(OwnedFd::from)
                .map_err(|e| match e.raw_os_error() {
                    Some(libc::EACCES | libc::EPERM) => "permission".to_string(),
                    Some(libc::EBUSY) => format!("busy: {e}"),
                    _ => format!("open_failed: {e}"),
                }),
        };
        let fd = match fd {
            Ok(fd) => fd,
            Err(e) => {
                // Leaves it as it was, mounted.
                if !vols.is_empty() && mount_again(&vols).is_ok() {
                    self.ours.lock().unwrap().remove(&bsd);
                }
                return Err(e);
            }
        };
        // try_clone's copy is close-on-exec (authopen's is not), so no program
        // the app starts receives it. The engine, in this process, works on a
        // copy of it (--fd).
        let fd = File::from(fd.try_clone().map_err(|e| e.to_string())?);
        let raw_fd = fd.as_raw_fd();
        held.insert(bsd, fd);
        Ok(raw_fd)
    }

    /// The descriptor of `dev` for a run of the engine, or "not_open" if the
    /// app does not hold it or it no longer reads (the window opens it again).
    pub fn fd(&self, dev: &str) -> Result<i32, String> {
        let bsd = bsd_name(dev).ok_or_else(|| "not_open".to_string())?;
        let mut held = self.open.lock().unwrap();
        match held.get(&bsd) {
            Some(fd) if reads(fd) => Ok(fd.as_raw_fd()),
            Some(_) => {
                held.remove(&bsd);
                Err("not_open".into())
            }
            None => Err("not_open".into()),
        }
    }

    /// Used after a run that needs `recover`, crashed, or found the volume
    /// dirty or inconsistent. The volume is not mounted again until a run ends
    /// cleanly.
    pub fn keep_unmounted(&self, dev: &str, keep: bool) {
        let Some(bsd) = bsd_name(dev) else { return };
        let mut k = self.keep.lock().unwrap();
        if keep {
            k.insert(bsd);
        } else {
            k.remove(&bsd);
        }
    }

    /// How releasing `dev` would leave it: "later" (the app unmounted it and
    /// will mount it again), "kept" (it stays unmounted) or "none".
    pub fn state(&self, dev: &str) -> &'static str {
        let Some(bsd) = bsd_name(dev) else {
            return "none";
        };
        if !self.ours.lock().unwrap().contains_key(&bsd) {
            "none"
        } else if self.keep.lock().unwrap().contains(&bsd) {
            "kept"
        } else {
            "later"
        }
    }

    /// Closes the device. With `mount_it`, mounts again what the app unmounted,
    /// unless it must stay unmounted. Returns "ok", "none" or "kept", as
    /// udisks::Held::release.
    pub fn release(&self, dev: &str, mount_it: bool) -> Result<&'static str, String> {
        let Some(bsd) = bsd_name(dev) else {
            return Ok("none");
        };
        self.open.lock().unwrap().remove(&bsd); // the descriptor closes here
        let vols = match self.ours.lock().unwrap().get(&bsd) {
            Some(v) => v.clone(),
            None => return Ok("none"),
        };
        if !mount_it || self.keep.lock().unwrap().contains(&bsd) {
            return Ok("kept");
        }
        mount_again(&vols)?;
        self.ours.lock().unwrap().remove(&bsd);
        Ok("ok")
    }

    /// Used when closing the app. It releases everything and mounts again what
    /// the app unmounted, unless it must stay unmounted.
    pub fn release_all(&self) {
        let mut devs: HashSet<String> = self.open.lock().unwrap().keys().cloned().collect();
        devs.extend(self.ours.lock().unwrap().keys().cloned());
        for d in devs {
            let _ = self.release(&d, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsd_names_as_the_engine_reads_them() {
        assert_eq!(bsd_name("/dev/disk4s1").as_deref(), Some("disk4s1"));
        assert_eq!(bsd_name("/dev/rdisk4s1").as_deref(), Some("disk4s1"));
        assert_eq!(bsd_name("disk12").as_deref(), Some("disk12"));
        assert_eq!(bsd_name("/dev/disk4s"), None);
        assert_eq!(bsd_name("/dev/diskX"), None);
        assert_eq!(bsd_name("/Users/me/a.img"), None);
        assert!(whole("disk4"));
        assert!(!whole("disk4s1"));
    }

    /// A device only root can open, with the right to open it allowed or denied
    /// in the authorization database instead of in the password window (gui.yml
    /// sets that up on macOS). It is opened once and held, or refused.
    #[test]
    #[ignore]
    fn opens_a_root_only_device_once_with_the_right() {
        let dev = std::env::var("XFDEFRAG_TEST_DEVICE").expect("XFDEFRAG_TEST_DEVICE");
        let h = Held::default();
        if std::env::var_os("XFDEFRAG_TEST_DENIED").is_some() {
            assert_eq!(h.acquire(&dev, "USB"), Err("permission".to_string()));
            assert_eq!(h.fd(&dev), Err("not_open".to_string()));
            return;
        }
        let fd = h.acquire(&dev, "USB").unwrap();
        assert_eq!(h.acquire(&dev, "USB"), Ok(fd)); // held, so nothing is asked again
        assert_eq!(h.fd(&dev), Ok(fd));
        assert_eq!(h.state(&dev), "none"); // it was not mounted
                                           // nor can anything else write to it meanwhile, a mount included
        let raw = format!("/dev/r{}", bsd_name(&dev).unwrap());
        let auth = authorize(&raw, "").unwrap();
        assert!(authopen(&raw, &auth).is_err());
        assert_eq!(h.release(&dev, true), Ok("none"));
        assert_eq!(h.fd(&dev), Err("not_open".to_string()));
        assert!(authopen(&raw, &auth).is_ok());
    }

    #[test]
    fn a_drive_not_held_is_not_open() {
        let h = Held::default();
        assert_eq!(h.fd("/dev/disk99s1"), Err("not_open".to_string()));
        assert_eq!(h.state("/dev/disk99s1"), "none");
        assert_eq!(h.release("/dev/disk99s1", true), Ok("none"));
    }
}
