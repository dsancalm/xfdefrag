// SPDX-License-Identifier: MIT
//! Works out what each screen says (State in ui/state.slint) from the flow's
//! state, and handles what the user asks for in it (Act).

use icu_normalizer::DecomposingNormalizerBorrowed;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::task::{Context, Waker};

use crate::flow::{
    base, dir_of, label_max, label_ok, released_note, App, Data, Drive as FlowDrive, FormatFs,
    FormatSize, Info, Kind, Problem, RecoverKind, Released, System,
};
use crate::gaps::{cell_of, clusters_of, gaps_for};
use crate::i18n::{
    block_size, bytes, countdown, duration, num, percent, roughly, running_percent, seek, t, tn, tv,
};
use crate::map::{parse_cells, MapPanel, Shown, Swatch};
use crate::queue::{CopySource, Obstacle};
use crate::{
    Act, AppWindow, CopyRow, Drive, DriveKind, Fact, Fault, Figure, FigureKind, FileRow, Fmt,
    FsOption, Glyph, Note, Notice, PickerOption, RecoverStep, Screen, State, Tone,
};

/// How often the clock of the progress screen is updated (seconds).
const TICK: f64 = 0.5;
/// Maximum time between the two clicks of a double click (seconds).
const DOUBLE_CLICK: f64 = 0.5;
/// Minimum number of files in pieces shown at first. There are more if they
/// fit.
const FEW: usize = 3;
/// From this size on (bytes), a job on a hard disk takes hours.
const LONG: u64 = 50_000_000_000;

/// The lists of State. Each one keeps its rows and only those that change are
/// written. Otherwise their animations would start again and the keyboard would
/// lose its position.
#[derive(Default)]
struct Lists {
    drives: Rc<VecModel<Drive>>,
    legend: Rc<VecModel<crate::Swatch>>,
    facts: Rc<VecModel<Fact>>,
    remarks: Rc<VecModel<SharedString>>,
    figures: Rc<VecModel<Figure>>,
    notes: Rc<VecModel<Note>>,
    notices: Rc<VecModel<Notice>>,
    files: Rc<VecModel<FileRow>>,
    steps: Rc<VecModel<RecoverStep>>,
    queue: Rc<VecModel<CopyRow>>,
    folders: Rc<VecModel<PickerOption>>,
    fs_options: Rc<VecModel<FsOption>>,
    units: Rc<VecModel<PickerOption>>,
}

/// Makes `list` contain `rows`. When `same` says that a row is a different one,
/// it is inserted or removed in its place. The others stay, with their changes.
fn update<T: Clone + PartialEq + 'static>(
    list: &VecModel<T>,
    rows: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
) {
    let mut i = 0;
    while let Some(old) = list.row_data(i) {
        if rows.iter().any(|r| same(r, &old)) {
            i += 1;
        } else {
            list.remove(i);
        }
    }
    for (i, row) in rows.iter().enumerate() {
        match list.row_data(i) {
            Some(old) if old == *row => continue,
            Some(old) if same(&old, row) => {
                list.set_row_data(i, row.clone());
                continue;
            }
            Some(_) => {}
            None => {
                list.push(row.clone());
                continue;
            }
        }
        // the row was further on, so it moves here
        // INFALLIBLE: j is a row of the list
        if let Some(from) =
            (i + 1..list.row_count()).find(|j| same(&list.row_data(*j).unwrap(), row))
        {
            list.remove(from);
        }
        list.insert(i, row.clone());
    }
    while list.row_count() > rows.len() {
        list.remove(rows.len());
    }
}

/// For the lists whose rows are only identified by their position.
fn update_in_place<T: Clone + PartialEq + 'static>(list: &VecModel<T>, rows: Vec<T>) {
    for (i, row) in rows.iter().enumerate() {
        match list.row_data(i) {
            Some(old) if old == *row => {}
            Some(_) => list.set_row_data(i, row.clone()),
            None => list.push(row.clone()),
        }
    }
    while list.row_count() > rows.len() {
        list.remove(list.row_count() - 1);
    }
}

/// What the parts shared by several screens show on one of them.
#[derive(Default)]
struct Panel {
    back: &'static str,
    back_enabled: bool,
    can_reanalyze: bool,
    /// the map of the drive, on the screens that have it
    map: Option<MapState>,
    facts: Vec<Fact>,
    title: String,
    lead: String,
    fault: Fault,
    remarks: Vec<String>,
    figures: Vec<Figure>,
    compare: bool,
    notes: Vec<Note>,
    notices: Vec<Notice>,
    go: String,
    go_enabled: bool,
    go_outline: bool,
    other: &'static str,
}

/// The map of the screen, with what this screen adds to the map of the
/// analysis.
#[derive(Default)]
struct MapState {
    empty: &'static str,
    scan: bool,
    live: bool,
    targets: Vec<(usize, usize)>,
    marks: Option<Vec<u8>>,
}

pub struct View<S: System> {
    app: Rc<App<S>>,
    win: slint::Weak<AppWindow>,
    map: MapPanel,
    lists: Lists,
    /// the screen shown, and since when
    screen: Cell<Option<Screen>>,
    since: Cell<f64>,
    /// the last press of the main button
    pressed: Cell<f64>,
    /// the last press, even if it was ignored
    tried: Cell<f64>,
    /// when the screen appeared, if it was during a series of presses
    amid: Cell<f64>,
    /// the clock of a reading is running
    ticking: Cell<bool>,
    /// a refresh is already scheduled
    pending: Cell<bool>,
    /// show all the files in pieces, not only the first ones
    see_all: Cell<bool>,
    /// how many fit in the panel
    fit: Cell<usize>,
    /// the current legend, which depends on whether a gap is being chosen, and
    /// its texts
    legend: RefCell<(bool, Vec<&'static str>)>,
    /// the drives in the list, as reported to a screen reader. None if not read
    /// yet
    spoken: RefCell<Option<Vec<String>>>,
}

impl<S: System> View<S> {
    /// Connects the window to the flow. From here on, the window shows the
    /// state after each change.
    pub fn new(app: Rc<App<S>>, win: &AppWindow, map: MapPanel) -> Rc<Self> {
        let view = Rc::new(Self {
            app,
            win: win.as_weak(),
            map,
            lists: Lists::default(),
            screen: Cell::new(None),
            since: Cell::new(0.0),
            pressed: Cell::new(f64::NEG_INFINITY),
            tried: Cell::new(f64::NEG_INFINITY),
            amid: Cell::new(f64::NEG_INFINITY),
            ticking: Cell::new(false),
            pending: Cell::new(false),
            see_all: Cell::new(false),
            fit: Cell::new(FEW),
            legend: RefCell::default(),
            spoken: RefCell::default(),
        });
        let fmt = win.global::<Fmt>();
        fmt.on_t(|key| t(&key).into());
        fmt.on_num(|n| num(n as f64).into());
        fmt.on_bytes(|n| bytes(n as f64).into());
        fmt.on_percent(|n| shown_percent(n as f64).into());
        fmt.on_words(|s| {
            let words = s.split_whitespace().map(SharedString::from);
            ModelRc::new(VecModel::from_iter(words))
        });
        fmt.on_seek(|options, typed, at| {
            let text = |o: PickerOption| if o.disabled { "".into() } else { o.label };
            seek(&options.iter().map(text).collect::<Vec<_>>(), &typed, at)
        });
        view.own_lists(&win.global::<State>());
        view.listen(&win.global::<Act>());
        let app = view.app.clone();
        view.map.on_pick(move |cell| app.pick_gap_at(cell));
        let app = view.app.clone();
        view.map
            .on_tell(move |cell| gaps_at(&app.data(), cell).into());
        let v = view.clone();
        view.app.on_change(move || v.changed());
        view.refresh();
        view
    }

    fn own_lists(&self, s: &State) {
        let l = &self.lists;
        s.set_version(env!("CARGO_PKG_VERSION").into());
        s.set_drives(l.drives.clone().into());
        s.set_legend(l.legend.clone().into());
        s.set_facts(l.facts.clone().into());
        s.set_remarks(l.remarks.clone().into());
        s.set_figures(l.figures.clone().into());
        s.set_notes(l.notes.clone().into());
        s.set_notices(l.notices.clone().into());
        s.set_files(l.files.clone().into());
        s.set_steps(l.steps.clone().into());
        s.set_queue(l.queue.clone().into());
        s.set_folders(l.folders.clone().into());
        s.set_fs_options(l.fs_options.clone().into());
        s.set_units(l.units.clone().into());
    }

    /// Runs `f`, an action that takes a while, on the window's thread. The
    /// action reaches its first wait before this returns, so a click that comes
    /// right after finds the state already changed.
    fn run<F: Future<Output = ()> + 'static>(&self, f: impl FnOnce(Rc<App<S>>) -> F) {
        let mut action = Box::pin(f(self.app.clone()));
        let mut cx = Context::from_waker(Waker::noop()); // spawn polls it again
        if action.as_mut().poll(&mut cx).is_pending() {
            self.app.sys.spawn(action);
        }
    }

    /// `screen` is the one the user sees, and it is still the current one.
    fn on(&self, screen: Screen) -> bool {
        self.screen.get() == Some(screen) && self.app.data().screen == screen
    }

    /// A button that is enabled, on a screen that is still the current one.
    fn offers(&self, is_on: impl Fn(&State) -> bool) -> bool {
        let win = self.win.upgrade();
        self.on(self.app.screen()) && win.is_some_and(|w| is_on(&w.global()))
    }

