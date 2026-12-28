// SPDX-License-Identifier: MIT
//! xfdefrag's graphical app. The window only shows things. All the work is done
//! by the engine (`xfdefrag_engine`, rust/engine), which is linked into the app
//! and runs in this process with the arguments and JSON events the CLI had with
//! --json. When the user chooses a drive, the app opens it once, asking the
//! system for permission (udisks2 and polkit on Linux, Authorization Services
//! and authopen on macOS, User Account Control on Windows). It keeps the drive
//! open until the user goes back to the list, and passes it to the engine with
//! --fd.

// no console window; a debug build keeps it, to see its messages
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(test)]
mod app_test;
mod awake;
mod engine;
mod flow;
mod gaps;
mod i18n;
#[cfg(target_os = "macos")]
mod macos;
mod map;
mod notices;
mod queue;
mod remaining;
mod system;
#[cfg(test)]
mod testing;
#[cfg(target_os = "linux")]
mod udisks;
mod view;
#[cfg(windows)]
mod windows;
#[cfg(target_os = "macos")]
use macos as drives;
#[cfg(target_os = "linux")]
use udisks as drives;
#[cfg(windows)]
use windows as drives;

#[cfg(not(target_os = "linux"))]
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::{winit, CustomApplicationHandler, EventResult};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use flow::System;
use system::{spanish, AppState, Desktop};

slint::include_modules!();

/// The events that only winit reports.
struct Events {
    st: Arc<AppState>,
    /// set once the window is created, which happens after the backend
    #[cfg(not(target_os = "macos"))]
    map: Rc<OnceCell<map::MapPanel>>,
    /// the system's settings may have changed while another app was in front
    #[cfg(not(target_os = "linux"))]
    win: Rc<OnceCell<slint::Weak<AppWindow>>>,
}

impl CustomApplicationHandler for Events {
    /// On macOS, the Dock's Quit and logging out only arrive here, when they
    /// can no longer be refused. On Windows, see let_go_at_session_end.
    fn exiting(&mut self, _event_loop: &winit::event_loop::ActiveEventLoop) -> EventResult {
        self.st.let_go();
        // The app did not ask for this exit. AppKit calls exit() next, so the
        // end of main, which explains why exit() must be avoided, is never
        // reached.
        #[cfg(target_os = "macos")]
        if !_event_loop.exiting() {
            // SAFETY: ends the process, with the run over and the drives
            // released.
            unsafe { libc::_exit(0) }
        }
        EventResult::Propagate
    }

    fn window_event(
        &mut self,
        _: &winit::event_loop::ActiveEventLoop,
        _: winit::window::WindowId,
        _: Option<&winit::window::Window>,
        _: Option<&slint::Window>,
        event: &winit::event::WindowEvent,
    ) -> EventResult {
        #[cfg(not(target_os = "macos"))]
        if let (winit::event::WindowEvent::RedrawRequested, Some(map)) = (event, self.map.get()) {
            map.drawn();
        }
        #[cfg(not(target_os = "linux"))]
        let win = self.win.get().and_then(|w| w.upgrade());
        #[cfg(not(target_os = "linux"))]
        if let (winit::event::WindowEvent::Focused(true), Some(win)) = (event, win) {
            let state = win.global::<State>();
            state.set_reduced_motion(system::less_motion());
        }
        EventResult::Propagate
    }
}

/// Closes the window or the app. With work in progress, the window asks first,
/// then stops the run, waits and calls quit. Otherwise, the window disappears
/// at once and quit releases the drives.
fn close(app: &Rc<flow::App<Desktop>>, win: &AppWindow) {
    let st = &app.sys.st;
    let quitting = st.quitting.load(Ordering::SeqCst);
    // between two files of a queue there is no run
    let working = st.job.running() || app.screen() == Screen::Progress;
    if working && !quitting {
        let a = app.clone();
        return app.sys.spawn(async move { a.close_requested().await });
    }
    let _ = win.hide();
    if !quitting {
        app.sys.quit();
    }
}

/// Gives the title bar the colour of the window, as if it were part of it.
#[cfg(target_os = "macos")]
fn paint_title_bar(win: &AppWindow) {
    use objc2_app_kit::{NSColor, NSView};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let c = win.global::<Theme>().get_background().to_argb_f32();
    win.window().with_winit_window(|w| {
        let Ok(RawWindowHandle::AppKit(handle)) = w.window_handle().map(|h| h.as_raw()) else {
            return;
        };
        // SAFETY: the view of a live window, on the main thread.
        let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
        if let Some(window) = view.window() {
            let [r, g, b] = [c.red, c.green, c.blue].map(f64::from);
            let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, 1.);
            window.setBackgroundColor(Some(&color));
        }
    });
}

