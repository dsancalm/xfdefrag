//! fat.c: FAT12/16/32 boot sector, folders and dirty marks (U2).
//! FAT12/16 specifics stay in their own branches (ADR-010).

use crate::disk::{disk_read, disk_read_quiet, disk_write, disk_write_quiet};
use crate::journal::JOURNAL_FILE_SFN;
use crate::out::errcode;
use crate::util::{
    bit_set, rd16, rd32, sanitize_display, strerror, until_nul, utf16_to_utf8, wr16, wr32,
    AlignedBuf,
};
use crate::vol::{
    boot_parse, fat1_dirty, fat_flush, fat_flush_mirrors_first, fat_get, fat_read_copy, fat_set,
    is_journal_attr, is_journal_file, node_new, node_path, node_read_data, vol_claim_dir,
    vol_free_count, walk_chain, FirstFix, Vol, ATTR_DIR, ATTR_LABEL, ATTR_LFN, BOOT_STATE_DIRTY,
    FAT16_CLEAN_BIT, FAT32_CLEAN_BIT, FS_FAT12, FS_FAT16, FS_FAT32, MAX_SPANS, NF_FIXEDROOT,
    NF_MOVABLE, N_DIR, N_FILE, N_ROOT, N_SYS, OWNER_NONE,
};
use crate::{errmsg, warnmsg};

/// Byte offsets of the 13 name characters in a FAT long-name entry.
pub const LFN_POS: [usize; 13] = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];

/// Code page 437, bytes 0x80..0xFF, as UTF-16.
const CP437_HIGH: [u16; 128] = [
    0x00C7, 0x00FC, 0x00E9, 0x00E2, 0x00E4, 0x00E0, 0x00E5, 0x00E7, 0x00EA, 0x00EB, 0x00E8, 0x00EF,
    0x00EE, 0x00EC, 0x00C4, 0x00C5, 0x00C9, 0x00E6, 0x00C6, 0x00F4, 0x00F6, 0x00F2, 0x00FB, 0x00F9,
    0x00FF, 0x00D6, 0x00DC, 0x00A2, 0x00A3, 0x00A5, 0x20A7, 0x0192, 0x00E1, 0x00ED, 0x00F3, 0x00FA,
    0x00F1, 0x00D1, 0x00AA, 0x00BA, 0x00BF, 0x2310, 0x00AC, 0x00BD, 0x00BC, 0x00A1, 0x00AB, 0x00BB,
    0x2591, 0x2592, 0x2593, 0x2502, 0x2524, 0x2561, 0x2562, 0x2556, 0x2555, 0x2563, 0x2551, 0x2557,
    0x255D, 0x255C, 0x255B, 0x2510, 0x2514, 0x2534, 0x252C, 0x251C, 0x2500, 0x253C, 0x255E, 0x255F,
    0x255A, 0x2554, 0x2569, 0x2566, 0x2560, 0x2550, 0x256C, 0x2567, 0x2568, 0x2564, 0x2565, 0x2559,
    0x2558, 0x2552, 0x2553, 0x256B, 0x256A, 0x2518, 0x250C, 0x2588, 0x2584, 0x258C, 0x2590, 0x2580,
    0x03B1, 0x00DF, 0x0393, 0x03C0, 0x03A3, 0x03C3, 0x00B5, 0x03C4, 0x03A6, 0x0398, 0x03A9, 0x03B4,
    0x221E, 0x03C6, 0x03B5, 0x2229, 0x2261, 0x00B1, 0x2265, 0x2264, 0x2320, 0x2321, 0x00F7, 0x2248,
    0x00B0, 0x2219, 0x00B7, 0x221A, 0x207F, 0x00B2, 0x25A0, 0x00A0,
];

/// A code page 437 byte as UTF-16.
fn cp437(c: u8) -> u16 {
    if c < 0x80 {
        u16::from(c)
    } else {
        CP437_HIGH[usize::from(c - 0x80)]
    }
}

/// `sfn_checksum`: checksum of an 8.3 name (11 bytes), for its long-name
/// entries.
pub fn sfn_checksum(name: &[u8]) -> u8 {
    let mut s: u8 = 0;
    for &c in &name[..11] {
        s = ((s & 1) << 7).wrapping_add(s >> 1).wrapping_add(c);
    }
    s
}

