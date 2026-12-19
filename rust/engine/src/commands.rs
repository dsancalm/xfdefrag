//! main.c in `--json` mode: options, commands (U4).
//!
//! `main_cmd` (options, usage errors, `--version`, choosing the command) is
//! ported by U0; the commands are U4's. Not ported (ADR-003): the
//! interactive mode, `usage()` text, signals, unmounting and mounting
//! again, `--pkexec-cwd`/`--pkexec-env` (they are invalid options now).

use crate::args::{resolve_targets, Targets};
use crate::copy::copy_into;
use crate::defrag::{
    defrag_run, free_runs, node_needs_flag, DfOpts, DfStats, MV_FATAL, MV_OK, MV_STOPPED,
    MV_UNRECOVERABLE,
};
use crate::disk::{disk_close, disk_open, disk_select_partition, Disk, DISK_RO, DISK_RW};
use crate::exfat::exfat_load_upcase;
use crate::journal::{
    journal_end, journal_finish, journal_recover, journal_start, journal_status, JD_APPLY_DRIVE,
    JD_APPLY_HOST, JD_INCOMPLETE, JD_STALE, JD_UNREADABLE, JR_DONE, JR_ERR, JR_NEEDS_FSCK, JR_NONE,
    JR_UNCONFIRMED,
};
use crate::out::{self, errcode, Event, EXIT_ERR, EXIT_OK, EXIT_RECOVER, EXIT_STOPPED, EXIT_USAGE};
use crate::plat::{list_volumes, plat_list_hint};
use crate::report::{
    json_file, map_print, report_fragmentation, report_volume, ui_live_begin, ui_live_end,
    JSON_MAX_FILES,
};
use crate::util::{fmt_fixed, human_size, now_seconds, sanitize_display};
use crate::vol::{
    disk_old_fat_refused, needs_recover, node_path, nothing_more_changed, vol_close, vol_find_path,
    vol_open, Vol, DIRTY_KEPT, DIRTY_REFUSED, FS_EXFAT, NF_MOVABLE, NF_SELECTED, N_DIR, N_FILE,
    N_ROOT, OWNER_NONE, REPAIR_HINT,
};
use crate::{errmsg, msg, vmsg, warnmsg};

/// `opts_t`: what the command line asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Opts {
    pub cmd: String,
    pub dev: String,
    /// copy
    pub src: String,
    /// copy: path on the volume
    pub dst: String,
    pub files: Vec<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub consolidate: bool,
    pub keep_chains: bool,
    pub no_verify: bool,
    /// no effect: the engine never mounts (ADR-003)
    pub no_remount: bool,
    pub force: bool,
    pub map: bool,
    /// no effect with --json
    pub no_map: bool,
    pub all: bool,
    pub overwrite: bool,
    pub partition: i32,
    pub jdir: Option<String>,
    /// format (v1.6): --type, --unit, --label
    pub format: crate::format::FormatOpts,
}

// ------------------------------------------------------------------
// Helpers (U4)
// ------------------------------------------------------------------

/// `repair`: finishes an interrupted run on this volume, if there is one
/// (journal_recover). (C also noted, on macOS, a volume to mount again at
/// the end: the engine never mounts, ADR-003.)
fn repair(o: &Opts, d: &mut Disk, ask: bool) -> i32 {
    out::set_writing(true); // until it has finished: an abort leaves it for 'recover'
    let r = journal_recover(d, o.jdir.as_deref(), ask);
    if r >= 0 {
        out::set_writing(false);
    }
    if r == JR_DONE {
        out::set_changed();
    }
    r
}

/// `open_volume`: open the device and find its FAT/exFAT filesystem.
/// (C mounted again what disk_open unmounted when that failed; the engine
/// never unmounts, ADR-003.)
fn open_volume(o: &Opts, d: &mut Disk, mode: i32) -> i32 {
    if disk_open(d, &o.dev, mode) < 0 {
        return -1;
    }
    if disk_select_partition(d, o.partition) < 0 || disk_old_fat_refused(d) {
        disk_close(d);
        return -1;
    }
    0
}

/// `stopped_at_open`: open_volume failed after a signal: reported as the
/// stop. (The library gets no signals: out::signalled() is always false.)
fn stopped_at_open() -> i32 {
    msg!("{}", nothing_more_changed("Stopped"));
    EXIT_STOPPED
}

/// `session_t`: how a command that may write (defrag, copy, recover) ends.
/// Its disk is the command's `Vol::d`. `recover` and `bad` kept the volume
/// unmounted in C (remount_unless_recover); the engine never mounts.
#[derive(Debug, Default)]
struct Session {
    rc: i32,
    recover: bool,
    bad: bool,
}

/// `session_close`: releases the device; returns `s.rc`. (C then mounted
/// again what it had unmounted, remount_unless_recover: the engine
/// unmounts nothing, ADR-003, so that was a no-op.)
fn session_close(s: &Session, d: &mut Disk) -> i32 {
    disk_close(d);
    s.rc
}

/// `session_open`: opens the device into `d`, read-write if `write`, and
/// with `fix` finishes an interrupted run on it first (repair). false: the
/// command ends now with s.rc, the device closed already.
fn session_open(s: &mut Session, d: &mut Disk, o: &Opts, write: bool, fix: bool) -> bool {
    s.rc = EXIT_ERR;
    s.recover = false;
    s.bad = false;
    if open_volume(o, d, if write { DISK_RW } else { DISK_RO }) < 0 {
        s.rc = if out::signalled() {
            stopped_at_open()
        } else {
            EXIT_ERR
        };
        return false;
    }
    d.dry_run = !write;
    if !fix {
        return true;
    }
    let rr = repair(o, d, !o.yes);
    if rr >= 0 {
        return true;
    }
    if rr == JR_NEEDS_FSCK {
        s.bad = true; // 'recover' cannot do it: rc stays EXIT_ERR
    } else {
        s.recover = true;
        s.rc = if rr == JR_UNCONFIRMED {
            EXIT_USAGE
        } else {
            EXIT_RECOVER
        };
    }
    session_close(s, d);
    false
}

/// `session_failed`: an engine result (MV_*) that ends the run early:
/// MV_FATAL needs 'recover', MV_UNRECOVERABLE needs fsck; otherwise rc
/// stays EXIT_ERR.
fn session_failed(s: &mut Session, mv: i32) {
    if mv == MV_FATAL {
        s.rc = EXIT_RECOVER;
    } else if mv == MV_UNRECOVERABLE {
        s.bad = true;
    }
}

/// `select_files`: mark the given paths and everything below them
/// (NF_SELECTED), linear in the number of nodes, with an explicit stack. A
/// path that is not there is reported, or with `missing`, only stored there
/// for the caller. 0 or -1.
fn select_files(v: &mut Vol, o: &Opts, mut missing: Option<&mut String>) -> i32 {
    let nn = v.nnodes();
    let mut first = vec![OWNER_NONE; nn as usize + 1];
    let mut next = vec![0u32; nn as usize + 1];
    let mut stack: Vec<u32> = Vec::with_capacity(nn as usize + 1);
    for i in (1..nn).rev() {
        // keep children in index order
        let p = v.nodes[i as usize].parent;
        if p == i || p >= nn {
            continue;
        }
        next[i as usize] = first[p as usize];
        first[p as usize] = i;
    }
    let mut rc = 0;
    for f in &o.files {
        let mut ni = 0u32;
        if vol_find_path(v, f, &mut ni) < 0 {
            match &mut missing {
                Some(m) => **m = f.clone(),
                None => {
                    errcode("no_such_file");
                    errmsg!("{}: no such file or folder on the volume\n", f);
                }
            }
            rc = -1;
            break;
        }
        stack.push(ni);
        while let Some(x) = stack.pop() {
            let n = &mut v.nodes[x as usize];
            if n.flags & NF_SELECTED != 0 {
                continue; // already done (overlapping -f paths)
            }
            n.flags |= NF_SELECTED;
            if n.ntype != N_DIR && n.ntype != N_ROOT {
                continue;
            }
            let mut c = first[x as usize];
            while c != OWNER_NONE {
                if v.nodes[c as usize].flags & NF_SELECTED == 0 {
                    stack.push(c);
                }
                c = next[c as usize];
            }
        }
    }
    rc
}

