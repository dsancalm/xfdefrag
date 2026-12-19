// SPDX-License-Identifier: MIT
//! Linux: drives through udisks2 over D-Bus. The app runs as the user, so it
//! cannot open /dev/sdX itself: udisks2 lists the volumes, unmounts them and
//! opens the device (OpenDevice; polkit asks for the administrator password)
//! and the descriptor goes to the engine with --fd. Only AppImage is published
//! for Linux, so there is no pkexec helper to install.

use std::collections::{HashMap, HashSet};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Mutex;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::engine::Drive;

const DEST: &str = "org.freedesktop.UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FS: &str = "org.freedesktop.UDisks2.Filesystem";
const PART: &str = "org.freedesktop.UDisks2.Partition";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const ESP_GPT: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

/// A block device (udisks2 opens it); anything else is an image file.
pub fn is_device(dev: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(dev).is_ok_and(|m| m.file_type().is_block_device())
}

/// Whether `path`, whose volume statfs described in `sf`, is on a mounted
/// FAT or exFAT volume (the one statfs names, so not a volume mounted inside
/// it), as plat_volume_of in rust/engine/src/plat/linux.rs decides it. The app offers
/// images when udisks2 is missing, so the kernel drivers' mounts need no
/// udisks2.
pub fn on_fat_volume(path: &str, sf: &libc::statfs) -> Result<bool, String> {
    Ok(match sf.f_type {
        // EXFAT_SUPER_MAGIC: the libc crate has no constant for it.
        libc::MSDOS_SUPER_MAGIC | 0x2011_bab0 => true,
        libc::FUSE_SUPER_MAGIC => fuse_on_fat(path)?,
        _ => false,
    })
}

/// A FUSE mount's type is "fuse.*" (sshfs, rclone, gocryptfs: never FAT) or,
/// for a driver on a block device, "fuseblk" (exfat-fuse as ntfs-3g). For
/// fuseblk udev tells what the device holds, as udev_fstype in
/// rust/engine/src/plat/linux.rs reads it; udisks2 if udev does not know; true if
/// neither tells, so that the engine is never given a file it would take for
/// the drive.
fn fuse_on_fat(path: &str) -> Result<bool, String> {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(path).map_err(|e| e.to_string())?.dev();
    let mm = format!("{}:{}", libc::major(dev), libc::minor(dev));
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if mount_type(&info, &mm).is_some_and(|t| t != "fuseblk") {
        return Ok(false);
    }
    let udev = std::fs::read_to_string(format!("/run/udev/data/b{mm}")).unwrap_or_default();
    match udev
        .lines()
        .filter_map(|l| l.strip_prefix("E:ID_FS_TYPE="))
        .next_back()
    {
        Some(t) if !t.is_empty() => Ok(matches!(t, "vfat" | "exfat")),
        _ => Ok(udisks_on_fat(path)),
    }
}

/// The type of the mount of device `mm` ("8:17") in /proc/self/mountinfo:
/// ID PARENT MAJ:MIN ROOT DIR OPTIONS [OPTIONAL...] - TYPE SOURCE SUPEROPTIONS
fn mount_type<'a>(info: &'a str, mm: &str) -> Option<&'a str> {
    info.lines().find_map(|l| {
        let mut f = l.split(' ');
        if f.nth(2)? != mm {
            return None;
        }
        f.skip_while(|x| *x != "-").nth(1)
    })
}

/// udisks2 tells for the block device under a FUSE mount, under one of its
/// mount points on the same device; true if udisks2 cannot tell.
fn udisks_on_fat(path: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let (Ok(real), Ok(m)) = (std::fs::canonicalize(path), std::fs::metadata(path)) else {
        return true;
    };
    let Ok(objs) = connect().and_then(|c| objects(&c)) else {
        return true;
    };
    objs.values().any(|ifaces| {
        ifaces
            .get(BLOCK)
            .is_some_and(|b| matches!(s(b, "IdType").as_str(), "vfat" | "exfat"))
            && mount_points(ifaces.get(FS)).iter().any(|mp| {
                real.starts_with(mp) && std::fs::metadata(mp).is_ok_and(|d| d.dev() == m.dev())
            })
    })
}

