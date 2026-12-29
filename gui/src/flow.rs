// SPDX-License-Identifier: MIT
//! What the window shows and the work behind it. Every action runs the engine
//! (System::run_engine) and turns its JSON events into state (Data); the
//! screens only read it (view.rs).
//!
//! Real devices (Linux, macOS and Windows): the analysis opens the device once
//! (System::open_drive: unmounts it and the system asks for the password) and
//! the app keeps it open through plan, work, repair and re-analysis. It lets
//! go, and mounts it again, only when the user goes back to the drive list or
//! closes the window; and, unmounted, when the volume must be repaired with
//! the system's own tools. If the user refuses the password, the window goes
//! back to the drive list.
//!
//! All of it runs on the window's thread: the actions are futures, spawned
//! there, and none holds a borrow of Data across an await.

use async_channel::{bounded, Receiver};
use serde::Deserialize;
use serde_json::Value;
use std::cell::{Cell, Ref, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::path::is_separator;
use std::rc::Rc;

use crate::gaps::{self, Gap};
use crate::i18n::{t, tv};
use crate::queue::{self, CopySource, Place};
use crate::remaining::{Remaining, Work};
use crate::Screen;

/// What the app needs from the system. The real implementation is in system.rs,
/// and the tests have their own. Its errors are "code: what happened" or just
/// "code". Any other text (an OS error) is shown as it is.
pub trait System: 'static {
    /// Runs `f` on the window's thread.
    fn spawn(&self, f: impl Future<Output = ()> + 'static);
    /// Seconds since some fixed moment.
    fn now(&self) -> f64;
    async fn sleep(&self, secs: f64);
    /// FAT, exFAT and NTFS volumes; with `all`, also those of internal disks.
    async fn list_drives(&self, all: bool) -> Result<Vec<Drive>, String>;
    /// Opens a real device once, asking the system for permission, and returns
    /// which drive it is. The error is "cancelled" if the user refused. `name`
    /// is what the user calls the drive, for the question where the app writes
    /// it (macOS).
    async fn open_drive(&self, device: &str, name: &str) -> Result<Identity, String>;
    /// Whether the app has the drive open and it answers. In that case, opening
    /// it asks for nothing.
    async fn holds(&self, device: &str) -> bool;
    /// How going back to the list will leave the drive.
    fn drive_state(&self, device: &str) -> Released;
    /// Releases a device and, with `remount`, mounts it again if the app
    /// unmounted it.
    async fn release_drive(&self, device: &str, remount: bool) -> Result<(), String>;
    /// Runs the engine. `on_event` receives each JSON event as it arrives, on
    /// the window's thread, and all of them before this returns. It fails
    /// (not_open, busy_app…) if the run could not even start. A stop applies
    /// only to the latest run, also if it comes before that run has started,
    /// and never stops a later one. Each call is a new run, but `again` starts
    /// the last one once more under the same id.
    async fn run_engine(
        &self,
        args: Vec<String>,
        device: &str,
        again: bool,
        on_event: &mut dyn FnMut(Value),
    ) -> Result<RunEnd, String>;
    fn stop_engine(&self);
    /// Stops the latest run, a defragmentation, once the file it is moving is
    /// in its final place.
    fn stop_after_file(&self);
    /// With `device`, a file on that drive is refused ("source_on_dest").
    async fn file_size(&self, path: &str, device: Option<&str>) -> Result<u64, String>;
    /// Whether the app treats `path` as a device that open_drive opens, not an
    /// image file.
    async fn is_device(&self, path: &str) -> bool;
    async fn on_fat_volume(&self, path: &str) -> Result<bool, String>;
    /// The system's file dialog. It returns no file if the user closes it, and
    /// "no_dialog" if there is nothing to show it with.
    async fn pick_files(&self, multiple: bool) -> Result<Vec<String>, String>;
    /// Closes the app. It releases the drives, which mounts them again unless
    /// they must stay unmounted (keep policy in engine.rs).
    fn quit(&self);
}

#[derive(Clone, PartialEq, Debug)]
pub struct Drive {
    pub device: String,
    /// FAT12, FAT16 or FAT32 (Linux, when udisks2 knows it), FAT (macOS, or
    /// when the exact type is not known until the check), exFAT or NTFS. Empty for an
    /// image not read yet
    pub fs: String,
    pub label: String,
    pub mounted_at: String,
    pub size: u64,
    pub removable: bool,
    /// a card or a USB stick, but not an external hard disk, although that one
    /// is `removable` too. False for an image
    pub media_removable: bool,
    /// a disk image file opened by the user (not from udisks2/list)
    pub image: bool,
}

/// How going back to the list will leave the held drive. It may be mounted
/// again, kept unmounted after a run that found a problem, or have nothing to
/// mount (the app did not unmount it, or it is an image).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Released {
    Later,
    Kept,
    None,
}

/// How a run ended.
#[derive(Clone, Debug)]
pub struct RunEnd {
    pub exit: i32,
    /// the engine's text for people, last lines (Details)
    pub log: String,
    /// the engine sent "done" (false if it crashed)
    pub done: bool,
}

#[derive(Clone, PartialEq, Debug, Deserialize)]
pub struct Problem {
    pub code: String,
    pub message: String,
}

/// The code in an error of the system ("open_failed: …" is open_failed). Any
/// other text gets the code "error" and keeps its text.
impl From<String> for Problem {
    fn from(s: String) -> Self {
        let code = s.split(':').next().unwrap_or("").trim();
        if code.is_empty() || !code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
            return Problem {
                code: "error".into(),
                message: s,
            };
        }
        Problem {
            code: code.into(),
            message: if s == code { String::new() } else { s },
        }
    }
}

// ---- the engine's events (rust/engine/src/lib.rs) -----------------------

#[derive(Deserialize, Clone, Debug)]
pub struct Info {
    pub fs: String,
    pub label: String,
    pub cluster_size: u64,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub files: u64,
    pub folders: u64,
    pub free_pieces: u64,
    pub largest_free: u64,
    /// "solid" only when the drive certainly has no moving parts (engine event
    /// info)
    #[serde(default)]
    pub media: String,
}
#[derive(Deserialize, Clone, Debug)]
pub struct Fragmentation {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
    pub pieces: u64,
    pub listed: u64,
}
#[derive(Deserialize, Clone, Debug)]
pub struct FileEv {
    pub path: String,
    pub size: u64,
    pub pieces: u64,
}
#[derive(Deserialize, Clone, Debug)]
pub struct MapEv {
    pub per: u64,
    pub cluster_size: u64,
    pub cells: String,
}
#[derive(Deserialize, Clone, Debug)]
pub struct PlanEv {
    pub defragment: u64,
    pub mark_contiguous: u64,
    pub nothing_to_do: bool,
}
#[derive(Deserialize, Clone, Debug)]
pub struct ResultEv {
    pub defragmented: u64,
    pub failed: u64,
    pub bytes_copied: u64,
    pub steps: u64,
    pub packed: u64,
    pub marked_contiguous: u64,
    /// the dry run may not send any
    pub elapsed: Option<f64>,
}
/// Defrag progress has the fields marked "defrag"; copy progress (phase
/// "copy", then "verify" while it is read back) has bytes_total instead.
#[derive(Deserialize, Clone, Debug)]
pub struct ProgressEv {
    pub phase: String,
    /// defrag
    #[serde(default)]
    pub path: String,
    /// defrag, phase "mark_contiguous": which file of how many
    #[serde(default)]
    pub item: u64,
    #[serde(default)]
    pub items: u64,
    pub bytes_copied: u64,
    /// read back and found equal to what was written (in all but format)
    #[serde(default)]
    pub bytes_verified: u64,
    /// copy
    #[serde(default)]
    pub bytes_total: u64,
    /// defrag
    #[serde(default)]
    pub files_done: u64,
    /// defrag
    #[serde(default)]
    pub steps: u64,
    pub elapsed: f64,
    pub stopping: bool,
    /// defrag, once asked to stop after the file in progress: the bytes and the
    /// steps left until then
    pub stop_bytes: Option<u64>,
    #[serde(default)]
    pub stop_steps: u64,
    /// as in MapEv, plus 4 and 5, read and written since the last event (in all
    /// but format)
    #[serde(default)]
    pub cells: String,
}
#[derive(Deserialize, Clone, Debug)]
pub struct RecheckEv {
    pub consistent: bool,
    pub fragmented: u64,
}
#[derive(Deserialize, Clone, Debug)]
pub struct RecoverEv {
    pub found: bool,
    pub dirty: bool,
    #[serde(default)]
    pub rolled_back: bool,
    #[serde(default)]
    pub released_clusters: u64,
    /// the volume was changed after the interruption (marked clean), so the
    /// step was left as it was
    #[serde(default)]
    pub system_changed: bool,
}
/// One cluster size of a format_sizes event (engine: format -n).
#[derive(Deserialize, Clone, Debug)]
pub struct FormatSize {
    pub unit: u64,
    pub ok: bool,
    /// "unit": the file system has no such size, or it is below the sector
    /// size; "too_small" / "too_big": too few or too many clusters
    #[serde(default)]
    pub reason: String,
}
#[derive(Deserialize, Clone, Debug)]
pub struct FormatSizesEv {
    pub volume_bytes: u64,
    /// 64 KB, or the largest size below it that fits. None if none fits
    pub default: Option<u64>,
    pub sizes: Vec<FormatSize>,
}
#[derive(Deserialize, Clone, Debug)]
pub struct FormatEv {
    pub fs: String,
    pub cluster_size: u64,
    pub label: String,
}

// ---- the state ----------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum FormatFs {
    ExFat,
    Fat32,
    Ntfs,
}

impl FormatFs {
    pub fn name(self) -> &'static str {
        match self {
            FormatFs::ExFat => "exFAT",
            FormatFs::Fat32 => "FAT32",
            FormatFs::Ntfs => "NTFS",
        }
    }
}