/// `report_selected`: the `selection` event and its `file` events, then
/// the list as text.
fn report_selected(v: &Vol) {
    let chosen = |i: u32| {
        let n = &v.nodes[i as usize];
        n.flags & NF_SELECTED != 0 && (n.ntype == N_FILE || n.ntype == N_DIR)
    };
    let items = (1..v.nnodes()).filter(|&i| chosen(i)).count() as u32;
    Event::new("selection")
        .u64("items", u64::from(items))
        .u64("listed", u64::from(items.min(JSON_MAX_FILES)))
        .emit();
    let mut listed = 0u32;
    let mut i = 1;
    while i < v.nnodes() && listed < JSON_MAX_FILES {
        if chosen(i) {
            json_file(v, i);
            listed += 1;
        }
        i += 1;
    }
    msg!("\n  Pieces  Size        Path\n");
    for i in 1..v.nnodes() {
        if !chosen(i) {
            continue;
        }
        let n = &v.nodes[i as usize];
        let p = node_path(v, i);
        let note = if n.ext.len() > 1 && n.flags & NF_MOVABLE == 0 {
            "  (folder; left in place)"
        } else if node_needs_flag(v, n) {
            "  (contiguous, not flagged)"
        } else {
            ""
        };
        msg!(
            "  {:6}  {:<10}  {}{}{}\n",
            n.ext.len(),
            human_size(n.size),
            p,
            if n.ntype == N_DIR { "/" } else { "" },
            note
        );
        if out::verbose() != 0 && n.ext.len() > 1 {
            for e in &n.ext {
                msg!(
                    "            clusters {}-{} ({})\n",
                    e.pstart,
                    e.pstart.wrapping_add(e.len).wrapping_sub(1),
                    e.len
                );
            }
        }
    }
}

/// `journal_hint`: true when it warned that 'recover' is due. Asked of
/// recover itself (journal_status), so that both always agree. One that
/// recover refuses asks for a repair.
fn journal_hint(v: &mut Vol, o: &Opts) -> bool {
    let st = journal_status(&mut v.d, o.jdir.as_deref());
    match st.act {
        JD_STALE => {
            errcode("inconsistent");
            warnmsg!(
                "the journal on this computer is from a run that was recovered elsewhere,\n\
                 \x20        and the volume was changed since: 'xfdefrag recover' cannot apply it.\n\
                 \x20        Run it on the computer that last ran XFDefrag on this volume, or\n\
                 \x20        repair the volume ({REPAIR_HINT}).\n"
            );
            return false;
        }
        JD_INCOMPLETE => {
            errcode("journal");
            warnmsg!(
                "the journal kept on the drive is incomplete (the interrupted step was too\n\
                 \x20        large for it) and the one on the computer that ran it is not here:\n\
                 \x20        'xfdefrag recover' cannot apply it. Run XFDefrag on that computer, or\n\
                 \x20        repair the volume ({REPAIR_HINT}).\n"
            );
            return false;
        }
        // recover tries again to read the drive's copy
        JD_UNREADABLE => {
            if !st.dirty {
                return false;
            }
        }
        JD_APPLY_HOST | JD_APPLY_DRIVE => {}
        _ => return false,
    }
    if st.dirty {
        errcode("interrupted_run");
        warnmsg!(
            "an interrupted XFDefrag run was recorded for this volume.\n\
             \x20        Your files are intact; run 'xfdefrag recover {}' to tidy up.\n",
            o.dev
        );
    } else {
        errcode("interrupted_clean");
        warnmsg!(
            "an XFDefrag run on this volume was interrupted, and the volume has been\n\
             \x20        marked clean since (the system checked or mounted it). Run\n\
             \x20        'xfdefrag recover {}' to finish tidying up.\n",
            o.dev
        );
    }
    true
}

/// `journal_hint_unreadable`: the volume could not be read (open_fs said
/// why). A step torn by an interrupted run can do that, and recover rolls
/// it back: then say so as journal_hint would.
fn journal_hint_unreadable(d: &mut Disk, o: &Opts) {
    let st = journal_status(d, o.jdir.as_deref());
    if st.act != JD_APPLY_HOST && st.act != JD_APPLY_DRIVE {
        return;
    }
    errcode(if st.dirty {
        "interrupted_run"
    } else {
        "interrupted_clean"
    });
    warnmsg!(
        "an interrupted XFDefrag run was recorded for this volume, which may be\n\
         \x20        why it cannot be read. Run 'xfdefrag recover {}' first.\n",
        o.dev
    );
}

/// `open_fs`: vol_open, and on exFAT the up-case table checked as well,
/// before anything is written. 0 or -1 (said).
fn open_fs(v: &mut Vol, force: bool) -> i32 {
    if vol_open(v, force) < 0 {
        return -1;
    }
    if v.fs == FS_EXFAT && exfat_load_upcase(v) < 0 {
        vol_close(v);
        return -1;
    }
    0
}

/// `open_dry`: a dry run opens a dirty volume to tell first whether
/// 'recover' is due, then refuses it unmounted without --force (mounted,
/// "dirty" is normal). 0 or -1 (said).
fn open_dry(v: &mut Vol, o: &Opts) -> i32 {
    if open_fs(v, true) < 0 {
        journal_hint_unreadable(&mut v.d, o);
        return -1;
    }
    let pending = journal_hint(v, o);
    if v.was_dirty && !o.force && v.d.mountpoint.is_empty() {
        errcode("dirty");
        if pending {
            errmsg!(
                "the volume is marked dirty; run 'xfdefrag recover {}' first\n",
                o.dev
            );
        } else {
            errmsg!("{}", DIRTY_REFUSED);
        }
        vol_close(v);
        return -1;
    }
    0
}

/// `count_work`: movable items to defragment (the result) and contiguous
/// files to flag (`flags`), among the selected ones with -f.
fn count_work(v: &Vol, o: &Opts, flags: &mut u32) -> u32 {
    let mut frag = 0;
    *flags = 0;
    for n in v.nodes.iter().skip(1) {
        if !o.files.is_empty() && n.flags & NF_SELECTED == 0 {
            continue;
        }
        if n.flags & NF_MOVABLE == 0 {
            continue;
        }
        if n.ext.len() > 1 {
            frag += 1;
        } else if !o.keep_chains && node_needs_flag(v, n) {
            *flags += 1;
        }
    }
    frag
}

/// `recheck_event`
fn recheck_event(consistent: bool, fragmented: u32) {
    Event::new("recheck")
        .bool("consistent", consistent)
        .u64("fragmented", u64::from(fragmented))
        .emit();
}

/// `result_event`
fn result_event(dry_run: bool, stopped: bool, st: &DfStats, el: f64) {
    Event::new("result")
        .bool("dry_run", dry_run)
        .bool("stopped", stopped)
        .u64("defragmented", u64::from(st.files_fixed))
        .u64("failed", u64::from(st.files_failed))
        .u64("bytes_copied", st.bytes_copied)
        .u64("steps", u64::from(st.moves))
        .u64("packed", u64::from(st.files_packed))
        .u64("marked_contiguous", u64::from(st.flags_set))
        .num("elapsed", el)
        .emit();
}

/// `printf("%-*s", w, s)`: padded to `w` bytes (not characters).
fn ljust(s: &str, w: usize) -> String {
    format!("{s}{}", " ".repeat(w.saturating_sub(s.len())))
}

/// `geteuid() == 0`
fn is_root() -> bool {
    crate::plat::plat_is_root()
}

/// "s" unless n is 1.
fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

// ------------------------------------------------------------------
// Commands (U4)
// ------------------------------------------------------------------

