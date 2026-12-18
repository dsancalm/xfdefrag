//! exfat.c: exFAT boot sector, entry sets, up-case table, dirty flag (U2).

use crate::disk::{disk_read, disk_write};
use crate::out::errcode;
use crate::util::{
    bit_set, rd16, rd32, rd64, sanitize_display, until_nul, utf16_to_utf8, wr16, wr32, AlignedBuf,
};
use crate::vol::{
    boot_parse, cl_off, cl_valid, fat_bad, fat_get, is_journal_attr, is_journal_file, node_append,
    node_new, node_path, node_read_data, vol_claim_dir, walk_chain, FirstFix, Vol, ATTR_DIR,
    EXFAT_DIR_MAX, EXFAT_VOLFLAG_DIRTY, EX_FILE, EX_FLAG_ALLOC, EX_FLAG_NOFATCHAIN, EX_NAME,
    EX_STREAM, FS_EXFAT, NF_MOVABLE, NF_NOFATCHAIN, N_DIR, N_FILE, N_ROOT, N_SYS, OWNER_NONE,
};
use crate::{errmsg, warnmsg};

const EX_END: u8 = 0x00;
const EX_BITMAP: u8 = 0x81;
const EX_UPCASE: u8 = 0x82;
const EX_LABEL: u8 = 0x83;

/// C `sizeof v->label`.
const LABEL_SZ: usize = 96;

/// `exfat_set_checksum`: SetChecksum of the entry set `set` (32 * n bytes).
pub fn exfat_set_checksum(set: &[u8]) -> u16 {
    let mut c: u16 = 0;
    for (i, &x) in set.iter().enumerate() {
        if i == 2 || i == 3 {
            continue;
        }
        c = (if c & 1 != 0 { 0x8000u16 } else { 0 })
            .wrapping_add(c >> 1)
            .wrapping_add(u16::from(x));
    }
    c
}

/// `boot_checksum`: the main boot region checksum of its first 11 sectors.
fn boot_checksum(s: &[u8], ss: u32) -> u32 {
    let mut sum: u32 = 0;
    for (i, &x) in s[..11 * ss as usize].iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        sum = (if sum & 1 != 0 { 0x8000_0000u32 } else { 0 })
            .wrapping_add(sum >> 1)
            .wrapping_add(u32::from(x));
    }
    sum
}

/// `range_valid`: are clusters [fc, fc+cnt) all inside the volume? (no
/// overflow)
fn range_valid(v: &Vol, fc: u32, cnt: u64) -> bool {
    cnt != 0 && cl_valid(v, fc) && cnt <= u64::from(v.ncl) - u64::from(fc - 2)
}

/// `sys_object`: clusters of a system object (bitmap, up-case table,
/// vendor data): the FAT chain if it is valid, otherwise contiguous.
/// Returns 0 or -1 (said) and the new node (C: *out, set either way).
fn sys_object(
    v: &mut Vol,
    parent: u32,
    name: &str,
    fc: u32,
    len: u64,
    nofatchain: bool,
) -> (i32, u32) {
    let ni = node_new(v, parent, N_SYS, Some(name));
    let n = &mut v.nodes[ni as usize];
    n.size = len;
    n.valid = len;
    if fc == 0 || len == 0 {
        return (0, ni);
    }
    let cnt = len.wrapping_add(u64::from(v.cs) - 1) / u64::from(v.cs);
    if cnt > u64::from(v.ncl) {
        errmsg!("{}: size larger than the volume\n", name);
        return (-1, ni);
    }
    if !nofatchain && walk_chain(v, fc, cnt as u32, ni, None) == 0 {
        return (0, ni);
    }
    let n = &mut v.nodes[ni as usize];
    n.ext.clear();
    n.nclusters = 0;
    if !range_valid(v, fc, cnt) {
        errmsg!("{}: invalid cluster range\n", name);
        return (-1, ni);
    }
    let n = &mut v.nodes[ni as usize];
    node_append(n, fc, cnt as u32);
    n.flags |= NF_NOFATCHAIN;
    (0, ni)
}

