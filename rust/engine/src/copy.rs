//! copy.c: copying a file onto the volume in one piece, and the journal
//! file on the volume (U6).

use crate::vol::Vol;

/// `journal_file_setup`: create (or reuse) the hidden journal file on the
/// volume and attach it to `v.j`; `keep` free clusters must stay available
/// in one run. 0 also when there is no room; MV_ERR, or MV_FATAL.
pub fn journal_file_setup(_v: &mut Vol, _keep: u32) -> i32 {
    todo!("U6")
}

/// `journal_file_invalidate`: wipe the header of a journal file an earlier
/// run left on the volume. Call before marking the volume dirty. 0 or -1.
pub fn journal_file_invalidate(_v: &mut Vol) -> i32 {
    todo!("U6")
}

/// `journal_file_remove`: delete the journal file from the volume, if
/// there is one. 0, MV_ERR, or MV_FATAL.
pub fn journal_file_remove(_v: &mut Vol) -> i32 {
    todo!("U6")
}

/// `copy_into`: copy the file `src` onto the volume as `dst_path` in one
/// piece. MV_OK, MV_STOPPED (not copied; a folder may have grown by one
/// cluster), MV_FATAL, MV_UNRECOVERABLE or MV_ERR.
pub fn copy_into(
    _v: &mut Vol,
    _src: &str,
    _dst_path: &str,
    _dry_run: bool,
    _overwrite: bool,
    _jdir: Option<&str>,
) -> i32 {
    todo!("U6")
}
