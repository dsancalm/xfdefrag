// SPDX-License-Identifier: MIT
//! Tests of the window's state and screens, through the same interface the app
//! uses (testing.rs). With XFD_IMAGE (a rust/eq/mkimg.py image) they also use
//! the real engine.

use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
use serde_json::{json, Value};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Model};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use crate::flow::{Drive, Identity, Problem, Released};
use crate::testing::{check, later, never_says, now, says, usb, Bench};
use crate::{Act, DriveKind, Screen, State};

type Send<'a> = &'a mut dyn FnMut(Value);

fn error(code: &str) -> Value {
    json!({ "event": "error", "code": code, "message": "" })
}
fn warning(code: &str) -> Value {
    json!({ "event": "warning", "code": code, "message": "" })
}
fn progress(bytes_copied: u64, elapsed: f64) -> Value {
    json!({ "event": "progress", "phase": "copy", "bytes_copied": bytes_copied,
        "bytes_total": 0, "elapsed": elapsed, "stopping": false, "cells": "1111100000" })
}
/// `e` plus the fields of `more`.
fn with(mut e: Value, more: Value) -> Value {
    let more = more.as_object().unwrap().clone();
    e.as_object_mut().unwrap().extend(more);
    e
}

/// Copies files of these sizes; `run` is the engine's part.
fn copy(b: &Rc<Bench>, files: &[(&str, u64)], run: impl Fn(Send) -> Result<i32, String> + 'static) {
    let mut paths = vec![];
    for (path, size) in files {
        b.sys().sizes.borrow_mut().insert(path.to_string(), *size);
        paths.push(path.to_string());
    }
    *b.sys().pick.borrow_mut() = Rc::new(move |_| now(Ok(paths.clone())));
    b.app.open_copy();
    b.go(|a| async move { a.pick_copy_sources().await });
    b.engine(move |args, send| match &*args[0] {
        "copy" => run(send),
        _ => check(args, send),
    });
    b.go(|a| async move { a.copy().await });
}

/// Plans and defragments (`bytes` to move); `run` is the engine's part.
fn defragment(
    b: &Rc<Bench>,
    bytes: u64,
    run: impl Fn(&[String], Send) -> Result<i32, String> + 'static,
) {
    b.engine(move |args, send| {
        check(args, send)?;
        send(
            json!({ "event": "plan", "nothing_to_do": false, "consolidate": false,
            "defragment": 1, "mark_contiguous": 0 }),
        );
        send(
            json!({ "event": "result", "steps": 1, "marked_contiguous": 3, "failed": 0,
            "defragmented": 1, "packed": 0, "bytes_copied": bytes }),
        );
        Ok(0)
    });
    b.go(|a| async move { a.make_plan().await });
    b.engine(run);
    b.go(|a| async move { a.defragment().await });
}
fn moved() -> Value {
    json!({ "event": "result", "steps": 1, "marked_contiguous": 0, "failed": 0,
        "defragmented": 1, "packed": 0, "bytes_copied": 1000, "elapsed": 5 })
}

fn code(p: &Option<crate::flow::Problem>) -> &str {
    p.as_ref().map_or("", |p| &p.code)
}
fn labels(b: &Bench) -> Vec<String> {
    b.app
        .data()
        .drives
        .iter()
        .map(|d| d.label.clone())
        .collect()
}
fn back(b: &Bench) {
    b.go(|a| async move { a.back_to_drives().await });
}
fn refresh(b: &Bench) {
    b.go(|a| async move { a.refresh().await });
}
fn toggle_all(b: &Bench, v: bool) {
    b.go(move |a| async move { a.toggle_all(v).await });
}
/// From now on the system finds these drives.
fn lists(b: &Bench, drives: Vec<Drive>) {
    *b.sys().list.borrow_mut() = Rc::new(move |_| now(Ok(drives.clone())));
}
fn list_fails(b: &Bench) {
    *b.sys().list.borrow_mut() = Rc::new(|_| now(Err("no_udisks".into())));
}
fn never_mounts(b: &Bench) {
    *b.sys().release.borrow_mut() = Rc::new(|_| now(Err("remount_failed: no".into())));
}

#[test]
fn the_files_a_stopped_queue_did_not_copy_are_still_in_it() {
    let b = Bench::new();
    let (app, n) = (b.app.clone(), Cell::new(0));
    copy(
        &b,
        &[("/a", 2000), ("/b", 1000), ("/c", 500)],
        move |send| {
            if n.replace(n.get() + 1) == 0 {
                return Ok(0);
            }
            app.stop();
            send(error("gap_taken"));
            Ok(1)
        },
    );
    let d = b.app.data();
    let left: Vec<_> = d.copy_queue.iter().map(|f| &*f.path).collect();
    assert_eq!(left, ["/b", "/c"]);
}

#[test]
fn the_speed_is_never_below_zero_whatever_happened_to_the_file_before() {
    let b = Bench::new();
    let speeds = Rc::new(RefCell::new(vec![]));
    let (app, n, seen) = (b.app.clone(), Cell::new(0), speeds.clone());
    copy(&b, &[("/a", 2000), ("/b", 1000)], move |send| {
        let first = n.replace(n.get() + 1) == 0;
        send(if first {
            progress(2000, 0.0)
        } else {
            progress(0, 1.0)
        });
        seen.borrow_mut().push(app.data().speed);
        if !first {
            return Ok(0);
        }
        send(error("source_io"));
        Ok(1)
    });
    assert_eq!(speeds.borrow().len(), 2);
    assert!(speeds.borrow().iter().all(|v| *v >= 0.0), "{speeds:?}");
}

#[test]
fn a_format_is_never_sent_twice_by_then_the_name_may_be_another_drive() {
    let b = Bench::new();
    let sent = Rc::new(RefCell::new(vec![]));
    let s = sent.clone();
    b.engine(move |args, send| {
        s.borrow_mut().push(args[0].clone());
        if args[1] == "-y" {
            return Err("not_open".into());
        }
        check(args, send)
    });
    b.choose(usb());
    sent.borrow_mut().clear();
    b.go(|a| async move { a.format().await });
    assert_eq!(*sent.borrow(), ["format"]);
    assert_eq!(code(&b.app.data().format_problem), "not_open");
}

#[test]
fn a_format_that_fails_half_way_does_not_go_back_to_the_files_it_erased() {
    let b = Bench::new();
    b.sys().state.set(Released::Kept);
    b.engine(|args, send| {
        if args[1] == "-n" {
            return Ok(0);
        }
        send(json!({ "event": "format", "fs": "exFAT", "label": "", "cluster_size": 1000 }));
        send(error("io"));
        Ok(2)
    });
    b.go(|a| async move { a.open_format().await });
    b.go(|a| async move { a.format().await });
    assert_eq!(b.app.data().screen, Screen::Format);
    assert_eq!(code(&b.app.data().format_problem), "io");
    assert!(b.app.data().analysis.is_none());
    let said = b.screen();
    says(&said, "puede haberse perdido");
    never_says(&said, "No se escribe nada");
    never_says(&said, "Vuelve a analizarla");
}

// After plugging the drive in again, every retry said that it did not answer.
// It also said that nothing had been written when half of it was already
// erased.
#[test]
fn a_format_cut_off_can_be_done_again_on_the_same_drive() {
    let b = Bench::new();
    let went = Rc::new(Cell::new(false));
    let gone = went.clone();
    b.engine(move |args, send| {
        if args[0] != "format" || args[1] == "-n" {
            return check(args, send);
        }
        if gone.get() {
            return Err("not_open".into());
        }
        send(json!({ "event": "format", "fs": "exFAT", "label": "", "cluster_size": 1000 }));
        send(error("io"));
        Ok(2)
    });
    b.choose(usb());
    b.go(|a| async move { a.open_format().await });
    b.go(|a| async move { a.format().await });
    went.set(true);
    b.sys().held.set(false); // its descriptor no longer works
    let asked = Rc::new(Cell::new(0));
    let n = asked.clone();
    *b.sys().open.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Err("not_found".into()))
    });
    b.go(|a| async move { a.format().await });
    assert_eq!(asked.get(), 1, "it asks the system for it");
    says(&b.screen(), "puede haberse perdido");
    // it is the same drive, so now it can
    *b.sys().open.borrow_mut() = Rc::new(|_| now(Ok(())));
    b.engine(|args, send| {
        if args[0] == "format" {
            send(json!({ "event": "format", "fs": "exFAT", "label": "", "cluster_size": 1000 }));
            return Ok(0);
        }
        check(args, send)
    });
    b.go(|a| async move { a.format().await });
    assert_eq!(b.app.data().screen, Screen::Analysis);
    assert!(!b.app.data().format_half);
}

#[test]
fn a_file_dialog_left_open_does_not_take_the_user_out_of_the_work_begun_meanwhile() {
    let b = Bench::new();
    let (choose, dialog) = later();
    let (asked, dialog) = (Rc::new(Cell::new(0)), RefCell::new(Some(dialog)));
    let n = asked.clone();
    *b.sys().pick.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        dialog.take().unwrap()
    });
    back(&b);
    b.go(|a| async move { a.open_image().await });
    b.go(|a| async move { a.open_image().await });
    assert_eq!(asked.get(), 1);
    b.open_image("usb.img");
    choose.try_send(Ok(vec!["/other.img".to_string()])).unwrap();
    b.settle();
    let d = b.app.data();
    assert_eq!(d.screen, Screen::Analysis);
    assert_eq!(d.drive.as_ref().unwrap().device, "usb.img");
}

#[test]
fn going_back_shows_the_list_at_once_and_reads_it_when_the_drive_is_mounted_again() {
    let b = Bench::new();
    refresh(&b); // already read once, as in real use
    b.choose(usb());
    let did = Rc::new(RefCell::new(vec![]));
    let (mounted, release) = later();
    let (release, d) = (RefCell::new(Some(release)), did.clone());
    *b.sys().release.borrow_mut() = Rc::new(move |_| release.take().unwrap());
    *b.sys().list.borrow_mut() = Rc::new(move |_| {
        d.borrow_mut().push("listed");
        now(Ok(vec![]))
    });
    back(&b);
    assert_eq!(b.app.data().screen, Screen::Drives);
    says(&b.screen(), "Buscando unidades");
    b.advance(0.02);
    did.borrow_mut().push("mounted");
    mounted.try_send(Ok(())).unwrap();
    b.settle();
    assert_eq!(*did.borrow(), ["mounted", "listed"]);
}

#[test]
fn a_drive_plugged_in_shows_up_by_itself_and_one_pulled_out_goes() {
    let b = Bench::new();
    let fotos = Drive {
        device: "/dev/sdc1".into(),
        label: "FOTOS".into(),
        ..usb()
    };
    let plugged = Rc::new(RefCell::new(vec![usb()]));
    let asked = Rc::new(Cell::new(0));
    let (n, now_in) = (asked.clone(), plugged.clone());
    *b.sys().list.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(now_in.borrow().clone()))
    });
    back(&b); // the screen keeps looking while it is visible
    assert_eq!(labels(&b), ["USB"]);
    let spoken = || b.win.global::<State>().get_drives_spoken().to_string();
    assert!(spoken().starts_with("USB, "), "{}", spoken());
    *plugged.borrow_mut() = vec![usb(), fotos];
    b.advance(2.999);
    assert_eq!(asked.get(), 1);
    b.advance(0.001);
    assert_eq!(labels(&b), ["USB", "FOTOS"]);
    // a screen reader hears what has changed, not the whole list again
    assert!(spoken().starts_with("Conectada: FOTOS"), "{}", spoken());
    plugged.borrow_mut().clear();
    b.advance(3.0);
    assert!(spoken().starts_with("Desconectada: USB"), "{}", spoken());
    says(&b.screen(), "No hay ninguna unidad");
    // outside the list a drive is being worked on, so nothing looks for others
    b.choose(usb());
    b.advance(30.0);
    assert_eq!(asked.get(), 3);
}

#[test]
fn a_search_that_takes_long_is_waited_for_not_piled_up() {
    let b = Bench::new();
    let asked = Rc::new(Cell::new(0));
    let answer = Rc::new(RefCell::new(None));
    let (n, tell) = (asked.clone(), answer.clone());
    *b.sys().list.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        let (tx, wait) = later();
        *tell.borrow_mut() = Some(tx);
        wait
    });
    let answer = |drives| {
        answer.take().unwrap().try_send(Ok(drives)).unwrap();
        b.settle();
    };
    back(&b);
    b.advance(30.0);
    assert_eq!(asked.get(), 1);
    answer(vec![usb()]);
    // the user left while a search was under way, and that search is the last
    // one
    b.advance(3.0);
    assert_eq!(asked.get(), 2);
    b.choose(usb());
    answer(vec![]);
    b.advance(30.0);
    assert_eq!(asked.get(), 2);
}

