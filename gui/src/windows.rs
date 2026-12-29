// SPDX-License-Identifier: MIT
//! On Windows the app opens the drive itself, once, as on the other systems.
//! Only an administrator can open a volume, and the app is not run as one: it
//! starts itself again with the right to do it, which is when Windows asks the
//! user, and that other process opens the volume, hands over the handle and
//! ends (ADR-034). The handle goes to the engine with --fd. While it is open
//! nobody else can use the drive, and Windows mounts it again by itself when it
//! closes. The interface is the same as in udisks::Held.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, Result as Io};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::winit::window::Window;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_CANCELLED,
    ERROR_FILE_ENCRYPTED, ERROR_GEN_FAILURE, ERROR_INVALID_PARAMETER, HWND, LPARAM, LRESULT,
    WPARAM,
};
use windows_sys::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, SE_DEBUG_NAME, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES,
};
use windows_sys::Win32::System::Com::{
    CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken, TerminateProcess,
    WaitForSingleObject, INFINITE, PROCESS_DUP_HANDLE,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId, MessageBoxW,
    SetWindowLongPtrW, SystemParametersInfoW, GWLP_WNDPROC, MB_ICONERROR,
    SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL, WM_ENDSESSION, WNDPROC,
};
use xfdefrag_engine::plat::{
    plat_dev_path, plat_device_of, plat_dismount, plat_errno, plat_is_raw, plat_open_volume,
    plat_read_at,
};

use crate::system::AppState;

/// Windows takes the libraries of the program only from System32, never from the
/// folder it is in. It runs from Downloads, and a copy of it is started as an
/// administrator. The linker of MinGW looks for this name since binutils 2.45, and
/// build.rs asks Microsoft's for the same.
#[cfg(target_env = "gnu")]
mod load_config {
    use windows_sys::Win32::System::Diagnostics::Debug::IMAGE_LOAD_CONFIG_DIRECTORY64 as Config;
    use windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32;

    #[repr(align(8))]
    #[allow(dead_code)] // Windows reads it
    pub struct Aligned(Config);

    #[used]
    #[no_mangle]
    pub static _load_config_used: Aligned = Aligned(Config {
        Size: size_of::<Config>() as u32,
        DependentLoadFlags: LOAD_LIBRARY_SEARCH_SYSTEM32 as u16,
        // SAFETY: every field is a number, and 0 is "not used".
        ..unsafe { std::mem::zeroed() }
    });
}

/// The engine's list, with "E:" instead of "E:\".
pub fn list(all: bool) -> Result<Vec<crate::engine::Drive>, String> {
    let mut drives = crate::engine::list(all)?;
    for d in &mut drives {
        d.mounted_at = d.mounted_at.trim_end_matches('\\').into();
    }
    Ok(drives)
}

/// Whether `path` is a drive ("E:"). Anything else is an image file.
pub fn is_device(path: &str) -> bool {
    plat_dev_path(path)
}

/// The first argument of the process that opens a drive for the app. The device
/// and the app's process follow.
const OPEN_VOLUME: &str = "--open-volume";

/// The work of that process, if this is it: how it has to end. The answer is
/// the handle, which is a multiple of 4, or an odd number with the error.
pub fn opener() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().collect();
    let [_, what, dev, app] = &args[..] else {
        return None;
    };
    (what == OPEN_VOLUME).then(|| {
        give(&dev.to_string_lossy(), &app.to_string_lossy()).unwrap_or_else(|e| {
            let code = e.raw_os_error().unwrap_or(ERROR_GEN_FAILURE as i32);
            code << 2 | 1
        })
    })
}

