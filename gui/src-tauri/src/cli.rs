// SPDX-License-Identifier: MIT
//! Running the bundled xfdefrag CLI and reading its JSON Lines.

use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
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

/// The one CLI process the window may have running: its stdin, to send
/// "stop". The pipe stays open while it runs (a closed stdin means stop).
#[derive(Default)]
pub struct JobSlot(Mutex<Option<ChildStdin>>);

impl JobSlot {
    pub fn running(&self) -> bool {
        self.0.lock().unwrap().is_some()
    }
    pub fn stop(&self) {
        if let Some(stdin) = self.0.lock().unwrap().as_mut() {
            let _ = stdin.write_all(b"stop\n");
            let _ = stdin.flush();
        }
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

/// Variables an AppImage sets for its own libraries; the CLI is a static
/// program and the programs it may start (mount, udisksctl) must not see them.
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
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))] mut args: Vec<String>,
    device: Option<String>,
    on_event: Channel<serde_json::Value>,
) -> Result<RunEnd, String> {
    let mut cmd = command()?;
    #[cfg(target_os = "linux")]
    if let Some(dev) = device.as_deref() {
        if crate::udisks::is_device(dev) {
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
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &device;

    // Only one at a time: the slot is taken before spawning.
    let mut slot = st.job.0.lock().unwrap();
    if slot.is_some() {
        return Err("busy_app".into());
    }
    let mut child = cmd
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cli_failed: {e}"))?;
    *slot = child.stdin.take();
    drop(slot);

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
    for line in out.lines() {
        let Ok(line) = line else { break };
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            // A closed window: keep reading so the CLI never blocks.
            let _ = on_event.send(v);
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    // Drop stdin only now: closing it earlier would mean "stop".
    st.job.0.lock().unwrap().take();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(RunEnd { exit: status.code().unwrap_or(-1), stderr })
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
