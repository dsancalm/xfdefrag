// SPDX-License-Identifier: MIT
//! What the flow (flow.rs) asks of the system: the drives, the engine, the
//! file dialog. The slow work goes on threads of its own and its answer comes
//! back on the window's.

use serde_json::Value;
use slint::{ComponentHandle, Weak};
use std::cell::Cell;
use std::fs::File;
use std::future::Future;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use xfdefrag_engine::disk::Disk;

use crate::flow::{Drive, Identity, Released, RunEnd, System};
use crate::{drives, engine, AppWindow};

#[derive(Default)]
pub struct AppState {
    pub job: engine::JobSlot,
    pub held: drives::Held,
    pub quitting: AtomicBool,
}

impl AppState {
    /// Lets go of the drives, which mounts them again; what a run left needing
    /// repair stays unmounted (keep policy). The window has stopped the work by
    /// now; if it could not (the system ends the app without asking), this
    /// does, and waits for it.
    pub fn let_go(&self) {
        self.quitting.store(true, Ordering::SeqCst);
        self.job.stop_and_wait();
        self.held.release_all();
    }
}

/// Whether the system language is any Spanish (Spain or Latin America).
pub fn spanish() -> bool {
    sys_locale::get_locale()
        .unwrap_or_default()
        .to_lowercase()
        .starts_with("es")
}

#[cfg(target_os = "linux")]
const PORTAL: &str = "org.freedesktop.portal.Desktop";

pub struct Desktop {
    pub st: Arc<AppState>,
    window: Weak<AppWindow>,
    /// The latest run: a stop is for it only.
    run: Cell<u64>,
    t0: Instant,
}

impl Desktop {
    pub fn new(st: Arc<AppState>, window: Weak<AppWindow>) -> Self {
        Self {
            st,
            window,
            run: Cell::new(0),
            t0: Instant::now(),
        }
    }
}

/// Runs `f` on a thread of its own, so that the window does not freeze.
async fn off<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || tx.send_blocking(f()));
    rx.recv().await.unwrap_or_else(|e| Err(e.to_string()))
}

/// Adds an event for the window. A progress that it had no time to look at
/// gives way to the next one: they would pile up if they came faster than the
/// window paints, and only the last says how things are.
fn queue(events: &mut Vec<Value>, v: Value) {
    match events.last_mut() {
        Some(last) if last["event"] == "progress" && v["event"] == "progress" => *last = v,
        _ => events.push(v),
    }
}

impl System for Desktop {
    fn spawn(&self, f: impl Future<Output = ()> + 'static) {
        // INFALLIBLE: the flow runs on the window's thread, with the backend chosen
        slint::spawn_local(f).expect("on the window's thread");
    }

