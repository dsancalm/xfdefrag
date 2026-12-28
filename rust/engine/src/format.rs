//! `format`: a new, empty FAT32, exFAT or (format_ntfs.rs) NTFS file system on
//! a volume (v1.6, ADR-017 in rust/DECISIONS.md). Not in the C: there is
//! nothing to compare with v1.3.0.
//!
//! The volume is the one `disk_select_partition` finds (the partition table
//! is left as it is). Its head (sectors 0 to 11: an exFAT main boot
//! region with its checksum, a FAT32 boot sector, FSInfo and backup, or the
//! NTFS boot sector) is
//! written last, after a barrier: a run cut short leaves the old boot
//! region over a half-written volume, which the system still sees, so the
//! app lists it and it can be formatted again (`check` refuses it, unless
//! the new tables fit the old geometry: then it reads as the old volume,
//! empty). Only a cut inside that last write (12 sectors in one request)
//! can leave an exFAT the system does not see; its backup region is
//! already the new one, so `fsck.exfat` restores it. The clusters' old
//! contents are not wiped (a quick format). An old NTFS, whose table can be
//! anywhere, is left without files before anything else is written.

use crate::disk::{disk_close, disk_open, disk_read, disk_select_partition, disk_sync, disk_write};
use crate::disk::{disk_read_quiet, disk_write_quiet};
use crate::disk::{Disk, DISK_RO, DISK_RW};
use crate::format_ntfs::{ntfs_plan, ntfs_used};
use crate::out::{self, errcode, Event, EXIT_ERR, EXIT_OK, EXIT_STOPPED, EXIT_USAGE};
use crate::report::bytes_progress;
use crate::util::{now_seconds, wr16, wr32, wr64, AlignedBuf};
use crate::vol::{boot_parse, Boot, FS_NTFS};
use crate::{errmsg, msg};
use serde_json::{json, Value};
use std::time::{SystemTime, UNIX_EPOCH};

/// The head of the volume, written last: an exFAT main boot region, or
/// FAT32's boot sector, FSInfo and their copies at 6 and 7.
pub(crate) const HEAD_SECTORS: usize = 12;

/// The cluster sizes offered, 1 KiB to 1 MiB.
pub const UNITS: [u32; 11] = [
    1 << 10,
    2 << 10,
    4 << 10,
    8 << 10,
    16 << 10,
    32 << 10,
    64 << 10,
    128 << 10,
    256 << 10,
    512 << 10,
    1 << 20,
];
/// The cluster size used when none is given, or the largest that fits
/// below it.
pub const DEFAULT_UNIT: u32 = 64 << 10;
/// NTFS: 4 KiB as Windows does up to 16 TB, or the smallest above it that fits
/// (Microsoft, "Default cluster size for NTFS, FAT, and exFAT", 140365).
const NTFS_DEFAULT_UNIT: u32 = 4 << 10;
/// NTFS: Windows 10 and later have clusters of up to 2 MiB, but no other system
/// reads those above 64 KiB.
const NTFS_MAX_UNIT: u32 = 64 << 10;
/// NTFS: Windows uses 32 bits for the number of clusters (Microsoft, "NTFS
/// overview").
const NTFS_MAX_CLUSTERS: u64 = 0xFFFF_FFEF;
/// FAT32 clusters are at most 128 sectors and 64 KiB (Microsoft: Windows
/// 2000 "File Systems", cc938921).
const FAT32_MAX_UNIT: u32 = 64 << 10;
/// Fewer clusters make a FAT16 by Microsoft's rule (vol_probe).
const FAT32_MIN_CLUSTERS: u64 = 65525;
/// Cluster numbers stay below 0x0FFFFFF0, the first reserved value.
const FAT32_MAX_CLUSTERS: u64 = 0x0FFF_FFEE;
/// exFAT: at most 2^32 - 11 clusters (exFAT specification, 3.1.9).
const EXFAT_MAX_CLUSTERS: u64 = 0xFFFF_FFF5;
/// exFAT's FAT and cluster heap start on 1 MiB boundaries, as mkfs.exfat
/// and Windows put them.
const EXFAT_ALIGN: u64 = 1 << 20;
const FAT32_RESERVED: u64 = 32;

/// Microsoft's recommended up-case table, compressed (exFAT specification,
/// 7.2.5.1): 5836 bytes, checksum 0xE619D30D. Taken from a volume made by
/// mkfs.exfat (exfatprogs 1.2.2), which writes this same table.
pub(crate) const UPCASE: &[u8] = include_bytes!("exfat_upcase.bin");
const UPCASE_SUM: u32 = 0xE619_D30D;

/// How long writing waits between two progress events.
const PROGRESS_EVERY: f64 = 0.25;
/// Zeros are written this many bytes at a time.
const CHUNK: usize = 1 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Fat32,
    Exfat,
    Ntfs,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Fat32 => "FAT32",
            Kind::Exfat => "exFAT",
            Kind::Ntfs => "NTFS",
        }
    }
    fn parse(s: &str) -> Option<Kind> {
        match s.to_ascii_lowercase().as_str() {
            "fat32" => Some(Kind::Fat32),
            "exfat" => Some(Kind::Exfat),
            "ntfs" => Some(Kind::Ntfs),
            _ => None,
        }
    }
}

/// Where everything goes, in sectors from the start of the volume. NTFS only
/// uses the sizes: all it has are clusters, from the first sector on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub kind: Kind,
    /// bytes per sector
    pub ss: u32,
    /// bytes per cluster
    pub unit: u32,
    /// the volume's length
    pub sectors: u64,
    /// FAT32: the reserved sectors; exFAT: FatOffset
    pub fat_off: u64,
    /// the length of one FAT
    pub fat_len: u64,
    pub nfats: u64,
    /// the first data cluster (cluster 2)
    pub heap_off: u64,
    pub clusters: u64,
}

impl Layout {
    fn spc(&self) -> u64 {
        u64::from(self.unit / self.ss)
    }
    /// Bytes from the start of the volume to cluster `c`.
    fn cluster_at(&self, c: u64) -> u64 {
        (self.heap_off + (c - 2) * self.spc()) * u64::from(self.ss)
    }
}

/// Why a cluster size cannot be used on a volume: "unit" (the file system
/// does not have it, or it is below the sector size), "too_small" or
/// "too_big" (too few or too many clusters).
pub type Reason = &'static str;

