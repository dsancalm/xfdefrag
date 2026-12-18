// SPDX-License-Identifier: MIT
//! Running the bundled xfdefrag CLI and reading its JSON Lines.

use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::ipc::Channel;

use crate::AppState;

#[derive(Serialize, Clone, Debug)]
pub struct Drive {
    pub device: String,
    /// FAT12, FAT16, FAT32, FAT (exact type not known yet) or exFAT
    pub fs: String,
    pub label: String,
    pub mounted_at: String,
    pub size: u64,
    pub removable: bool,
}

#[derive(Serialize)]
pub struct RunEnd {
    /// The CLI's exit code; -1 if it was killed by a signal.
    pub exit: i32,
    /// The last lines it wrote to stderr (texts for people, for the log).
    pub stderr: String,
    /// It sent "done" (always its last line): false if it died.
    pub done: bool,
}

/// The one CLI run (or opening of a drive) the window may have going. `busy`
/// is taken while the drive is opened (the system may be asking for the
/// password then), so closing the window always asks while a drive is being
/// opened or a run is starting or running. `stdin` is
/// the CLI's, to send "stop", with the id of its run: the pipe stays open
/// while it runs (a closed stdin means stop). Each run has an id from the
/// window; `stop` holds the id of the run asked to stop, so a stop asked
/// before the CLI exists is kept, and a late one for a finished run does not
/// stop the next.
#[derive(Default)]
pub struct JobSlot {
    busy: AtomicBool,
    stop: AtomicU64,
    stdin: Mutex<Option<(u64, ChildStdin)>>,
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
    pub fn stop(&self, id: u64) {
        self.stop.store(id, Ordering::SeqCst);
        if let Some((run, stdin)) = self.stdin.lock().unwrap().as_mut() {
            if *run == id {
                let _ = stdin.write_all(b"stop\n");
                let _ = stdin.flush();
            }
        }
    }
}

/// Frees the slot however the run (or the opening) ends.
pub struct Busy<'a>(&'a JobSlot);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.stdin.lock().unwrap().take();
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

/// The CLI is bundled with `bundle.externalBin`: Tauri puts it next to the
/// app's own executable, named `xfdefrag`.
fn cli_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let p = exe.with_file_name("xfdefrag");
    if p.exists() {
        Ok(p)
    } else {
        Err("cli_missing".into())
    }
}

/// Variables an AppImage sets for its own libraries: the CLI does not use
/// them and the programs it may start (mount, udisksctl) must not see them.
const APPIMAGE_ENV: &[&str] = &[
    "APPDIR", "APPIMAGE", "ARGV0", "OWD", "LD_LIBRARY_PATH", "LD_PRELOAD",
    "GIO_MODULE_DIR", "GIO_EXTRA_MODULES", "GSETTINGS_SCHEMA_DIR", "GTK_PATH",
    "GTK_DATA_PREFIX", "GTK_EXE_PREFIX", "GTK_IM_MODULE_FILE", "GDK_PIXBUF_MODULE_FILE",
    "GDK_PIXBUF_MODULEDIR", "GST_PLUGIN_SYSTEM_PATH", "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GST_PLUGIN_SCANNER", "PYTHONHOME", "PYTHONPATH", "PERLLIB", "QT_PLUGIN_PATH",
];

fn command() -> Result<Command, String> {
    let mut cmd = Command::new(cli_path()?);
    if std::env::var_os("APPIMAGE").is_some() {
        for v in APPIMAGE_ENV {
            cmd.env_remove(v);
        }
    }
    Ok(cmd)
}

pub fn run(
    st: &AppState,
    id: u64,
    mut args: Vec<String>,
    device: Option<String>,
    on_event: Channel<serde_json::Value>,
) -> Result<RunEnd, String> {
    // Only one at a time.
    let _busy = st.job.begin()?;
    if st.quitting.load(Ordering::SeqCst) {
        return Err("closing".into()); // quit is letting the drives go
    }

    let mut cmd = command()?;
    let held = match device.as_deref() {
        Some(dev) if crate::device_path(dev) => Some(dev.to_string()),
        _ => None,
    };
    if let Some(dev) = held.as_deref() {
        // Opened by open_drive when the drive was chosen.
        let fd = st.held.fd(dev)?;
        // The child inherits the descriptor under the same number (--fd N).
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        args.insert(1, "--fd".into());
        args.insert(2, fd.to_string());
    }

    if st.job.stop.load(Ordering::SeqCst) == id {
        // Stopped before the CLI was started: nothing was started.
        // "done" as the CLI would send it, so the window need not wait for it.
        let _ = on_event.send(serde_json::json!({ "v": 1, "event": "done", "exit": 3 }));
        return Ok(RunEnd { exit: 3, stderr: String::new(), done: true });
    }
    let mut child = cmd
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cli_failed: {e}"))?;
    *st.job.stdin.lock().unwrap() = child.stdin.take().map(|s| (id, s));
    if st.job.stop.load(Ordering::SeqCst) == id {
        st.job.stop(id);
    }

    // stderr must be read all the time too, or the CLI blocks on a full pipe.
    let mut err = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err.read_to_end(&mut buf);
        tail(&String::from_utf8_lossy(&buf))
    });

    let out = BufReader::new(child.stdout.take().unwrap());
    let mut unsafe_to_mount = false;
    let mut saw_done = false;
    for line in out.lines() {
        let Ok(line) = line else { break };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            unsafe_to_mount |= unsafe_event(&v);
            saw_done |= v["event"] == "done";
            // A closed window: keep reading so the CLI never blocks.
            let _ = on_event.send(v);
        }
    }
    let exit = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    // Before the slot is freed (closing the window then remounts what is
    // safe to mount).
    let keep = keep_after(unsafe_to_mount, saw_done, exit);
    if let (Some(dev), Some(keep)) = (held.as_deref(), keep) {
        st.held.keep_unmounted(dev, keep);
    }
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RunEnd { exit, stderr, done: saw_done })
}