    fn now(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    async fn sleep(&self, secs: f64) {
        let (tx, rx) = async_channel::bounded::<()>(1);
        slint::Timer::single_shot(Duration::from_secs_f64(secs), move || drop(tx));
        let _ = rx.recv().await;
    }

    /// On Linux from udisks2 (the engine's `list` would need root to read the
    /// devices); on macOS from the engine's `list`.
    async fn list_drives(&self, all: bool) -> Result<Vec<Drive>, String> {
        let drives = off(move || drives::list(all)).await?;
        let shown = drives.into_iter().map(|d| Drive {
            device: d.device,
            fs: d.fs,
            label: d.label,
            mounted_at: d.mounted_at,
            size: d.size,
            removable: d.removable,
            media_removable: d.media_removable,
            image: false,
        });
        Ok(shown.collect())
    }

    /// Takes the job slot, so that closing the window asks first.
    async fn open_drive(&self, device: &str, name: &str) -> Result<Identity, String> {
        let (st, device) = (self.st.clone(), device.to_string());
        let name = name.to_string();
        off(move || {
            let _busy = st.job.begin()?;
            if st.quitting.load(Ordering::SeqCst) {
                return Err("closing".into()); // quit is letting the drives go
            }
            let fd = st.held.acquire(&device, &name)?;
            // SAFETY: open for as long as it is held, and only this job, whose
            // slot is taken, lets it go.
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            Ok(identity(
                fd.try_clone_to_owned().map_err(|e| e.to_string())?.into(),
            ))
        })
        .await
    }

    async fn holds(&self, device: &str) -> bool {
        let (st, device) = (self.st.clone(), device.to_string());
        let open = off(move || Ok(st.held.fd(&device).is_ok())).await;
        open.unwrap_or(false)
    }

    fn drive_state(&self, device: &str) -> Released {
        match self.st.held.state(device) {
            "later" => Released::Later,
            "kept" => Released::Kept,
            _ => Released::None,
        }
    }

    async fn release_drive(&self, device: &str, remount: bool) -> Result<(), String> {
        let (st, device) = (self.st.clone(), device.to_string());
        off(move || {
            let _busy = st.job.begin()?; // never mounted under the engine
            st.held.release(&device, remount).map(|_| ())
        })
        .await
    }

    async fn run_engine(
        &self,
        args: Vec<String>,
        device: &str,
        again: bool,
        on_event: &mut dyn FnMut(Value),
    ) -> Result<RunEnd, String> {
        let id = self.run.get() + !again as u64;
        self.run.set(id);
        let events = Arc::new(Mutex::new(vec![]));
        let (wake, woken) = async_channel::bounded::<()>(1);
        let (st, device, q) = (self.st.clone(), device.to_string(), events.clone());
        let (tx, end) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let each = |v| {
                // INFALLIBLE: nothing panics with the queue locked
                queue(&mut q.lock().unwrap(), v);
                let _ = wake.try_send(()); // full: it is already on its way
            };
            let end = engine::run(&st, id, args, Some(device), each);
            drop(wake);
            tx.send_blocking(end)
        });
        loop {
            let more = woken.recv().await.is_ok();
            // INFALLIBLE: as above
            let got = std::mem::take(&mut *events.lock().unwrap());
            got.into_iter().for_each(&mut *on_event);
            if !more {
                break;
            }
        }
        let end = end.recv().await.map_err(|e| e.to_string())??;
        Ok(RunEnd {
            exit: end.exit,
            log: end.log,
            done: end.done,
        })
    }

    fn stop_engine(&self) {
        self.st.job.stop(self.run.get());
    }

    fn stop_after_file(&self) {
        self.st.job.stop_after_file(self.run.get());
    }

    async fn file_size(&self, path: &str, device: Option<&str>) -> Result<u64, String> {
        let (path, device) = (path.to_string(), device.map(str::to_string));
        off(move || source_size(&path, device)).await
    }

    async fn is_device(&self, path: &str) -> bool {
        let path = path.to_string();
        off(move || Ok(drives::is_device(&path))).await == Ok(true)
    }

    async fn on_fat_volume(&self, path: &str) -> Result<bool, String> {
        let path = path.to_string();
        off(move || on_fat(&path)).await
    }

    async fn pick_files(&self, multiple: bool) -> Result<Vec<String>, String> {
        #[cfg(target_os = "linux")]
        off(|| file_dialog().then_some(()).ok_or("no_dialog".into())).await?;
        let mut dialog = rfd::AsyncFileDialog::new();
        if let Some(w) = self.window.upgrade() {
            dialog = dialog.set_parent(&w.window().window_handle());
        }
        let files = if multiple {
            dialog.pick_files().await
        } else {
            dialog.pick_file().await.map(|f| vec![f])
        };
        let path = |f: &rfd::FileHandle| f.path().to_string_lossy().into();
        Ok(files.iter().flatten().map(path).collect())
    }

    /// Not on the window's thread: mounting a drive can take a while, and the
    /// window would freeze.
    fn quit(&self) {
        self.st.quitting.store(true, Ordering::SeqCst);
        let st = self.st.clone();
        std::thread::spawn(move || {
            st.let_go();
            let _ = slint::quit_event_loop(); // an error: it has ended already
        });
    }
}

/// Which drive or image this is. Of the first sector only what a run, a mount
/// or fsck does not change: the serial number given when it was formatted, or
/// all of it if it is not FAT or exFAT.
fn identity(f: File) -> Identity {
    // raw devices on macOS read whole sectors, into an aligned buffer
    #[repr(C, align(4096))]
    struct Sector([u8; 4096]);
    let mut s = Sector([0; 4096]);
    let read = f.read_exact_at(&mut s.0, 0).is_ok();
    let volume = match &s.0 {
        _ if !read => &[][..],
        s if &s[3..11] == b"EXFAT   " => &s[100..104],
        s if &s[82..87] == b"FAT32" => &s[67..71],
        s if &s[54..57] == b"FAT" => &s[39..43],
        s => &s[..512],
    };
    let mut d = Disk::default();
    d.fd = Some(f);
    xfdefrag_engine::plat::plat_geometry(&mut d);
    Identity {
        bytes: d.size,
        volume: volume.into(),
    }
}

