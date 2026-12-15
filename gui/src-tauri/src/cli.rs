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
}

/// The one CLI run the window may have going. `busy` is taken before the
/// drive is opened (polkit may be asking for the password then), so closing
/// the window always asks while a run is starting or running. `stdin` is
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

/// Frees the slot however `run` ends.
struct Busy<'a>(&'a JobSlot);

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
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))] mut args: Vec<String>,
    device: Option<String>,
    on_event: Channel<serde_json::Value>,
) -> Result<RunEnd, String> {
    // Only one at a time: the slot is taken before the drive is opened.
    if st.job.busy.swap(true, Ordering::SeqCst) {
        return Err("busy_app".into());
    }
    let _busy = Busy(&st.job);

    let mut cmd = command()?;
    #[cfg(target_os = "linux")]
    let held = match device.as_deref() {
        Some(dev) if crate::udisks::is_device(dev) => Some(dev.to_string()),
        _ => None,
    };
    #[cfg(target_os = "linux")]
    if let Some(dev) = held.as_deref() {
        let fd = st.held.acquire(dev)?;
        // The descriptor becomes fd 3 in the child (--fd 3).
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(fd, 3) < 0 || libc::fcntl(3, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        args.insert(1, "--fd".into());
        args.insert(2, "3".into());
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &device;

    if st.job.stop.load(Ordering::SeqCst) == id {
        // Stopped while the password was being asked: nothing was started.
        // "done" as the CLI would send it, so the window need not wait for it.
        let _ = on_event.send(serde_json::json!({ "v": 1, "event": "done", "exit": 3 }));
        return Ok(RunEnd { exit: 3, stderr: String::new() });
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
        let s = String::from_utf8_lossy(&buf).into_owned();
        let lines: Vec<&str> = s.lines().collect();
        lines[lines.len().saturating_sub(40)..].join("\n")
    });

    let out = BufReader::new(child.stdout.take().unwrap());
    let mut unsafe_to_mount = false;
    let mut saw_done = false;
    for line in out.lines() {
        let Ok(line) = line else { break };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            // `recover` that leaves the volume dirty (no journal, or the
            // volume was dirty before the run) exits 0 with no such code.
            if (matches!(v["event"].as_str(), Some("warning" | "error"))
                && v["code"].as_str().is_some_and(|c| KEEP_UNMOUNTED.contains(&c)))
                || (v["event"] == "recover" && v["dirty"] == true)
            {
                unsafe_to_mount = true;
            }
            saw_done |= v["event"] == "done";
            // A closed window: keep reading so the CLI never blocks.
            let _ = on_event.send(v);
        }
    }
    let exit = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    // Before the slot is freed (closing the window then remounts what is
    // safe to mount): a run that died (no "done": it may have been cut off
    // mid-run, whatever its exit code), needs `recover` or found the volume
    // dirty or inconsistent keeps it unmounted until a clean check or
    // recover.
    #[cfg(target_os = "linux")]
    if let Some(dev) = held.as_deref() {
        if unsafe_to_mount || exit == 4 || exit < 0 || !saw_done {
            st.held.keep_unmounted(dev, true);
        } else if exit == 0 || exit == 3 {
            st.held.keep_unmounted(dev, false);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (unsafe_to_mount, saw_done);
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RunEnd { exit, stderr })
}

/// Warnings and errors after which the volume must not be mounted by the app.
const KEEP_UNMOUNTED: &[&str] = &["interrupted_run", "dirty", "inconsistent", "io", "journal"];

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
        .stderr(Stdio::null())
        .output()
        .map_err(|e| format!("cli_failed: {e}"))?;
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