/// The layout of `kind` with clusters of `unit` bytes on a volume of
/// `bytes` bytes and sectors of `ss` bytes.
pub fn layout(kind: Kind, bytes: u64, ss: u32, unit: u32) -> Result<Layout, Reason> {
    if !unit.is_power_of_two() || unit < ss || !(512..=4096).contains(&ss) {
        return Err("unit");
    }
    let sectors = bytes / u64::from(ss);
    let spc = u64::from(unit / ss);
    let mut l = Layout {
        kind,
        ss,
        unit,
        sectors,
        fat_off: 0,
        fat_len: 1,
        nfats: 1,
        heap_off: 0,
        clusters: 0,
    };
    match kind {
        Kind::Fat32 => {
            if unit > FAT32_MAX_UNIT {
                return Err("unit");
            }
            if sectors > u64::from(u32::MAX) {
                return Err("too_big"); // the BPB counts sectors in 32 bits
            }
            l.nfats = 2;
            loop {
                // the data area starts on a cluster boundary
                let data0 = FAT32_RESERVED + 2 * l.fat_len;
                l.fat_off = FAT32_RESERVED + (spc - data0 % spc) % spc;
                l.heap_off = l.fat_off + 2 * l.fat_len;
                if l.heap_off >= sectors {
                    return Err("too_small");
                }
                l.clusters = (sectors - l.heap_off) / spc;
                let need = ((l.clusters + 2) * 4).div_ceil(u64::from(ss));
                if need <= l.fat_len {
                    break;
                }
                l.fat_len = need;
            }
            if l.clusters < FAT32_MIN_CLUSTERS {
                return Err("too_small");
            }
            if l.clusters > FAT32_MAX_CLUSTERS {
                return Err("too_big");
            }
        }
        Kind::Exfat => {
            let align = EXFAT_ALIGN / u64::from(ss);
            if bytes < EXFAT_ALIGN {
                return Err("too_small"); // at least 1 MiB (3.1.5)
            }
            l.fat_off = align;
            loop {
                l.heap_off = (l.fat_off + l.fat_len).div_ceil(align) * align;
                if l.heap_off >= sectors {
                    return Err("too_small");
                }
                l.clusters = (sectors - l.heap_off) / spc;
                let need = ((l.clusters + 2) * 4).div_ceil(u64::from(ss));
                if need <= l.fat_len {
                    break;
                }
                l.fat_len = need;
            }
            if l.clusters > EXFAT_MAX_CLUSTERS || l.heap_off > u64::from(u32::MAX) {
                return Err("too_big");
            }
            // room for the bitmap, the up-case table, the root and one more
            if l.clusters < exfat_system_clusters(&l) + 1 {
                return Err("too_small");
            }
        }
        Kind::Ntfs => {
            if unit > NTFS_MAX_UNIT {
                return Err("unit");
            }
            // the last sector has the copy of the boot sector
            l.clusters = sectors.saturating_sub(1) / spc;
            if l.clusters > NTFS_MAX_CLUSTERS {
                return Err("too_big");
            }
            // room for its own files and as much again
            if l.clusters < 2 * ntfs_used(&l) {
                return Err("too_small");
            }
        }
    }
    Ok(l)
}

/// exFAT: clusters of the allocation bitmap and of the up-case table.
fn exfat_bitmap_clusters(l: &Layout) -> u64 {
    l.clusters.div_ceil(8).div_ceil(u64::from(l.unit))
}
fn exfat_upcase_clusters(l: &Layout) -> u64 {
    (UPCASE.len() as u64).div_ceil(u64::from(l.unit))
}
/// The bitmap, the up-case table and the root directory.
fn exfat_system_clusters(l: &Layout) -> u64 {
    exfat_bitmap_clusters(l) + exfat_upcase_clusters(l) + 1
}

/// The cluster size used when none is given: DEFAULT_UNIT, or the largest
/// below it that fits; None if none fits. On NTFS, see NTFS_DEFAULT_UNIT.
pub fn default_unit(kind: Kind, bytes: u64, ss: u32) -> Option<u32> {
    let fits = |u: &u32| layout(kind, bytes, ss, *u).is_ok();
    if kind == Kind::Ntfs {
        let (small, large): (Vec<u32>, Vec<u32>) =
            UNITS.iter().partition(|&&u| u < NTFS_DEFAULT_UNIT);
        return large.into_iter().chain(small.into_iter().rev()).find(fits);
    }
    UNITS
        .iter()
        .rev()
        .copied()
        .filter(|&u| u <= DEFAULT_UNIT)
        .find(fits)
}

/// FAT32 label: up to 11 characters of printable ASCII, made upper case,
/// without the characters Windows refuses. Empty: no label ("NO NAME").
pub fn fat32_label(s: &str) -> Result<Option<[u8; 11]>, &'static str> {
    let s = s.trim_end_matches(' ');
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() > 11 || s.starts_with(' ') {
        return Err("bad_label");
    }
    let mut out = [b' '; 11];
    for (i, c) in s.bytes().enumerate() {
        if !(0x20..0x7F).contains(&c) || b"\"*+,./:;<=>?[\\]|".contains(&c) {
            return Err("bad_label");
        }
        out[i] = c.to_ascii_uppercase();
    }
    Ok(Some(out))
}

/// exFAT label (up to 11 UTF-16 characters) or NTFS label (up to 32), without
/// control characters or the ones file names may not have.
pub fn long_label(kind: Kind, s: &str) -> Result<Vec<u16>, &'static str> {
    let u: Vec<u16> = s.encode_utf16().collect();
    if u.len() > if kind == Kind::Ntfs { 32 } else { 11 }
        || u.iter()
            .any(|&c| c < 0x20 || "\"*/:<>?\\|".encode_utf16().any(|x| x == c))
    {
        return Err("bad_label");
    }
    Ok(u)
}

/// The boot checksum of sectors 0..11 (3.4), without VolumeFlags and
/// PercentInUse.
fn boot_checksum(region: &[u8]) -> u32 {
    region
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 106 | 107 | 112))
        .fold(0u32, |s, (_, &x)| {
            s.rotate_right(1).wrapping_add(u32::from(x))
        })
}

/// What a format puts on the volume: the regions to fill with zeros first, or
/// with ones, then (offset, bytes), and last `first`, the head of the volume
/// (`HEAD_SECTORS` sectors). All in bytes from the start of the volume;
/// nothing but `first` touches the head.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub zero: Vec<(u64, u64)>,
    pub ones: Vec<(u64, u64)>,
    pub data: Vec<(u64, Vec<u8>)>,
    pub first: Vec<u8>,
}

/// FAT32 (Microsoft fatgen103): the boot sector and its copy at sector 6,
/// FSInfo at 1 and 7, two FATs, the root directory in cluster 2.
fn fat32_plan(l: &Layout, label: Option<[u8; 11]>, serial: u32, hidden: u64) -> Plan {
    let ss = l.ss as usize;
    let mut b = vec![0u8; ss];
    b[..3].copy_from_slice(&[0xEB, 0x58, 0x90]);
    b[3..11].copy_from_slice(b"MSWIN4.1");
    wr16(&mut b[11..], l.ss as u16);
    b[13] = l.spc() as u8;
    wr16(&mut b[14..], l.fat_off as u16);
    b[16] = 2;
    b[21] = 0xF8;
    wr16(&mut b[24..], 63);
    wr16(&mut b[26..], 255);
    wr32(&mut b[28..], u32::try_from(hidden).unwrap_or(0));
    wr32(&mut b[32..], l.sectors as u32);
    wr32(&mut b[36..], l.fat_len as u32);
    wr32(&mut b[44..], 2); // root directory
    wr16(&mut b[48..], 1); // FSInfo
    wr16(&mut b[50..], 6); // backup boot sector
    b[64] = 0x80;
    b[66] = 0x29;
    wr32(&mut b[67..], serial);
    b[71..82].copy_from_slice(&label.unwrap_or(*b"NO NAME    "));
    b[82..90].copy_from_slice(b"FAT32   ");
    b[90..510].fill(0xF4); // not bootable: halt
    b[510] = 0x55;
    b[511] = 0xAA;

    let mut fsi = vec![0u8; ss];
    wr32(&mut fsi[0..], 0x4161_5252);
    wr32(&mut fsi[484..], 0x6141_7272);
    wr32(&mut fsi[488..], (l.clusters - 1) as u32); // the root uses one
    wr32(&mut fsi[492..], 3);
    wr32(&mut fsi[508..], 0xAA55_0000);

    let mut head = vec![0u8; HEAD_SECTORS * ss];
    for (s, x) in [(0, &b), (1, &fsi), (6, &b), (7, &fsi)] {
        head[s * ss..(s + 1) * ss].copy_from_slice(x);
    }

    let at = |s: u64| s * l.ss as u64;
    let mut p = Plan {
        // the rest of the reserved area, both FATs, the root cluster
        zero: vec![
            (at(HEAD_SECTORS as u64), at(l.fat_off - HEAD_SECTORS as u64)),
            (at(l.fat_off), at(2 * l.fat_len)),
            (l.cluster_at(2), u64::from(l.unit)),
        ],
        ..Plan::default()
    };
    // FAT[0] media, FAT[1] clean (bits 27 and 26 set), FAT[2] end of the root
    let mut fat = vec![0u8; 12];
    wr32(&mut fat[0..], 0x0FFF_FFF8);
    wr32(&mut fat[4..], 0x0FFF_FFFF);
    wr32(&mut fat[8..], 0x0FFF_FFFF);
    p.data.push((at(l.fat_off), fat.clone()));
    p.data.push((at(l.fat_off + l.fat_len), fat));
    if let Some(name) = label {
        let mut e = vec![0u8; 32];
        e[..11].copy_from_slice(&name);
        e[11] = 0x08; // volume label
        let st = crate::copy::dos_now();
        for o in [14, 22] {
            wr16(&mut e[o..], st as u16);
            wr16(&mut e[o + 2..], (st >> 16) as u16);
        }
        wr16(&mut e[18..], (st >> 16) as u16);
        p.data.push((l.cluster_at(2), e));
    }
    p.first = head;
    p
}