/// `cmd_check`: check/analyze/status (`map_only`: map).
fn cmd_check(o: &Opts, map_only: bool) -> i32 {
    let mut v = Vol::new(Disk::default());
    if open_volume(o, &mut v.d, DISK_RO) < 0 {
        return EXIT_ERR;
    }
    if !v.d.mountpoint.is_empty() {
        msg!(
            "Note: {} is mounted at {}; reading it live (results may lag slightly).\n",
            o.dev,
            v.d.mountpoint
        );
    }
    if open_fs(&mut v, true) < 0 {
        journal_hint_unreadable(&mut v.d, o);
        disk_close(&mut v.d);
        return EXIT_ERR;
    }
    let pending = journal_hint(&mut v, o);
    if v.was_dirty && v.d.mountpoint.is_empty() {
        // mounted, "dirty" is normal
        errcode("dirty");
        if pending {
            warnmsg!(
                "the volume is marked dirty; run 'xfdefrag recover {}' before defragmenting\n",
                o.dev
            );
        } else {
            warnmsg!(
                "the volume is marked dirty (not cleanly unmounted); repair it before \
                 defragmenting\n"
            );
        }
    }
    report_volume(&mut v);
    if !map_only {
        if !o.files.is_empty() {
            if select_files(&mut v, o, None) < 0 {
                vol_close(&mut v);
                disk_close(&mut v.d);
                return EXIT_ERR;
            }
            report_selected(&v);
        } else {
            report_fragmentation(&mut v, out::verbose() > 0, 25);
        }
        // the folders, to choose where 'copy' puts a file
        for i in 1..v.nnodes() {
            if v.nodes[i as usize].ntype != N_DIR {
                continue;
            }
            Event::new("folder").str("path", &node_path(&v, i)).emit();
        }
    }
    if o.map || map_only {
        map_print(&v, 0, if map_only { 24 } else { 16 });
    }
    vol_close(&mut v);
    disk_close(&mut v.d);
    EXIT_OK
}

/// `cmd_defrag`: defrag/run.
fn cmd_defrag(o: &Opts) -> i32 {
    let mut s = Session::default();
    let mut v = Vol::new(Disk::default());
    let write = !o.dry_run;
    if !session_open(&mut s, &mut v.d, o, write, write) {
        return s.rc;
    }
    // C's "goto out_vol" (true) and "goto out_disk" (false)
    if defrag_on(&mut s, &mut v, o, write) {
        vol_close(&mut v);
    }
    session_close(&s, &mut v.d)
}

/// The body of `cmd_defrag` once the device is open: true when the volume
/// is still to be closed (out_vol), false when it is not open (out_disk).
fn defrag_on(s: &mut Session, v: &mut Vol, o: &Opts, write: bool) -> bool {
    // a dry run reads the volume while mounted, where "dirty" is normal
    let live = !write && !v.d.mountpoint.is_empty();
    if live {
        msg!(
            "Note: {} is mounted at {}; reading it live for the dry run.\n",
            o.dev,
            v.d.mountpoint
        );
    }
    if (if write {
        open_fs(v, o.force)
    } else {
        open_dry(v, o)
    }) < 0
    {
        return false;
    }
    v.verify = !o.no_verify;
    v.keep_chains = o.keep_chains;
    report_volume(v);
    if !o.files.is_empty() {
        if select_files(v, o, None) < 0 {
            return true;
        }
        report_selected(v);
    } else {
        report_fragmentation(v, out::verbose() > 0, 15);
    }

    let mut flags = 0u32;
    let frag = count_work(v, o, &mut flags);
    let nruns = free_runs(v, None, None);
    // defragmenting frees the old pieces, so with -c there is then free
    // space to pack even if it is in one piece now
    let pack = o.consolidate && (nruns > 1 || frag != 0);
    Event::new("plan")
        .u64("defragment", u64::from(frag))
        .u64("mark_contiguous", u64::from(flags))
        .bool("consolidate", pack)
        .bool("nothing_to_do", frag == 0 && flags == 0 && !pack)
        .bool("dry_run", o.dry_run)
        .emit();
    if frag == 0 && flags == 0 && !pack {
        msg!("\nNothing to do.\n");
        s.rc = EXIT_OK;
        return true;
    }
    msg!("\nPlan: ");
    if frag != 0 {
        msg!("defragment {} item{}", frag, plural(frag));
    }
    if flags != 0 {
        msg!(
            "{}mark {} contiguous file{} as contiguous",
            if frag != 0 { "; " } else { "" },
            flags,
            plural(flags)
        );
    }
    if pack {
        msg!(
            "{}consolidate free space",
            if frag != 0 || flags != 0 { "; " } else { "" }
        );
    }
    msg!(".\n");

    if write && !o.yes && !out::stopped() {
        // main_cmd refuses defrag without --yes or --dry-run, and the
        // question (ask_yes_no) is not ported (ADR-003): C's answer when
        // stdin is not a terminal, as it never is with --json.
        errcode("usage");
        errmsg!("not running interactively; add --yes to confirm\n");
        s.rc = EXIT_USAGE;
        return true;
    }

    if write && out::stopped() {
        // before the volume is touched
        msg!("{}", nothing_more_changed("Stopped"));
        result_event(false, true, &DfStats::default(), 0.0);
        s.rc = EXIT_STOPPED;
        return true;
    }
    if write {
        // a copy of the journal on the volume itself, placed so that the
        // largest file to defragment still fits in one free run (when no
        // free run is that large, the largest one is left untouched)
        let mut keep = 0u32;
        for n in v.nodes.iter().skip(1) {
            if n.flags & NF_MOVABLE != 0
                && n.ext.len() > 1
                && n.nclusters > keep
                && (o.files.is_empty() || n.flags & NF_SELECTED != 0)
            {
                keep = n.nclusters;
            }
        }
        let jr = journal_start(v, o.jdir.as_deref(), true, keep);
        if jr != MV_OK {
            session_failed(s, jr);
            return true;
        }
    }
    let dfo = DfOpts {
        consolidate: o.consolidate,
        only_selected: !o.files.is_empty(),
    };
    v.stats = Some(DfStats::default());
    let t0 = now_seconds();
    // --json: progress events (--no-map has no effect)
    ui_live_begin(v);
    let r = defrag_run(v, &dfo);
    ui_live_end(v, r);
    let st = v.stats.take().unwrap_or_default();

    if r == MV_FATAL {
        errcode("io");
        errmsg!(
            "stopped because of a write error; {}",
            needs_recover(&o.dev)
        );
        if let Some(mut j) = v.j.take() {
            journal_end(&mut j, false);
        }
        s.rc = EXIT_RECOVER;
        return true;
    }
    if write && journal_finish(v) != MV_OK {
        s.rc = EXIT_RECOVER;
        return true;
    }

    let el = now_seconds() - t0;
    msg!(
        "\n{} {} item{}, {} {} in {} step{} ({} s){}.\n",
        if o.dry_run {
            "Would defragment"
        } else {
            "Defragmented"
        },
        st.files_fixed,
        plural(st.files_fixed),
        if o.dry_run { "would copy" } else { "copied" },
        human_size(st.bytes_copied),
        st.moves,
        plural(st.moves),
        fmt_fixed(el, 0),
        if r == MV_STOPPED {
            " - stopped early"
        } else {
            ""
        }
    );
    if st.files_packed != 0 {
        msg!(
            "Moved {} file{} to consolidate free space.\n",
            st.files_packed,
            plural(st.files_packed)
        );
    }
    if st.flags_set != 0 {
        msg!(
            "Marked {} file{} as contiguous.\n",
            st.flags_set,
            plural(st.flags_set)
        );
    }
    if st.files_failed != 0 {
        msg!(
            "{} item{} could not be defragmented (see above).\n",
            st.files_failed,
            plural(st.files_failed)
        );
    }
    result_event(o.dry_run, r == MV_STOPPED, &st, el);
    s.rc = if r == MV_OK {
        EXIT_OK
    } else if r == MV_STOPPED {
        EXIT_STOPPED
    } else {
        EXIT_ERR
    };

    if write {
        // Re-read everything from disk and check it again.
        let was_dirty = v.was_dirty;
        vol_close(v);
        if open_fs(v, was_dirty) < 0 {
            recheck_event(false, 0);
            errcode("inconsistent");
            errmsg!(
                "the volume failed its consistency check after defragmenting!\n       \
                 Repair it ({REPAIR_HINT}).\n"
            );
            s.rc = EXIT_ERR;
            s.bad = true;
            return false;
        }
        // open_fs rebuilt the nodes; defragmenting renames and removes
        // nothing, so a selected path that is gone now means damage
        let mut gone = String::new();
        if !o.files.is_empty() && select_files(v, o, Some(&mut gone)) < 0 {
            recheck_event(false, 0);
            errcode("inconsistent");
            errmsg!(
                "the volume failed its consistency check after defragmenting!\n       \
                 {gone} is no longer on it. Repair it ({REPAIR_HINT}).\n"
            );
            s.rc = EXIT_ERR;
            s.bad = true;
            return true;
        }
        msg!("Re-checked the volume: consistent.");
        let mut fl2 = 0u32;
        let fr2 = count_work(v, o, &mut fl2);
        if fr2 != 0 {
            msg!(" {} item{} still fragmented.", fr2, plural(fr2));
        }
        msg!("\n");
        recheck_event(true, fr2);
        if was_dirty {
            errcode("dirty_kept");
            warnmsg!("{}", DIRTY_KEPT);
        }
    }
    true
}

