// SPDX-License-Identifier: MIT
//! Every screen and state of the app with made-up data, without a drive:
//!   cargo run --example pantallas -- analysis --dark --en
//!   cargo run --example pantallas -- copy-long --shot /tmp/copy.png --scale 2 --small
//! Without a name, or with a wrong one, it lists them. `--shot` paints without
//! a window, after `--do "click:x,y key:Tab wait:300"`, if given.
#![allow(dead_code)]
slint::include_modules!();
#[path = "../src/i18n.rs"]
mod i18n;
#[path = "../src/map.rs"]
mod map;

use i18n::{bytes, num, seek, t, tn, tv};
use map::{MapPanel, Shown};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, Global, LogicalPosition, Model, ModelRc, Rgb8Pixel};
use slint::{SharedString, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

const LONG: &str = "Vacaciones_en_la_montaña_con_toda_la_familia_y_los_vecinos_del_quinto_copia_de_seguridad_definitiva_version_final_revisada_por_segunda_vez_con_todas_las_fotos_sin_borrar_ninguna_0123456789_0123456789.iso";

fn list<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}
fn s(x: impl AsRef<str>) -> SharedString {
    x.as_ref().into()
}

fn cells(n: usize, classes: &[u8]) -> Vec<u8> {
    let mut seed = 7u32;
    let mut out = vec![];
    while out.len() < n {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let class = classes[(seed >> 16) as usize % classes.len()];
        out.extend(std::iter::repeat_n(class, 1 + (seed >> 24) as usize % 9));
    }
    out.truncate(n);
    out
}

fn drive(device: &str, name: &str, fs: &str, size: f64, at: &str, kind: DriveKind) -> Drive {
    let place = if at.is_empty() {
        t("drives.notMounted").into()
    } else {
        tv("drives.mountedAt", &[("a", at.into())])
    };
    Drive {
        device: s(device),
        name: s(name),
        fs: s(fs),
        size: s(bytes(size)),
        place: s(&place),
        place_short: s(place),
        place_full: s(at),
        kind,
    }
}
fn note(icon: Glyph, tone: Tone, strong: &str, text: &str) -> Note {
    Note {
        icon,
        tone,
        strong: s(strong),
        text: s(text),
    }
}
fn notice(icon: Glyph, title: &str, text: &str) -> Notice {
    Notice {
        icon,
        warning: icon == Glyph::Warning,
        destructive: false,
        title: s(t(title)),
        text: s(t(text)),
    }
}
fn figure(label: &str, value: String) -> Figure {
    Figure {
        label: s(t(label)),
        value: s(value),
        ..Default::default()
    }
}
fn ran(label: &str, kind: FigureKind, from: f32, to: f32) -> Figure {
    let f = |n: f32| {
        if kind == FigureKind::Num {
            num(n.into())
        } else {
            bytes(n.into())
        }
    };
    Figure {
        label: s(t(label)),
        was: s(f(from)),
        value: s(f(to)),
        kind,
        from,
        to,
    }
}
fn fault(title: &str, code: &str, details: &str) -> Fault {
    Fault {
        title: s(t(title)),
        text: s(tv(code, &[("a", "/dev/sdb1".into())])),
        details: s(details),
    }
}
fn file(path: &str, pieces: u32, size: f64) -> FileRow {
    let (dir, name) = path.rsplit_once('/').unwrap();
    let pieces = tv("analysis.pieces", &[("n", pieces.to_string())]);
    FileRow {
        path: s(path),
        name: s(name),
        dir: s(if dir.is_empty() { "/" } else { dir }),
        pieces: s(pieces),
        size: s(bytes(size)),
    }
}
fn copy_row(name: &str, size: f64, dir: &str, why: &str) -> CopyRow {
    CopyRow {
        path: s(format!("{dir}/{name}")),
        name: s(name),
        place: s(tv("copy.in", &[("a", bytes(size)), ("b", dir.into())])),
        why: s(t(why)),
        remove_label: s(tv("copy.remove", &[("a", name.into())])),
    }
}
fn option(text: &str, why: &str) -> PickerOption {
    PickerOption {
        label: s(text),
        description: s(t(why)),
        disabled: !why.is_empty(),
    }
}