/// The program that keeps a drive from being unmounted, in what diskutil says:
/// "Volume X on disk2s1 failed to unmount: dissented by PID 257 (/…/mds_stores)"
/// (diskutil unmount) or "Unmount was dissented by PID 257 (/…/mds_stores)"
/// (unmountDisk). Its manual does not say so: these are the texts people report
/// (github.com/elfmz/far2l/issues/956, github.com/ITzTravelInTime/TINU/issues/22),
/// also without the name (github.com/hypriot/flash/issues/174). Some(""): in use,
/// by nobody knows what.
#[cfg(any(test, target_os = "macos"))]
fn dissenter(said: &str) -> Option<&str> {
    let (_, who) = said.split_once("dissented by PID ")?;
    let who = who.lines().next().unwrap_or("");
    let path = who.split_once('(').and_then(|(_, p)| p.rsplit_once(')'));
    Some(path.map_or("", |(p, _)| crate::flow::base(p)))
}

/// Unmounts with `unmount`, up to three times if the drive is in use, with
/// `wait` in between: what looks at a drive just plugged in (Spotlight) lets go
/// of it soon. Never by force: that could cut a write.
#[cfg(any(test, target_os = "macos"))]
pub fn unmount_patiently(
    mut unmount: impl FnMut() -> Result<(), String>,
    wait: Duration,
) -> Result<(), String> {
    let mut tries = 1;
    loop {
        let Err(said) = unmount() else { return Ok(()) };
        match dissenter(&said) {
            Some(_) if tries < 3 => std::thread::sleep(wait),
            None | Some("") => return Err(format!("unmount_failed: {said}")),
            Some(program) => return Err(format!("in_use: {program}: {said}")),
        }
        tries += 1;
    }
}

/// Size of a file the user picked to copy onto the drive. Opened (not
/// blocking on a FIFO), so a file that cannot be read is told apart now;
/// only a regular file, as rust/engine/src/copy.rs requires. With `device`, a file on
/// that volume, if it is still mounted somewhere, is refused now
/// ("source_on_dest"): an early hint only. The engine does the full check
/// (also a file on another partition of a whole disk). A path on the held,
/// unmounted drive is "no_such_file".
fn source_size(path: &str, device: Option<String>) -> Result<u64, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let m = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .and_then(|f| f.metadata())
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => "source_permission".to_string(),
            std::io::ErrorKind::NotFound => "no_such_file".to_string(),
            _ if e.raw_os_error() == Some(libc::ENOTDIR) => "no_such_file".to_string(),
            _ => format!("source_io: {e}"),
        })?;
    if !m.is_file() {
        return Err("no_such_file".into());
    }
    // A file on a mounted volume has the volume's device as its st_dev.
    let on_drive = device
        .and_then(|d| std::fs::metadata(d).ok())
        .is_some_and(|d| {
            (d.file_type().is_block_device() || d.file_type().is_char_device())
                && d.rdev() == m.dev()
        });
    if on_drive {
        return Err("source_on_dest".into());
    }
    Ok(m.len())
}

/// Whether `path` is a file on a mounted FAT or exFAT volume, which the
/// engine takes for that file on the drive, not for an image
/// (on_mounted_volume in rust/engine/src/args.rs): the engine's own
/// plat_volume_of decides it. A path that cannot be looked at is an error
/// ("no_such_file" if it is not there), so that the window shows it with a
/// Retry.
fn on_fat(path: &str) -> Result<bool, String> {
    std::fs::metadata(path).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => "no_such_file".to_string(),
        _ => e.to_string(),
    })?;
    Ok(xfdefrag_engine::plat::plat_volume_of(path).is_some())
}

/// Whether there is anything to show a file dialog with: the desktop's portal,
/// or else zenity. Without both rfd says the same as if the user closed it.
#[cfg(target_os = "linux")]
fn file_dialog() -> bool {
    let portal = async {
        let c = zbus::Connection::session().await?;
        let at = "/org/freedesktop/portal/desktop";
        let chooser = "org.freedesktop.portal.FileChooser";
        let p = zbus::Proxy::new(&c, PORTAL, at, chooser).await?;
        p.get_property::<u32>("version").await
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|d| d.join("zenity").is_file())
        || zbus::block_on(portal).is_ok()
}

/// Opens the project's page in the browser. The address is fixed here: the
/// window cannot ask for any other.
pub fn open_repo() {
    let with: &[&[&str]] = if cfg!(target_os = "macos") {
        &[&["/usr/bin/open"]]
    } else {
        &[&["xdg-open"], &["gio", "open"]]
    };
    std::thread::spawn(move || {
        // the next one only if this one is not installed
        with.iter().any(|open| {
            std::process::Command::new(open[0])
                .args(&open[1..])
                .arg("https://github.com/dsancalm/xfdefrag")
                .status()
                .is_ok()
        })
    });
}