/// Opens `dev` and gives the handle to the process `app`: its number there.
fn give(dev: &str, app: &str) -> Io<i32> {
    let bad = || Error::from_raw_os_error(ERROR_INVALID_PARAMETER as i32);
    // only the names that the app uses, never a whole disk
    let volume = is_device(dev) && !dev.starts_with(r"\\.\");
    let app = app.parse().ok().filter(|_| volume);
    let app = app.ok_or_else(bad)?;
    // to an administrator, Windows only denies a drive that another program has
    // locked, such as chkdsk
    let denied = |e: &Error| e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
    let mut tries = 10;
    let volume = loop {
        match plat_open_volume(dev) {
            Err(e) if denied(&e) && tries > 0 => tries -= 1,
            Err(e) if denied(&e) => return Err(Error::from_raw_os_error(ERROR_BUSY as i32)),
            r => break r?,
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    reach_other_users();
    let mut theirs: RawHandle = std::ptr::null_mut();
    // SAFETY: OpenProcess gives a new handle or null, which is checked; the
    // rest are live handles and a live local.
    unsafe {
        let app = OpenProcess(PROCESS_DUP_HANDLE, 0, app);
        if app.is_null() {
            return Err(Error::last_os_error());
        }
        let app = OwnedHandle::from_raw_handle(app);
        let (me, from) = (GetCurrentProcess(), volume.as_raw_handle());
        let to = app.as_raw_handle();
        if DuplicateHandle(me, from, to, &mut theirs, 0, 0, DUPLICATE_SAME_ACCESS) == 0 {
            return Err(Error::last_os_error());
        }
    }
    Ok(number(theirs))
}

/// Without this, an administrator cannot reach the app of a user who is not
/// one and typed the administrator's password.
fn reach_other_users() {
    let mut token: RawHandle = std::ptr::null_mut();
    let mut p = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        ..Default::default()
    };
    p.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
    // SAFETY: live locals, a constant name, and a token that is ours once it is
    // opened. If any of it fails, OpenProcess is the one to say so.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES, &mut token) == 0 {
            return;
        }
        let _token = OwnedHandle::from_raw_handle(token);
        LookupPrivilegeValueW(std::ptr::null(), SE_DEBUG_NAME, &mut p.Privileges[0].Luid);
        AdjustTokenPrivileges(token, 0, &p, 0, std::ptr::null_mut(), std::ptr::null_mut());
    }
}

/// The number of a handle for --fd. Handles fit in 32 bits, also in a 64-bit
/// program.
fn number(h: RawHandle) -> i32 {
    h as isize as i32
}