/// `parse_dir`: parse one directory's entries, creating child nodes;
/// folders go to `queue`. 0, or -1 (said).
fn parse_dir(v: &mut Vol, dni: u32, queue: &mut Vec<u32>) -> i32 {
    let mut data = Vec::new();
    if node_read_data(v, dni, &mut data) < 0 {
        return -1;
    }
    let mut len = data.len() as u64;
    let dn = &v.nodes[dni as usize];
    if dn.ntype != N_ROOT && dn.size < len {
        len = dn.size;
    }
    let is_root = dn.ntype == N_ROOT;
    let dpath = node_path(v, dni);

    let mut off: u64 = 0;
    while off + 32 <= len {
        let e = &data[off as usize..];
        let t = e[0];
        if t == EX_END {
            break;
        }
        if t & 0x80 == 0 {
            // unused / deleted
            off += 32;
            continue;
        }
        if t == EX_BITMAP || t == EX_UPCASE || t == EX_LABEL {
            if !is_root {
                errmsg!(
                    "{}: unexpected system entry 0x{:02X} outside the root directory\n",
                    dpath,
                    t
                );
                return -1;
            }
            if t == EX_BITMAP {
                if e[1] & 1 != 0 {
                    errcode("unsupported");
                    errmsg!("second allocation bitmap (TexFAT) is not supported\n");
                    return -1;
                }
                if v.bmp_node != 0 {
                    errmsg!("more than one allocation bitmap\n");
                    return -1;
                }
                let (rc, ni) = sys_object(
                    v,
                    dni,
                    "$AllocationBitmap",
                    rd32(&e[20..]),
                    rd64(&e[24..]),
                    false,
                );
                v.bmp_node = ni;
                if rc < 0 {
                    return -1;
                }
            } else if t == EX_UPCASE {
                if v.upcase_node != 0 {
                    errmsg!("more than one up-case table\n");
                    return -1;
                }
                let (rc, ni) = sys_object(v, dni, "$UpCase", rd32(&e[20..]), rd64(&e[24..]), false);
                v.upcase_node = ni;
                if rc < 0 {
                    return -1;
                }
                v.upcase_sum = rd32(&e[4..]);
            } else {
                let cnt = usize::from(e[1].min(11));
                let name: Vec<u16> = (0..cnt).map(|i| rd16(&e[2 + 2 * i..])).collect();
                let mut l = until_nul(&utf16_to_utf8(&name, LABEL_SZ)).to_string();
                sanitize_display(&mut l);
                v.label = l;
            }
            off += 32;
            continue;
        }
        if t != EX_FILE {
            if (t & 0x40) == 0 && (t & 0x20) != 0 {
                // benign primary (GUID, TexFAT padding, ...): may own clusters
                let sc = u64::from(e[1]);
                let fl = rd16(&e[4..]);
                if fl & u16::from(EX_FLAG_ALLOC) != 0 {
                    let (rc, _) = sys_object(
                        v,
                        dni,
                        "<vendor data>",
                        rd32(&e[20..]),
                        rd64(&e[24..]),
                        fl & u16::from(EX_FLAG_NOFATCHAIN) != 0,
                    );
                    if rc < 0 {
                        return -1;
                    }
                }
                off += 32 * (1 + sc);
                continue;
            }
            if t & 0x40 != 0 {
                // a secondary entry belongs in a set: corruption
                errmsg!(
                    "{}: directory entry 0x{:02X} outside an entry set at offset {}; repair the \
                     volume first\n",
                    dpath,
                    t,
                    off
                );
                return -1;
            }
            errcode("unsupported");
            errmsg!(
                "{}: unknown critical directory entry type 0x{:02X}; refusing to modify this \
                 volume\n",
                dpath,
                t
            );
            return -1;
        }

        // File directory entry set
        let sc = u32::from(e[1]);
        if !(2..=18).contains(&sc) || off + 32 * (1 + u64::from(sc)) > len {
            errmsg!("{}: corrupt directory entry set at offset {}\n", dpath, off);
            return -1;
        }
        let setlen = 32 * (1 + sc as usize);
        let e = &e[..setlen];
        if exfat_set_checksum(e) != rd16(&e[2..]) {
            errmsg!(
                "{}: directory entry checksum mismatch at offset {}\n",
                dpath,
                off
            );
            return -1;
        }
        let s = &e[32..];
        if s[0] != EX_STREAM {
            errmsg!(
                "{}: missing stream extension entry at offset {}\n",
                dpath,
                off
            );
            return -1;
        }
        let sflags = s[1];
        let namelen = u32::from(s[3]);
        let vdl = rd64(&s[8..]);
        let fc = rd32(&s[20..]);
        let dlen = rd64(&s[24..]);
        let attrs = rd16(&e[4..]);
        let nname = namelen.div_ceil(15);
        if namelen == 0 || nname + 1 > sc {
            errmsg!(
                "{}: invalid name length in entry at offset {}\n",
                dpath,
                off
            );
            return -1;
        }
        let mut uname = [0u16; 255 + 15];
        for k in 0..nname as usize {
            let ne = &e[32 * (2 + k)..];
            if ne[0] != EX_NAME {
                errmsg!("{}: missing file name entry at offset {}\n", dpath, off);
                return -1;
            }
            for i in 0..15 {
                uname[k * 15 + i] = rd16(&ne[2 + 2 * i..]);
            }
        }
        let name = until_nul(&utf16_to_utf8(&uname[..namelen as usize], 1024)).to_string();

        let isdir = attrs & ATTR_DIR != 0;
        let jf = is_journal_file(dni, Some(&name), isdir) && is_journal_attr(attrs); // see fat.rs
        let ntype = if isdir {
            N_DIR
        } else if jf {
            N_SYS
        } else {
            N_FILE
        };
        let ni = node_new(v, dni, ntype, Some(&name));
        let n = &mut v.nodes[ni as usize];
        n.entry_off = off;
        n.nentries = (1 + sc) as u16;
        n.size = dlen;
        n.valid = if isdir { dlen } else { vdl };
        n.flags = if jf { 0 } else { NF_MOVABLE }; // our journal file is never moved
        let path = node_path(v, ni);

        // extra secondary entries (vendor extensions)
        for k in (2 + nname as usize)..=sc as usize {
            let x = &e[32 * k..];
            if x[0] & 0x80 == 0 {
                continue;
            }
            if x[0] & 0x20 == 0 {
                errcode("unsupported");
                errmsg!(
                    "{}: unknown critical entry type 0x{:02X}; refusing to modify this volume\n",
                    path,
                    x[0]
                );
                return -1;
            }
            if x[1] & EX_FLAG_ALLOC != 0 {
                let (rc, _) = sys_object(
                    v,
                    ni,
                    "<vendor allocation>",
                    rd32(&x[20..]),
                    rd64(&x[24..]),
                    x[1] & EX_FLAG_NOFATCHAIN != 0,
                );
                if rc < 0 {
                    return -1;
                }
            }
        }

        if vdl > dlen {
            errmsg!("{}: valid data length exceeds the file size\n", path);
            return -1;
        }
        if sflags & EX_FLAG_ALLOC == 0 || fc == 0 {
            if fc != 0 || dlen != 0 {
                errmsg!(
                    "{}: inconsistent allocation (cluster {}, size {})\n",
                    path,
                    fc,
                    dlen
                );
                return -1;
            }
        } else {
            if isdir && dlen > EXFAT_DIR_MAX {
                errmsg!(
                    "{}: folder is larger than exFAT allows; repair the volume first\n",
                    path
                );
                return -1;
            }
            let cnt = dlen.wrapping_add(u64::from(v.cs) - 1) / u64::from(v.cs);
            if cnt == 0 || cnt > u64::from(v.ncl) {
                errmsg!("{}: invalid size {} for allocated file\n", path, dlen);
                return -1;
            }
            if sflags & EX_FLAG_NOFATCHAIN != 0 {
                if !range_valid(v, fc, cnt) {
                    errmsg!("{}: clusters outside the volume\n", path);
                    return -1;
                }
                let n = &mut v.nodes[ni as usize];
                node_append(n, fc, cnt as u32);
                n.flags |= NF_NOFATCHAIN;
            } else if walk_chain(v, fc, cnt as u32, ni, Some(&path)) < 0 {
                return -1;
            }
        }
        if isdir {
            if vol_claim_dir(v, ni, &dpath) < 0 {
                return -1;
            }
            v.ndirs += 1;
            queue.push(ni);
        } else if !jf {
            v.nfiles += 1;
        }
        off += setlen as u64;
    }
    0
}

