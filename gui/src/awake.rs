// SPDX-License-Identifier: MIT
//! Keeps the computer from sleeping due to inactivity while the engine works.
//! The screen may still turn off (Xfce keeps it on too) and closing the lid
//! still suspends the computer. Some Linux desktops also delay the Suspend
//! button or ask for confirmation. This is best effort. If it fails, the run
//! goes on all the same.

/// Held during a run. The system may sleep again once it is dropped or the app
/// dies, however it dies. This process takes it directly instead of using
/// caffeinate because App Nap does not affect an app with an assertion of its
/// own, and App Nap would slow the engine down while the window is hidden.
#[cfg(target_os = "macos")]
pub struct Awake(u32);

#[cfg(target_os = "macos")]
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOPMAssertionCreateWithName(
        kind: core_foundation_sys::string::CFStringRef,
        level: u32,
        name: core_foundation_sys::string::CFStringRef,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

#[cfg(target_os = "macos")]
pub fn stay_awake() -> Option<Awake> {
    use core_foundation_sys::{base::*, string::*};
    let cf = |s: &std::ffi::CStr| {
        // SAFETY: `s` is a C string; the result is released below.
        unsafe { CFStringCreateWithCString(kCFAllocatorDefault, s.as_ptr(), kCFStringEncodingUTF8) }
    };
    let (kind, name) = (cf(c"PreventUserIdleSystemSleep"), cf(c"XFDefrag"));
    let mut id = 0;
    // SAFETY: two live CFStrings and room for the id; 255 is kIOPMAssertionLevelOn.
    let r = unsafe { IOPMAssertionCreateWithName(kind, 255, name, &mut id) };
    // SAFETY: both were created above and are ours.
    unsafe {
        CFRelease(kind.cast());
        CFRelease(name.cast());
    }
    (r == 0).then_some(Awake(id))
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the id came from IOPMAssertionCreateWithName.
        unsafe { IOPMAssertionRelease(self.0) };
    }
}

/// The request ends when the handle closes.
#[cfg(windows)]
pub type Awake = std::os::windows::io::OwnedHandle;

#[cfg(windows)]
pub fn stay_awake() -> Option<Awake> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Power::*;
    use windows_sys::Win32::System::SystemServices::POWER_REQUEST_CONTEXT_VERSION;
    use windows_sys::Win32::System::Threading::*;
    let why = REASON_CONTEXT {
        Version: POWER_REQUEST_CONTEXT_VERSION,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 {
            SimpleReasonString: windows_sys::core::w!("XFDefrag").cast_mut(),
        },
    };
    // SAFETY: a live local with a constant text, and a new handle that is ours.
    unsafe {
        let h = PowerCreateRequest(&why);
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return None;
        }
        let h = Awake::from_raw_handle(h);
        (PowerSetRequest(h.as_raw_handle(), PowerRequestSystemRequired) != 0).then_some(h)
    }
}

#[cfg(target_os = "linux")]
use zbus::{block_on, connection::Builder, Connection};

/// What keeps the inhibition active: either the connection used to ask for it
/// (the desktop removes it when the connection closes) or logind's descriptor.
#[cfg(target_os = "linux")]
pub type Awake = Box<dyn Send>;

#[cfg(target_os = "linux")]
pub fn stay_awake() -> Option<Awake> {
    // a service that does not answer must not delay the run
    let connect = |b: Builder<'static>| {
        block_on(b.method_timeout(std::time::Duration::from_secs(5)).build()).ok()
    };
    connect(Builder::session())
        .and_then(ask_desktop)
        .or_else(|| connect(Builder::system()).and_then(ask_logind))
}

#[cfg(target_os = "linux")]
fn why() -> &'static str {
    if crate::spanish() {
        "Trabajando en una unidad"
    } else {
        "Working on a drive"
    }
}

/// Desktops suspend on their own when idle and not all of them check logind's
/// idle locks, so they are asked first. GNOME, Cinnamon and MATE use the first
/// name, and KDE and Xfce the second.
#[cfg(target_os = "linux")]
fn ask_desktop(c: Connection) -> Option<Awake> {
    const SUSPEND: u32 = 4; // not 8 (idle), which keeps the screen on too
    let gnome = "org.gnome.SessionManager";
    let fdo = "org.freedesktop.PowerManagement";
    block_on(c.call_method(
        Some(gnome),
        "/org/gnome/SessionManager",
        Some(gnome),
        "Inhibit",
        &("XFDefrag", 0u32, why(), SUSPEND),
    ))
    .or_else(|_| {
        block_on(c.call_method(
            Some(fdo),
            "/org/freedesktop/PowerManagement/Inhibit",
            Some("org.freedesktop.PowerManagement.Inhibit"),
            "Inhibit",
            &("XFDefrag", why()),
        ))
    })
    .ok()?;
    Some(Box::new(c))
}