#[test]
fn looking_again_hides_nothing_on_the_screen_udisks2_back_the_drives_are_back() {
    let b = Bench::new();
    lists(&b, vec![usb()]);
    back(&b);
    let ask = || {
        let (answer, wait) = later();
        let wait = RefCell::new(Some(wait));
        *b.sys().list.borrow_mut() = Rc::new(move |_| wait.take().unwrap());
        refresh(&b);
        answer
    };
    let answer = ask();
    let during = b.screen();
    says(&during, "USB");
    says(&during, "Escaneando");
    never_says(&during, "Buscando unidades");
    answer.try_send(Err("no_udisks".into())).unwrap();
    b.settle();
    let answer = ask();
    // the reason stays until there is something else to say
    says(&b.screen(), "No se pueden buscar unidades");
    answer.try_send(Ok(vec![usb()])).unwrap();
    let said = b.screen();
    says(&said, "USB");
    never_says(&said, "No se pueden buscar");
}

#[test]
fn a_drive_that_the_system_does_not_mount_again_is_said_not_left_to_be_found_out() {
    let b = Bench::new();
    never_mounts(&b);
    lists(&b, vec![usb()]);
    b.choose(usb());
    let said = format!("No se pudo volver a montar {}", b.app.data().drive_name());
    back(&b);
    says(&b.screen(), &said);
    // the notice stays until it is no longer true, not just until the next look
    refresh(&b);
    says(&b.screen(), &said);
    list_fails(&b);
    refresh(&b);
    says(&b.screen(), &said);
    let mounted = Drive {
        mounted_at: "/media/USB".into(),
        ..usb()
    };
    lists(&b, vec![mounted]);
    refresh(&b);
    never_says(&b.screen(), &said);
    // once unplugged, there is nothing to mount
    lists(&b, vec![]);
    b.choose(usb());
    back(&b);
    never_says(&b.screen(), &said);
}

#[test]
fn a_drive_left_unmounted_is_still_said_after_hiding_internal_disks_or_using_another_drive() {
    let b = Bench::new();
    let inside = Drive {
        device: "/dev/sda3".into(),
        label: "DATOS".into(),
        removable: false,
        ..usb()
    };
    let both = vec![inside.clone(), usb()];
    *b.sys().list.borrow_mut() =
        Rc::new(move |all| now(Ok(if all { both.clone() } else { vec![usb()] })));
    never_mounts(&b);
    toggle_all(&b, true);
    b.choose(inside.clone());
    let said = format!("No se pudo volver a montar {}", b.app.data().drive_name());
    back(&b);
    says(&b.screen(), &said);
    toggle_all(&b, false);
    says(&b.screen(), &said);
    b.choose(usb());
    let (mounted, release) = later();
    let release = RefCell::new(Some(release));
    *b.sys().release.borrow_mut() = Rc::new(move |_| release.take().unwrap());
    back(&b);
    // not above a list that has not been read yet, because it may be mounted by
    // now
    never_says(&b.screen(), &said);
    mounted.try_send(Ok(())).unwrap();
    says(&b.screen(), &said);
    *b.sys().release.borrow_mut() = Rc::new(|_| now(Ok(())));
    b.choose(inside);
    back(&b);
    toggle_all(&b, true);
    never_says(&b.screen(), &said);
}

#[test]
fn a_look_under_way_does_not_undo_what_the_switch_asked_for() {
    let b = Bench::new();
    let (first, look) = later();
    let look = RefCell::new(Some(look));
    *b.sys().list.borrow_mut() = Rc::new(move |_| look.take().unwrap());
    refresh(&b);
    let inside = Drive {
        device: "/dev/sda3".into(),
        removable: false,
        ..usb()
    };
    lists(&b, vec![usb(), inside]);
    toggle_all(&b, true);
    first.try_send(Ok(vec![usb()])).unwrap();
    b.settle();
    assert_eq!(b.app.data().drives.len(), 2);
}

#[test]
fn a_password_not_given_goes_back_to_the_list_a_system_that_refuses_says_why() {
    let b = Bench::new();
    *b.sys().open.borrow_mut() = Rc::new(|_| now(Err("cancelled".into())));
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Drives);
    *b.sys().open.borrow_mut() = Rc::new(|_| now(Err("permission".into())));
    b.choose(usb());
    let said = b.screen();
    says(&said, "no da permiso para abrir");
    // erasing everything fixes nothing here
    never_says(&said, "Formatear");
}

/// The engine reads until it is asked to stop. `during` runs while it reads.
fn reads_until_stopped(b: &Rc<Bench>, during: impl Fn(&Bench) + 'static) {
    let me = b.clone();
    b.engine(move |_, _| {
        let before = me.sys().stops.get();
        during(&me);
        assert_eq!(me.sys().stops.get(), before + 1, "asked to stop once");
        Ok(3)
    });
}

// A large drive takes minutes to read. The user must be able to go back without
// closing the app. The drive was unmounted to read it, so it has to be mounted
// again, and an interrupted reading is not a problem of the drive.
#[test]
fn a_reading_cancelled_goes_back_to_the_list_and_the_drive_is_mounted_again() {
    let b = Bench::unopened();
    lists(&b, vec![usb()]);
    let released = Rc::new(Cell::new(0));
    let n = released.clone();
    *b.sys().release.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(()))
    });
    // the first reading, and then «Analizar otra vez»
    for (again, times) in [(false, 1), (true, 2)] {
        if again {
            b.engine(check);
            b.choose(usb());
        }
        reads_until_stopped(&b, |b| {
            b.app.cancel_reading();
            b.app.cancel_reading(); // a double click
            assert!(b.app.data().cancelling);
        });
        b.go(move |a| async move {
            match again {
                true => a.analyze().await,
                false => a.choose(usb()).await,
            }
        });
        let d = b.app.data();
        assert_eq!(
            (d.screen, d.busy, d.cancelling),
            (Screen::Drives, false, false)
        );
        assert!(d.drive.is_none() && d.problem.is_none() && d.not_mounted.is_none());
        assert_eq!(released.get(), times);
        drop(d);
        assert_eq!(labels(&b), ["USB"]);
    }
}

// While the previous drive was still being mounted, the app asked for the
// password after Cancel and unmounted the drive.
#[test]
fn a_reading_cancelled_before_the_drive_is_opened_does_not_open_it() {
    let b = Bench::unopened();
    b.choose(usb());
    let (mounted, letting) = later();
    let letting = RefCell::new(Some(letting));
    *b.sys().release.borrow_mut() = Rc::new(move |_| letting.take().unwrap_or_else(|| now(Ok(()))));
    b.go(|a| async move { a.back_to_drives().await });
    let opened = Rc::new(Cell::new(false));
    let was = opened.clone();
    *b.sys().open.borrow_mut() = Rc::new(move |_| {
        was.set(true);
        now(Ok(()))
    });
    b.go(|a| async move { a.choose(usb()).await });
    assert!(b.app.data().busy);
    b.app.cancel_reading();
    mounted.try_send(Ok(())).unwrap();
    b.settle();
    assert!(!opened.get());
    let d = b.app.data();
    assert_eq!((d.screen, d.busy), (Screen::Drives, false));
    assert!(d.drive.is_none() && d.problem.is_none());
}

// If the drive was unplugged and plugged in again during the cancellation, the
// app asked for the password.
#[test]
fn a_reading_cancelled_as_the_drive_goes_does_not_open_it_again() {
    let b = Bench::new();
    let opened = Rc::new(Cell::new(false));
    let was = opened.clone();
    *b.sys().open.borrow_mut() = Rc::new(move |_| {
        was.set(true);
        now(Ok(()))
    });
    let me = b.clone();
    b.engine(move |_, _| {
        me.app.cancel_reading();
        Err("not_open".into())
    });
    b.go(|a| async move { a.make_plan().await });
    assert!(!opened.get());
    assert_eq!(b.app.data().screen, Screen::Analysis);
    assert!(b.app.data().problem.is_none());
}

// The way out of a long reading must be visible, next to the elapsed time.
#[test]
fn a_drive_being_read_can_be_cancelled_from_the_window() {
    let b = Bench::new();
    let seen = Rc::new(Cell::new(false));
    let was = seen.clone();
    reads_until_stopped(&b, move |b| {
        b.sys().clock.set(107.0);
        b.app.set(|_| {});
        let s = b.win.global::<State>();
        assert_eq!(s.get_go_label(), "Cancelar");
        assert!(s.get_go_enabled() && s.get_back_enabled());
        says(&b.screen(), "0:07");
        b.win.global::<Act>().invoke_go();
        was.set(b.app.data().cancelling);
    });
    b.go(|a| async move { a.make_plan().await });
    assert!(seen.get());
    assert_eq!(b.app.data().screen, Screen::Analysis);
}

// In a narrow window the row did not say where the file is.
#[test]
fn a_drive_not_mounted_says_so_also_where_there_is_little_room() {
    let b = Bench::unopened();
    lists(&b, vec![usb()]);
    refresh(&b);
    let row = b.win.global::<State>().get_drives().row_data(0).unwrap();
    assert_eq!(row.place_short, crate::i18n::t("drives.notMounted"));
}

#[test]
fn an_external_hard_disk_is_not_drawn_as_a_usb_stick() {
    let b = Bench::new();
    let disk = Drive {
        media_removable: false,
        device: "/dev/sdc1".into(),
        ..usb()
    };
    lists(&b, vec![usb(), disk]);
    back(&b);
    let rows = b.win.global::<State>().get_drives();
    let kinds: Vec<_> = rows.iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [DriveKind::Usb, DriveKind::Disk]);
}

#[test]
fn a_plan_cancelled_goes_back_to_the_analysis_as_it_was() {
    let b = Bench::new();
    reads_until_stopped(&b, |b| {
        assert_eq!(b.app.data().reading_since, Some(100.0));
        b.app.cancel_reading();
    });
    b.go(|a| async move { a.make_plan().await });
    let d = b.app.data();
    assert_eq!(
        (d.screen, d.busy, d.reading_since),
        (Screen::Analysis, false, None)
    );
    assert!(d.analysis.is_some() && d.plan.is_none() && d.problem.is_none());
    drop(d);
    // there is nothing to cancel now, and the next run must not be stopped
    b.app.cancel_reading();
    assert_eq!(b.sys().stops.get(), 1);
}

// «Leyendo la unidad» is not true while the password window waits, and the
// minutes the user takes to answer do not count as reading time.
#[test]
fn while_the_system_asks_for_permission_nothing_is_said_to_be_read() {
    let b = Bench::unopened();
    let (answer, open) = later();
    let open = RefCell::new(Some(open));
    *b.sys().open.borrow_mut() = Rc::new(move |_| open.take().unwrap());
    b.go(|a| async move { a.choose(usb()).await });
    {
        let d = b.app.data();
        assert_eq!((d.busy, d.opening, d.reading_since), (true, true, None));
    }
    says(&b.screen(), "Abriendo la unidad");
    // the password window has its own Cancel
    assert!(!b.win.global::<State>().get_go_enabled());
    assert_eq!(*b.sys().asked_for.borrow(), "USB");
    b.advance(60.0);
    let (app, seen) = (b.app.clone(), Rc::new(Cell::new((true, None))));
    let s = seen.clone();
    b.engine(move |args, send| {
        s.set((app.data().opening, app.data().reading_since));
        check(args, send)
    });
    answer.try_send(Ok(())).unwrap();
    b.settle();
    assert_eq!(seen.get(), (false, Some(160.0)));
    // the drive is already open, so reading it again asks for nothing
    let (answer, open) = later();
    let open = RefCell::new(Some(open));
    *b.sys().open.borrow_mut() = Rc::new(move |_| open.take().unwrap());
    b.go(|a| async move { a.analyze().await });
    assert!(!b.app.data().opening);
    answer.try_send(Ok(())).unwrap();
    b.settle();
}

// A run interrupted by closing says nothing about the drive, and an error would
// flash by while the window closes.
#[test]
fn closing_while_it_reads_shows_no_error() {
    let b = Bench::new();
    let close = |b: &Bench| b.go(|a| async move { a.stop_and_close().await });
    reads_until_stopped(&b, close);
    b.go(|a| async move { a.analyze().await });
    assert!(b.app.data().problem.is_none() && b.app.data().busy);
    assert_eq!(b.sys().quits.get(), 1);

    // as when the result of a job is read
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 1000, move |args, send| {
        if args[0] == "check" {
            close(&me);
            return Ok(3);
        }
        send(moved());
        Ok(0)
    });
    assert_eq!(b.app.data().screen, Screen::Progress);
    assert_eq!(b.sys().quits.get(), 1);
}