/// `exfat_load`: load an exFAT volume from its boot sector `boot` into `v`
/// (tree, FAT, bitmap). 0, or -1 (said).
pub fn exfat_load(v: &mut Vol, b: &[u8]) -> i32 {
    v.fs = FS_EXFAT;
    v.fsname = "exFAT";
    if b[11..64].iter().any(|&x| x != 0) {
        errmsg!("invalid exFAT boot sector\n");
        return -1;
    }
    let vol_len = rd64(&b[72..]);
    let fat_off = rd32(&b[80..]);
    let fat_len = rd32(&b[84..]);
    let heap = rd32(&b[88..]);
    let ncl = rd32(&b[92..]);
    let root = rd32(&b[96..]);
    let rev = rd16(&b[104..]);
    let flags = rd16(&b[106..]);
    let bps = b[108];
    let spc = b[109];
    let nfats = b[110];

    if !(9..=12).contains(&bps) || spc > 25 - bps || (rev >> 8) != 1 || rd16(&b[510..]) != 0xAA55 {
        errmsg!("unsupported or corrupt exFAT boot sector\n");
        return -1;
    }
    if nfats != 1 {
        errcode("unsupported");
        errmsg!(
            "exFAT volumes with {} FATs (TexFAT) are not supported\n",
            nfats
        );
        return -1;
    }
    if flags & 1 != 0 {
        errcode("unsupported");
        errmsg!("exFAT volume uses the second FAT; not supported\n");
        return -1;
    }
    if flags & 4 != 0 {
        warnmsg!("the volume reports media failures (bad sectors)\n");
    }
    let g = boot_parse(b);
    v.was_dirty = g.marked_dirty;
    v.serial = g.serial;
    v.ss = g.ss;
    v.cs = g.cs;
    v.ncl = g.ncl;
    v.nfats = g.nfats;
    v.fat_mirror = false;
    v.fat_off = g.fat_start;
    v.fat_bytes = g.fat_bytes as u32;
    v.heap_off = g.heap;
    v.vol_bytes = g.vol_bytes;

    if fat_off < 24
        || u64::from(fat_len) * u64::from(v.ss) < (u64::from(ncl) + 2) * 4
        || u64::from(heap) < u64::from(fat_off) + u64::from(fat_len)
        || !(1..=0xFFFF_FFF5).contains(&ncl)
        || vol_len <= u64::from(heap)
        || vol_len > (u64::MAX >> bps)
        || u64::from(ncl) > ((vol_len - u64::from(heap)) >> spc)
        || root < 2
        || root - 2 >= ncl
    {
        errmsg!("inconsistent exFAT geometry in boot sector\n");
        return -1;
    }
    if v.d.size != 0 && v.vol_bytes > v.d.size.wrapping_sub(v.d.base) {
        errmsg!("the filesystem is larger than the device (truncated image?)\n");
        return -1;
    }

    // main boot region checksum
    let ss = v.ss as usize;
    let mut br = AlignedBuf::new(12 * ss);
    if disk_read(&mut v.d, 0, br.as_mut_slice()) < 0 {
        return -1;
    }
    let br = br.as_slice();
    let sum = boot_checksum(br, v.ss);
    for i in 0..ss / 4 {
        if rd32(&br[11 * ss + 4 * i..]) != sum {
            errmsg!("exFAT boot region checksum mismatch; repair the volume first\n");
            return -1;
        }
    }

    // FAT
    let need = (u64::from(ncl) + 2) * 4;
    if need > u64::from(u32::MAX - v.ss) {
        // the in-memory FAT is sized with 32-bit arithmetic
        errcode("unsupported");
        errmsg!(
            "volumes with more than {} clusters are not supported\n",
            (u32::MAX - v.ss) / 4 - 2
        );
        return -1;
    }
    v.fat_mem = need.div_ceil(u64::from(v.ss)) as u32 * v.ss;
    v.fat = vec![0u8; v.fat_mem as usize];
    v.fat_dirty = vec![0u8; (v.fat_mem / v.ss) as usize];
    if disk_read(&mut v.d, v.fat_off, &mut v.fat) < 0 {
        return -1;
    }

    v.busy = vec![0u64; (ncl as usize).div_ceil(64)];
    v.owner = vec![OWNER_NONE; ncl as usize];

    // tree
    let r = node_new(v, 0, N_ROOT, None);
    if walk_chain(v, root, 0, r, Some("root directory")) < 0
        || vol_claim_dir(v, r, "root directory") < 0
    {
        return -1;
    }
    let cs = u64::from(v.cs);
    let rn = &mut v.nodes[r as usize];
    rn.size = u64::from(rn.nclusters) * cs;
    rn.valid = rn.size;

    let mut queue: Vec<u32> = Vec::new();
    if parse_dir(v, r, &mut queue) < 0 {
        return -1;
    }
    let mut qi = 0;
    while qi < queue.len() {
        let d = queue[qi];
        if parse_dir(v, d, &mut queue) < 0 {
            return -1;
        }
        qi += 1;
    }

    // allocation bitmap
    if v.bmp_node == 0 {
        errmsg!("no allocation bitmap found in the root directory\n");
        return -1;
    }
    let bn = &v.nodes[v.bmp_node as usize];
    let bbytes = u64::from(ncl).div_ceil(8);
    if bn.size < bbytes || bn.nclusters == 0 {
        errmsg!("allocation bitmap is too small\n");
        return -1;
    }
    let bext = bn.ext.clone();
    v.bmp_mem = (bbytes.div_ceil(u64::from(v.ss)) * u64::from(v.ss)) as u32;
    v.bmp = vec![0u8; v.bmp_mem as usize];
    v.bmp_dirty = vec![0u8; (v.bmp_mem / v.ss) as usize];
    // one read per extent, as node_read_data()
    let mem = u64::from(v.bmp_mem);
    let mut bdone: u64 = 0;
    for e in &bext {
        if bdone >= mem {
            break;
        }
        let at = u64::from(e.lstart) * cs;
        let mut len = u64::from(e.len) * cs;
        if len > mem - at {
            len = mem - at;
        }
        let off = cl_off(v, e.pstart);
        if disk_read(&mut v.d, off, &mut v.bmp[at as usize..(at + len) as usize]) < 0 {
            return -1;
        }
        bdone = at + len;
    }
    if bdone < mem {
        return -1;
    }
    let bad = fat_bad(v);
    for i in 0..ncl {
        if (v.bmp[(i / 8) as usize] >> (i % 8)) & 1 != 0 || fat_get(v, i + 2) == bad {
            // never use clusters marked bad
            bit_set(&mut v.busy, u64::from(i));
        }
    }
    0
}