/// The same on Windows 11. Windows 10 does not let the colour be chosen.
#[cfg(windows)]
fn paint_title_bar(win: &AppWindow) {
    use winit::platform::windows::{Color, WindowExtWindows};
    let c = win.global::<Theme>().get_background().to_argb_u8();
    win.window().with_winit_window(|w| {
        w.set_title_background_color(Some(Color::from_rgb(c.red, c.green, c.blue)));
    });
}

/// Menu items that Slint's menu bar does not provide: Edit, which the system's
/// file panel needs to accept Command+V, and the name of «About» in the app's
/// language.
#[cfg(target_os = "macos")]
fn finish_menu() {
    use objc2::{sel, MainThreadMarker, MainThreadOnly};
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let Some(bar) = NSApplication::sharedApplication(main).mainMenu() else {
        return;
    };
    let t = |key| NSString::from_str(i18n::t(key));
    if let Some(about) = bar.itemAtIndex(0).and_then(|m| m.submenu()?.itemAtIndex(0)) {
        about.setTitle(&t("menu.about"));
    }
    // with no target, they go to whatever has the focus and are disabled if it
    // does not accept them
    let edit = NSMenu::initWithTitle(NSMenu::alloc(main), &t("menu.edit"));
    for (title, action, key) in [
        ("edit.cut", sel!(cut:), "x"),
        ("edit.copy", sel!(copy:), "c"),
        ("edit.paste", sel!(paste:), "v"),
        ("edit.all", sel!(selectAll:), "a"),
    ] {
        let key = NSString::from_str(key);
        // SAFETY: the actions are those of every text field.
        unsafe { edit.addItemWithTitle_action_keyEquivalent(&t(title), Some(action), &key) };
    }
    let item = NSMenuItem::new(main);
    item.setSubmenu(Some(&edit));
    bar.insertItem_atIndex(&item, 1);
}

fn licences(groups: impl Iterator<Item = (String, String)>) -> ModelRc<Licence> {
    let all = groups.map(|(names, text)| Licence {
        names: names.into(),
        text: text.into(),
    });
    ModelRc::new(VecModel::from_iter(all))
}

fn main() {
    #[cfg(windows)]
    {
        if let Some(code) = windows::opener() {
            std::process::exit(code);
        }
        windows::no_disk_is_an_error();
    }
    // The AppImage's libraries are for this program (they are already loaded,
    // or found there anyway) and not for the programs it starts, zenity and the
    // browser.
    if std::env::var_os("APPDIR").is_some() {
        std::env::remove_var("LD_LIBRARY_PATH");
    }
    let code = match run(Arc::default()) {
        Ok(()) => 0,
        Err(e) => {
            let what = match (spanish(), cfg!(windows)) {
                (true, true) => "XFDefrag no puede abrir su ventana.",
                (false, true) => "XFDefrag cannot open its window.",
                (true, _) => {
                    "XFDefrag no puede abrir su ventana: hace falta una sesión gráfica (X11 o Wayland)"
                }
                (false, _) => {
                    "XFDefrag cannot open its window: it needs a graphical session (X11 or Wayland)"
                }
            };
            eprintln!("{what}\n{e}");
            #[cfg(windows)]
            windows::tell(&format!("{what}\n{e}"));
            1
        }
    };
    // The drives have been released. What the flow still waits for (the next
    // look at the drives) must not be destroyed with the thread, because its
    // timer would wake it while it holds the lock of its own channel and block
    // for ever.
    #[cfg(windows)]
    windows::end(code);
    #[cfg(unix)]
    // SAFETY: ends the process, with nothing left to run.
    unsafe {
        libc::_exit(code)
    }
}