/// The path of the program for the administrator, who does not have the letters
/// the user gave to folders of the network or of a disk (subst). `real` is `exe`
/// without them, as `canonicalize` gives it.
fn for_the_administrator(exe: &str, real: &str) -> String {
    match real.strip_prefix(r"\\?\") {
        Some(r) if r.get(1..3) == Some(r":\") => r.into(),
        Some(r) => r
            .strip_prefix(r"UNC\")
            .map_or_else(|| exe.into(), |r| format!(r"\\{r}")),
        None => exe.into(),
    }
}

/// Starts `program` (this one) as an administrator, which Windows asks the user
/// about, to open `dev`.
fn open_as_admin(program: &str, dev: &str) -> Io<File> {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (exe, args) = (
        wide(program),
        wide(&format!("{OPEN_VOLUME} \"{dev}\" {}", std::process::id())),
    );
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: our_window(),
        lpVerb: w!("runas"),
        lpFile: exe.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    let mut code = 0;
    // SAFETY: the strings outlive the calls, and the process handle is ours
    // once the call succeeds. This thread is only for this.
    unsafe {
        let how = COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE;
        CoInitializeEx(std::ptr::null(), how as u32);
        if ShellExecuteExW(&mut i) == 0 {
            let e = Error::last_os_error();
            // what is missing is the program, not the drive
            return Err(match plat_errno(&e) {
                Some(libc::ENOENT) => Error::other(format!("{program}: {e}")),
                _ => e,
            });
        }
        let _process = OwnedHandle::from_raw_handle(i.hProcess);
        WaitForSingleObject(i.hProcess, INFINITE);
        GetExitCodeProcess(i.hProcess, &mut code);
    }
    // see `opener`; a negative code is Windows' own, of a program that crashed
    match code as i32 {
        h if h > 0 && h % 4 == 0 => {
            // SAFETY: the other process has just created it for this one.
            Ok(unsafe { File::from_raw_handle(h as isize as RawHandle) })
        }
        e if e > 1 && e % 4 == 1 => Err(Error::from_raw_os_error(e >> 2)),
        _ => Err(Error::from_raw_os_error(ERROR_GEN_FAILURE as i32)),
    }
}

/// The app's window if it is in front. Without one, Windows leaves its question
/// blinking in the taskbar.
fn our_window() -> RawHandle {
    let mut owner = 0;
    // SAFETY: a window that no longer exists has no owner, which is checked.
    unsafe {
        let w = GetForegroundWindow();
        GetWindowThreadProcessId(w, &mut owner);
        if owner == std::process::id() {
            w
        } else {
            std::ptr::null_mut()
        }
    }
}

/// The code of the text the window shows.
fn said(e: &Error) -> String {
    match e.raw_os_error().unwrap_or(0) as u32 {
        ERROR_CANCELLED => return "cancelled".into(),
        ERROR_FILE_ENCRYPTED => return "encrypted".into(),
        _ => {}
    }
    match plat_errno(e) {
        Some(libc::ENOENT) => "not_found".into(),
        Some(libc::EACCES) => "permission".into(),
        Some(libc::EROFS) => "read_only".into(),
        Some(libc::EBUSY) => format!("busy: {e}"),
        _ => format!("open_failed: {e}"),
    }
}

/// Whether the handle still reads. A drive that is unplugged and plugged in
/// again keeps its letter, but the old handle fails every read.
fn reads(f: &File) -> bool {
    plat_read_at(f, &mut [0; 4096], 0).is_ok()
}

/// Volumes the app holds open (and locked) from choosing the drive until going
/// back to the list, so that Windows asks once.
#[derive(Default)]
pub struct Held(Mutex<HashMap<String, File>>);

impl Held {
    /// Opens `dev` read-write and returns the number of its handle (kept open
    /// here). It does nothing if the drive is already open and still reads.
    pub fn acquire(&self, dev: &str, _name: &str) -> Result<i32, String> {
        let mut held = self.0.lock().unwrap();
        if let Some(f) = held.get(dev) {
            if reads(f) {
                return Ok(number(f.as_raw_handle()));
            }
            held.remove(dev);
        }
        let exe = std::env::current_exe().map_err(|e| said(&e))?;
        let real = std::fs::canonicalize(&exe).unwrap_or_default();
        let exe = for_the_administrator(&exe.to_string_lossy(), &real.to_string_lossy());
        // Windows does not lock a drive with a program running from it
        if plat_device_of(&exe).is_some_and(|d| d.eq_ignore_ascii_case(dev)) {
            return Err("app_on_drive".into());
        }
        // The window of Windows to choose a file leaves the app in the folder of
        // that file, and Windows does not lock a drive with a program there
        if let Some(windows) = std::env::var_os("SystemRoot") {
            let _ = std::env::set_current_dir(windows);
        }
        let f = match plat_open_volume(dev) {
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                open_as_admin(&exe, dev)
            }
            r => r,
        };
        let f = f.map_err(|e| said(&e))?;
        let n = number(f.as_raw_handle());
        held.insert(dev.into(), f);
        Ok(n)
    }

    /// The handle of `dev` for a run of the engine, or "not_open" if the app
    /// does not hold it or it no longer reads (the window opens it again).
    pub fn fd(&self, dev: &str) -> Result<i32, String> {
        let mut held = self.0.lock().unwrap();
        match held.get(dev) {
            Some(f) if reads(f) => Ok(number(f.as_raw_handle())),
            _ => {
                held.remove(dev);
                Err("not_open".into())
            }
        }
    }

    /// Windows mounts every drive that is plugged in and nobody has open, so a
    /// drive with something to repair cannot stay unmounted.
    pub fn keep_unmounted(&self, _dev: &str, _keep: bool) {}

    /// How releasing `dev` would leave it: "later" (others can use it again) or
    /// "none".
    pub fn state(&self, dev: &str) -> &'static str {
        match self.0.lock().unwrap().contains_key(dev) {
            true => "later",
            false => "none",
        }
    }

    /// Closes the drive and, with `mount_it`, checks that Windows can use it
    /// again.
    pub fn release(&self, dev: &str, mount_it: bool) -> Result<&'static str, String> {
        let Some(f) = self.0.lock().unwrap().remove(dev) else {
            return Ok("none");
        };
        plat_dismount(&f);
        drop(f);
        let mut tries = 10;
        while mount_it && !back(dev) {
            tries -= 1;
            if tries == 0 {
                return Err("remount_failed".into());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        Ok("ok")
    }

    /// Used when closing the app.
    pub fn release_all(&self) {
        for (_, f) in self.0.lock().unwrap().drain() {
            plat_dismount(&f);
        }
    }
}

/// Whether Windows has the drive again. One without a file system that it knows
/// (a format that was cut) is there too.
fn back(dev: &str) -> bool {
    let found = std::fs::metadata(format!(r"{dev}\"));
    found.map_or_else(|e| plat_is_raw(&e), |_| true)
}

/// Asking for a drive that has been taken out gives an error, instead of a
/// window of Windows that asks for the disk.
pub fn no_disk_is_an_error() {
    // SAFETY: it only changes how the errors of this process are shown.
    unsafe { SetErrorMode(SEM_FAILCRITICALERRORS) };
}

/// Ends the process at once. `_exit` does not do that on Windows: it destroys
/// first what this thread holds (see the end of main).
pub fn end(code: i32) -> ! {
    // SAFETY: it ends this process; nothing runs after it.
    unsafe { TerminateProcess(GetCurrentProcess(), code as u32) };
    std::process::abort()
}

static SESSION: OnceLock<(WNDPROC, Arc<AppState>)> = OnceLock::new();

/// Signing out and shutting down end the app, and winit does not say so: the
/// work is stopped and the drives are released first, as on macOS.
pub fn let_go_at_session_end(window: &Window, st: Arc<AppState>) {
    let Ok(RawWindowHandle::Win32(h)) = window.window_handle().map(|h| h.as_raw()) else {
        return;
    };
    let hwnd = h.hwnd.get() as HWND;
    // SAFETY: a live window of this thread. What it had is a window procedure,
    // which is what the type says, and it is kept before any message arrives,
    // because this thread is the one that receives them.
    unsafe {
        let before = std::mem::transmute::<isize, WNDPROC>(GetWindowLongPtrW(hwnd, GWLP_WNDPROC));
        if SESSION.set((before, st)).is_ok() {
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, on_message as *const () as isize);
        }
    }
}

unsafe extern "system" fn on_message(hwnd: HWND, what: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // INFALLIBLE: it is set before this function is given to Windows
    let (before, st) = SESSION.get().unwrap();
    if what == WM_ENDSESSION && w != 0 {
        st.let_go();
        end(0);
    }
    // SAFETY: the message as it came, to the procedure that would have had it.
    unsafe { CallWindowProcW(*before, hwnd, what, w, l) }
}

/// Whether the system asks for less motion.
pub fn less_motion() -> bool {
    let mut animations = 1i32;
    let to = std::ptr::from_mut(&mut animations).cast();
    // SAFETY: this one writes a BOOL, and `animations` is a live one.
    unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, to, 0) };
    animations == 0
}

