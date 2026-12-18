//! exfat.c: exFAT boot sector, entry sets, up-case table, dirty flag (U2).

use crate::vol::{FirstFix, Vol};

/// `exfat_load`: load an exFAT volume from its boot sector `boot` into `v`
/// (tree, FAT, bitmap). 0, or -1 (said).
pub fn exfat_load(_v: &mut Vol, _boot: &[u8]) -> i32 {
    todo!("U2")
}

/// `exfat_set_checksum`: SetChecksum of the entry set `set` (32 * n bytes).
pub fn exfat_set_checksum(_set: &[u8]) -> u16 {
    todo!("U2")
}

/// `exfat_patch_first`: dir_patch function: in the entry set `set`, first
/// cluster f.cur -> f.first and the NoFatChain flag, checksum updated
/// (f.changed if the set is not as read).
pub fn exfat_patch_first(_v: &Vol, _set: &mut [u8], _f: &mut FirstFix) {
    todo!("U2")
}

/// `exfat_set_dirty`: set or clear VolumeFlags' dirty bit. 0 or -1.
pub fn exfat_set_dirty(_v: &mut Vol, _dirty: bool) -> i32 {
    todo!("U2")
}

/// `exfat_load_upcase`: load and check the up-case table into `v.upcase`
/// (open_fs calls it right after vol_open). 0, or -1 (said).
pub fn exfat_load_upcase(_v: &mut Vol) -> i32 {
    todo!("U2")
}

/// `exfat_name_hash`: NameHash of a UTF-16 name, with the volume's up-case
/// table.
pub fn exfat_name_hash(_v: &Vol, _name: &[u16]) -> u16 {
    todo!("U2")
}