#[test]
fn a_volume_that_cannot_be_read_can_be_formatted_and_stays_unmounted_both_are_said() {
    let b = Bench::new();
    b.sys().state.set(Released::Kept);
    b.engine(|_, send| {
        send(error("inconsistent"));
        Ok(1)
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "Formatear");
    says(&said, crate::i18n::t("err.inconsistent"));
}

// The map and the figures of the previous reading stayed next to the error.
// After a crash of the app, nothing said that the drive was left unmounted.
#[test]
fn a_drive_found_damaged_on_reading_it_again_shows_nothing_of_the_reading_before() {
    for crashed in [false, true] {
        let b = Bench::unopened();
        b.choose(usb());
        b.sys().state.set(Released::Kept);
        b.engine(|_, send| {
            send(error("inconsistent"));
            Ok(1)
        });
        assert!(b.app.data().analysis.is_some());
        b.go(|a| async move { a.analyze().await });
        assert!(b.app.data().analysis.is_none());
        if crashed {
            // what after_work shows on top of it
            let (code, message) = ("crashed".into(), String::new());
            b.app.set(|d| d.problem = Some(Problem { code, message }));
            says(&b.screen(), "dejó la unidad sin montar");
        } else {
            never_says(&b.screen(), "dejó la unidad sin montar"); // the error already says it
            says(&b.screen(), crate::i18n::t("err.inconsistent"));
        }
    }
}

// Reading it again gives the same result, so "try again" as the main button led
// nowhere.
#[test]
fn the_one_way_out_for_an_old_fat_drive_is_to_format_it() {
    let b = Bench::new();
    b.engine(|_, send| {
        send(error("old_fat"));
        Ok(1)
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "Esta unidad solo se puede formatear");
    never_says(&said, "Reintentar");
    b.advance(1.0); // not a double click
    b.win.global::<Act>().invoke_go();
    assert_eq!(b.app.data().screen, Screen::Format);
}

// The cause may be just the cable, so that advice comes first. But if there is
// a bad sector in its tables, nothing else in the app fixes it. The drive was
// also left unmounted without saying so.
#[test]
fn a_drive_that_cannot_be_read_can_be_tried_again_or_formatted_and_is_said_to_be_unmounted() {
    let b = Bench::new();
    b.sys().state.set(Released::Kept);
    b.engine(|_, send| {
        send(error("io"));
        Ok(1)
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "bien conectada");
    says(&said, "Probar otra vez");
    says(&said, "Formatear…");
    says(&said, "La unidad queda sin montar");
}

#[test]
fn an_empty_drive_is_said_to_be_so_and_has_nothing_to_defragment() {
    let b = Bench::new();
    b.engine(|args, send| {
        check(args, &mut |mut e: Value| {
            if e["event"] == "info" {
                e["files"] = json!(0);
            }
            send(e);
        })
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "La unidad está vacía");
    says(&said, "Copiar archivos en una pieza…");
    // neither off nor on, because they would have no effect
    never_says(&said, "Desfragmentar…");
    never_says(&said, "Agrupar");
}

// With no room for a row under the notice, all the rows were shown and the
// button was not.
#[test]
fn a_low_window_keeps_the_list_of_files_short() {
    let b = Bench::new();
    b.engine(|args, send| {
        for i in 0..40 {
            send(json!({"event": "file", "path": format!("/f{i}"), "size": 9, "pieces": 3, "folder": false}));
        }
        check(args, &mut |mut e: Value| {
            if e["event"] == "info" {
                e["media"] = json!("solid");
            }
            send(e);
        })
    });
    b.win.window().set_size(LogicalSize::new(1040.0, 600.0));
    b.choose(usb());
    let repaired = json!({ "found": true, "dirty": true });
    b.app
        .set(|d| d.repaired = serde_json::from_value(repaired).ok());
    b.screen();
    let s = b.win.global::<State>();
    assert!(
        s.get_files().row_count() < 10,
        "{}",
        s.get_files().row_count()
    );
    assert_eq!(s.get_more_label(), "Ver todos");
}

// The drive was reported as empty, with no way to defragment it or to gather
// the free space that a copy then asked to gather.
#[test]
fn a_drive_with_folders_and_no_files_can_be_defragmented() {
    let b = Bench::new();
    b.engine(|args, send| {
        check(args, &mut |mut e: Value| {
            if e["event"] == "info" {
                (e["files"], e["folders"]) = (json!(0), json!(6));
                e["free_pieces"] = json!(3);
            }
            if e["event"] == "fragmentation" {
                e["folders"] = json!(4);
            }
            send(e);
        })
    });
    b.choose(usb());
    let said = b.screen();
    never_says(&said, "La unidad está vacía");
    says(
        &said,
        "No hay archivos que desfragmentar. Hay 4 carpetas en piezas.",
    );
    says(&said, "Desfragmentar…");
    says(&said, "Agrupar");
}

// «Ver menos» removed the rows first, and then the list folded over an empty
// space.
#[test]
fn seeing_fewer_files_keeps_the_rows_until_the_list_has_folded() {
    let b = Bench::new();
    b.engine(|args, send| {
        for i in 0..40 {
            send(json!({"event": "file", "path": format!("/f{i}"), "size": 9, "pieces": 3, "folder": false}));
        }
        check(args, send)
    });
    b.win.window().set_size(LogicalSize::new(1040.0, 680.0));
    b.choose(usb());
    let s = b.win.global::<State>();
    let act = b.win.global::<Act>();
    b.screen();
    let few = s.get_files().row_count();
    act.invoke_toggle_files();
    b.screen();
    let all = s.get_files().row_count();
    assert!(all > few, "{all} {few}");
    act.invoke_toggle_files();
    b.settle();
    assert_eq!(s.get_files().row_count(), all);
    b.screen();
    assert_eq!(s.get_files().row_count(), few);
    assert_eq!(s.get_more_label(), "Ver todos");
}

#[test]
fn a_job_cut_off_on_another_computer_is_not_sent_to_the_system_repair_as_if_there_were_none() {
    let b = Bench::new();
    b.engine(|args, send| {
        send(warning("journal"));
        send(warning("dirty"));
        check(args, send)
    });
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Recover);
    says(
        &b.screen(),
        "Abre XFDefrag en el ordenador que empezó el trabajo",
    );
}

#[test]
fn a_drive_that_fails_half_way_the_repair_screen_says_what_happened() {
    let b = Bench::new();
    copy(&b, &[("/a", 2000)], |send| {
        send(error("io"));
        Ok(4)
    });
    assert_eq!(b.app.data().screen, Screen::Recover);
    let said = b.screen();
    says(&said, "Error de lectura o escritura");
    says(&said, "mira si el archivo que copiabas ya está");
    says(&said, "Reparar ahora");
    // this is another drive, interrupted on another day, so that advice does
    // not apply
    b.engine(|args, send| {
        send(warning("interrupted_run"));
        check(args, send)
    });
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Recover);
    never_says(&b.screen(), "el archivo que copiabas");
}

#[test]
fn a_drive_that_has_had_failures_says_so_before_anything_is_moved() {
    let b = Bench::new();
    b.engine(|args, send| {
        send(warning("media_failure"));
        check(args, send)
    });
    b.choose(usb());
    says(&b.screen(), "La unidad ha tenido fallos");
}

/// `check` for an NTFS volume.
fn check_ntfs(args: &[String], send: Send) -> Result<i32, String> {
    check(args, &mut |mut e: Value| {
        if e["event"] == "info" {
            e["fs"] = json!("NTFS");
        }
        send(e)
    })
}

// The engine does not copy files onto NTFS, so a button for it would only lead
// to an error. The window has to say what to do instead.
#[test]
fn an_ntfs_drive_is_defragmented_but_not_offered_to_copy_files_onto() {
    let b = Bench::new();
    b.engine(|args, send| match &*args[0] {
        "defrag" => {
            send(
                json!({ "event": "plan", "nothing_to_do": true, "consolidate": false,
                "defragment": 0, "mark_contiguous": 0 }),
            );
            Ok(0)
        }
        _ => check_ntfs(args, send),
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "Desfragmentar…");
    says(&said, "se copian con el sistema");
    never_says(&said, "Copiar archivos en una pieza");
    b.go(|a| async move { a.make_plan().await });
    never_says(&b.screen(), "Copiar archivos en una pieza");
}

// If Windows is hibernated, moving its files would damage them. The analysis is
// still useful, and it has to say what to do before defragmenting.
#[test]
fn a_drive_windows_has_not_finished_with_says_so_and_is_not_defragmented() {
    let b = Bench::new();
    for (code, what) in [
        ("hibernated", "elige Reiniciar"),
        ("ntfs_log", "cambios a medias"),
        ("snapshots", "puntos de restauración"),
        ("unsupported", "no admite este tipo"),
    ] {
        b.engine(move |args, send| {
            send(warning(code));
            check_ntfs(args, send)
        });
        b.choose(usb());
        let said = b.screen();
        says(&said, "No se puede desfragmentar todavía");
        says(&said, what);
        says(&said, "Formatear…");
        never_says(&said, "Desfragmentar…");
    }
    // and chkdsk would change what it expects to find
    b.engine(|args, send| {
        send(warning("dirty"));
        send(warning("hibernated"));
        check_ntfs(args, send)
    });
    b.choose(usb());
    let said = b.screen();
    says(&said, "elige Reiniciar");
    never_says(&said, "chkdsk");
}

// fsck does not know NTFS, and First Aid does not repair it.
#[test]
fn a_dirty_ntfs_drive_is_sent_to_windows() {
    let b = Bench::new();
    b.engine(|args, send| {
        send(warning("dirty"));
        check_ntfs(args, send)
    });
    b.choose(Drive {
        fs: "NTFS".into(),
        ..usb()
    });
    let said = b.screen();
    // with its letter, if it is in this computer
    let drive = if cfg!(windows) { "/dev/sdb1" } else { "D:" };
    says(&said, &format!("chkdsk {drive} /f"));
    never_says(&said, "fsck");
    never_says(&said, "Primeros auxilios");

    // the file system of an image is not known until it is read
    let b = Bench::unopened();
    b.engine(|args, send| {
        send(warning("dirty"));
        check_ntfs(args, send)
    });
    b.choose(Drive {
        device: "disco.img".into(),
        fs: String::new(),
        image: true,
        ..usb()
    });
    says(&b.screen(), "chkdsk D: /f");

    // also when it is known only from a run that was cut, and if it could not be
    // read, both ways are said
    for known in [true, false] {
        let b = Bench::unopened();
        b.engine(move |args, send| {
            if args[0] == "recover" {
                send(json!({ "event": "recover", "found": true, "dirty": true }));
                return Ok(0);
            }
            send(warning("interrupted_run"));
            if known {
                check_ntfs(args, send)
            } else {
                Ok(1)
            }
        });
        b.choose(Drive {
            device: "disco.img".into(),
            fs: String::new(),
            image: true,
            ..usb()
        });
        b.go(|a| async move { a.recover().await });
        let said = b.screen();
        says(&said, "chkdsk D: /f");
        assert_eq!(
            said.contains("fsck") || said.contains("Primeros auxilios"),
            !known && !cfg!(windows)
        );
    }
}

// Repairing again fails until the drive has been in Windows, which has to be able
// to open it.
#[test]
fn a_repair_that_has_to_wait_for_windows_releases_the_drive() {
    let b = Bench::new();
    b.engine(|args, send| {
        if args[0] == "recover" {
            send(json!({ "event": "error", "code": "hibernated", "message": "x" }));
            return Ok(1);
        }
        send(warning("interrupted_run"));
        check_ntfs(args, send)
    });
    b.choose(usb());
    let released = Rc::new(Cell::new(0));
    let n = released.clone();
    *b.sys().release.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(()))
    });
    b.go(|a| async move { a.recover().await });
    let said = b.screen();
    says(&said, "elige Reiniciar");
    says(&said, "Analizar otra vez");
    never_says(&said, "Probar otra vez");
    never_says(&said, "chkdsk");
    assert_eq!(released.get(), 1);
}

// Between exFAT and NTFS there may be one that does not fit the drive.
#[test]
fn the_arrows_skip_a_file_system_that_does_not_fit() {
    let b = Bench::new();
    b.engine(|args, send| {
        if args[0] != "format" {
            return check(args, send);
        }
        for (fs, ok) in [("FAT32", false), ("exFAT", true), ("NTFS", true)] {
            send(
                json!({ "event": "format_sizes", "fs": fs, "volume_bytes": 10_000,
                "default": if ok { json!(4096) } else { json!(null) },
                "sizes": [{ "unit": 4096, "ok": ok, "reason": "too_big" }] }),
            );
        }
        Ok(0)
    });
    b.choose(usb());
    b.go(|a| async move { a.open_format().await });
    b.screen();
    b.app.set_format_fs(crate::flow::FormatFs::ExFat);
    b.settle();
    let of = |t: &str| ElementHandle::find_by_accessible_label(&b.win, t).next();
    let window = b.win.window();
    let press = |key: slint::platform::Key| {
        let text: slint::SharedString = key.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        b.settle();
        b.app.data().format_fs
    };
    of("Tamaño de clúster").expect("the format screen");
    for _ in 0..12 {
        if press(slint::platform::Key::DownArrow) == crate::flow::FormatFs::Ntfs {
            break;
        }
        press(slint::platform::Key::Tab);
    }
    assert_eq!(b.app.data().format_fs, crate::flow::FormatFs::Ntfs);
    assert_eq!(
        press(slint::platform::Key::UpArrow),
        crate::flow::FormatFs::ExFat
    );
}

