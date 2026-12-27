// SPDX-License-Identifier: MIT
//! On Linux the drives are used through udisks2 over D-Bus. The app runs as the
//! user, so it cannot open /dev/sdX itself. udisks2 lists the volumes, unmounts
//! them and opens the device (OpenDevice, for which polkit asks for the
//! administrator password), and the descriptor goes to the engine with --fd.
//! Only the AppImage is published for Linux, so there is no pkexec helper to
//! install.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::Mutex;
use zbus::{block_on, Connection, DBusError, OwnedObjectPath, OwnedVariant, Variant};

use crate::engine::Drive;

const DEST: &str = "org.freedesktop.UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FS: &str = "org.freedesktop.UDisks2.Filesystem";
const PART: &str = "org.freedesktop.UDisks2.Partition";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const ESP_GPT: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

type Props = HashMap<String, OwnedVariant>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

/// A block device (udisks2 opens it). Anything else is an image file.
pub fn is_device(dev: &str) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(dev).is_ok_and(|m| m.file_type().is_block_device())
}

fn connect() -> Result<Connection, String> {
    block_on(Connection::system()).map_err(|_| "no_udisks".to_string())
}

fn objects(c: &Connection) -> Result<Objects, String> {
    let reply = block_on(c.call_method(
        Some(DEST),
        "/org/freedesktop/UDisks2",
        Some("org.freedesktop.DBus.ObjectManager"),
        "GetManagedObjects",
        &(),
    ))
    .map_err(|_| "no_udisks".to_string())?;
    reply
        .body()
        .deserialize::<Objects>()
        .map_err(|e| e.to_string())
}

fn s(p: &Props, k: &str) -> String {
    match p.get(k).map(|v| &**v) {
        Some(Variant::Str(x)) => x.to_string(),
        _ => String::new(),
    }
}
fn b(p: &Props, k: &str) -> bool {
    matches!(p.get(k).map(|v| &**v), Some(Variant::Bool(true)))
}
fn t(p: &Props, k: &str) -> u64 {
    match p.get(k).map(|v| &**v) {
        Some(Variant::U64(x)) => *x,
        _ => 0,
    }
}
fn o(p: &Props, k: &str) -> String {
    match p.get(k).map(|v| &**v) {
        Some(Variant::ObjectPath(x)) => x.to_string(),
        _ => String::new(),
    }
}
/// A byte string (ay), without its final NUL.
fn bytes_of(v: &Variant) -> String {
    let mut out = Vec::new();
    if let Variant::Array(a) = v {
        for x in a.iter() {
            if let Variant::U8(c) = x {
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
        Some(Variant::Array(a)) => a.iter().map(bytes_of).filter(|m| !m.is_empty()).collect(),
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

/// FAT and exFAT volumes, except the EFI system partition and those udisks
/// hides (`HintIgnore`). Internal disks are included only with `all`. A drive
/// is removable according to udisks (`HintSystem` off, which is also the case
/// for loop devices), its removable flags or its USB bus. The fs is
/// FAT12/FAT16/FAT32 when udisks knows it, while the engine's `list` says only
/// "FAT".
pub fn list(all: bool) -> Result<Vec<Drive>, String> {
    Ok(drives_in(&objects(&connect()?)?, all))
}

/// `dev` with its numbers padded, so that loop2 is sorted before loop10.
fn natural(dev: &str) -> String {
    dev.as_bytes()
        .chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit())
        .map(|run| match String::from_utf8_lossy(run) {
            n if run[0].is_ascii_digit() => format!("{n:0>20}"),
            text => text.into_owned(),
        })
        .collect()
}

fn drives_in(objs: &Objects, all: bool) -> Vec<Drive> {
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
            media_removable: drive.is_some_and(|d| b(d, "MediaRemovable")),
        });
    }
    out.sort_by_cached_key(|d| natural(&d.device));
    out
}

/// udisks2 errors as the codes the window translates. Any other is `otherwise:
/// <udisks2's message>` (shown under "Details").
fn code(e: zbus::Error, otherwise: &str) -> String {
    let (n, m) = match &e {
        zbus::Error::MethodError(name, msg, _) => (name.as_ref(), msg.as_deref()),
        // the same, for the errors that D-Bus itself names
        zbus::Error::FDO(e) => (e.name(), e.description()),
        _ => return format!("{otherwise}: {e}"),
    };
    let (n, m) = (n.as_str(), m.unwrap_or(""));
    // the user refused. Without "Dismissed", it is the system that refuses
    if n.ends_with(".NotAuthorizedDismissed") || n.ends_with(".Cancelled") {
        return "cancelled".into();
    }
    if n.contains("NotAuthorized") {
        return "permission".into();
    }
    if n.ends_with(".DeviceBusy") || m.contains("busy") {
        return format!("busy: {m}");
    }
    format!("{otherwise}: {m}")
}

struct Open {
    fd: File,
    path: OwnedObjectPath,
}

