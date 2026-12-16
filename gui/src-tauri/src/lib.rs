// SPDX-License-Identifier: MIT
//! xfdefrag's graphical app. The window only shows things: all the work is
//! done by the xfdefrag command-line program, bundled next to this binary and
//! run with --json (docs/json.md). On Linux the app gets the device from
//! udisks2 (the user's password goes through polkit) and hands it to the CLI
//! with --fd; on macOS the CLI asks for the password itself (authopen).

mod cli;
#[cfg(target_os = "linux")]
mod udisks;

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::ipc::Channel;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

#[derive(Default)]
pub struct AppState {
    pub job: cli::JobSlot,
    #[cfg(target_os = "linux")]
    pub held: udisks::Held,
    quitting: AtomicBool,
}

#[derive(Serialize)]
struct Platform {
    lang: &'static str,
    os: &'static str,
    version: &'static str,
}

/// Spanish if the system language is any Spanish (Spain or Latin America),
/// English otherwise. Read here, not with navigator.language: the webview
/// does not always follow the system.
#[tauri::command]
fn platform() -> Platform {
    let loc = sys_locale::get_locale().unwrap_or_default().to_lowercase();
    Platform {
        lang: if loc.starts_with("es") { "es" } else { "en" },
        os: std::env::consts::OS,
        version: env!("CARGO_PKG_VERSION"),
    }
}

/// FAT and exFAT volumes. On Linux from udisks2 (the CLI's `list` would need
/// root to read the devices); on macOS from `xfdefrag list --json`.
#[tauri::command]
async fn list_drives(all: bool) -> Result<Vec<cli::Drive>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            udisks::list(all)
        }
        #[cfg(not(target_os = "linux"))]
        {
            cli::list(all)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Runs the CLI with `args` and sends each JSON event to `on_event`; returns
/// when the CLI has exited. `device` is the DEVICE in `args`: on Linux a real
/// device is unmounted and opened through udisks2 (once, then kept open
/// until release_drive) and passed with --fd.
#[tauri::command]
async fn run_cli(
    app: tauri::AppHandle,
    id: u64,
    args: Vec<String>,
    device: Option<String>,
    on_event: Channel<serde_json::Value>,
) -> Result<cli::RunEnd, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<AppState>();
        cli::run(&st, id, args, device, on_event)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Asks run `id` of the CLI to stop (the line "stop" on its stdin): it
/// abandons the move in progress and exits with 3.
#[tauri::command]
fn stop_cli(state: tauri::State<AppState>, id: u64) {
    state.job.stop(id);
}

/// Lets go of a device opened for run_cli and, if `remount` and the app
/// unmounted it, mounts it again: "ok" (mounted again), "none" (the app did
/// not unmount it) or "kept" (left unmounted because the run found a
/// problem: keep policy).
#[tauri::command]
async fn release_drive(app: tauri::AppHandle, device: String, remount: bool) -> Result<&'static str, String> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            app.state::<AppState>().held.release(&device, remount)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (app, device, remount);
            Ok("none")
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Size of a file the user picked to copy onto the drive. Opened (not
/// blocking on a FIFO), so a file that cannot be read is told apart now;
/// only a regular file, as src/copy.c requires.
#[tauri::command]
fn file_size(path: String) -> Result<u64, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let m = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .and_then(|f| f.metadata())
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::PermissionDenied => "source_permission".to_string(),
            std::io::ErrorKind::NotFound => "no_such_file".to_string(),
            _ if e.raw_os_error() == Some(libc::ENOTDIR) => "no_such_file".to_string(),
            _ => e.to_string(),
        })?;
    if !m.is_file() {
        return Err("no_such_file".into());
    }
    Ok(m.len())
}

/// Whether the app treats `path` as a device, not an image file: on Linux a
/// block device, which run_cli opens through udisks2; on macOS a block or
/// character device, as disk.c decides it.
#[tauri::command]
fn is_device(path: String) -> bool {
    #[cfg(target_os = "linux")]
    {
        udisks::is_device(&path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path)
            .is_ok_and(|m| m.file_type().is_block_device() || m.file_type().is_char_device())
    }
}

/// Whether `path` is a file on a mounted FAT or exFAT volume, which the CLI
/// takes for that file on the drive, not for an image (on_mounted_volume in
/// src/main.c): on Linux from statfs (udisks2 for a FUSE mount), on macOS as
/// plat_volume_of in src/platform_macos.c decides it.
#[tauri::command]
async fn on_fat_volume(path: String) -> bool {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            udisks::on_fat_volume(&path)
        }
        #[cfg(not(target_os = "linux"))]
        {
            use std::ffi::{CStr, CString};
            let Ok(p) = CString::new(path) else { return false };
            let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statfs(p.as_ptr(), &mut sf) } != 0 {
                return false;
            }
            let ty = unsafe { CStr::from_ptr(sf.f_fstypename.as_ptr()) }.to_bytes();
            let from = unsafe { CStr::from_ptr(sf.f_mntfromname.as_ptr()) }.to_bytes();
            matches!(ty, b"msdos" | b"exfat") && from.starts_with(b"/dev/disk")
        }
    })
    .await
    .unwrap_or(false)
}

/// Closes the app once the window has stopped the work (or there was none).
/// What a run left needing repair stays unmounted (keep policy).
#[tauri::command]
fn quit(app: tauri::AppHandle) {
    let st = app.state::<AppState>();
    st.quitting.store(true, Ordering::SeqCst);
    release_all(&st);
    app.exit(0);
}

fn release_all(_st: &AppState) {
    #[cfg(target_os = "linux")]
    _st.held.release_all();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            platform,
            list_drives,
            run_cli,
            stop_cli,
            release_drive,
            file_size,
            is_device,
            on_fat_volume,
            quit
        ])
        .on_window_event(|win, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                let st = win.state::<AppState>();
                if st.quitting.load(Ordering::SeqCst) {
                    return;
                }
                if st.job.running() {
                    // The window asks first, then stops the CLI and waits.
                    api.prevent_close();
                    let _ = win.emit("close-requested", ());
                } else {
                    // ExitRequested follows: do not release everything twice.
                    st.quitting.store(true, Ordering::SeqCst);
                    release_all(&st);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the app")
        .run(|app, ev| {
            // Cmd-Q on macOS, or the last window going away.
            if let RunEvent::ExitRequested { api, .. } = ev {
                let st = app.state::<AppState>();
                if st.quitting.load(Ordering::SeqCst) {
                    return;
                }
                if st.job.running() {
                    api.prevent_exit();
                    let _ = app.emit("close-requested", ());
                } else {
                    release_all(&st);
                }
            }
        });
}