#[test]
fn an_ntfs_drive_is_formatted_as_ntfs_unless_another_is_chosen() {
    let b = Bench::new();
    let asked = Rc::new(RefCell::new(vec![]));
    let a = asked.clone();
    b.engine(move |args, send| {
        if args[0] != "format" {
            return check_ntfs(args, send);
        }
        a.borrow_mut().push(args.join(" "));
        for (fs, unit) in [("FAT32", 32768), ("exFAT", 65536), ("NTFS", 4096)] {
            send(
                json!({ "event": "format_sizes", "fs": fs, "volume_bytes": 10_000,
                "default": unit, "sizes": [{ "unit": unit, "ok": true }] }),
            );
        }
        Ok(0)
    });
    b.choose(usb());
    b.go(|a| async move { a.open_format().await });
    says(&b.screen(), "macOS solo lo lee");
    let act = b.win.global::<Act>();
    // up to 32 characters fit, and no more
    act.invoke_set_label("ñ".repeat(40).into());
    b.go(|a| async move { a.format().await });
    let name = "ñ".repeat(32);
    assert_eq!(
        asked.borrow()[1],
        format!("format -y --type ntfs --unit 4096 --label {name} /dev/sdb1")
    );

    // exFAT takes 11: the name is shortened letter by letter, not at once
    b.app.set_format_fs(crate::flow::FormatFs::ExFat);
    b.app.set_format_label("ñ".repeat(20));
    act.invoke_set_label("ñ".repeat(19).into());
    assert_eq!(b.app.data().format_label, "ñ".repeat(19));
    act.invoke_set_label("ñ".repeat(20).into());
    assert_eq!(b.app.data().format_label, "ñ".repeat(19));
}

#[test]
fn a_plan_without_a_single_step_says_so_and_does_not_offer_to_start() {
    let b = Bench::new();
    let plan = |failed: u64| {
        b.engine(move |args, send| {
            check(args, send)?;
            send(
                json!({ "event": "plan", "nothing_to_do": false, "consolidate": true,
                "defragment": failed, "mark_contiguous": 0 }),
            );
            send(
                json!({ "event": "result", "steps": 0, "marked_contiguous": 0,
                "failed": failed, "defragmented": 0, "packed": 0, "bytes_copied": 0 }),
            );
            Ok(0)
        });
        b.go(|a| async move { a.make_plan().await });
        b.screen()
    };
    b.app.set_consolidate(true);
    let said = plan(0);
    says(&said, "No hay nada que hacer");
    says(&said, "no se puede agrupar más");
    let said = plan(2);
    says(&said, "No se puede mover ningún archivo");
    says(&said, "2 archivos no caben");
    never_says(&said, "Desfragmentar ahora");
}

#[test]
fn a_job_that_fails_half_way_shows_the_drive_as_it_is_now_not_as_it_was() {
    let b = Bench::new();
    let runs = Rc::new(Cell::new(0));
    let n = runs.clone();
    defragment(&b, 1000, move |args, send| {
        if args[0] == "check" {
            n.set(n.get() + 1);
            return check(args, &mut |e| {
                send(if e["event"] == "map" {
                    with(e, json!({ "cells": "1100011100" }))
                } else {
                    e
                })
            });
        }
        send(moved());
        send(error("io"));
        Ok(1)
    });
    assert_eq!(runs.get(), 1);
    assert_eq!(b.app.data().screen, Screen::Analysis);
    let map = b.app.data().analysis.as_ref().unwrap().map.clone();
    assert_eq!(map.unwrap().cells, "1100011100");
    says(&b.screen(), "Error de lectura o escritura");
}

#[test]
fn a_drive_unplugged_as_the_job_ends_that_is_said_and_the_old_map_is_not_shown_as_the_new_one() {
    let b = Bench::new();
    defragment(&b, 1000, |args, send| {
        if args[0] == "check" {
            send(error("io"));
            return Ok(1);
        }
        send(moved());
        Ok(0)
    });
    assert_eq!(b.app.data().screen, Screen::Result);
    let said = b.screen();
    says(&said, "no se pudo volver a leer");
    says(&said, "Analizar otra vez");
    never_says(&said, "Copiar archivos");
}

#[test]
fn files_left_to_mark_are_counted_with_nothing_to_move_it_is_the_only_thing_that_advances() {
    let b = Bench::new();
    let said = Rc::new(RefCell::new(String::new()));
    let (s, me) = (said.clone(), b.clone());
    defragment(&b, 0, move |args, send| {
        if args[0] == "check" {
            return check(args, send);
        }
        let marking = json!({ "phase": "mark_contiguous", "item": 31, "items": 60 });
        send(with(progress(0, 1.0), marking));
        *s.borrow_mut() = me.screen();
        send(moved());
        Ok(0)
    });
    says(&said.borrow(), "50 %");
    says(&said.borrow(), "Marcados");
    says(&said.borrow(), "30 de 60");
}

#[test]
fn the_time_of_a_copy_counts_until_the_drive_has_it_all_not_until_the_last_byte_was_sent() {
    let b = Bench::new();
    let me = b.clone();
    copy(&b, &[("/a", 2000)], move |send| {
        send(progress(2000, 0.01));
        me.advance(0.3);
        Ok(0)
    });
    let elapsed = b.app.data().work.as_ref().unwrap().elapsed;
    assert!(elapsed > 0.25, "{elapsed}");
}

#[test]
fn a_file_that_fails_half_way_does_not_take_the_progress_back() {
    let b = Bench::new();
    let seen = Rc::new(RefCell::new(vec![]));
    let (app, n, s) = (b.app.clone(), Cell::new(0), seen.clone());
    copy(
        &b,
        &[("/a", 1000), ("/b", 1000), ("/c", 1000)],
        move |send| {
            let second = n.replace(n.get() + 1) == 1;
            send(progress(if second { 900 } else { 100 }, 1.0));
            let part = {
                let d = app.data();
                let p = d.progress.as_ref().unwrap();
                p.bytes_copied as f64 / p.bytes_total as f64
            };
            s.borrow_mut().push(part);
            if !second {
                return Ok(0);
            }
            send(error("source_io"));
            Ok(1)
        },
    );
    let seen = seen.borrow();
    assert!(seen.is_sorted(), "{seen:?}");
    assert_eq!(seen.len(), 3);
}

#[test]
fn the_time_left_counts_the_small_moves_and_the_marks_they_take_longer_than_their_bytes() {
    let b = Bench::new();
    let said = Rc::new(RefCell::new(vec![]));
    let (s, me) = (said.clone(), b.clone());
    defragment(&b, 1000, move |args, send| {
        if args[0] == "check" {
            return check(args, send);
        }
        // the plan: 1000 bytes in 1 step, and 3 files to mark
        let start = json!({ "phase": "defragment", "steps": 0 });
        send(with(progress(0, 0.0), start));
        let mut at = |more, elapsed| {
            let all = with(progress(1000, elapsed), json!({ "bytes_verified": 1000 }));
            send(with(all, more));
            s.borrow_mut().push(me.figure("Tiempo restante"));
        };
        at(json!({ "phase": "defragment", "steps": 1 }), 9.6);
        // every byte is written by now, but the work is not over
        let marking = json!({ "phase": "mark_contiguous", "item": 3, "items": 3, "steps": 1 });
        at(marking, 28.0);
        at(json!({ "phase": "done", "item": 0, "steps": 1 }), 40.0);
        send(moved());
        Ok(0)
    });
    assert_eq!(*said.borrow(), ["30 s", "10 s", "–"]);
}

#[test]
fn the_time_left_of_a_copy_counts_reading_it_back_and_nobody_knows_it_while_stopping() {
    let b = Bench::new();
    let said = Rc::new(RefCell::new(vec![]));
    let (s, me) = (said.clone(), b.clone());
    copy(&b, &[("/a", 2_000_000_000)], move |send| {
        let say = || s.borrow_mut().push(me.figure("Tiempo restante"));
        send(progress(0, 0.0));
        send(progress(2_000_000_000, 98.0)); // 49 s to read it back, by the initial estimate
        say();
        let half = json!({ "phase": "verify", "bytes_verified": 1_000_000_000 });
        send(with(progress(2_000_000_000, 116.0), half));
        say();
        me.app.stop();
        say();
        Ok(3)
    });
    assert_eq!(*said.borrow(), ["50 s", "20 s", "–"]);
}

#[test]
fn a_copy_is_half_done_when_it_is_written_and_goes_on_while_it_is_read_back() {
    // it stayed at 99 % during the whole check, as if it had hung
    let b = Bench::new();
    let said = Rc::new(RefCell::new(vec![]));
    let (s, me) = (said.clone(), b.clone());
    copy(&b, &[("/a", 1000)], move |send| {
        let say = || s.borrow_mut().push(me.screen());
        send(progress(1000, 1.0));
        say();
        let half = json!({ "phase": "verify", "bytes_verified": 500 });
        send(with(progress(1000, 2.0), half));
        say();
        Ok(0)
    });
    says(&said.borrow()[0], "50 %");
    says(&said.borrow()[1], "75 %");
}

#[test]
fn a_file_left_out_half_way_is_not_taken_for_speed() {
    let b = Bench::new();
    let left = Rc::new(Cell::new(None));
    let (app, n, l) = (b.app.clone(), Cell::new(0), left.clone());
    let files = [
        ("/a", 1_000_000_000),
        ("/b", 900_000_000),
        ("/c", 800_000_000),
    ];
    copy(&b, &files, move |send| {
        send(progress(0, 0.0));
        if n.replace(n.get() + 1) == 0 {
            // 1 MB per second, and 999 MB that are never copied
            send(progress(1_000_000, 1.0));
            send(error("source_io"));
            return Ok(1);
        }
        send(progress(10_000_000, 10.0));
        l.set(l.get().or(app.data().left));
        Ok(0)
    });
    // 1690 MB to write and 1700 MB to read back
    assert!(left.get().unwrap() > 1700.0, "{:?} s", left.get());
}

// Reading a copy back can take as long as writing it. With the writing speed,
// or with none, it looked as if it had stopped at 99 %.
#[test]
fn while_a_copy_is_read_back_the_speed_is_that_of_the_reading() {
    let b = Bench::new();
    let seen = Rc::new(RefCell::new(vec![]));
    let (app, s) = (b.app.clone(), seen.clone());
    copy(&b, &[("/a", 100_000_000)], move |send| {
        for (copied, verified, elapsed) in [
            (0, 0, 0.0),
            (100_000_000, 0, 10.0), // written at 10 MB per second
            (100_000_000, 1_000_000, 10.1),
            (100_000_000, 41_000_000, 11.1), // and read at 40
        ] {
            let phase = if verified > 0 { "verify" } else { "copy" };
            let more = json!({ "phase": phase, "bytes_verified": verified });
            send(with(progress(copied, elapsed), more));
            let d = app.data();
            let verified = d.progress.as_ref().unwrap().bytes_verified;
            s.borrow_mut().push(((d.speed / 1e6).round(), verified));
        }
        Ok(0)
    });
    let want = [(0.0, 0), (10.0, 0), (0.0, 1_000_000), (40.0, 41_000_000)];
    assert_eq!(*seen.borrow(), want);
}

/// `check` of a drive with these gaps, with a map cell for every `per`
/// clusters.
fn gaps(b: &Bench, fs: &'static str, cluster: u64, per: u64, runs: &'static [u64]) {
    b.engine(move |_, send| {
        send(
            json!({ "event": "info", "fs": fs, "label": "USB", "cluster_size": cluster,
            "total_bytes": 0, "free_bytes": 0, "files": 1, "folders": 0,
            "free_pieces": 1, "largest_free": 0 }),
        );
        send(json!({ "event": "map", "per": per, "cluster_size": cluster, "cells": "0000000000" }));
        send(json!({ "event": "gaps", "runs": runs }));
        Ok(0)
    });
    b.open_image("usb.img");
}
fn queue(b: &Bench, size: u64) {
    b.sys().sizes.borrow_mut().insert("/a".into(), size);
    *b.sys().pick.borrow_mut() = Rc::new(|_| now(Ok(vec!["/a".into()])));
    b.app.open_copy();
    b.go(|a| async move { a.pick_copy_sources().await });
}

// «Demasiado grande para FAT» was shown next to «El único hueco donde cabe»,
// with the file drawn on the map. Both cannot be true.
#[test]
fn a_file_too_large_for_fat32_has_no_gap_nor_place_however_much_room_there_is() {
    let b = Bench::unopened();
    for (fs, fits) in [("FAT32", false), ("exFAT", true)] {
        gaps(&b, fs, 1 << 20, 1000, &[2, 9000]);
        queue(&b, 8 << 30);
        b.app.pick_gap_at(0);
        let d = b.app.data();
        assert_eq!(d.copy_gap().is_some(), fits, "{fs}");
        assert_eq!(d.copy_gaps().len(), fits as usize, "{fs}");
        assert_eq!(d.copy_places()[0].obstacle.is_none(), fits, "{fs}");
        assert_eq!(d.copy_clusters() > 0, fits, "{fs}");
    }
}

// On an almost full drive, the user was told to gather the free space. That is
// hours of work for a file that would not fit anyway.
#[test]
fn a_file_larger_than_all_the_free_space_is_not_sent_to_defragment() {
    let b = Bench::unopened();
    for (free, advice) in [(1000, "Libera espacio y"), (9000, "Desfragmenta agrupando")] {
        b.engine(move |args, send| {
            check(args, &mut |mut e: Value| {
                if e["event"] == "info" {
                    e = with(e, json!({ "free_bytes": free, "largest_free": 500 }));
                }
                if e["event"] == "gaps" {
                    e["runs"] = json!([7, 1]);
                }
                send(e);
            })
        });
        b.open_image("usb.img");
        queue(&b, 5000);
        says(&b.screen(), advice);
    }
}