/// Devices the app holds open (and unmounted) from choosing the drive until
/// going back to the list, so that the password is asked once. It also keeps
/// those it unmounted and has not mounted again yet (`ours`), and those it must
/// not mount (`keep`).
/// Each one is stored under the device's own name (`key`), not under the link
/// it was given as.
#[derive(Default)]
pub struct Held {
    open: Mutex<HashMap<String, Open>>,
    ours: Mutex<HashSet<String>>,
    keep: Mutex<HashSet<String>>,
}

impl Held {
    /// Unmounts `dev` if it is mounted and opens it read-write with O_EXCL.
    /// Returns the raw descriptor (kept open here). It does nothing if the
    /// drive is already open and still reads. udisks2 writes the question
    /// itself, with the drive's name.
    pub fn acquire(&self, dev: &str, _name: &str) -> Result<i32, String> {
        let dev = &key(dev);
        let mut held = self.open.lock().unwrap();
        if let Some(h) = held.get(dev) {
            if reads(&h.fd) {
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
            let opts: HashMap<&str, Variant> = HashMap::new();
            block_on(c.call_method(Some(DEST), path, Some(FS), "Unmount", &(opts,)))
                .map_err(|e| code(e, "unmount_failed"))?;
            unmounted = true;
            self.ours.lock().unwrap().insert(dev.to_string());
            // the system opened it, so what was noted for the last drive with
            // this name does not apply to this one
            self.keep.lock().unwrap().remove(dev);
        }
        let mut opts: HashMap<&str, Variant> = HashMap::new();
        opts.insert("flags", Variant::I32(libc::O_EXCL));
        let reply =
            block_on(c.call_method(Some(DEST), path, Some(BLOCK), "OpenDevice", &("rw", opts)))
                .map_err(|e| {
                    let c2 = code(e, "open_failed");
                    // Leaves it as it was, mounted.
                    if unmounted && mount(&c, path).is_ok() {
                        self.ours.lock().unwrap().remove(dev);
                    }
                    c2
                })?;
        let fd: zbus::OwnedFd = reply.body().deserialize().map_err(|e| e.to_string())?;
        // try_clone's copy is close-on-exec, so no program the app starts
        // receives it. The engine, in this process, works on a copy of it
        // (--fd).
        let fd = File::from(OwnedFd::from(fd).try_clone().map_err(|e| e.to_string())?);
        let raw = fd.as_raw_fd();
        held.insert(
            dev.to_string(),
            Open {
                fd,
                path: path.clone(),
            },
        );
        Ok(raw)
    }

    /// The descriptor of `dev` for a run of the engine, or "not_open" if the
    /// app does not hold it or it no longer reads (the window opens it again).
    pub fn fd(&self, dev: &str) -> Result<i32, String> {
        let dev = &key(dev);
        let mut held = self.open.lock().unwrap();
        match held.get(dev) {
            Some(h) if reads(&h.fd) => Ok(h.fd.as_raw_fd()),
            Some(_) => {
                held.remove(dev);
                Err("not_open".into())
            }
            None => Err("not_open".into()),
        }
    }

    /// How releasing `dev` would leave it: "later" (the app unmounted it and
    /// will mount it again), "kept" (it stays unmounted) or "none".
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

    /// Used after a run that needs `recover`, crashed, or found the volume
    /// dirty or inconsistent. The volume is not mounted again until a run ends
    /// cleanly, whatever the window asks.
    pub fn keep_unmounted(&self, dev: &str, keep: bool) {
        let dev = &key(dev);
        let mut k = self.keep.lock().unwrap();
        if keep {
            k.insert(dev.to_string());
        } else {
            k.remove(dev);
        }
    }

    /// Closes the device. With `mount`, mounts it again (as udisks2 does for
    /// the user, under /media or /run/media) if the app unmounted it, unless it
    /// must stay unmounted. Returns "ok" if it was mounted again, "none" if the
    /// app did not unmount it and "kept" if it stays unmounted.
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
        // Closing a device that was open read-write makes udev probe it again.
        // A mount at that moment may fail, so it is tried a few times.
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

    /// Used when closing the app. It releases everything and mounts again what
    /// the app unmounted, unless it must stay unmounted.
    pub fn release_all(&self) {
        // Each device is handled once, because a failed remount must not be
        // tried again.
        let mut devs: HashSet<String> = self.open.lock().unwrap().keys().cloned().collect();
        devs.extend(self.ours.lock().unwrap().iter().cloned());
        for d in devs {
            let _ = self.release(&d, true);
        }
    }
}

/// Whether the descriptor still reads. A drive that is unplugged and plugged in
/// again keeps its name, but the old descriptor fails every read.
fn reads(fd: &File) -> bool {
    let mut sector = [0u8; 512];
    fd.read_at(&mut sector, 0).is_ok_and(|n| n == sector.len())
}

/// The device a name refers to. A link such as /dev/disk/by-id/... gives the
/// device it points to.
fn key(dev: &str) -> String {
    std::fs::canonicalize(dev)
        .map_or_else(|_| dev.to_string(), |p| p.to_string_lossy().into_owned())
}

/// The udisks2 object of `dev`, a name as returned by key().
fn find(objs: &Objects, dev: &str) -> Option<(OwnedObjectPath, HashMap<String, Props>)> {
    objs.iter()
        .find(|(_, i)| {
            i.get(BLOCK).is_some_and(|bl| {
                device_of(bl) == dev || bl.get("Device").is_some_and(|v| bytes_of(v) == dev)
            })
        })
        .map(|(p, i)| (p.clone(), i.clone()))
}

fn mount(c: &Connection, path: &OwnedObjectPath) -> Result<(), zbus::Error> {
    let opts: HashMap<&str, Variant> = HashMap::new();
    block_on(c.call_method(Some(DEST), path, Some(FS), "Mount", &(opts,))).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held_file(h: &Held, dev: &str, bytes: usize) -> i32 {
        // one file per test, because they run in parallel
        let name = dev.rsplit('/').next().unwrap();
        let f = std::env::temp_dir().join(format!("xfdefrag-held-{}-{name}", std::process::id()));
        std::fs::write(&f, vec![0u8; bytes]).unwrap();
        let fd = File::open(&f).unwrap();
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

    /// The properties udisks2 reports for `dev`, on a drive with these
    /// properties.
    fn volume(objs: &mut Objects, dev: &str, media_removable: bool) {
        let path = |kind: &str| {
            let name = dev.rsplit('/').next().unwrap();
            OwnedObjectPath::try_from(format!("/org/freedesktop/UDisks2/{kind}/{name}")).unwrap()
        };
        let props = |all: Vec<(&str, Variant)>| -> Props {
            let own = |(k, v): (&str, Variant)| (k.to_string(), v.try_into().unwrap());
            all.into_iter().map(own).collect()
        };
        let device = [dev.as_bytes(), b"\0"].concat();
        let block = props(vec![
            ("Device", device.into()),
            ("Drive", Variant::from(path("drives"))),
            ("IdUsage", "filesystem".into()),
            ("IdType", "exfat".into()),
            ("Size", 1024u64.into()),
            ("HintSystem", false.into()),
        ]);
        let drive = props(vec![
            ("Removable", true.into()),
            ("MediaRemovable", media_removable.into()),
            ("ConnectionBus", "usb".into()),
        ]);
        objs.insert(path("block_devices"), [(BLOCK.to_string(), block)].into());
        objs.insert(path("drives"), [(DRIVE.to_string(), drive)].into());
    }

    // For the list, an external disk is as removable as a stick, but if it were
    // shown as a stick the user would take it for another drive.
    #[test]
    fn an_external_disk_is_listed_and_is_not_said_to_be_a_stick() {
        let mut objs = Objects::new();
        volume(&mut objs, "/dev/sdb1", true);
        volume(&mut objs, "/dev/sdc1", false);
        let drives = drives_in(&objs, false);
        let said = |d: &Drive| (d.device.clone(), d.removable, d.media_removable);
        let said: Vec<_> = drives.iter().map(said).collect();
        let is = |dev: &str, media| (dev.to_string(), true, media);
        assert_eq!(said, [is("/dev/sdb1", true), is("/dev/sdc1", false)]);
    }

    #[test]
    fn the_drives_are_in_the_order_a_person_counts() {
        let mut objs = Objects::new();
        for dev in ["loop10", "sda10", "loop2", "sda2", "loop1p1"] {
            volume(&mut objs, &format!("/dev/{dev}"), true);
        }
        let drives = drives_in(&objs, true);
        let order: Vec<_> = drives.iter().map(|d| &d.device[5..]).collect();
        assert_eq!(order, ["loop1p1", "loop2", "loop10", "sda2", "sda10"]);
    }

    // A service that answers with an error of D-Bus' own gives the reason as
    // udisks2 does. A drive in use is still tried again, and the rest is shown
    // without the error's name.
    #[test]
    fn an_error_of_dbus_itself_is_read_as_one_of_udisks2() {
        let failed = |m: &str| zbus::fdo::Error::Failed(m.into()).into();
        let busy = "target is busy";
        assert_eq!(
            code(failed(busy), "unmount_failed"),
            format!("busy: {busy}")
        );
        assert_eq!(code(failed("no"), "open_failed"), "open_failed: no");
    }

    // The password is asked for once, because every run reuses the descriptor
    // opened when the drive was chosen.
    #[test]
    fn a_held_drive_gives_the_same_descriptor_to_every_run() {
        let h = Held::default();
        let fd = held_file(&h, "/dev/xfdtest1", 4096);
        assert_eq!(h.fd("/dev/xfdtest1"), Ok(fd));
        assert_eq!(h.fd("/dev/xfdtest1"), Ok(fd));
        assert_eq!(h.state("/dev/xfdtest1"), "later");
    }

    // After unplugging the drive and plugging it in again, the old descriptor
    // no longer reads, so the window must open the drive again (and ask again).
    #[test]
    fn a_descriptor_that_no_longer_reads_is_not_open() {
        let h = Held::default();
        held_file(&h, "/dev/xfdtest2", 0);
        assert_eq!(h.fd("/dev/xfdtest2"), Err("not_open".to_string()));
        assert!(h.open.lock().unwrap().is_empty());
    }

    // A drive that needs repair stays unmounted. Releasing it closes it without
    // mounting it.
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