    fn listen(self: &Rc<Self>, act: &Act) {
        /// `act.on_name(|v, args| …)`, with access to the view. The window
        /// shows the result before the next click.
        macro_rules! on {
            ($name:ident, |$v:ident $(, $arg:ident)*| $do:expr) => {{
                let $v = self.clone();
                act.$name(move |$($arg),*| {
                    $do;
                    $v.catch_up();
                });
            }};
        }
        on!(on_choose, |v, device| {
            let drive = v
                .app
                .data()
                .drives
                .iter()
                .find(|d| d.device == *device)
                .cloned();
            if let Some(d) = drive.filter(|_| v.on(Screen::Drives)) {
                v.run(|a| async move { a.choose(d).await });
            }
        });
        on!(on_open_image, |v| v
            .run(|a| async move { a.open_image().await }));
        on!(on_set_show_all, |v, all| v
            .run(move |a| async move { a.toggle_all(all).await }));
        on!(on_back, |v| v.back());
        on!(on_reanalyze, |v| if v.offers(|s| s.get_can_reanalyze()) {
            v.run(|a| async move { a.analyze().await });
        });
        on!(on_go, |v| v.go());
        on!(on_other, |v| {
            v.double();
            v.open_format();
        });
        on!(on_set_consolidate, |v, on| v.app.set_consolidate(on));
        on!(on_toggle_files, |v| {
            if v.see_all.replace(true) {
                // the rows are removed once it has folded
                if let Some(win) = v.win.upgrade() {
                    win.global::<State>().set_folding(true);
                }
            }
            v.refresh();
        });
        on!(on_folded, |v| {
            v.see_all.set(false);
            v.refresh();
            if let Some(win) = v.win.upgrade() {
                win.global::<State>().set_folding(false);
            }
        });
        // not at once, because this is reported while the panel is laid out
        on!(on_fit_files, |v, n| {
            let notices = !analysis_notices(&v.app.data()).is_empty();
            let few = if notices { FEW - 1 } else { FEW };
            if v.fit.replace(few.max(n.max(0) as usize)) != v.fit.get() {
                v.changed();
            }
        });
        // the second half of a double click lands on the button of the next
        // screen
        on!(on_open_copy, |v| {
            v.double();
            // a screen reader can press it while the screen is closing
            if (v.on(Screen::Analysis) || v.on(Screen::Result)) && !v.app.data().busy {
                v.app.open_copy();
            }
        });
        on!(on_open_format, |v| {
            v.double();
            v.open_format();
        });
        on!(on_pick_files, |v| v
            .run(|a| async move { a.pick_copy_sources().await }));
        on!(on_remove_file, |v, path| v.app.remove_copy_source(&path));
        on!(on_set_dest, |v, i| {
            let folder = folders(&v.app.data()).into_iter().nth(i as usize);
            if let Some(f) = folder {
                v.app.set_copy_dest(&f);
            }
        });
        on!(on_step_gap, |v, by| v.app.step_gap(by as isize));
        on!(on_reset_gap, |v| v.app.reset_gap());
        on!(on_set_overwrite, |v, on| v.app.set_copy_overwrite(on));
        on!(on_set_fs, |v, i| v.app.set_format_fs(FS[i as usize]));
        on!(on_set_unit, |v, i| {
            let unit = units(&v.app.data()).get(i as usize).map(|s| s.unit);
            if let Some(u) = unit {
                v.app.set_format_unit(u);
            }
        });
        on!(on_set_label, |v, label| {
            let label = {
                let d = v.app.data();
                fitting(&d.format_label, &label, label_max(d.format_fs))
            };
            v.app.set_format_label(label);
        });
        on!(on_answer_format, |v, yes| if !yes {
            v.app.ask_format(false);
        } else if v.app.data().format_ask {
            v.run(|a| async move { a.format().await });
        });
        on!(on_answer_replace, |v, yes| if !yes {
            v.app.ask_replace(false);
        } else if v.app.data().replace_ask {
            v.run(|a| async move { a.copy_replacing().await });
        });
        on!(on_answer_close, |v, yes| if yes {
            v.run(|a| async move { a.stop_and_close().await });
        } else {
            v.app.keep_open();
        });
    }

    fn open_format(&self) {
        if self.on(Screen::Analysis) {
            self.run(|a| async move { a.open_format().await });
        }
    }

    fn back(&self) {
        if self.double() || !self.offers(|s| s.get_back_enabled()) {
            return;
        }
        if self.app.data().busy {
            return self.app.cancel_reading();
        }
        let to = {
            let d = self.app.data();
            match d.screen {
                Screen::Plan => Some(Screen::Analysis),
                Screen::Copy if d.work.is_some() => Some(Screen::Result),
                Screen::Copy => Some(Screen::Analysis),
                Screen::Format if d.analysis.is_some() => Some(Screen::Analysis),
                _ => None,
            }
        };
        match to {
            Some(screen) => self.app.show(screen),
            None => self.run(|a| async move { a.back_to_drives().await }),
        }
    }

    /// Whether this is the second half of a double click, because the first one
    /// may have changed what the button says. An ignored press does not count,
    /// so a user who keeps pressing is attended to.
    fn double(&self) -> bool {
        let now = self.app.sys.now();
        self.tried.set(now);
        if now - self.pressed.get() < DOUBLE_CLICK {
            return true;
        }
        self.pressed.set(now);
        false
    }

    /// The main button. It does what its text says (Panel::go).
    fn go(&self) {
        let now = self.app.sys.now();
        let amid = now - self.amid.get() < DOUBLE_CLICK;
        let in_a_row = now - self.tried.get() < DOUBLE_CLICK;
        if amid || self.double() || !self.offers(|s| s.get_go_enabled()) {
            return;
        }
        if self.app.data().reading() {
            return self.app.cancel_reading();
        }
        let (screen, again) = {
            let d = self.app.data();
            let again = match d.screen {
                Screen::Analysis => d.problem.is_some() && !old_fat(&d),
                Screen::Result => d.analysis.is_none(),
                Screen::Recover => d.recover_kind != RecoverKind::Interrupted,
                _ => false,
            };
            (d.screen, again)
        };
        if again {
            return self.run(|a| async move { a.analyze().await });
        }
        match screen {
            Screen::Analysis if old_fat(&self.app.data()) => self.open_format(),
            Screen::Analysis => self.run(|a| async move { a.make_plan().await }),
            Screen::Plan if plan_is_empty(&self.app.data()) => self.app.open_copy(),
            Screen::Plan => self.run(|a| async move { a.defragment().await }),
            // repeated clicks on «Detener» do not trigger «Detener ya», which
            // undoes what was copied
            Screen::Progress if in_a_row && self.app.data().stopping_after_file => {}
            Screen::Progress => self.app.stop(),
            Screen::Result => {
                let resume = {
                    let d = self.app.data();
                    let w = d.work.as_ref();
                    w.is_some_and(|w| w.exit == 3 && w.kind == Kind::Defrag)
                };
                if resume {
                    self.run(|a| async move { a.make_plan().await });
                } else {
                    self.app.open_copy();
                }
            }
            Screen::Recover => self.run(|a| async move { a.recover().await }),
            Screen::Copy => {
                if !self.app.data().copy_replaces().is_empty() {
                    return self.app.ask_replace(true);
                }
                self.run(|a| async move { a.copy().await });
            }
            Screen::Format if units(&self.app.data()).is_empty() => {
                self.run(|a| async move { a.open_format().await })
            }
            Screen::Format => self.app.ask_format(true),
            Screen::Drives => {}
        }
    }

    /// The state changed. An action may change it several times in a row, so
    /// the window is updated once, when the action has finished.
    fn changed(self: &Rc<Self>) {
        if self.pending.replace(true) {
            return;
        }
        let v = self.clone();
        self.app.sys.spawn(async move { v.catch_up() });
    }

    fn catch_up(self: &Rc<Self>) {
        if self.pending.get() {
            self.refresh();
        }
    }

    /// The colours or the scale of the legend have changed.
    pub fn repaint_legend(self: &Rc<Self>) {
        self.legend.take();
        self.refresh();
    }

    /// Updates the window.
    fn refresh(self: &Rc<Self>) {
        self.pending.set(false);
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let s = win.global::<State>();
        let d = self.app.data();
        let new = self.screen.get() != Some(d.screen);
        if new {
            self.see_all.set(false);
            s.set_folding(false);
            let now = self.app.sys.now();
            self.since.set(now);
            // the user was pressing repeatedly, so they need time to see that
            // the button is another one
            if now - self.tried.get() < DOUBLE_CLICK {
                self.amid.set(now);
            }
        }
        let panel = match d.screen {
            Screen::Drives => self.drives(&d, &s),
            Screen::Analysis => self.analysis(&d, &s),
            Screen::Plan => plan(&d, &s, self.app.sys.now()),
            Screen::Progress => progress(&d, &s, self.app.sys.now()),
            Screen::Result => result(&d, &s),
            Screen::Recover => self.recover(&d, &s),
            Screen::Copy => self.copy(&d, &s),
            Screen::Format => self.format(&d, &s),
        };
        header(&d, &s, &panel);
        self.show_map(&d, &s, panel.map.as_ref());
        self.show_panel(&s, panel);
        questions(&d, &s);
        // this goes last, so that whatever appears with the screen finds
        // everything ready
        let screen = d.screen;
        s.set_screen(screen);
        self.screen.set(Some(screen));
        let reading = d.reading_since.is_some();
        drop(d);
        if reading && !self.ticking.replace(true) {
            let v = self.clone();
            self.app.sys.spawn(async move { v.tick_reading().await });
        }
        if !new {
            return;
        }
        // while the list is visible
        self.app.unwatch_drives();
        match screen {
            Screen::Drives => self.run(|a| async move { a.watch_drives().await }),
            Screen::Progress => {
                let v = self.clone();
                self.app.sys.spawn(async move { v.tick().await });
            }
            _ => {}
        }
    }

    /// The window keeps its own clock. While the drive writes what it received,
    /// the engine sends nothing, and the previous speed is no longer true.
    async fn tick(self: Rc<Self>) {
        let since = self.since.get();
        loop {
            self.app.sys.sleep(TICK).await;
            if self.screen.get() != Some(Screen::Progress) || self.since.get() != since {
                return;
            }
            self.refresh();
        }
    }