// With hundreds of gaps, one cell covers several, and only the smallest could
// be chosen on the map.
#[test]
fn clicking_a_cell_again_goes_through_the_gaps_it_reaches() {
    let b = Bench::unopened();
    // in the first cell, gaps of 5, 1, 3 and 4 clusters; one of 2 in the next
    gaps(&b, "exFAT", 1000, 20, &[2, 5, 8, 1, 10, 3, 14, 4, 30, 2]);
    queue(&b, 2000);
    let click = |cell| {
        b.app.pick_gap_at(cell);
        b.app.data().copy_gap().unwrap().start
    };
    // starting with the smallest, in the order of the drive and without the one
    // that is too small
    assert_eq!([(); 5].map(|_| click(0)), [10, 14, 2, 10, 14]);
    assert_eq!([click(1), click(1)], [30, 30]);
    // coming back starts again, and where nothing fits the choice stays the
    // same
    assert_eq!([click(0), click(5)], [10, 10]);
}

// The user has to know which program to close. "A program" is not enough.
#[test]
fn a_drive_in_use_says_by_which_program() {
    let b = Bench::unopened();
    let said = "in_use: far2l: Volume USB on disk2s1 failed to unmount: dissented by PID 5";
    *b.sys().open.borrow_mut() = Rc::new(move |_| now(Err(said.into())));
    b.choose(usb());
    says(&b.screen(), "la está usando «far2l»");
}

/// Runs `work` on a copy of the image with the real engine and returns the maps
/// shown, one after each progress event. Without XFD_IMAGE it does nothing.
fn on_real_drive(work: impl FnOnce(&Rc<Bench>, &std::path::Path)) -> Option<Vec<String>> {
    let Ok(image) = std::env::var("XFD_IMAGE") else {
        eprintln!("skipped: no XFD_IMAGE");
        return None;
    };
    // one at a time, because the engine finds its journal through the
    // environment and both copies are the same volume for it
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("xfd-app-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("XFDEFRAG_STATE_DIR", &dir);
    std::env::set_var("XFDEFRAG_ALL_PROGRESS", "1");
    let copy = dir.join("usb.img");
    std::fs::copy(image, &copy).unwrap();

    let b = Bench::new();
    let maps = Rc::new(RefCell::new(vec![]));
    let (app, seen) = (b.app.clone(), maps.clone());
    b.engine(move |args, send| {
        let opts = xfdefrag_engine::RunOpts {
            stop: Default::default(),
            stop_after_file: Default::default(),
            stop_reading: true,
            log: None,
        };
        let exit = xfdefrag_engine::run(args, opts, &mut |e| {
            let progress = e["event"] == "progress";
            // the test interface sends it (testing.rs)
            if e["event"] != "done" {
                send(e);
            }
            let cells = app.data().cells.clone();
            if progress && !seen.borrow().contains(&cells) {
                seen.borrow_mut().push(cells);
            }
        });
        Ok(exit)
    });
    b.open_image(copy.to_str().unwrap());
    work(&b, &dir);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(b.app.data().screen, Screen::Result);
    let said = b.screen();
    for hole in ["NaN", "inf", "{", "}"] {
        never_says(&said, hole);
    }
    let maps = maps.borrow().clone();
    Some(maps)
}

#[test]
fn defragmenting_with_the_real_engine_the_map_moves_and_it_ends_as_the_drive_is() {
    let maps = on_real_drive(|b, _| {
        b.go(|a| async move { a.make_plan().await });
        b.go(|a| async move { a.defragment().await });
        let d = b.app.data();
        let map = d.analysis.as_ref().unwrap().map.as_ref().unwrap();
        assert_eq!(d.cells, map.cells);
    });
    if let Some(maps) = maps {
        assert!(maps.len() > 10, "{} maps", maps.len());
    }
}

#[test]
fn copying_with_the_real_engine_the_map_fills_in_where_the_file_goes() {
    let maps = on_real_drive(|b, dir| {
        let file = dir.join("new.bin");
        let size = {
            let d = b.app.data();
            let a = d.analysis.as_ref().unwrap();
            let largest = a.gaps.iter().map(|g| g.len).max().unwrap();
            largest * a.info.cluster_size
        };
        std::fs::write(&file, vec![1; size as usize]).unwrap();
        let path = file.to_str().unwrap().to_string();
        b.sys().sizes.borrow_mut().insert(path.clone(), size);
        *b.sys().pick.borrow_mut() = Rc::new(move |_| now(Ok(vec![path.clone()])));
        b.app.open_copy();
        b.go(|a| async move { a.pick_copy_sources().await });
        let cell = |i: usize| {
            let d = b.app.data();
            let map = d.analysis.as_ref().unwrap().map.as_ref().unwrap();
            (map.cells.as_bytes()[i], d.cells.as_bytes().get(i).copied())
        };
        let middle = {
            let d = b.app.data();
            let g = d.copy_gap().unwrap();
            let per = d.analysis.as_ref().unwrap().map.as_ref().unwrap().per;
            crate::gaps::cell_of(g.start + g.len / 2, per)
        };
        assert_eq!(cell(middle).0, b'0');
        b.go(|a| async move { a.copy().await });
        // in use, or its last piece has just been read back
        assert!(b"145".contains(&cell(middle).1.unwrap()));
        assert_eq!(cell(middle).0, b'1');
    });
    if let Some(maps) = maps {
        assert!(maps.len() > 2, "{} maps", maps.len());
    }
}

// ---- what the window adds to the flow -----------------------------------

#[test]
fn the_rows_of_the_list_follow_the_drives_that_come_go_and_change_places() {
    let b = Bench::new();
    let named = |n: &str| Drive {
        device: format!("/dev/{n}"),
        label: n.into(),
        ..usb()
    };
    lists(&b, vec![named("a"), named("b"), named("c")]);
    back(&b);
    let rows = b.win.global::<State>().get_drives();
    let names = || rows.iter().map(|r| r.name.to_string()).collect::<Vec<_>>();
    assert_eq!(names(), ["a", "b", "c"]);
    lists(&b, vec![named("a"), named("c")]);
    refresh(&b);
    assert_eq!(names(), ["a", "c"]);
    lists(&b, vec![named("z"), named("c"), named("a")]);
    refresh(&b);
    assert_eq!(names(), ["z", "c", "a"]);
}

#[test]
fn a_double_click_on_back_to_the_queue_does_not_start_the_copy_that_is_under_it() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000), ("/b", 500)], |_| Ok(3));
    assert_eq!(b.app.data().screen, Screen::Result);
    let act = b.win.global::<Act>();
    act.invoke_go();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Copy);
    act.invoke_go();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Copy);
    b.advance(1.0);
    act.invoke_go();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Result);
}

#[test]
fn the_question_about_closing_goes_when_the_work_ends_and_closing_waits_for_the_run() {
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 1000, move |args, send| {
        if args[0] == "check" {
            return check(args, send);
        }
        me.go(|a| async move { a.close_requested().await });
        assert!(me.app.data().close_asked);
        says(&me.screen(), "¿Detener y cerrar?");
        send(moved());
        Ok(0)
    });
    assert_eq!(b.app.data().screen, Screen::Result);
    assert!(!b.app.data().close_asked);
    never_says(&b.screen(), "¿Detener y cerrar?");
    // while the system asks for the password there is something to wait for
    let (answer, open) = later();
    let open = RefCell::new(Some(open));
    *b.sys().open.borrow_mut() = Rc::new(move |_| open.take().unwrap());
    b.go(|a| async move { a.choose(usb()).await });
    b.go(|a| async move { a.stop_and_close().await });
    assert_eq!(b.sys().quits.get(), 0);
    answer.try_send(Ok(())).unwrap();
    b.settle();
    assert_eq!(b.sys().quits.get(), 1);
}

// It jumped to 100 % with half the work done, and the question the user had
// just accepted changed to a sentence about reading the drive.
#[test]
fn closing_half_way_neither_says_it_is_all_done_nor_changes_what_was_agreed_to() {
    let b = Bench::new();
    let (me, said) = (b.clone(), Rc::new(RefCell::new(vec![])));
    let s = said.clone();
    defragment(&b, 1000, move |_, send| {
        send(progress(400, 1.0));
        me.go(|a| async move { a.close_requested().await });
        says(&me.screen(), "deshace el movimiento en curso");
        // a run that fails also says «done», just before the error
        send(with(progress(400, 2.0), json!({ "phase": "done" })));
        never_says(&me.screen(), "100 %");
        me.go(|a| async move { a.stop_and_close().await });
        send(with(progress(400, 2.0), json!({ "phase": "done" })));
        s.borrow_mut().push(me.screen());
        Ok(3)
    });
    said.borrow_mut().push(b.screen());
    for screen in &*said.borrow() {
        never_says(screen, "100 %");
        never_says(screen, "deja de leer la unidad");
        says(screen, "deshace el movimiento en curso");
    }
    assert_eq!(b.sys().quits.get(), 1);
}

// From the second file on, the figure did not move, because it still counted
// what had been checked of the previous files.
#[test]
fn copying_the_second_file_the_figure_is_of_what_is_copied() {
    let b = Bench::new();
    let (me, first) = (b.clone(), Cell::new(true));
    copy(&b, &[("/a", 1000), ("/b", 1000)], move |send| {
        if first.replace(false) {
            send(progress(1000, 1.0));
            let all = json!({ "phase": "verify", "bytes_verified": 1000 });
            send(with(progress(1000, 2.0), all));
            says(&me.screen(), "Comprobados 1,0 KB de 2,0 KB");
        } else {
            send(progress(500, 1.0));
            says(&me.screen(), "Copiados 1,5 KB de 2,0 KB");
        }
        send(json!({ "event": "copy" }));
        Ok(0)
    });
    assert!(!b.app.data().finishing);
}

// A file that was still being downloaded grew after it was chosen: «Copied 33
// MB of 20 MB».
#[test]
fn a_file_that_grew_counts_whole_and_never_passes_the_total() {
    let b = Bench::new();
    let (me, first) = (b.clone(), Cell::new(true));
    copy(&b, &[("/a", 1000), ("/b", 1000)], move |send| {
        if first.replace(false) {
            send(with(progress(2500, 1.0), json!({ "bytes_total": 3000 })));
            says(&me.screen(), "Copiados 2,5 KB de 4,0 KB");
        } else {
            send(with(progress(500, 1.0), json!({ "bytes_total": 1000 })));
            says(&me.screen(), "Copiados 3,5 KB de 4,0 KB");
        }
        send(json!({ "event": "copy" }));
        Ok(0)
    });
    says(&b.screen(), "Copiados, cada uno en una pieza");
}

// It said that the app had failed, or asked to choose the image again from a
// list where images never appear.
#[test]
fn an_image_whose_disk_was_unplugged_is_said_to_be_gone() {
    for said in ["usage", "not_found"] {
        let b = Bench::new();
        b.open_image("usb.img");
        b.engine(move |_, send| {
            send(error(said));
            Ok(2)
        });
        b.go(|a| async move { a.analyze().await });
        let screen = b.screen();
        says(&screen, "El archivo de la imagen ya no está donde estaba");
        never_says(&screen, "fallo de la app");
    }
    let b = Bench::new();
    b.sys().gone.set(true); // detected before asking the engine
    b.go(|a| async move { a.analyze().await });
    says(
        &b.screen(),
        "El archivo de la imagen ya no está donde estaba",
    );
}

// «Connect it and try again», but there was no button to try again.
#[test]
fn a_format_that_could_not_read_the_drive_can_be_tried_again() {
    let b = Bench::new();
    b.engine(move |_, send| {
        send(error("not_found"));
        Ok(2)
    });
    b.go(|a| async move { a.open_format().await });
    says(&b.screen(), "Probar otra vez");
    b.engine(anything);
    b.advance(1.0);
    b.win.global::<Act>().invoke_go();
    b.settle();
    assert!(b.app.data().format_problem.is_none());
    assert!(!b.app.data().format_ask, "nobody has chosen anything yet");
    says(&b.screen(), "Formatear…");
}

// The percentage went from 66 % back to 16 % on reaching the file that had
// grown.
#[test]
fn a_file_that_grew_in_the_queue_counts_from_the_start() {
    let b = Bench::new();
    let (me, first) = (b.clone(), Cell::new(true));
    copy(&b, &[("/a", 1000), ("/b", 1000)], |_| Ok(3));
    b.sys().sizes.borrow_mut().insert("/b".into(), 9000);
    b.engine(move |args, send| {
        if args[0] == "copy" && first.replace(false) {
            send(progress(500, 1.0));
            says(&me.screen(), "Copiados 500 B de 10,0 KB");
        }
        check(args, send)
    });
    b.go(|a| async move { a.copy().await });
}