/// `sfn_to_utf8`: the 8.3 name of entry `e` (lower case where the entry
/// says so), into a C buffer of `outsz` bytes.
fn sfn_to_utf8(e: &[u8], outsz: usize) -> String {
    let mut u: Vec<u16> = Vec::with_capacity(12);
    let mut last: i32 = 7;
    while last >= 0 && e[last as usize] == b' ' {
        last -= 1;
    }
    for i in 0..=last {
        let i = i as usize;
        let mut c = if i == 0 && e[0] == 0x05 { 0xE5 } else { e[i] };
        if (e[12] & 0x08) != 0 && c.is_ascii_uppercase() {
            c += 32;
        }
        u.push(cp437(c));
    }
    let mut elast: usize = 10;
    while elast >= 8 && e[elast] == b' ' {
        elast -= 1;
    }
    if elast >= 8 {
        u.push(u16::from(b'.'));
        for &c in &e[8..=elast] {
            let mut c = c;
            if (e[12] & 0x10) != 0 && c.is_ascii_uppercase() {
                c += 32;
            }
            u.push(cp437(c));
        }
    }
    utf16_to_utf8(&u, outsz)
}

/// `label_to_utf8`: a volume label (11 OEM bytes, boot sector or root
/// folder entry) as UTF-8 for a C buffer of `outsz` bytes; "NO NAME" means
/// none.
fn label_to_utf8(b: &[u8], outsz: usize) -> String {
    let mut n = 0;
    while n < 11 && b[n] != 0 {
        n += 1;
    }
    while n > 0 && b[n - 1] == b' ' {
        n -= 1;
    }
    if n == 7 && &b[..7] == b"NO NAME" {
        n = 0;
    }
    let u: Vec<u16> = b[..n].iter().map(|&c| cp437(c)).collect();
    let mut out = until_nul(&utf16_to_utf8(&u, outsz)).to_string();
    sanitize_display(&mut out);
    out
}

/// C `sizeof v->label`.
const LABEL_SZ: usize = 96;

