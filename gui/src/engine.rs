// SPDX-License-Identifier: MIT
//! Runs the engine (`xfdefrag_engine`, linked into the app) and passes its JSON
//! events to the window.

use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use xfdefrag_engine::RunOpts;

use crate::AppState;

#[derive(Clone, Debug)]
pub struct Drive {
    pub device: String,
    /// FAT12, FAT16, FAT32, FAT (exact type not known yet), exFAT or NTFS
    pub fs: String,
    pub label: String,
    pub mounted_at: String,
    pub size: u64,
    pub removable: bool,
    /// Whether the system reports removable media (a card, a USB stick). It is
    /// false for an external hard disk.
    pub media_removable: bool,
}

/// How a run ended, as the window and the app need it.
pub struct RunEnd {
    /// The engine's exit code (the one in its "done"); 1 if it crashed.
    pub exit: i32,
    /// The last LOG_TAIL lines of text for people (for "Details").
    pub log: String,
    /// It sent an event after which the app must not mount the volume.
    unsafe_to_mount: bool,
    /// It read the whole volume and sent its description ("info").
    read: bool,
    /// It sent "done" (always its last event): false if it crashed.
    pub done: bool,
}

/// The only engine run (or opening of a drive) that the window may have in
/// progress. `busy` is taken while the drive is opened (the system may be
/// asking for the password then), so closing the window always asks while a
/// drive is being opened or a run is starting or running. `flag` is the stop of
/// the run in progress, with the id of its run. Each run has an id from the
/// window, and `stop` holds the id of the run asked to stop. This way, a stop
/// requested before the run has started is kept, and a late one for a finished
/// run does not stop the next.
#[derive(Default)]
pub struct JobSlot {
    busy: AtomicBool,
    stop: AtomicU64,
    flag: Mutex<Option<(u64, Stops)>>,
}

/// The two ways to stop a run (RunOpts).
#[derive(Clone, Default)]
pub struct Stops {
    now: Arc<AtomicBool>,
    after_file: Arc<AtomicBool>,
}

impl JobSlot {
    /// Takes the slot until the guard is dropped; "busy_app" if taken.
    pub fn begin(&self) -> Result<Busy<'_>, String> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("busy_app".into());
        }
        Ok(Busy(self))
    }
    pub fn running(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }
    /// Used when quitting. It stops the run in progress, whichever it is, and
    /// waits for it to end.
    pub fn stop_and_wait(&self) {
        while self.running() {
            // checked each time, because a run may be just starting
            if let Some((_, stops)) = self.flag.lock().unwrap().as_ref() {
                stops.now.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
    pub fn stop(&self, id: u64) {
        self.stop.store(id, Ordering::SeqCst);
        if let Some((run, stops)) = self.flag.lock().unwrap().as_ref() {
            if *run == id {
                stops.now.store(true, Ordering::SeqCst);
            }
        }
    }
    /// Run `id` ends once the file it is moving is in its final place.
    pub fn stop_after_file(&self, id: u64) {
        if let Some((run, stops)) = self.flag.lock().unwrap().as_ref() {
            if *run == id {
                stops.after_file.store(true, Ordering::SeqCst);
            }
        }
    }
}

/// Frees the slot however the run (or the opening) ends.
pub struct Busy<'a>(&'a JobSlot);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.flag.lock().unwrap().take();
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

pub fn run(
    st: &AppState,
    id: u64,
    mut args: Vec<String>,
    device: Option<String>,
    on_event: impl Fn(Value),
) -> Result<RunEnd, String> {
    // Only one at a time.
    let _busy = st.job.begin()?;
    if st.quitting.load(Ordering::SeqCst) {
        return Err("closing".into()); // quit is releasing the drives
    }

    let held = match device.as_deref() {
        Some(dev) if crate::drives::is_device(dev) => Some(dev.to_string()),
        _ => None,
    };
    if let Some(dev) = held.as_deref() {
        // Opened by open_drive when the drive was chosen; the engine checks
        // that it is DEVICE and works on a copy of it.
        let fd = st.held.fd(dev)?;
        args.insert(1, "--fd".into());
        args.insert(2, fd.to_string());
    }

    let stops = Stops::default();
    *st.job.flag.lock().unwrap() = Some((id, stops.clone()));
    if st.job.stop.load(Ordering::SeqCst) == id {
        // Stopped before the engine was started, so nothing ran. "done" is sent
        // as the engine would send it, so the window does not have to wait.
        on_event(serde_json::json!({ "v": 1, "event": "done", "exit": 3 }));
        return Ok(RunEnd {
            exit: 3,
            log: String::new(),
            unsafe_to_mount: false,
            read: false,
            done: true,
        });
    }
    let awake = crate::awake::stay_awake();
    // The window is closed. The run goes on (closing asks to stop first).
    let end = run_engine(xfdefrag_engine::run, &args, stops, &mut |v| {
        on_event(v);
    });
    // The next file of a copy queue starts right after with its own inhibition.
    // Without this one there would be a gap in which a computer that has been
    // idle for long would go to sleep.
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(3));
        drop(awake);
    });
    // Before the slot is freed (closing the window then remounts what is
    // safe to mount).
    if let (Some(dev), Some(keep)) = (held.as_deref(), keep_of(&args, &end)) {
        st.held.keep_unmounted(dev, keep);
    }
    Ok(end)
}