/// The rules the engine applies to a label (rust/engine/src/format.rs), so that
/// the window can point out the problem before asking. FAT32 allows up to 11
/// characters of printable ASCII (made upper case) without
/// `"*+,./:;<=>?[\]|`, not starting with a space. exFAT allows up to 11 UTF-16
/// characters, and NTFS up to 32, without control characters or `"*/:<>?\|`.
pub fn label_ok(fs: FormatFs, label: &str) -> bool {
    match fs {
        FormatFs::Fat32 => {
            let l = label.trim_end_matches(' ');
            l.len() <= label_max(fs)
                && !l.starts_with(' ')
                && l.chars()
                    .all(|c| matches!(c, ' '..='~') && !"\"*+,./:;<=>?[\\]|".contains(c))
        }
        FormatFs::ExFat | FormatFs::Ntfs => {
            label.encode_utf16().count() <= label_max(fs)
                && !label.chars().any(|c| c < ' ' || "\"*/:<>?\\|".contains(c))
        }
    }
}

pub fn label_max(fs: FormatFs) -> usize {
    match fs {
        FormatFs::Ntfs => 32,
        FormatFs::ExFat | FormatFs::Fat32 => 11,
    }
}

#[derive(Clone, Debug)]
pub struct Analysis {
    pub info: Info,
    pub frag: Option<Fragmentation>,
    pub files: Vec<FileEv>,
    pub folders: Vec<String>,
    pub map: Option<MapEv>,
    /// the free runs
    pub gaps: Vec<Gap>,
    /// the volume records that some sectors could not be read or written
    pub bad_sectors: bool,
    /// NTFS: why the engine reads the volume but does not change it
    pub refused: Option<Problem>,
}

/// The first `name` event of a run.
fn first<'a, T: Deserialize<'a>>(events: &'a [Value], name: &str) -> Option<T> {
    let e = events.iter().find(|e| e["event"] == name)?;
    T::deserialize(e).ok()
}

/// Every `name` event of a run.
fn all<'a, T: Deserialize<'a>>(events: &'a [Value], name: &str) -> Vec<T> {
    let these = events.iter().filter(|e| e["event"] == name);
    these.filter_map(|e| T::deserialize(e).ok()).collect()
}

/// The warnings of an NTFS volume that the engine does not change
/// (rust/engine/src/ntfs.rs).
const REFUSED: [&str; 4] = ["hibernated", "ntfs_log", "snapshots", "unsupported"];

fn analysis_from(events: &[Value]) -> Option<Analysis> {
    #[derive(Deserialize)]
    struct Folder {
        path: String,
    }
    #[derive(Deserialize)]
    struct Gaps {
        runs: Vec<u64>,
    }
    Some(Analysis {
        info: first(events, "info")?,
        frag: first(events, "fragmentation"),
        files: all(events, "file"),
        folders: all::<Folder>(events, "folder")
            .into_iter()
            .map(|f| f.path)
            .collect(),
        map: first(events, "map"),
        gaps: first::<Gaps>(events, "gaps").map_or(vec![], |g| gaps::from_runs(&g.runs)),
        bad_sectors: events
            .iter()
            .any(|e| e["event"] == "warning" && e["code"] == "media_failure"),
        refused: all::<Problem>(events, "warning")
            .into_iter()
            .find(|w| REFUSED.contains(&&*w.code)),
    })
}

/// The result of one engine run.
struct Collected {
    exit: i32,
    log: String,
    done: bool,
    events: Vec<Value>,
    errors: Vec<Problem>,
    warnings: Vec<Problem>,
}

impl Collected {
    /// The run's last error. If there is none, "crashed" if it died (no "done",
    /// because of a panic or because the app was killed), and "error"
    /// otherwise.
    fn problem(&self) -> Problem {
        self.errors.last().cloned().unwrap_or_else(|| Problem {
            code: if self.done { "error" } else { "crashed" }.into(),
            message: self.log.clone(),
        })
    }
    fn failed_with(&self, code: &str) -> bool {
        self.errors.iter().any(|e| e.code == code)
    }
    fn warned(&self, code: &str) -> bool {
        self.warnings.iter().any(|w| w.code == code)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Defrag,
    Copy,
}

/// Whether only the system's repair (fsck) can finish the repair.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum RecoverKind {
    Interrupted,
    /// interrupted, but Windows needs an NTFS drive as it is
    Refused,
    Dirty,
    Fsck,
}

/// The result of the copy queue.
#[derive(Default)]
pub struct Copied {
    /// the files copied, in order, and the files of the queue that were not
    pub copied: Vec<CopySource>,
    pub left: Vec<CopySource>,
    /// stopped with a file half copied, which was undone
    pub undone: bool,
    /// the folder they went to
    pub dest: String,
}

pub struct WorkResult {
    pub kind: Kind,
    pub exit: i32,
    pub result: Option<ResultEv>,
    pub recheck: Option<RecheckEv>,
    pub failed: u64,
    pub elapsed: f64,
    pub before: Option<Rc<Analysis>>,
    /// the check after the work. None if it failed
    pub after: Option<Rc<Analysis>>,
    /// why, if it failed
    pub unread: Option<Problem>,
    pub released: Released,
    /// the drive changed after the dry run, so the work stopped as soon as that
    /// was detected
    pub plan_changed: bool,
    pub files: Copied,
}

/// The line that explains how going back to the list will leave the drive.
pub fn released_note(r: Released) -> &'static str {
    match r {
        Released::Kept => t("result.kept"),
        Released::Later => t("result.mountLater"),
        Released::None => "",
    }
}

/// How long the drive list waits before it is read again (seconds).
const SCAN_EVERY: f64 = 3.0;

/// The name in a path of this computer.
pub fn base(p: &str) -> &str {
    &p[p.rfind(is_separator).map_or(0, |i| i + 1)..]
}
pub fn dir_of(p: &str) -> &str {
    match p.rfind(is_separator) {
        None | Some(0) => "/",
        Some(i) => &p[..i],
    }
}

/// The drive just released that could not be mounted again.
#[derive(Clone)]
pub struct NotMounted {
    pub name: String,
    pub drive: Drive,
    pub problem: Problem,
}

/// The cluster size a format starts with, if it fits.
const DEFAULT_UNIT: u64 = 64 * 1024;

/// Everything the screens show (App::data).
pub struct Data {
    pub screen: Screen,

    // 1 · drives
    pub drives: Vec<Drive>,
    /// not read since the last drive was released. Later reads happen without
    /// showing it
    pub drives_loading: bool,
    pub drives_problem: Option<Problem>,
    pub show_all: bool,
    pub not_mounted: Option<NotMounted>,
    /// why an image could not be chosen
    pub image_problem: Option<Problem>,

    // the drive being worked on
    pub drive: Option<Drive>,
    /// Which drive it is, once opened. If it is unplugged, another one may take
    /// its name.
    pub identity: Option<Identity>,
    /// The drive the queue belongs to, until the one just chosen is opened.
    pub queue_of: Option<Identity>,
    pub analysis: Option<Rc<Analysis>>,
    /// an engine run the screen waits for (analysis, plan, recover, format)
    pub busy: bool,
    /// While `busy`: the system is unmounting the drive or asking the user for
    /// permission, and nothing is read yet.
    pub opening: bool,
    /// While `busy`: when the reading for an analysis or a plan began
    /// (System::now).
    pub reading_since: Option<f64>,
    /// While `busy`: cancel_reading was requested and the current operation is
    /// ending.
    pub cancelling: bool,
    pub problem: Option<Problem>,
    pub problem_during_work: bool,
    pub details: String,
    /// how the drive was left with the problem shown (analysis or copy screen)
    pub released: Released,

    // 2–3 · plan
    pub consolidate: bool,
    pub plan: Option<PlanEv>,
    pub plan_result: Option<ResultEv>,

    // 4 · progress
    pub kind: Kind,
    pub progress: Option<ProgressEv>,
    pub cells: String,
    pub stopping: bool,
    /// asked to stop once the file in progress is in its final place.
    /// `stopping` is also set if it was then told not to wait
    pub stopping_after_file: bool,
    pub finishing: bool,
    /// bytes copied per second or, in phase "verify", read back
    pub speed: f64,
    /// seconds the work will still take. None while that is not known
    pub left: Option<f64>,
    /// `stopping_after_file`: when it will stop (System::now), if known
    pub stops_at: Option<f64>,
    /// when the work began and when it last copied something, or read back
    /// something of a copy (System::now)
    pub started_at: f64,
    pub copied_at: f64,
    remaining: Remaining,
    /// time and bytes copied (in phase "verify", read back) in the last seconds
    samples: Vec<(f64, u64)>,

    // 5 · result
    pub work: Option<Rc<WorkResult>>,

    // 6 · recover
    pub recover_kind: RecoverKind,
    /// the interrupted run's volume has been marked clean since then (macOS
    /// does so when the drive is plugged in again)
    pub recover_clean: bool,
    /// what the last repair did, shown on the analysis that follows it
    pub repaired: Option<RecoverEv>,

    // 7 · copy: the files to copy, in the order they are copied. The engine
    // runs once for each, so that an interruption or a stop never affects more
    // than one
    pub copy_queue: Vec<CopySource>,
    /// the position of the one being copied in this work, from 0, and the total
    pub copy_at: usize,
    pub copy_count: usize,
    pub copy_name: String,
    /// a problem of the drive ended the last work with this many files copied,
    /// out of this total. The copied files left the queue, so the following
    /// screens show it
    pub copy_cut: Option<(usize, usize)>,
    pub copy_dest: String,
    pub copy_overwrite: bool,
    /// the question about replacing existing files is open
    pub replace_ask: bool,
    pub copy_problem: Option<Problem>,
    /// the start of the gap the user chose. None for the smallest that fits
    copy_pick: Option<u64>,

    // 8 · format: the sizes that fit (format -n), what is chosen, progress
    pub format_exfat: Option<FormatSizesEv>,
    pub format_fat32: Option<FormatSizesEv>,
    pub format_ntfs: Option<FormatSizesEv>,
    pub format_fs: FormatFs,
    pub format_unit: u64,
    /// the user chose it, so it is kept when the format changes, if it fits
    pub format_unit_chosen: bool,
    pub format_label: String,
    /// the confirmation dialog
    pub format_ask: bool,
    pub formatting: bool,
    /// bytes written so far
    pub format_done: u64,
    pub format_total: u64,
    pub format_problem: Option<Problem>,
    /// it failed after it had started to write
    pub format_half: bool,
    /// what the last format made, shown on the analysis that follows it
    pub formatted: Option<FormatEv>,