fn run(st: Arc<AppState>) -> Result<(), slint::PlatformError> {
    i18n::set_lang(if spanish() {
        i18n::Lang::Es
    } else {
        i18n::Lang::En
    });
    #[cfg(not(target_os = "macos"))]
    let panel = Rc::<OnceCell<_>>::default();
    #[cfg(not(target_os = "linux"))]
    let shown = Rc::<OnceCell<_>>::default();
    let events = Events {
        st: st.clone(),
        #[cfg(not(target_os = "macos"))]
        map: panel.clone(),
        #[cfg(not(target_os = "linux"))]
        win: shown.clone(),
    };
    let backend = slint::BackendSelector::new().with_winit_custom_application_handler(events);
    #[cfg(target_os = "macos")]
    let backend = backend.with_winit_window_attributes_hook(|a| {
        use winit::platform::macos::WindowAttributesExtMacOS;
        a.with_titlebar_transparent(true)
    });
    backend.select()?;
    // the name of the .desktop file, which gives the icon and the name in the
    // dock
    let _ = slint::set_xdg_app_id("xfdefrag-gui");
    let win = AppWindow::new()?;
    #[cfg(target_os = "linux")]
    follow_motion(&win);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = shown.set(win.as_weak());
        let state = win.global::<State>();
        state.set_reduced_motion(system::less_motion());
        // the window is not created until the event loop runs
        let w = win.as_weak();
        #[cfg(windows)]
        let state = st.clone();
        let _ = slint::spawn_local(async move {
            if let Some(win) = w.upgrade() {
                let _window = win.window().winit_window().await;
                #[cfg(windows)]
                if let Ok(window) = _window {
                    windows::let_go_at_session_end(&window, state);
                }
                paint_title_bar(&win);
            }
            #[cfg(target_os = "macos")]
            // the bar is created with the window, one turn of the loop later
            slint::Timer::single_shot(std::time::Duration::from_millis(100), finish_menu);
        });
    }

    let map = map::MapPanel::new(&win);
    #[cfg(not(target_os = "macos"))]
    let _ = panel.set(map.clone());
    // From macOS 14 on, Slint draws from the display link, without
    // RedrawRequested. The software renderer has no notifier, so Linux and
    // Windows need RedrawRequested.
    #[cfg(target_os = "macos")]
    {
        let map = map.clone();
        let _ = win.window().set_rendering_notifier(move |state, _| {
            if let slint::RenderingState::AfterRendering = state {
                map.drawn();
            }
        });
    }
    let app = flow::App::new(Desktop::new(st, win.as_weak()));
    let view = view::View::new(app.clone(), &win, map.clone());

    #[cfg(not(target_os = "linux"))]
    let w = win.as_weak();
    win.on_look_changed(move || {
        #[cfg(not(target_os = "linux"))]
        w.upgrade().iter().for_each(paint_title_bar);
        map.refresh();
        view.repaint_legend();
    });

    // INFALLIBLE, in these three: the window lives until run ends
    let act = win.global::<Act>();
    act.on_open_repo(system::open_repo);
    let w = win.as_weak();
    act.on_pressed_by_name(move || w.unwrap().window().request_redraw());
    let w = win.as_weak();
    act.on_load_licences(move || load_licences(&w.unwrap()));
    let (a, w) = (app.clone(), win.as_weak());
    act.on_quit(move || close(&a, &w.unwrap()));
    let w = win.as_weak();
    win.window().on_close_requested(move || {
        close(&app, &w.unwrap());
        CloseRequestResponse::KeepWindowShown // close hides it when it has to disappear
    });

    win.show()?;
    // not before the window closes, because the drives are released after that
    slint::run_event_loop_until_quit()
}

/// The licence texts of what the app includes (build.rs) and, in the AppImage,
/// of the system libraries next to it.
fn load_licences(win: &AppWindow) {
    let s = win.global::<State>();
    if s.get_licences_loading() {
        return;
    }
    s.set_licences_loading(true);
    let w = win.as_weak();
    std::thread::spawn(move || {
        let system = notices::system();
        w.upgrade_in_event_loop(move |win| {
            let s = win.global::<State>();
            let ours = notices::THIRD_PARTY.iter();
            s.set_licences(licences(
                ours.map(|(names, text)| (names.join(", "), text.to_string())),
            ));
            s.set_system_licences(licences(
                system.into_iter().map(|g| (g.names.join(", "), g.text)),
            ));
            s.set_licences_loading(false);
        })
    });
}

#[cfg(target_os = "linux")]
fn follow_motion(win: &AppWindow) {
    let w = win.as_weak();
    let (first, wait) = std::sync::mpsc::channel();
    system::watch_motion(move |less| {
        let _ = first.send(less);
        let _ = w.upgrade_in_event_loop(move |win| {
            win.global::<State>().set_reduced_motion(less);
        });
    });
    // This is read before the window is shown, because otherwise its first
    // animation would play. A portal that has to start first takes longer, and
    // in that case the animation does play.
    if let Ok(less) = wait.recv_timeout(std::time::Duration::from_millis(200)) {
        win.global::<State>().set_reduced_motion(less);
    }
}
