//! Prototipo desechable. El motor y los módulos de gui/src-tauri/src son los de la app,
//! sin cambios (`#[path]`); aquí solo está lo que hoy hacen lib.rs y app.svelte.ts, para tres pantallas.
//! PROTO_DARK=1 tema oscuro; PROTO_ITEMS=1 mapa con 2.048 elementos; PROTO_IMAGE=x.img la analiza al abrir;
//! PROTO_AUTO=n desfragmenta n segundos después; PROTO_TRACE=1 dice cuándo pinta el primer cuadro.
#![allow(dead_code)]
#[path = "../../../gui/src-tauri/src/awake.rs"]
mod awake;
#[path = "../../../gui/src-tauri/src/engine.rs"]
mod engine;
#[cfg(target_os = "macos")]
#[path = "../../../gui/src-tauri/src/macos.rs"]
mod macos;
#[path = "../../../gui/src-tauri/src/notices.rs"]
mod notices;
#[cfg(target_os = "linux")]
#[path = "../../../gui/src-tauri/src/udisks.rs"]
mod udisks;
#[cfg(target_os = "macos")]
use macos as drives;
#[cfg(target_os = "linux")]
use udisks as drives;
mod map;

use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

slint::include_modules!();

#[derive(Default)]
pub struct AppState {
    pub job: engine::JobSlot,
    pub held: drives::Held,
    quitting: AtomicBool,
}
fn spanish() -> bool {
    sys_locale::get_locale().unwrap_or_default().to_lowercase().starts_with("es")
}

fn bytes(n: f64) -> String {
    let (mut v, mut u) = (n, 0);
    while v >= 1000. && u < 4 {
        v /= 1000.;
        u += 1;
    }
    let s = if u == 0 || v >= 100. { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {}", s.replace('.', ","), ["B", "kB", "MB", "GB", "TB"][u])
}
fn split(p: &str) -> (&str, &str) {
    let i = p.rfind('/').unwrap_or(0);
    (&p[(i + 1).min(p.len())..], if i == 0 { "/" } else { &p[..i] })
}

/// Lo que vive en el hilo de la ventana.
struct Ui {
    app: Weak<App>,
    map: RefCell<map::Map>,
    cells: Rc<VecModel<i32>>,
    timer: Timer,
    width: RefCell<u32>,
    dry: RefCell<(f64, i64, i64)>, // bytes, pasos y archivos del simulacro
    t0: RefCell<Instant>,
    items: bool,
    dark: bool,
    dev: RefCell<Option<String>>,
}
thread_local!(static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) });
fn ui() -> Rc<Ui> {
    UI.with(|u| u.borrow().clone().unwrap())
}