    /// The same applies while a drive is read, because the engine sends nothing
    /// until the end.
    async fn tick_reading(self: Rc<Self>) {
        while self.app.data().reading_since.is_some() {
            self.app.sys.sleep(TICK).await;
            self.refresh();
        }
        self.ticking.set(false);
    }

    fn show_panel(&self, s: &State, p: Panel) {
        let l = &self.lists;
        s.set_title(p.title.into());
        s.set_lead(p.lead.into());
        s.set_fault(p.fault);
        update_in_place(&l.remarks, p.remarks.into_iter().map(Into::into).collect());
        s.set_figures_compare(p.compare);
        update_in_place(&l.figures, p.figures);
        update_in_place(&l.facts, p.facts);
        update_in_place(&l.notes, p.notes);
        update_in_place(&l.notices, p.notices);
        s.set_go_label(p.go.into());
        s.set_go_enabled(p.go_enabled);
        s.set_go_outline(p.go_outline);
        s.set_other_label(p.other.into());
    }

    // ---- the map --------------------------------------------------------

    fn show_map(&self, d: &Data, s: &State, m: Option<&MapState>) {
        let Some(m) = m else {
            if d.screen == Screen::Drives {
                self.map.show(None);
            } else {
                self.map.hide();
            }
            return;
        };
        let map = d.analysis.as_ref().and_then(|a| a.map.as_ref());
        let whole = map.map_or("", |m| &m.cells);
        let cells = if m.live && !d.cells.is_empty() {
            &d.cells
        } else {
            whole
        };
        let empty = cells.is_empty();
        s.set_cell_note(match map {
            Some(m) => {
                let size = (m.per * m.cluster_size) as f64;
                // a few clusters are shown in binary units: 64 KB, not 65,5
                let size = if size < 1048576.0 {
                    block_size(size)
                } else {
                    bytes(size)
                };
                tv("map.cell", &[("a", size)]).into()
            }
            None => SharedString::default(),
        });
        s.set_map_label(if empty {
            m.empty.into()
        } else {
            tv("map.aria", &[("a", d.drive_name().into())]).into()
        });
        s.set_map_empty(if empty { m.empty } else { "" }.into());
        s.set_map_dim(empty && !m.scan);

        let mut legend = vec![];
        if !empty {
            let class = |c, key| (Swatch::Class(c), t(key));
            let compact = m.live || !m.targets.is_empty();
            legend.extend([class(1, "cls.1"), class(2, "cls.2"), class(0, "cls.0")]);
            // during the work, both appear from the start so that the legend
            // does not move
            if m.live || whole.contains('3') {
                legend.push(class(3, if compact { "cls.3" } else { "cls.3long" }));
            }
            if m.live {
                legend.extend([class(4, "cls.4"), class(5, "cls.5")]);
            }
            match m.targets.len() {
                0 => {}
                1 => legend.push((Swatch::Target, t("cls.t"))),
                _ => legend.push((Swatch::Target, t("cls.tn"))),
            }
            if m.marks.is_some() {
                legend.push((Swatch::Mark, t("cls.g")));
            }
        }
        let shown = Shown {
            cells: parse_cells(cells),
            targets: m.targets.clone(),
            marks: m.marks.clone(),
            scan: m.scan,
            live: m.live,
        };
        let choosing = shown.choosing();
        let labels = (choosing, legend.iter().map(|l| l.1).collect());
        if *self.legend.borrow() != labels {
            let rows = legend.iter().map(|(what, label)| crate::Swatch {
                image: self.map.swatch(*what, choosing),
                label: (*label).into(),
            });
            update_in_place(&self.lists.legend, rows.collect());
            *self.legend.borrow_mut() = labels;
        }

        let device = d.drive.as_ref().map_or("", |d| &d.device);
        self.map.show(Some((device, shown)));
    }

    // ---- 1 · drives -----------------------------------------------------

    fn drives(&self, d: &Data, s: &State) -> Panel {
        let rows = d.drives.iter().map(drive_row).collect();
        update(&self.lists.drives, rows, |a, b| a.device == b.device);
        s.set_drives_loading(d.drives_loading);
        s.set_show_all(d.show_all);
        // the notice above the list. What the user has just asked for goes
        // first
        s.set_not_mounted(match (&d.image_problem, &d.not_mounted) {
            (Some(p), _) => fault(d, t("drives.imageError").into(), p, &p.message),
            (None, Some(n)) if !d.drives_loading => {
                let title = tv("drives.notMountedAgain", &[("a", n.name.clone())]);
                fault(d, title, &n.problem, &n.problem.message)
            }
            _ => Fault::default(),
        });
        let no_udisks = |p: &&Problem| p.code == "no_udisks";
        s.set_no_udisks(d.drives_problem.as_ref().is_some_and(|p| no_udisks(&p)));
        s.set_drives_fault(match d.drives_problem.as_ref().filter(|p| !no_udisks(p)) {
            Some(p) => fault(d, t("drives.error").into(), p, &p.message),
            None => Fault::default(),
        });
        let now = (!d.drives_loading && d.drives_problem.is_none()).then(|| {
            let one = |x: &FlowDrive| format!("{}, {}", shown_label(x), bytes(x.size as f64));
            d.drives.iter().map(one).collect::<Vec<_>>()
        });
        let before = self.spoken.replace(now.clone());
        if s.get_no_udisks() {
            s.set_drives_spoken(t("drives.noUdisks.title").into());
        } else if before != now {
            s.set_drives_spoken(spoken(before, now).into());
        }
        Panel::default()
    }

    // ---- 2 · analysis ---------------------------------------------------

    fn analysis(&self, d: &Data, s: &State) -> Panel {
        let a = d.analysis.as_ref();
        let ready = a.filter(|_| d.problem.is_none() && !d.busy);
        let mut p = Panel {
            back: "top.drives",
            back_enabled: !d.busy || d.reading(),
            can_reanalyze: a.is_some() && !d.busy,
            map: Some(MapState {
                empty: t(match d.busy {
                    true if d.opening => "analysis.asking",
                    true => "map.reading",
                    false => "map.noData",
                }),
                scan: d.busy,
                ..MapState::default()
            }),
            facts: facts(d),
            ..Panel::default()
        };
        s.set_analysis_ready(ready.is_some());
        s.set_busy(d.busy);
        s.set_consolidate(d.consolidate);
        s.set_can_copy(d.can_copy());

        let mut files = vec![];
        let mut more = String::new();
        let mut listed = String::new();
        if let Some(problem) = &d.problem {
            let during = d.problem_during_work;
            let title = t(match during {
                true => "error.work",
                false if old_fat(d) => "error.oldFat",
                false => "error.read",
            });
            p.fault = fault(d, title.into(), problem, &d.details);
            // with a bad connection, the drive itself has no problem. If it is
            // damaged, the problem already says so
            let kept = match &*problem.code {
                "not_open" | "inconsistent" => "",
                "io" if d.released == Released::Kept => t("result.keptIo"),
                _ => released_note(d.released),
            };
            p.remarks = remarks([cut_note(d), kept.into()]);
            if old_fat(d) {
                // reading it again would give the same result
                p.go = t("analysis.format").into();
                p.go_enabled = true;
            } else if problem.code != "image_on_fat" {
                let label = if during {
                    "top.reanalyze"
                } else {
                    "error.retry"
                };
                p.go = t(label).into();
                p.go_enabled = true;
                // only for what a format fixes, which is a damaged or
                // half-formatted volume, or a sector of its tables that cannot
                // be read. A drive with no FAT, exFAT or NTFS boot sector cannot be
                // formatted this way (the engine finds no volume there)
                if ["unsupported", "inconsistent", "io"].contains(&&*problem.code) {
                    p.other = t("analysis.format");
                }
            }
        } else if let Some(a) = ready {
            let frag = a.frag.as_ref();
            let n_files = frag.map_or(0, |f| f.files);
            let bare = a.info.files == 0 && a.info.folders == 0;
            p.title = match n_files {
                0 if bare => t("analysis.titleEmpty").into(),
                0 => t("analysis.title0").into(),
                n => tn(n, "analysis.title1", "analysis.title"),
            };
            let mut lead = vec![];
            if n_files == 0 {
                lead.push(
                    t(if a.info.files == 0 {
                        "analysis.leadEmpty"
                    } else {
                        "analysis.lead0"
                    })
                    .into(),
                );
            }
            if let Some(f) = frag.filter(|f| f.folders > 0) {
                lead.push(tn(f.folders, "analysis.folders1", "analysis.folders"));
            }
            // files and folders together
            if let Some(f) = frag.filter(|f| f.pieces > 0) {
                let vars = [("a", bytes(f.bytes as f64)), ("n", num(f.pieces as f64))];
                lead.push(tv("analysis.lead", &vars));
            }
            p.lead = lead.join(" ");
            p.notices = analysis_notices(d);
            if !bare && a.refused.is_none() {
                p.go = t("analysis.defrag").into();
                p.go_enabled = true;
            }
            let folders = frag.map_or(0, |f| f.folders);
            // nothing to gather, because the free space is already in one piece
            let in_one = a.info.free_pieces < 2 && n_files + folders == 0;
            s.set_can_gather(!in_one || d.consolidate);
            s.set_full(a.info.free_bytes == 0);
            s.set_nothing(bare || n_files + folders == 0 && !d.consolidate);

            let list: Vec<_> = a.files.iter().filter(|f| f.pieces > 1).collect();
            let all = self.see_all.get();
            let few = self.fit.get();
            let some = if all { list.len() } else { few };
            files.extend(list.iter().take(some).map(|f| FileRow {
                path: (&f.path).into(),
                name: base(&f.path).into(),
                dir: dir_of(&f.path).into(),
                pieces: tv("analysis.pieces", &[("n", num(f.pieces as f64))]).into(),
                size: bytes(f.size as f64).into(),
            }));
            if list.len() > few {
                let fewer = all && !s.get_folding();
                more = t(match fewer {
                    true => "analysis.seeFewer",
                    false => "analysis.seeAll",
                })
                .into();
                if let Some(f) = frag.filter(|f| all && f.listed < f.files + f.folders) {
                    listed = tv("analysis.listed", &[("n", num(f.listed as f64))]);
                }
            }
        } else {
            let asking = |a, b| t(if d.opening { a } else { b }).into();
            p.title = asking("analysis.asking", "analysis.reading");
            p.lead = asking("analysis.askingLead", "analysis.readingLead");
            reading(d, self.app.sys.now(), &mut p);
        }
        // identified by position, not by path, because a damaged volume can
        // repeat a path
        update_in_place(&self.lists.files, files);
        s.set_files_few(self.fit.get() as i32);
        s.set_more_label(more.into());
        s.set_listed_note(listed.into());
        p
    }

