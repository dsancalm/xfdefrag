// SPDX-License-Identifier: MIT
//! The whole app without the system. It runs the flow and the window through
//! the interface they use, System. Each engine run is a list of events, and
//! time moves when the test says so.

use i_slint_backend_testing::{init_no_event_loop, mock_elapsed_time, ElementQuery};
use serde_json::{json, Value};
use slint::{ComponentHandle, LogicalSize};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::{poll_fn, Future};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::flow::{App, Drive, Identity, Released, RunEnd, System};
use crate::map::MapPanel;
use crate::view::View;
use crate::{AppWindow, State};

pub type Later<T> = Pin<Box<dyn Future<Output = T>>>;
/// The engine's part in a run, that is, its events and its exit code, or why it
/// could not start.
pub type Run = Rc<dyn Fn(&[String], &mut dyn FnMut(Value)) -> Result<i32, String>>;

/// An answer that is available at once.
pub fn now<T: 'static>(v: T) -> Later<T> {
    Box::pin(async move { v })
}

/// An answer that the test gives when it chooses.
pub fn later<T: 'static>() -> (async_channel::Sender<T>, Later<T>) {
    let (tx, rx) = async_channel::bounded(1);
    (tx, Box::pin(async move { rx.recv().await.unwrap() }))
}

/// A replaceable part of the system.
type Part<A, T> = RefCell<Rc<dyn Fn(A) -> Later<T>>>;
fn part<A: 'static, T: 'static>(f: impl Fn(A) -> T + 'static) -> Part<A, T> {
    RefCell::new(Rc::new(move |a| now(f(a))))
}

pub struct Fake {
    tasks: RefCell<Vec<Later<()>>>,
    pub clock: Cell<f64>,
    pub engine: RefCell<Run>,
    pub list: Part<bool, Result<Vec<Drive>, String>>,
    pub open: Part<(), Result<(), String>>,
    pub held: Cell<bool>,
    /// the drive that now has the name of the one chosen
    pub plugged: RefCell<Identity>,
    pub release: Part<(), Result<(), String>>,
    pub pick: Part<(), Result<Vec<String>, String>>,
    pub state: Cell<Released>,
    pub sizes: RefCell<HashMap<String, u64>>,
    /// Time needed to find out the size of a file.
    pub measure: Part<(), ()>,
    /// The image no longer exists.
    pub gone: Cell<bool>,
    pub quits: Cell<u32>,
    /// how many times the engine was asked to stop at once
    pub stops: Cell<u32>,
    /// how many times it was asked to stop after the file it was moving
    pub gentle_stops: Cell<u32>,
    /// the name included in the last question about a drive
    pub asked_for: RefCell<String>,
}

impl System for Fake {
    fn spawn(&self, f: impl Future<Output = ()> + 'static) {
        self.tasks.borrow_mut().push(Box::pin(f));
    }
    fn now(&self) -> f64 {
        self.clock.get()
    }
    async fn sleep(&self, secs: f64) {
        let end = self.now() + secs;
        poll_fn(|_| match self.now() < end {
            true => Poll::Pending,
            false => Poll::Ready(()),
        })
        .await
    }
    async fn list_drives(&self, all: bool) -> Result<Vec<Drive>, String> {
        let answer = (self.list.borrow().clone())(all);
        answer.await
    }
    async fn open_drive(&self, _: &str, name: &str) -> Result<Identity, String> {
        *self.asked_for.borrow_mut() = name.into();
        let answer = (self.open.borrow().clone())(());
        self.held.set(false);
        answer.await?;
        self.held.set(true);
        Ok(self.plugged.borrow().clone())
    }
    async fn holds(&self, _: &str) -> bool {
        self.held.get()
    }
    fn drive_state(&self, _: &str) -> Released {
        self.state.get()
    }
    async fn release_drive(&self, _: &str, _: bool) -> Result<(), String> {
        self.held.set(false);
        let answer = (self.release.borrow().clone())(());
        answer.await
    }
    async fn run_engine(
        &self,
        args: Vec<String>,
        _: &str,
        _: bool,
        on_event: &mut dyn FnMut(Value),
    ) -> Result<RunEnd, String> {
        let run = self.engine.borrow().clone();
        // the answer is never immediate, because the real one runs on another
        // thread
        let mut asked = false;
        poll_fn(|_| match std::mem::replace(&mut asked, true) {
            true => Poll::Ready(()),
            false => Poll::Pending,
        })
        .await;
        let exit = run(&args, on_event)?;
        on_event(json!({ "event": "done", "exit": exit }));
        Ok(RunEnd {
            exit,
            log: String::new(),
            done: true,
        })
    }
    fn stop_engine(&self) {
        self.stops.set(self.stops.get() + 1);
    }
    fn stop_after_file(&self) {
        self.gentle_stops.set(self.gentle_stops.get() + 1);
    }
    async fn file_size(&self, path: &str, _: Option<&str>) -> Result<u64, String> {
        let measured = (self.measure.borrow().clone())(());
        measured.await;
        Ok(self.sizes.borrow().get(path).copied().unwrap_or(1))
    }
    async fn is_device(&self, _: &str) -> bool {
        false
    }
    async fn on_fat_volume(&self, _: &str) -> Result<bool, String> {
        match self.gone.get() {
            true => Err("no_such_file".into()),
            false => Ok(false),
        }
    }
    async fn pick_files(&self, _: bool) -> Result<Vec<String>, String> {
        let answer = (self.pick.borrow().clone())(());
        answer.await
    }
    fn quit(&self) {
        self.quits.set(self.quits.get() + 1);
    }
}