fn header(st: &State, back: &str, name: &str) {
    st.set_back_label(s(t(back)));
    st.set_back_enabled(true);
    st.set_name(s(name));
    st.set_fs(s("exFAT"));
    st.set_size(s(bytes(32e9)));
    st.set_device(s("/dev/sdb1"));
    st.set_cell_note(s(tv("map.cell", &[("a", bytes(15.7e6))])));
    st.set_map_label(s(tv("map.aria", &[("a", name.into())])));
}
fn facts(st: &State) {
    let fact = |title: &str, value: String, note: String| Fact {
        title: s(t(title)),
        value: s(value),
        note: s(note),
    };
    st.set_facts(list(vec![
        fact(
            "facts.capacity",
            bytes(32e9),
            tv("facts.clusters", &[("a", "32 KB".into())]),
        ),
        fact("facts.used", bytes(19.4e9), i18n::percent(0.609)),
        fact(
            "facts.content",
            tn(12237, "facts.files1", "facts.files"),
            tn(486, "facts.folders1", "facts.folders"),
        ),
        fact(
            "facts.free",
            bytes(12.6e9),
            tv("facts.holes", &[("n", num(1225.)), ("a", bytes(524e6))]),
        ),
    ]));
}
fn legend(st: &State, maps: &MapPanel, keys: &[(&str, map::Swatch)]) {
    st.set_legend(list(
        keys.iter()
            .map(|(k, c)| Swatch {
                label: s(t(k)),
                image: maps.swatch(*c, false),
            })
            .collect(),
    ));
}

const NAMES: &str = "drives drives-one drives-many drives-loading drives-empty drives-no-udisks drives-fault drives-not-mounted \
analysis analysis-reading analysis-none analysis-long analysis-all analysis-fault analysis-cut \
plan plan-computing plan-nothing plan-stuck progress progress-stopping progress-finishing progress-copy \
result result-stopped result-copy result-some recover recover-cut recover-fault dirty \
copy copy-empty copy-long copy-fault format format-reading format-fault format-going format-ask close close-waiting";