    // ---- 6 · recover ----------------------------------------------------

    fn recover(&self, d: &Data, s: &State) -> Panel {
        // dirty, or a repair that only the system can finish (fsck)
        let dirty = matches!(d.recover_kind, RecoverKind::Dirty | RecoverKind::Fsck);
        let again = d.recover_kind != RecoverKind::Interrupted;
        let fsck = d.recover_kind == RecoverKind::Fsck;
        let cut = d.problem_during_work;
        let of = |yes: bool, a, b| t(if yes { a } else { b });
        s.set_busy(d.busy);
        s.set_badge(of(dirty && !fsck, "dirty.badge", "recover.badge").into());
        s.set_headline(of(dirty && !fsck, "dirty.headline", "recover.headline").into());
        let mut p1 = match d.recover_kind {
            RecoverKind::Fsck => t("fsck.p1").to_string(),
            RecoverKind::Dirty => t("dirty.p1").into(),
            _ => t("recover.p1").into(),
        };
        if !dirty && d.recover_clean {
            p1 = format!("{p1} {}", t("recover.clean"));
        }
        s.set_p1(p1.into());
        s.set_p2_strong(of(dirty, "dirty.p2strong", "recover.p2strong").into());
        s.set_p2(of(dirty, "dirty.p2", "recover.p2").into());
        s.set_steps_title(of(dirty, "dirty.how", "recover.what").into());
        s.set_steps_numbered(!dirty);
        let step = |title, text: &str| RecoverStep {
            title: t(title).into(),
            text: text.into(),
            ..RecoverStep::default()
        };
        let steps = if dirty {
            let fsck = match d.fs() {
                "exFAT" => "fsck.exfat",
                _ => "fsck.vfat",
            };
            let mut linux = step("dirty.linux", t("dirty.linuxHow"));
            linux.command = format!("sudo {fsck} {}", for_shell(device(d))).into();
            if d.fs().is_empty() {
                linux.tail = tv("dirty.linuxOr", &[("a", "fsck.exfat".into())]).into();
            }
            // no other system has a complete repair of NTFS
            let mut chkdsk = step("dirty.windows", t("dirty.windowsHow"));
            chkdsk.command = "chkdsk D: /f".into();
            if cfg!(windows) && d.is_device() {
                chkdsk.text = t("dirty.windowsHere").into();
                chkdsk.command = format!("chkdsk {} /f", device(d)).into();
            }
            let here = if cfg!(target_os = "macos") {
                step("dirty.mac", t("dirty.macHow"))
            } else {
                linux
            };
            match d.fs() {
                _ if cfg!(windows) => vec![chkdsk],
                "NTFS" => vec![chkdsk],
                "" => vec![here, chkdsk], // an image that could not be read
                _ => vec![here],
            }
        } else {
            vec![
                step("recover.s1", t("recover.s1b")),
                step("recover.s2", ""),
                step("recover.s3", t("recover.s3b")),
            ]
        };
        update_in_place(&self.lists.steps, steps);

        let mut p = Panel {
            back: "top.drives",
            back_enabled: !d.busy,
            ..Panel::default()
        };
        if let Some(problem) = &d.problem {
            let title = match (cut, fsck) {
                (true, _) => "error.work",
                (_, true) => "fsck.title",
                _ => "recover.failed",
            };
            p.fault = fault(d, t(title).into(), problem, &d.details);
        }
        let mut copied = "";
        if d.problem.is_none() || cut {
            p.title = match d.busy && !dirty {
                true => t("recover.going").into(),
                false => of(dirty, "dirty.title", "recover.title").into(),
            };
            p.lead = match d.busy && !dirty {
                true => t("recover.goingLead").into(),
                false => of(dirty, "dirty.lead", "recover.lead").into(),
            };
            if cut && !dirty && d.problem.as_ref().is_some_and(|p| p.code == "io") {
                p.lead = format!("{} {}", t("recover.reconnect"), p.lead);
            }
            if cut && d.kind == Kind::Copy {
                copied = t("recover.copied");
            }
        }
        p.remarks = remarks([copied.into(), cut_note(d)]);
        p.go_enabled = again || !d.busy;
        p.go = t(if again {
            "top.reanalyze"
        } else if d.busy {
            "recover.going"
        } else if d.problem.is_some() && !cut {
            "error.retry"
        } else {
            "recover.go"
        })
        .into();
        p
    }

    // ---- 7 · copy -------------------------------------------------------

    fn copy(&self, d: &Data, s: &State) -> Panel {
        let a = d.analysis.as_ref();
        let map = a.and_then(|a| a.map.as_ref());
        let queue = &d.copy_queue;
        let places = d.copy_places();
        let gaps = d.copy_gaps();
        let gap = d.copy_gap();
        let several = gaps.len() > 1;
        // where the files go, which is the gap chosen for one file or the
        // places planned for several
        let targets = map.map_or(vec![], |m| {
            let go: Vec<_> = match gap {
                Some(g) => vec![(g.start, d.copy_clusters())],
                None => places.iter().map(|p| (p.start, p.len)).collect(),
            };
            let cells = |(start, len)| (cell_of(start, m.per), cell_of(start + len - 1, m.per));
            go.into_iter().filter(|g| g.0 > 0).map(cells).collect()
        });
        // the cells of the gaps that can be chosen
        let marks = map.filter(|_| several).map(|m| {
            let mut marks = vec![0; m.cells.len()];
            for g in &gaps {
                let last = cell_of(g.start + g.len - 1, m.per).min(marks.len() - 1);
                marks[cell_of(g.start, m.per)..=last].fill(1);
            }
            marks
        });

        // the first file that cannot be copied
        let stopped = places.iter().position(|p| p.obstacle.is_some());
        let ready = !queue.is_empty() && stopped.is_none();
        s.set_verdict(verdict(
            d,
            stopped.and_then(|i| Some((i, places[i].obstacle?))),
        ));

        let rows = queue.iter().enumerate().map(|(i, f)| {
            let why = match (places.get(i).and_then(|p| p.obstacle), &f.problem) {
                (Some(no), _) => t(match no {
                    Obstacle::NoSpace => "obstacle.no_space",
                    Obstacle::TooLarge => "obstacle.too_large",
                    Obstacle::SameName => "obstacle.same_name",
                    Obstacle::Folder => "obstacle.folder",
                    Obstacle::BadName => "obstacle.bad_name",
                })
                .into(),
                (None, Some(p)) => d.problem_text(p),
                (None, None) => String::new(),
            };
            let place = [("a", bytes(f.size as f64)), ("b", f.dir.clone())];
            CopyRow {
                path: (&f.path).into(),
                name: (&f.name).into(),
                place: tv("copy.in", &place).into(),
                why: why.into(),
                remove_label: tv("copy.remove", &[("a", f.name.clone())]).into(),
            }
        });
        update(&self.lists.queue, rows.collect(), |a, b| a.path == b.path);

        let folders = folders(d);
        let dest = folders.iter().position(|f| *f == d.copy_dest);
        s.set_dest_label(match d.label() {
            "" => t("copy.destHere").into(),
            label => tv("copy.dest", &[("a", label.into())]).into(),
        });
        let options = folders.iter().map(|f| PickerOption {
            label: if f == "/" { t("copy.root") } else { f }.into(),
            ..PickerOption::default()
        });
        update_in_place(&self.lists.folders, options.collect());
        s.set_dest(dest.unwrap_or(0) as i32);

        let (mut free, mut nth) = (String::new(), 0);
        if let (Some(a), Some(g)) = (a, gap) {
            let size = (g.len * a.info.cluster_size) as f64;
            free = tv("copy.gapOf", &[("a", bytes(size))]);
            nth = gaps.iter().position(|x| *x == g).unwrap_or(0);
        }
        s.set_gap_text(free.into());
        s.set_gap_nth(if several {
            let vars = [("n", num(nth as f64 + 1.0)), ("m", num(gaps.len() as f64))];
            tv("copy.gapNth", &vars).into()
        } else {
            t("copy.gapOnly").into()
        });
        s.set_gap_several(several);
        s.set_gap_first(nth == 0);
        s.set_gap_last(nth + 1 >= gaps.len());
        s.set_gap_auto(d.copy_gap_auto());
        s.set_overwrite(d.copy_overwrite);
        let replaces = d.copy_replaces();
        if d.replace_ask {
            let n = ("n", num(replaces.len() as f64));
            s.set_replace_title(match replaces.len() {
                1 => t("copy.askOne").into(),
                _ => tv("copy.askMany", &[n]).into(),
            });
            s.set_replace_names(names(&replaces).into());
        }

        let mut p = Panel {
            back: if d.work.is_some() {
                "top.result"
            } else {
                "top.analysis"
            },
            back_enabled: true,
            map: Some(MapState {
                empty: t("map.noData"),
                targets,
                marks,
                ..MapState::default()
            }),
            facts: facts(d),
            title: t("copy.title").into(),
            lead: t("copy.lead").into(),
            go: t(match replaces.is_empty() {
                false => "copy.goReplace",
                true => "copy.go",
            })
            .into(),
            go_enabled: ready,
            ..Panel::default()
        };
        let mut left = "";
        if let Some(problem) = &d.copy_problem {
            p.fault = fault(d, t("copy.error").into(), problem, &problem.message);
            left = released_note(d.released);
        } else if !queue.is_empty()
            && d.work.is_none()
            && queue.iter().all(|f| f.problem.is_some())
            // with a single file, the question about replacing it already says
            // so
            && (queue.len() > 1 || replaces.is_empty())
        {
            p.notices = vec![Notice {
                icon: Glyph::Warning,
                destructive: true,
                title: t("copy.none").into(),
                ..Notice::default()
            }];
        }
        p.remarks = remarks([left.into(), cut_note(d)]);
        p
    }