/// `cmd_recover`
fn cmd_recover(o: &Opts) -> i32 {
    let mut s = Session::default();
    let mut v = Vol::new(Disk::default());
    if !session_open(&mut s, &mut v.d, o, true, false) {
        return s.rc;
    }
    let mut r = repair(o, &mut v.d, false);
    s.recover = r < 0 && r != JR_NEEDS_FSCK;
    s.bad = r == JR_NEEDS_FSCK;
    if r == JR_NONE {
        if vol_open(&mut v, true) == 0 {
            Event::new("recover")
                .bool("found", false)
                .bool("dirty", v.was_dirty)
                .emit();
            if v.was_dirty {
                msg!(
                    "No interrupted XFDefrag run found. The volume is marked dirty: repair it \
                     ({REPAIR_HINT}).\n"
                );
            } else {
                msg!("No interrupted XFDefrag run found; the volume is clean.\n");
            }
            vol_close(&mut v);
        } else {
            r = JR_ERR;
        }
    }
    s.rc = if s.recover {
        EXIT_RECOVER
    } else if r < 0 {
        EXIT_ERR
    } else {
        EXIT_OK
    };
    session_close(&s, &mut v.d)
}

/// `cmd_copy`
fn cmd_copy(o: &Opts) -> i32 {
    let mut s = Session::default();
    let mut v = Vol::new(Disk::default());
    let write = !o.dry_run;
    if !session_open(&mut s, &mut v.d, o, write, write) {
        return s.rc;
    }
    if (if write {
        open_fs(&mut v, o.force)
    } else {
        open_dry(&mut v, o)
    }) < 0
    {
        return session_close(&s, &mut v.d);
    }
    v.verify = !o.no_verify;
    v.keep_chains = o.keep_chains;
    let r = copy_into(
        &mut v,
        &o.src,
        &o.dst,
        o.dry_run,
        o.overwrite,
        o.jdir.as_deref(),
    );
    if r == MV_OK {
        s.rc = EXIT_OK;
    } else if r == MV_STOPPED {
        s.rc = EXIT_STOPPED; // the file was not copied
    } else {
        session_failed(&mut s, r);
    }
    let was_dirty = v.was_dirty;
    vol_close(&mut v);
    if s.rc == EXIT_OK && write {
        // re-read everything from disk and check it again
        if open_fs(&mut v, was_dirty) < 0 {
            recheck_event(false, 0);
            errcode("inconsistent");
            errmsg!(
                "the volume failed its consistency check after copying!\n       \
                 Repair it ({REPAIR_HINT}).\n"
            );
            s.rc = EXIT_ERR;
            s.bad = true;
        } else {
            msg!("Re-checked the volume: consistent.\n");
            recheck_event(true, 0);
            if was_dirty {
                errcode("dirty_kept");
                warnmsg!("{}", DIRTY_KEPT);
            }
            vol_close(&mut v);
        }
    }
    session_close(&s, &mut v.d)
}

/// `cmd_list`: a `volume` event per FAT/exFAT volume, then the list as
/// text. (C asked to run as root when some drives could not be read; it
/// never did with --json, plat_run_as_root.)
fn cmd_list(o: &Opts) -> i32 {
    let mut vi = list_volumes(o.all);
    if vi.is_empty() {
        msg!(
            "No {}FAT or exFAT volumes found.\n",
            if o.all { "" } else { "removable " }
        );
        if !is_root() {
            if let Some(h) = plat_list_hint() {
                msg!("({})\n", h);
            }
        }
        return EXIT_OK;
    }
    for x in vi.iter_mut() {
        sanitize_display(&mut x.label);
        sanitize_display(&mut x.mount);
        Event::new("volume")
            .str("device", &x.dev)
            .str("fs", &x.fstype)
            .str("label", &x.label)
            .str("mounted_at", &x.mount)
            .u64("size", x.size)
            .bool("removable", x.removable)
            .bool("internal", x.internal)
            .emit();
    }
    msg!(
        "  {} {} {} {} {}\n",
        ljust("DEVICE", 16),
        ljust("TYPE", 6),
        ljust("SIZE", 10),
        ljust("NAME", 20),
        "MOUNTED AT"
    );
    for x in &vi {
        msg!(
            "  {} {} {} {} {}\n",
            ljust(&x.dev, 16),
            ljust(&x.fstype, 6),
            ljust(&human_size(x.size), 10),
            ljust(if x.label.is_empty() { "-" } else { &x.label }, 20),
            if x.mount.is_empty() { "-" } else { &x.mount }
        );
    }
    EXIT_OK
}

// ------------------------------------------------------------------
// Options: GNU getopt_long as glibc does it with "-f:nycvqhV"
// ------------------------------------------------------------------

const O_MAP: i32 = 1000;
const O_NOMAP: i32 = 1001;
const O_KEEP: i32 = 1002;
const O_NOVERIFY: i32 = 1003;
const O_NOREMOUNT: i32 = 1004;
const O_PART: i32 = 1005;
const O_FORCE: i32 = 1006;
const O_JDIR: i32 = 1007;
const O_ALL: i32 = 1008;
const O_OVERWRITE: i32 = 1009;
const O_JSON: i32 = 1010;
const O_FD: i32 = 1011;
const O_PKCWD: i32 = 1012;
const O_PKENV: i32 = 1013;
const O_TYPE: i32 = 1014;
const O_UNIT: i32 = 1015;
const O_LABEL: i32 = 1016;

struct LongOpt {
    name: &'static str,
    has_arg: bool,
    val: i32,
}

const fn lo(name: &'static str, has_arg: bool, val: i32) -> LongOpt {
    LongOpt { name, has_arg, val }
}

/// main.c's table, in its order (abbreviations are matched against all of
/// it, so the pkexec ones stay, to be refused).
const LONG_OPTS: [LongOpt; 25] = [
    lo("file", true, b'f' as i32),
    lo("dry-run", false, b'n' as i32),
    lo("yes", false, b'y' as i32),
    lo("consolidate", false, b'c' as i32),
    lo("verbose", false, b'v' as i32),
    lo("quiet", false, b'q' as i32),
    lo("help", false, b'h' as i32),
    lo("version", false, b'V' as i32),
    lo("map", false, O_MAP),
    lo("no-map", false, O_NOMAP),
    lo("keep-chains", false, O_KEEP),
    lo("no-verify", false, O_NOVERIFY),
    lo("no-remount", false, O_NOREMOUNT),
    lo("partition", true, O_PART),
    lo("force", false, O_FORCE),
    lo("journal-dir", true, O_JDIR),
    lo("all", false, O_ALL),
    lo("overwrite", false, O_OVERWRITE),
    lo("json", false, O_JSON),
    lo("fd", true, O_FD),
    lo("pkexec-cwd", true, O_PKCWD),
    lo("pkexec-env", true, O_PKENV),
    // format (v1.6): no prefix of an option of v1.3 becomes ambiguous
    lo("type", true, O_TYPE),
    lo("unit", true, O_UNIT),
    lo("label", true, O_LABEL),
];