/// exFAT (Microsoft's exFAT specification): the main and backup boot
/// regions, one FAT, then the allocation bitmap, the up-case table and the
/// root directory, each a chain of clusters from cluster 2 on.
fn exfat_plan(l: &Layout, label: &[u16], serial: u32, hidden: u64) -> Plan {
    let ss = l.ss as usize;
    let nb = exfat_bitmap_clusters(l);
    let nu = exfat_upcase_clusters(l);
    let up_cl = 2 + nb;
    let root_cl = up_cl + nu;
    let used = nb + nu + 1;

    let mut region = vec![0u8; HEAD_SECTORS * ss];
    {
        let b = &mut region[..ss];
        b[..3].copy_from_slice(&[0xEB, 0x76, 0x90]);
        b[3..11].copy_from_slice(b"EXFAT   ");
        wr64(&mut b[64..], hidden);
        wr64(&mut b[72..], l.sectors);
        wr32(&mut b[80..], l.fat_off as u32);
        wr32(&mut b[84..], l.fat_len as u32);
        wr32(&mut b[88..], l.heap_off as u32);
        wr32(&mut b[92..], l.clusters as u32);
        wr32(&mut b[96..], root_cl as u32);
        wr32(&mut b[100..], serial);
        wr16(&mut b[104..], 0x0100); // revision 1.00
        b[108] = l.ss.trailing_zeros() as u8;
        b[109] = (l.unit / l.ss).trailing_zeros() as u8;
        b[110] = 1;
        b[111] = 0x80;
        b[120..510].fill(0xF4); // not bootable: halt
        b[510] = 0x55;
        b[511] = 0xAA;
    }
    for s in 1..=8 {
        wr32(&mut region[(s + 1) * ss - 4..], 0xAA55_0000); // extended boot sectors
    }
    let sum = boot_checksum(&region[..11 * ss]);
    for i in (11 * ss..12 * ss).step_by(4) {
        wr32(&mut region[i..], sum);
    }

    let at = |s: u64| s * l.ss as u64;
    let cl_bytes = u64::from(l.unit);
    let mut p = Plan {
        zero: vec![
            (at(HEAD_SECTORS as u64), at(l.fat_off - HEAD_SECTORS as u64)),
            (at(l.fat_off), at(l.heap_off - l.fat_off)),
            (l.cluster_at(2), used * cl_bytes),
        ],
        ..Plan::default()
    };
    p.data.push((at(HEAD_SECTORS as u64), region.clone()));

    let mut fat = vec![0u8; (root_cl as usize + 1) * 4];
    wr32(&mut fat[0..], 0xFFFF_FFF8);
    wr32(&mut fat[4..], 0xFFFF_FFFF);
    for (first, n) in [(2, nb), (up_cl, nu), (root_cl, 1)] {
        for c in first..first + n {
            let next = if c + 1 == first + n {
                0xFFFF_FFFF
            } else {
                c as u32 + 1
            };
            wr32(&mut fat[c as usize * 4..], next);
        }
    }
    p.data.push((at(l.fat_off), fat));

    let mut bitmap = vec![0u8; used.div_ceil(8) as usize];
    for i in 0..used as usize {
        bitmap[i / 8] |= 1 << (i % 8);
    }
    p.data.push((l.cluster_at(2), bitmap));
    p.data.push((l.cluster_at(up_cl), UPCASE.to_vec()));

    let mut root = Vec::new();
    if !label.is_empty() {
        let mut e = [0u8; 32];
        e[0] = 0x83;
        e[1] = label.len() as u8;
        for (i, c) in label.iter().enumerate() {
            wr16(&mut e[2 + 2 * i..], *c);
        }
        root.extend_from_slice(&e);
    }
    let mut e = [0u8; 32];
    e[0] = 0x81;
    wr32(&mut e[20..], 2);
    wr64(&mut e[24..], l.clusters.div_ceil(8));
    root.extend_from_slice(&e);
    let mut e = [0u8; 32];
    e[0] = 0x82;
    wr32(&mut e[4..], UPCASE_SUM);
    wr32(&mut e[20..], up_cl as u32);
    wr64(&mut e[24..], UPCASE.len() as u64);
    root.extend_from_slice(&e);
    p.data.push((l.cluster_at(root_cl), root));

    p.first = region;
    p
}

/// If the old volume is NTFS, its file table can be far from what `p` writes:
/// without this, a run cut short would leave every old file listed, with the
/// clusters of some of them overwritten. And if it is not far, nothing would say
/// that this is NTFS, and the drive could not be listed to format it again. So
/// the boot sector is left looking at a table with no files, which has only the
/// marks that libblkid looks for, where `p` writes nothing. A damaged volume must
/// not prevent the format, so what cannot be written is left as it is.
fn forget_ntfs(d: &mut Disk, old: &Boot, p: &Plan) {
    if old.fs != FS_NTFS {
        return;
    }
    let rec = old.rec as usize;
    let mut table = vec![0u8; 4 * rec];
    // $MFT itself and $Volume
    for no in [0, 3] {
        table[no * rec..][..4].copy_from_slice(b"FILE");
    }
    // the copy of the boot sector still looks at the old one
    for at in [old.mft, old.mirr] {
        let _ = disk_write_quiet(d, at, &table[..rec]);
    }
    disk_sync(d);

    let cs = u64::from(old.cs);
    let len = table.len() as u64;
    let data = p.data.iter().map(|(at, b)| (*at, b.len() as u64));
    let mut used: Vec<(u64, u64)> = p.zero.iter().chain(&p.ones).copied().collect();
    used.extend(data.chain([(0, p.first.len() as u64)]));
    let free = |at: u64| {
        at + len <= u64::from(old.ncl) * cs
            && used.iter().all(|&(o, l)| at + len <= o || o + l <= at)
    };
    let Some(at) = used
        .iter()
        .map(|&(o, l)| (o + l).next_multiple_of(cs))
        .find(|&at| free(at))
    else {
        return;
    };
    let mut boot = vec![0u8; old.ss as usize];
    if disk_write_quiet(d, at, &table).is_err()
        || disk_sync(d) < 0
        || disk_read_quiet(d, 0, &mut boot).is_err()
    {
        return;
    }
    for field in [48, 56] {
        boot[field..field + 8].copy_from_slice(&(at / cs).to_le_bytes());
    }
    let _ = disk_write_quiet(d, 0, &boot);
    disk_sync(d);
}