// With the file on a sleeping disk or on the network, it was copied whole after
// the user had said Stop. With «Replace», it also took the place of the
// existing one.
#[test]
fn stop_before_the_first_file_answers_copies_nothing() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |_| Ok(3));
    let copied = Rc::new(Cell::new(false));
    let seen = copied.clone();
    b.engine(move |args, send| {
        seen.set(seen.get() || args[0] == "copy");
        check(args, send)
    });
    let (answer, slow) = later();
    let slow = RefCell::new(Some(slow));
    *b.sys().measure.borrow_mut() = Rc::new(move |_| slow.take().unwrap_or_else(|| now(())));
    b.go(|a| async move { a.copy().await });
    assert_eq!(b.app.data().screen, Screen::Progress);
    b.app.stop();
    answer.try_send(()).unwrap();
    b.settle();
    assert!(!copied.get());
    says(&b.screen(), "Copia detenida");
    assert_eq!(b.app.data().copy_queue.len(), 1);
}

// With fifty files on a slow share, Stop waited until all of them had been
// opened.
#[test]
fn stop_does_not_wait_for_the_files_not_measured_yet() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000), ("/b", 1000), ("/c", 1000)], |_| Ok(3));
    let (answer, slow) = later();
    let slow = RefCell::new(Some(slow));
    let asked = Rc::new(Cell::new(0));
    let n = asked.clone();
    *b.sys().measure.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        slow.take().unwrap_or_else(|| now(()))
    });
    b.go(|a| async move { a.copy().await });
    b.app.stop();
    answer.try_send(()).unwrap();
    b.settle();
    assert_eq!(asked.get(), 1);
    says(&b.screen(), "Copia detenida");
    assert_eq!(b.app.data().copy_queue.len(), 3);
}

// It said «Archivo 3 de 2», with the last file of the previous copy.
#[test]
fn a_second_copy_starts_by_its_first_file() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000), ("/b", 1000), ("/c", 1000)], |send| {
        send(error("source_io"));
        Ok(1)
    });
    b.app.remove_copy_source("/c");
    let (answer, slow) = later();
    let slow = RefCell::new(Some(slow));
    *b.sys().measure.borrow_mut() = Rc::new(move |_| slow.take().unwrap_or_else(|| now(())));
    b.go(|a| async move { a.copy().await });
    let said = b.screen();
    says(&said, "1 de 2");
    assert_eq!(b.app.data().copy_name, "a");
    answer.try_send(()).unwrap();
    b.settle();
}

#[test]
fn a_repair_under_way_says_not_to_unplug_the_drive() {
    let b = Bench::new();
    let me = b.clone();
    b.engine(move |args, send| {
        if args[0] == "recover" {
            let screen = me.screen();
            says(&screen, "No desconectes la unidad hasta que termine");
            never_says(&screen, "Hay que repararla");
            return Ok(0);
        }
        check(args, send)
    });
    let engine = b.sys().engine.borrow().clone();
    b.engine(|args, send| {
        send(warning("interrupted_run"));
        check(args, send)
    });
    b.choose(usb());
    says(&b.screen(), "Hay que repararla");
    *b.sys().engine.borrow_mut() = engine;
    b.go(|a| async move { a.recover().await });
}

/// Their width never changes. The screen reports it only once, when the window
/// is created, before anything is listening.
#[test]
fn the_two_small_maps_are_there_when_the_app_opens_and_on_the_way_back() {
    let b = Bench::unopened();
    let painted = || {
        b.screen();
        let map = b.win.global::<crate::Map>();
        let both = [map.get_demo_before(), map.get_demo_after()];
        both.map(|image| image.size().width)
    };
    assert_eq!(painted(), [288, 288]);
    b.open_image("usb.img");
    b.go(|a| async move { a.back_to_drives().await });
    assert_eq!(painted(), [288, 288]);
}

/// On macOS 14 the window draws without the usual notification. The map stayed
/// at its first frame, which is empty, and never moved.
#[test]
fn the_map_gets_to_its_end_even_if_the_window_does_not_tell_that_it_draws() {
    let b = Bench::unopened();
    b.map.drawn(); // once, and never again
    b.open_image("usb.img");
    let moving = || b.win.global::<crate::Map>().get_moving();
    assert!(moving(), "the cells do not come in one after another");
    let start = std::time::Instant::now();
    while moving() {
        assert!(start.elapsed().as_secs() < 5, "the map stopped half-way");
        std::thread::sleep(Duration::from_millis(16));
        mock_elapsed_time(Duration::from_millis(16));
    }
}

/// Does it twice in a row, as a double click may, lets it go on and returns
/// what the engine was asked for.
fn twice(b: &Bench, act: impl Fn(&Act)) -> Vec<String> {
    let asked = Rc::new(RefCell::new(vec![]));
    let (engine, log) = (b.sys().engine.borrow().clone(), asked.clone());
    b.engine(move |args, send| {
        log.borrow_mut().push(args[..2].join(" "));
        engine(args, send)
    });
    act(&b.win.global::<Act>());
    act(&b.win.global::<Act>());
    b.settle();
    let asked = asked.borrow().clone();
    asked
}
/// The engine's part for a drive that has something to move and can be
/// formatted.
fn anything(args: &[String], send: Send) -> Result<i32, String> {
    check(args, send)?;
    send(
        json!({ "event": "plan", "nothing_to_do": false, "consolidate": false,
        "defragment": 1, "mark_contiguous": 0 }),
    );
    send(moved());
    let sizes = json!([{ "unit": 32768, "ok": true }]);
    send(
        json!({ "event": "format_sizes", "fs": "exFAT", "volume_bytes": 10_000,
        "default": 32768, "sizes": sizes }),
    );
    if args[1] == "-y" {
        send(json!({ "event": "format", "fs": "exFAT", "label": "USB", "cluster_size": 32768 }));
    }
    Ok(0)
}

#[test]
fn a_drive_clicked_twice_is_opened_once() {
    let b = Bench::unopened();
    lists(&b, vec![usb()]);
    refresh(&b);
    let opened = Rc::new(Cell::new(0));
    let n = opened.clone();
    *b.sys().open.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(()))
    });
    let asked = twice(&b, |act| act.invoke_choose("/dev/sdb1".into()));
    assert_eq!(asked, ["check --map"]);
    assert_eq!(opened.get(), 1);
    assert_eq!(b.app.data().screen, Screen::Analysis);
}

#[test]
fn going_back_twice_lets_the_drive_go_once() {
    let b = Bench::new();
    b.choose(usb());
    let left = Rc::new(Cell::new(0));
    let n = left.clone();
    *b.sys().release.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(()))
    });
    twice(&b, |act| act.invoke_back());
    assert_eq!(left.get(), 1);
    assert_eq!(b.app.data().screen, Screen::Drives);
    // and with no drive there is nothing to release, whoever asks
    back(&b);
    assert_eq!(left.get(), 1);
}

#[test]
fn the_main_button_pressed_twice_does_its_work_once_on_each_screen() {
    let b = Bench::new();
    b.engine(anything);
    let asked = twice(&b, |act| act.invoke_go());
    assert_eq!(asked, ["defrag -n"]);
    assert_eq!(b.app.data().screen, Screen::Plan);

    // a second run would be refused, and its error would take the place of the
    // first run
    b.advance(1.0);
    let asked = twice(&b, |act| act.invoke_go());
    assert_eq!(asked, ["defrag -y", "check --map"]);
    assert_eq!(b.app.data().screen, Screen::Result);

    b.sys().sizes.borrow_mut().insert("/a".into(), 1000);
    *b.sys().pick.borrow_mut() = Rc::new(|_| now(Ok(vec!["/a".into()])));
    b.app.open_copy();
    b.go(|a| async move { a.pick_copy_sources().await });
    b.advance(1.0);
    let asked = twice(&b, |act| act.invoke_go());
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert!(asked[0].starts_with("copy"), "{asked:?}");

    b.engine(|args, send| {
        send(warning("interrupted_run"));
        check(args, send)
    });
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Recover);
    b.advance(1.0);
    b.engine(check);
    let asked = twice(&b, |act| act.invoke_go());
    assert_eq!(asked, ["recover /dev/sdb1", "check --map"]);
}

#[test]
fn a_format_asked_for_or_agreed_to_twice_is_one_format() {
    let b = Bench::new();
    b.engine(anything);
    let asked = twice(&b, |act| act.invoke_open_format());
    assert_eq!(asked, ["format -n"]);
    b.advance(1.0); // not a double click
    b.win.global::<Act>().invoke_go();
    b.settle();
    let asked = twice(&b, |act| act.invoke_answer_format(true));
    assert_eq!(asked, ["format -y", "check --map"]);
    assert_eq!(b.app.data().screen, Screen::Analysis);
    assert!(b.app.data().formatted.is_some());
}

/// The question is about erasing a drive. Return must do what the last Tab
/// selected, also while the dialog appears and while the state behind it is
/// written again.
#[test]
fn every_tab_in_the_question_about_formatting_counts_from_the_first_moment() {
    use slint::platform::Key;
    for ms in [0, 16, 100, 1000] {
        for tabs in 0..5 {
            let b = Bench::new();
            b.engine(anything);
            b.win.global::<Act>().invoke_open_format();
            b.settle();
            b.advance(1.0); // not a double click
            b.win.global::<Act>().invoke_go();
            b.settle();
            assert!(b.app.data().format_ask);
            mock_elapsed_time(Duration::from_millis(ms));
            let press = |key: Key| {
                let text: slint::SharedString = key.into();
                let window = b.win.window();
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
            };
            for _ in 0..tabs {
                press(Key::Tab);
                b.app.ask_format(true); // writes the whole state again
                b.advance(1.0);
                mock_elapsed_time(Duration::from_millis(16));
            }
            press(Key::Return);
            b.settle();
            let d = b.app.data();
            assert!(!d.format_ask, "{tabs} Tab at {ms} ms");
            assert_eq!(
                d.formatted.is_some(),
                tabs % 2 == 1,
                "{tabs} Tab at {ms} ms"
            );
        }
    }
}

#[test]
fn closing_agreed_to_twice_lets_the_drives_go_once() {
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 1000, move |args, send| {
        if args[0] == "check" {
            return check(args, send);
        }
        me.go(|a| async move { a.close_requested().await });
        let act = me.win.global::<Act>();
        act.invoke_answer_close(true);
        act.invoke_answer_close(true);
        send(moved());
        Ok(3)
    });
    assert_eq!(b.sys().quits.get(), 1);
}

/// The events the engine sends while it moves a file of 1 GB at 10 MB per
/// second, once it has written `mb`.
fn moving(mb: u64) -> Value {
    json!({ "event": "progress", "phase": "consolidate", "path": "/peli.mkv",
        "bytes_copied": mb * 1_000_000, "bytes_verified": 0, "elapsed": mb as f64 / 10.0,
        "stopping": false, "cells": "1111100000" })
}

// While gathering 25 GB, a user stopped the work at 4 %. The first file was not
// finished, and everything copied of it was undone.
#[test]
fn stop_waits_for_the_file_being_moved_and_says_how_long_second_by_second() {
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 25_000_000_000, move |args, send| {
        if args[0] != "defrag" {
            return check(args, send);
        }
        let sys = me.sys();
        send(moving(0));
        send(moving(100));
        says(&me.screen(), "Termina de mover este archivo");
        me.win.global::<Act>().invoke_go();
        assert_eq!((sys.gentle_stops.get(), sys.stops.get()), (1, 0));
        let text = me.screen();
        says(&text, "Espera para detener de forma segura");
        says(&text, "No desconectes la unidad");
        says(&text, "Calculando el tiempo que queda");
        // 800 MB to write and 900 MB to read back, which takes half as long
        let left = json!({ "stop_bytes": 800_000_000, "stop_steps": 0 });
        send(with(moving(200), left));
        says(&me.screen(), "Quedan unos 2 min 10 s");
        // the drive is writing what it received, and the engine says nothing
        me.advance(7.0);
        says(&me.screen(), "Quedan unos 2 min 3 s");
        me.advance(125.0);
        says(&me.screen(), "Quedan unos segundos");
        me.advance(60.0);
        says(
            &me.screen(),
            "Esperando a que la unidad termine de escribir",
        );
        send(with(moving(1000), json!({ "phase": "done", "path": "" })));
        let text = me.screen();
        says(&text, "Solo falta comprobar la unidad");
        never_says(&text, "Quedan unos");
        never_says(&text, "Detener ya");
        send(moved());
        Ok(3)
    });
    says(&b.screen(), "Detenido antes de terminar");
}

#[test]
fn who_does_not_want_to_wait_stops_at_once_and_clicks_in_a_row_are_not_that() {
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 25_000_000_000, move |args, send| {
        if args[0] != "defrag" {
            return check(args, send);
        }
        let sys = me.sys();
        let go = || me.win.global::<Act>().invoke_go();
        send(moving(100));
        for _ in 0..4 {
            go();
            me.advance(0.3);
        }
        assert_eq!((sys.gentle_stops.get(), sys.stops.get()), (1, 0));
        me.advance(1.0);
        says(&me.screen(), "Detener ya");
        go();
        assert_eq!((sys.gentle_stops.get(), sys.stops.get()), (1, 1));
        let text = me.screen();
        says(&text, "Deshaciendo el movimiento en curso");
        never_says(&text, "Espera para detener");
        Ok(3)
    });
}