/// `exfat_patch_first`: dir_patch function: in the entry set `set`, first
/// cluster f.cur -> f.first and the NoFatChain flag, checksum updated
/// (f.changed if the set is not as read).
pub fn exfat_patch_first(_v: &Vol, set: &mut [u8], f: &mut FirstFix) {
    if set[0] != EX_FILE
        || set[32] != EX_STREAM
        || exfat_set_checksum(set) != rd16(&set[2..])
        || rd32(&set[52..]) != f.cur
    {
        f.changed = true;
        return;
    }
    wr32(&mut set[32 + 20..], f.first);
    if f.nofatchain {
        set[33] |= EX_FLAG_NOFATCHAIN;
    } else {
        set[33] &= !EX_FLAG_NOFATCHAIN;
    }
    let c = exfat_set_checksum(set);
    wr16(&mut set[2..], c);
}

/// `exfat_set_dirty`: set or clear VolumeFlags' dirty bit. 0 or -1.
pub fn exfat_set_dirty(v: &mut Vol, dirty: bool) -> i32 {
    let mut b = AlignedBuf::new(v.ss as usize);
    let b = b.as_mut_slice();
    let mut rc = -1;
    if disk_read(&mut v.d, 0, b) == 0 {
        let mut f = rd16(&b[106..]);
        f = if dirty {
            f | EXFAT_VOLFLAG_DIRTY
        } else {
            f & !EXFAT_VOLFLAG_DIRTY
        };
        wr16(&mut b[106..], f);
        rc = disk_write(&mut v.d, 0, b);
    }
    rc
}