/// Short options with their argument flag ("f:nycvqhV").
fn short_opt(c: u8) -> Option<bool> {
    match c {
        b'f' => Some(true),
        b'n' | b'y' | b'c' | b'v' | b'q' | b'h' | b'V' => Some(false),
        _ => None,
    }
}

/// One result of getopt_long: Pos = 1 (a non-option, RETURN_IN_ORDER),
/// Opt(val, optarg), or Bad ('?').
#[derive(Debug, PartialEq, Eq)]
enum Got {
    Pos(String),
    Opt(i32, Option<String>),
    Bad,
}

/// getopt_long over `args` (without the program name), as glibc does with
/// a leading '-' in the option string: non-options come back in order,
/// "--" ends everything (what follows is ignored, as main.c never reads
/// it), unique prefixes of long options are accepted.
fn getopt_long(args: &[String]) -> Vec<Got> {
    let mut out = Vec::new();
    let n = args.len();
    let mut i = 0;
    while i < n {
        let a = args[i].as_str();
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a.len() == 1 {
            out.push(Got::Pos(a.to_string()));
            i += 1;
            continue;
        }
        if let Some(body) = a.strip_prefix("--") {
            i += 1;
            let (name, val) = match body.find('=') {
                Some(e) => (&body[..e], Some(&body[e + 1..])),
                None => (body, None),
            };
            let opt = match LONG_OPTS.iter().find(|o| o.name == name) {
                Some(o) => Some(o),
                None => {
                    let mut m = LONG_OPTS.iter().filter(|o| o.name.starts_with(name));
                    match (m.next(), m.next()) {
                        (Some(o), None) => Some(o),
                        _ => None, // unknown, or ambiguous
                    }
                }
            };
            let Some(o) = opt else {
                out.push(Got::Bad);
                continue;
            };
            match (o.has_arg, val) {
                (false, Some(_)) => out.push(Got::Bad),
                (false, None) => out.push(Got::Opt(o.val, None)),
                (true, Some(v)) => out.push(Got::Opt(o.val, Some(v.to_string()))),
                (true, None) => {
                    if i < n {
                        out.push(Got::Opt(o.val, Some(args[i].clone())));
                        i += 1;
                    } else {
                        out.push(Got::Bad);
                    }
                }
            }
            continue;
        }
        // a cluster of short options: "-ny", "-ffile", "-f file"
        let b = a.as_bytes();
        let mut k = 1;
        i += 1;
        while k < b.len() {
            let c = b[k];
            k += 1;
            match short_opt(c) {
                None => out.push(Got::Bad),
                Some(false) => out.push(Got::Opt(i32::from(c), None)),
                Some(true) => {
                    if k < b.len() {
                        out.push(Got::Opt(i32::from(c), Some(a[k..].to_string())));
                    } else if i < n {
                        out.push(Got::Opt(i32::from(c), Some(args[i].clone())));
                        i += 1;
                    } else {
                        out.push(Got::Bad);
                    }
                    break;
                }
            }
        }
    }
    out
}

/// `strtol(s, &end, 10)` accepted only whole and in range of a long: None
/// where main.c sees errno, no digits, or characters after them.
fn strtol(s: &str) -> Option<i64> {
    let t = s.trim_start_matches([' ', '\t', '\n', '\x0B', '\x0C', '\r']);
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut v: i128 = 0;
    for c in digits.bytes() {
        v = v * 10 + i128::from(c - b'0');
        if v > i128::from(i64::MAX) + 1 {
            return None; // ERANGE
        }
    }
    let v = if neg { -v } else { v };
    i64::try_from(v).ok()
}

/// `reorder_file_args`: "-f -n FILE" means "-n -f FILE": options between
/// -f and its PATH move before -f, with the argument of one that takes one.
/// `args` has no program name (C's argv[1..]).
fn reorder_file_args(args: &mut [String]) {
    let argc = args.len();
    let mut i = 0;
    while i + 1 < argc {
        if args[i] == "--" {
            return;
        }
        if args[i] != "-f" && args[i] != "--file" {
            i += 1;
            continue;
        }
        let mut k = i + 1; // first token after -f
        while k < argc
            && args[k].starts_with('-')
            && args[k].len() > 1
            && args[k] != "--"
            && !std::path::Path::new(&args[k]).exists()
        {
            let takes_arg = matches!(
                args[k].as_str(),
                "--partition"
                    | "--journal-dir"
                    | "--fd"
                    | "--pkexec-cwd"
                    | "--pkexec-env"
                    | "--type"
                    | "--unit"
                    | "--label"
                    | "-f"
                    | "--file"
            );
            k += if takes_arg && k + 1 < argc { 2 } else { 1 };
        }
        if k == i + 1 {
            i += 1;
            continue;
        }
        // rotate args[i .. k-1] so that the -f goes last
        args[i..k].rotate_left(1);
        i = k;
    }
}