    // ---- 8 · format -----------------------------------------------------

    fn format(&self, d: &Data, s: &State) -> Panel {
        let sizes = units(d);
        let ready = !sizes.is_empty();
        let unread = !ready && !d.busy && d.format_problem.is_some();
        let ok_label = label_ok(d.format_fs, &d.format_label);
        let chosen = sizes.iter().position(|s| s.unit == d.format_unit);
        let best = d.format_sizes(d.format_fs).and_then(|s| s.default);
        let done = match d.format_total {
            0 => 0.0,
            total => d.format_done as f64 / total as f64,
        };
        let name = d.drive_name().to_string();
        s.set_busy(d.busy);
        s.set_headline(tv("format.headline", &[("a", name.clone())]).into());
        s.set_format_ready(ready);
        s.set_formatting(d.formatting);
        let options = FS.map(|fs| {
            let fits = d.format_fits(fs);
            let note = match fs {
                _ if !fits => "format.noFit",
                FormatFs::ExFat => "format.exfatShort",
                FormatFs::Fat32 => "format.fat32Short",
                FormatFs::Ntfs => "format.ntfsShort",
            };
            FsOption {
                name: fs.name().into(),
                note: t(note).into(),
                enabled: fits,
            }
        });
        update_in_place(&self.lists.fs_options, options.into());
        // INFALLIBLE: FS has every FormatFs
        s.set_fs_chosen(FS.iter().position(|fs| *fs == d.format_fs).unwrap() as i32);
        let options = sizes.iter().map(|x| {
            let mut text = block_size(x.unit as f64);
            if Some(x.unit) == best {
                text = format!("{text} ({})", t("format.recommended"));
            }
            PickerOption {
                label: text.into(),
                description: if x.ok { "" } else { why_not(d.format_fs, x) }.into(),
                disabled: !x.ok,
            }
        });
        update_in_place(&self.lists.units, options.collect());
        s.set_unit_chosen(chosen.map_or(-1, |i| i as i32));
        s.set_label((&d.format_label).into());
        s.set_label_ok(ok_label);
        let help = t(match d.format_fs {
            FormatFs::Fat32 => "format.labelFat32",
            FormatFs::ExFat => "format.labelExfat",
            FormatFs::Ntfs => "format.labelNtfs",
        });
        s.set_label_help(match ok_label {
            true => help.into(),
            false => tv("format.labelBad", &[("a", help.into())]).into(),
        });
        s.set_format_progress(tv("format.progress", &[("a", percent(done))]).into());
        if d.formatting {
            s.set_percent(done as f32);
        }

        s.set_ask_title(tv("format.askTitle", &[("a", name)]).into());
        let volume = d.format_sizes(d.format_fs).map_or(0, |s| s.volume_bytes);
        let size = match d.drive.as_ref().map_or(0, |d| d.size) {
            0 => volume,
            size => size,
        };
        let mut about = vec![device(d).to_string(), whole(bytes(size as f64))];
        about.extend(Some(d.fs().to_string()).filter(|fs| !fs.is_empty()));
        s.set_ask_drive(about.join(" · ").into());
        let to = [
            ("a", d.format_fs.name().into()),
            ("b", block_size(d.format_unit as f64)),
        ];
        s.set_ask_body(tv("format.askBody", &to).into());
        s.set_ask_go(t("format.askGo").into());

        let mut p = Panel {
            back: match d.analysis {
                Some(_) => "top.analysis",
                None => "top.drives",
            },
            back_enabled: !d.busy,
            title: t(match d.formatting {
                true => "format.going",
                false => "format.title",
            })
            .into(),
            lead: t(if d.opening {
                "analysis.askingLead"
            } else if d.formatting {
                "format.progressLead"
            } else if d.busy && ready {
                "format.opening" // accepted, and the drive is slow to answer
            } else if d.format_half {
                "format.half"
            } else if ready || d.format_problem.is_some() {
                "format.lead"
            } else {
                "format.reading"
            })
            .into(),
            go: t(if d.formatting {
                "format.going"
            } else if unread {
                "error.retry"
            } else {
                "format.go"
            })
            .into(),
            go_enabled: unread || chosen.is_some_and(|i| sizes[i].ok) && ok_label && !d.busy,
            ..Panel::default()
        };
        if let Some(problem) = &d.format_problem {
            p.fault = fault(d, t("format.error").into(), problem, &problem.message);
            // after a format that failed halfway, the only solution is to
            // format again
            if !d.format_half {
                p.remarks = remarks([released_note(d.released).into()]);
            }
        }
        p
    }
}

// ---- 3 · plan -----------------------------------------------------------

/// Applies the same limit as the web's field with maxlength. Only the part of
/// the typed or pasted text that fits is inserted, and the existing letters
/// stay, even if there are already too many of them.
fn fitting(old: &str, new: &str, most: usize) -> String {
    let same = |(a, b): &(char, char)| a == b;
    let head = old.chars().zip(new.chars()).take_while(same).count();
    let mut left: Vec<char> = new.chars().collect();
    let tail = old.chars().rev().zip(new.chars().rev());
    let tail = tail.take_while(same).count().min(left.len() - head);
    let mut end = left.len() - tail; // of the new text
    let most = most.max(old.encode_utf16().count());
    let long = |l: &[char]| l.iter().map(|c| c.len_utf16()).sum::<usize>() > most;
    while long(&left) {
        end = end.max(1) - 1;
        left.remove(end);
    }
    left.into_iter().collect()
}

/// A plan without any steps. There is nothing to do, the free space cannot be
/// gathered more, or no file in pieces fits anywhere.
fn plan_is_empty(d: &Data) -> bool {
    let still = |r: &crate::flow::ResultEv| r.steps == 0 && r.marked_contiguous == 0;
    d.plan.as_ref().is_some_and(|p| p.nothing_to_do) || d.plan_result.as_ref().is_some_and(still)
}

/// What the panel shows while a drive is read: the elapsed time and the button
/// to cancel.
fn reading(d: &Data, now: f64, p: &mut Panel) {
    let took = d.reading_since.map_or(0.0, |t| now - t);
    if took >= 2.0 {
        p.figures.push(figure("progress.elapsed", duration(took)));
    }
    if d.busy {
        let label = if d.cancelling {
            "analysis.cancelling"
        } else {
            "analysis.cancel"
        };
        p.go = t(label).into();
        p.go_enabled = d.reading();
        p.go_outline = true;
    }
}

fn plan(d: &Data, s: &State, now: f64) -> Panel {
    let mut p = Panel {
        back: "top.analysis",
        back_enabled: !d.busy || d.reading(),
        map: Some(MapState {
            empty: t("map.reading"),
            scan: d.plan.is_none(),
            ..MapState::default()
        }),
        facts: facts(d),
        ..Panel::default()
    };
    s.set_busy(d.busy);
    s.set_plan_note(SharedString::default());
    let r = d.plan_result.as_ref();
    let failed = r.map_or(0, |r| r.failed);
    let stuck = tn(failed, "plan.failed1", "plan.failed");
    if d.plan.is_none() {
        p.title = t("plan.computing").into();
        p.lead = t("plan.computingLead").into();
        reading(d, now, &mut p);
        return p;
    }
    if plan_is_empty(d) {
        if failed > 0 {
            p.title = t("plan.stuck").into();
            p.lead = format!("{stuck} {}", t("plan.stuckRest"));
            return p;
        }
        p.title = t("plan.nothing").into();
        p.lead = t(if d.consolidate {
            "plan.nothingFree"
        } else {
            "plan.nothingLead"
        })
        .into();
        if d.can_copy() {
            p.go = t("analysis.copy").into();
            p.go_enabled = true;
            p.go_outline = true;
        }
        return p;
    }
    p.title = t("plan.title").into();
    p.lead = t("plan.lead").into();
    if let Some(r) = r {
        p.figures
            .push(figure("plan.files", num(r.defragmented as f64)));
        if r.packed > 0 {
            p.figures.push(figure("plan.packed", num(r.packed as f64)));
        }
        p.figures
            .push(figure("plan.bytes", bytes(r.bytes_copied as f64)));
        p.figures.push(figure("plan.steps", num(r.steps as f64)));
        let mut note = vec![];
        if r.marked_contiguous > 0 {
            note.push(tn(r.marked_contiguous, "plan.mark1", "plan.mark"));
        }
        if failed > 0 {
            note.push(stuck);
        }
        s.set_plan_note(note.join(" ").into());
    }
    let image = d.drive.as_ref().is_some_and(|d| d.image);
    let mounted = |d: &FlowDrive| !d.mounted_at.is_empty();
    let unmount = match d.drive.as_ref() {
        _ if image => t("plan.imageNote"),
        Some(d) if mounted(d) => t("plan.unmount"),
        _ => "",
    };
    p.notes = vec![
        // what the user has to do goes before what the app does
        note(
            Glyph::Warning,
            Tone::Plain,
            t(if image {
                "plan.imageKeep"
            } else {
                "plan.unplug"
            }),
            t("plan.unplugRest").into(),
        ),
        note(Glyph::Disk, Tone::Plain, "", unmount.into()),
        note(Glyph::Check, Tone::Plain, "", t("plan.verify").into()),
        note(Glyph::Hand, Tone::Plain, "", t("plan.stop").into()),
    ];
    p.notes.retain(|n| !n.text.is_empty());
    let solid = d.analysis.as_ref().is_some_and(|a| a.info.media == "solid");
    if !solid && r.is_some_and(|r| r.bytes_copied >= LONG) {
        let long = t("plan.long").into();
        p.notes.insert(1, note(Glyph::Info, Tone::Plain, "", long));
    }
    p.go = t("plan.go").into();
    p.go_enabled = true;
    p
}