/// `exfat_load_upcase`: load and check the up-case table into `v.upcase`
/// (open_fs calls it right after vol_open). 0, or -1 (said).
pub fn exfat_load_upcase(v: &mut Vol) -> i32 {
    if v.upcase.is_some() {
        return 0;
    }
    let ui = v.upcase_node;
    let mut up: Vec<u16> = (0..=u16::MAX).collect();
    if ui == 0 {
        for c in b'a'..=b'z' {
            up[usize::from(c)] = u16::from(c - 32);
        }
        v.upcase = Some(up);
        return 0;
    }
    let mut data = Vec::new();
    if node_read_data(v, ui, &mut data) < 0 {
        return -1; // not half loaded: the next call fails too
    }
    let mut len = data.len() as u64;
    if len > v.nodes[ui as usize].size {
        len = v.nodes[ui as usize].size;
    }
    let data = &data[..len as usize];
    let mut sum: u32 = 0;
    for &x in data {
        sum = (if sum & 1 != 0 { 0x8000_0000u32 } else { 0 })
            .wrapping_add(sum >> 1)
            .wrapping_add(u32::from(x));
    }
    if len == 0 || sum != v.upcase_sum {
        errcode("inconsistent");
        errmsg!("the up-case table is damaged; repair the volume first\n");
        return -1;
    }
    let mut ch: u32 = 0;
    let mut i: u64 = 0;
    while i + 1 < len && ch < 65536 {
        let x = rd16(&data[i as usize..]);
        if x == 0xFFFF && i + 3 < len {
            ch += u32::from(rd16(&data[i as usize + 2..]));
            i += 2;
        } else {
            up[ch as usize] = x;
            ch += 1;
        }
        i += 2;
    }
    v.upcase = Some(up);
    0
}

/// `exfat_name_hash`: NameHash of a UTF-16 name, with the volume's up-case
/// table (loaded).
pub fn exfat_name_hash(v: &Vol, name: &[u16]) -> u16 {
    // INFALLIBLE: callers load the up-case table first (open_fs, right
    // after vol_open); C dereferenced it without a check.
    let up = v.upcase.as_deref().expect("up-case table loaded");
    let mut h: u16 = 0;
    for &c in name {
        let u = up[usize::from(c)];
        for byte in [u as u8, (u >> 8) as u8] {
            h = (if h & 1 != 0 { 0x8000u16 } else { 0 })
                .wrapping_add(h >> 1)
                .wrapping_add(u16::from(byte));
        }
    }
    h
}