/// Whether the system asks for less motion, each time that changes; the first
/// one at once.
#[cfg(target_os = "linux")]
pub fn watch_motion(tell: impl Fn(bool) + Send + 'static) {
    use futures_lite::StreamExt;
    use zbus::{connection::Builder, OwnedVariant, Proxy, Variant};
    /// What it is called for all desktops, and in GNOME, whose portal may be
    /// older than that; how each says less motion.
    const ALL: (&str, &str) = ("org.freedesktop.appearance", "reduced-motion");
    const GNOME: (&str, &str) = ("org.gnome.desktop.interface", "enable-animations");
    fn less(v: &Variant) -> Option<bool> {
        match v {
            Variant::Variant(v) => less(v), // Read wraps it twice
            Variant::U32(v) => Some(*v == 1),
            Variant::Bool(animations) => Some(!animations),
            _ => None,
        }
    }
    let watch = async move {
        // a portal that does not answer must not hold the window back
        let c = Builder::session()
            .method_timeout(Duration::from_secs(5))
            .build()
            .await?;
        let at = "/org/freedesktop/portal/desktop";
        let p = Proxy::new(&c, PORTAL, at, "org.freedesktop.portal.Settings").await?;
        let mut changes = p.receive_signal("SettingChanged").await?;
        let read = async |key: (&str, &str)| {
            // ReadOne came with version 2 of the portal
            let mut v = p.call::<_, _, OwnedVariant>("ReadOne", &key).await;
            if v.is_err() {
                v = p.call("Read", &key).await;
            }
            v.ok().and_then(|v| less(&v))
        };
        let (all, gnome) = (read(ALL).await, read(GNOME).await);
        let (mut a, mut b) = (all.unwrap_or(false), gnome.unwrap_or(false));
        tell(a || b);
        while let Some(m) = changes.next().await {
            let body = m.body();
            let Ok((space, key, v)) = body.deserialize::<(&str, &str, Variant)>() else {
                continue;
            };
            match (space, key) {
                ALL => a = less(&v).unwrap_or(a),
                GNOME => b = less(&v).unwrap_or(b),
                _ => continue,
            }
            tell(a || b);
        }
        zbus::Result::Ok(())
    };
    // without a portal there is nothing to follow
    std::thread::spawn(|| zbus::block_on(watch));
}