fn show(app: &AppWindow, maps: &MapPanel, name: &str) {
    use map::Swatch::{Class, Mark, Target};
    let st = State::get(app);
    st.set_version(s("1.7.0"));
    st.set_drives_loading(false);
    let map = |classes: &[u8]| {
        maps.show(Some((
            "/dev/sdb1",
            Shown {
                cells: cells(2032, classes),
                live: classes.contains(&4),
                ..Default::default()
            },
        )));
    };
    let base = [
        ("cls.1", Class(1)),
        ("cls.2", Class(2)),
        ("cls.0", Class(0)),
    ];
    let mixed = [1, 1, 2, 1, 0, 2, 1, 1, 0];
    match name.split('-').next().unwrap() {
        "drives" => {
            st.set_screen(Screen::Drives);
            maps.show(None);
            let mut all = vec![
                drive(
                    "/dev/sdb1",
                    "PENDRIVE",
                    "exFAT",
                    32e9,
                    "/media/usuario/PENDRIVE",
                    DriveKind::Usb,
                ),
                drive(
                    "/dev/mmcblk0p1",
                    "SD_CAMARA",
                    "FAT32",
                    134e6,
                    "/media/usuario/SD_CAMARA",
                    DriveKind::Sd,
                ),
                drive(
                    "/dev/sdc1",
                    if name == "drives-many" {
                        "Cañón 写真🎮"
                    } else {
                        t("drives.noName")
                    },
                    "exFAT",
                    67.1e6,
                    "",
                    DriveKind::Disk,
                ),
            ];
            match name {
                "drives-loading" => return st.set_drives_loading(true),
                "drives-empty" => return,
                "drives-no-udisks" => return st.set_no_udisks(true),
                "drives-fault" => return st.set_drives_fault(fault("drives.error", "err.io", "org.freedesktop.UDisks2.Error.Failed: Timed out")),
                "drives-one" => all.truncate(1),
                "drives-many" => {
                    let image = "/home/usuario/Imágenes de disco/Copia de seguridad del portátil viejo.img";
                    all.push(drive(image, LONG, "FAT32", 999.9e9, LONG, DriveKind::Disk));
                    all.extend((0..8).map(|i| drive(&format!("/dev/sd{i}1"), &format!("DISCO {i}"), "FAT32", 1e12, "/media/usuario/DISCO", DriveKind::Usb)));
                }
                "drives-not-mounted" => st.set_not_mounted(Fault {
                    title: s(tv("drives.notMountedAgain", &[("a", "PENDRIVE".into())])),
                    ..fault("", "err.remount_failed", "Error mounting /dev/sdb1 at /media/usuario/PENDRIVE: wrong fs type, bad option, bad superblock")
                }),
                _ => {}
            }
            st.set_drives(list(all));
        }
        "analysis" => {
            header(
                &st,
                "top.drives",
                if name == "analysis-long" {
                    LONG
                } else {
                    "PENDRIVE"
                },
            );
            st.set_can_reanalyze(true);
            st.set_go_enabled(true);
            match name {
                "analysis-reading" => {
                    st.set_busy(true);
                    st.set_can_reanalyze(false);
                    st.set_back_enabled(false);
                    st.set_cell_note(s(""));
                    st.set_map_empty(s(t("map.reading")));
                    map(&[0]);
                    st.set_title(s(t("analysis.reading")));
                    st.set_lead(s(t("analysis.readingLead")));
                    st.set_go_label(s(t("analysis.cancel")));
                    st.set_figures(list(vec![figure("progress.elapsed", "0:07".into())]));
                }
                "analysis-fault" | "analysis-cut" => {
                    map(&[0]);
                    st.set_map_dim(true);
                    st.set_map_empty(s(t("map.noData")));
                    st.set_cell_note(s(""));
                    st.set_go_label(s(t("error.retry")));
                    if name == "analysis-cut" {
                        st.set_fault(fault("error.work", "err.busy", "EBUSY"));
                        st.set_remarks(list(vec![
                            s(tv("copy.cut", &[("a", "3".into()), ("b", "7".into())])),
                            s(t("result.mountLater")),
                        ]));
                    } else {
                        let report = format!(
                            "FAT chain of {LONG} runs into a free cluster\n{}",
                            "line of the engine's report\n".repeat(20)
                        );
                        st.set_fault(fault("error.read", "err.inconsistent", &report));
                        st.set_other_label(s(t("analysis.format")));
                    }
                }
                _ => {
                    map(if name == "analysis-none" {
                        &[1, 1, 0]
                    } else {
                        &mixed
                    });
                    legend(&st, maps, &[&base[..], &[("cls.3long", Class(3))]].concat());
                    facts(&st);
                    st.set_analysis_ready(true);
                    st.set_can_copy(true);
                    st.set_go_label(s(t("analysis.defrag")));
                    if name == "analysis-none" {
                        st.set_title(s(t("analysis.title0")));
                        st.set_lead(s(t("analysis.lead0")));
                        return st.set_screen(Screen::Analysis);
                    }
                    st.set_title(s(tn(1115, "analysis.title1", "analysis.title")));
                    st.set_lead(s(tv(
                        "analysis.lead",
                        &[("a", bytes(129e6)), ("n", num(2296.))],
                    )));
                    let mut files = vec![
                        file("/DEEP/a/F0186.BIN", 118, 6.3e6),
                        file("/DEEP/a/b/n141", 96, 5.6e6),
                        file("/DEEP/n205", 96, 5.2e6),
                        file("/F0000.BIN", 90, 6.2e6),
                        file("/DEEP/F0120.BIN", 88, 5.3e6),
                    ];
                    st.set_more_label(s(tv("analysis.seeAll", &[("n", num(1115.))])));
                    if name == "analysis-long" {
                        st.set_notices(list(vec![
                            notice(Glyph::CircleCheck, "repaired.title", "repaired.kept"),
                            Notice {
                                text: s(tv(
                                    "formatted.body",
                                    &[("a", "exFAT".into()), ("b", bytes(65536.))],
                                )),
                                ..notice(Glyph::CircleCheck, "formatted.title", "formatted.body")
                            },
                            notice(Glyph::Warning, "analysis.badTitle", "analysis.badBody"),
                            notice(Glyph::Info, "analysis.solidTitle", "analysis.solidBody"),
                        ]));
                        files[0] = file(&format!("/{LONG}/{LONG}"), 118123, 6.3e9);
                    }
                    if name == "analysis-all" {
                        files.extend((0..995).map(|i| {
                            file(
                                &format!("/DEEP/file number {i} with a long name.dat"),
                                80,
                                5e6,
                            )
                        }));
                        st.set_more_label(s(t("analysis.seeFewer")));
                        st.set_listed_note(s(tv("analysis.listed", &[("n", num(1000.))])));
                    }
                    st.set_files(list(files));
                }
            }
            st.set_screen(Screen::Analysis);
        }
        "plan" => {
            header(&st, "top.analysis", "PENDRIVE");
            map(&mixed);
            legend(&st, maps, &base);
            facts(&st);
            st.set_go_enabled(true);
            let (title, lead) = match name {
                "plan-computing" => ("plan.computing", t("plan.computingLead").to_string()),
                "plan-nothing" => ("plan.nothing", t("plan.nothingLead").to_string()),
                "plan-stuck" => (
                    "plan.stuck",
                    format!(
                        "{} {}",
                        tn(3, "plan.failed1", "plan.failed"),
                        t("plan.stuckRest")
                    ),
                ),
                _ => ("plan.title", t("plan.lead").to_string()),
            };
            st.set_title(s(t(title)));
            st.set_lead(s(lead));
            match name {
                "plan-computing" => {
                    st.set_busy(true);
                    st.set_go_label(s(t("analysis.cancel")));
                }
                "plan-nothing" => {
                    st.set_go_label(s(t("analysis.copy")));
                    st.set_go_outline(true);
                }
                "plan" => {
                    st.set_figures(list(vec![
                        figure("plan.files", num(115.)),
                        figure("plan.packed", num(380.)),
                        figure("plan.bytes", bytes(322e6)),
                        figure("plan.steps", num(1495.)),
                    ]));
                    st.set_plan_note(s(format!(
                        "{} {}",
                        tn(12, "plan.mark1", "plan.mark"),
                        tn(1, "plan.failed1", "plan.failed")
                    )));
                    st.set_notes(list(vec![
                        note(Glyph::Disk, Tone::Plain, "", t("plan.unmount")),
                        note(Glyph::Check, Tone::Plain, "", t("plan.verify")),
                        note(Glyph::Hand, Tone::Plain, "", t("plan.stop")),
                        note(
                            Glyph::Warning,
                            Tone::Plain,
                            t("plan.unplug"),
                            t("plan.unplugRest"),
                        ),
                    ]));
                    st.set_go_label(s(t("plan.go")));
                }
                _ => {}
            }
            st.set_screen(Screen::Plan);
        }
        "progress" => {
            header(&st, "top.drives", "PENDRIVE");
            st.set_back_enabled(false);
            map(&[1, 1, 0, 1, 4, 1, 5, 0, 2]);
            legend(
                &st,
                maps,
                &[
                    &base[..],
                    &[
                        ("cls.3", Class(3)),
                        ("cls.4", Class(4)),
                        ("cls.5", Class(5)),
                    ],
                ]
                .concat(),
            );
            st.set_title(s(t(match name {
                "progress-stopping" => "progress.stoppingTitle",
                "progress-copy" => "progress.copyTitle",
                _ => "progress.title",
            })));
            st.set_percent(0.58);
            st.set_percent_text(s(i18n::percent(0.58)));
            st.set_of_below(name == "progress-copy");
            st.set_of_text(s(tv(
                if name == "progress-copy" {
                    "progress.verified"
                } else {
                    "progress.of"
                },
                &[("a", bytes(187e6)), ("b", bytes(322e6))],
            )));
            st.set_stopping(name == "progress-stopping");
            st.set_lead(s(t(match name {
                "progress-stopping" => "progress.stoppingHelp",
                "progress-copy" => "progress.stopCopyHelp",
                _ => "progress.stopHelp",
            })));
            st.set_go_label(s(t(if name == "progress-stopping" {
                "progress.stopping"
            } else {
                "progress.stop"
            })));
            st.set_go_enabled(!matches!(name, "progress-stopping" | "progress-finishing"));
            st.set_phase(s(t(if name == "progress-finishing" {
                "progress.finishing"
            } else {
                "phase.consolidate"
            })));
            if name != "progress-finishing" {
                st.set_file(s(if name == "progress-copy" {
                    LONG
                } else {
                    "file number 32 with a long name.dat"
                }));
                st.set_file_dir(s("/DEEP/a/b"));
                st.set_file_full(s(format!("/DEEP/a/b/{LONG}")));
            }
            let of = |a: f64, b: f64| tv("progress.ofN", &[("a", num(a)), ("b", num(b))]);
            st.set_figures(list(vec![
                figure("progress.files", of(115., 115.)),
                figure("progress.step", of(1294., 1495.)),
                figure(
                    "progress.speed",
                    tv("progress.perSec", &[("a", bytes(16.3e6))]),
                ),
                figure("progress.elapsed", i18n::duration(21.)),
                figure("progress.left", i18n::roughly(10.)),
            ]));
            st.set_screen(Screen::Progress);
        }
        "result" => {
            header(&st, "top.drives", "PENDRIVE");
            st.set_can_reanalyze(true);
            map(&[1, 1, 1, 0]);
            legend(&st, maps, &base);
            facts(&st);
            st.set_go_label(s(t("analysis.copy")));
            st.set_go_enabled(true);
            st.set_go_outline(true);
            st.set_result_icon(Glyph::CircleCheck);
            st.set_result_tone(Tone::Primary);
            let mut notes = vec![note(
                Glyph::Check,
                Tone::Primary,
                "",
                t("result.consistent"),
            )];
            if matches!(name, "result-copy" | "result-some") {
                st.set_figures(list(vec![
                    figure("result.size", bytes(4.7e9)),
                    figure("progress.time", i18n::duration(83.)),
                ]));
                st.set_title(s(t("result.copyTitle")));
                st.set_lead(s(tv(
                    "result.copyLead",
                    &[("a", LONG.into()), ("b", "/".into())],
                )));
                if name == "result-some" {
                    st.set_result_icon(Glyph::Warning);
                    st.set_result_tone(Tone::Plain);
                    st.set_title(s(t("result.copySome")));
                    st.set_lead(s(tv(
                        "result.copyQueue",
                        &[("a", "2".into()), ("b", "4".into()), ("c", "/DEEP".into())],
                    )));
                    notes.push(note(
                        Glyph::Warning,
                        Tone::Plain,
                        "small.bin",
                        &format!("\n{}", t("err.exists")),
                    ));
                    notes.push(note(
                        Glyph::Warning,
                        Tone::Plain,
                        LONG,
                        &format!("\n{}", t("err.source_io")),
                    ));
                    st.set_go_label(s(t("result.copyRest")));
                }
            } else {
                st.set_title(s(t("result.done0")));
                st.set_lead(s(format!(
                    "{} {}",
                    tv("result.lead", &[("a", i18n::duration(38.))]),
                    t("result.mountLater")
                )));
                st.set_figures_compare(true);
                let mut figures = vec![
                    ran("result.fragFiles", FigureKind::Num, 115., 0.),
                    ran("result.holes", FigureKind::Num, 1225., 3.),
                    ran("result.largest", FigureKind::Bytes, 524e3, 104e6),
                    figure("result.copied", bytes(322e6)),
                ];
                if name == "result-stopped" {
                    st.set_result_icon(Glyph::Hand);
                    st.set_result_tone(Tone::Muted);
                    st.set_title(s(t("result.stoppedTitle")));
                    st.set_lead(s(format!(
                        "{} {} {}",
                        tv("result.stoppedLead", &[("a", i18n::duration(21.))]),
                        t("result.mountLater"),
                        t("result.canResume")
                    )));
                    figures[0] = ran("result.fragFiles", FigureKind::Num, 115., 40.);
                    notes.push(note(
                        Glyph::Warning,
                        Tone::Plain,
                        "",
                        &tn(3, "result.failed1", "result.failed"),
                    ));
                    notes.push(note(
                        Glyph::Warning,
                        Tone::Plain,
                        "",
                        &format!("{} {}", t("result.unread"), t("err.io")),
                    ));
                    st.set_go_label(s(t("result.resume")));
                    st.set_go_outline(false);
                }
                st.set_figures(list(figures));
            }
            st.set_notes(list(notes));
            st.set_screen(Screen::Result);
        }
        "recover" | "dirty" => {
            header(&st, "top.drives", "PENDRIVE");
            st.set_go_enabled(true);
            let step = |title: &str, text: &str| RecoverStep {
                title: s(t(title)),
                text: s(t(text)),
                ..Default::default()
            };
            if name == "dirty" {
                st.set_badge(s(t("dirty.badge")));
                st.set_headline(s(t("dirty.headline")));
                st.set_p1(s(t("dirty.p1")));
                st.set_p2_strong(s(t("dirty.p2strong")));
                st.set_p2(s(t("dirty.p2")));
                st.set_steps_title(s(t("dirty.how")));
                let tail = tv("dirty.linuxOr", &[("a", "fsck.exfat".into())]);
                st.set_steps(list(vec![
                    RecoverStep {
                        command: s("sudo fsck.vfat /dev/sdb1"),
                        tail: s(tail),
                        ..step("dirty.linux", "dirty.linuxHow")
                    },
                    step("dirty.mac", "dirty.macHow"),
                ]));
                st.set_title(s(t("dirty.title")));
                st.set_lead(s(t("dirty.lead")));
                st.set_go_label(s(t("top.reanalyze")));
            } else {
                st.set_badge(s(t("recover.badge")));
                st.set_headline(s(t("recover.headline")));
                st.set_p1(s(format!("{} {}", t("recover.p1"), t("recover.clean"))));
                st.set_p2_strong(s(t("recover.p2strong")));
                st.set_p2(s(t("recover.p2")));
                st.set_steps_title(s(t("recover.what")));
                st.set_steps_numbered(true);
                st.set_steps(list(vec![
                    step("recover.s1", "recover.s1b"),
                    step("recover.s2", ""),
                    step("recover.s3", "recover.s3b"),
                ]));
                st.set_go_label(s(t("recover.go")));
                if name == "recover-fault" {
                    st.set_fault(fault("recover.failed", "err.journal", ""));
                    st.set_go_label(s(t("error.retry")));
                } else {
                    st.set_title(s(t("recover.title")));
                    st.set_lead(s(t("recover.lead")));
                }
                if name == "recover-cut" {
                    st.set_fault(fault(
                        "error.work",
                        "err.io",
                        "EIO: Input/output error (os error 5)",
                    ));
                    st.set_remarks(list(vec![
                        s(t("recover.copied")),
                        s(tv("copy.cut", &[("a", "3".into()), ("b", "7".into())])),
                    ]));
                }
            }
            st.set_screen(Screen::Recover);
        }
        "copy" => {
            header(&st, "top.analysis", "PENDRIVE");
            let map = cells(2032, &mixed);
            let marks = map
                .chunks(8)
                .flat_map(|c| [(c.iter().all(|x| *x == 0)) as u8; 8])
                .collect();
            maps.show(Some((
                "/dev/sdb1",
                Shown {
                    cells: map,
                    targets: vec![(700, 790)],
                    marks: Some(marks),
                    ..Default::default()
                },
            )));
            legend(
                &st,
                maps,
                &[
                    &base[..],
                    &[("cls.3", Class(3)), ("cls.t", Target), ("cls.g", Mark)],
                ]
                .concat(),
            );
            facts(&st);
            st.set_go_label(s(t("copy.go")));
            st.set_dest_label(s(tv("copy.dest", &[("a", "PENDRIVE".into())])));
            let mut folders = vec![option(t("copy.root"), "")];
            folders.extend(
                (0..if name == "copy-long" { 900 } else { 5 })
                    .map(|i| option(&format!("/DEEP/carpeta {i}"), "")),
            );
            st.set_folders(list(folders));
            let home = "/home/usuario/Descargas";
            if name == "copy-long" {
                let mut q = vec![copy_row(
                    LONG,
                    4.7e9,
                    &format!("/{LONG}"),
                    "obstacle.no_space",
                )];
                q.extend((0..11).map(|i| {
                    copy_row(
                        &format!("imagen {i}.iso"),
                        7e8,
                        home,
                        if i == 2 { "obstacle.same_name" } else { "" },
                    )
                }));
                st.set_queue(list(q));
                st.set_verdict(note(
                    Glyph::CircleX,
                    Tone::Destructive,
                    &format!("{LONG}:"),
                    t("stops.no_space"),
                ));
                st.set_overwrite(true);
            } else if name != "copy-empty" {
                st.set_queue(list(vec![copy_row("small.bin", 98.3e3, home, "")]));
                st.set_gap_text(s(tv("copy.gapOf", &[("a", bytes(164e3))])));
                st.set_gap_nth(s(tv(
                    "copy.gapNth",
                    &[("n", "457".into()), ("m", "457".into())],
                )));
                st.set_gap_several(true);
                st.set_gap_last(true);
                st.set_verdict(note(Glyph::CircleCheck, Tone::Primary, t("copy.fits"), ""));
                st.set_go_enabled(true);
            }
            if name == "copy-fault" {
                st.set_fault(fault("copy.error", "err.gap_taken", "ENOSPC"));
                st.set_remarks(list(vec![s(t("result.mountLater"))]));
                st.set_gap_auto(true);
            }
            st.set_screen(Screen::Copy);
        }
        "format" => {
            header(&st, "top.analysis", "PENDRIVE");
            st.set_headline(s(tv("format.headline", &[("a", "PENDRIVE".into())])));
            st.set_title(s(t("format.title")));
            st.set_lead(s(t(match name {
                "format-reading" => "format.reading",
                "format-going" => "format.progressLead",
                "format-fault" => "format.half",
                _ => "format.lead",
            })));
            st.set_go_label(s(t(if name == "format-going" {
                "format.going"
            } else {
                "format.go"
            })));
            if name != "format-reading" {
                st.set_format_ready(true);
                st.set_go_enabled(name != "format-going");
                st.set_fs_options(list(vec![
                    FsOption {
                        name: s("exFAT"),
                        note: s(t("format.exfatShort")),
                        enabled: true,
                    },
                    FsOption {
                        name: s("FAT32"),
                        note: s(t("format.fat32Short")),
                        enabled: true,
                    },
                    FsOption {
                        name: s("NTFS"),
                        note: s(t("format.ntfsShort")),
                        enabled: true,
                    },
                ]));
                st.set_units(list(vec![
                    option("512 B", "format.why.sector"),
                    option("4 KB", ""),
                    option("32 KB", ""),
                    option(&format!("64 KB ({})", t("format.recommended")), ""),
                    option("128 KB", ""),
                    option("32 MB", "format.why.tooBig"),
                ]));
                st.set_unit_chosen(3);
                st.set_label(s("PENDRIVE"));
                st.set_label_ok(name != "format-fault");
                st.set_label_help(s(t("format.labelExfat")));
                st.set_ask_title(s(tv("format.askTitle", &[("a", "PENDRIVE".into())])));
                st.set_ask_drive(s(format!("/dev/sdb1 · {} · exFAT", bytes(32e9))));
                st.set_ask_body(s(tv(
                    "format.askBody",
                    &[("a", "exFAT".into()), ("b", "64 KB".into())],
                )));
                st.set_ask_go(s(t("format.askGo")));
                st.set_format_ask(name == "format-ask");
            }
            if name == "format-going" {
                st.set_formatting(true);
                st.set_busy(true);
                st.set_back_enabled(false);
                st.set_percent(0.4);
                st.set_format_progress(s(tv("format.progress", &[("a", i18n::percent(0.4))])));
            }
            if name == "format-fault" {
                st.set_fault(fault(
                    "format.error",
                    "err.io",
                    "EIO: Input/output error (os error 5)",
                ));
            }
            st.set_screen(Screen::Format);
        }
        _ => {
            show(app, maps, "progress");
            st.set_close_title(s(t("close.title")));
            st.set_close_body(s(t("close.body")));
            st.set_close_keep(s(t("close.keep")));
            st.set_close_go(s(t(if name == "close" {
                "close.stop"
            } else {
                "close.waiting"
            })));
            st.set_closing(name != "close");
            st.set_close_ask(true);
        }
    }
}