/// Without such a desktop, only logind (IdleAction) or a program that respects
/// its locks can suspend an idle computer.
#[cfg(target_os = "linux")]
fn ask_logind(c: Connection) -> Option<Awake> {
    let reply = block_on(c.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &("idle", "XFDefrag", why(), "block"),
    ))
    .ok()?;
    let fd: zbus::OwnedFd = reply.body().deserialize().ok()?;
    Some(Box::new(fd))
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The system itself lists the assertion while it is held, and removes it
    /// once the run is over.
    #[test]
    fn the_mac_does_not_idle_sleep_while_held() {
        let listed = |pid: u32| {
            let out = std::process::Command::new("/usr/bin/pmset")
                .args(["-g", "assertions"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).lines().any(|l| {
                l.contains(&format!("pid {pid}(")) && l.contains("PreventUserIdleSystemSleep")
            })
        };
        let awake = stay_awake().unwrap();
        let pid = std::process::id();
        let held = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            listed(pid)
        });
        assert!(held, "no assertion");
        drop(awake);
        assert!(!listed(pid), "still held after the run");
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Windows itself lists the request while it is held. Only an administrator
    /// can see the list, as in the CI.
    #[test]
    #[ignore]
    fn windows_does_not_idle_sleep_while_held() {
        let listed = || {
            let out = std::process::Command::new("powercfg")
                .arg("/requests")
                .output()
                .unwrap();
            let me = std::env::current_exe().unwrap();
            let me = me.file_name().unwrap().to_string_lossy().into_owned();
            String::from_utf8_lossy(&out.stdout).contains(&me)
        };
        let awake = stay_awake().unwrap();
        assert!(listed(), "no request");
        drop(awake);
        assert!(!listed(), "still held after the run");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{channel, Sender};

    /// A private bus that stands in for the desktop's or the system's.
    struct Bus(Child, String);

    impl Bus {
        fn start() -> Bus {
            let mut p = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address"])
                .stdout(Stdio::piped())
                .spawn()
                .expect("dbus-daemon");
            let mut addr = String::new();
            BufReader::new(p.stdout.take().unwrap())
                .read_line(&mut addr)
                .unwrap();
            Bus(p, addr.trim().to_string())
        }
        fn builder(&self) -> Builder<'static> {
            Builder::address(self.1.as_str()).method_timeout(std::time::Duration::from_secs(5))
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Gnome(Sender<u32>);
    #[zbus::interface(name = "org.gnome.SessionManager")]
    impl Gnome {
        fn inhibit(&self, _app: &str, _window: u32, why: &str, flags: u32) -> u32 {
            assert!(!why.is_empty()); // GNOME refuses an empty reason
            self.0.send(flags).unwrap();
            1
        }
    }

    struct Fdo(Sender<u32>);
    #[zbus::interface(name = "org.freedesktop.PowerManagement.Inhibit")]
    impl Fdo {
        fn inhibit(&self, _app: &str, _why: &str) -> u32 {
            self.0.send(0).unwrap();
            1
        }
    }

    struct Logind(Sender<std::os::unix::net::UnixStream>);
    #[zbus::interface(name = "org.freedesktop.login1.Manager")]
    impl Logind {
        fn inhibit(&self, what: &str, _who: &str, _why: &str, mode: &str) -> zbus::OwnedFd {
            assert_eq!((what, mode), ("idle", "block"));
            let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
            self.0.send(ours).unwrap();
            std::os::fd::OwnedFd::from(theirs).into()
        }
    }

    /// Whether the connection that asked closes, which makes the desktop remove
    /// the inhibition.
    fn gone(bus: &Bus, name: &str) -> bool {
        let c = block_on(bus.builder().build()).unwrap();
        let there = || {
            let r = block_on(c.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "NameHasOwner",
                &(name,),
            ));
            r.unwrap().body().deserialize::<bool>().unwrap()
        };
        (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            !there()
        })
    }

    #[test]
    fn gnome_is_asked_not_to_suspend_until_the_run_ends() {
        let bus = Bus::start();
        let (tx, rx) = channel();
        let _gnome = block_on(
            bus.builder()
                .name("org.gnome.SessionManager")
                .serve_at("/org/gnome/SessionManager", Gnome(tx))
                .build(),
        )
        .unwrap();
        let c = block_on(bus.builder().build()).unwrap();
        let me = c.unique_name().unwrap().to_string();
        let awake = ask_desktop(c).expect("GNOME was not asked");
        assert_eq!(rx.try_recv(), Ok(4)); // suspend; the screen may turn off
        assert!(!gone(&bus, &me), "let go during the run");
        drop(awake);
        assert!(gone(&bus, &me), "still held after the run");
    }

    #[test]
    fn kde_and_xfce_are_asked_when_there_is_no_gnome() {
        let bus = Bus::start();
        let (tx, rx) = channel();
        let _kde = block_on(
            bus.builder()
                .name("org.freedesktop.PowerManagement")
                .serve_at("/org/freedesktop/PowerManagement/Inhibit", Fdo(tx))
                .build(),
        )
        .unwrap();
        assert!(ask_desktop(block_on(bus.builder().build()).unwrap()).is_some());
        assert!(rx.try_recv().is_ok());
    }

    /// With no desktop to ask, the lock is logind's, and it is held while its
    /// descriptor is open.
    #[test]
    fn logind_holds_the_lock_when_no_desktop_answers() {
        use std::io::Read;
        let bus = Bus::start();
        let (tx, rx) = channel();
        let _logind = block_on(
            bus.builder()
                .name("org.freedesktop.login1")
                .serve_at("/org/freedesktop/login1", Logind(tx))
                .build(),
        )
        .unwrap();
        assert!(ask_desktop(block_on(bus.builder().build()).unwrap()).is_none());
        let awake =
            ask_logind(block_on(bus.builder().build()).unwrap()).expect("logind was not asked");
        let mut lock = rx.try_recv().unwrap();
        lock.set_read_timeout(Some(std::time::Duration::from_millis(300)))
            .unwrap();
        assert!(lock.read(&mut [0]).is_err(), "let go during the run");
        drop(awake);
        assert_eq!(lock.read(&mut [0]).unwrap(), 0, "still held after the run");
    }
}