/// `xfdefrag_engine::run`, or a fake one in the tests.
type Engine = fn(&[String], RunOpts, &mut dyn FnMut(Value)) -> i32;

/// Runs `engine` with `args` on this thread (the engine does the work on its
/// own thread) and passes each event to `send`. A panic in the engine is a run
/// without "done" and with exit code 1 (ADR-006 in rust/DECISIONS.md).
fn run_engine(
    engine: Engine,
    args: &[String],
    stops: Stops,
    send: &mut dyn FnMut(Value),
) -> RunEnd {
    let log = Rc::new(RefCell::new(String::new()));
    let l2 = Rc::clone(&log);
    let opts = RunOpts {
        stop: stops.now,
        stop_after_file: stops.after_file,
        stop_reading: true,
        log: Some(Box::new(move |t: &str| l2.borrow_mut().push_str(t))),
    };
    let mut unsafe_to_mount = false;
    let mut read = false;
    let mut done = false;
    let exit = engine(args, opts, &mut |v| {
        unsafe_to_mount |= unsafe_event(&v);
        read |= v["event"] == "info";
        done |= v["event"] == "done";
        send(v);
    });
    let log = tail(&log.borrow());
    RunEnd {
        exit,
        log,
        unsafe_to_mount,
        read,
        done,
    }
}

/// How many of the last lines of text for people are kept (for the log,
/// "Details").
const LOG_TAIL: usize = 40;

/// The last LOG_TAIL lines of `s`.
fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(LOG_TAIL)..].join("\n")
}

/// Warnings and errors after which the volume must not be mounted by the app.
const KEEP_UNMOUNTED: &[&str] = &[
    "interrupted_run",
    "interrupted_clean",
    "dirty",
    "inconsistent",
    "io",
    "journal",
];

/// An event after which the app must not mount the volume. When `recover`
/// leaves the volume dirty (no journal, or the volume was dirty before the run)
/// it exits 0 with no such code.
fn unsafe_event(v: &Value) -> bool {
    (matches!(v["event"].as_str(), Some("warning" | "error"))
        && v["code"]
            .as_str()
            .is_some_and(|c| KEEP_UNMOUNTED.contains(&c)))
        || (v["event"] == "recover" && v["dirty"] == true)
}

/// Whether the app must keep the volume unmounted after a run. `Some(true)` if
/// the run crashed (no "done", so it may have been interrupted halfway,
/// whatever its exit code), needs `recover` or found the volume dirty or
/// inconsistent, until a clean check or recover. `Some(false)` after a clean
/// run (0 or 3). `None` leaves it as it was (an error that found nothing
/// wrong).
fn keep_after(unsafe_to_mount: bool, saw_done: bool, exit: i32) -> Option<bool> {
    if unsafe_to_mount || exit == 4 || !saw_done {
        Some(true)
    } else if exit == 0 || exit == 3 {
        Some(false)
    } else {
        None
    }
}