/// FAT12 and FAT16, which the engine can only format.
fn old_fat(d: &Data) -> bool {
    d.problem.as_ref().is_some_and(|p| p.code == "old_fat")
}

/// The text used on the progress screen.
fn shown_percent(part: f64) -> String {
    let digits = if part < 0.1 { 1000.0 } else { 100.0 };
    running_percent((part * digits).floor() / digits)
}

// ---- 4 · progress -------------------------------------------------------

fn progress(d: &Data, s: &State, now: f64) -> Panel {
    let p = d.progress.as_ref();
    let dry = d.plan_result.as_ref();
    let copying = d.kind == Kind::Copy;
    // accepting to close stops it too
    let stopping = d.stopping || d.closing;
    let last_file = d.stopping_after_file && !stopping;
    let phase = p.map_or("start", |p| &p.phase);
    // Percentage: bytes copied over those of the dry run (defrag), or bytes copied and read back
    // over twice those of the whole queue (copy: it reads them back when all are written).
    let total = if copying {
        p.map_or(0, |p| p.bytes_total)
    } else {
        dry.map_or(0, |r| r.bytes_copied)
    };
    let done = p.map_or(0, |p| p.bytes_copied);
    let marking = p.filter(|p| p.phase == "mark_contiguous" && p.items > 0);
    let marked = marking.map_or((0, 0), |p| (p.item.saturating_sub(1), p.items));
    // the first percentages have a decimal, because on a big drive 1 % takes
    // minutes
    let part = |(n, of): (u64, u64)| {
        let part = n as f64 / of as f64 * 100.0;
        if part < 10.0 {
            (part * 10.0).floor() / 10.0
        } else {
            part.floor()
        }
    };
    let pct = if phase == "done" && d.finishing && !stopping && !last_file {
        100.0
    } else if total > 0 {
        let (n, of) = match p {
            Some(p) if copying => (done + p.bytes_verified, 2 * total),
            _ => (done, total),
        };
        part((n, of)).min(99.0)
    } else if marking.is_some() {
        part(marked) // there was nothing to move
    } else {
        0.0
    };
    s.set_percent((pct / 100.0) as f32);
    s.set_percent_text(running_percent(pct / 100.0).into());
    s.set_of_below(copying);
    s.set_of_text(if total > 0 {
        // the percentage covers both, so this figure alone would contradict it
        let (key, done) = match p {
            Some(p) if copying && p.phase != "copy" && p.bytes_verified > 0 => {
                ("progress.verified", p.bytes_verified)
            }
            _ if copying => ("progress.copied", done),
            _ => ("progress.of", done),
        };
        let vars = [("a", bytes(done as f64)), ("b", bytes(total as f64))];
        tv(key, &vars).into()
    } else {
        SharedString::default()
    });

    let path = p.map_or("", |p| &p.path);
    let (file, dir) = if copying {
        (&*d.copy_name, &*d.copy_dest)
    } else {
        (path, dir_of(path))
    };
    if d.finishing || file.is_empty() {
        s.set_file(SharedString::default());
        s.set_file_dir(SharedString::default());
    } else {
        s.set_file(base(file).into());
        s.set_file_dir(dir.into());
    }
    s.set_file_full(path.into());
    s.set_phase(if d.finishing && !d.closing {
        t("progress.finishing").into()
    } else if stopping || last_file && phase != "done" {
        // the title and the line below say the rest
        t(match s.get_file().is_empty() {
            true if d.closing => "progress.stopping",
            true => "progress.finishing",
            false => "phase.last",
        })
        .into()
    } else {
        t(&format!("phase.{phase}")).into()
    });
    s.set_stopping(stopping);

    let of = |label, a: u64, b: u64| {
        let vars = [("a", num(a as f64)), ("b", num(b as f64))];
        figure(label, tv("progress.ofN", &vars))
    };
    let mut figures = vec![];
    if copying {
        if d.copy_count > 1 {
            let (at, count) = (d.copy_at as u64 + 1, d.copy_count as u64);
            figures.push(of("progress.file", at, count));
        }
    } else {
        if marking.is_some() {
            figures.push(of("progress.marked", marked.0, marked.1));
        } else if let Some(r) = dry.filter(|r| r.defragmented > 0) {
            let files = p.map_or(0, |p| p.files_done);
            figures.push(of("progress.files", files, r.defragmented));
        }
        let steps = p.map_or(0, |p| p.steps);
        figures.push(of("progress.step", steps, dry.map_or(0, |r| r.steps)));
    }
    let speed = Some(d.speed).filter(|v| p.is_some() && now - d.copied_at < 3.0 && *v != 0.0);
    // the last move is being undone, or the drive is being read again, and the
    // duration is unknown
    let checking = d.finishing || phase == "done";
    let over = stopping || last_file || checking;
    let left = d.left.filter(|_| !over);
    let or_dash = |s: Option<String>| s.unwrap_or("–".into());
    let per_sec = |v| tv("progress.perSec", &[("a", bytes(v))]);
    figures.push(figure("progress.speed", or_dash(speed.map(per_sec))));
    figures.push(figure("progress.elapsed", duration(now - d.started_at)));
    figures.push(figure("progress.left", or_dash(left.map(roughly))));

    s.set_stop_notice(match last_file {
        true => Notice {
            icon: Glyph::Warning,
            destructive: true,
            title: t("progress.safeTitle").into(),
            text: t(match checking {
                true => "progress.safeCheck",
                false => "progress.safeText",
            })
            .into(),
            ..Notice::default()
        },
        false => Notice::default(),
    });
    // measured with the clock and not with the engine, which may send nothing
    // for a while
    s.set_stop_left(match d.stops_at.map(|at| at - now) {
        _ if checking => SharedString::default(),
        None => t("progress.safeUnknown").into(),
        // the drive is writing what it received, and the duration is unknown
        Some(left) if left < -5.0 => t("progress.safeLate").into(),
        Some(left) if left < 1.0 => t("progress.safeSoon").into(),
        Some(left) => tv("progress.safeLeft", &[("a", countdown(left))]).into(),
    });

    Panel {
        back: "top.drives",
        map: Some(MapState {
            live: true,
            ..MapState::default()
        }),
        title: t(if stopping || last_file {
            "progress.stoppingTitle"
        } else if copying {
            "progress.copyTitle"
        } else {
            "progress.title"
        })
        .into(),
        lead: t(match (stopping, copying) {
            (true, true) => "progress.stoppingCopyHelp",
            (true, false) => "progress.stoppingHelp",
            (false, true) => "progress.stopCopyHelp",
            (false, false) if last_file && checking => "progress.finishing",
            (false, false) if last_file => "progress.stopNowHelp",
            (false, false) if d.can_stop_after_file() => "progress.stopFileHelp",
            (false, false) => "progress.stopHelp",
        })
        .into(),
        figures,
        go: t(if stopping || last_file && checking {
            "progress.stopping"
        } else if last_file {
            "progress.stopNow"
        } else {
            "progress.stop"
        })
        .into(),
        go_enabled: !stopping && !d.finishing && !(last_file && checking),
        go_outline: true,
        ..Panel::default()
    }
}

// ---- 5 · result ---------------------------------------------------------

