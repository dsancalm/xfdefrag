// SPDX-License-Identifier: MIT
//! xfdefrag's graphical app. The window only shows things: all the work is
//! done by the engine (`xfdefrag_engine`, rust/engine), linked into the app
//! and run in this process with the arguments and JSON events the CLI had
//! with --json. When the user chooses a drive the app opens it once, asking
//! the system for permission (Linux: udisks2 and polkit; macOS:
//! Authorization Services and authopen), keeps it open until the user goes
//! back to the list, and hands it to the engine with --fd.

mod engine;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod udisks;
#[cfg(target_os = "macos")]
use macos as drives;
#[cfg(target_os = "linux")]
use udisks as drives;

use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::ipc::Channel;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

#[derive(Default)]
pub struct AppState {
    pub job: engine::JobSlot,
    pub held: drives::Held,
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

/// FAT and exFAT volumes. On Linux from udisks2 (the engine's `list` would
/// need root to read the devices); on macOS from the engine's `list`.
#[tauri::command]
async fn list_drives(all: bool) -> Result<Vec<engine::Drive>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        {
            udisks::list(all)
        }
        #[cfg(not(target_os = "linux"))]
        {
            engine::list(all)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the device `device` for the runs that follow, once: unmounts it
/// and asks the system for permission (the password window). Nothing to do
/// if it is open already. "permission" if the user said no; then nothing
/// was changed. Takes the job slot, so that closing the window asks first.
#[tauri::command]
async fn open_drive(app: tauri::AppHandle, device: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<AppState>();
        let _busy = st.job.begin()?;
        if st.quitting.load(Ordering::SeqCst) {
            return Err("closing".into()); // quit is letting the drives go
        }
        st.held.acquire(&device).map(|_| ())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// How going back to the list will leave the drive: "later" (mounted again
/// then), "kept" (left unmounted: it needs repair) or "none" (the app did
/// not unmount it).
#[tauri::command]
fn drive_state(state: tauri::State<AppState>, device: String) -> &'static str {
    state.held.state(&device)
}

/// Runs the engine with `args` and sends each JSON event to `on_event`;
/// returns when the run has ended. `device` is the DEVICE in `args`: a real device
/// is the one open_drive opened, passed with --fd ("not_open" if it is not
/// open, or no longer reads: then the window opens it again).
#[tauri::command]
async fn run_cli(
    app: tauri::AppHandle,
    id: u64,
    args: Vec<String>,
    device: Option<String>,
    on_event: Channel<serde_json::Value>,
) -> Result<engine::RunEnd, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let st = app.state::<AppState>();
        engine::run(&st, id, args, device, on_event)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Asks run `id` of the engine to stop (its `RunOpts::stop`): it abandons
/// the move in progress and ends with 3.
#[tauri::command]
fn stop_cli(state: tauri::State<AppState>, id: u64) {
    state.job.stop(id);
}

/// Lets go of a device opened for run_cli and, if `remount` and the app
/// unmounted it, mounts it again: "ok" (mounted again), "none" (the app did
/// not unmount it) or "kept" (left unmounted because the run found a
/// problem: keep policy).
#[tauri::command]
async fn release_drive(
    app: tauri::AppHandle,
    device: String,
    remount: bool,
) -> Result<&'static str, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<AppState>().held.release(&device, remount)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Size of a file the user picked to copy onto the drive. Opened (not
/// blocking on a FIFO), so a file that cannot be read is told apart now;
/// only a regular file, as src/copy.c requires. With `device`, a file on
/// that same volume is refused now ("source_on_dest"), while the drive is
/// still mounted: an early hint only. The engine does the full check (also a
/// file on another partition of a whole disk) and refuses with the same
/// code; on Linux, once run_cli has unmounted the drive, such a file may
/// also show as one that does not exist.
#[tauri::command]
async fn file_size(path: String, device: Option<String>) -> Result<u64, String> {
    tauri::async_runtime::spawn_blocking(move || source_size(&path, device))
        .await
        .map_err(|e| e.to_string())?
}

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
            _ => e.to_string(),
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

/// Whether the app treats `path` as a device, not an image file: on Linux a
/// block device, which open_drive opens through udisks2; on macOS a block or
/// character device, as disk.c decides it.
#[tauri::command]
async fn is_device(path: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || device_path(&path))
        .await
        .map_err(|e| e.to_string())
}

pub(crate) fn device_path(path: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        udisks::is_device(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::os::unix::fs::FileTypeExt;
        std::fs::metadata(path)
            .is_ok_and(|m| m.file_type().is_block_device() || m.file_type().is_char_device())
    }
}

/// Whether `path` is a file on a mounted FAT or exFAT volume, which the
/// engine takes for that file on the drive, not for an image (on_mounted_volume in
/// src/main.c): on Linux as plat_volume_of in src/platform_linux.c decides
/// it, on macOS as plat_volume_of in src/platform_macos.c does. A path that
/// statfs cannot look at is an error ("no_such_file" if it is not there), on
/// both, so that the window shows it with a Retry.
#[tauri::command]
async fn on_fat_volume(path: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || on_fat(&path))
        .await
        .map_err(|e| e.to_string())?
}

fn on_fat(path: &str) -> Result<bool, String> {
    use std::ffi::CString;
    let p = CString::new(path).map_err(|e| e.to_string())?;
    let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(p.as_ptr(), &mut sf) } != 0 {
        let e = std::io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTDIR) => "no_such_file".to_string(),
            _ => e.to_string(),
        });
    }
    #[cfg(target_os = "linux")]
    {
        udisks::on_fat_volume(path, &sf)
    }
    #[cfg(not(target_os = "linux"))]
    {
        use std::ffi::CStr;
        let ty = unsafe { CStr::from_ptr(sf.f_fstypename.as_ptr()) }.to_bytes();
        let from = unsafe { CStr::from_ptr(sf.f_mntfromname.as_ptr()) }.to_bytes();
        Ok(matches!(ty, b"msdos" | b"exfat") && from.starts_with(b"/dev/disk"))
    }
}

/// Opens the project's page in the browser.  The address is fixed here, so
/// the window gets no permission to open any other.
#[tauri::command]
fn open_repo(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url("https://github.com/dsancalm/xfdefrag", None::<&str>)
        .map_err(|e| e.to_string())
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

fn release_all(st: &AppState) {
    st.held.release_all();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            platform,
            list_drives,
            open_drive,
            drive_state,
            run_cli,
            stop_cli,
            release_drive,
            file_size,
            is_device,
            on_fat_volume,
            open_repo,
            quit
        ])
        .on_window_event(|win, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                let st = win.state::<AppState>();
                if st.quitting.load(Ordering::SeqCst) {
                    return;
                }
                if st.job.running() {
                    // The window asks first, then stops the run and waits.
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