/// How many of the CLI's last stderr lines are kept (for the log, "Details").
const STDERR_TAIL: usize = 40;

/// The last STDERR_TAIL lines of `s`.
fn tail(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    lines[lines.len().saturating_sub(STDERR_TAIL)..].join("\n")
}

/// Warnings and errors after which the volume must not be mounted by the app.
const KEEP_UNMOUNTED: &[&str] =
    &["interrupted_run", "interrupted_clean", "dirty", "inconsistent", "io", "journal", "left_unmounted"];

/// An event after which the volume must not be mounted by the app. `recover`
/// that leaves the volume dirty (no journal, or the volume was dirty before
/// the run) exits 0 with no such code.
fn unsafe_event(v: &serde_json::Value) -> bool {
    (matches!(v["event"].as_str(), Some("warning" | "error"))
        && v["code"].as_str().is_some_and(|c| KEEP_UNMOUNTED.contains(&c)))
        || (v["event"] == "recover" && v["dirty"] == true)
}

/// Whether the app must keep the volume unmounted after a run: `Some(true)`
/// if the run died (no "done": it may have been cut off mid-run, whatever its
/// exit code), needs `recover` or found the volume dirty or inconsistent,
/// until a clean check or recover; `Some(false)` after a clean run (0 or 3);
/// `None` leaves it as it was (an error that found nothing wrong).
fn keep_after(unsafe_to_mount: bool, saw_done: bool, exit: i32) -> Option<bool> {
    if unsafe_to_mount || exit == 4 || exit < 0 || !saw_done {
        Some(true)
    } else if exit == 0 || exit == 3 {
        Some(false)
    } else {
        None
    }
}

/// macOS: `xfdefrag list --json` (no root needed there).
#[cfg(not(target_os = "linux"))]
pub fn list(all: bool) -> Result<Vec<Drive>, String> {
    let mut cmd = command()?;
    cmd.args(["list", "--json"]);
    if all {
        cmd.arg("--all");
    }
    let out = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cli_failed: {e}"))?;
    if !out.status.success() {
        // A broken or mismatched CLI, or one that crashed: not "no drives".
        let tail = tail(&String::from_utf8_lossy(&out.stderr));
        let tail = if tail.is_empty() { out.status.to_string() } else { tail };
        // It started: killed by a signal, or the code of its last "error".
        let code = if out.status.code().is_none() {
            "crashed".to_string()
        } else {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .rev()
                .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
                .find(|v| v["event"] == "error")
                .and_then(|v| v["code"].as_str().map(str::to_string))
                .unwrap_or_else(|| "error".to_string())
        };
        return Err(format!("{code}: {tail}"));
    }
    let mut drives = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if v["event"] != "volume" {
            continue;
        }
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        drives.push(Drive {
            device: s("device"),
            fs: s("fs"),
            label: s("label"),
            mounted_at: s("mounted_at"),
            size: v["size"].as_u64().unwrap_or(0),
            removable: v["removable"].as_bool().unwrap_or(false),
        });
    }
    Ok(drives)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_unmounted_what_may_need_repair() {
        // Died with no "done" (out of memory exits 1): may be cut off mid-run.
        assert_eq!(keep_after(false, false, 1), Some(true));
        assert_eq!(keep_after(false, false, 0), Some(true));
        // Killed by a signal.
        assert_eq!(keep_after(false, true, -1), Some(true));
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
        // An ordinary error (a usage error, no room) says nothing new.
        assert_eq!(keep_after(false, true, 1), None);
        assert_eq!(keep_after(false, true, 2), None);
    }

    #[test]
    fn events_that_forbid_mounting() {
        for code in KEEP_UNMOUNTED {
            assert!(unsafe_event(&json!({ "event": "error", "code": code })));
            assert!(unsafe_event(&json!({ "event": "warning", "code": code })));
        }
        assert!(unsafe_event(&json!({ "event": "recover", "found": false, "dirty": true })));
        assert!(!unsafe_event(&json!({ "event": "recover", "found": true, "dirty": false })));
        assert!(!unsafe_event(&json!({ "event": "warning", "code": "dirty_kept" })));
        assert!(!unsafe_event(&json!({ "event": "error", "code": "no_space" })));
        assert!(!unsafe_event(&json!({ "event": "done", "exit": 0 })));
    }

    /// A stop for another run (a late one for a finished run) must not reach
    /// the CLI of this one; one for this run does.
    #[test]
    fn stop_reaches_only_its_run() {
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let slot = JobSlot::default();
        *slot.stdin.lock().unwrap() = child.stdin.take().map(|s| (2, s));
        slot.stop(1);
        slot.stop(2);
        assert_eq!(slot.stop.load(Ordering::SeqCst), 2);
        slot.stdin.lock().unwrap().take(); // closes cat's stdin
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        child.wait().unwrap();
        assert_eq!(out, "stop\n");
    }
}