#[test]
fn with_no_file_half_moved_there_is_nothing_to_wait_for() {
    let b = Bench::new();
    let me = b.clone();
    defragment(&b, 1000, move |args, send| {
        if args[0] != "defrag" {
            return check(args, send);
        }
        let marking = json!({ "phase": "mark_contiguous", "item": 1, "items": 3 });
        send(with(moving(100), marking));
        me.win.global::<Act>().invoke_go();
        assert_eq!((me.sys().gentle_stops.get(), me.sys().stops.get()), (0, 1));
        Ok(3)
    });
}

/// The button to stop appears almost where the button to start was.
#[test]
fn a_double_click_on_defragment_now_starts_it_and_does_not_stop_it() {
    let b = Bench::new();
    b.engine(anything);
    b.win.window().set_size(LogicalSize::new(1040.0, 680.0));
    b.win.global::<Act>().invoke_go();
    b.screen();
    let go = ElementHandle::find_by_accessible_label(&b.win, "Desfragmentar ahora").next();
    let (at, size) = {
        let go = go.unwrap();
        (go.absolute_position(), go.size())
    };
    let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    b.advance(1.0);
    let button = PointerEventButton::Left;
    let window = b.win.window();
    for _ in 0..2 {
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(b.app.data().screen, Screen::Progress);
    }
    assert!(!b.app.data().stopping);
}

// Each ignored press delayed the next one, so a user who kept pressing got
// nowhere.
#[test]
fn whoever_goes_on_pressing_gets_there() {
    let b = Bench::new();
    b.engine(anything);
    let press = || {
        b.win.global::<Act>().invoke_go();
        b.screen();
        b.app.data().screen
    };
    assert_eq!(press(), Screen::Plan);
    b.advance(0.3);
    assert_eq!(press(), Screen::Plan);
    b.advance(0.3);
    assert_eq!(press(), Screen::Result);
}

// After three clicks on «Desfragmentar…», the plan appeared between them and
// the work began before the user had read it.
#[test]
fn a_screen_that_comes_among_presses_has_its_own_half_second() {
    let b = Bench::new();
    b.engine(anything);
    let press = || {
        b.win.global::<Act>().invoke_go();
        b.screen();
        b.app.data().screen
    };
    assert_eq!(press(), Screen::Plan);
    b.advance(0.3);
    b.app.show(Screen::Analysis);
    b.screen();
    b.advance(0.3);
    assert_eq!(press(), Screen::Analysis);
    b.advance(0.3);
    assert_eq!(press(), Screen::Plan);
}

// The reading can end at any moment. A click meant for «Cancelar» could start
// the defragmentation or open the format screen.
#[test]
fn the_button_that_cancels_a_reading_is_not_where_the_ones_that_come_after_are() {
    fn place(b: &Bench, label: &str) -> (f32, f32) {
        b.screen();
        let all = ElementHandle::find_by_accessible_label(&b.win, label);
        let e = all.last().unwrap_or_else(|| panic!("no {label}"));
        let y = e.absolute_position().y;
        (y, y + e.size().height)
    }
    let b = Bench::new();
    b.win.window().set_size(LogicalSize::new(1040.0, 680.0));
    let found = Rc::new(Cell::new((0.0, 0.0)));
    for (after, plan) in [
        (["Desfragmentar…", "Formatear…"], false),
        (["Desfragmentar ahora"; 2], true),
    ] {
        let (me, at) = (b.clone(), found.clone());
        b.engine(move |args, send| {
            at.set(place(&me, "Cancelar"));
            anything(args, send)
        });
        b.go(move |a| async move {
            match plan {
                true => a.make_plan().await,
                false => a.analyze().await,
            }
        });
        let (top, bottom) = found.get();
        assert!(bottom > top);
        for label in after {
            let (from, to) = place(&b, label);
            assert!(
                to < top || from > bottom,
                "{label}: {from} {to}, {top} {bottom}"
            );
        }
    }
}

// The question lost width to the buttons. Its white text was drawn outside the
// box, over the content behind it, and both buttons moved once pressed.
#[test]
fn the_button_that_goes_on_is_whole_inside_the_question_and_stays_where_it_is() {
    let b = Bench::new();
    let place = |b: &Bench, label: &str| {
        b.screen();
        // the question is on top of the screen, which may have a button with
        // the same text
        let one = ElementHandle::find_by_accessible_label(&b.win, label).last();
        let one = one.unwrap_or_else(|| panic!("no «{label}»"));
        (one.absolute_position().x, one.size().width)
    };
    let right = |b: &Bench| {
        let width = b.win.window().size().width as f32 / b.win.window().scale_factor();
        width / 2.0 + 384.0 / 2.0 - 24.0
    };
    let me = b.clone();
    defragment(&b, 1000, move |_, send| {
        send(progress(400, 1.0));
        me.go(|a| async move { a.close_requested().await });
        let (keep, stop) = (place(&me, "Seguir"), place(&me, "Detener y cerrar"));
        assert!(stop.1 > 100.0, "{stop:?}");
        assert!(stop.0 > keep.0 + keep.1, "{keep:?} {stop:?}");
        assert!((stop.0 + stop.1 - right(&me)).abs() < 1.0, "{stop:?}");
        let label = "Detener y cerrar";
        let button = ElementHandle::find_by_accessible_label(&me.win, label).next();
        button.unwrap().invoke_accessible_default_action();
        me.settle();
        assert!(me.app.data().closing);
        assert_eq!(place(&me, "Seguir"), keep);
        assert_eq!(place(&me, "Deteniendo…").1, stop.1);
        Ok(3)
    });
}

/// The element that receives the keys is on top of the box and took the first
/// click.
#[test]
fn the_first_click_on_the_box_of_a_checkbox_or_a_switch_counts() {
    let click = |b: &Bench, label: &str| {
        b.screen();
        let control = ElementHandle::find_by_accessible_label(&b.win, label).next();
        let at = control.unwrap().absolute_position();
        let position = LogicalPosition::new(at.x + 8.0, at.y + 10.0);
        let button = PointerEventButton::Left;
        let window = b.win.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        b.settle();
    };
    let b = Bench::unopened();
    click(&b, "Incluir discos no extraíbles");
    assert!(b.app.data().show_all);
    let b = Bench::new();
    // with a single gap there is nothing to gather
    never_says(&b.screen(), "Agrupar también el espacio libre");
    b.engine(|args, send| {
        check(args, &mut |e| match e["event"] == "info" {
            true => send(with(e, json!({ "free_pieces": 2 }))),
            false => send(e),
        })
    });
    b.go(|a| async move { a.analyze().await });
    click(&b, "Agrupar también el espacio libre");
    assert!(b.app.data().consolidate);
    b.win.global::<Act>().invoke_open_copy();
    click(&b, "Reemplazar si ya existe");
    assert!(b.app.data().copy_overwrite);
}

// From the copy screen, the second click landed on "Drives". That released the
// drive, and the user had to enter the password and wait for the whole reading
// again.
#[test]
fn a_double_click_on_back_goes_back_one_screen() {
    let b = Bench::new();
    b.choose(usb());
    b.app.open_copy();
    b.settle();
    let act = b.win.global::<Act>();
    act.invoke_back();
    b.settle();
    act.invoke_back();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Analysis);
    b.advance(1.0);
    act.invoke_back();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Drives);
}

// A small file is copied between the two clicks. The second click took the user
// to an empty queue that said nothing about the file.
#[test]
fn a_double_click_on_copy_ends_on_what_was_copied() {
    let b = Bench::new();
    b.sys().sizes.borrow_mut().insert("/a".into(), 1000);
    *b.sys().pick.borrow_mut() = Rc::new(|_| now(Ok(vec!["/a".into()])));
    b.app.open_copy();
    b.go(|a| async move { a.pick_copy_sources().await });
    let act = b.win.global::<Act>();
    act.invoke_go();
    b.settle();
    act.invoke_go();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Result);
}

// The text referred to a box that was out of sight, under "It fits in one
// piece".
#[test]
fn a_file_that_is_there_already_is_replaced_with_the_same_button() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |send| {
        send(error("exists"));
        send(json!({ "event": "done", "exit": 1 }));
        Ok(1)
    });
    b.app.open_copy();
    let said = b.screen();
    says(&said, "Reemplazar y copiar");
    never_says(&said, "Cabe en una pieza");
    let asked = Rc::new(RefCell::new(vec![]));
    let seen = asked.clone();
    b.engine(move |args, send| {
        seen.borrow_mut().extend_from_slice(args);
        check(args, send)
    });
    b.advance(1.0);
    b.win.global::<Act>().invoke_go();
    says(&b.screen(), "No reemplazar");
    assert!(asked.borrow().is_empty(), "it asks first");
    b.win.global::<Act>().invoke_answer_replace(true);
    b.settle();
    assert!(asked.borrow().iter().any(|a| a == "--overwrite"));
    // it stayed on top of the work and its result, and nothing could be pressed
    assert!(!b.win.global::<State>().get_replace_ask());
}

// After the user stopped the copy, perhaps on second thoughts, the next press
// erased the old file without warning.
#[test]
fn a_replacement_that_was_stopped_is_asked_about_again() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |send| {
        send(error("exists"));
        Ok(1)
    });
    b.engine(|args, send| match &*args[0] {
        "copy" => Ok(3),
        _ => check(args, send),
    });
    b.go(|a| async move { a.copy_replacing().await });
    assert_eq!(b.app.data().screen, Screen::Result);
    b.app.open_copy();
    assert!(b.app.data().copy_queue.iter().all(|f| !f.replace));
    says(&b.screen(), "Reemplazar y copiar"); // and the app knows that it is there
}

// The confirmation stayed in the queue. After a failure, pressing the button
// again wrote over the file with no warning on the screen.
#[test]
fn a_replacement_that_failed_is_asked_about_again() {
    for code in ["gap_taken", "source_io", "io", "no_space", "not_open"] {
        let b = Bench::new();
        copy(&b, &[("/a", 1000)], |send| {
            send(error("exists"));
            Ok(1)
        });
        let runs = Rc::new(RefCell::new(vec![]));
        let seen = runs.clone();
        b.engine(move |args, send| match &*args[0] {
            "copy" => {
                seen.borrow_mut().push(args.to_vec());
                send(error(code));
                Ok(1)
            }
            _ => check(args, send),
        });
        b.go(|a| async move { a.copy_replacing().await });
        b.go(|a| async move { a.copy().await }); // whatever screen it was left on
        let runs = runs.borrow();
        let over = |r: &Vec<String>| r.contains(&"--overwrite".into());
        assert!(over(&runs[0]), "{code}");
        assert!(runs.len() > 1 && !over(runs.last().unwrap()), "{code}");
        b.app.open_copy();
        assert!(b.app.data().copy_queue.iter().all(|f| !f.replace));
    }
}

// It blamed the file on the computer, which was still in its place.
#[test]
fn a_destination_that_is_gone_is_not_a_missing_file() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |send| {
        send(error("no_such_file"));
        Ok(1)
    });
    b.app.open_copy();
    says(&b.screen(), "La carpeta de destino ya no está");
}

// The second half of a double click on «Formatear…» also opened its question,
// with a format nobody had chosen.
#[test]
fn a_double_click_on_format_does_not_reach_the_question() {
    let b = Bench::new();
    b.engine(anything);
    b.advance(1.0);
    b.win.global::<Act>().invoke_open_format();
    b.settle();
    b.win.global::<Act>().invoke_go();
    assert!(!b.app.data().format_ask);
}

// The question could be asked with the system's dialog open, and the files that
// came from that dialog left it asking about none.
#[test]
fn choosing_more_files_closes_the_question_about_the_ones_there_were() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |send| {
        send(error("exists"));
        Ok(1)
    });
    b.app.ask_replace(true);
    b.go(|a| async move { a.pick_copy_sources().await });
    assert!(!b.app.data().replace_ask);
}

// The user is asked about one file. Another one added later, which was also on
// the drive already, was erased without warning.
#[test]
fn only_the_files_it_asked_about_are_replaced() {
    let b = Bench::new();
    copy(&b, &[("/a", 1000)], |send| {
        send(error("exists"));
        Ok(1)
    });
    *b.sys().pick.borrow_mut() = Rc::new(|_| now(Ok(vec!["/b".into()])));
    b.go(|a| async move { a.pick_copy_sources().await });
    let runs = Rc::new(RefCell::new(vec![]));
    let seen = runs.clone();
    b.engine(move |args, send| {
        if args[0] != "copy" {
            return check(args, send);
        }
        let over = args.iter().any(|a| a == "--overwrite");
        seen.borrow_mut().push((args[args.len() - 2].clone(), over));
        if over {
            return Ok(0);
        }
        send(error("exists"));
        Ok(1)
    });
    b.go(|a| async move { a.copy_replacing().await });
    let asked: Vec<_> = runs.borrow().clone();
    assert_eq!(asked, [("/a".into(), true), ("/b".into(), false)]);
    // and in another folder it is a different file
    b.app.open_copy();
    b.app.set_copy_dest("/x");
    assert!(b.app.data().copy_queue.iter().all(|f| !f.replace));
}