/// Whether the system asks for less motion.
#[cfg(target_os = "macos")]
pub fn less_motion() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn images_off_fat_pass_and_missing_ones_are_errors() {
        // A file on the build host's own disk is an image, not a file on a
        // FAT drive that the engine would take for the drive.
        let f = std::env::temp_dir().join(format!("xfdefrag-test-{}.img", std::process::id()));
        std::fs::write(&f, b"").unwrap();
        let image = on_fat(f.to_str().unwrap());
        std::fs::remove_file(&f).unwrap();
        assert_eq!(image, Ok(false));
        // An image that is gone (renamed, its drive unplugged) is not said
        // to be on a FAT drive: the window shows the usual error and Retry.
        assert_eq!(
            on_fat("/nonexistent/xfdefrag/x.img"),
            Err("no_such_file".to_string())
        );
    }

    // Another drive may come under the name of the one unplugged; the same one
    // comes back marked dirty, or with more in use.
    #[test]
    fn a_drive_is_the_same_one_whatever_was_done_to_it_and_another_is_not() {
        let path = std::env::temp_dir().join(format!("xfdefrag-id-{}.img", std::process::id()));
        let id = |tag: (usize, &[u8]), serial: (usize, u8), state: (usize, u8)| {
            let mut s = [0u8; 4096];
            s[tag.0..tag.0 + tag.1.len()].copy_from_slice(tag.1);
            (s[serial.0], s[state.0]) = (serial.1, state.1);
            std::fs::write(&path, s).unwrap();
            identity(File::open(&path).unwrap()).volume
        };
        let exfat = |serial, flags| id((3, b"EXFAT   "), (103, serial), (106, flags));
        assert_eq!(exfat(1, 0), exfat(1, 2));
        assert_ne!(exfat(1, 0), exfat(2, 0));
        let fat32 = |serial, dirty| id((82, b"FAT32   "), (67, serial), (65, dirty));
        assert_eq!(fat32(1, 0), fat32(1, 1));
        assert_ne!(fat32(1, 0), fat32(2, 0));
        std::fs::remove_file(&path).unwrap();
    }

    // Spotlight reads a drive just plugged in and lets go of it in seconds:
    // the user should not have to press Retry for that. If it goes on, they
    // need to know which program to close.
    #[test]
    fn a_drive_in_use_is_tried_again_and_then_the_program_is_named() {
        let mds = "Unmount of disk2 failed: at least one volume could not be unmounted\n\
            Unmount was dissented by PID 257 (/System/Library/Frameworks/CoreServices.framework/\
            Versions/A/Frameworks/Metadata.framework/Versions/A/Support/mds_stores)\n\
            Dissenter parent PPID 1 (/sbin/launchd)";
        let far = "Volume AM32G on disk2s1 failed to unmount: dissented by PID 50539 \
            (/Applications/far2l (old).app/Contents/MacOS/far2l)\n\
            Dissenter parent PPID 1 (/sbin/launchd)";
        let nameless = "Unmount was dissented by PID 24954";
        let gone = "Unable to find disk for /dev/disk9s1";
        let tries = |said: &str, busy: u32| {
            let mut n = 0;
            let end = unmount_patiently(
                || {
                    n += 1;
                    if n > busy {
                        return Ok(());
                    }
                    Err(said.to_string())
                },
                Duration::ZERO,
            );
            (n, end.map_err(|e| e.replace(said, "…")))
        };
        assert_eq!(tries(mds, 2), (3, Ok(())));
        assert_eq!(tries(mds, 9), (3, Err("in_use: mds_stores: …".into())));
        assert_eq!(tries(far, 9), (3, Err("in_use: far2l: …".into())));
        // nothing to name, or nothing to wait for
        assert_eq!(tries(nameless, 9), (3, Err("unmount_failed: …".into())));
        assert_eq!(tries(gone, 9), (1, Err("unmount_failed: …".into())));
    }

    // A window that is slow to paint (or hidden for hours) must not gather
    // maps in memory, nor lose anything the flow decides with.
    #[test]
    fn progress_does_not_pile_up_and_nothing_else_is_lost() {
        let mut q = vec![];
        let phase = |n: &str| json!({ "event": "phase", "name": n });
        let progress = |n: u64| json!({ "event": "progress", "bytes_copied": n });
        queue(&mut q, phase("copy"));
        for n in 0..1000 {
            queue(&mut q, progress(n));
        }
        queue(&mut q, phase("verify"));
        queue(&mut q, phase("verify"));
        queue(&mut q, progress(1000));
        let want = [
            phase("copy"),
            progress(999),
            phase("verify"),
            phase("verify"),
            progress(1000),
        ];
        assert_eq!(q, want);
    }

    fn block_on<T>(f: impl Future<Output = T>) -> T {
        struct Unpark(std::thread::Thread);
        impl std::task::Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Arc::new(Unpark(std::thread::current())).into();
        let mut cx = std::task::Context::from_waker(&waker);
        let mut f = std::pin::pin!(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(v) => return v,
                std::task::Poll::Pending => std::thread::park(),
            }
        }
    }

    // The flow reads the events as soon as the run returns: one that came
    // later would be missed.
    #[test]
    fn a_run_returns_when_all_its_events_are_delivered() {
        let sys = Desktop::new(Arc::default(), Weak::default());
        let mut got = vec![];
        let args = vec!["check".into(), "/nonexistent/x.img".into()];
        let end = block_on(sys.run_engine(args, "/nonexistent/x.img", false, &mut |v| got.push(v)));
        let end = end.unwrap();
        assert_eq!((end.exit, end.done), (2, true), "{got:?}");
        assert_eq!(got.last().unwrap()["event"], "done");
        assert!(got.iter().any(|e| e["event"] == "error"));
    }

    // Stop pressed in a run that has to be started again (the drive was opened
    // anew) stops it too; the next run is another one.
    #[test]
    fn a_stop_is_for_the_latest_run_also_when_it_starts_again() {
        let sys = Desktop::new(Arc::default(), Weak::default());
        let run = |again| {
            let args = vec!["check".into(), "/nonexistent/x.img".into()];
            let end = block_on(sys.run_engine(args, "/nonexistent/x.img", again, &mut |_| ()));
            end.unwrap().exit
        };
        assert_eq!(run(false), 2);
        sys.stop_engine();
        assert_eq!(run(true), 3, "stopped before it began");
        assert_eq!(run(false), 2);
    }

    // Closing: once the app lets go of the drives, nothing may open one again
    // or start work on it.
    #[test]
    fn nothing_starts_once_the_app_is_closing() {
        let sys = Desktop::new(Arc::default(), Weak::default());
        sys.st.let_go();
        let open = block_on(sys.open_drive("/dev/nonexistent", ""));
        assert_eq!(open, Err("closing".to_string()));
        let args = vec!["check".into()];
        let run = block_on(sys.run_engine(args, "x.img", false, &mut |_| ()));
        assert_eq!(run.unwrap_err(), "closing");
    }
}