/// keep_after for this run. A clean exit clears nothing if the run did not get
/// to read the volume, as in a format that wrote nothing or a stop that came
/// before the reading.
fn keep_of(args: &[String], end: &RunEnd) -> Option<bool> {
    let keep = keep_after(end.unsafe_to_mount, end.done, end.exit);
    let knew = !format_wrote_nothing(args, end.exit) && (end.exit != 3 || end.read);
    keep.filter(|keep| *keep || knew)
}

/// A `format` that wrote nothing (`-n`, or stopped before writing). It read
/// only the boot sector, so a clean exit says nothing about a volume kept
/// unmounted for repair. A finished `format -y` made a new, sound one. The
/// label after --label is the user's text, not an option.
fn format_wrote_nothing(args: &[String], exit: i32) -> bool {
    let has = |o: &str| args.windows(2).any(|w| w[1] == o && w[0] != "--label");
    args.first().is_some_and(|c| c == "format") && (exit != 0 || !has("-y") || has("-n"))
}

/// On macOS and Windows, the engine's `list` (it does not need root there).
/// Linux lists the drives with udisks2.
#[cfg(any(test, not(target_os = "linux")))]
pub fn list(all: bool) -> Result<Vec<Drive>, String> {
    let mut args = vec!["list".to_string()];
    if all {
        args.push("--all".into());
    }
    let mut events = Vec::new();
    let end = run_engine(xfdefrag_engine::run, &args, Stops::default(), &mut |v| {
        events.push(v)
    });
    drives_of(&end, &events)
}