/// The requests the app makes to the system, answered at once because only the
/// look matters here.
fn answer(app: &AppWindow) {
    fn with(app: &AppWindow) -> impl Fn() -> State<'static> + 'static {
        let weak = app.as_weak();
        move || State::get(Box::leak(Box::new(weak.unwrap())))
    }
    let act = Act::get(app);
    let st = with(app);
    act.on_set_fs(move |i| st().set_fs_chosen(i));
    let st = with(app);
    act.on_set_unit(move |i| st().set_unit_chosen(i));
    let st = with(app);
    act.on_set_dest(move |i| st().set_dest(i));
    let st = with(app);
    act.on_set_label(move |v| st().set_label(v.chars().take(11).collect::<String>().into()));
    let st = with(app);
    act.on_set_consolidate(move |v| st().set_consolidate(v));
    let st = with(app);
    act.on_set_show_all(move |v| st().set_show_all(v));
    let st = with(app);
    act.on_answer_format(move |_| st().set_format_ask(false));
    let st = with(app);
    act.on_answer_close(move |_| st().set_close_ask(false));
    let st = with(app);
    act.on_choose(move |device| {
        let drives = st().get_drives();
        let i = drives.iter().position(|d| d.device == device).unwrap();
        drives
            .as_any()
            .downcast_ref::<VecModel<Drive>>()
            .unwrap()
            .remove(i);
    });
    let st = with(app);
    act.on_remove_file(move |path| {
        let queue = st().get_queue();
        let i = queue.iter().position(|d| d.path == path).unwrap();
        queue
            .as_any()
            .downcast_ref::<VecModel<CopyRow>>()
            .unwrap()
            .remove(i);
    });
    let st = with(app);
    act.on_go(move || {
        if st().get_screen() == Screen::Format {
            st().set_format_ask(true);
        }
    });
}