/// A volume of 10 clusters of 1000 bytes, with 5 in use followed by 5 free.
pub fn check(_: &[String], send: &mut dyn FnMut(Value)) -> Result<i32, String> {
    send(
        json!({ "event": "info", "fs": "exFAT", "label": "USB", "cluster_size": 1000,
        "total_bytes": 10_000, "free_bytes": 5000, "files": 1, "folders": 0,
        "free_pieces": 1, "largest_free": 5000 }),
    );
    send(
        json!({ "event": "fragmentation", "files": 0, "folders": 0, "bytes": 0,
        "pieces": 0, "listed": 0 }),
    );
    send(json!({ "event": "map", "per": 1, "cluster_size": 1000, "cells": "1111100000" }));
    send(json!({ "event": "gaps", "runs": [7, 5] }));
    Ok(0)
}

pub fn usb() -> Drive {
    Drive {
        device: "/dev/sdb1".into(),
        fs: "exFAT".into(),
        label: "USB".into(),
        mounted_at: String::new(),
        size: 1,
        removable: true,
        media_removable: true,
        image: false,
    }
}

pub struct Bench {
    pub app: Rc<App<Fake>>,
    pub win: AppWindow,
    pub map: MapPanel,
}

impl Bench {
    /// The app with the image of `check` chosen and read.
    pub fn new() -> Rc<Self> {
        let b = Self::unopened();
        b.open_image("usb.img");
        b
    }

    /// The app as it starts, with the list of drives.
    pub fn unopened() -> Rc<Self> {
        thread_local!(static READY: () = init_no_event_loop());
        READY.with(|_| {});
        let app = App::new(Fake {
            held: Cell::new(false),
            tasks: RefCell::default(),
            clock: Cell::new(100.0),
            engine: RefCell::new(Rc::new(check)),
            list: part(|_| Ok(vec![])),
            open: part(|_| Ok(())),
            plugged: RefCell::default(),
            release: part(|_| Ok(())),
            pick: part(|_| Ok(vec![])),
            state: Cell::new(Released::None),
            sizes: RefCell::default(),
            measure: part(|_| ()),
            gone: Cell::new(false),
            quits: Cell::new(0),
            stops: Cell::new(0),
            gentle_stops: Cell::new(0),
            asked_for: RefCell::default(),
        });
        let win = AppWindow::new().unwrap();
        // tall enough to show everything, because what is scrolled out of view
        // is not reported
        win.window().set_size(LogicalSize::new(1400.0, 4000.0));
        win.show().unwrap();
        let map = MapPanel::new(&win);
        View::new(app.clone(), &win, map.clone());
        let b = Rc::new(Self { app, win, map });
        b.settle();
        b
    }

    pub fn sys(&self) -> &Fake {
        &self.app.sys
    }

    pub fn engine(
        &self,
        f: impl Fn(&[String], &mut dyn FnMut(Value)) -> Result<i32, String> + 'static,
    ) {
        *self.sys().engine.borrow_mut() = Rc::new(f);
    }

    /// Lets everything in progress go on until it waits for something else.
    pub fn settle(&self) {
        let mut cx = Context::from_waker(Waker::noop());
        for _ in 0..30 {
            for mut task in self.sys().tasks.take() {
                if task.as_mut().poll(&mut cx).is_pending() {
                    self.sys().tasks.borrow_mut().push(task);
                }
            }
        }
    }

    pub fn advance(&self, secs: f64) {
        self.sys().clock.set(self.sys().clock.get() + secs);
        self.settle();
    }

    /// Starts an action and lets it go on as far as it can.
    pub fn go<F: Future<Output = ()> + 'static>(&self, f: impl FnOnce(Rc<App<Fake>>) -> F) {
        self.sys().spawn(f(self.app.clone()));
        self.settle();
    }

    pub fn open_image(&self, path: &str) {
        self.choose(Drive {
            device: path.into(),
            fs: String::new(),
            label: String::new(),
            image: true,
            ..usb()
        });
        let d = self.app.data();
        assert!(d.analysis.is_some(), "{:?}", d.problem);
    }

    pub fn choose(&self, drive: Drive) {
        self.go(|a| async move { a.choose(drive).await });
        assert!(!self.app.data().busy);
    }

    /// The text of the window, as a screen reader finds it.
    pub fn screen(&self) -> String {
        self.settle();
        // does what the event loop would do: the dialogs open, or fade out and
        // then disappear
        for _ in 0..2 {
            mock_elapsed_time(Duration::from_millis(500));
        }
        let all = ElementQuery::from_root(&self.win).match_descendants();
        let mut said: Vec<String> = vec![];
        for e in all.find_all() {
            for s in [e.accessible_label(), e.accessible_value()] {
                said.extend(s.map(|s| s.to_string()).filter(|s| !s.is_empty()));
            }
        }
        let words = said.join(" ");
        words.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The value of a row of the table of figures.
    pub fn figure(&self, label: &str) -> String {
        use slint::Model;
        self.settle();
        let rows = self.win.global::<State>().get_figures();
        let row = rows.iter().find(|r| r.label == label);
        row.map(|r| r.value.to_string()).unwrap_or_default()
    }
}

#[track_caller]
pub fn says(screen: &str, text: &str) {
    assert!(screen.contains(text), "«{text}» is not in: {screen}");
}

#[track_caller]
pub fn never_says(screen: &str, text: &str) {
    assert!(!screen.contains(text), "«{text}» is in: {screen}");
}
