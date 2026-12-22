// SPDX-License-Identifier: MIT
//! xfdefrag's graphical app. The window only shows things: all the work is
//! done by the engine (`xfdefrag_engine`, rust/engine), linked into the app
//! and run in this process with the arguments and JSON events the CLI had
//! with --json. When the user chooses a drive the app opens it once, asking
//! the system for permission (Linux: udisks2 and polkit; macOS:
//! Authorization Services and authopen), keeps it open until the user goes
//! back to the list, and hands it to the engine with --fd.

mod awake;
mod engine;
#[cfg(target_os = "macos")]
mod macos;
mod notices;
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
    version: &'static str,
}

/// Whether the system language is any Spanish (Spain or Latin America).
/// Read here, not with navigator.language: the webview does not always
/// follow the system.
fn spanish() -> bool {
    sys_locale::get_locale()
        .unwrap_or_default()
        .to_lowercase()
        .starts_with("es")
}

#[tauri::command]
fn platform() -> Platform {
    Platform {
        lang: if spanish() { "es" } else { "en" },
        version: env!("CARGO_PKG_VERSION"),
    }
}

/// The licences of the libraries inside the AppImage; none elsewhere.
#[tauri::command]
async fn system_notices() -> Result<Vec<notices::Group>, String> {
    tauri::async_runtime::spawn_blocking(notices::system)
        .await
        .map_err(|e| e.to_string())
}

/// FAT and exFAT volumes. On Linux from udisks2 (the engine's `list` would
/// need root to read the devices); on macOS from the engine's `list`.
#[tauri::command]
async fn list_drives(all: bool) -> Result<Vec<engine::Drive>, String> {
    tauri::async_runtime::spawn_blocking(move || drives::list(all))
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
async fn run_engine(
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
fn stop_engine(state: tauri::State<AppState>, id: u64) {
    state.job.stop(id);
}

/// Lets go of a device opened for run_engine and, if `remount` and the app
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
        let st = app.state::<AppState>();
        let _busy = st.job.begin()?; // never mounted under the engine
        st.held.release(&device, remount)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Size of a file the user picked to copy onto the drive. Opened (not
/// blocking on a FIFO), so a file that cannot be read is told apart now;
/// only a regular file, as rust/engine/src/copy.rs requires. With `device`, a file on
/// that volume, if it is still mounted somewhere, is refused now
/// ("source_on_dest"): an early hint only. The engine does the full check
/// (also a file on another partition of a whole disk). A path on the held,
/// unmounted drive is "no_such_file".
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

/// Whether the app treats `path` as a device that open_drive opens, not an
/// image file.
#[tauri::command]
async fn is_device(path: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || drives::is_device(&path))
        .await
        .map_err(|e| e.to_string())
}

/// Whether `path` is a file on a mounted FAT or exFAT volume, which the
/// engine takes for that file on the drive, not for an image
/// (on_mounted_volume in rust/engine/src/args.rs): the engine's own
/// plat_volume_of decides it. A path that cannot be looked at is an error
/// ("no_such_file" if it is not there), so that the window shows it with a
/// Retry.
#[tauri::command]
async fn on_fat_volume(path: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || on_fat(&path))
        .await
        .map_err(|e| e.to_string())?
}

fn on_fat(path: &str) -> Result<bool, String> {
    std::fs::metadata(path).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR) => "no_such_file".to_string(),
        _ => e.to_string(),
    })?;
    Ok(xfdefrag_engine::plat::plat_volume_of(path).is_some())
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

/// Closes the app, not on the main thread: mounting a drive can take a
/// while, and the window would freeze.
#[tauri::command]
async fn quit(app: tauri::AppHandle) {
    app.state::<AppState>()
        .quitting
        .store(true, Ordering::SeqCst);
    tauri::async_runtime::spawn_blocking(move || {
        let_go(&app);
        app.exit(0);
    });
}

/// Lets go of the drives, which mounts them again; what a run left needing
/// repair stays unmounted (keep policy). The window has stopped the work by
/// now; if it could not (it was loaded again and lost the run, or the system
/// ends the app without asking), this does, and waits for it.
fn let_go(app: &tauri::AppHandle) {
    let st = app.state::<AppState>();
    st.quitting.store(true, Ordering::SeqCst);
    st.job.stop_and_wait();
    st.held.release_all();
}

/// Tauri's menu with a Quit of ours: the one of the system ends the app
/// without asking the window (NSApplication terminate:).
#[cfg(target_os = "macos")]
fn menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{Menu, MenuItem};
    let menu = Menu::default(app)?;
    if let Some(first) = menu.items()?.first().and_then(|m| m.as_submenu().cloned()) {
        let items = first.items()?;
        if let Some(quit) = items.last().and_then(|i| i.as_predefined_menuitem()) {
            let text = quit.text()?;
            first.remove(quit)?;
            first.append(&MenuItem::with_id(app, "quit", text, true, Some("Cmd+Q"))?)?;
        }
    }
    Ok(menu)
}

pub fn run() {
    let app = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let app = app.menu(menu).on_menu_event(|app, ev| {
        if ev.id() == "quit" && may_close(app) {
            app.exit(0);
        }
    });
    app.plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            platform,
            list_drives,
            open_drive,
            drive_state,
            run_engine,
            stop_engine,
            release_drive,
            file_size,
            is_device,
            on_fat_volume,
            open_repo,
            system_notices,
            quit
        ])
        .on_window_event(|win, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                if !may_close(win.app_handle()) {
                    api.prevent_close();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building the app")
        .run(|app, ev| match ev {
            RunEvent::ExitRequested { api, .. } if !may_close(app) => api.prevent_exit(),
            // The Dock's Quit and logging out on macOS come only here, and can
            // no longer be refused.
            RunEvent::Exit => let_go(app),
            _ => {}
        });
}

/// Closing the window or the app. With work going the window asks first,
/// then stops the run, waits and calls quit. Otherwise the window goes away at
/// once and quit lets the drives go. False until that has been asked for.
fn may_close(app: &tauri::AppHandle) -> bool {
    let st = app.state::<AppState>();
    if st.quitting.load(Ordering::SeqCst) {
        return true;
    }
    if st.job.running() {
        let _ = app.emit("close-requested", ());
        return false;
    }
    for w in app.webview_windows().values() {
        let _ = w.hide();
    }
    tauri::async_runtime::spawn(quit(app.clone()));
    false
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