/// `parse_dir`: read folder `dni`'s entries into child nodes; folders go
/// to `queue`. 0, or -1 (said).
fn parse_dir(v: &mut Vol, dni: u32, queue: &mut Vec<u32>) -> i32 {
    let mut data = Vec::new();
    if node_read_data(v, dni, &mut data) < 0 {
        return -1;
    }
    let len = data.len() as u64;
    let is_root = v.nodes[dni as usize].ntype == N_ROOT;

    let mut lfn = [0u16; 20 * 13 + 1];
    let mut lfn_next: i32 = -1; // next expected ordinal; 0 = complete, -1 = none
    let mut lfn_count: i32 = 0;
    let mut lfn_cks: u8 = 0;
    let mut label_seen = false;

    let mut off: u64 = 0;
    while off + 32 <= len {
        let e = &data[off as usize..off as usize + 32];
        let this = off;
        off += 32;
        if e[0] == 0x00 {
            break;
        }
        if e[0] == 0xE5 {
            lfn_next = -1;
            continue;
        }
        let attr = e[11];
        if u16::from(attr & 0x3F) == ATTR_LFN {
            let ord = i32::from(e[0] & 0x1F);
            if e[0] & 0x40 != 0 {
                if !(1..=20).contains(&ord) {
                    lfn_next = -1;
                    continue;
                }
                lfn.fill(0);
                lfn_cks = e[13];
                lfn_count = 0;
            } else if lfn_next <= 0 || ord != lfn_next || e[13] != lfn_cks {
                lfn_next = -1;
                continue;
            }
            let base = ((ord - 1) * 13) as usize;
            for (i, &p) in LFN_POS.iter().enumerate() {
                lfn[base + i] = rd16(&e[p..]);
            }
            lfn_count += 1;
            lfn_next = ord - 1;
            continue;
        }
        if u16::from(attr) & ATTR_LABEL != 0 {
            // the root folder's label entry wins over the boot sector's
            // copy, as for libblkid (LABEL) and Windows
            if is_root && !label_seen {
                v.label = label_to_utf8(e, LABEL_SZ);
                label_seen = true;
            }
            lfn_next = -1;
            continue;
        }
        if e[0] == b'.' && (e[1] == b' ' || (e[1] == b'.' && e[2] == b' ')) {
            lfn_next = -1;
            continue;
        }

        let mut nentries: i32 = 1;
        let name = if lfn_next == 0 && lfn_cks == sfn_checksum(e) {
            let mut n = 0;
            while n < 20 * 13 && lfn[n] != 0x0000 && lfn[n] != 0xFFFF {
                n += 1;
            }
            nentries += lfn_count;
            utf16_to_utf8(&lfn[..n], 1024)
        } else {
            sfn_to_utf8(e, 1024)
        };
        let name = until_nul(&name).to_string();
        lfn_next = -1;

        let mut fc = u32::from(rd16(&e[26..]));
        if v.fs == FS_FAT32 {
            fc |= u32::from(rd16(&e[20..])) << 16;
        }
        let size = rd32(&e[28..]);
        let isdir = u16::from(attr) & ATTR_DIR != 0;

        let ni = node_new(v, dni, if isdir { N_DIR } else { N_FILE }, Some(&name));
        let n = &mut v.nodes[ni as usize];
        n.entry_off = this;
        n.nentries = nentries as u16;
        let path = node_path(v, ni);
        if isdir {
            // Directories are left in place: moving one would also require
            // rewriting the ".." entries of its subdirectories.
            if fc == 0
                || walk_chain(v, fc, 0, ni, Some(&path)) < 0
                || vol_claim_dir(v, ni, &path) < 0
            {
                if fc == 0 {
                    errmsg!("{}: directory without clusters\n", path);
                }
                return -1;
            }
            let cs = u64::from(v.cs);
            let n = &mut v.nodes[ni as usize];
            n.size = u64::from(n.nclusters) * cs;
            n.valid = n.size;
            v.ndirs += 1;
            queue.push(ni);
        } else {
            // ours: its stored short name (it has no long one) and the
            // system attribute, as recovery finds it; a user's file of
            // that name is not ours
            let jf = is_journal_file(dni, Some(&name), false)
                && &e[..11] == JOURNAL_FILE_SFN
                && is_journal_attr(u16::from(attr));
            let n = &mut v.nodes[ni as usize];
            n.size = u64::from(size);
            n.valid = u64::from(size);
            n.flags = if jf { 0 } else { NF_MOVABLE };
            if jf {
                n.ntype = N_SYS; // ours: never moved, not reported
            }
            let cnt = u64::from(size).div_ceil(u64::from(v.cs));
            let cnt = cnt as u32;
            if cnt == 0 && fc != 0 {
                errmsg!("{}: empty file has clusters allocated\n", path);
                return -1;
            }
            if cnt != 0 && (fc == 0 || walk_chain(v, fc, cnt, ni, Some(&path)) < 0) {
                if fc == 0 {
                    errmsg!("{}: file has a size but no clusters\n", path);
                }
                return -1;
            }
            if !jf {
                v.nfiles += 1;
            }
        }
    }
    0
}

