//! fat.c: FAT12/16/32 boot sector, folders and dirty marks (U2).
//! FAT12/16 specifics stay in their own branches (ADR-010).

use crate::vol::{FirstFix, Vol};

/// Byte offsets of the 13 name characters in a FAT long-name entry.
pub const LFN_POS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// `sfn_checksum`: checksum of an 8.3 name (11 bytes), for its long-name
/// entries.
pub fn sfn_checksum(_name: &[u8]) -> u8 {
    todo!("U2")
}

/// `fat_load`: load a FAT12/16/32 volume from its boot sector `boot` into
/// `v` (tree, FAT, allocation). 0, or -1 (said).
pub fn fat_load(_v: &mut Vol, _boot: &[u8]) -> i32 {
    todo!("U2")
}

/// `fat_patch_first`: dir_patch function: in the 32-byte short entry `e`,
/// first cluster f.cur -> f.first (f.changed if the entry is not as read).
pub fn fat_patch_first(_v: &Vol, _e: &mut [u8], _f: &mut FirstFix) {
    todo!("U2")
}

/// `fat_set_dirty`: set or clear the FAT dirty marks (FAT[1] bit, boot
/// state byte). 0 or -1.
pub fn fat_set_dirty(_v: &mut Vol, _dirty: bool) -> i32 {
    todo!("U2")
}

/// `fat_update_fsinfo`: FAT32 FSInfo free count; failures are only warnings.
pub fn fat_update_fsinfo(_v: &mut Vol) {
    todo!("U2")
}
