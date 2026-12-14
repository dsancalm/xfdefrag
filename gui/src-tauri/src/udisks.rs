// SPDX-License-Identifier: MIT
//! Linux: drives through udisks2 over D-Bus. The app runs as the user, so it
//! cannot open /dev/sdX itself: udisks2 lists the volumes, unmounts them and
//! opens the device (OpenDevice; polkit asks for the administrator password)
//! and the descriptor goes to the CLI with --fd. Only AppImage is published
//! for Linux, so there is no pkexec helper to install.

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Mutex;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::cli::Drive;

const DEST: &str = "org.freedesktop.UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FS: &str = "org.freedesktop.UDisks2.Filesystem";
const PART: &str = "org.freedesktop.UDisks2.Partition";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const ESP_GPT: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

pub fn is_device(dev: &str) -> bool {
    dev.starts_with("/dev/")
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
    reply.body().deserialize::<Objects>().map_err(|e| e.to_string())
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
    let pref = block.get("PreferredDevice").map(|v| bytes_of(v)).unwrap_or_default();
    if pref.is_empty() {
        block.get("Device").map(|v| bytes_of(v)).unwrap_or_default()
    } else {
        pref
    }
}

/// The same choice as list_volumes in src/platform_linux.c: FAT and exFAT,
/// not the EFI system partition; internal disks only with `all`.
pub fn list(all: bool) -> Result<Vec<Drive>, String> {
    let c = connect()?;
    let objs = objects(&c)?;
    let mut out = Vec::new();
    for ifaces in objs.values() {
        let Some(block) = ifaces.get(BLOCK) else { continue };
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
            mounted_at: mount_points(ifaces.get(FS)).into_iter().next().unwrap_or_default(),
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
    unmounted: bool,
}

/// Devices the app holds open (and unmounted) between the analysis, the
/// plan and the work, so the password is asked once.
#[derive(Default)]
pub struct Held(Mutex<HashMap<String, Open>>);

impl Held {
    /// Unmounts `dev` if mounted and opens it read-write with O_EXCL;
    /// returns the raw descriptor (kept open here).
    pub fn acquire(&self, dev: &str) -> Result<i32, String> {
        let mut held = self.0.lock().unwrap();
        if let Some(h) = held.get(dev) {
            return Ok(h.fd.as_raw_fd());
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
        }
        let mut opts: HashMap<&str, Value> = HashMap::new();
        opts.insert("flags", Value::I32(libc::O_EXCL));
        let reply = c
            .call_method(Some(DEST), path, Some(BLOCK), "OpenDevice", &("rw", opts))
            .map_err(|e| {
                let c2 = code(e, "open_failed");
                // Leave it as it was: mounted.
                if unmounted {
                    let _ = mount(&c, path);
                }
                c2
            })?;
        let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(|e| e.to_string())?;
        let fd: OwnedFd = fd.into();
        // Above 2 and close-on-exec: it reaches the CLI only as its fd 3.
        let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
        if raw < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        drop(fd);
        let fd = unsafe { <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(raw) };
        held.insert(dev.to_string(), Open { fd, path: path.clone(), unmounted });
        Ok(raw)
    }

    /// Closes the device; with `mount`, mounts it (as udisks2 does for the
    /// user, under /media or /run/media) unless it already is.
    pub fn release(&self, dev: &str, mount_it: bool) -> Result<(), String> {
        let held = self.0.lock().unwrap().remove(dev);
        let path = match held {
            Some(h) => {
                drop(h.fd);
                Some(h.path)
            }
            None => None,
        };
        if !mount_it {
            return Ok(());
        }
        let c = connect()?;
        let path = match path {
            Some(p) => p,
            None => find(&objects(&c)?, dev).ok_or_else(|| "not_found".to_string())?.0,
        };
        match mount(&c, &path) {
            Ok(()) => Ok(()),
            Err(zbus::Error::MethodError(n, _, _)) if n.as_str().ends_with(".AlreadyMounted") => Ok(()),
            Err(e) => Err(code(e, "remount_failed")),
        }
    }

    /// Closing the app: let go of everything; with `remount`, mount again
    /// what the app unmounted.
    pub fn release_all(&self, remount: bool) {
        let held: Vec<(String, bool)> =
            self.0.lock().unwrap().iter().map(|(d, h)| (d.clone(), h.unmounted)).collect();
        for (d, unmounted) in held {
            let _ = self.release(&d, remount && unmounted);
        }
    }
}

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
    let opts: HashMap<&str, Value> = HashMap::new();
    c.call_method(Some(DEST), path, Some(FS), "Mount", &(opts,)).map(|_| ())
}