/// `fat_load`: load a FAT12/16/32 volume from its boot sector `boot` into
/// `v` (tree, FAT, allocation). 0, or -1 (said).
pub fn fat_load(v: &mut Vol, b: &[u8]) -> i32 {
    let ss = u32::from(rd16(&b[11..]));
    let rsvd = u32::from(rd16(&b[14..]));
    let nfats = u32::from(b[16]);
    let rootent = u32::from(rd16(&b[17..]));
    let fatsz16 = u32::from(rd16(&b[22..]));
    let g = boot_parse(b);
    v.fs = g.fs;
    if g.fat_bytes > u64::from(u32::MAX) {
        errmsg!("FAT size in the boot sector is out of range\n");
        return -1;
    }
    v.fsname = match v.fs {
        FS_FAT12 => "FAT12",
        FS_FAT16 => "FAT16",
        _ => "FAT32",
    };
    v.ss = g.ss;
    v.cs = g.cs;
    v.ncl = g.ncl;
    v.nfats = g.nfats;
    v.fat_off = g.fat_start;
    v.fat_bytes = g.fat_bytes as u32;
    v.heap_off = g.heap;
    v.vol_bytes = g.vol_bytes;
    v.fat_mirror = true;
    v.fat_active = 0;

    let mut ext = &b[36..]; // FAT12/16 extended BPB
    let mut root_cluster = 0u32;
    if v.fs == FS_FAT32 {
        if rootent != 0 || fatsz16 != 0 || rd16(&b[42..]) != 0 {
            errcode("unsupported");
            errmsg!("unsupported FAT32 variant\n");
            return -1;
        }
        let xf = rd16(&b[40..]);
        if xf & 0x80 != 0 {
            v.fat_mirror = false;
            v.fat_active = u32::from(xf & 0x0F);
            if v.fat_active >= nfats {
                errmsg!("invalid active FAT number\n");
                return -1;
            }
        }
        root_cluster = rd32(&b[44..]);
        let fsi = u32::from(rd16(&b[48..]));
        if fsi >= 1 && fsi < rsvd {
            v.fsinfo_sec = fsi;
        }
        ext = &b[64..];
    } else {
        // FAT12/16: fixed root folder (ADR-010)
        v.root_off = g.root_off;
        v.root_bytes = g.root_len as u32;
        if rootent == 0 {
            if fatsz16 == 0 {
                // FAT32 layout, but FAT type is set by the cluster count
                errcode("unsupported");
                errmsg!(
                    "FAT32 volume with only {} clusters (FAT32 needs at least 65525); this \
                     layout is not supported\n",
                    v.ncl
                );
            } else {
                errmsg!("FAT12/16 volume without root directory entries\n");
            }
            return -1;
        }
    }
    // one commit holds a span per FAT copy written (commit_add_span)
    if v.fat_mirror && nfats as usize > MAX_SPANS && (v.d.writable || v.d.dry_run) {
        errcode("unsupported");
        errmsg!(
            "volumes with more than {} FAT copies are not supported\n",
            MAX_SPANS
        );
        return -1;
    }
    v.serial = g.serial;
    if ext[2] == 0x29 {
        v.label = label_to_utf8(&ext[7..], LABEL_SZ);
    }

    let n = u64::from(v.ncl) + 2;
    let need = match v.fs {
        FS_FAT32 => n * 4,
        FS_FAT16 => n * 2,
        _ => (n * 3).div_ceil(2), // FAT12
    };
    if v.fs == FS_FAT32 && v.ncl > 0x0FFF_FFF5 {
        // higher cluster numbers collide with the bad/end-of-chain markers
        errmsg!("too many clusters for FAT32\n");
        return -1;
    }
    if need > u64::from(v.fat_bytes) {
        errmsg!("FAT is too small for the number of clusters\n");
        return -1;
    }
    if v.d.size != 0 && v.vol_bytes > v.d.size.wrapping_sub(v.d.base) {
        errmsg!("the filesystem is larger than the device (truncated image?)\n");
        return -1;
    }
    v.fat_mem = ((need + 1).div_ceil(u64::from(ss)) * u64::from(ss)) as u32;
    if v.fat_mem > v.fat_bytes {
        v.fat_mem = v.fat_bytes;
    }
    let mut fat = vec![0u8; v.fat_mem as usize];
    v.fat_dirty = vec![0u8; (v.fat_mem / ss) as usize];
    let rc = fat_read_copy(v, v.fat_active, &mut fat);
    v.fat = fat;
    if rc < 0 {
        return -1;
    }

    // dirty state: FAT[1] "clean shutdown" bit (FAT16/32) and the boot
    // sector state byte that Linux sets while mounted
    let f1 = fat_get(v, 1);
    v.was_dirty = g.marked_dirty || fat1_dirty(v.fs, f1);
    v.dirty_unknown = g.dirty_unknown;
    if (v.fs == FS_FAT16 && f1 & 0x4000 == 0) || (v.fs == FS_FAT32 && f1 & 0x0400_0000 == 0) {
        warnmsg!("the volume reports disk I/O errors from a previous mount\n");
    }

    v.busy = vec![0u64; (v.ncl as usize).div_ceil(64)];
    v.owner = vec![OWNER_NONE; v.ncl as usize];
    for c in 2..v.ncl + 2 {
        if fat_get(v, c) != 0 {
            bit_set(&mut v.busy, u64::from(c - 2));
        }
    }

    let r = node_new(v, 0, N_ROOT, None);
    if v.fs == FS_FAT32 {
        if walk_chain(v, root_cluster, 0, r, Some("root directory")) < 0
            || vol_claim_dir(v, r, "root directory") < 0
        {
            return -1;
        }
        let cs = u64::from(v.cs);
        let n = &mut v.nodes[r as usize];
        n.size = u64::from(n.nclusters) * cs;
    } else {
        let rb = u64::from(v.root_bytes);
        let n = &mut v.nodes[r as usize];
        n.flags |= NF_FIXEDROOT;
        n.size = rb;
    }

    let mut queue: Vec<u32> = vec![r];
    let mut qi = 0;
    while qi < queue.len() {
        let d = queue[qi];
        if parse_dir(v, d, &mut queue) < 0 {
            return -1;
        }
        qi += 1;
    }
    0
}