impl Ui {
    fn fit(&self) {
        let app = self.app.unwrap();
        let w = (app.get_map_width() * app.window().scale_factor()).round() as u32;
        if w > 0 && w != *self.width.borrow() {
            *self.width.borrow_mut() = w;
            self.map.borrow_mut().resize(w, self.dark);
            app.set_map(self.map.borrow().image());
        }
    }
    fn cells(&self, s: &str) {
        self.fit();
        self.map.borrow_mut().set(s);
        if self.items {
            for (i, b) in s.bytes().enumerate() {
                let c = (b - b'0') as i32;
                if self.cells.row_data(i) != Some(c) {
                    self.cells.set_row_data(i, c);
                }
            }
        } else if !self.timer.running() {
            self.timer.start(TimerMode::Repeated, map::PACE, || {
                let u = ui();
                let more = u.map.borrow_mut().frame();
                u.app.unwrap().set_map(u.map.borrow().image());
                if !more {
                    u.timer.stop();
                }
            });
        }
    }
    fn analysis(&self, ev: &[Value], end: Result<engine::RunEnd, String>) {
        let app = self.app.unwrap();
        app.set_busy(false);
        app.set_stopping(false);
        app.set_screen(1);
        let one = |n: &str| ev.iter().find(|e| e["event"] == n);
        let Some(i) = one("info") else {
            app.set_heading("No se pudo leer la unidad".into());
            app.set_error(end.err().unwrap_or_else(|| ev.iter().find(|e| e["event"] == "error").map_or("error".into(), |e| e["message"].to_string())).into());
            return;
        };
        let (total, free, cs) = (i["total_bytes"].as_f64().unwrap(), i["free_bytes"].as_f64().unwrap(), i["cluster_size"].as_f64().unwrap());
        app.set_name(i["label"].as_str().unwrap_or("").into());
        app.set_fs(i["fs"].as_str().unwrap_or("").into());
        app.set_size(bytes(total).into());
        let f = |t: &str, v: String, n: String| Fact { title: t.into(), value: v.into(), note: n.into() };
        app.set_facts(ModelRc::new(VecModel::from(vec![
            f("Capacidad", bytes(total), format!("en clústeres de {} kB", cs / 1024.)),
            f("Ocupado", bytes(total - free), format!("{:.0} %", (total - free) / total * 100.)),
            f("Contenido", format!("{} archivos", i["files"]), format!("{} carpetas", i["folders"])),
            f("Espacio libre", bytes(free), format!("{} huecos; el mayor, {}", i["free_pieces"], bytes(i["largest_free"].as_f64().unwrap()))),
        ])));
        if let Some(g) = one("fragmentation") {
            app.set_heading(if g["files"] == 0 { "Ningún archivo en piezas".into() } else { slint::format!("{} archivos en piezas", g["files"]) });
            app.set_lead(slint::format!("En total, {} repartidos en {} piezas.", bytes(g["bytes"].as_f64().unwrap()), g["pieces"]));
        }
        let files: Vec<_> = ev.iter().filter(|e| e["event"] == "file" && e["pieces"].as_i64() > Some(1)).take(5).map(|e| {
            let (n, d) = split(e["path"].as_str().unwrap());
            FileRow { name: n.into(), dir: d.into(), pieces: slint::format!("{} piezas", e["pieces"]), size: bytes(e["size"].as_f64().unwrap()).into() }
        }).collect();
        app.set_files(ModelRc::new(VecModel::from(files)));
        if let Some(m) = one("map") {
            app.set_cell_note(slint::format!("Cada celda: {} kB", m["per"].as_f64().unwrap() * cs / 1024.));
            // la ventana tiene que haberse colocado ya: antes, el mapa no tiene ancho
            let c = m["cells"].as_str().unwrap().to_string();
            Timer::single_shot(Duration::from_millis(30), move || ui().cells(&c));
        }
    }
    fn progress(&self, v: &Value) {
        let app = self.app.unwrap();
        if let Some(c) = v["cells"].as_str() {
            self.cells(c);
        }
        let (total, steps, files) = *self.dry.borrow();
        let done = v["bytes_copied"].as_f64().unwrap_or(0.);
        app.set_pct(if total > 0. { (done / total).min(0.99) as f32 } else { 0. });
        app.set_of(slint::format!("{} de {}", bytes(done), bytes(total)));
        app.set_phase(match v["phase"].as_str() { Some("defragment") => "Desfragmentando", Some("consolidate" | "pack") => "Agrupando el espacio libre", Some("mark_contiguous") => "Marcando como contiguos", _ => "Preparando" }.into());
        let (n, d) = split(v["path"].as_str().unwrap_or(""));
        app.set_path(n.into());
        app.set_dir(d.into());
        let s = self.t0.borrow().elapsed().as_secs_f64();
        let f = |l: &str, v: String| Fig { label: l.into(), value: v.into() };
        app.set_figures(ModelRc::new(VecModel::from(vec![
            f("Archivos", format!("{} de {files}", v["files_done"])),
            f("Paso", format!("{} de {steps}", v["steps"])),
            f("Velocidad", format!("{}/s", bytes(done / s.max(0.1)))),
            f("Tiempo", format!("{}:{:02}", s as u64 / 60, s as u64 % 60)),
        ])));
    }
}