fn connect() -> Result<Connection, String> {
    Connection::system().map_err(|_| "no_udisks".to_string())
}

fn objects(c: &Connection) -> Result<Objects, String> {
    let reply = c
        .call_method(
            Some(DEST),
            "/org/freedesktop/UDisks2",
            Some("org.freedesktop.DBus.ObjectManager"),
            "GetManagedObjects",
            &(),
        )
        .map_err(|_| "no_udisks".to_string())?;
    reply
        .body()
        .deserialize::<Objects>()
        .map_err(|e| e.to_string())
}

fn s(p: &Props, k: &str) -> String {
    match p.get(k).map(|v| &**v) {
        Some(Value::Str(x)) => x.to_string(),
        _ => String::new(),
    }
}
fn b(p: &Props, k: &str) -> bool {
    matches!(p.get(k).map(|v| &**v), Some(Value::Bool(true)))
}
fn t(p: &Props, k: &str) -> u64 {
    match p.get(k).map(|v| &**v) {
        Some(Value::U64(x)) => *x,
        _ => 0,
    }
}
fn o(p: &Props, k: &str) -> String {
    match p.get(k).map(|v| &**v) {
        Some(Value::ObjectPath(x)) => x.to_string(),
        _ => String::new(),
    }
}
/// A byte string (ay), without its final NUL.
fn bytes_of(v: &Value) -> String {
    let mut out = Vec::new();
    if let Value::Array(a) = v {
        for x in a.iter() {
            if let Value::U8(c) = x {
                out.push(*c);
            }
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    String::from_utf8_lossy(&out).into_owned()
}
fn mount_points(p: Option<&Props>) -> Vec<String> {
    match p.and_then(|p| p.get("MountPoints")).map(|v| &**v) {
        Some(Value::Array(a)) => a.iter().map(bytes_of).filter(|m| !m.is_empty()).collect(),
        _ => Vec::new(),
    }
}
fn device_of(block: &Props) -> String {
    let pref = block
        .get("PreferredDevice")
        .map(|v| bytes_of(v))
        .unwrap_or_default();
    if pref.is_empty() {
        block.get("Device").map(|v| bytes_of(v)).unwrap_or_default()
    } else {
        pref
    }
}

/// FAT and exFAT volumes, not the EFI system partition nor those udisks
/// hides (`HintIgnore`); internal disks only with `all`. Removable is udisks'
/// own view (`HintSystem` off, which loop devices also are), or the drive's
/// removable flags or USB bus. Not the same as list_volumes in
/// rust/engine/src/plat/linux.rs (and so the macOS app): the engine goes by the sysfs
/// `removable` bit, a `/usb` sysfs path or an `mmcblk` name and skips loop
/// devices without --all, and its fs is only "FAT" or "exFAT", where this
/// gives FAT12/FAT16/FAT32 when udisks knows it.
pub fn list(all: bool) -> Result<Vec<Drive>, String> {
    let c = connect()?;
    let objs = objects(&c)?;
    let mut out = Vec::new();
    for ifaces in objs.values() {
        let Some(block) = ifaces.get(BLOCK) else {
            continue;
        };
        let ty = s(block, "IdType");
        if s(block, "IdUsage") != "filesystem" || (ty != "vfat" && ty != "exfat") {
            continue;
        }
        if b(block, "HintIgnore") || t(block, "Size") == 0 {
            continue;
        }
        if let Some(part) = ifaces.get(PART) {
            let pt = s(part, "Type").to_lowercase();
            if pt == ESP_GPT || pt == "0xef" {
                continue;
            }
        }
        let drive = objs
            .iter()
            .find(|(p, _)| p.as_str() == o(block, "Drive"))
            .and_then(|(_, i)| i.get(DRIVE));
        let removable = !b(block, "HintSystem")
            || drive.is_some_and(|d| {
                b(d, "Removable") || b(d, "MediaRemovable") || s(d, "ConnectionBus") == "usb"
            });
        if !all && !removable {
            continue;
        }
        let fs = if ty == "exfat" {
            "exFAT".to_string()
        } else {
            match s(block, "IdVersion").as_str() {
                v @ ("FAT12" | "FAT16" | "FAT32") => v.to_string(),
                _ => "FAT".to_string(),
            }
        };
        out.push(Drive {
            device: device_of(block),
            fs,
            label: s(block, "IdLabel"),
            mounted_at: mount_points(ifaces.get(FS))
                .into_iter()
                .next()
                .unwrap_or_default(),
            size: t(block, "Size"),
            removable,
        });
    }
    out.sort_by(|a, b| a.device.cmp(&b.device));
    Ok(out)
}

/// udisks2 errors as the codes the window translates; anything else is
/// `otherwise: <udisks2's message>` (shown under "Details").
fn code(e: zbus::Error, otherwise: &str) -> String {
    if let zbus::Error::MethodError(name, msg, _) = &e {
        let n = name.as_str();
        let m = msg.as_deref().unwrap_or("");
        if n.contains("NotAuthorized") || n.ends_with(".Cancelled") {
            return "permission".into();
        }
        if n.ends_with(".DeviceBusy") || m.contains("busy") {
            return format!("busy: {m}");
        }
        return format!("{otherwise}: {m}");
    }
    format!("{otherwise}: {e}")
}

struct Open {
    fd: OwnedFd,
    path: OwnedObjectPath,
}

/// Devices the app holds open (and unmounted) from choosing the drive until
/// going back to the list, so the password is asked once; those it
/// unmounted and has not mounted again yet (`ours`), and those it must not
/// mount (`keep`).
/// Each under the device's own name (`key`), not the link it was given as.
#[derive(Default)]
pub struct Held {
    open: Mutex<HashMap<String, Open>>,
    ours: Mutex<HashSet<String>>,
    keep: Mutex<HashSet<String>>,
}

impl Held {
    /// Unmounts `dev` if mounted and opens it read-write with O_EXCL;
    /// returns the raw descriptor (kept open here). Nothing to do if it is
    /// open already and still reads.
    pub fn acquire(&self, dev: &str) -> Result<i32, String> {
        let dev = &key(dev);
        let mut held = self.open.lock().unwrap();
        if let Some(h) = held.get(dev) {
            if reads(h.fd.as_raw_fd()) {
                return Ok(h.fd.as_raw_fd());
            }
            held.remove(dev);
        }
        let c = connect()?;
        let objs = objects(&c)?;
        let (path, ifaces) = find(&objs, dev).ok_or_else(|| "not_found".to_string())?;
        let path = &path;
        let mut unmounted = false;
        if !mount_points(ifaces.get(FS)).is_empty() {
            let opts: HashMap<&str, Value> = HashMap::new();
            c.call_method(Some(DEST), path, Some(FS), "Unmount", &(opts,))
                .map_err(|e| code(e, "unmount_failed"))?;
            unmounted = true;
            self.ours.lock().unwrap().insert(dev.to_string());
        }
        let mut opts: HashMap<&str, Value> = HashMap::new();
        opts.insert("flags", Value::I32(libc::O_EXCL));
        let reply = c
            .call_method(Some(DEST), path, Some(BLOCK), "OpenDevice", &("rw", opts))
            .map_err(|e| {
                let c2 = code(e, "open_failed");
                // Leave it as it was: mounted.
                if unmounted && mount(&c, path).is_ok() {
                    self.ours.lock().unwrap().remove(dev);
                }
                c2
            })?;
        let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(|e| e.to_string())?;
        let fd: OwnedFd = fd.into();
        // Above 2 and close-on-exec: no program the app starts gets it; the
        // engine, in this process, works on a copy of it (--fd).
        let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        drop(fd);
        let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(raw) };
        held.insert(
            dev.to_string(),
            Open {
                fd,
                path: path.clone(),
            },
        );
        Ok(raw)
    }

    /// The descriptor of `dev` for a run of the engine; "not_open" if the app
    /// does not hold it or it no longer reads (the window opens it again).
    pub fn fd(&self, dev: &str) -> Result<i32, String> {
        let dev = &key(dev);
        let mut held = self.open.lock().unwrap();
        match held.get(dev) {
            Some(h) if reads(h.fd.as_raw_fd()) => Ok(h.fd.as_raw_fd()),
            Some(_) => {
                held.remove(dev);
                Err("not_open".into())
            }
            None => Err("not_open".into()),
        }
    }

    /// How letting go of `dev` would leave it: "later" (the app unmounted
    /// it and will mount it again), "kept" (it stays unmounted) or "none".
    pub fn state(&self, dev: &str) -> &'static str {
        let dev = &key(dev);
        if !self.ours.lock().unwrap().contains(dev) {
            "none"
        } else if self.keep.lock().unwrap().contains(dev) {
            "kept"
        } else {
            "later"
        }
    }

    /// After a run that needs `recover`, died, or found the volume dirty or
    /// inconsistent: never mount it again (until a run ends cleanly), whatever
    /// the window asks.
    pub fn keep_unmounted(&self, dev: &str, keep: bool) {
        let dev = &key(dev);
        let mut k = self.keep.lock().unwrap();
        if keep {
            k.insert(dev.to_string());
        } else {
            k.remove(dev);
        }
    }

    /// Closes the device; with `mount`, mounts it again (as udisks2 does for
    /// the user, under /media or /run/media) if the app unmounted it, unless
    /// it must stay unmounted. "ok" if mounted again, "none" if the app did
    /// not unmount it, "kept" if it stays unmounted.
    pub fn release(&self, dev: &str, mount_it: bool) -> Result<&'static str, String> {
        let dev = &key(dev);
        let held = self.open.lock().unwrap().remove(dev);
        let path = held.map(|h| h.path); // the descriptor closes here
        if !self.ours.lock().unwrap().contains(dev) {
            return Ok("none");
        }
        if !mount_it || self.keep.lock().unwrap().contains(dev) {
            return Ok("kept");
        }
        let c = connect()?;
        let path = match path {
            Some(p) => p,
            None => {
                find(&objects(&c)?, dev)
                    .ok_or_else(|| "not_found".to_string())?
                    .0
            }
        };
        // Closing a device opened read-write makes udev probe it again; a
        // mount right then may fail, so try a few times.
        let mut tries = 0;
        loop {
            match mount(&c, &path) {
                Ok(()) => break,
                Err(zbus::Error::MethodError(n, _, _))
                    if n.as_str().ends_with(".AlreadyMounted") =>
                {
                    break
                }
                Err(e) if tries == 4 => return Err(code(e, "remount_failed")),
                Err(_) => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
            }
        }
        self.ours.lock().unwrap().remove(dev);
        Ok("ok")
    }

    /// Closing the app: let go of everything and mount again what the app
    /// unmounted, unless it must stay unmounted.
    pub fn release_all(&self) {
        // Each device once: a failed remount must not be tried again.
        let mut devs: HashSet<String> = self.open.lock().unwrap().keys().cloned().collect();
        devs.extend(self.ours.lock().unwrap().iter().cloned());
        for d in devs {
            let _ = self.release(&d, true);
        }
    }
}