/// Writes `p` on `d`: what is filled, then the rest, a barrier, the head, a
/// barrier. 0, or -1 (reported).
fn write_plan(d: &mut Disk, p: &Plan) -> i32 {
    let total = p.zero.iter().chain(&p.ones).map(|z| z.1).sum::<u64>()
        + p.data.iter().map(|x| x.1.len() as u64).sum::<u64>()
        + p.first.len() as u64;
    let t0 = now_seconds();
    let mut last = t0;
    let mut done = 0u64;
    let mut progress = |n: u64, end: bool| {
        done += n;
        let now = now_seconds();
        if end || now - last >= PROGRESS_EVERY {
            last = now;
            bytes_progress("format", done, total, now - t0, false).emit();
        }
    };
    let zeros = AlignedBuf::new(CHUNK);
    let mut ones = AlignedBuf::new(CHUNK);
    ones.as_mut_slice().fill(0xFF);
    let zero = p.zero.iter().map(|x| (x, &zeros));
    for (&(off, len), b) in zero.chain(p.ones.iter().map(|x| (x, &ones))) {
        let mut o = 0;
        while o < len {
            let n = (len - o).min(CHUNK as u64);
            if disk_write(d, off + o, &b.as_slice()[..n as usize]) < 0 {
                return -1;
            }
            o += n;
            progress(n, false);
        }
    }
    for (off, b) in &p.data {
        if disk_write(d, *off, b) < 0 {
            return -1;
        }
        progress(b.len() as u64, false);
    }
    if disk_sync(d) < 0 || disk_write(d, 0, &p.first) < 0 || disk_sync(d) < 0 {
        return -1;
    }
    progress(p.first.len() as u64, true);
    0
}

/// The options of `format`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormatOpts {
    /// --type
    pub kind: Option<String>,
    /// --unit
    pub unit: Option<String>,
    /// --label
    pub label: Option<String>,
}

fn sizes_event(kind: Kind, bytes: u64, ss: u32) -> Value {
    let sizes: Vec<Value> = UNITS
        .iter()
        .map(|&u| match layout(kind, bytes, ss, u) {
            Ok(l) => json!({ "unit": u, "ok": true, "clusters": l.clusters }),
            Err(r) => json!({ "unit": u, "ok": false, "reason": r }),
        })
        .collect();
    json!({
        "v": 1,
        "event": "format_sizes",
        "fs": kind.name(),
        "sector_size": ss,
        "volume_bytes": bytes,
        "default": default_unit(kind, bytes, ss),
        "sizes": sizes,
    })
}

/// The time as NTFS keeps it: 100 ns units since 1601.
fn ntfs_now() -> u64 {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (t.as_secs() + 11_644_473_600) * 10_000_000 + u64::from(t.subsec_nanos()) / 100
}

fn usage(code: &'static str, text: &str) -> i32 {
    errcode(code);
    errmsg!("{}", text);
    EXIT_USAGE
}

/// `format [-n | -y] [--type exfat|fat32|ntfs] [--unit BYTES] [--label TEXT]
/// [--partition N] DEVICE`. Once the volume is found, it sends one
/// `format_sizes` event per file system with the cluster sizes that fit it.
/// With --type, it sends the `format` event and then (-y) does the format
/// itself, with `progress` events (phase "format"). A stop only works before
/// anything is written.
pub fn cmd_format(dev: &str, partition: i32, dry_run: bool, yes: bool, f: &FormatOpts) -> i32 {
    let kind = match f.kind.as_deref().map(Kind::parse) {
        Some(None) => return usage("usage", "--type must be exfat, fat32 or ntfs\n"),
        Some(k) => k,
        None if yes => return usage("usage", "format needs --type exfat, fat32 or ntfs\n"),
        None => None,
    };
    let unit = match f.unit.as_deref() {
        None => None,
        Some(s) => match s.parse::<u32>() {
            Ok(u) if UNITS.contains(&u) => Some(u),
            _ => {
                return usage(
                    "usage",
                    "--unit must be a cluster size in bytes, from 1024 to 1048576\n",
                )
            }
        },
    };
    let label = f.label.clone().unwrap_or_default();
    let (fat_label, ex_label) = match kind {
        Some(Kind::Fat32) => match fat32_label(&label) {
            Ok(l) => (l, Vec::new()),
            Err(c) => {
                return usage(
                    c,
                    "a FAT32 label is up to 11 ASCII characters, not starting with a space, without \" * + , . / : ; < = > ? [ \\ ] |\n",
                )
            }
        },
        Some(k) => match long_label(k, &label) {
            Ok(l) => (None, l),
            Err(c) if k == Kind::Ntfs => {
                return usage(
                    c,
                    "an NTFS label is up to 32 characters, without \" * / : < > ? \\ |\n",
                )
            }
            Err(c) => {
                return usage(
                    c,
                    "an exFAT label is up to 11 characters, without \" * / : < > ? \\ |\n",
                )
            }
        },
        None => (None, Vec::new()),
    };

    let write = yes && !dry_run;
    let mut d = Disk::default();
    if disk_open(&mut d, dev, if write { DISK_RW } else { DISK_RO }) < 0 {
        return EXIT_ERR;
    }
    let rc = format_volume(&mut d, partition, write, kind, unit, fat_label, &ex_label);
    disk_close(&mut d);
    rc
}