static RUN: AtomicU64 = AtomicU64::new(1);
/// Una orden del motor en su hilo; `each` recibe cada evento en el hilo de la ventana.
fn run(st: &AppState, args: &[&str], dev: &str, each: fn(&Value)) -> (Vec<Value>, Result<engine::RunEnd, String>) {
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    let s = seen.clone();
    let ch = tauri::ipc::Channel::new(move |v: Value| {
        if v["event"] == "progress" {
            let _ = slint::invoke_from_event_loop(move || each(&v));
        } else {
            s.lock().unwrap().push(v);
        }
    });
    let end = engine::run(st, RUN.fetch_add(1, Ordering::SeqCst) + 1, args.iter().map(|a| a.to_string()).collect(), Some(dev.into()), ch);
    let ev = std::mem::take(&mut *seen.lock().unwrap());
    (ev, end)
}
fn analyze(st: Arc<AppState>, dev: String) {
    ui().app.unwrap().set_busy(true);
    ui().app.unwrap().set_device(dev.as_str().into());
    ui().app.unwrap().set_error("".into());
    *ui().dev.borrow_mut() = Some(dev.clone());
    std::thread::spawn(move || {
        let open = if drives::is_device(&dev) { st.held.acquire(&dev).map(|_| ()) } else { Ok(()) };
        let (ev, end) = match open {
            Ok(()) => run(&st, &["check", "--map", &dev], &dev, |_| {}),
            Err(e) => (vec![], Err(e)),
        };
        let _ = slint::invoke_from_event_loop(move || ui().analysis(&ev, end));
    });
}
fn defrag(st: Arc<AppState>, dev: String, consolidate: bool) {
    let app = ui().app.unwrap();
    app.set_busy(true);
    app.set_screen(2);
    app.set_heading("Desfragmentando".into());
    app.set_pct(0.);
    std::thread::spawn(move || {
        let mut a = vec!["defrag", "-n"];
        if consolidate {
            a.push("-c");
        }
        a.push(&dev);
        let (ev, _) = run(&st, &a, &dev, |_| {});
        if let Some(r) = ev.into_iter().find(|e| e["event"] == "result") {
            let _ = slint::invoke_from_event_loop(move || {
                *ui().dry.borrow_mut() = (r["bytes_copied"].as_f64().unwrap_or(0.), r["steps"].as_i64().unwrap_or(0), r["defragmented"].as_i64().unwrap_or(0));
                *ui().t0.borrow_mut() = Instant::now();
            });
        }
        a[1] = "-y";
        let (_, end) = run(&st, &a, &dev, |v| ui().progress(v));
        if std::env::var_os("PROTO_TRACE").is_some() {
            eprintln!("defrag {:?}", end.as_ref().map(|_| "ok"));
        }
        let (ev, end) = run(&st, &["check", "--map", &dev], &dev, |_| {});
        let _ = slint::invoke_from_event_loop(move || ui().analysis(&ev, end));
    });
}

/// En macOS, salir desde el Dock o al apagar no vuelve de `app.run()`: winit solo avisa con `exiting`.
struct Leaving(Arc<AppState>);
impl slint::winit_030::CustomApplicationHandler for Leaving {
    fn exiting(&mut self, _: &slint::winit_030::winit::event_loop::ActiveEventLoop) -> slint::winit_030::EventResult {
        let was = self.0.job.running();
        self.0.quitting.store(true, Ordering::SeqCst);
        self.0.job.stop_and_wait();
        self.0.held.release_all();
        if std::env::var_os("PROTO_TRACE").is_some() {
            eprintln!("salida: trabajo en marcha {was}, ahora {}", self.0.job.running());
        }
        slint::winit_030::EventResult::Propagate
    }
}