/// Without a window, the clock only moves when it is told to.
struct Still {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<u64>>,
}
impl Platform for Still {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        Duration::from_millis(self.now.get())
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    let value = |f: &str| {
        args.iter()
            .position(|a| a == f)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let dark = has("--dark");
    let scale: f32 = value("--scale").map_or(1., |v| v.parse().unwrap());
    let (w, h) = if has("--small") {
        (880., 600.)
    } else {
        (1040., 680.)
    };
    let name = args.first().map_or("", |s| s).to_string();
    if !NAMES.split_whitespace().any(|n| n == name) {
        return println!("{NAMES}");
    }
    i18n::set_lang(if has("--en") {
        i18n::Lang::En
    } else {
        i18n::Lang::Es
    });

    let shot = value("--shot");
    let now = Rc::new(Cell::new(1000));
    let still = shot.is_some().then(|| {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Still {
            window: window.clone(),
            now: now.clone(),
        }))
        .unwrap();
        window
    });
    let app = AppWindow::new().unwrap();
    let fmt = Fmt::get(&app);
    fmt.on_t(|k| t(&k).into());
    fmt.on_num(|n| num(n.into()).into());
    fmt.on_bytes(|n| bytes(n.into()).into());
    fmt.on_words(|x| list(x.split_whitespace().map(SharedString::from).collect()));
    fmt.on_seek(|options, typed, at| {
        let text = |o: PickerOption| if o.disabled { "".into() } else { o.label };
        seek(&options.iter().map(text).collect::<Vec<_>>(), &typed, at)
    });
    answer(&app);
    let maps = MapPanel::new(&app);
    let m = maps.clone();
    app.on_look_changed(move || m.refresh());
    let mit = "MIT License\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the \"Software\"), to deal in the Software without restriction.\n";
    let licence = |i: usize| Licence {
        names: s(format!("crate-{i} 1.0.{i}, otro-crate 0.{i}")),
        text: s(mit.repeat(1 + i % 5)),
    };
    State::get(&app).set_licences(list((0..300).map(licence).collect()));
    State::get(&app).set_system_licences(list((0..90).map(licence).collect()));
    State::get(&app).set_reduced_motion(has("--still"));
    Theme::get(&app).set_mode(if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    });

    let Some((window, file)) = still.zip(shot) else {
        app.window().set_size(slint::LogicalSize::new(w, h));
        let weak = app.as_weak();
        slint::Timer::single_shot(Duration::from_millis(300), move || {
            let app = weak.unwrap();
            show(&app, &maps, &name);
        });
        return app.run().unwrap();
    };
    app.show().unwrap();
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(slint::PhysicalSize::new(
        (w * scale) as u32,
        (h * scale) as u32,
    ));
    window.dispatch_event(WindowEvent::WindowActiveChanged(true));
    show(&app, &maps, &name);
    let (pw, ph) = ((w * scale) as usize, (h * scale) as usize);
    let mut buffer = vec![Rgb8Pixel::default(); pw * ph];
    let mut run = |ms: u64| {
        let steps = ms.div_ceil(16).max(2);
        for step in (0..steps).rev() {
            now.set(now.get() + 16);
            slint::platform::update_timers_and_animations();
            // an occasional frame is enough to create what appears, and each
            // one is slow
            if step % 12 > 1 {
                std::thread::sleep(Duration::from_millis(16)); // the map uses the real clock
                continue;
            }
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(&mut buffer, pw);
            });
        }
    };
    run(value("--at").map_or(2000, |v| v.parse().unwrap()));
    for step in value("--do").unwrap_or_default().split_whitespace() {
        let (what, arg) = step.split_once(':').unwrap();
        match what {
            "wait" => run(arg.parse().unwrap()),
            "scroll" => {
                let position = LogicalPosition::new(w - 180., 200.);
                window.dispatch_event(WindowEvent::PointerScrolled {
                    position,
                    delta_x: 0.,
                    delta_y: arg.parse().unwrap(),
                });
            }
            "key" => {
                let text: SharedString = match arg {
                    "Tab" => Key::Tab.into(),
                    "Backtab" => Key::Backtab.into(),
                    "Return" => Key::Return.into(),
                    "Escape" => Key::Escape.into(),
                    "Down" => Key::DownArrow.into(),
                    "Right" => Key::RightArrow.into(),
                    "End" => Key::End.into(),
                    x => x.into(),
                };
                window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                window.dispatch_event(WindowEvent::KeyReleased { text });
                run(32);
            }
            // click, right, hover, down
            _ => {
                let (x, y) = arg.split_once(',').unwrap();
                let position = LogicalPosition::new(x.parse().unwrap(), y.parse().unwrap());
                let button = match what {
                    "right" => PointerEventButton::Right,
                    _ => PointerEventButton::Left,
                };
                window.dispatch_event(WindowEvent::PointerMoved { position });
                if what != "hover" {
                    window.dispatch_event(WindowEvent::PointerPressed { position, button });
                }
                if what == "click" || what == "right" {
                    window.dispatch_event(WindowEvent::PointerReleased { position, button });
                }
                run(32);
            }
        }
    }
    run(32);
    let mut png = png::Encoder::new(std::fs::File::create(file).unwrap(), pw as u32, ph as u32);
    png.set_color(png::ColorType::Rgb);
    let raw: Vec<u8> = buffer.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    png.write_header().unwrap().write_image_data(&raw).unwrap();
}