/// `fat_patch_first`: dir_patch function: in the 32-byte short entry `e`,
/// first cluster f.cur -> f.first (f.changed if the entry is not as read).
pub fn fat_patch_first(_v: &Vol, e: &mut [u8], f: &mut FirstFix) {
    let cur = u32::from(rd16(&e[26..]))
        | if f.fat32 {
            u32::from(rd16(&e[20..])) << 16
        } else {
            0
        };
    if e[0] == 0 || e[0] == 0xE5 || u16::from(e[11] & 0x3F) == ATTR_LFN || cur != f.cur {
        f.changed = true;
        return;
    }
    wr16(&mut e[26..], f.first as u16);
    if f.fat32 {
        wr16(&mut e[20..], (f.first >> 16) as u16);
    }
}

/// `fat_update_fsinfo`: keep the FAT32 FSInfo free-cluster count accurate
/// (fsck checks it); failures are only warnings.
pub fn fat_update_fsinfo(v: &mut Vol) {
    if v.fs != FS_FAT32 || v.fsinfo_sec == 0 {
        return;
    }
    let mut b = AlignedBuf::new(v.ss as usize);
    let b = b.as_mut_slice();
    let off = u64::from(v.fsinfo_sec) * u64::from(v.ss);
    // the count is only advisory: do not fail the run over it
    if disk_read_quiet(&mut v.d, off, b) < 0 {
        warnmsg!(
            "could not read the FSInfo sector ({}); its free-cluster count was not updated\n",
            strerror(quiet_errno())
        );
    } else {
        let nfree = vol_free_count(v);
        if rd32(b) == 0x4161_5252 && rd32(&b[484..]) == 0x6141_7272 && rd32(&b[488..]) != nfree {
            wr32(&mut b[488..], nfree);
            if disk_write_quiet(&mut v.d, off, b) < 0 {
                warnmsg!(
                    "could not write the FSInfo sector ({}); its free-cluster count was not \
                     updated\n",
                    strerror(quiet_errno())
                );
            }
        }
    }
}

/// The errno of a failed disk_read_quiet/disk_write_quiet. The Rust ones
/// do not return it (disk.rs, U0); the failures the testing hooks and the
/// range check make are EIO, as most real ones.
fn quiet_errno() -> i32 {
    libc::EIO
}

/// `fat_set_dirty`: set or clear the FAT dirty marks (FAT[1] bit, boot
/// state byte). 0 or -1.
pub fn fat_set_dirty(v: &mut Vol, dirty: bool) -> i32 {
    if !dirty {
        fat_update_fsinfo(v);
    }
    if v.fs == FS_FAT16 || v.fs == FS_FAT32 {
        let bit = if v.fs == FS_FAT16 {
            FAT16_CLEAN_BIT
        } else {
            FAT32_CLEAN_BIT
        };
        // anything else still pending goes out in the normal order first
        if !dirty && fat_flush(v) < 0 {
            return -1;
        }
        let f1 = fat_get(v, 1);
        fat_set(v, 1, if dirty { f1 & !bit } else { f1 | bit });
        return if dirty {
            fat_flush(v)
        } else {
            fat_flush_mirrors_first(v)
        };
    }
    // FAT12: use the boot sector state byte (as Linux does)
    let mut b = AlignedBuf::new(v.ss as usize);
    let b = b.as_mut_slice();
    let mut rc = -1;
    if disk_read(&mut v.d, 0, b) == 0 {
        if b[38] == 0x29 || b[38] == 0x28 {
            b[37] = if dirty {
                b[37] | BOOT_STATE_DIRTY
            } else {
                b[37] & !BOOT_STATE_DIRTY
            };
            rc = disk_write(&mut v.d, 0, b);
        } else {
            rc = 0;
        }
    }
    rc
}