fn main() {
    let t = Instant::now();
    let var = |k: &str| std::env::var(k).ok();
    let st = Arc::new(AppState::default());
    slint::BackendSelector::new().with_winit_custom_application_handler(Leaving(st.clone())).select().unwrap();
    let app = App::new().unwrap();
    let dark = var("PROTO_DARK").is_some();
    app.global::<Theme>().set_mode(if dark { ThemeMode::Dark } else { ThemeMode::Light });
    let u = Rc::new(Ui {
        app: app.as_weak(),
        map: RefCell::new(map::Map::new()),
        cells: Rc::new(VecModel::from(vec![0; 2048])),
        timer: Timer::default(),
        width: RefCell::new(0),
        dry: RefCell::new((0., 0, 0)),
        t0: RefCell::new(Instant::now()),
        items: var("PROTO_ITEMS").is_some(),
        dark,
        dev: RefCell::new(None),
    });
    app.set_as_items(u.items);
    app.set_cells(ModelRc::from(u.cells.clone()));
    UI.with(|x| *x.borrow_mut() = Some(u));

    let found: Rc<RefCell<Vec<engine::Drive>>> = Rc::default();
    let list = {
        let (app, found) = (app.as_weak(), found.clone());
        move || {
            let app = app.unwrap();
            if let Ok(d) = drives::list(false) {
                app.set_drives(ModelRc::new(VecModel::from_iter(d.iter().map(|d| DriveRow {
                    name: if d.label.is_empty() { "Sin nombre".into() } else { d.label.as_str().into() },
                    fs: d.fs.as_str().into(),
                    device: d.device.as_str().into(),
                    mounted: if d.mounted_at.is_empty() { "sin montar".into() } else { slint::format!("montada en {}", d.mounted_at) },
                    size: bytes(d.size as f64).into(),
                }))));
                *found.borrow_mut() = d;
            }
        }
    };
    list();
    let s = st.clone();
    app.on_choose(move |i| {
        let d = found.borrow()[i as usize].device.clone();
        ui().app.unwrap().set_screen(1);
        ui().app.unwrap().set_heading("Leyendo la unidad".into());
        analyze(s.clone(), d);
    });
    let s = st.clone();
    app.on_open_image(move || {
        let s = s.clone();
        slint::spawn_local(async move {
            if let Some(f) = rfd::AsyncFileDialog::new().pick_file().await {
                analyze(s, f.path().to_string_lossy().into());
            }
        })
        .unwrap();
    });
    let s = st.clone();
    app.on_analyze(move || analyze(s.clone(), ui().dev.borrow().clone().unwrap()));
    let s = st.clone();
    app.on_defrag(move || defrag(s.clone(), ui().dev.borrow().clone().unwrap(), ui().app.unwrap().get_consolidate()));
    let s = st.clone();
    app.on_back(move || {
        if let Some(d) = ui().dev.borrow_mut().take() {
            let _ = s.held.release(&d, true);
        }
        list();
        ui().app.unwrap().set_screen(0);
    });
    let s = st.clone();
    app.on_stop(move || {
        ui().app.unwrap().set_stopping(true);
        s.job.stop(RUN.load(Ordering::SeqCst));
    });
    let s = st.clone();
    app.window().on_close_requested(move || {
        if s.job.running() {
            ui().app.unwrap().set_close_asked(true);
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        slint::CloseRequestResponse::HideWindow
    });
    let s = st.clone();
    app.on_ask_quit(move || {
        if s.job.running() {
            ui().app.unwrap().set_close_asked(true);
            eprintln!("Cmd+Q: pregunta");
        } else {
            slint::quit_event_loop().unwrap();
        }
    });
    let s = st.clone();
    app.on_stop_and_close(move || {
        let s = s.clone();
        std::thread::spawn(move || {
            s.quitting.store(true, Ordering::SeqCst);
            s.job.stop_and_wait();
            let _ = slint::invoke_from_event_loop(|| slint::quit_event_loop().unwrap());
        });
    });
    if var("PROTO_TRACE").is_some() {
        let once = std::cell::Cell::new(false);
        let _ = app.window().set_rendering_notifier(move |s, _| {
            if matches!(s, slint::RenderingState::AfterRendering) && !once.replace(true) {
                eprintln!("primer cuadro {} ms", t.elapsed().as_millis());
            }
        });
    }
    if let Some(img) = var("PROTO_IMAGE") {
        let auto = var("PROTO_AUTO").and_then(|s| s.parse().ok());
        let s = st.clone();
        Timer::single_shot(Duration::from_millis(200), move || {
            analyze(s.clone(), img.clone());
            if let Some(n) = auto {
                Timer::single_shot(Duration::from_secs(n), move || defrag(s, img, true));
            }
        });
    }
    app.run().unwrap();
}