fn result(d: &Data, s: &State) -> Panel {
    // INFALLIBLE: this screen appears after a job, and work is removed when it
    // closes
    let w = d.work.as_ref().unwrap();
    let files = &w.files;
    let stopped = w.exit == 3;
    let copy = w.kind == Kind::Copy;
    let dest = if files.dest == "/" {
        tv("copy.rootOf", &[("a", d.drive_name().into())])
    } else {
        files.dest.clone()
    };
    let failed: Vec<_> = files.left.iter().filter(|f| f.problem.is_some()).collect();
    let after = w.after.as_ref();
    let now_frag = after
        .and_then(|a| a.frag.as_ref())
        .map(|f| f.files)
        .or(w.recheck.as_ref().map(|r| r.fragmented))
        .unwrap_or(0);
    let (icon, tone) = if stopped {
        (Glyph::Hand, Tone::Muted)
    } else if !failed.is_empty() {
        (Glyph::Warning, Tone::Plain)
    } else {
        (Glyph::CircleCheck, Tone::Primary)
    };
    s.set_result_icon(icon);
    s.set_result_tone(tone);

    let mut p = Panel {
        back: "top.drives",
        back_enabled: true,
        can_reanalyze: true,
        map: Some(MapState {
            empty: t("map.noData"),
            ..MapState::default()
        }),
        facts: facts(d),
        go_enabled: true,
        ..Panel::default()
    };
    let took = if w.elapsed < 1.0 {
        t("result.instant").into()
    } else {
        duration(w.elapsed)
    };
    let mount = released_note(w.released).to_string();
    let mut lead = vec![];
    if copy {
        p.title = t(if stopped {
            "result.copyStopped"
        } else if !failed.is_empty() {
            "result.copySome"
        } else if files.copied.len() > 1 {
            "result.copyTitles"
        } else {
            "result.copyTitle"
        })
        .into();
        let (done, all) = (files.copied.len(), files.copied.len() + files.left.len());
        if all > 1 {
            let vars = [
                ("a", num(done as f64)),
                ("b", num(all as f64)),
                ("c", dest.clone()),
            ];
            let key = match done {
                0 => "result.copyNone",
                _ => "result.copyQueue",
            };
            lead.push(tv(key, &vars));
            if files.undone && done > 0 {
                lead.push(t("result.copyUndone").into());
            }
            if stopped {
                let key = match done {
                    0 => "result.copyAllWaiting",
                    _ => "result.copyWaiting",
                };
                lead.push(t(key).into());
            }
        } else if stopped {
            lead.push(t("result.copyStoppedLead").into());
        } else if let Some(f) = files.copied.first() {
            let vars = [("a", f.name.clone()), ("b", dest.clone())];
            lead.push(tv("result.copyLead", &vars));
        }
        lead.push(mount);
        if done > 0 {
            let size: u64 = files.copied.iter().map(|f| f.size).sum();
            p.figures = vec![
                figure("result.size", bytes(size as f64)),
                figure("progress.time", took),
            ];
        }
    } else {
        p.title = match now_frag {
            _ if stopped => t("result.stoppedTitle").into(),
            0 => t("result.done0").into(),
            n => tn(n, "result.done1", "result.doneN"),
        };
        lead.push(if stopped && w.plan_changed {
            t("result.planChanged").into()
        } else {
            let key = if stopped {
                "result.stoppedLead"
            } else {
                "result.lead"
            };
            tv(key, &[("a", took)])
        });
        lead.push(mount);
        if stopped {
            lead.push(t("result.canResume").into());
        }
        if let (Some(before), Some(after)) = (&w.before, after) {
            let (a, b) = (&before.info, &after.info);
            let frag = before.frag.as_ref().map_or(0, |f| f.files);
            let copied = w.result.as_ref().map_or(0, |r| r.bytes_copied);
            let (n, size) = (FigureKind::Num, FigureKind::Bytes);
            p.compare = true;
            p.figures = vec![
                change("result.fragFiles", n, frag, now_frag),
                change("result.holes", n, a.free_pieces, b.free_pieces),
                change("result.largest", size, a.largest_free, b.largest_free),
                figure("result.copied", bytes(copied as f64)),
            ];
        }
    }
    lead.retain(|s| !s.is_empty());
    p.lead = lead.join(" ");

    if w.recheck.as_ref().is_some_and(|r| r.consistent) {
        let text = t("result.consistent").into();
        p.notes.push(note(Glyph::Check, Tone::Primary, "", text));
    }
    let mut warn = |strong: &str, text| {
        p.notes
            .push(note(Glyph::Warning, Tone::Plain, strong, text))
    };
    for f in failed {
        let why = f.problem.as_ref().map(|p| d.problem_text(p));
        // below its name, on its own line
        warn(&f.name, format!("\n{}", why.unwrap_or_default()));
    }
    if w.failed > 0 {
        let (one, many) = if d.fs() == "NTFS" {
            ("result.failedNtfs1", "result.failedNtfs")
        } else {
            ("result.failed1", "result.failed")
        };
        warn("", tn(w.failed, one, many));
    }
    if let Some(u) = &w.unread {
        warn("", format!("{} {}", t("result.unread"), d.problem_text(u)));
    }

    let (go, outline) = if d.analysis.is_none() {
        ("top.reanalyze", false)
    } else if stopped && !copy {
        ("result.resume", false)
    } else if !d.can_copy() {
        return p;
    } else if !copy {
        ("analysis.copy", true)
    } else if !files.left.is_empty() {
        ("result.copyRest", true)
    } else {
        ("result.copyAnother", true)
    };
    p.go = t(go).into();
    p.go_outline = outline;
    p
}

// ---- parts --------------------------------------------------------------

/// The file systems available for formatting, as the screen lists them.
const FS: [FormatFs; 3] = [FormatFs::ExFat, FormatFs::Fat32, FormatFs::Ntfs];

fn device(d: &Data) -> &str {
    d.drive.as_ref().map_or("", |d| &d.device)
}

fn header(d: &Data, s: &State, p: &Panel) {
    let size = match d.drive.as_ref().map_or(0, |d| d.size) {
        0 => d.analysis.as_ref().map_or(0, |a| a.info.total_bytes),
        size => size,
    };
    s.set_back_label(t(p.back).into());
    s.set_back_enabled(p.back_enabled);
    s.set_can_reanalyze(p.can_reanalyze);
    s.set_name(match d.label() {
        "" if d.drive.as_ref().is_some_and(|d| !d.image) => t("drives.noName").into(),
        _ => d.drive_name().into(), // the device is shown next to it
    });
    s.set_fs(d.fs().into());
    s.set_device(device(d).into());
    s.set_size(match size {
        0 => SharedString::default(),
        size => bytes(size as f64).into(),
    });
}

/// The questions. Closing interrupts a move, or waits for an operation that
/// cannot be left half done.
fn questions(d: &Data, s: &State) {
    let repairing = d.screen == Screen::Recover;
    let finishes = d.formatting || repairing;
    s.set_close_ask(d.close_asked);
    // they are here and not with their screens because accepting leads to
    // another screen
    s.set_format_ask(d.format_ask);
    s.set_replace_ask(d.replace_ask);
    s.set_closing(d.closing);
    s.set_close_title(
        t(if finishes {
            "close.finishTitle"
        } else {
            "close.title"
        })
        .into(),
    );
    // what the user accepted stays as it was when they read it
    if !d.closing {
        s.set_close_body(close_body(d).into());
    }
    s.set_close_keep(t("close.keep").into());
    s.set_close_go(
        t(match (finishes, d.closing) {
            (true, true) => "close.finishing",
            (true, false) => "close.finish",
            (false, true) => "close.waiting",
            (false, false) => "close.stop",
        })
        .into(),
    );
}

/// What closing does to the work in progress.
fn close_body(d: &Data) -> &'static str {
    t(if d.formatting {
        "close.formatting"
    } else if d.screen == Screen::Recover {
        "close.repairing"
    } else if d.opening {
        "close.asking"
    } else if d.screen == Screen::Progress && !d.finishing {
        match d.kind {
            Kind::Copy => "close.copying",
            _ => "close.body",
        }
    } else {
        "close.reading"
    })
}

fn fault(d: &Data, title: String, p: &Problem, details: &str) -> Fault {
    Fault {
        title: title.into(),
        text: d.problem_text(p).into(),
        details: details.into(),
    }
}

/// The lines that have text.
fn remarks<const N: usize>(lines: [String; N]) -> Vec<String> {
    lines.into_iter().filter(|s| !s.is_empty()).collect()
}

/// What was copied before a problem of the drive ended the work.
fn cut_note(d: &Data) -> String {
    d.copy_cut.map_or(String::new(), |(done, of)| {
        let vars = [("a", num(done as f64)), ("b", num(of as f64))];
        tv("copy.cut", &vars)
    })
}

fn note(icon: Glyph, tone: Tone, strong: &str, text: String) -> Note {
    Note {
        icon,
        tone,
        strong: strong.into(),
        text: text.into(),
    }
}

fn figure(label: &str, value: String) -> Figure {
    Figure {
        label: t(label).into(),
        value: value.into(),
        ..Figure::default()
    }
}

/// A figure that counts from its previous value to the current one.
fn change(label: &str, kind: FigureKind, was: u64, now: u64) -> Figure {
    let say = |n: u64| match kind {
        FigureKind::Bytes => bytes(n as f64),
        _ => num(n as f64),
    };
    Figure {
        was: say(was).into(),
        kind,
        from: was as f32,
        to: now as f32,
        ..figure(label, say(now))
    }
}

/// A number and its unit, which are never split between lines.
fn whole(size: String) -> String {
    size.replace(' ', "\u{a0}")
}

/// The volume's figures, below its map.
fn facts(d: &Data) -> Vec<Fact> {
    let Some(a) = &d.analysis else {
        return vec![];
    };
    let Info {
        total_bytes: total,
        free_bytes: free,
        ..
    } = a.info;
    let used = total.saturating_sub(free);
    let part = match total {
        0 => 0.0,
        total => used as f64 / total as f64,
    };
    let holes = match (free, a.info.free_pieces) {
        (0, _) => t("facts.noHole").into(),
        (_, 0 | 1) => t("facts.oneHole").into(),
        (_, n) => {
            let largest = bytes(a.info.largest_free as f64);
            tv(
                "facts.holes",
                &[("n", num(n as f64)), ("a", whole(largest))],
            )
        }
    };
    let cluster = block_size(a.info.cluster_size as f64);
    let fact = |title, value: String, note: String| Fact {
        title: t(title).into(),
        value: value.into(),
        note: note.into(),
    };
    vec![
        fact(
            "facts.capacity",
            bytes(total as f64),
            tv("facts.clusters", &[("a", whole(cluster))]),
        ),
        fact("facts.used", bytes(used as f64), percent(part)),
        fact(
            "facts.content",
            tn(a.info.files, "facts.files1", "facts.files"),
            tn(a.info.folders, "facts.folders1", "facts.folders"),
        ),
        fact("facts.free", bytes(free as f64), holes),
    ]
}

/// What a screen reader says about the list of drives. The whole list is read
/// when it appears, and after that only the changes.
fn spoken(before: Option<Vec<String>>, now: Option<Vec<String>>) -> String {
    let Some(now) = now else {
        return String::new();
    };
    let Some(mut gone) = before else {
        return match now.is_empty() {
            true => t("drives.empty.title").into(),
            false => now.join(". "),
        };
    };
    let mut said = vec![];
    for x in now {
        match gone.iter().position(|g| *g == x) {
            Some(i) => _ = gone.remove(i),
            None => said.push(tv("drives.plugged", &[("a", x)])),
        }
    }
    said.extend(
        gone.into_iter()
            .map(|x| tv("drives.unplugged", &[("a", x)])),
    );
    said.join(". ")
}

fn shown_label(d: &FlowDrive) -> &str {
    if d.label.is_empty() {
        t("drives.noName")
    } else {
        &d.label
    }
}