// It said that all the files fitted and, once pressed, that they could not be
// copied. Then it offered to replace the folder.
#[test]
fn a_name_that_cannot_be_is_said_before_copying() {
    let b = Bench::unopened();
    b.engine(|args, send| {
        send(json!({ "event": "folder", "path": "/Fotos" }));
        check(args, send)
    });
    b.open_image("usb.img");
    for (path, why) in [
        ("/home/fotos", "Hay una carpeta con ese nombre"),
        ("/home/a?.txt", "no vale en FAT"),
    ] {
        *b.sys().pick.borrow_mut() = Rc::new(move |_| now(Ok(vec![path.into()])));
        b.app.open_copy();
        b.go(|a| async move { a.pick_copy_sources().await });
        let said = b.screen();
        says(&said, why);
        never_says(&said, "Cabe en una pieza");
        assert!(!b.win.global::<State>().get_go_enabled());
        b.app.remove_copy_source(path);
    }
}

fn plug(b: &Bench, serial: u8) {
    *b.sys().plugged.borrow_mut() = Identity {
        bytes: 1000,
        volume: vec![serial],
    };
    b.sys().held.set(false); // the previous one is gone
}

// After accepting, and while the system asked for the drive, the fields could
// still be changed. What was formatted was not what the question had said.
#[test]
fn what_is_formatted_is_what_was_agreed_to() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.engine(anything);
    b.choose(usb());
    b.go(|a| async move { a.open_format().await });
    b.app.set_format_label("ALFA".into());
    let sent = Rc::new(RefCell::new(vec![]));
    let s = sent.clone();
    b.engine(move |args, send| {
        if args[1] == "-y" {
            *s.borrow_mut() = args.to_vec();
        }
        anything(args, send)
    });
    plug(&b, 1);
    let (answer, open) = later();
    let open = RefCell::new(Some(open));
    *b.sys().open.borrow_mut() = Rc::new(move |_| open.take().unwrap_or_else(|| now(Ok(()))));
    b.go(|a| async move { a.format().await });
    says(&b.screen(), "te pide permiso");
    assert!(b.win.global::<State>().get_busy()); // the fields are disabled
    b.app.set_format_label("OTRO".into());
    // «Stop and close» would turn into «Finish and close» under the pointer
    b.go(|a| async move { a.close_requested().await });
    assert!(b.app.data().close_asked);
    answer.try_send(Ok(())).unwrap();
    b.settle();
    assert!(!b.app.data().close_asked);
    assert!(sent.borrow().contains(&"ALFA".to_string()), "{sent:?}");
}

// The serial number is written before the last step that can fail, so every
// retry said that it was another drive.
#[test]
fn a_format_that_failed_with_the_new_number_written_can_be_tried_again() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.engine(anything);
    b.choose(usb());
    b.go(|a| async move { a.open_format().await });
    let (me, first) = (b.clone(), Cell::new(true));
    b.engine(move |args, send| {
        if args[1] == "-y" && first.replace(false) {
            me.sys().plugged.borrow_mut().volume = vec![2];
            send(json!({ "event": "format", "fs": "exFAT", "label": "", "cluster_size": 1000 }));
            send(error("io"));
            return Ok(2);
        }
        anything(args, send)
    });
    b.go(|a| async move { a.format().await });
    assert_eq!(code(&b.app.data().format_problem), "io");
    b.go(|a| async move { a.format().await });
    assert!(b.app.data().formatted.is_some());
}

// If the drive was swapped for one without a name before the list was read
// again, it was shown with the name of the first one, also in the question
// about erasing it.
#[test]
fn a_drive_with_no_name_does_not_take_that_of_the_one_before() {
    let b = Bench::unopened();
    b.engine(|args, send| {
        check(args, &mut |e| {
            send(match e["event"] == "info" {
                true => with(e, json!({ "label": "" })),
                false => e,
            })
        })
    });
    b.choose(usb());
    assert_eq!(b.app.data().drive_name(), "/dev/sdb1");
}

// If it was pressed while the screen was closing, the dialog opened with no
// drive, and choosing a file crashed the app.
#[test]
fn copying_does_not_open_without_a_drive() {
    let b = Bench::new();
    back(&b);
    b.win.global::<Act>().invoke_open_copy();
    b.settle();
    assert_eq!(b.app.data().screen, Screen::Drives);
}

// The drive was unplugged and another one took the same device name. The
// question named the first one, and the second was erased.
#[test]
fn another_drive_under_the_same_name_is_not_touched() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.choose(usb());
    b.app.open_copy();
    let runs = Rc::new(RefCell::new(vec![]));
    let gone = |b: &Bench| {
        let (seen, n) = (runs.clone(), Cell::new(0));
        b.engine(move |args, send| {
            if n.replace(n.get() + 1) == 0 {
                return Err("not_open".into());
            }
            seen.borrow_mut().push(args[0].clone());
            check(args, send)
        });
    };
    gone(&b);
    plug(&b, 2);
    b.go(|a| async move { a.make_plan().await });
    assert_eq!(code(&b.app.data().problem), "other_drive");
    b.go(|a| async move { a.open_format().await });
    assert_eq!(code(&b.app.data().format_problem), "other_drive");
    b.go(|a| async move { a.analyze().await });
    says(&b.screen(), "Esta no es la unidad que elegiste");
    assert!(runs.borrow().is_empty());
    // the first drive is back, so it continues
    plug(&b, 1);
    b.go(|a| async move { a.analyze().await });
    assert!(b.app.data().analysis.is_some());
}

// If it is interrupted while the new serial number is written, the drive cannot
// be told from another one of the same size. It has to be chosen from the list,
// which says which one it is.
#[test]
fn after_a_format_cut_off_a_drive_with_another_number_is_not_formatted() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.choose(usb());
    let formats = Rc::new(Cell::new(0));
    let n = formats.clone();
    b.engine(move |args, send| {
        if args[0] != "format" || args[1] == "-n" {
            return check(args, send);
        }
        n.set(n.get() + 1);
        send(json!({ "event": "format", "fs": "exFAT", "label": "", "cluster_size": 1000 }));
        send(error("io"));
        Ok(2)
    });
    b.go(|a| async move { a.open_format().await });
    b.go(|a| async move { a.format().await });
    plug(&b, 2);
    b.go(|a| async move { a.format().await });
    assert_eq!(formats.get(), 1);
    says(&b.screen(), "vuelve a la lista y elige esta");
    back(&b);
    b.choose(usb());
    assert!(b.app.data().analysis.is_some());
}

// Formatting gives the drive another serial number, but it is still the one
// chosen.
#[test]
fn a_drive_just_formatted_is_still_the_one_chosen() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.choose(usb());
    b.engine(anything);
    b.go(|a| async move { a.open_format().await });
    let me = b.clone();
    b.engine(move |args, send| {
        if args[0] == "format" {
            plug(&me, 2);
        }
        anything(args, send)
    });
    b.go(|a| async move { a.format().await });
    assert!(b.app.data().formatted.is_some());
    plug(&b, 3);
    b.go(|a| async move { a.analyze().await });
    assert_eq!(code(&b.app.data().problem), "other_drive");
}

// It said "The rest are still in the queue", but going back to plug the drive
// in emptied the queue.
#[test]
fn the_queue_waits_for_its_drive_and_is_not_for_another() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.choose(usb());
    queue(&b, 1000);
    back(&b);
    b.choose(usb());
    assert_eq!(b.app.data().copy_queue.len(), 1);
    back(&b);
    plug(&b, 2);
    b.choose(usb());
    assert!(b.app.data().copy_queue.is_empty());
}

// The files copied before the failure were on the first drive, and the app said
// that the second one had them.
#[test]
fn what_was_copied_to_a_drive_is_not_said_of_the_next_one() {
    let b = Bench::unopened();
    plug(&b, 1);
    b.choose(usb());
    let n = Cell::new(0);
    copy(
        &b,
        &[("/a", 1000), ("/b", 1000), ("/c", 1000)],
        move |send| {
            if n.replace(n.get() + 1) == 0 {
                return Ok(0);
            }
            send(error("io"));
            Ok(1)
        },
    );
    says(&b.screen(), "Copiados antes del fallo: 1 de 3");
    back(&b);
    plug(&b, 2);
    *b.sys().open.borrow_mut() = Rc::new(|_| now(Err("in_use: Fotos: busy".into())));
    b.choose(usb());
    assert!(b.app.data().problem.is_some());
    never_says(&b.screen(), "Copiados antes del fallo");
}

// It asked the user to repair the drive with the system but kept it open:
// "Device or resource busy".
#[test]
fn a_damaged_drive_is_let_go_of_for_the_repair_it_asks_for() {
    let b = Bench::unopened();
    let left = Rc::new(Cell::new(0));
    let n = left.clone();
    *b.sys().release.borrow_mut() = Rc::new(move |_| {
        n.set(n.get() + 1);
        now(Ok(()))
    });
    b.engine(|_, send| {
        send(error("inconsistent"));
        Ok(1)
    });
    b.choose(usb());
    assert_eq!(left.get(), 1);
    says(&b.screen(), if cfg!(windows) { "chkdsk" } else { "fsck" });
}

// With "/Carpeta 0777", the space selected the first folder that starts like
// that.
#[test]
fn a_space_in_the_name_typed_does_not_choose_the_folder() {
    let b = Bench::unopened();
    b.engine(|args, send| {
        for path in ["/Disco uno", "/Disco dos"] {
            send(json!({ "event": "folder", "path": path }));
        }
        check(args, send)
    });
    b.open_image("usb.img");
    b.app.open_copy();
    b.screen();
    let label = "Carpeta de destino en USB: / (carpeta principal)";
    let select = ElementHandle::find_by_accessible_label(&b.win, label).next();
    let select = select.unwrap();
    select.invoke_accessible_expand_action();
    b.screen();
    for text in ["/", "d", "i", "s", "c", "o", " ", "u"] {
        let text: slint::SharedString = text.into();
        let window = b.win.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
    b.settle();
    assert_eq!(b.app.data().copy_dest, "/");
    let text: slint::SharedString = slint::platform::Key::Return.into();
    b.win
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text });
    b.settle();
    assert_eq!(b.app.data().copy_dest, "/Disco uno");
}

// The arrow counted as a typed character, and the space as part of the name.
#[test]
fn a_space_right_after_an_arrow_chooses_the_option() {
    let b = Bench::unopened();
    b.engine(|args, send| {
        send(json!({ "event": "folder", "path": "/Disco uno" }));
        check(args, send)
    });
    b.open_image("usb.img");
    b.app.open_copy();
    b.screen();
    let label = "Carpeta de destino en USB: / (carpeta principal)";
    let select = ElementHandle::find_by_accessible_label(&b.win, label).next();
    select.unwrap().invoke_accessible_expand_action();
    b.screen();
    for text in [slint::platform::Key::DownArrow.into(), " ".into()] {
        let text: slint::SharedString = text;
        let window = b.win.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
    b.settle();
    assert_eq!(b.app.data().copy_dest, "/Disco uno");
}

#[test]
fn a_press_soon_after_coming_to_the_copy_starts_it() {
    let b = Bench::new();
    b.sys().sizes.borrow_mut().insert("/a".into(), 1000);
    *b.sys().pick.borrow_mut() = Rc::new(|_| now(Ok(vec!["/a".into()])));
    b.win.global::<Act>().invoke_open_copy();
    b.win.global::<Act>().invoke_pick_files();
    b.settle();
    b.advance(0.6); // choosing takes longer than a double click
    b.win.global::<Act>().invoke_go();
    assert_eq!(b.app.data().screen, Screen::Progress);
}

#[test]
fn a_letter_too_many_in_the_middle_of_the_name_does_not_push_out_the_last() {
    let b = Bench::new();
    b.engine(anything);
    let act = b.win.global::<Act>();
    act.invoke_open_format();
    b.settle();
    let typed = |before: &str, after: &str| {
        act.invoke_set_label(before.into());
        act.invoke_set_label(after.into());
        b.win.global::<State>().get_label().to_string()
    };
    assert_eq!(typed("ABCDEFGHIJK", "ABCXDEFGHIJK"), "ABCDEFGHIJK");
    assert_eq!(typed("ABCDEFGHIJK", "ABCDEFGHIJKX"), "ABCDEFGHIJK");
    // pasted text is inserted up to the limit
    assert_eq!(typed("ABCDEFGHI", "ABxyzCDEFGHI"), "ABxyCDEFGHI");
    // and a character that takes two units is not split
    assert_eq!(typed("ABCDEFGHIJ", "A😀BCDEFGHIJ"), "ABCDEFGHIJ");
    assert_eq!(typed("AB", "AXB"), "AXB");
}

/// The map kept animating behind the repair screen, which paints nothing.
#[test]
fn a_screen_without_a_map_asks_for_no_frames_an_open_window_must_not_use_the_processor() {
    let b = Bench::new();
    let moving = || b.win.global::<crate::Map>().get_moving();
    assert!(moving(), "the map comes in");
    b.engine(|args, send| {
        send(warning("journal"));
        check(args, send)
    });
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Recover);
    b.screen();
    assert!(!moving());
    b.engine(check);
    b.choose(usb());
    assert_eq!(b.app.data().screen, Screen::Analysis);
    assert!(moving());
}