/// The drives in the `volume` events of a `list` run, or an error if it failed
/// (a crash, or the code of its last "error"). A failure is not the same as "no
/// drives".
#[cfg(any(test, not(target_os = "linux")))]
fn drives_of(end: &RunEnd, events: &[Value]) -> Result<Vec<Drive>, String> {
    if end.exit != 0 || !end.done {
        let code = if !end.done {
            "crashed".to_string()
        } else {
            events
                .iter()
                .rev()
                .find(|v| v["event"] == "error")
                .and_then(|v| v["code"].as_str().map(str::to_string))
                .unwrap_or_else(|| "error".to_string())
        };
        let tail = if end.log.is_empty() {
            format!("exit {}", end.exit)
        } else {
            end.log.clone()
        };
        return Err(format!("{code}: {tail}"));
    }
    Ok(events
        .iter()
        .filter(|v| v["event"] == "volume")
        .map(|v| {
            let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
            Drive {
                device: s("device"),
                fs: s("fs"),
                label: s("label"),
                mounted_at: s("mounted_at"),
                size: v["size"].as_u64().unwrap_or(0),
                removable: v["removable"].as_bool().unwrap_or(false),
                media_removable: v["media_removable"].as_bool().unwrap_or(false),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    /// The real engine, its events collected.
    fn engine(args: &[&str]) -> (RunEnd, Vec<Value>) {
        let mut ev = Vec::new();
        let end = run_engine(
            xfdefrag_engine::run,
            &strings(args),
            Stops::default(),
            &mut |v| ev.push(v),
        );
        (end, ev)
    }

    #[test]
    fn keeps_unmounted_what_may_need_repair() {
        // Crashed (a panic: exit 1, no "done"), so it may have been interrupted
        // halfway.
        assert_eq!(keep_after(false, false, 1), Some(true));
        assert_eq!(keep_after(false, false, 0), Some(true));
        // A write failed half-way: needs `recover`.
        assert_eq!(keep_after(false, true, 4), Some(true));
        // Finished or stopped, but reported the volume dirty, inconsistent...
        assert_eq!(keep_after(true, true, 0), Some(true));
        assert_eq!(keep_after(true, true, 1), Some(true));
    }

    #[test]
    fn clean_runs_may_be_mounted_again() {
        assert_eq!(keep_after(false, true, 0), Some(false));
        assert_eq!(keep_after(false, true, 3), Some(false));
        // An ordinary error (a usage error, not enough space) adds nothing new.
        assert_eq!(keep_after(false, true, 1), None);
        assert_eq!(keep_after(false, true, 2), None);
    }

    #[test]
    fn only_a_finished_format_clears_the_repair_hold() {
        // `format -n` (the sizes the drive allows) after `check` found the
        // volume inconsistent. Going back must not mount it.
        assert!(format_wrote_nothing(
            &strings(&["format", "--fd", "3", "-n", "--json", "/dev/sdb1"]),
            0
        ));
        // a dry run, whatever other options it has
        assert!(format_wrote_nothing(
            &strings(&["format", "-y", "-n", "--type", "exfat", "/dev/sdb1"]),
            0
        ));
        // stopped before writing
        assert!(format_wrote_nothing(
            &strings(&["format", "-y", "--type", "exfat", "/dev/sdb1"]),
            3
        ));
        // a new file system: nothing left to repair
        assert!(!format_wrote_nothing(
            &strings(&["format", "-y", "--type", "exfat", "/dev/sdb1"]),
            0
        ));
        // the name typed for the drive is not an option
        assert!(!format_wrote_nothing(
            &strings(&[
                "format",
                "-y",
                "--type",
                "fat32",
                "--label",
                "-n",
                "/dev/sdb1"
            ]),
            0
        ));
        assert!(!format_wrote_nothing(
            &strings(&["check", "-n", "/dev/sdb1"]),
            0
        ));
    }

    /// Cancelled while the app reads again a drive it had found dirty. Going
    /// back to the list must not mount it. A drive whose run was stopped after
    /// reading it may be mounted, as always.
    #[test]
    fn a_reading_cut_short_does_not_clear_the_repair_hold() {
        fn cut(_: &[String], _: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
            sink(json!({ "v": 1, "event": "done", "exit": 3 }));
            3
        }
        fn stopped(args: &[String], opts: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
            sink(json!({ "v": 1, "event": "info" }));
            cut(args, opts, sink)
        }
        let args = strings(&["check", "/dev/sdb1"]);
        let keep = |e: Engine| keep_of(&args, &run_engine(e, &args, Stops::default(), &mut |_| {}));
        assert_eq!(keep(cut), None);
        assert_eq!(keep(stopped), Some(false));
    }

    #[test]
    fn events_that_forbid_mounting() {
        for code in KEEP_UNMOUNTED {
            assert!(unsafe_event(&json!({ "event": "error", "code": code })));
            assert!(unsafe_event(&json!({ "event": "warning", "code": code })));
        }
        assert!(unsafe_event(
            &json!({ "event": "recover", "found": false, "dirty": true })
        ));
        assert!(!unsafe_event(
            &json!({ "event": "recover", "found": true, "dirty": false })
        ));
        assert!(!unsafe_event(
            &json!({ "event": "warning", "code": "dirty_kept" })
        ));
        assert!(!unsafe_event(
            &json!({ "event": "error", "code": "no_space" })
        ));
        assert!(!unsafe_event(&json!({ "event": "done", "exit": 0 })));
    }

    /// A stop for another run (a late one for a finished run) must not reach
    /// the engine of this one. A stop for this run must.
    #[test]
    fn stop_reaches_only_its_run() {
        let slot = JobSlot::default();
        let stops = Stops::default();
        *slot.flag.lock().unwrap() = Some((2, stops.clone()));
        let asked = || {
            let is = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
            (is(&stops.after_file), is(&stops.now))
        };
        slot.stop_after_file(1);
        slot.stop(1);
        assert_eq!(asked(), (false, false));
        slot.stop_after_file(2);
        assert_eq!(asked(), (true, false));
        slot.stop(2);
        assert_eq!(asked(), (true, true));
        assert_eq!(slot.stop.load(Ordering::SeqCst), 2);
        // Once the run has ended, the slot no longer holds its stop.
        drop(slot.begin().unwrap());
        assert!(slot.flag.lock().unwrap().is_none());
    }

    /// The stop set by the window is the one the engine reads, and the run ends
    /// with whatever the engine answers then.
    #[test]
    fn the_stop_flag_reaches_the_engine() {
        fn fake(_: &[String], opts: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
            let is = |flag: &AtomicBool| flag.load(Ordering::SeqCst);
            let rc = match (is(&opts.stop), is(&opts.stop_after_file)) {
                (true, false) => 3,
                (false, true) => 33,
                _ => 0,
            };
            sink(json!({ "v": 1, "event": "done", "exit": rc }));
            rc
        }
        let after_file = Stops::default();
        after_file.after_file.store(true, Ordering::SeqCst);
        assert_eq!(run_engine(fake, &[], after_file, &mut |_| {}).exit, 33);
        let stops = Stops::default();
        stops.now.store(true, Ordering::SeqCst);
        let end = run_engine(fake, &[], stops, &mut |_| {});
        assert_eq!((end.exit, end.done), (3, true));
        assert_eq!(
            keep_after(end.unsafe_to_mount, end.done, end.exit),
            Some(false)
        );
    }

    /// Every event reaches the window as the engine sent it and in order. The
    /// app only looks at them to decide about mounting.
    #[test]
    fn events_pass_through_and_decide_mounting() {
        fn fake(_: &[String], opts: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
            let mut log = opts.log.unwrap();
            log("warning: the volume is dirty\n");
            sink(json!({ "v": 1, "event": "warning", "code": "dirty", "message": "dirty" }));
            sink(json!({ "v": 1, "event": "done", "exit": 0 }));
            0
        }
        let mut ev = Vec::new();
        let end = run_engine(fake, &[], Stops::default(), &mut |v| ev.push(v));
        assert_eq!(
            ev,
            vec![
                json!({ "v": 1, "event": "warning", "code": "dirty", "message": "dirty" }),
                json!({ "v": 1, "event": "done", "exit": 0 }),
            ]
        );
        assert_eq!(end.log, "warning: the volume is dirty");
        // A clean exit, but the volume needs repair, so it stays unmounted.
        assert_eq!(
            keep_after(end.unsafe_to_mount, end.done, end.exit),
            Some(true)
        );
    }

    /// A panic inside the engine ends the run with no "done" and exit code 1,
    /// and the drive is kept unmounted.
    #[test]
    fn a_crash_is_a_run_without_done() {
        fn fake(_: &[String], _: RunOpts, sink: &mut dyn FnMut(Value)) -> i32 {
            sink(json!({ "v": 1, "event": "phase", "name": "defrag" }));
            1 // what xfdefrag_engine::run returns after a panic
        }
        let end = run_engine(fake, &[], Stops::default(), &mut |_| {});
        assert!(!end.done);
        assert_eq!(
            keep_after(end.unsafe_to_mount, end.done, end.exit),
            Some(true)
        );
    }

    #[test]
    fn the_engine_runs_in_this_process() {
        let (end, ev) = engine(&["--version"]);
        assert_eq!((end.exit, end.done), (0, true));
        assert_eq!(ev[0]["event"], "version");
        assert_eq!(
            ev.last(),
            Some(&json!({ "v": 1, "event": "done", "exit": 0 }))
        );

        let (end, ev) = engine(&["--bogus", "check"]);
        assert_eq!((end.exit, end.done), (2, true));
        assert_eq!(ev[0]["code"], "usage");
        assert_eq!(end.log, "error: invalid option (try --help)");
        assert_eq!(keep_after(end.unsafe_to_mount, end.done, end.exit), None);
    }

    /// The descriptor the app holds (open_drive) reaches the engine by its
    /// number. The engine checks it in this same process, and the app's own
    /// stays open for the next run. On Windows only a real drive has one
    /// (windows.rs).
    #[cfg(unix)]
    #[test]
    fn the_engine_adopts_the_held_descriptor() {
        use std::os::fd::AsRawFd;
        let dir = std::env::temp_dir();
        let img = dir.join(format!("xfdefrag-fd-{}.img", std::process::id()));
        let other = dir.join(format!("xfdefrag-fd-other-{}.img", std::process::id()));
        // An empty partition table, so that the engine takes the file for an
        // image.
        let mut mbr = vec![0u8; 1 << 20];
        mbr[510..512].copy_from_slice(&[0x55, 0xAA]);
        std::fs::write(&img, mbr).unwrap();
        std::fs::write(&other, vec![0u8; 4096]).unwrap();
        let rw = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&img)
            .unwrap();
        let wrong = std::fs::File::open(&other).unwrap();
        let path = img.to_str().unwrap();

        let fd = wrong.as_raw_fd().to_string();
        let (end, ev) = engine(&["check", "--fd", &fd, path]);
        assert_eq!((end.exit, end.done), (1, true), "{ev:?}");
        assert_eq!(ev[0]["code"], "fd_mismatch");
        assert_eq!(ev[0]["message"], format!("--fd {fd} is not {path}"));

        // The right descriptor is accepted and read, and the engine finds no
        // volume on it.
        let fd = rw.as_raw_fd().to_string();
        let (end, ev) = engine(&["check", "--fd", &fd, path]);
        assert_eq!((end.exit, end.done), (1, true), "{ev:?}");
        assert_eq!(ev[0]["code"], "not_fat");
        // The app still owns it and can read from it.
        let mut b = [0u8; 16];
        assert_eq!(
            std::os::unix::fs::FileExt::read_at(&rw, &mut b, 0).unwrap(),
            16
        );

        std::fs::remove_file(&img).unwrap();
        std::fs::remove_file(&other).unwrap();
    }

    #[test]
    fn listed_volumes_become_drives() {
        let ok = RunEnd {
            exit: 0,
            log: String::new(),
            unsafe_to_mount: false,
            read: false,
            done: true,
        };
        let ev = [
            json!({ "v": 1, "event": "volume", "device": "/dev/disk4s1", "fs": "exFAT", "label": "USB",
                    "mounted_at": "/Volumes/USB", "size": 1024, "removable": true, "media_removable": true }),
            json!({ "v": 1, "event": "volume", "device": "/dev/disk5s1", "fs": "exFAT", "label": "HDD",
                    "mounted_at": "", "size": 2048, "removable": true, "media_removable": false }),
            json!({ "v": 1, "event": "done", "exit": 0 }),
        ];
        let d = drives_of(&ok, &ev).unwrap();
        assert_eq!(d.len(), 2);
        // an external disk is not a USB stick
        assert_eq!([d[0].media_removable, d[1].media_removable], [true, false]);
        assert_eq!(
            (
                d[0].device.as_str(),
                d[0].fs.as_str(),
                d[0].size,
                d[0].removable
            ),
            ("/dev/disk4s1", "exFAT", 1024, true)
        );

        // A failed list is an error, not "no drives".
        let failed = RunEnd {
            exit: 1,
            log: "error: no access".into(),
            unsafe_to_mount: false,
            read: false,
            done: true,
        };
        let ev =
            [json!({ "v": 1, "event": "error", "code": "permission", "message": "no access" })];
        assert_eq!(
            drives_of(&failed, &ev).unwrap_err(),
            "permission: error: no access"
        );
        let crashed = RunEnd {
            exit: 1,
            log: String::new(),
            unsafe_to_mount: false,
            read: false,
            done: false,
        };
        assert_eq!(drives_of(&crashed, &[]).unwrap_err(), "crashed: exit 1");
    }

    /// The engine's own list runs in the app (macOS uses it). It always ends
    /// with exit 0, also with no drives (a build host has none).
    #[test]
    fn the_engine_lists_in_this_process() {
        assert!(list(false).is_ok());
        assert!(list(true).is_ok());
    }
}