fn drive_row(d: &FlowDrive) -> Drive {
    let about = format!("{} {}", d.device, d.label).to_lowercase();
    let sd = ["mmcblk", "sdcard", "sd-card", "sd_card", "sd card"];
    let kind = if sd.iter().any(|s| about.contains(s)) {
        DriveKind::Sd
    } else if d.media_removable {
        DriveKind::Usb
    } else {
        DriveKind::Disk
    };
    // the folder that contains it is enough where the whole path does not fit
    let short = match d.mounted_at.rsplit_once(std::path::is_separator) {
        Some((up, last)) if !up.is_empty() => format!("…/{last}"),
        _ => d.mounted_at.clone(),
    };
    // FAT12/16. The engine refuses them ("old_fat") but can format them. Only
    // udisks2 (Linux) identifies them before a check. On macOS the check does.
    let (place, full) = if d.fs == "FAT12" || d.fs == "FAT16" {
        (t("drives.oldFat").into(), t("err.old_fat"))
    } else if d.mounted_at.is_empty() {
        (t("drives.notMounted").into(), "")
    } else {
        let at = [("a", d.mounted_at.clone())];
        (tv("drives.mountedAt", &at), &*d.mounted_at)
    };
    Drive {
        device: (&d.device).into(),
        name: shown_label(d).into(),
        fs: (&d.fs).into(),
        size: bytes(d.size as f64).into(),
        // the folder is shortened, and a text shown instead of a folder stays
        // whole
        place_short: if !full.is_empty() && full == d.mounted_at {
            short.into()
        } else {
            place.clone().into()
        },
        place: place.into(),
        place_full: full.into(),
        kind,
    }
}

fn analysis_notices(d: &Data) -> Vec<Notice> {
    let notice = |icon, title, text: String| Notice {
        icon,
        warning: icon == Glyph::Warning,
        destructive: false,
        title: t(title).into(),
        text: text.into(),
    };
    let mut out = vec![];
    if let Some(r) = &d.repaired {
        let mut text = t(if r.system_changed {
            "repaired.kept"
        } else if r.rolled_back {
            "repaired.undone"
        } else {
            "repaired.done"
        })
        .to_string();
        if r.released_clusters > 0 {
            text = format!("{text} {}", t("repaired.freed"));
        }
        out.push(notice(Glyph::CircleCheck, "repaired.title", text));
    }
    if let Some(f) = &d.formatted {
        let size = block_size(f.cluster_size as f64);
        let text = tv("formatted.body", &[("a", f.fs.clone()), ("b", size)]);
        out.push(notice(Glyph::CircleCheck, "formatted.title", text));
    }
    let a = d.analysis.as_ref();
    if a.is_some_and(|a| a.bad_sectors) {
        let text = t("analysis.badBody").into();
        out.push(notice(Glyph::Warning, "analysis.badTitle", text));
    }
    if let Some(p) = a.and_then(|a| a.refused.as_ref()) {
        out.push(notice(
            Glyph::Warning,
            "analysis.refusedTitle",
            d.problem_text(p),
        ));
    }
    if a.is_some_and(|a| a.info.media == "solid") {
        let text = t("analysis.solidBody").into();
        out.push(notice(Glyph::Info, "analysis.solidTitle", text));
    }
    out
}

/// `path` quoted for the shell, because the path of an image may have spaces.
fn for_shell(path: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_/.-".contains(c);
    if path.chars().all(plain) {
        path.into()
    } else {
        format!("'{}'", path.replace('\'', r"'\''"))
    }
}

/// Summary of the whole queue, with a heading and what to do about it. `stop`
/// is the first file that cannot be copied, and why.
fn verdict(d: &Data, stop: Option<(usize, Obstacle)>) -> Note {
    let queue = &d.copy_queue;
    let there = d.copy_replaces().len();
    if stop.is_none() && there > 0 {
        let strong = match there {
            1 => t("copy.exists").to_string(),
            n => tv("copy.existMany", &[("n", num(n as f64))]),
        };
        let text = t(match there {
            1 => "copy.existsRest",
            _ => "copy.existManyRest",
        })
        .into();
        return note(Glyph::Warning, Tone::Plain, &strong, text);
    }
    if stop.is_none() && queue.iter().any(|f| f.problem.is_some()) {
        return Note::default(); // saying that it fits would hide what was not done
    }
    let Some((i, no)) = stop else {
        let (strong, text) = match queue.len() {
            0 => return Note::default(),
            1 => (t("copy.fits").to_string(), ""),
            2 => (t("copy.fitBoth").to_string(), t("copy.fitAllRest")),
            n => (
                tv("copy.fitAll", &[("n", num(n as f64))]),
                t("copy.fitAllRest"),
            ),
        };
        return note(Glyph::CircleCheck, Tone::Primary, &strong, text.into());
    };
    let (strong, text) = match (queue.len(), no) {
        (1, Obstacle::TooLarge) => (t("copy.tooLarge").into(), t("copy.tooLargeRest").into()),
        (_, Obstacle::NoSpace) if d.analysis.as_ref().is_some_and(|a| a.info.free_bytes == 0) => {
            (t("copy.noFit").into(), t("copy.noRoom").into())
        }
        (1, Obstacle::NoSpace) => {
            let info = d.analysis.as_ref().map(|a| &a.info);
            let (free, largest) = info.map_or((0, 0), |i| (i.free_bytes, i.largest_free));
            // gathering the free space is useless if all of it is not enough
            let (of, key) = match free < queue[0].size {
                true => (free, "copy.noFitFree"),
                false => (largest, "copy.noFitRest"),
            };
            (t("copy.noFit").into(), tv(key, &[("a", bytes(of as f64))]))
        }
        _ => {
            let key = match no {
                Obstacle::NoSpace => "stops.no_space",
                Obstacle::TooLarge => "stops.too_large",
                Obstacle::SameName => "stops.same_name",
                Obstacle::Folder => "stops.folder",
                Obstacle::BadName => "stops.bad_name",
            };
            (format!("{}:", in_a_line(&queue[i].name)), t(key).into())
        }
    };
    note(Glyph::CircleX, Tone::Destructive, &strong, text)
}

/// The names of these files, one per line. If there are many, only the first
/// ones.
fn names(files: &[&CopySource]) -> String {
    let shown = if files.len() > 5 { 4 } else { files.len() };
    let mut lines: Vec<_> = files[..shown].iter().map(|f| in_a_line(&f.name)).collect();
    if shown < files.len() {
        lines.push("…".into());
    }
    lines.join("\n")
}

/// A name with the length of a line of the panel at most, made of its start and
/// its end.
fn in_a_line(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    match chars.len() {
        0..=36 => name.into(),
        n => chars[..24]
            .iter()
            .chain(&['…'])
            .chain(&chars[n - 11..])
            .collect(),
    }
}

/// The gaps covered by map cell `cell`, as shown for the pointer. If there are
/// several, the one a click would choose.
fn gaps_at(d: &Data, cell: usize) -> String {
    let Some(a) = &d.analysis else {
        return String::new();
    };
    let within = clusters_of(cell, a.map.as_ref().map_or(1, |m| m.per));
    let gaps = gaps_for(&a.gaps, d.copy_clusters(), within);
    let smallest = gaps.iter().map(|g| g.len).min().unwrap_or(0);
    let size = bytes((smallest * a.info.cluster_size) as f64);
    match gaps.len() {
        0 => String::new(),
        1 => tv("copy.gapOf", &[("a", size)]),
        n => tv("copy.gapsHere", &[("n", num(n as f64)), ("a", size)]),
    }
}

/// The folders to copy to, with the root first. Each one appears once, because
/// a damaged volume can hold two with the same name.
fn folders(d: &Data) -> Vec<String> {
    let mut all = d.analysis.as_ref().map_or(vec![], |a| a.folders.clone());
    all.retain(|f| f != "/");
    all.sort();
    all.dedup();
    all.sort_by_cached_key(|f| sort_key(f));
    all.insert(0, "/".into());
    all
}

/// Dictionary order: signs, figures and letters. Case and accents count only
/// when everything else is equal, but ñ goes after n.
/// shortcut: the order of our two languages; icu_collator if others need theirs.
fn sort_key(s: &str) -> (Vec<(bool, char)>, String) {
    let nfd = DecomposingNormalizerBorrowed::new_nfd();
    let whole = nfd.normalize(s).to_lowercase();
    let accent = |c: &char| ('\u{300}'..'\u{370}').contains(c) && *c != '\u{303}';
    let letter = |c: char| c.is_alphanumeric() || c == '\u{303}';
    let plain = whole.chars().filter(|c| !accent(c));
    let signs = |c| if c == '_' { ' ' } else { c };
    (plain.map(|c| (letter(c), signs(c))).collect(), whole)
}

/// The cluster sizes of the file system chosen.
fn units(d: &Data) -> &[FormatSize] {
    d.format_sizes(d.format_fs).map_or(&[], |s| &s.sizes)
}

fn why_not(fs: FormatFs, s: &FormatSize) -> &'static str {
    t(match &*s.reason {
        "unit" if fs == FormatFs::Fat32 && s.unit > 65536 => "format.why.fat32",
        "unit" if fs == FormatFs::Ntfs && s.unit > 65536 => "format.why.ntfs",
        "unit" => "format.why.sector",
        "too_big" => "format.why.tooBig",
        _ => "format.why.tooSmall",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folders_are_in_the_order_of_a_dictionary_not_of_their_codes() {
        // in the same order as localeCompare in Spanish
        let want = [
            "/20",
            "/3",
            "/a_b",
            "/a-b",
            "/a/z",
            "/canto",
            "/cañón",
            "/exito",
            "/Éxito/1",
            "/Fotos",
            "/fotos 2024",
            "/Musica",
            "/nube",
            "/Ñandú",
            "/ROMs",
            "/zeta",
        ];
        let mut got = want;
        got.sort();
        assert_ne!(got, want);
        got.sort_by_cached_key(|f| sort_key(f));
        assert_eq!(got, want);
    }

    #[test]
    fn a_path_goes_to_the_shell_as_one_word() {
        assert_eq!(for_shell("/dev/sdb1"), "/dev/sdb1");
        assert_eq!(for_shell("/tmp/it's mine.img"), r"'/tmp/it'\''s mine.img'");
    }
}