/// Whether the descriptor still reads: a drive unplugged and plugged in
/// again keeps its name, but the old descriptor fails every read.
fn reads(fd: i32) -> bool {
    let mut sector = [0u8; 512];
    let n = unsafe { libc::pread(fd, sector.as_mut_ptr().cast(), sector.len(), 0) };
    n == sector.len() as isize
}

/// The device a name stands for: a link such as /dev/disk/by-id/... names
/// the device it points to.
fn key(dev: &str) -> String {
    std::fs::canonicalize(dev)
        .map_or_else(|_| dev.to_string(), |p| p.to_string_lossy().into_owned())
}

fn find(objs: &Objects, dev: &str) -> Option<(OwnedObjectPath, HashMap<String, Props>)> {
    let real = key(dev);
    objs.iter()
        .find(|(_, i)| {
            i.get(BLOCK).is_some_and(|bl| {
                device_of(bl) == dev
                    || bl.get("Device").is_some_and(|v| {
                        let d = bytes_of(v);
                        d == dev || d == real
                    })
            })
        })
        .map(|(p, i)| (p.clone(), i.clone()))
}

fn mount(c: &Connection, path: &OwnedObjectPath) -> Result<(), zbus::Error> {
    let opts: HashMap<&str, Value> = HashMap::new();
    c.call_method(Some(DEST), path, Some(FS), "Mount", &(opts,))
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuse_mounts_other_than_fuseblk_are_never_fat() {
        // sshfs and the like are "fuse.*": an image there is an image, also
        // without udisks2; only "fuseblk" may be an exFAT or FAT driver.
        let info = "36 25 0:52 / /home/u/remote rw,nosuid shared:7 - fuse.sshfs u@h:/ rw\n\
                    40 25 8:17 / /media/u/USB rw,nosuid shared:9 - fuseblk /dev/sdb1 rw\n";
        assert_eq!(mount_type(info, "0:52"), Some("fuse.sshfs"));
        assert_eq!(mount_type(info, "8:17"), Some("fuseblk"));
        assert_eq!(mount_type(info, "8:18"), None);
    }

    fn held_file(h: &Held, dev: &str, bytes: usize) -> i32 {
        // one file per test: they run in parallel
        let name = dev.rsplit('/').next().unwrap();
        let f = std::env::temp_dir().join(format!("xfdefrag-held-{}-{name}", std::process::id()));
        std::fs::write(&f, vec![0u8; bytes]).unwrap();
        let fd: OwnedFd = std::fs::File::open(&f).unwrap().into();
        std::fs::remove_file(&f).unwrap();
        let raw = fd.as_raw_fd();
        let path =
            OwnedObjectPath::try_from("/org/freedesktop/UDisks2/block_devices/test").unwrap();
        h.open
            .lock()
            .unwrap()
            .insert(dev.to_string(), Open { fd, path });
        h.ours.lock().unwrap().insert(dev.to_string());
        raw
    }

    // The password is asked for once: every run reuses the descriptor
    // opened when the drive was chosen.
    #[test]
    fn a_held_drive_gives_the_same_descriptor_to_every_run() {
        let h = Held::default();
        let fd = held_file(&h, "/dev/xfdtest1", 4096);
        assert_eq!(h.fd("/dev/xfdtest1"), Ok(fd));
        assert_eq!(h.fd("/dev/xfdtest1"), Ok(fd));
        assert_eq!(h.state("/dev/xfdtest1"), "later");
    }

    // Unplugged and plugged in again: the old descriptor no longer reads,
    // so the window must open the drive again (and ask again).
    #[test]
    fn a_descriptor_that_no_longer_reads_is_not_open() {
        let h = Held::default();
        held_file(&h, "/dev/xfdtest2", 0);
        assert_eq!(h.fd("/dev/xfdtest2"), Err("not_open".to_string()));
        assert!(h.open.lock().unwrap().is_empty());
    }

    // What needs repair stays unmounted: letting it go closes it, no mount.
    #[test]
    fn a_kept_drive_is_closed_and_left_unmounted() {
        let h = Held::default();
        held_file(&h, "/dev/xfdtest3", 4096);
        h.keep_unmounted("/dev/xfdtest3", true);
        assert_eq!(h.state("/dev/xfdtest3"), "kept");
        assert_eq!(h.release("/dev/xfdtest3", true), Ok("kept"));
        assert_eq!(h.fd("/dev/xfdtest3"), Err("not_open".to_string()));
    }

    #[test]
    fn a_drive_not_held_is_not_open() {
        let h = Held::default();
        assert_eq!(h.fd("/dev/xfdtest4"), Err("not_open".to_string()));
        assert_eq!(h.state("/dev/xfdtest4"), "none");
        assert_eq!(h.release("/dev/xfdtest4", true), Ok("none"));
    }
}