/// -h, -V and errors end the parsing: the first one met wins.
fn set_first(first: &mut First, f: First) {
    if *first == First::Go {
        *first = f;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum First {
    Go,
    Help,
    Version,
    BadOpt,
    BadFd,
    BadPart,
}

/// `main_cmd`: parse the arguments (without the program name) and run the
/// command. The exit code (EXIT_*). Always `--json` (ADR-003).
pub fn main_cmd(argv: &[String]) -> i32 {
    let mut args = argv.to_vec();
    let mut o = Opts::default();
    reorder_file_args(&mut args);
    // allow options before and after the command and arguments
    let mut pos: Vec<String> = Vec::new();
    // -h, -V and errors end the parsing, the first one met wins
    let mut first = First::Go;
    for g in getopt_long(&args) {
        let (c, optarg) = match g {
            Got::Pos(p) => {
                pos.push(p);
                continue;
            }
            Got::Bad => {
                set_first(&mut first, First::BadOpt);
                continue;
            }
            Got::Opt(c, a) => (c, a.unwrap_or_default()),
        };
        match c {
            c if c == i32::from(b'f') => o.files.push(optarg),
            c if c == i32::from(b'n') => o.dry_run = true,
            c if c == i32::from(b'y') => o.yes = true,
            c if c == i32::from(b'c') => o.consolidate = true,
            c if c == i32::from(b'v') => out::with_run(|r| r.verbose += 1),
            c if c == i32::from(b'q') => out::with_run(|r| r.quiet = true),
            c if c == i32::from(b'h') => set_first(&mut first, First::Help),
            c if c == i32::from(b'V') => set_first(&mut first, First::Version),
            O_MAP => o.map = true,
            O_NOMAP => o.no_map = true,
            O_KEEP => o.keep_chains = true,
            O_NOVERIFY => o.no_verify = true,
            O_NOREMOUNT => o.no_remount = true,
            O_PART => match strtol(&optarg) {
                Some(n) if (1..=i64::from(i32::MAX)).contains(&n) => o.partition = n as i32,
                _ => set_first(&mut first, First::BadPart),
            },
            O_FORCE => o.force = true,
            O_JDIR => o.jdir = Some(optarg),
            O_ALL => o.all = true,
            O_OVERWRITE => o.overwrite = true,
            O_JSON => {} // always on
            O_TYPE => o.format.kind = Some(optarg),
            O_UNIT => o.format.unit = Some(optarg),
            O_LABEL => o.format.label = Some(optarg),
            O_FD => match strtol(&optarg) {
                Some(fd) if (3..=i64::from(i32::MAX)).contains(&fd) => {
                    out::with_run(|r| r.fd = fd as i32)
                }
                _ => set_first(&mut first, First::BadFd),
            },
            // the run as root through pkexec is not ported (ADR-003)
            _ => set_first(&mut first, First::BadOpt),
        }
    }
    if first == First::BadOpt {
        errcode("usage");
        errmsg!("invalid option (try --help)\n");
        return EXIT_USAGE;
    }
    if first == First::BadFd || first == First::BadPart {
        errcode("usage");
        if first == First::BadFd {
            errmsg!("--fd needs a file descriptor number (not 0, 1 or 2)\n");
        } else {
            errmsg!("--partition needs a partition number\n");
        }
        return EXIT_USAGE;
    }
    if first == First::Help {
        return EXIT_OK; // usage() is not ported (ADR-003)
    }
    if first == First::Version {
        out::Event::new("version")
            .str("version", env!("CARGO_PKG_VERSION"))
            .emit();
        return EXIT_OK;
    }
    if pos.is_empty() && o.files.is_empty() {
        errcode("usage");
        errmsg!("--json needs a command (try --help)\n");
        return EXIT_USAGE;
    }

    // The command word is optional: "xfdefrag FILE" means defrag.
    const CMDS: [&str; 10] = [
        "list", "check", "analyze", "status", "map", "defrag", "run", "copy", "recover", "format",
    ];
    let mut argi = 0;
    o.cmd = "defrag".to_string();
    if let Some(p0) = pos.first() {
        if CMDS.contains(&p0.as_str()) {
            o.cmd = p0.clone();
            argi = 1;
        }
    }
    let cmd_args = &pos[argi..];
    // --json reads "stop" from stdin, so it cannot ask for confirmation
    if !o.yes && !o.dry_run && (o.cmd == "defrag" || o.cmd == "run" || o.cmd == "format") {
        errcode("usage");
        errmsg!("--json needs --yes (or --dry-run) to change the volume\n");
        return EXIT_USAGE;
    }
    if o.dry_run && o.cmd == "recover" {
        errcode("usage");
        errmsg!("recover has no --dry-run; 'xfdefrag check' tells whether a run was interrupted\n");
        return EXIT_USAGE;
    }

    if o.cmd == "list" {
        return cmd_list(&o);
    }
    if o.cmd == "format" {
        // one DEVICE (or image), nothing else: never a file on a drive
        if cmd_args.len() != 1 || !o.files.is_empty() {
            errcode("usage");
            errmsg!("usage: format -y --type exfat|fat32 [--unit BYTES] [--label TEXT] DEVICE\n");
            return EXIT_USAGE;
        }
        return crate::format::cmd_format(&cmd_args[0], o.partition, o.dry_run, o.yes, &o.format);
    }

    let mut t = Targets {
        files: std::mem::take(&mut o.files),
        ..Targets::default()
    };
    let tr = resolve_targets(&o.cmd, cmd_args, &mut t);
    if tr != 0 {
        return tr;
    }
    o.dev = t.dev;
    o.src = t.src;
    o.dst = t.dst;
    o.files = t.files;
    if o.cmd == "copy" {
        return cmd_copy(&o);
    }
    vmsg!(
        "Volume {}{}\n",
        o.dev,
        if o.files.is_empty() {
            ""
        } else {
            ", selected files only"
        }
    );
    match o.cmd.as_str() {
        "check" | "analyze" | "status" => cmd_check(&o, false),
        "map" => cmd_check(&o, true),
        "defrag" | "run" => cmd_defrag(&o),
        "recover" => cmd_recover(&o),
        _ => {
            errcode("usage");
            errmsg!("unknown command '{}' (try --help)\n", o.cmd);
            EXIT_USAGE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn opt(c: u8, a: Option<&str>) -> Got {
        Got::Opt(i32::from(c), a.map(str::to_string))
    }

    #[test]
    fn getopt_returns_positionals_in_order_and_stops_at_dashdash() {
        let g = getopt_long(&s(&["check", "-ny", "img", "--", "-x", "more"]));
        assert_eq!(
            g,
            vec![
                Got::Pos("check".into()),
                opt(b'n', None),
                opt(b'y', None),
                Got::Pos("img".into())
            ]
        );
        // "-" alone is a non-option
        assert_eq!(getopt_long(&s(&["-"])), vec![Got::Pos("-".into())]);
    }

    #[test]
    fn getopt_takes_option_arguments_every_gnu_way() {
        assert_eq!(getopt_long(&s(&["-fa"])), vec![opt(b'f', Some("a"))]);
        assert_eq!(
            getopt_long(&s(&["-nf", "-y"])),
            vec![opt(b'n', None), opt(b'f', Some("-y"))]
        );
        assert_eq!(getopt_long(&s(&["--file=x"])), vec![opt(b'f', Some("x"))]);
        assert_eq!(
            getopt_long(&s(&["--file", "x"])),
            vec![opt(b'f', Some("x"))]
        );
        assert_eq!(getopt_long(&s(&["-f"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--fd"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--yes=1"])), vec![Got::Bad]);
    }

    #[test]
    fn getopt_accepts_unique_prefixes_only() {
        assert_eq!(getopt_long(&s(&["--vers"])), vec![opt(b'V', None)]);
        assert_eq!(getopt_long(&s(&["--a"])), vec![Got::Opt(O_ALL, None)]);
        // verbose/version, no-map/no-verify/no-remount, file/force/fd
        assert_eq!(getopt_long(&s(&["--ver"])), vec![Got::Bad]);
        assert_eq!(getopt_long(&s(&["--no"])), vec![Got::Bad]);
        assert_eq!(
            getopt_long(&s(&["--f", "x"])),
            vec![Got::Bad, Got::Pos("x".into())]
        );
        // an exact name wins over longer ones it prefixes
        assert_eq!(getopt_long(&s(&["--map"])), vec![Got::Opt(O_MAP, None)]);
        assert_eq!(getopt_long(&s(&["--bogus"])), vec![Got::Bad]);
        // an unknown short option does not stop its cluster
        assert_eq!(getopt_long(&s(&["-xn"])), vec![Got::Bad, opt(b'n', None)]);
    }

    #[test]
    fn strtol_needs_a_whole_number() {
        assert_eq!(strtol("3"), Some(3));
        assert_eq!(strtol(" +7"), Some(7));
        assert_eq!(strtol("-2"), Some(-2));
        assert_eq!(strtol("3x"), None);
        assert_eq!(strtol(""), None);
        assert_eq!(strtol("-"), None);
        assert_eq!(strtol("99999999999999999999"), None);
        assert_eq!(strtol("-9223372036854775808"), Some(i64::MIN));
    }

    #[test]
    fn file_option_moves_after_the_options_it_swallowed() {
        let mut a = s(&["defrag", "-f", "-n", "--partition", "2", "/a.txt", "img"]);
        reorder_file_args(&mut a);
        assert_eq!(
            a,
            s(&["defrag", "-n", "--partition", "2", "-f", "/a.txt", "img"])
        );
        // nothing to move
        let mut b = s(&["-f", "/a", "img"]);
        reorder_file_args(&mut b);
        assert_eq!(b, s(&["-f", "/a", "img"]));
    }

    fn keys(e: &serde_json::Value) -> Vec<String> {
        e.as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    }

    fn captured_events(r: &out::Run) -> Vec<serde_json::Value> {
        r.captured
            .iter()
            .filter_map(|o| match o {
                out::Out::Event(v) => Some(v.clone()),
                out::Out::Log(_) => None,
            })
            .collect()
    }

    #[test]
    fn result_and_recheck_keep_the_contract_order() {
        out::install(out::Run::default());
        let st = DfStats {
            bytes_copied: 4096,
            moves: 3,
            files_fixed: 2,
            files_failed: 1,
            flags_set: 4,
            files_packed: 5,
        };
        result_event(true, false, &st, 1.23456);
        recheck_event(true, 7);
        let ev = captured_events(&out::uninstall().unwrap_or_default());
        assert_eq!(
            ev[0],
            serde_json::json!({"v":1,"event":"result","dry_run":true,"stopped":false,
                "defragmented":2,"failed":1,"bytes_copied":4096,"steps":3,"packed":5,
                "marked_contiguous":4,"elapsed":1.235})
        );
        assert_eq!(
            keys(&ev[0]),
            [
                "v",
                "event",
                "dry_run",
                "stopped",
                "defragmented",
                "failed",
                "bytes_copied",
                "steps",
                "packed",
                "marked_contiguous",
                "elapsed"
            ]
        );
        assert_eq!(keys(&ev[1]), ["v", "event", "consistent", "fragmented"]);
        assert_eq!(ev[1]["fragmented"], 7);
    }

    #[test]
    fn count_work_counts_movable_fragmented_items_of_the_selection() {
        use crate::vol::{Extent, Node};
        let ext = |n: u32| -> Vec<Extent> {
            (0..n)
                .map(|k| Extent {
                    lstart: k,
                    pstart: 10 + 2 * k,
                    len: 1,
                })
                .collect()
        };
        let mut v = Vol::new(Disk::default());
        let mk = |ntype, flags, n| Node {
            ntype,
            flags,
            ext: ext(n),
            ..Node::default()
        };
        v.nodes = vec![
            mk(N_ROOT, NF_MOVABLE, 3), // the root never counts
            mk(N_FILE, NF_MOVABLE | NF_SELECTED, 2),
            mk(N_FILE, NF_MOVABLE, 4),
            mk(N_DIR, NF_SELECTED, 2), // a FAT folder stays where it is
            mk(N_FILE, NF_MOVABLE | NF_SELECTED, 1),
        ];
        // keep_chains: contiguous files are never flagged (and
        // node_needs_flag is not asked)
        let mut o = Opts {
            keep_chains: true,
            ..Opts::default()
        };
        let mut flags = 9;
        assert_eq!(count_work(&v, &o, &mut flags), 2);
        assert_eq!(flags, 0);
        o.files = vec!["/a".into()]; // -f: only the selected ones
        assert_eq!(count_work(&v, &o, &mut flags), 1);
    }

    #[test]
    fn session_failed_maps_engine_results_to_exit_codes() {
        let mut s = Session {
            rc: EXIT_ERR,
            ..Session::default()
        };
        session_failed(&mut s, crate::defrag::MV_ERR);
        assert_eq!((s.rc, s.bad), (EXIT_ERR, false));
        session_failed(&mut s, MV_UNRECOVERABLE);
        assert_eq!((s.rc, s.bad), (EXIT_ERR, true));
        session_failed(&mut s, MV_FATAL);
        assert_eq!(s.rc, EXIT_RECOVER);
    }

    #[test]
    fn list_columns_pad_bytes_like_printf() {
        assert_eq!(ljust("sdb1", 6), "sdb1  ");
        assert_eq!(ljust("ñ", 3), "ñ "); // two bytes
        assert_eq!(ljust("toolong", 3), "toolong");
    }

    // ---- whole commands on an image (the other units must be merged) ----

    /// An empty, valid FAT12 or FAT16 volume (fsck.vfat accepts it): boot
    /// sector, two FATs and a fixed root folder of 512 entries.
    fn old_fat_image(fat16: bool) -> Vec<u8> {
        let (tot, fatsz): (u32, u16) = if fat16 { (20000, 80) } else { (4000, 12) };
        let mut img = vec![0u8; tot as usize * 512];
        let b = &mut img[..512];
        b[..3].copy_from_slice(&[0xEB, 0x3C, 0x90]);
        b[3..11].copy_from_slice(b"MSWIN4.1");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 1; // sectors per cluster
        b[14..16].copy_from_slice(&1u16.to_le_bytes()); // reserved
        b[16] = 2; // FATs
        b[17..19].copy_from_slice(&512u16.to_le_bytes()); // root entries
        b[19..21].copy_from_slice(&(tot as u16).to_le_bytes());
        b[21] = 0xF8;
        b[22..24].copy_from_slice(&fatsz.to_le_bytes());
        b[36] = 0x80;
        b[38] = 0x29;
        b[39..43].copy_from_slice(&0x1234_ABCDu32.to_le_bytes());
        b[43..54].copy_from_slice(b"OLDFAT     ");
        b[54..62].copy_from_slice(if fat16 { b"FAT16   " } else { b"FAT12   " });
        b[510] = 0x55;
        b[511] = 0xAA;
        for k in 0..2 {
            let f = 512 + k * usize::from(fatsz) * 512;
            let head: &[u8] = if fat16 {
                &[0xF8, 0xFF, 0xFF, 0xFF]
            } else {
                &[0xF8, 0xFF, 0xFF]
            };
            img[f..f + head.len()].copy_from_slice(head);
        }
        img
    }

    /// v1.6: the way out for a FAT12/16 drive is to format it, which is
    /// the one command that does not refuse it ("old_fat").
    #[test]
    fn an_old_fat_volume_can_be_formatted() {
        let dir = std::env::temp_dir().join(format!("xfdefrag-fmtold-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let img = dir.join("fat16.img");
        std::fs::write(&img, old_fat_image(true)).expect("image");
        let i = img.to_str().unwrap_or("");
        let (rc, ev) = run_events(&["format", "-y", "--type", "exfat", i]);
        assert_eq!(rc, 0, "{ev:?}");
        let (rc, ev) = run_events(&["check", i]);
        assert_eq!(rc, 0, "{ev:?}");
        assert_eq!(ev[0]["fs"], "exFAT");
        // 2 MB is too small for either: nothing is written
        let raw = old_fat_image(false);
        std::fs::write(&img, &raw).expect("image");
        for ty in ["exfat", "fat32"] {
            let (rc, ev) = run_events(&["format", "-y", "--type", ty, i]);
            assert_eq!(rc, 1, "{ev:?}");
            assert!(ev.iter().any(|e| e["code"] == "cluster_size"), "{ev:?}");
        }
        assert_eq!(std::fs::read(&img).expect("image"), raw);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// v1.5 handles only FAT32 and exFAT: every command that opens a
    /// FAT12/16 volume says so ("old_fat", which the app shows as such)
    /// and leaves it exactly as it was.
    #[test]
    fn fat12_and_fat16_volumes_are_refused_and_left_as_they_were() {
        let dir = std::env::temp_dir().join(format!("xfdefrag-oldfat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let src = dir.join("src.bin");
        std::fs::write(&src, vec![7u8; 3000]).expect("source");
        let src = src.to_str().unwrap_or("");
        for fat16 in [false, true] {
            let raw = old_fat_image(fat16);
            let img = dir.join(if fat16 { "fat16.img" } else { "fat12.img" });
            std::fs::write(&img, &raw).expect("image");
            let i = img.to_str().unwrap_or("");
            let dst = format!("{i}:/NEW.BIN");
            let cmds: [&[&str]; 7] = [
                &["check", i],
                &["map", i],
                &["defrag", "-y", "-c", i],
                &["defrag", "-n", i],
                &["recover", "-y", i],
                &["copy", src, &dst],
                &["copy", "-n", src, &dst],
            ];
            for args in cmds {
                let (rc, ev) = run_events(args);
                let codes: Vec<&str> = ev
                    .iter()
                    .filter(|e| e["event"] == "error")
                    .map(|e| e["code"].as_str().unwrap_or(""))
                    .collect();
                assert_eq!((rc, codes), (EXIT_ERR, vec!["old_fat"]), "{args:?}");
                let msg = ev
                    .iter()
                    .find(|e| e["event"] == "error")
                    .and_then(|e| e["message"].as_str())
                    .unwrap_or("");
                assert!(
                    msg.contains(if fat16 { "FAT16" } else { "FAT12" }) && msg.contains("1.4"),
                    "{msg}"
                );
                assert!(
                    std::fs::read(&img).unwrap_or_default() == raw,
                    "{args:?} changed the image"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A volume laid out as FAT32 but with too few clusters for it is FAT16
    /// by Microsoft's rule, the one the engine goes by. It is not an old
    /// FAT: v1.3's refusal stays, and the image is left as it was.
    #[test]
    fn a_fat32_layout_with_too_few_clusters_is_unsupported_not_old() {
        let (tot, fatsz) = (20000u32, 160u32);
        let mut raw = vec![0u8; tot as usize * 512];
        let b = &mut raw[..512];
        b[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
        b[3..11].copy_from_slice(b"MSWIN4.1");
        b[11..13].copy_from_slice(&512u16.to_le_bytes());
        b[13] = 1; // sectors per cluster
        b[14..16].copy_from_slice(&32u16.to_le_bytes()); // reserved
        b[16] = 2; // FATs; root entries, 16-bit size and FAT size stay 0
        b[21] = 0xF8;
        b[32..36].copy_from_slice(&tot.to_le_bytes());
        b[36..40].copy_from_slice(&fatsz.to_le_bytes());
        b[44..48].copy_from_slice(&2u32.to_le_bytes()); // root cluster
        b[66] = 0x29;
        b[82..90].copy_from_slice(b"FAT32   ");
        b[510] = 0x55;
        b[511] = 0xAA;
        let ncl = tot - 32 - 2 * fatsz; // 1 sector per cluster: 19648 < 65525
        let dir = std::env::temp_dir().join(format!("xfdefrag-smallf32-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let img = dir.join("small.img");
        std::fs::write(&img, &raw).expect("image");
        let i = img.to_str().unwrap_or("");
        for args in [
            &["check", i][..],
            &["defrag", "-y", i],
            &["recover", "-y", i],
        ] {
            let (rc, ev) = run_events(args);
            let err: Vec<(&str, &str)> = ev
                .iter()
                .filter(|e| e["event"] == "error")
                .map(|e| {
                    (
                        e["code"].as_str().unwrap_or(""),
                        e["message"].as_str().unwrap_or(""),
                    )
                })
                .collect();
            let want = format!(
                "FAT32 volume with only {ncl} clusters (FAT32 needs at least 65525); this layout \
                 is not supported"
            );
            assert_eq!(
                (rc, err),
                (EXIT_ERR, vec![("unsupported", want.as_str())]),
                "{args:?}"
            );
            assert!(
                std::fs::read(&img).unwrap_or_default() == raw,
                "{args:?} changed the image"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A FAT32 image from rust/eq/mkimg.py (deterministic), in a temporary
    /// folder of its own.
    fn fat32_image(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("xfdefrag-u4-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let img = dir.join("t.img");
        let mk = concat!(env!("CARGO_MANIFEST_DIR"), "/../eq/mkimg.py");
        let st = std::process::Command::new("python3")
            .args([
                mk,
                img.to_str().unwrap_or(""),
                "fat32",
                "40",
                "1",
                "6",
                "0.93",
            ])
            .status()
            .expect("python3");
        assert!(st.success());
        img
    }

    fn run_events(args: &[&str]) -> (i32, Vec<serde_json::Value>) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut ev = Vec::new();
        let rc = crate::run(&args, crate::RunOpts::default(), &mut |v| ev.push(v));
        (rc, ev)
    }

    fn info_and_fragmentation(ev: &[serde_json::Value]) {
        // the v1.3.0 C CLI on the same image
        let mut info = ev[0].clone();
        info["device"] = "t.img".into();
        assert_eq!(
            info,
            serde_json::json!({"v":1,"event":"info","device":"t.img","fs":"FAT32",
                "label":"TESTVOL","cluster_size":512,"clusters":80628,"total_bytes":41281536,
                "free_bytes":21931008,"files":1771,"folders":6,"free_pieces":8983,
                "largest_free":18432,"lost_clusters":0,"bad_clusters":0,"media":"unknown"})
        );
        assert_eq!(
            ev[1],
            serde_json::json!({"v":1,"event":"fragmentation","files":779,"folders":0,
                "bytes":13341312,"pieces":12134,"unflagged":0,"left_in_place":7,"listed":500})
        );
        assert_eq!(
            ev[2],
            serde_json::json!({"v":1,"event":"file",
                "path":"/file number 1143 with a long name.dat",
                "folder":false,"size":96887,"pieces":95,"movable":true,"unflagged":false})
        );
        // the 500th and last file listed
        assert_eq!(
            ev[501]["path"],
            "/Docs/Sub Folder/file number 2101 with a long name.dat"
        );
    }

    fn digits(cells: &serde_json::Value) -> [usize; 6] {
        let mut n = [0; 6];
        for c in cells.as_str().unwrap_or("").bytes() {
            n[usize::from(c - b'0')] += 1;
        }
        n
    }

    #[test]
    #[ignore = "needs python3, mkfs.vfat and mtools (rust/eq/mkimg.py)"]
    fn check_map_gives_what_the_c_cli_gives() {
        let img = fat32_image("check");
        let (rc, ev) = run_events(&["check", "--map", img.to_str().unwrap_or("")]);
        assert_eq!(rc, 0);
        info_and_fragmentation(&ev);
        let names: Vec<&str> = ev
            .iter()
            .map(|e| e["event"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(names.len(), 2 + 500 + 6 + 2);
        let folders: Vec<&str> = ev[502..508]
            .iter()
            .map(|e| e["path"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            folders,
            [
                "/Docs",
                "/music",
                "/DEEP",
                "/Docs/Sub Folder",
                "/DEEP/a",
                "/DEEP/a/b"
            ]
        );
        assert_eq!(ev[508]["per"], 40);
        assert_eq!(ev[508]["clusters"], 80628);
        assert_eq!(digits(&ev[508]["cells"]), [0, 129, 1887, 0, 0, 0]);
        assert_eq!(names[509], "done");
        let _ = std::fs::remove_dir_all(img.parent().unwrap_or(&img));
    }

    #[test]
    #[ignore = "needs python3, mkfs.vfat and mtools (rust/eq/mkimg.py)"]
    fn dry_run_gives_what_the_c_cli_gives() {
        let img = fat32_image("dry");
        let (rc, ev) = run_events(&["defrag", "-n", "-c", img.to_str().unwrap_or("")]);
        assert_eq!(rc, 0);
        info_and_fragmentation(&ev);
        assert_eq!(
            ev[502],
            serde_json::json!({"v":1,"event":"plan","defragment":779,"mark_contiguous":0,
                "consolidate":true,"nothing_to_do":false,"dry_run":true})
        );
        assert_eq!(ev[503]["event"], "map");
        assert_eq!(digits(&ev[503]["cells"]), [0, 129, 1887, 0, 0, 0]);
        let n = ev.len();
        assert_eq!(ev[504]["phase"], "start");
        assert_eq!(ev[504]["cells"], ev[503]["cells"]);
        let last = &ev[n - 3];
        assert_eq!(last["phase"], "done");
        assert_eq!(last["files_done"], 779);
        assert_eq!(digits(&last["cells"]), [914, 1088, 0, 14, 0, 0]);
        assert!(ev[504..n - 2].iter().all(|e| e["event"] == "progress"));
        let mut result = ev[n - 2].clone();
        result["elapsed"] = 0.into();
        assert_eq!(
            result,
            serde_json::json!({"v":1,"event":"result","dry_run":true,"stopped":false,
                "defragmented":779,"failed":0,"bytes_copied":58967552,"steps":5210,
                "packed":1849,"marked_contiguous":0,"elapsed":0})
        );
        assert_eq!(
            ev[n - 1],
            serde_json::json!({"v":1,"event":"done","exit":0})
        );
        let _ = std::fs::remove_dir_all(img.parent().unwrap_or(&img));
    }
}