fn format_volume(
    d: &mut Disk,
    partition: i32,
    write: bool,
    kind: Option<Kind>,
    unit: Option<u32>,
    fat_label: Option<[u8; 11]>,
    ex_label: &[u16],
) -> i32 {
    // the volume to format: also a FAT12/16 one (no old_fat refusal)
    if disk_select_partition(d, partition) < 0 {
        return EXIT_ERR;
    }
    let bytes = d.size.saturating_sub(d.base);
    if d.size == 0 || bytes == 0 {
        errcode("io");
        errmsg!("cannot tell the size of {}\n", d.spec);
        return EXIT_ERR;
    }
    let ss = d.blksz.clamp(512, 4096);
    for k in [Kind::Fat32, Kind::Exfat, Kind::Ntfs] {
        out::emit(sizes_event(k, bytes, ss));
    }
    let Some(kind) = kind else {
        return EXIT_OK; // only the sizes were asked for
    };
    let unit = match unit.or_else(|| default_unit(kind, bytes, ss)) {
        Some(u) => u,
        None => {
            errcode("cluster_size");
            errmsg!("{} does not fit on this volume\n", kind.name());
            return EXIT_ERR;
        }
    };
    let l = match layout(kind, bytes, ss, unit) {
        Ok(l) => l,
        Err(r) => {
            errcode("cluster_size");
            let why = match r {
                "unit" if kind == Kind::Fat32 && unit > FAT32_MAX_UNIT => {
                    "FAT32 clusters are at most 64 KiB".to_string()
                }
                "unit" if kind == Kind::Ntfs && unit > NTFS_MAX_UNIT => {
                    "NTFS clusters are at most 64 KiB".to_string()
                }
                "unit" => format!("the sectors of this drive are {ss} bytes"),
                "too_small" => "the volume is too small for it".to_string(),
                _ => "the volume is too large for it".to_string(),
            };
            errmsg!(
                "{} with {} KiB clusters does not fit on this volume: {}\n",
                kind.name(),
                unit >> 10,
                why
            );
            return EXIT_ERR;
        }
    };
    let label_text = match kind {
        Kind::Fat32 => fat_label
            .map(|l| String::from_utf8_lossy(&l).trim_end().to_string())
            .unwrap_or_default(),
        Kind::Exfat | Kind::Ntfs => String::from_utf16_lossy(ex_label),
    };
    Event::new("format")
        .str("fs", kind.name())
        .u64("cluster_size", u64::from(unit))
        .u64("clusters", l.clusters)
        .u64("total_bytes", l.clusters * u64::from(unit))
        .str("label", &label_text)
        .bool("dry_run", !write)
        .emit();
    if !write {
        return EXIT_OK;
    }
    if out::stopped() {
        msg!("Stopped: nothing was written\n");
        return EXIT_STOPPED;
    }

    // A new serial, never the old one: a journal of the old volume in the
    // home folder (fs-SERIAL-NCL.journal) must not match the new one.
    let mut b0 = AlignedBuf::new(4096);
    let old = if disk_read(d, 0, b0.as_mut_slice()) == 0 {
        boot_parse(b0.as_slice())
    } else {
        Boot::default()
    };
    let mut serial = crate::journal::random_gen();
    if serial == old.serial || serial == 0 {
        serial = old.serial.wrapping_add(1).max(1);
    }
    let hidden = d.base / u64::from(ss);
    let plan = match kind {
        Kind::Fat32 => fat32_plan(&l, fat_label, serial, hidden),
        Kind::Exfat => exfat_plan(&l, ex_label, serial, hidden),
        Kind::Ntfs => {
            let serial = u64::from(serial) | u64::from(crate::journal::random_gen()) << 32;
            ntfs_plan(&l, ex_label, serial, hidden, ntfs_now())
        }
    };
    msg!(
        "Formatting {} as {} with {} KiB clusters\n",
        d.spec,
        kind.name(),
        unit >> 10
    );
    forget_ntfs(d, &old, &plan);
    if write_plan(d, &plan) < 0 {
        return EXIT_ERR;
    }
    msg!("Done: {} is now an empty {} volume\n", d.spec, kind.name());
    EXIT_OK
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn exfat_puts_its_fat_and_heap_on_1_mib_boundaries() {
        // As mkfs.exfat and Windows do: flash drives erase in large blocks.
        let l = layout(Kind::Exfat, 8 * GIB, 512, 64 << 10).unwrap();
        assert_eq!(l.fat_off, 2048);
        assert_eq!(l.heap_off % 2048, 0);
        assert!(l.heap_off >= l.fat_off + l.fat_len);
        // every cluster has its FAT entry, and the heap fits the volume
        assert!((l.clusters + 2) * 4 <= l.fat_len * 512);
        assert!(l.heap_off + l.clusters * 128 <= l.sectors);
        assert_eq!(l.clusters, (l.sectors - l.heap_off) / 128);
    }

    #[test]
    fn fat32_starts_its_data_on_a_cluster_boundary() {
        for unit in [4 << 10, 32 << 10, 64 << 10] {
            let l = layout(Kind::Fat32, 32 * GIB, 512, unit).unwrap();
            let spc = u64::from(unit / 512);
            assert_eq!(l.heap_off % spc, 0, "unit {unit}");
            assert!(l.fat_off >= 32 && l.fat_off < 32 + spc);
            assert!((l.clusters + 2) * 4 <= l.fat_len * 512);
            assert!(l.heap_off + l.clusters * spc <= l.sectors);
        }
    }

    #[test]
    fn fat32_has_no_clusters_above_64_kib() {
        // The range requested by Dioni goes up to 1 MiB. Only exFAT has the
        // larger sizes.
        for unit in [128 << 10, 256 << 10, 512 << 10, 1 << 20] {
            assert_eq!(layout(Kind::Fat32, 64 * GIB, 512, unit), Err("unit"));
            assert!(layout(Kind::Exfat, 64 * GIB, 512, unit).is_ok());
        }
    }

    #[test]
    fn fat32_needs_65525_clusters_or_it_would_be_a_fat16() {
        // A "4 GB" stick (3.9 GiB) with 64 KiB clusters has fewer than
        // 65525: the engine would refuse it (and so would other systems).
        let stick = 3900 << 20;
        assert_eq!(layout(Kind::Fat32, stick, 512, 64 << 10), Err("too_small"));
        let l = layout(Kind::Fat32, stick, 512, 32 << 10).unwrap();
        assert!(l.clusters >= 65525);
        // 4 GiB exactly is just enough
        assert_eq!(
            layout(Kind::Fat32, 4 * GIB, 512, 64 << 10)
                .unwrap()
                .clusters,
            65527
        );
        // so the default goes down to the largest size that fits
        assert_eq!(default_unit(Kind::Fat32, stick, 512), Some(32 << 10));
        assert_eq!(default_unit(Kind::Fat32, 64 * GIB, 512), Some(64 << 10));
        assert_eq!(default_unit(Kind::Exfat, 4 * GIB, 512), Some(64 << 10));
        // 32 MiB: FAT32 only with 512-byte clusters, which are not offered
        assert_eq!(default_unit(Kind::Fat32, 32 << 20, 512), None);
    }

    #[test]
    fn ntfs_clusters_are_those_of_windows() {
        // 4 KiB up to 16 TiB, larger only when they would be too many
        // (Microsoft, "Default cluster size for NTFS, FAT, and exFAT").
        assert_eq!(default_unit(Kind::Ntfs, 64 * GIB, 512), Some(4 << 10));
        assert_eq!(default_unit(Kind::Ntfs, 12 << 40, 512), Some(4 << 10));
        assert_eq!(default_unit(Kind::Ntfs, 20 << 40, 512), Some(8 << 10));
        // no other system reads those above 64 KiB
        assert_eq!(layout(Kind::Ntfs, 64 * GIB, 512, 128 << 10), Err("unit"));
        assert_eq!(layout(Kind::Ntfs, 2 << 20, 512, 4 << 10), Err("too_small"));
        // the last sector is for the copy of the boot sector
        let l = layout(Kind::Ntfs, GIB, 512, 4 << 10).unwrap();
        assert_eq!(l.clusters, GIB / 4096 - 1);
    }

    #[test]
    fn too_many_clusters_are_refused() {
        // FAT32 cluster numbers have 28 bits; exFAT's 32.
        assert_eq!(layout(Kind::Fat32, 512 * GIB, 512, 1 << 10), Err("too_big"));
        assert_eq!(layout(Kind::Exfat, 8 << 40, 512, 1 << 10), Err("too_big"));
        // FAT32 counts sectors in 32 bits: 2 TiB at most with 512 bytes
        assert_eq!(layout(Kind::Fat32, 3 << 40, 512, 64 << 10), Err("too_big"));
    }

    #[test]
    fn clusters_below_the_sector_size_do_not_exist() {
        assert_eq!(layout(Kind::Exfat, 8 * GIB, 4096, 1 << 10), Err("unit"));
        assert_eq!(layout(Kind::Fat32, 8 * GIB, 4096, 2 << 10), Err("unit"));
        assert!(layout(Kind::Exfat, 8 * GIB, 4096, 4 << 10).is_ok());
    }

    #[test]
    fn tiny_volumes() {
        assert_eq!(
            layout(Kind::Exfat, 512 << 10, 512, 4 << 10),
            Err("too_small")
        );
        // 4 MiB with 1 MiB clusters: the FAT and the heap take 2 MiB, two
        // clusters are left, and the bitmap, up-case table and root need 3
        assert_eq!(layout(Kind::Exfat, 4 << 20, 512, 1 << 20), Err("too_small"));
        assert!(layout(Kind::Exfat, 8 << 20, 512, 1 << 20).is_ok());
    }

    #[test]
    fn fat32_labels_are_upper_case_ascii() {
        assert_eq!(fat32_label("mi usb"), Ok(Some(*b"MI USB     ")));
        assert_eq!(fat32_label(""), Ok(None));
        assert_eq!(fat32_label("   "), Ok(None));
        assert_eq!(fat32_label("FOTOS 2026 "), Ok(Some(*b"FOTOS 2026 ")));
        for bad in ["a.b", "twelve chars", "ñandú", " lead", "x:y", "a*"] {
            assert_eq!(fat32_label(bad), Err("bad_label"), "{bad}");
        }
    }

    #[test]
    fn exfat_labels_keep_case_and_accents() {
        assert_eq!(long_label(Kind::Exfat, "Fotos ñandú").unwrap().len(), 11);
        assert_eq!(long_label(Kind::Exfat, "").unwrap(), Vec::<u16>::new());
        for bad in ["twelve chars", "a/b", "a\u{7}", "a?"] {
            assert_eq!(long_label(Kind::Exfat, bad), Err("bad_label"), "{bad}");
        }
    }

    /// The checksum of an up-case table (exFAT specification, 7.2.2).
    fn table_checksum(b: &[u8]) -> u32 {
        b.iter()
            .fold(0u32, |s, &x| s.rotate_right(1).wrapping_add(u32::from(x)))
    }

    #[test]
    fn the_up_case_table_is_microsofts() {
        assert_eq!(UPCASE.len(), 5836);
        assert_eq!(table_checksum(UPCASE), UPCASE_SUM);
    }

    /// A cut before the last write must leave the old volume recognisable:
    /// an old exFAT's main boot region (sectors 0..12, with its checksum)
    /// and an old FAT32's boot, FSInfo and backup (sectors 0, 1, 6, 7) are
    /// all in the head written last, so nothing else touches them.
    #[test]
    fn nothing_but_the_last_write_touches_the_old_boot_region() {
        for (kind, ss) in [
            (Kind::Fat32, 512),
            (Kind::Exfat, 512),
            (Kind::Exfat, 4096),
            (Kind::Ntfs, 512),
            (Kind::Ntfs, 4096),
        ] {
            let l = layout(kind, 4 * GIB, ss, 64 << 10).unwrap();
            let p = match kind {
                Kind::Fat32 => fat32_plan(&l, None, 1, 0),
                Kind::Exfat => exfat_plan(&l, &[], 1, 0),
                Kind::Ntfs => ntfs_plan(&l, &[], 1, 0, 0),
            };
            let head = 12 * u64::from(ss);
            assert_eq!(p.first.len() as u64, head, "{kind:?} {ss}");
            assert!(
                p.zero.iter().chain(&p.ones).all(|z| z.0 >= head),
                "{kind:?} {ss}: {:?}",
                p.zero
            );
            assert!(p.data.iter().all(|d| d.0 >= head), "{kind:?} {ss}");
        }
    }

    #[test]
    fn exfat_boot_region_checks_out() {
        let l = layout(Kind::Exfat, GIB, 512, 32 << 10).unwrap();
        let p = exfat_plan(&l, &[], 0x1234_5678, 2048);
        let region = &p.data[0].1; // the backup boot region, sectors 12..24
        assert_eq!(region, &p.first);
        let sum = boot_checksum(&region[..11 * 512]);
        assert!(region[11 * 512..].chunks(4).all(|c| c == sum.to_le_bytes()));
        let g = boot_parse(&{
            let mut b = p.first.clone();
            b.resize(4096, 0);
            b
        });
        assert_eq!(g.ncl as u64, l.clusters);
        assert_eq!(g.cs, 32 << 10);
        assert_eq!(g.serial, 0x1234_5678);
        assert!(!g.marked_dirty);
    }

    // ---------------------------------------------------------------
    // The engine on images it formatted (no system tools needed; the
    // system's own fsck and drivers: case_format in tests/run_tests.py)
    // ---------------------------------------------------------------

    use crate::{run, RunOpts};
    use std::path::PathBuf;

    pub fn engine(args: &[&str]) -> (i32, Vec<Value>) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut ev = Vec::new();
        let rc = run(&args, RunOpts::default(), &mut |v| ev.push(v));
        (rc, ev)
    }

    pub fn ev<'a>(evs: &'a [Value], kind: &str) -> &'a Value {
        evs.iter()
            .find(|e| e["event"] == kind)
            .unwrap_or_else(|| panic!("no {kind} event in {evs:?}"))
    }

    pub fn codes(evs: &[Value]) -> Vec<String> {
        evs.iter()
            .filter(|e| e["event"] == "error")
            .map(|e| e["code"].as_str().unwrap_or("").to_string())
            .collect()
    }

    /// A volume as a format plan leaves it, all of it in memory.
    pub fn image_of(p: &Plan, bytes: u64) -> Vec<u8> {
        let mut img = vec![0xA5u8; bytes as usize]; // old contents
        for &(o, n) in &p.zero {
            img[o as usize..(o + n) as usize].fill(0);
        }
        for &(o, n) in &p.ones {
            img[o as usize..(o + n) as usize].fill(0xFF);
        }
        for (o, b) in &p.data {
            img[*o as usize..*o as usize + b.len()].copy_from_slice(b);
        }
        img[..p.first.len()].copy_from_slice(&p.first);
        img
    }

    /// An exFAT image of `bytes` bytes to start from, in a file of its own.
    fn start_image(tag: &str, bytes: u64) -> PathBuf {
        let l = layout(Kind::Exfat, bytes, 512, 4096).unwrap();
        let img = image_of(&exfat_plan(&l, &[], 0x0BAD_CAFE, 0), bytes);
        let p =
            std::env::temp_dir().join(format!("xfdefrag-format-{}-{tag}.img", std::process::id()));
        std::fs::write(&p, img).unwrap();
        p
    }

    #[test]
    fn a_formatted_volume_checks_clean_with_all_its_space_free() {
        // The engine reads back what it wrote: the layout, the label and
        // every cluster free but the root's (FAT32) or the bitmap's, the
        // up-case table's and the root's (exFAT). On NTFS, all but its own
        // files, which are at the beginning, and $MFTMirr's gap, if any.
        let bytes = 160 << 20;
        let p = start_image("clean", bytes);
        let img = p.to_str().unwrap();
        for (ty, unit, label, shown) in [
            ("fat32", 1024u64, "mi usb", "MI USB"),
            ("exfat", 1 << 20, "Fotos ñandú", "Fotos ñandú"),
            ("exfat", 4096, "", ""), // the up-case table takes 2 clusters
            ("fat32", 2048, "", ""),
            ("ntfs", 1024, "", ""),
            (
                "ntfs",
                4096,
                "Fotos de ñandúes, 2026",
                "Fotos de ñandúes, 2026",
            ),
            ("ntfs", 65536, "a", "a"),
        ] {
            let unit_s = unit.to_string();
            let (rc, evs) = engine(&[
                "format", "-y", "--type", ty, "--unit", &unit_s, "--label", label, img,
            ]);
            assert_eq!(rc, 0, "{ty} {unit}: {evs:?}");
            let f = ev(&evs, "format").clone();
            let (rc, evs) = engine(&["check", img]);
            assert_eq!(rc, 0, "{ty} {unit}: {evs:?}");
            let info = ev(&evs, "info");
            assert_eq!(info["fs"], Kind::parse(ty).unwrap().name());
            assert_eq!(info["cluster_size"], unit);
            assert_eq!(info["clusters"], f["clusters"]);
            assert_eq!(info["label"], shown);
            let kind = Kind::parse(ty).unwrap();
            let l = layout(kind, bytes, 512, unit as u32).unwrap();
            let used = match kind {
                Kind::Fat32 => 1,
                Kind::Exfat => exfat_system_clusters(&l),
                Kind::Ntfs => ntfs_used(&l),
            };
            assert_eq!(f["clusters"], l.clusters);
            assert_eq!(
                info["free_bytes"],
                (l.clusters - used) * unit,
                "{ty} {unit}"
            );
            assert_eq!(info["free_pieces"], 1);
            assert_eq!(info["files"], 0);
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn files_copied_onto_a_formatted_volume_check_out() {
        // A new volume the engine itself can write to and defragment.
        let p = start_image("copy", 96 << 20);
        let img = p.to_str().unwrap();
        let src = p.with_extension("src");
        std::fs::write(&src, vec![0x5Au8; 700_000]).unwrap();
        for ty in ["exfat", "fat32"] {
            let unit = if ty == "fat32" { "1024" } else { "16384" };
            assert_eq!(
                engine(&["format", "-y", "--type", ty, "--unit", unit, img]).0,
                0
            );
            let dst = format!("{img}:/");
            let (rc, evs) = engine(&["copy", "-y", src.to_str().unwrap(), &dst]);
            assert_eq!(rc, 0, "{ty}: {evs:?}");
            let (rc, evs) = engine(&["check", img]);
            assert_eq!(rc, 0, "{ty}: {evs:?}");
            assert_eq!(ev(&evs, "info")["files"], 1);
            assert_eq!(ev(&evs, "fragmentation")["files"], 0);
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn format_and_copy_progress_ends_with_every_byte_written() {
        // The app draws its bar from these keys, and the last event closes it
        let p = start_image("progress", 96 << 20);
        let img = p.to_str().unwrap();
        let src = p.with_extension("src");
        std::fs::write(&src, vec![1u8; 300_000]).unwrap();
        let (rc, fmt) = engine(&["format", "-y", "--type", "exfat", img]);
        assert_eq!(rc, 0);
        let (rc, cp) = engine(&["copy", "-y", src.to_str().unwrap(), &format!("{img}:/")]);
        assert_eq!(rc, 0, "{cp:?}");
        for (phase, evs) in [("format", fmt), ("copy", cp)] {
            let pr: Vec<&Value> = evs.iter().filter(|e| e["event"] == "progress").collect();
            assert!(!pr.is_empty(), "{phase}");
            for e in &pr {
                let keys: Vec<&str> = e.as_object().unwrap().keys().map(|k| k.as_str()).collect();
                assert_eq!(
                    keys[..7],
                    [
                        "v",
                        "event",
                        "phase",
                        "bytes_copied",
                        "bytes_total",
                        "elapsed",
                        "stopping"
                    ]
                );
                assert_eq!(e["stopping"], false);
                // read back once written
                assert!(e["phase"] == phase || (phase, &e["phase"]) == ("copy", &json!("verify")));
            }
            let last = pr.last().unwrap();
            assert_eq!(last["bytes_copied"], last["bytes_total"], "{phase}");
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn a_copy_fills_in_the_live_map_where_it_writes() {
        let p = start_image("copymap", 96 << 20);
        let img = p.to_str().unwrap();
        let src = p.with_extension("src");
        std::fs::write(&src, vec![1u8; 20_000_000]).unwrap();
        assert_eq!(engine(&["format", "-y", "--type", "exfat", img]).0, 0);
        let map = |evs: &[Value]| {
            let e = evs.iter().find(|e| e["event"] == "map").unwrap();
            e["cells"].as_str().unwrap().to_string()
        };
        let before = map(&engine(&["check", "--map", img]).1);
        let (rc, evs) = engine(&["copy", "-y", src.to_str().unwrap(), &format!("{img}:/")]);
        assert_eq!(rc, 0, "{evs:?}");
        let after = map(&engine(&["check", "--map", img]).1);
        assert_ne!(before, after);
        let live: Vec<&str> = evs
            .iter()
            .filter(|e| e["event"] == "progress")
            .map(|e| e["cells"].as_str().unwrap())
            .collect();
        // free until it is written, then in use, being written (5) or read back
        // (4), and finally as the drive is left (the journal, elsewhere,
        // appears and disappears with the run)
        let of_the_file: Vec<usize> = (0..before.len())
            .filter(|&i| before.as_bytes()[i] == b'0' && after.as_bytes()[i] == b'1')
            .collect();
        assert!(of_the_file.len() > 100);
        let last = live.last().unwrap();
        for i in of_the_file {
            assert_eq!(live[0].as_bytes()[i], b'0', "cell {i}");
            assert!(b"145".contains(&last.as_bytes()[i]), "cell {i}: {last}");
        }
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn a_source_that_changes_while_it_is_copied_is_not_a_good_copy() {
        // a download that has not finished yet. Half a file would be taken for
        // a whole one
        let p = start_image("copychange", 96 << 20);
        let img = p.to_str().unwrap();
        let src = p.with_extension("src");
        std::fs::write(&src, vec![1u8; 20_000_000]).unwrap();
        assert_eq!(engine(&["format", "-y", "--type", "exfat", img]).0, 0);
        let dst = format!("{img}:/");
        let args = ["copy", "-y", src.to_str().unwrap(), &dst].map(String::from);
        let mut codes = Vec::new();
        let rc = crate::run(&args, Default::default(), &mut |e: Value| {
            if e["event"] == "progress" && e["phase"] == "copy" {
                let mut f = std::fs::OpenOptions::new().append(true).open(&src).unwrap();
                std::io::Write::write_all(&mut f, b"more").unwrap();
            }
            codes.extend(e["code"].as_str().map(String::from));
        });
        assert_eq!((rc, codes), (1, vec!["source_io".to_string()]));
        let (rc, evs) = engine(&["check", img]);
        assert_eq!(rc, 0, "{evs:?}");
        assert_eq!(ev(&evs, "info")["files"], 0);
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn two_runs_do_not_work_on_one_image_at_once() {
        // with two windows of the app, each would undo the moves of the other
        let p = start_image("twice", 96 << 20);
        let img = p.to_str().unwrap();
        let src = p.with_extension("src");
        std::fs::write(&src, vec![1u8; 5_000_000]).unwrap();
        assert_eq!(engine(&["format", "-y", "--type", "exfat", img]).0, 0);
        let dst = format!("{img}:/");
        let args = ["copy", "-y", src.to_str().unwrap(), &dst].map(String::from);
        let mut others = Vec::new();
        let rc = crate::run(&args, Default::default(), &mut |e: Value| {
            if e["event"] == "progress" && others.is_empty() {
                for cmd in [&["defrag", "-y", img], &["check", "--map", img]] {
                    let (rc, evs) = engine(cmd);
                    others.push((rc, ev(&evs, "error")["code"].clone()));
                }
            }
        });
        assert_eq!(rc, 0);
        assert_eq!(others, [(1, json!("busy")), (1, json!("busy"))]);
        assert_eq!(engine(&["defrag", "-y", img]).0, 0);
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn what_is_wrong_with_the_drive_or_this_computer_is_told_apart() {
        let p = start_image("faults", 96 << 20);
        let img = p.to_str().unwrap();
        assert_eq!(engine(&["format", "-y", "--type", "exfat", img]).0, 0);
        let src = p.with_extension("src");
        std::fs::write(&src, b"x").unwrap();
        // there is no journal here (a full disk, a folder that is a file). The
        // drive is fine and needs no repair, unlike with the "journal" of the
        // drive
        let dst = format!("{img}:/");
        let file = src.to_str().unwrap();
        let (rc, evs) = engine(&["copy", "-y", "--journal-dir", file, file, &dst]);
        assert_eq!(
            (rc, &ev(&evs, "error")["code"]),
            (1, &json!("journal_write"))
        );
        let (rc, evs) = engine(&["check", img]);
        assert_eq!(rc, 0, "{evs:?}");
        assert!(!evs.iter().any(|e| e["event"] == "warning"));
        // MediaFailure in VolumeFlags, so it is advisable to copy the files
        // first
        let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&f, &[4], 106).unwrap();
        drop(f);
        let (rc, evs) = engine(&["check", img]);
        assert_eq!(
            (rc, &ev(&evs, "warning")["code"]),
            (0, &json!("media_failure"))
        );
        std::fs::remove_file(&p).unwrap();
        std::fs::remove_file(&src).unwrap();
    }

    #[test]
    fn a_dry_run_writes_nothing_and_tells_the_sizes() {
        let p = start_image("dry", 64 << 20);
        let img = p.to_str().unwrap();
        let before = std::fs::read(&p).unwrap();
        let (rc, evs) = engine(&["format", "-n", img]);
        assert_eq!(rc, 0);
        let sizes: Vec<&Value> = evs
            .iter()
            .filter(|e| e["event"] == "format_sizes")
            .collect();
        assert_eq!(sizes.len(), 3);
        assert_eq!(sizes[0]["fs"], "FAT32");
        // 64 MiB is too small for FAT32 with any size offered: fewer than
        // 65525 clusters even with 1 KiB ones
        assert_eq!(sizes[0]["default"], Value::Null);
        assert_eq!(
            sizes[0]["sizes"][0],
            json!({"unit": 1024, "ok": false, "reason": "too_small"})
        );
        assert_eq!(sizes[1]["fs"], "exFAT");
        assert_eq!(sizes[1]["default"], 64 << 10);
        assert_eq!(sizes[1]["sizes"].as_array().unwrap().len(), UNITS.len());
        assert_eq!(sizes[2]["fs"], "NTFS");
        assert_eq!(sizes[2]["default"], 4 << 10);
        assert_eq!(
            sizes[2]["sizes"][7],
            json!({"unit": 128 << 10, "ok": false, "reason": "unit"})
        );
        assert_eq!(
            sizes[0]["sizes"][10],
            json!({"unit": 1 << 20, "ok": false, "reason": "unit"})
        );
        let (rc, evs) = engine(&["format", "-n", "--type", "exfat", "--unit", "131072", img]);
        assert_eq!(rc, 0);
        assert_eq!(ev(&evs, "format")["dry_run"], true);
        assert_eq!(ev(&evs, "format")["cluster_size"], 131072);
        assert_eq!(std::fs::read(&p).unwrap(), before);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn wrong_requests_change_nothing() {
        let p = start_image("bad", 64 << 20);
        let img = p.to_str().unwrap();
        let before = std::fs::read(&p).unwrap();
        for (args, rc, code) in [
            (vec!["format", img], 2, "usage"),       // neither -y nor -n
            (vec!["format", "-y", img], 2, "usage"), // no --type
            (vec!["format", "-y", "--type", "ext4", img], 2, "usage"),
            (
                vec!["format", "-y", "--type", "exfat", "--unit", "3000", img],
                2,
                "usage",
            ),
            (
                vec!["format", "-y", "--type", "exfat", "--unit", "512", img],
                2,
                "usage",
            ),
            (
                vec!["format", "-y", "--type", "fat32", "--label", "a.b", img],
                2,
                "bad_label",
            ),
            (
                vec!["format", "-y", "--type", "exfat", "--label", "a/b", img],
                2,
                "bad_label",
            ),
            (
                vec!["format", "-y", "--type", "fat32", "--unit", "131072", img],
                1,
                "cluster_size",
            ),
            (
                vec!["format", "-y", "--type", "ntfs", "--unit", "131072", img],
                1,
                "cluster_size",
            ),
            (
                vec!["format", "-y", "--type", "ntfs", "--label", "a:b", img],
                2,
                "bad_label",
            ),
            // 64 MiB is too small for FAT32 with 64 KiB clusters
            (
                vec!["format", "-y", "--type", "fat32", "--unit", "65536", img],
                1,
                "cluster_size",
            ),
            (
                vec!["format", "-y", "--type", "exfat", img, img],
                2,
                "usage",
            ),
        ] {
            let (r, evs) = engine(&args);
            assert_eq!((r, codes(&evs)), (rc, vec![code.to_string()]), "{args:?}");
        }
        assert_eq!(std::fs::read(&p).unwrap(), before);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_refused_fat32_label_is_told_what_fat32_takes() {
        // "Ñandú" is letters, but not ASCII: the text must not say letters
        let p = start_image("label", 64 << 20);
        let img = p.to_str().unwrap();
        let (rc, evs) = engine(&["format", "-y", "--type", "fat32", "--label", "Ñandú", img]);
        assert_eq!(rc, 2);
        let m = ev(&evs, "error")["message"].as_str().unwrap();
        assert!(m.contains("ASCII") && !m.contains("letters"), "{m}");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn the_new_volume_never_has_the_old_serial() {
        // A journal of the old volume in the home folder is named after its
        // serial: it must not apply to the new one.
        let p = start_image("serial", 96 << 20);
        let img = p.to_str().unwrap();
        let mut seen = vec![0x0BAD_CAFE];
        for ty in ["exfat", "fat32", "exfat"] {
            assert_eq!(
                engine(&["format", "-y", "--type", ty, "--unit", "1024", img]).0,
                0
            );
            let b = std::fs::read(&p).unwrap();
            let s = boot_parse(&b[..4096]).serial;
            assert_ne!(Some(&s), seen.last());
            seen.push(s);
        }
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_format_that_is_cut_does_not_leave_the_old_ntfs_files_listed() {
        // Their table is not where the new one is written, and by then their
        // clusters may already be overwritten.
        let l = layout(Kind::Ntfs, 80 << 20, 512, 4096).unwrap();
        let img = image_of(&ntfs_plan(&l, &[], 1, 0, 1), 80 << 20);
        let p =
            std::env::temp_dir().join(format!("xfdefrag-format-{}-old.img", std::process::id()));
        std::fs::write(&p, &img).unwrap();
        let dev = p.to_str().unwrap();
        assert_eq!(engine(&["check", dev]).0, 0);
        // mkntfs puts the table at the start, where the new ones go
        let g = boot_parse(&img[..4096]);
        let mut early = img.clone();
        early.copy_within(g.mft as usize..g.mft as usize + 64 * 1024, 16 << 10);
        early[48..56].copy_from_slice(&4u64.to_le_bytes());
        for img in [&img, &early] {
            for kind in [Kind::Ntfs, Kind::Exfat, Kind::Fat32] {
                std::fs::write(&p, img).unwrap();
                let l = layout(
                    kind,
                    80 << 20,
                    512,
                    default_unit(kind, 80 << 20, 512).unwrap(),
                );
                let l = l.unwrap();
                let mut plan = match kind {
                    Kind::Ntfs => ntfs_plan(&l, &[], 2, 0, 1),
                    Kind::Exfat => exfat_plan(&l, &[], 2, 0),
                    Kind::Fat32 => fat32_plan(&l, None, 2, 0),
                };
                let mut d = crate::disk::tests::open(&p, DISK_RW);
                forget_ntfs(&mut d, &boot_parse(&img[..4096]), &plan);
                // all but the head
                plan.first.clear();
                assert_eq!(write_plan(&mut d, &plan), 0);
                disk_close(&mut d);
                let (rc, evs) = engine(&["check", dev]);
                assert_eq!((rc, codes(&evs)), (1, vec!["inconsistent".to_string()]));
                // libblkid looks for these, and the app lists what it knows
                let now = std::fs::read(&p).unwrap();
                let g = boot_parse(&now[..4096]);
                assert_eq!(g.fs, FS_NTFS);
                for no in [0, 3] {
                    let at = (g.mft + no * u64::from(g.rec)) as usize;
                    assert_eq!(&now[at..at + 4], b"FILE", "{kind:?}, record {no}");
                }
            }
        }
        // it can be formatted again
        assert_eq!(engine(&["format", "-y", "--type", "ntfs", dev]).0, 0);
        assert_eq!(engine(&["check", dev]).0, 0);
        std::fs::remove_file(&p).unwrap();
    }
}