    // closing the window with work in progress
    pub close_asked: bool,
    pub closing: bool,
}

/// What tells a drive apart from another one that gets the same device name
/// once the first is unplugged. It is made of its size and what its first
/// sector says (`volume`, empty if it could not be read or a format has just
/// changed it).
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Identity {
    pub bytes: u64,
    pub volume: Vec<u8>,
}

impl Identity {
    fn may_be(&self, other: &Identity) -> bool {
        self.bytes == other.bytes
            && (self.volume == other.volume || self.volume.is_empty() || other.volume.is_empty())
    }
}

impl Default for Data {
    fn default() -> Self {
        Self {
            screen: Screen::Drives,
            drives: vec![],
            drives_loading: true,
            drives_problem: None,
            show_all: false,
            not_mounted: None,
            image_problem: None,
            drive: None,
            identity: None,
            queue_of: None,
            analysis: None,
            busy: false,
            opening: false,
            reading_since: None,
            cancelling: false,
            problem: None,
            problem_during_work: false,
            details: String::new(),
            released: Released::None,
            consolidate: false,
            plan: None,
            plan_result: None,
            kind: Kind::Defrag,
            progress: None,
            cells: String::new(),
            stopping: false,
            stopping_after_file: false,
            finishing: false,
            speed: 0.0,
            left: None,
            stops_at: None,
            started_at: 0.0,
            copied_at: 0.0,
            remaining: Remaining::default(),
            samples: vec![],
            work: None,
            recover_kind: RecoverKind::Interrupted,
            recover_clean: false,
            repaired: None,
            copy_queue: vec![],
            copy_at: 0,
            copy_count: 0,
            copy_name: String::new(),
            copy_cut: None,
            copy_dest: "/".into(),
            copy_overwrite: false,
            replace_ask: false,
            copy_problem: None,
            copy_pick: None,
            format_exfat: None,
            format_fat32: None,
            format_ntfs: None,
            format_fs: FormatFs::ExFat,
            format_unit: DEFAULT_UNIT,
            format_unit_chosen: false,
            format_label: String::new(),
            format_ask: false,
            formatting: false,
            format_done: 0,
            format_total: 0,
            format_problem: None,
            format_half: false,
            formatted: None,
            close_asked: false,
            closing: false,
        }
    }
}

impl Data {
    /// A drive is being read, for an analysis or a plan, and the reading can be
    /// cancelled.
    pub fn reading(&self) -> bool {
        self.busy
            && !self.opening
            && !self.cancelling
            && matches!(self.screen, Screen::Analysis | Screen::Plan)
    }

    /// A file is being moved, and it is worth waiting for it to finish. Marking
    /// files, or copying one to the drive, stops at once.
    pub fn can_stop_after_file(&self) -> bool {
        let moving =
            |p: &ProgressEv| matches!(&*p.phase, "defragment" | "make_room" | "consolidate");
        self.kind == Kind::Defrag
            && !self.stopping_after_file
            && self.progress.as_ref().is_some_and(moving)
    }

    /// Something is running that closing the window would interrupt.
    pub fn working(&self) -> bool {
        self.busy || self.screen == Screen::Progress
    }

    pub fn is_device(&self) -> bool {
        self.drive.as_ref().is_some_and(|d| !d.image)
    }

    fn device(&self) -> String {
        // INFALLIBLE: only the list has no drive, and it never asks for one
        self.drive.as_ref().unwrap().device.clone()
    }

    /// The drive's name as shown in the header and in messages. It is its label
    /// (check decodes it when the list had none) or, without one, its device
    /// path.
    pub fn drive_name(&self) -> &str {
        let label = self.label();
        match &self.drive {
            Some(d) if label.is_empty() => &d.device,
            _ => label,
        }
    }

    pub fn label(&self) -> &str {
        match (&self.analysis, &self.drive) {
            // once the drive is read, what the list said may refer to another
            // drive that was there before
            (Some(a), _) if !a.info.label.is_empty() || self.is_device() => &a.info.label,
            (_, Some(d)) => &d.label,
            _ => "",
        }
    }

    /// The drive's file system as precisely as known (check gives FAT32).
    pub fn fs(&self) -> &str {
        match (&self.analysis, &self.drive) {
            (Some(a), _) if !a.info.fs.is_empty() => &a.info.fs,
            (_, Some(d)) => &d.fs,
            _ => "",
        }
    }

    /// Whether the engine can copy files onto it. It does not on NTFS (ADR-032).
    pub fn can_copy(&self) -> bool {
        self.fs() != "NTFS"
    }

    /// The text of the problem. It is ours if there is one for its code, and
    /// the engine's otherwise.
    pub fn problem_text(&self, p: &Problem) -> String {
        let key = format!("err.{}", p.code);
        // "in_use: PROGRAM: what the system said"
        let program = p.message.split(": ").nth(1).unwrap_or("");
        let vars = [("a", self.drive_name().into()), ("b", program.into())];
        let key = match self.drive.as_ref().is_some_and(|d| d.image) {
            true if p.code == "permission" => "err.permission_image".into(),
            // to the engine, a path that does not exist is not a device:
            // "usage"
            true if p.code == "usage" || p.code == "not_found" => "err.image_gone".into(),
            _ => key,
        };
        let s = tv(&key, &vars);
        if s != key {
            s
        } else if p.message.is_empty() {
            t("err.error").into()
        } else {
            p.message.clone()
        }
    }

    /// Where each file of the queue goes, or what prevents it.
    pub fn copy_places(&self) -> Vec<Place> {
        let Some(a) = &self.analysis else {
            return vec![];
        };
        let fat32 = self.fs() != "exFAT";
        // one of `folders`, unchanged. Only its names are compared in detail,
        // because the drive may have tens of thousands
        let dest = self.copy_dest.trim_end_matches('/');
        let inside = |f: &String| {
            let name = f.strip_prefix(dest)?.strip_prefix('/')?;
            (!name.contains('/')).then(|| queue::key(name))
        };
        let folders: HashSet<_> = a.folders.iter().filter_map(inside).collect();
        let taken = |name: &str| folders.contains(name);
        let cluster = a.info.cluster_size;
        queue::place_queue(&self.copy_queue, &a.gaps, cluster, fat32, taken)
    }

    /// How many clusters the file to copy takes. It is 0 with several files,
    /// which go where the engine puts them, because the gap can only be chosen
    /// for one. It is also 0 for a file that cannot be copied (too large for
    /// FAT32), which has no gap to choose.
    pub fn copy_clusters(&self) -> u64 {
        match &self.copy_places()[..] {
            [one] if one.obstacle.is_none() => one.len,
            _ => 0,
        }
    }

    /// The gaps where the chosen file fits, in disk order.
    pub fn copy_gaps(&self) -> Vec<Gap> {
        let gaps = self.analysis.as_ref().map_or(&[][..], |a| &a.gaps);
        gaps::gaps_for(gaps, self.copy_clusters(), 0..u64::MAX)
    }

    fn copy_smallest(&self) -> Option<Gap> {
        let gaps = self.analysis.as_ref().map_or(&[][..], |a| &a.gaps);
        gaps::smallest_gap(gaps, self.copy_clusters(), 0..u64::MAX)
    }

    /// The gap it goes to. The file starts where the gap starts.
    pub fn copy_gap(&self) -> Option<Gap> {
        let mine = |g: &Gap| Some(g.start) == self.copy_pick;
        self.copy_gaps()
            .into_iter()
            .find(mine)
            .or_else(|| self.copy_smallest())
    }

    /// It is the one the app proposes.
    pub fn copy_gap_auto(&self) -> bool {
        self.copy_gap() == self.copy_smallest()
    }

    pub fn format_sizes(&self, fs: FormatFs) -> Option<&FormatSizesEv> {
        match fs {
            FormatFs::ExFat => self.format_exfat.as_ref(),
            FormatFs::Fat32 => self.format_fat32.as_ref(),
            FormatFs::Ntfs => self.format_ntfs.as_ref(),
        }
    }

    /// Whether some cluster size of `fs` fits the drive.
    pub fn format_fits(&self, fs: FormatFs) -> bool {
        self.format_sizes(fs).is_some_and(|s| s.default.is_some())
    }

    /// The files of the queue that are already on the drive and can replace the
    /// existing ones.
    pub fn copy_replaces(&self) -> Vec<&CopySource> {
        let exists = |f: &&CopySource| f.problem.as_ref().is_some_and(|p| p.code == "exists");
        self.copy_queue.iter().filter(exists).collect()
    }

    /// The initial size for `fs`. It is the one chosen if it fits, or else the
    /// engine's default (64 KB, or the largest size below it that fits).
    fn unit_for(&self, fs: FormatFs) -> u64 {
        let Some(s) = self.format_sizes(fs) else {
            return DEFAULT_UNIT;
        };
        let fits = |x: &FormatSize| x.ok && x.unit == self.format_unit;
        if self.format_unit_chosen && s.sizes.iter().any(fits) {
            return self.format_unit;
        }
        s.default.unwrap_or(DEFAULT_UNIT)
    }

    fn fail(&mut self, p: Problem, details: &str, during_work: bool) {
        self.details = if details.is_empty() {
            p.message.clone()
        } else {
            details.into()
        };
        self.problem = Some(p);
        self.problem_during_work = during_work;
    }

    fn fail_from(&mut self, c: &Collected, during_work: bool) {
        self.fail(c.problem(), &c.log, during_work);
    }

    /// The files a copy left out. Permission to replace applies to a single
    /// copy, however it ended, and the next one asks again.
    fn back_to_queue(&mut self, mut left: Vec<CopySource>) {
        for f in &mut left {
            if std::mem::take(&mut f.replace) && f.problem.is_none() {
                f.problem = Some(problem_of("exists")); // its turn did not come
            }
        }
        self.copy_queue = left;
    }

