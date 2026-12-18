//! journal.c: the recovery journal, on this computer and as a copy in a
//! hidden file on the volume (U3). Formats unchanged (ADR-009).
//!
//! Ownership (U0): the open journal lives in `Vol::j`; it keeps no pointer
//! to the volume or the disk. Functions that need them take `&mut Vol` and
//! use `v.j` and `v.d` through field borrows.

use std::os::fd::OwnedFd;

use crate::disk::Disk;
use crate::vol::{Commit, Extent, Vol};

/// `journal_t`
#[derive(Debug, Default)]
pub struct Journal {
    /// The journal file on this computer (C: fd, -1 = None).
    pub fd: Option<OwnedFd>,
    /// Its folder: the file is created and deleted through it (C: dfd).
    pub dfd: Option<OwnedFd>,
    pub path: String,
    pub seq: u32,
    pub since_reset: u32,
    /// bumped at each checkpoint; records carry it
    pub gen: u32,
    /// filesystem offset of the copy on the volume's data, 0 = none
    pub doff: u64,
    pub dcap: u32,
    pub dused: u32,
    /// a record did not fit: the copy is incomplete
    pub doverflow: bool,
    /// the header here says the run keeps that copy
    pub had_disk: bool,
}

/// In the root folder, hidden + system.
pub const JOURNAL_FILE_NAME: &str = "XFDEFRAG.JNL";
/// Its FAT short name, as stored (11 bytes).
pub const JOURNAL_FILE_SFN: &[u8; 11] = b"XFDEFRAGJNL";
/// Its size cap; recovery looks no further.
pub const JOURNAL_FILE_MAX: u64 = 16 << 20;
/// Its smallest usable size.
pub const JOURNAL_FILE_MIN: u32 = 4096;

/// Results of journal_recover: nothing to do.
pub const JR_NONE: i32 = 0;
/// Recovered.
pub const JR_DONE: i32 = 1;
/// Error ('recover' may succeed later).
pub const JR_ERR: i32 = -1;
/// Not confirmed because stdin is not a terminal (a usage error: exit 2).
pub const JR_UNCONFIRMED: i32 = -2;
/// 'recover' cannot do it: the volume needs fsck (said already).
pub const JR_NEEDS_FSCK: i32 = -3;

/// Journal header flags: on-volume copy: a record did not fit.
pub const JH_FLAG_INCOMPLETE: u32 = 0x01;
/// The volume was dirty before the run (--force).
pub const JH_FLAG_KEEP_DIRTY: u32 = 0x02;
/// Journal on this computer: the run keeps the copy on the volume.
pub const JH_FLAG_HAD_DISK: u32 = 0x04;

/// `jfacts_t`: what recovery finds: the journal on this computer (host) and
/// the copy on the drive, each when valid and for this volume.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JFacts {
    pub host: bool,
    pub drive: bool,
    pub hflags: u32,
    pub dflags: u32,
    pub hgen: u32,
    pub dgen: u32,
    /// reading the drive's copy failed
    pub drive_unreadable: bool,
    /// the volume is marked dirty, or cannot tell
    pub dirty: bool,
}

/// journal_decide's answers (see `journal_decide`).
pub const JD_NONE: i32 = 0;
pub const JD_DISCARD: i32 = 1;
pub const JD_UNREADABLE: i32 = 2;
pub const JD_STALE: i32 = 3;
pub const JD_INCOMPLETE: i32 = 4;
pub const JD_INCOMPLETE_CLEAN: i32 = 5;
pub const JD_APPLY_HOST: i32 = 6;
pub const JD_APPLY_DRIVE: i32 = 7;

/// `jstatus_t`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JStatus {
    /// journal_decide's answer (JD_*)
    pub act: i32,
    /// the volume is marked dirty, or cannot tell
    pub dirty: bool,
}

/// `journal_log`: append the record of one step (commit `c`, the new run
/// new_start/new_len, the old extents) to `v.j` (which must be open), and to
/// its copy on the volume. 0, or -1 (said).
pub fn journal_log(
    _v: &mut Vol,
    _c: &Commit,
    _new_start: u32,
    _new_len: u32,
    _old: &[Extent],
) -> i32 {
    todo!("U3")
}

/// `journal_attach_disk`: start keeping the copy on the volume, in `cap`
/// bytes at filesystem offset `off`. 0 or -1.
pub fn journal_attach_disk(_v: &mut Vol, _off: u64, _cap: u32) -> i32 {
    todo!("U3")
}

/// `journal_detach_disk`: stop keeping the copy on the volume.
pub fn journal_detach_disk(_j: &mut Journal) {
    todo!("U3")
}

/// `journal_note_disk`: say in the header of `v.j` whether the run keeps the
/// copy on the volume. 0 or -1 (said).
pub fn journal_note_disk(_v: &mut Vol, _on: bool) -> i32 {
    todo!("U3")
}

/// `journal_header_at`: does the data at `off` start with the journal magic
/// (ours, not a user's file)?
pub fn journal_header_at(_d: &mut Disk, _off: u64) -> bool {
    todo!("U3")
}

/// `journal_end`: close the journal; with `remove_file`, delete it.
pub fn journal_end(_j: &mut Journal, _remove_file: bool) {
    todo!("U3")
}

/// `journal_recover`: finish or undo an interrupted run on `d` (journal
/// folder `dir`, None = the default). JR_*.
pub fn journal_recover(_d: &mut Disk, _dir: Option<&str>, _interactive: bool) -> i32 {
    todo!("U3")
}

/// `journal_decide`: the one decision, pure. `*older_host`: the host's
/// journal is of an older run than the drive's copy.
pub fn journal_decide(_f: &JFacts, _older_host: &mut bool) -> i32 {
    todo!("U3")
}

/// `journal_status`: what journal_recover would do with this volume,
/// without a word or a write.
pub fn journal_status(_d: &mut Disk, _dir: Option<&str>) -> JStatus {
    todo!("U3")
}

/// `journal_start`: start a journaled run: the journal on this computer (in
/// `v.j`), the volume marked dirty, then (if on_volume) the journal file on
/// the volume (`keep`: see journal_file_setup). MV_OK; MV_ERR: failed, the
/// volume as before; MV_FATAL: needs 'recover'; MV_UNRECOVERABLE: fsck.
pub fn journal_start(_v: &mut Vol, _jdir: Option<&str>, _on_volume: bool, _keep: u32) -> i32 {
    todo!("U3")
}

/// `journal_finish`: end a journaled run whose steps are all complete: the
/// journal file removed, the volume marked clean, the journal here
/// deleted; `v.j` becomes None. MV_OK or MV_FATAL (said).
pub fn journal_finish(_v: &mut Vol) -> i32 {
    todo!("U3")
}

/// `journal_abort`: something failed or was stopped after journal_start:
/// keep the journal and let recovery undo the run now. MV_ERR, MV_FATAL or
/// MV_UNRECOVERABLE (said).
pub fn journal_abort(_v: &mut Vol, _jdir: Option<&str>) -> i32 {
    todo!("U3")
}

/// `journal_fail`: a commit write failed: keep the journal and leave the
/// volume to 'xfdefrag recover'. MV_FATAL (said).
pub fn journal_fail(_v: &mut Vol) -> i32 {
    todo!("U3")
}

/// `journal_maybe_checkpoint`: between steps: once the journal is long
/// enough (or its copy half full), flush the volume and forget the steps
/// logged so far. 0 or -1.
pub fn journal_maybe_checkpoint(_v: &mut Vol) -> i32 {
    todo!("U3")
}