/// Shows an error when there is no window to show it in.
pub fn tell(text: &str) {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    // SAFETY: two strings that end in NUL and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            w!("XFDefrag"),
            MB_ICONERROR,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An old linker leaves `load_config` out without a word, and then a library
    /// that somebody left in Downloads would run as an administrator.
    #[test]
    fn windows_does_not_take_libraries_from_the_folder_of_the_program() {
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
        // SAFETY: Windows has loaded these headers of the running program, and
        // this is where the PE format puts them.
        unsafe {
            let program = GetModuleHandleW(std::ptr::null()).cast::<u8>().cast_const();
            let at = |i: u32| program.add(i as usize).cast::<u32>().read_unaligned();
            let config = at(at(0x3c) + 24 + 112 + 10 * 8);
            assert_ne!(config, 0, "the linker is older than binutils 2.45");
            assert_eq!(at(config + 76) >> 16, 0x800); // DependentLoadFlags
        }
    }

    #[test]
    fn a_drive_not_held_is_not_open() {
        let h = Held::default();
        assert_eq!(h.fd("Q:"), Err("not_open".to_string()));
        assert_eq!(h.state("Q:"), "none");
        assert_eq!(h.release("Q:", true), Ok("none"));
    }

    /// An administrator would not find the program at a letter that only the
    /// user has.
    #[test]
    fn the_administrator_gets_a_path_of_the_program_without_the_letters_of_the_user() {
        let path = for_the_administrator;
        let (z, c) = (r"Z:\Tools\xfdefrag.exe", r"C:\Tools\xfdefrag.exe");
        assert_eq!(
            path(z, r"\\?\UNC\nas\t\xfdefrag.exe"),
            r"\\nas\t\xfdefrag.exe"
        );
        assert_eq!(path(r"X:\xfdefrag.exe", r"\\?\C:\Tools\xfdefrag.exe"), c);
        // a disk without a letter, in a folder
        assert_eq!(path(c, r"\\?\Volume{0}\xfdefrag.exe"), c);
        assert_eq!(path(c, ""), c);
    }

    /// The program missing must not be told as the drive missing.
    #[test]
    fn a_program_that_does_not_start_is_not_a_drive_that_is_missing() {
        let e = open_as_admin(r"C:\none\xfdefrag.exe", "Q:").unwrap_err();
        assert!(said(&e).starts_with(r"open_failed: C:\none\"), "{e}");
    }

    /// What the user has to do is different for each of these.
    #[test]
    fn the_reason_a_drive_does_not_open_reaches_the_window() {
        let why = |code| said(&Error::from_raw_os_error(code));
        assert_eq!(why(1223), "cancelled");
        assert_eq!(why(6002), "encrypted");
        assert_eq!(why(5), "permission");
        assert_eq!(why(19), "read_only");
        assert_eq!(why(2), "not_found");
        assert!(why(170).starts_with("busy: "));
        assert!(why(1117).starts_with("open_failed: "));
    }

    /// The drive of XFDEFRAG_TEST_DEVICE, opened by the app of XFDEFRAG_TEST_APP
    /// for this process (gui.yml). While it is held it can be written on and
    /// nobody else can open it, and afterwards everybody can.
    #[test]
    #[ignore]
    fn the_app_opens_a_drive_for_another_process() {
        let var = |v: &str| std::env::var(v).expect(v);
        let (dev, app) = (var("XFDEFRAG_TEST_DEVICE"), var("XFDEFRAG_TEST_APP"));
        let root = format!(r"{dev}\");
        let f = open_as_admin(&app, &dev).unwrap();
        assert!(reads(&f));
        assert!(f.sync_all().is_ok());
        assert!(std::fs::read_dir(&root).is_err());
        let h = Held::default();
        h.0.lock().unwrap().insert(dev.clone(), f);
        assert_eq!(h.state(&dev), "later");
        assert_eq!(h.release(&dev, true), Ok("ok"));
        assert!(std::fs::read_dir(&root).is_ok());

        // somebody is using it, and the error comes back from the other process
        let busy = File::create(format!("{root}open.txt")).unwrap();
        let e = open_as_admin(&app, &dev).unwrap_err();
        assert!(said(&e).starts_with("busy: "), "{e}");
        drop(busy);

        // as the window does it
        let n = h.acquire(&dev, "").unwrap();
        assert_eq!(h.acquire(&dev, ""), Ok(n)); // held, so nothing is asked again
        assert_eq!(h.fd(&dev), Ok(n));
        h.release_all();
        assert_eq!(h.fd(&dev), Err("not_open".to_string()));
        assert!(std::fs::read_dir(&root).is_ok());
    }
}