    /// Something the last errors may have depended on has changed.
    fn forget_copy_problems(&mut self) {
        for f in &mut self.copy_queue {
            (f.problem, f.replace) = (None, false);
        }
        self.replace_ask = false; // the question was about them
    }
}

// ---- the actions --------------------------------------------------------

pub struct App<S: System> {
    pub sys: S,
    data: RefCell<Data>,
    changed: RefCell<Rc<dyn Fn()>>,
    /// Only the latest of overlapping reads sets the list.
    list_seq: Cell<u64>,
    /// the drive watch in progress, among all those started
    watch: Cell<u64>,
    picking: Cell<bool>,
    /// The run in progress, and the last drive being released (mounting it may
    /// take a while). Each channel closes when its work is over.
    current: RefCell<Option<Receiver<()>>>,
    leaving: RefCell<Option<Receiver<()>>>,
}

/// Waits for the work that `slot` refers to.
async fn over(slot: &RefCell<Option<Receiver<()>>>) {
    let wait = slot.borrow().clone();
    if let Some(w) = wait {
        let _ = w.recv().await; // nothing is sent, the channel just closes
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

fn problem_of(code: &str) -> Problem {
    Problem {
        code: code.into(),
        message: String::new(),
    }
}

impl<S: System> App<S> {
    pub fn new(sys: S) -> Rc<Self> {
        Rc::new(Self {
            sys,
            data: RefCell::default(),
            changed: RefCell::new(Rc::new(|| {})),
            list_seq: Cell::new(0),
            watch: Cell::new(0),
            picking: Cell::new(false),
            current: RefCell::new(None),
            leaving: RefCell::new(None),
        })
    }

    /// `f` is called after each change of the state.
    pub fn on_change(&self, f: impl Fn() + 'static) {
        *self.changed.borrow_mut() = Rc::new(f);
    }

    /// The state, for reading. It must not be kept across an await.
    pub fn data(&self) -> Ref<'_, Data> {
        self.data.borrow()
    }

    pub fn set<R>(&self, f: impl FnOnce(&mut Data) -> R) -> R {
        let r = {
            let mut d = self.data.borrow_mut();
            let r = f(&mut d);
            // the reason for the question disappeared while it was open
            if !d.working() && !d.closing {
                d.close_asked = false;
            }
            if !d.busy {
                (d.opening, d.reading_since, d.cancelling) = (false, None, false);
            }
            r
        };
        let changed = self.changed.borrow().clone();
        changed();
        r
    }

    fn closing(&self) -> bool {
        self.data().closing
    }

    /// The user no longer waits for the current reading.
    fn leaving_it(&self) -> bool {
        let d = self.data();
        d.closing || d.cancelling
    }

    /// Asks the system for the drive.
    async fn ask_for(&self, dev: &str) -> Result<(), String> {
        let asks = !self.sys.holds(dev).await;
        if asks && self.leaving_it() {
            return Err("cancelled".into()); // pressed before there was anything to stop
        }
        let name = self.set(|d| {
            d.opening = asks;
            d.drive_name().to_string()
        });
        let r = self.sys.open_drive(dev, &name).await;
        let r = self.set(|d| {
            d.opening = false;
            let id = r?;
            // it was never released, so it is the same drive, although an
            // interrupted format may have changed its serial number
            if asks && d.identity.as_ref().is_some_and(|was| !was.may_be(&id)) {
                return Err("other_drive".to_string());
            }
            // the files in the queue were for another drive
            if d.queue_of.take().is_some_and(|of| !of.may_be(&id)) {
                d.copy_queue = vec![];
            }
            d.identity = Some(id);
            Ok(())
        });
        if r.as_ref().is_err_and(|e| e == "other_drive") {
            let _ = self.sys.release_drive(dev, true).await; // the important part has already been said
        }
        r
    }

    pub fn screen(&self) -> Screen {
        self.data().screen
    }

    // ---- running the engine ---------------------------------------------

    async fn collect(
        &self,
        args: Vec<String>,
        mut on_event: impl FnMut(&Value),
    ) -> Result<Collected, Problem> {
        let mut events = vec![];
        let mut errors = vec![];
        let mut warnings = vec![];
        let mut hear = |e: Value| {
            let problem = || Problem {
                code: e["code"].as_str().unwrap_or("").into(),
                message: e["message"].as_str().unwrap_or("").into(),
            };
            match e["event"].as_str() {
                Some("error") => errors.push(problem()),
                Some("warning") => warnings.push(problem()),
                _ => {}
            }
            on_event(&e);
            // progress events are not kept, because there are four maps a
            // second for hours
            if e["event"] != "progress" {
                events.push(e);
            }
        };
        let dev = self.data().device();
        let (_over, wait) = bounded(1);
        *self.current.borrow_mut() = Some(wait);
        // The drive was unplugged and plugged in again (the old descriptor no
        // longer reads). It is opened again, which asks for the password again,
        // and the same run is repeated, so that a Stop pressed meanwhile still
        // stops it. If the window is closed while the system asks, there is no
        // new run, because stop_and_close could not stop it (its stop went to
        // the run that failed). This is never done for a format, since another
        // drive may have the name by now and it is not the one the user agreed
        // to erase.
        let wipes = args[0] == "format" && args.iter().any(|a| a == "-y");
        let mut end = self
            .sys
            .run_engine(args.clone(), &dev, false, &mut hear)
            .await
            .map_err(Problem::from);
        if end.as_ref().is_err_and(|e| e.code == "not_open") && !wipes && !self.leaving_it() {
            // the wait for the password is not part of the reading
            let reading = self.set(|d| d.reading_since.take()).is_some();
            self.ask_for(&dev).await?;
            let now = self.sys.now();
            self.set(|d| d.reading_since = reading.then_some(now));
            if !self.leaving_it() {
                end = self
                    .sys
                    .run_engine(args, &dev, true, &mut hear)
                    .await
                    .map_err(Problem::from);
            }
        }
        let RunEnd { exit, log, done } = end?;
        Ok(Collected {
            exit,
            log,
            done,
            events,
            errors,
            warnings,
        })
    }

    /// How going back to the list will leave the held drive.
    fn held_state(&self) -> Released {
        let d = self.data();
        if d.is_device() {
            self.sys.drive_state(&d.device())
        } else {
            Released::None
        }
    }

    /// Releases the drive. With `remount`, mounts it again if the app unmounted
    /// it, unless it is kept unmounted after a run that found a problem.
    async fn release(&self, drive: &Drive, remount: bool) -> Option<Problem> {
        if drive.image {
            return None;
        }
        let r = self.sys.release_drive(&drive.device, remount).await;
        r.err().map(Problem::from)
    }

    /// Opens the drive once for the runs that follow, and does nothing if it is
    /// already open. The system asks for the password. If the user refuses,
    /// nothing was changed and the window goes back to the drive list.
    async fn open_drive(&self) -> bool {
        let dev = {
            let d = self.data();
            if !d.is_device() {
                return true;
            }
            d.device()
        };
        let (_over, wait) = bounded(1);
        *self.current.borrow_mut() = Some(wait);
        let Err(e) = self.ask_for(&dev).await else {
            return true;
        };
        let p = Problem::from(e);
        self.set(|d| {
            if p.code == "cancelled" && !d.closing {
                d.drive = None;
                d.analysis = None;
                d.problem = None;
                d.screen = Screen::Drives;
            } else {
                d.fail(p, "", false);
            }
        });
        false
    }

    // ---- 1 · drives -----------------------------------------------------

    /// Reads the list now and every SCAN_EVERY after the last read ended, until
    /// `unwatch_drives`, that is, while the list is visible.
    pub async fn watch_drives(&self) {
        let me = self.watch.get() + 1;
        self.watch.set(me);
        while self.watch.get() == me {
            self.refresh().await;
            if self.watch.get() != me {
                return;
            }
            self.sys.sleep(SCAN_EVERY).await;
        }
    }

    pub fn unwatch_drives(&self) {
        self.watch.set(self.watch.get() + 1);
    }

    /// Reads the list. The current content stays until there is an answer.
    pub async fn refresh(&self) {
        let n = self.list_seq.get() + 1;
        self.list_seq.set(n);
        over(&self.leaving).await;
        let show_all = self.data().show_all;
        let r = self.sys.list_drives(show_all).await;
        if n != self.list_seq.get() {
            return;
        }
        self.set(|d| {
            let (drives, problem) = match r {
                Ok(drives) => (drives, None),
                Err(e) => (vec![], Some(Problem::from(e))),
            };
            d.drives = drives;
            d.drives_problem = problem;
            d.drives_loading = false;
            // The drive is already mounted or unplugged, so there is nothing
            // left to say. If it is missing only because internal disks are not
            // shown, it is still not mounted.
            let Some(left) = d.not_mounted.as_ref().map(|n| &n.drive) else {
                return;
            };
            if d.drives_problem.is_some() {
                return;
            }
            let over = match d.drives.iter().find(|x| x.device == left.device) {
                Some(now) => !now.mounted_at.is_empty(),
                None => d.show_all || left.removable,
            };
            if over {
                d.not_mounted = None;
            }
        });
    }

    pub async fn toggle_all(&self, v: bool) {
        self.set(|d| d.show_all = v);
        self.refresh().await;
    }

    /// The system's file dialog. It does not block the window, so only one can
    /// be open at a time. Once the user has gone to another screen, what they
    /// choose in it no longer counts.
    async fn pick(&self, multiple: bool) -> Result<Vec<String>, Problem> {
        if self.picking.replace(true) {
            return Ok(vec![]);
        }
        let here = || {
            let d = self.data();
            (d.screen, d.drive.as_ref().map(|d| d.device.clone()))
        };
        let from = here();
        let paths = self.sys.pick_files(multiple).await;
        self.picking.set(false);
        if here() == from {
            paths.map_err(Problem::from)
        } else {
            Ok(vec![])
        }
    }

    pub async fn open_image(&self) {
        self.set(|d| d.image_problem = None);
        let paths = match self.pick(false).await {
            Ok(paths) => paths,
            Err(p) => return self.set(|d| d.image_problem = Some(p)),
        };
        let Some(path) = paths.into_iter().next() else {
            return;
        };
        // when a file cannot be read, the engine explains the problem
        let size = self.sys.file_size(&path, None).await.unwrap_or(0);
        let image = !self.sys.is_device(&path).await;
        if self.screen() != Screen::Drives {
            return;
        }
        self.choose(Drive {
            fs: String::new(),
            label: base(&path).into(),
            mounted_at: String::new(),
            size,
            removable: true,
            media_removable: false,
            image,
            device: path,
        })
        .await;
    }

    pub async fn choose(&self, drive: Drive) {
        self.set(|d| {
            d.drive = Some(drive);
            d.image_problem = None;
            d.analysis = None;
            d.plan = None;
            d.work = None;
            d.copy_cut = None; // those are on the previous drive
            d.consolidate = false;
            // kept if it is the same drive plugged in again, which ask_for
            // checks
            d.queue_of = d.identity.take().or(d.queue_of.take());
            if d.queue_of.is_none() || !d.is_device() {
                d.queue_of = None;
                d.copy_queue = vec![];
            }
        });
        self.analyze().await;
    }

    pub async fn back_to_drives(&self) {
        let (name, drive) = {
            let d = self.data();
            match &d.drive {
                Some(drive) if !d.busy => (d.drive_name().to_string(), drive.clone()),
                _ => return,
            }
        };
        // The list appears at once and is read when the drive is mounted again.
        let (_over, wait) = bounded(1);
        *self.leaving.borrow_mut() = Some(wait);
        self.set(|d| {
            d.drive = None;
            d.drives = vec![];
            d.drives_problem = None;
            d.drives_loading = true;
            // what was said about another drive is still true
            let said = d.not_mounted.as_ref().map(|n| &n.drive.device);
            if said == Some(&drive.device) {
                d.not_mounted = None;
            }
            d.repaired = None;
            d.formatted = None;
            d.analysis = None;
            d.problem = None;
            d.released = Released::None;
            d.screen = Screen::Drives;
        });
        if let Some(problem) = self.release(&drive, true).await {
            self.set(|d| {
                d.not_mounted = Some(NotMounted {
                    name,
                    drive,
                    problem,
                })
            });
        }
    }

    // ---- 2 · analysis ---------------------------------------------------

    /// Releases the drive, left unmounted, for the system's own repair.
    async fn release_for_repair(&self) {
        // INFALLIBLE: it is called after a run on the drive, while no one can
        // go back to the list
        let drive = self.data().drive.clone().unwrap();
        self.release(&drive, false).await;
    }

    /// The volume is marked dirty, so the repair screen is shown and the drive
    /// is left unmounted for fsck. On macOS a mounted volume shows the mark
    /// only to a run that unmounts it (defrag -y, copy -y), so work ends here
    /// too. The plan checks it in case the unmounted volume became dirty after
    /// the check.
    async fn to_dirty(&self) {
        self.release_for_repair().await;
        self.set(|d| {
            d.recover_kind = RecoverKind::Dirty;
            d.screen = Screen::Recover;
        });
    }

    /// check --map --gaps gives the volume, what is in pieces, the folders, the
    /// map and the free runs.
    async fn check(&self) -> Option<Collected> {
        let dev = self.data().device();
        let args = strings(&["check", "--map", "--gaps", &dev]);
        match self.collect(args, |_| {}).await {
            Ok(c) => Some(c),
            Err(p) => {
                self.set(|d| d.fail(p, "", false));
                None
            }
        }
    }

    pub async fn analyze(&self) {
        self.set(|d| {
            d.screen = Screen::Analysis;
            d.forget_copy_problems();
            d.repaired = None;
            d.formatted = None;
            d.problem = None;
            d.problem_during_work = false;
            d.released = Released::None;
            d.work = None;
            d.busy = true;
        });
        over(&self.leaving).await;
        self.read_drive().await;
        // busy also while the drive is released, so that Retry and Back are not
        // available meanwhile
        let cancelled = self.set(|d| {
            d.busy = d.closing;
            std::mem::take(&mut d.cancelling) && !d.closing
        });
        if cancelled {
            self.back_to_drives().await;
        }
    }

    /// Stops an analysis, which goes back to the list of drives, or a plan,
    /// which goes back to the analysis. Nothing has been written.
    pub fn cancel_reading(&self) {
        if self.data().reading() {
            self.set(|d| d.cancelling = true);
            self.sys.stop_engine();
        }
    }

    async fn read_drive(&self) {
        // INFALLIBLE: only the list has no drive, and since analyze() no one
        // can go back to it (busy)
        let drive = self.data().drive.clone().unwrap();
        if drive.image {
            match self.sys.on_fat_volume(&drive.device).await {
                Err(e) => {
                    let mut p = Problem::from(e);
                    if p.code == "no_such_file" {
                        p.code = "not_found".into(); // that dialog is for the files to copy
                    }
                    return self.set(|d| d.fail(p, "", false));
                }
                // The engine would take it for a file on that drive and work on
                // the drive.
                Ok(true) => return self.set(|d| d.fail(problem_of("image_on_fat"), "", false)),
                Ok(false) => {}
            }
        }
        // the window was closed while the system asked, and quit releases the
        // drive
        if !self.open_drive().await || self.leaving_it() {
            return;
        }
        let now = self.sys.now();
        self.set(|d| d.reading_since = Some(now));
        let Some(c) = self.check().await else {
            return;
        };
        if self.leaving_it() {
            return; // it was interrupted, so it says nothing about the drive
        }
        // the ways of repairing it depend on the file system, which was not known
        // if this is an image
        self.set(|d| {
            if let (Some(i), Some(drive)) = (first::<Info>(&c.events, "info"), &mut d.drive) {
                drive.fs = i.fs;
            }
        });
        if c.warned("interrupted_run") || c.warned("interrupted_clean") {
            // Kept open (and unmounted) for the repair.
            return self.set(|d| {
                d.recover_kind = RecoverKind::Interrupted;
                d.recover_clean = !c.warned("interrupted_run");
                d.screen = Screen::Recover;
            });
        }
        // a run interrupted on another computer. Only that computer, or the
        // system, can finish the repair
        let elsewhere = |w: &&Problem| w.code == "journal" || w.code == "inconsistent";
        if let Some(w) = c.warnings.iter().find(elsewhere) {
            self.release_for_repair().await;
            let mut p = w.clone();
            if p.code == "inconsistent" {
                p.code = "journal_stale".into();
            }
            return self.set(|d| {
                d.recover_kind = RecoverKind::Fsck;
                d.fail(p, "", false);
                d.screen = Screen::Recover;
            });
        }
        if c.failed_with("inconsistent") {
            // released, or the system's repair says that it is in use
            self.release_for_repair().await;
        } else if (c.warned("dirty") || c.failed_with("dirty")) && !c.warned("hibernated") {
            // (a repair would change what a hibernated Windows expects to find)
            return self.to_dirty().await;
        }
        let a = analysis_from(&c.events).filter(|_| c.exit == 0);
        let released = match a {
            Some(_) => Released::None,
            None => self.held_state(),
        };
        self.set(|d| {
            d.analysis = a.map(Rc::new);
            if d.analysis.is_none() {
                d.fail_from(&c, false);
                d.released = released;
            }
        });
    }

    // ---- 3 · plan -------------------------------------------------------

    /// The arguments of defrag. `how` is -n (the plan) or -y.
    fn defrag_args(&self, how: &str) -> Vec<String> {
        let d = self.data();
        let mut args = strings(&["defrag", how]);
        if d.consolidate {
            args.push("-c".into());
        }
        args.push(d.device());
        args
    }

    pub async fn make_plan(&self) {
        let now = self.sys.now();
        self.set(|d| {
            d.repaired = None;
            d.formatted = None;
            d.screen = Screen::Plan;
            d.problem = None;
            d.released = Released::None;
            d.work = None;
            d.plan = None;
            d.plan_result = None;
            d.busy = true;
            d.reading_since = Some(now);
        });
        let c = self.collect(self.defrag_args("-n"), |_| {}).await;
        if self.leaving_it() {
            return self.set(|d| {
                d.busy = d.closing;
                d.screen = Screen::Analysis;
            });
        }
        if c.as_ref().is_ok_and(|c| c.failed_with("dirty")) {
            // busy until the drive is released, so that Back is not available
            // meanwhile
            self.to_dirty().await;
            return self.set(|d| d.busy = false);
        }
        self.set(|d| d.busy = false);
        let c = match c {
            Ok(c) => c,
            Err(p) => {
                return self.set(|d| {
                    d.fail(p, "", false);
                    d.screen = Screen::Analysis;
                })
            }
        };
        self.set(|d| {
            let plan = first::<PlanEv>(&c.events, "plan").filter(|_| c.exit == 0);
            if plan.is_none() {
                d.fail_from(&c, false);
                d.screen = Screen::Analysis;
                return;
            }
            // With nothing to do, the dry run sends no map, so the one from the
            // analysis is kept.
            if let Some(mut a) = analysis_from(&c.events) {
                if let Some(old) = &d.analysis {
                    a.folders = old.folders.clone();
                    a.gaps = old.gaps.clone();
                    a.map = a.map.or_else(|| old.map.clone());
                }
                d.analysis = Some(Rc::new(a));
            }
            d.plan = plan;
            d.plan_result = first(&c.events, "result");
        });
    }

    // ---- 4 · work -------------------------------------------------------

    fn start_progress(&self, kind: Kind, total: Work) {
        let now = self.sys.now();
        self.set(|d| {
            let map = d.analysis.as_ref().and_then(|a| a.map.as_ref());
            d.cells = map.map_or(String::new(), |m| m.cells.clone());
            d.kind = kind;
            d.progress = None;
            d.stopping = false;
            d.stopping_after_file = false;
            d.stops_at = None;
            d.finishing = false;
            d.speed = 0.0;
            d.left = None;
            d.remaining = Remaining::new(total);
            d.samples = vec![];
            d.started_at = now;
            d.copied_at = now;
            d.problem = None;
            d.released = Released::None;
            d.screen = Screen::Progress;
        });
    }

    fn on_progress(&self, p: ProgressEv, steps: u64) {
        let now = self.sys.now();
        self.set(|d| {
            let done = Work {
                written: p.bytes_copied as f64,
                verified: p.bytes_verified as f64,
                steps: steps as f64,
            };
            if let Some(left) = p.stop_bytes {
                let bytes = (p.bytes_copied + left) as f64;
                d.remaining.ends_at(Work {
                    written: bytes,
                    verified: bytes,
                    steps: (steps + p.stop_steps) as f64,
                });
            }
            d.left = d.remaining.at(p.elapsed, done);
            d.stops_at = p.stop_bytes.and(d.left).map(|left| now + left);
            if !p.cells.is_empty() {
                d.cells.clone_from(&p.cells);
            }
            d.stopping |= p.stopping;
            // a copy is read back at the end, and from then on the speed is
            // that of the reading
            let verify = p.phase == "verify";
            let t = p.elapsed;
            let b = if verify {
                p.bytes_verified
            } else {
                p.bytes_copied
            };
            let before = d.progress.replace(p);
            if before.is_some_and(|q| (q.phase == "verify") != verify) {
                d.samples.clear();
                d.speed = 0.0;
            }
            // speed over the last ~3 s. While a piece is read back, nothing is
            // copied
            if d.samples.last().is_some_and(|s| s.1 == b) {
                return;
            }
            d.copied_at = now;
            d.samples.push((t, b));
            while d.samples.len() > 2 && t - d.samples[0].0 > 3.0 {
                d.samples.remove(0);
            }
            let (t0, b0) = d.samples[0];
            if t - t0 > 0.5 {
                d.speed = (b as f64 - b0 as f64) / (t - t0);
            }
        });
    }

    pub async fn defragment(&self) {
        let (dry, before, total) = {
            let d = self.data();
            let (bytes, steps) = d
                .plan_result
                .as_ref()
                .map_or((0, 0), |r| (r.bytes_copied, r.steps + r.marked_contiguous));
            let total = Work {
                written: bytes as f64,
                verified: bytes as f64,
                steps: steps as f64,
            };
            (d.plan.clone(), d.analysis.clone(), total)
        };
        self.start_progress(Kind::Defrag, total);
        let mut mismatch = false;
        let c = self
            .collect(self.defrag_args("-y"), |e| match e["event"].as_str() {
                Some("plan") => {
                    // Only the counts of files are compared (the real run
                    // reserves room for the on-disk journal, so bytes and steps
                    // may differ).
                    let files = |p: &PlanEv| (p.defragment, p.mark_contiguous);
                    let now = PlanEv::deserialize(e).ok();
                    if dry.is_some() && now.as_ref().map(files) != dry.as_ref().map(files) {
                        mismatch = true;
                        self.sys.stop_engine();
                    }
                }
                Some("progress") => {
                    if let Ok(p) = ProgressEv::deserialize(e) {
                        // marking a file is not one of the engine's `steps`,
                        // but it takes as long
                        let marked = match p.phase.as_str() {
                            "mark_contiguous" => p.item.saturating_sub(1),
                            _ => 0,
                        };
                        let steps = p.steps + marked;
                        self.on_progress(p, steps);
                    }
                }
                _ => {}
            })
            .await;
        match c {
            Ok(c) => {
                self.after_work(Kind::Defrag, c, before, mismatch, Copied::default())
                    .await
            }
            Err(p) => self.set(|d| {
                d.fail(p, "", false);
                d.screen = Screen::Analysis;
            }),
        }
    }

    /// The first time, it waits for the file being moved, because otherwise
    /// what was copied of it would be lost. The second time, it does not wait.
    pub fn stop(&self) {
        if self.data().stopping {
            return;
        }
        if self.data().can_stop_after_file() {
            self.set(|d| d.stopping_after_file = true);
            return self.sys.stop_after_file();
        }
        self.set(|d| d.stopping = true);
        self.sys.stop_engine();
    }

    /// After a run that may have written, the volume is read again for the
    /// "now" figures. The drive stays held and is mounted again when going
    /// back.
    async fn after_work(
        &self,
        kind: Kind,
        c: Collected,
        before: Option<Rc<Analysis>>,
        mismatch: bool,
        files: Copied,
    ) {
        self.set(|d| d.finishing = true);
        let result: Option<ResultEv> = first(&c.events, "result");
        // the last event of a copy arrives before the data is flushed and read
        // back
        let elapsed = result
            .as_ref()
            .and_then(|r| r.elapsed)
            .unwrap_or_else(|| self.sys.now() - self.data().started_at);

        if c.exit == 4 {
            // A write failed halfway. Recovery goes first, with the drive still
            // held and unmounted.
            return self.set(|d| {
                d.finishing = false;
                d.recover_kind = RecoverKind::Interrupted;
                d.recover_clean = false;
                d.fail_from(&c, true);
                d.screen = Screen::Recover;
            });
        }
        if self.closing() {
            return;
        }
        if c.failed_with("dirty") {
            // Marked dirty, so it was refused before defragmenting or copying
            // (on macOS this is the first run to see it).
            self.set(|d| d.finishing = false);
            return self.to_dirty().await;
        }
        if !c.done {
            // The engine run crashed (a panic), also after a changed plan (a
            // move may have been interrupted). The volume is read again while
            // still held, which shows the repair screen if a move was left half
            // done.
            self.set(|d| d.finishing = false);
            self.analyze().await;
            if matches!(self.screen(), Screen::Analysis | Screen::Recover) {
                self.set(|d| d.fail_from(&c, true));
            }
            return;
        }

        let mut after = None;
        let mut unread = None;
        // the file grew or the gap is no longer free, so the screen is out of
        // date (only with one file, because in a queue the file went elsewhere)
        let gap_taken = c.failed_with("gap_taken");
        if gap_taken {
            let (path, dev) = {
                let d = self.data();
                (d.copy_queue[0].path.clone(), d.device())
            };
            if let Ok(size) = self.sys.file_size(&path, Some(&dev)).await {
                self.set(|d| d.copy_queue[0].size = size);
            }
        }
        if matches!(c.exit, 0 | 3) || result.is_some() || !files.copied.is_empty() || gap_taken {
            let again = self.check().await;
            if self.closing() {
                return;
            }
            after = again
                .as_ref()
                .filter(|a| a.exit == 0)
                .and_then(|a| analysis_from(&a.events))
                .map(Rc::new);
            self.set(|d| {
                if after.is_none() {
                    unread = match &again {
                        Some(again) => Some(again.problem()),
                        None => d.problem.clone(),
                    };
                }
                d.problem = None;
                // without it there is no map, because the old one no longer
                // matches the drive
                d.analysis = after.clone();
            });
        }
        // Still held: mounted again when going back to the list.
        let released = self.held_state();
        self.set(|d| {
            d.released = released;
            d.finishing = false;

            // The stop sent on a changed plan may arrive after some moves, or
            // after a short run has finished. In that case the screen shows
            // what was done. A run that ended with an error before stopping
            // shows that error.
            let wrote = result
                .as_ref()
                .is_some_and(|r| r.steps > 0 || r.marked_contiguous > 0);
            if mismatch && c.exit == 3 && !wrote {
                d.fail(problem_of("plan_changed"), "", true);
                d.screen = Screen::Analysis;
                return;
            }
            if c.exit != 0 && c.exit != 3 {
                if kind == Kind::Copy && d.analysis.is_some() {
                    // a problem of one file is shown next to it, in the queue
                    d.copy_problem = (!queue::only_that_file(&c.errors)).then(|| c.problem());
                    d.screen = Screen::Copy;
                    return;
                }
                d.fail_from(&c, true);
                d.screen = Screen::Analysis;
                return;
            }
            let failed = |e: &&Value| e["event"] == "not_defragmented";
            if kind == Kind::Defrag && c.exit == 0 {
                d.consolidate = false; // done, because repeating the request would find nothing
            }
            d.work = Some(Rc::new(WorkResult {
                kind,
                exit: c.exit,
                result,
                recheck: first(&c.events, "recheck"),
                failed: c.events.iter().filter(failed).count() as u64,
                elapsed,
                before,
                after,
                unread,
                released,
                plan_changed: mismatch,
                files,
            }));
            d.screen = Screen::Result;
        });
    }

    // ---- 6 · recover ----------------------------------------------------

    pub async fn recover(&self) {
        self.set(|d| {
            d.problem = None;
            d.busy = true;
        });
        let args = strings(&["recover", &self.data().device()]);
        let c = match self.collect(args, |_| {}).await {
            Ok(c) => c,
            Err(p) => {
                return self.set(|d| {
                    d.busy = false;
                    d.fail(p, "", false);
                })
            }
        };
        if self.closing() {
            return self.set(|d| d.busy = false);
        }
        let r: Option<RecoverEv> = first(&c.events, "recover");
        if c.exit != 0 {
            self.set(|d| d.fail_from(&c, false));
            let code = c.errors.last().map_or("", |e| e.code.as_str());
            let refused = REFUSED.contains(&code);
            if c.exit == 1 && (refused || matches!(code, "inconsistent" | "journal")) {
                // recover cannot fix it (a retry fails the same way). The drive
                // is released for the system's repair, or for Windows, and the
                // screen stays busy until then so that no Retry runs meanwhile.
                self.release_for_repair().await;
                self.set(|d| {
                    d.recover_kind = match refused {
                        true => RecoverKind::Refused,
                        false => RecoverKind::Fsck,
                    }
                });
            }
            return self.set(|d| d.busy = false);
        }
        if r.as_ref().is_some_and(|r| r.dirty) {
            // Still dirty, so it is left unmounted for fsck.
            self.to_dirty().await;
            return self.set(|d| d.busy = false);
        }
        // Kept open, so that analyze() reads it again without a mount in
        // between.
        self.analyze().await;
        self.set(|d| {
            if d.screen == Screen::Analysis && d.analysis.is_some() {
                d.repaired = r.filter(|r| r.found);
            }
        });
    }

    // ---- 7 · copy -------------------------------------------------------

    pub fn open_copy(&self) {
        self.set(|d| {
            d.repaired = None;
            d.formatted = None;
            d.copy_problem = None;
            d.copy_overwrite = false;
            d.replace_ask = false;
            d.copy_pick = None;
            let there = |a: &Rc<Analysis>| a.folders.contains(&d.copy_dest);
            if !d.analysis.as_ref().is_some_and(there) {
                d.copy_dest = "/".into();
            }
            d.screen = Screen::Copy;
        });
    }

    /// Adds the files the user picks to the queue. A file that cannot be read
    /// is reported and left out, and the others are added.
    pub async fn pick_copy_sources(&self) {
        let paths = match self.pick(true).await {
            Ok(paths) => paths,
            Err(p) => return self.set(|d| d.copy_problem = Some(p)),
        };
        if paths.is_empty() {
            return;
        }
        let dev = self.set(|d| {
            d.copy_problem = None;
            d.device()
        });
        let mut picked = vec![];
        for path in paths {
            match self.sys.file_size(&path, Some(&dev)).await {
                Ok(size) => picked.push(CopySource {
                    name: base(&path).into(),
                    dir: dir_of(&path).into(),
                    size,
                    problem: None,
                    replace: false,
                    path,
                }),
                Err(e) => self.set(|d| {
                    let p = Problem::from(e);
                    let before = d.copy_problem.take().map_or(String::new(), |p| p.message);
                    let mut all = vec![before, path, p.message];
                    all.retain(|m| !m.is_empty());
                    d.copy_problem = Some(Problem {
                        code: p.code,
                        message: all.join("\n"),
                    });
                }),
            }
        }
        self.set(|d| {
            if d.screen == Screen::Copy {
                d.copy_pick = None;
                d.replace_ask = false; // it may name files that are no longer in the queue
                d.copy_queue = queue::add_to_queue(std::mem::take(&mut d.copy_queue), picked);
            }
        });
    }

    pub fn set_copy_dest(&self, folder: &str) {
        self.set(|d| {
            d.copy_dest = folder.into();
            d.forget_copy_problems();
        });
    }

    pub fn set_copy_overwrite(&self, v: bool) {
        self.set(|d| {
            d.copy_overwrite = v;
            d.forget_copy_problems();
        });
    }

    pub fn ask_replace(&self, open: bool) {
        self.set(|d| d.replace_ask = open);
    }

    /// Copies the queue. The files the user was asked about, and only those,
    /// replace the existing ones.
    pub async fn copy_replacing(&self) {
        self.set(|d| {
            d.replace_ask = false;
            for f in &mut d.copy_queue {
                f.replace |= f.problem.as_ref().is_some_and(|p| p.code == "exists");
            }
        });
        self.copy().await;
    }

    pub fn remove_copy_source(&self, path: &str) {
        self.set(|d| {
            d.copy_pick = None;
            d.copy_cut = None; // it says that the others are in the queue
            d.copy_queue.retain(|f| f.path != path);
        });
    }

    /// Chooses the gap at map cell `cell`. If the cell covers several, the
    /// first click chooses the smallest where the file fits, and each further
    /// click the next one.
    pub fn pick_gap_at(&self, cell: usize) {
        self.set(|d| {
            let Some(a) = &d.analysis else { return };
            let Some(map) = &a.map else { return };
            let within = gaps::clusters_of(cell, map.per);
            let here = gaps::gaps_for(&a.gaps, d.copy_clusters(), within.clone());
            let now = d.copy_gap();
            let next = match here.iter().position(|g| Some(*g) == now) {
                Some(i) => Some(here[(i + 1) % here.len()]),
                None => gaps::smallest_gap(&here, d.copy_clusters(), within),
            };
            if let Some(g) = next {
                d.copy_pick = Some(g.start);
            }
        });
    }

    /// Chooses the gap `by` places away on the drive (-1, 1).
    pub fn step_gap(&self, by: isize) {
        self.set(|d| {
            let (gaps, now) = (d.copy_gaps(), d.copy_gap());
            let at = gaps.iter().position(|g| Some(*g) == now);
            let to = at.and_then(|i| i.checked_add_signed(by));
            if let Some(g) = to.and_then(|i| gaps.get(i)) {
                d.copy_pick = Some(g.start);
            }
        });
    }

    pub fn reset_gap(&self) {
        self.set(|d| d.copy_pick = None);
    }

    /// The arguments of one copy. With `start` 0, the engine decides the place.
    fn copy_args(&self, f: &CopySource, start: u64) -> Vec<String> {
        let d = self.data();
        let mut args = strings(&["copy", "-y"]);
        if d.copy_overwrite || f.replace {
            args.push("--overwrite".into());
        }
        if start > 0 {
            args.extend(["--start".into(), start.to_string()]);
        }
        // the folder form (trailing '/'). The engine adds the file's name, and
        // a folder with that name is an error ("exists"), not a folder to copy
        // into
        let dest = d.copy_dest.trim_end_matches('/');
        args.extend([f.path.clone(), format!("{}:{dest}/", d.device())]);
        args
    }

    /// Why `f` was not copied. It is "exists_kept" if what has its name cannot
    /// be replaced, and "no_folder" if what is missing is not the file
    /// (`there`).
    fn why_not_copied(&self, f: &CopySource, there: bool, mut p: Problem) -> Problem {
        if p.code == "exists" && (self.data().copy_overwrite || f.replace) {
            p.code = "exists_kept".into();
        }
        if p.code == "no_such_file" && there {
            p.code = "no_folder".into();
        }
        p
    }

    /// Copies the queue, one file after another. A file that fails for its own
    /// reasons is skipped, and a problem of the drive ends the work. The files
    /// copied leave the queue and the others stay in it.
    pub async fn copy(&self) {
        let (mut files, starts, before) = self.set(|d| {
            for f in &mut d.copy_queue {
                f.problem = None;
            }
            // where the map shows them. 0 for an empty file, which takes no
            // clusters
            let starts: Vec<u64> = match d.copy_gap() {
                Some(g) => vec![g.start],
                None => d.copy_places().iter().map(|p| p.start).collect(),
            };
            (d.copy_queue.clone(), starts, d.analysis.clone())
        });
        if files.is_empty() {
            return;
        }
        let work = |files: &[CopySource]| {
            let total: u64 = files.iter().map(|f| f.size).sum();
            Work {
                written: total as f64,
                verified: total as f64,
                steps: files.len() as f64,
            }
        };
        self.set(|d| {
            d.copy_problem = None;
            d.work = None;
            d.copy_cut = None;
            d.copy_count = files.len();
            // shown while the files are measured, which may take a while
            (d.copy_at, d.copy_name) = (0, files[0].name.clone());
        });
        self.start_progress(Kind::Copy, work(&files));
        let stopped = || {
            let d = self.data();
            d.stopping || d.closing
        };
        // a file may have grown in the queue. When this was detected late, the
        // percentage went back
        for f in &mut files {
            if stopped() {
                break;
            }
            f.size = self.sys.file_size(&f.path, None).await.unwrap_or(f.size);
        }
        self.set(|d| d.remaining = Remaining::new(work(&files)));
        let t0 = self.sys.now();
        let mut out = Copied {
            dest: self.data().copy_dest.clone(),
            ..Copied::default()
        };
        let cut = |copied: &[CopySource]| {
            let some = !copied.is_empty();
            some.then_some((copied.len(), files.len()))
        };
        let mut offset = 0; // bytes of the files before this one, copied or not
        let mut total: u64 = files.iter().map(|f| f.size).sum(); // and of them all
        let mut end = None; // the run that says how the work ended
        for (i, f) in files.iter().enumerate() {
            if i == 0 && stopped() {
                // while they were measured, with no run to stop yet
                out.left.clone_from(&files);
                end = Some(Collected {
                    exit: 3,
                    log: String::new(),
                    done: true,
                    events: vec![],
                    errors: vec![],
                    warnings: vec![],
                });
                break;
            }
            self.set(|d| {
                d.copy_at = i;
                d.copy_name = f.name.clone();
                d.samples = vec![]; // a file that failed halfway counts as a whole one
                if let Some(p) = &mut d.progress {
                    p.phase = "copy".into(); // not the percentage of the previous file
                }
            });
            let waited = self.sys.now() - t0;
            let size = Cell::new(f.size); // it may still be growing
            let hear = |e: &Value| {
                if e["event"] != "progress" {
                    return;
                }
                if let Ok(mut p) = ProgressEv::deserialize(e) {
                    if p.bytes_total > 0 {
                        size.set(p.bytes_total);
                    }
                    p.bytes_copied += offset;
                    p.bytes_verified += offset;
                    p.bytes_total = total - f.size + size.get();
                    p.elapsed += waited;
                    self.on_progress(p, i as u64 + 1);
                }
            };
            let mut c = self.collect(self.copy_args(f, starts[i]), hear).await;
            if let Ok(run) = &mut c {
                if files.len() > 1 && run.failed_with("gap_taken") {
                    // an earlier file made the folder grow into the gap, and
                    // nothing was written. This one goes to the smallest gap
                    // there is now
                    if stopped() {
                        run.exit = 3;
                        run.errors = vec![];
                    } else {
                        c = self.collect(self.copy_args(f, 0), hear).await;
                    }
                }
            }
            let mut c = match c {
                Ok(c) => c,
                Err(p) => {
                    return self.set(|d| {
                        d.copy_cut = cut(&out.copied);
                        out.left.extend_from_slice(&files[i..]);
                        d.back_to_queue(out.left);
                        d.copy_problem = Some(p);
                        d.screen = Screen::Copy;
                    })
                }
            };
            offset += size.get();
            total = total - f.size + size.get();
            if c.exit != 0 {
                self.set(|d| d.remaining.jump()); // the rest of it was not copied
            }
            if c.exit == 0 {
                out.copied.push(CopySource {
                    size: size.get(),
                    ..f.clone()
                });
            } else if c.done && queue::only_that_file(&c.errors) {
                let dev = self.data().device();
                let now = self.sys.file_size(&f.path, Some(&dev)).await;
                out.left.push(CopySource {
                    problem: Some(self.why_not_copied(f, now.is_ok(), c.problem())),
                    size: now.unwrap_or(f.size),
                    ..f.clone()
                });
            } else {
                out.left.extend_from_slice(&files[i..]);
                out.undone = c.exit == 3;
                if !out.undone {
                    self.set(|d| d.copy_cut = cut(&out.copied));
                }
                end = Some(c);
                break;
            }
            if stopped() && i + 1 < files.len() {
                // stopped just as this file ended, so the next one does not
                // start
                out.left.extend_from_slice(&files[i + 1..]);
                c.exit = 3;
                end = Some(c);
                break;
            }
            // a file that was left out decides how the work ended only if none
            // was copied
            if c.exit == 0 || out.copied.is_empty() {
                end = Some(c);
            }
        }
        self.set(|d| d.back_to_queue(out.left.clone()));
        // INFALLIBLE: there is at least one file, and until one is copied each
        // file that ends sets it
        self.after_work(Kind::Copy, end.unwrap(), before, false, out)
            .await;
    }

    // ---- 8 · format -----------------------------------------------------

    pub fn set_format_fs(&self, fs: FormatFs) {
        self.set(|d| {
            d.format_fs = fs;
            d.format_unit = d.unit_for(fs);
        });
    }

    pub fn set_format_unit(&self, unit: u64) {
        self.set(|d| (d.format_unit, d.format_unit_chosen) = (unit, true));
    }

    pub fn set_format_label(&self, label: String) {
        self.set(|d| d.format_label = label);
    }

    pub fn ask_format(&self, open: bool) {
        self.set(|d| d.format_ask = open);
    }

    /// The format screen. It asks the engine which cluster sizes fit (format
    /// -n, which writes nothing) on the drive already open, or opens it.
    pub async fn open_format(&self) {
        self.set(|d| {
            d.repaired = None;
            d.formatted = None;
            d.format_problem = None;
            d.format_half = false;
            d.format_ask = false;
            d.format_exfat = None;
            d.format_fat32 = None;
            d.format_ntfs = None;
            d.screen = Screen::Format;
            d.busy = true;
        });
        if !self.open_drive().await || self.closing() {
            return self.set(|d| {
                d.busy = false;
                if d.problem.is_some() {
                    d.format_problem = d.problem.take();
                }
            });
        }
        let args = strings(&["format", "-n", &self.data().device()]);
        let c = self.collect(args, |_| {}).await;
        self.set(|d| {
            d.busy = false;
            let c = match c {
                Ok(c) if c.exit == 0 => c,
                Ok(c) => {
                    d.format_problem = Some(c.problem());
                    return;
                }
                Err(p) => {
                    d.format_problem = Some(p);
                    return;
                }
            };
            for e in c.events.iter().filter(|e| e["event"] == "format_sizes") {
                let sizes = FormatSizesEv::deserialize(e).ok();
                match e["fs"].as_str() {
                    Some("FAT32") => d.format_fat32 = sizes,
                    Some("NTFS") => d.format_ntfs = sizes,
                    _ => d.format_exfat = sizes,
                }
            }
            // The drive's file system is kept if it is one of the three and fits.
            // Otherwise exFAT is chosen (any size of drive) or, failing that,
            // FAT32.
            let now = match d.fs() {
                "FAT32" => FormatFs::Fat32,
                "NTFS" => FormatFs::Ntfs,
                _ => FormatFs::ExFat,
            };
            d.format_fs = [now, FormatFs::ExFat]
                .into_iter()
                .find(|fs| d.format_fits(*fs))
                .unwrap_or(FormatFs::Fat32);
            let sizes = d.format_sizes(d.format_fs);
            d.format_unit = sizes.and_then(|s| s.default).unwrap_or(DEFAULT_UNIT);
            d.format_unit_chosen = false;
            d.format_label = d.label().into();
            if d.format_fs == FormatFs::Fat32 {
                d.format_label = d.format_label.to_uppercase();
            }
        });
    }

    /// Formats the drive as chosen and then reads it again (still held, and
    /// mounted again when going back to the list).
    pub async fn format(&self) {
        let args = self.set(|d| {
            d.format_ask = false;
            d.format_problem = None;
            d.busy = true;
            let fs = match d.format_fs {
                FormatFs::Fat32 => "fat32",
                FormatFs::ExFat => "exfat",
                FormatFs::Ntfs => "ntfs",
            };
            let unit = d.format_unit.to_string();
            let (label, dev) = (&d.format_label, d.device());
            strings(&[
                "format", "-y", "--type", fs, "--unit", &unit, "--label", label, &dev,
            ])
        });
        // it may have been unplugged since then. It is opened again if it is
        // the same one
        if !self.open_drive().await || self.closing() {
            return self.set(|d| {
                d.busy = false;
                d.format_problem = d.problem.take();
            });
        }
        self.set(|d| {
            d.formatting = true;
            d.close_asked = false; // the window was asking something else, whether to stop
            d.format_done = 0;
            d.format_total = 0;
        });
        let c = self
            .collect(args, |e| {
                if e["event"] == "progress" && e["phase"] == "format" {
                    self.set(|d| {
                        d.format_done = e["bytes_copied"].as_u64().unwrap_or(0);
                        d.format_total = e["bytes_total"].as_u64().unwrap_or(0);
                    });
                }
            })
            .await;
        self.set(|d| {
            d.formatting = false;
            d.busy = false;
        });
        let c = match c {
            Ok(c) => c,
            Err(p) => return self.set(|d| d.format_problem = Some(p)),
        };
        if self.closing() {
            return;
        }
        let made: Option<FormatEv> = first(&c.events, "format");
        let Some(made) = made.clone().filter(|_| c.exit == 0) else {
            let released = self.held_state();
            return self.set(|d| {
                d.format_problem = Some(c.problem());
                // shown just before writing, because the previous content may
                // be gone
                d.format_half |= made.is_some();
                if d.format_half {
                    d.analysis = None;
                }
                d.released = released;
            });
        };
        self.set(|d| {
            d.format_half = false;
            // the serial number is new, and it was written last
            if let Some(id) = &mut d.identity {
                id.volume.clear();
            }
            d.analysis = None;
            d.copy_cut = None;
            // INFALLIBLE: the drive just formatted, and nothing has waited
            // since busy
            let drive = d.drive.as_mut().unwrap();
            drive.fs = made.fs.clone();
            drive.label = made.label.clone();
        });
        self.analyze().await;
        self.set(|d| {
            if d.screen == Screen::Analysis && d.analysis.is_some() {
                d.formatted = Some(made);
            }
        });
    }

    // ---- what the screens change on their own --------------------------

    /// Goes back from the plan, the copy or the format to the previous screen.
    pub fn show(&self, screen: Screen) {
        self.set(|d| d.screen = screen);
    }

    pub fn set_consolidate(&self, v: bool) {
        self.set(|d| d.consolidate = v);
    }

    // ---- closing --------------------------------------------------------

    /// The window is about to close with work in progress, so it asks first.
    pub async fn close_requested(&self) {
        let ask = {
            let d = self.data();
            if d.closing {
                return;
            }
            d.working()
        };
        if ask {
            self.set(|d| d.close_asked = true);
        } else {
            // the work ended while the request was on its way
            self.stop_and_close().await;
        }
    }

    pub fn keep_open(&self) {
        self.set(|d| d.close_asked = false);
    }

    pub async fn stop_and_close(&self) {
        if self.closing() {
            return;
        }
        self.set(|d| d.closing = true);
        self.sys.stop_engine();
        over(&self.current).await;
        // The system side releases the drive and mounts it again, unless it
        // must stay unmounted (keep policy in engine.rs).
        self.sys.quit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Bench;
    use serde_json::json;

    #[test]
    fn the_progress_is_not_kept_a_day_of_maps_would_fill_the_memory() {
        let b = Bench::new();
        b.engine(|_, send| {
            send(
                json!({ "event": "progress", "phase": "copy", "bytes_copied": 1,
                "elapsed": 1, "stopping": false, "cells": "1111100000" }),
            );
            send(json!({ "event": "copy" }));
            Ok(0)
        });
        let kept = Rc::new(RefCell::new(vec![]));
        let k = kept.clone();
        b.go(|a| async move {
            let c = a.collect(strings(&["copy"]), |_| {}).await.ok().unwrap();
            let names = c.events.iter().map(|e| e["event"].as_str().unwrap().into());
            *k.borrow_mut() = names.collect::<Vec<String>>();
        });
        assert_eq!(*kept.borrow(), ["copy", "done"]);
    }

    #[test]
    fn a_name_the_engine_would_refuse_is_said_to_be_wrong_before_formatting() {
        use FormatFs::{ExFat, Fat32, Ntfs};
        for good in ["", "USB 2", "ELEVENCHARS", "ELEVENCHARS  ", "a-b_c"] {
            assert!(label_ok(Fat32, good), "{good}");
        }
        for bad in [
            "TWELVE CHARS",
            " USB",
            "CAFÉ",
            "A+B",
            "A.B",
            "[A]",
            "A\\B",
            "A\tB",
        ] {
            assert!(!label_ok(Fat32, bad), "{bad}");
        }
        for good in ["", "CAFÉ", "A+B.C", " x", "🙂🙂🙂🙂🙂a"] {
            assert!(label_ok(ExFat, good), "{good}");
        }
        for bad in ["TWELVE CHARS", "🙂🙂🙂🙂🙂🙂", "A:B", "A?B", "A\\B", "A\nB"] {
            assert!(!label_ok(ExFat, bad), "{bad}");
        }
        assert!(label_ok(Ntfs, &"ñ".repeat(32)));
        for bad in ["ñ".repeat(33), "A:B".into()] {
            assert!(!label_ok(Ntfs, &bad), "{bad}");
        }
    }
}
