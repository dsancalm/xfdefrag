//! What `format` writes for NTFS (ADR-033): the 27 file records of an empty
//! volume and what they point to. Written from the public documentation of the
//! format and from what Windows leaves when it formats a volume; there is no
//! code from mkntfs, whose licence (GPL) does not allow it. What Windows thinks
//! of the result is checked with chkdsk in .github/workflows/ntfs.yml.

use crate::format::{Layout, Plan, HEAD_SECTORS, UPCASE};
use crate::ntfs::{encode_runs, protect, Run};
use crate::util::{rd16, wr16, wr32, wr64};

/// $Boot is always this long.
const BOOT: u64 = 8192;
/// Bytes of an index block (Windows uses this size with every cluster size).
const INDEX: u64 = 4096;
/// The up-case table: one character of 2 bytes for each of the 65,536.
const TABLE: u64 = 131_072;
/// $Secure keeps a copy of its first 256 KiB in the next ones.
const SDS_COPY: u64 = 256 << 10;
/// File records made at first. The system adds more when they are needed.
const RECORDS: u64 = 256;

const ROOT: u64 = 5;
const EXTEND: u64 = 11;

/// Where each file is: (first cluster, clusters).
type Place = (u64, u64);

#[derive(Debug, Clone, Copy, Default)]
struct Places {
    rec: u64,
    boot: Place,
    mirr: Place,
    log: Place,
    log_bytes: u64,
    attrdef: Place,
    upcase: Place,
    bitmap: Place,
    sds: Place,
    root: Place,
    mftbits: Place,
    mft: Place,
}

fn places(l: &Layout) -> Places {
    let u = u64::from(l.unit);
    let ss = u64::from(l.ss);
    let rec = ss.max(1024);
    let mut p = Places {
        rec,
        boot: (0, BOOT.div_ceil(u)),
        // as Windows does, from 2 MiB to 64
        log_bytes: (l.sectors * ss / 256).clamp(2 << 20, 64 << 20) / (64 << 10) * (64 << 10),
        ..Places::default()
    };
    // the head of the volume is written at the end, all at once
    let mut next = BOOT.max(HEAD_SECTORS as u64 * ss).div_ceil(u);
    let mut take = |bytes: u64| {
        let n = bytes.div_ceil(u);
        next += n;
        (next - n, n)
    };
    p.mirr = take(4 * rec);
    p.log = take(p.log_bytes);
    p.attrdef = take(ATTRDEF_BYTES as u64);
    p.upcase = take(TABLE);
    p.bitmap = take(bitmap_bytes(l));
    p.sds = take(SDS_COPY + SDS_COPY / 64);
    p.root = take(INDEX);
    p.mftbits = take(RECORDS / 8);
    // last: it grows into the free space after it
    p.mft = take(RECORDS * rec);
    p
}

/// One bit per cluster, in blocks of 8 bytes.
fn bitmap_bytes(l: &Layout) -> u64 {
    l.clusters.div_ceil(64) * 8
}

/// The clusters that a new volume uses at its beginning.
pub fn ntfs_used(l: &Layout) -> u64 {
    let p = places(l);
    p.mft.0 + p.mft.1
}

// ------------------------------------------------------------------
// Tables
// ------------------------------------------------------------------

/// What differs in the up-case table of NTFS from exFAT's (format::UPCASE):
/// first character, how many, what is added to them, and the step from one to
/// the next. Compared with a volume formatted by Windows Server 2025.
const UPCASE_CHANGES: [(u16, u16, i32, u16); 27] = [
    (0x023A, 1, 0, 1),
    (0x023E, 1, 0, 1),
    (0x0250, 1, 10783, 1),
    (0x0251, 1, 10780, 1),
    (0x0271, 1, 10749, 1),
    (0x0371, 2, -1, 2),
    (0x0377, 1, -1, 1),
    (0x03C2, 1, 0, 1),
    (0x03D7, 1, -8, 1),
    (0x0515, 8, -1, 2),
    (0x1D79, 1, 35332, 1),
    (0x1EFB, 3, -1, 2),
    (0x1FC3, 1, 9, 1),
    (0x1FCC, 1, 0, 1),
    (0x1FF3, 1, 9, 1),
    (0x1FFC, 1, 0, 1),
    (0x2C65, 1, -10795, 1),
    (0x2C66, 1, -10792, 1),
    (0x2C73, 1, -1, 1),
    (0xA641, 16, -1, 2),
    (0xA663, 6, -1, 2),
    (0xA681, 12, -1, 2),
    (0xA723, 7, -1, 2),
    (0xA733, 31, -1, 2),
    (0xA77A, 2, -1, 2),
    (0xA77F, 5, -1, 2),
    (0xA78C, 1, -1, 1),
];

/// The content of $UpCase.
fn upcase() -> Vec<u8> {
    let mut t: Vec<u16> = (0..=u16::MAX).collect();
    let (mut c, mut i) = (0usize, 0);
    while i < UPCASE.len() && c < t.len() {
        let x = rd16(&UPCASE[i..]);
        i += 2;
        if x == 0xFFFF && i < UPCASE.len() {
            c += usize::from(rd16(&UPCASE[i..])); // characters that do not change
            i += 2;
        } else {
            t[c] = x;
            c += 1;
        }
    }
    for (first, n, add, step) in UPCASE_CHANGES {
        for k in 0..n {
            let c = first + k * step;
            t[usize::from(c)] = (i32::from(c) + add) as u16;
        }
    }
    t.iter().flat_map(|x| x.to_le_bytes()).collect()
}

const ATTRDEF_BYTES: usize = 2560;

/// The content of $AttrDef: the types of attribute, with their flags (0x02 can
/// be in an index, 0x40 always in the record, 0x80 can be out of it) and sizes.
fn attrdef() -> Vec<u8> {
    const ANY: u64 = u64::MAX;
    let mut out = Vec::new();
    for (name, ty, flags, min, max) in [
        ("$STANDARD_INFORMATION", 0x10, 0x40, 0x30, 0x48),
        ("$ATTRIBUTE_LIST", 0x20, 0x80, 0, ANY),
        ("$FILE_NAME", 0x30, 0x42, 0x44, 0x242),
        ("$OBJECT_ID", 0x40, 0x40, 0, 0x100),
        ("$SECURITY_DESCRIPTOR", 0x50, 0x80, 0, ANY),
        ("$VOLUME_NAME", 0x60, 0x40, 2, 0x100),
        ("$VOLUME_INFORMATION", 0x70, 0x40, 0xC, 0xC),
        ("$DATA", 0x80, 0, 0, ANY),
        ("$INDEX_ROOT", 0x90, 0x40, 0, ANY),
        ("$INDEX_ALLOCATION", 0xA0, 0x80, 0, ANY),
        ("$BITMAP", 0xB0, 0x80, 0, ANY),
        ("$REPARSE_POINT", 0xC0, 0x80, 0, 0x4000),
        ("$EA_INFORMATION", 0xD0, 0x40, 8, 8),
        ("$EA", 0xE0, 0, 0, 0x10000),
        ("$LOGGED_UTILITY_STREAM", 0x100, 0x80, 0, 0x10000),
    ] {
        let mut e = [0u8; 160];
        for (i, c) in name.encode_utf16().enumerate() {
            wr16(&mut e[2 * i..], c);
        }
        wr32(&mut e[128..], ty);
        wr32(&mut e[140..], flags);
        wr64(&mut e[144..], min);
        wr64(&mut e[152..], max);
        out.extend_from_slice(&e);
    }
    out.resize(ATTRDEF_BYTES, 0);
    out
}

// ------------------------------------------------------------------
// Permissions
// ------------------------------------------------------------------

/// Security identifiers: the system, the administrators, everyone.
const SYSTEM: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
const ADMINS: &[u8] = &[1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 0x20, 2, 0, 0];
const EVERYONE: &[u8] = &[1, 1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0];

/// What each one may do: (flags of the entry, rights, who).
type Ace = (u8, u32, &'static [u8]);

/// The permissions of the system's files, two kinds, and those of the root
/// folder. This drive is to be used on several computers, so everyone may do
/// everything, and so in what is created in it.
const PERMISSIONS: [&[Ace]; 3] = [
    &[(0, 0x0012_0089, SYSTEM), (0, 0x0012_0089, ADMINS)],
    &[(0, 0x0012_019F, SYSTEM), (0, 0x0012_019F, ADMINS)],
    &[(3, 0x001F_01FF, EVERYONE)],
];
/// The identifier of the first one; the others follow it.
const FIRST_ID: u32 = 0x100;
const READ_ONLY: u32 = FIRST_ID;
const READ_WRITE: u32 = FIRST_ID + 1;
const FOR_EVERYONE: u32 = FIRST_ID + 2;

/// A security descriptor with these permissions.
fn descriptor(aces: &[Ace]) -> Vec<u8> {
    let mut acl = vec![2, 0, 0, 0, aces.len() as u8, 0, 0, 0];
    for &(flags, rights, sid) in aces {
        acl.extend_from_slice(&[0, flags, 8 + sid.len() as u8, 0]);
        acl.extend_from_slice(&rights.to_le_bytes());
        acl.extend_from_slice(sid);
    }
    let len = acl.len() as u16;
    wr16(&mut acl[2..], len);
    let mut d = vec![0u8; 20];
    d[0] = 1;
    wr16(&mut d[2..], 0x8004); // the parts follow it; it has permissions
    wr32(&mut d[16..], 20);
    d.extend_from_slice(&acl);
    let owner = d.len() as u32;
    wr32(&mut d[4..], owner);
    d.extend_from_slice(SYSTEM);
    let group = d.len() as u32;
    wr32(&mut d[8..], group);
    d.extend_from_slice(ADMINS);
    d
}

/// The hash $Secure looks for descriptors with.
fn descriptor_hash(d: &[u8]) -> u32 {
    d.chunks(4).fold(0u32, |h, w| {
        h.rotate_left(3)
            .wrapping_add(u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
    })
}

/// $Secure: its stream of descriptors, and the entries of its two indexes, by
/// hash and by identifier.
fn secure() -> (Vec<u8>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut sds = Vec::new();
    let mut by_hash = Vec::new();
    let mut by_id = Vec::new();
    for (id, aces) in (FIRST_ID..).zip(PERMISSIONS) {
        let d = descriptor(aces);
        let mut head = [0u8; 20];
        let hash = descriptor_hash(&d);
        wr32(&mut head[0..], hash);
        wr32(&mut head[4..], id);
        wr64(&mut head[8..], sds.len() as u64);
        wr32(&mut head[16..], 20 + d.len() as u32);

        let mut key = head[..8].to_vec();
        key.extend_from_slice(&head);
        key.extend_from_slice(b"I\0I\0");
        by_hash.push((hash, view_entry(8, &key)));
        let mut key = id.to_le_bytes().to_vec();
        key.extend_from_slice(&head);
        by_id.push(view_entry(4, &key));

        sds.extend_from_slice(&head);
        sds.extend_from_slice(&d);
        sds.resize(sds.len().next_multiple_of(16), 0);
    }
    by_hash.sort();
    (sds, by_hash.into_iter().map(|x| x.1).collect(), by_id)
}

/// An entry of one of the indexes of $Secure: `b` is the key (its first `key`
/// bytes) and 20 bytes of data.
fn view_entry(key: usize, b: &[u8]) -> Vec<u8> {
    let mut e = vec![0u8; 16];
    wr16(&mut e[0..], 16 + key as u16);
    wr16(&mut e[2..], 20);
    wr16(&mut e[8..], (16 + b.len()) as u16);
    wr16(&mut e[10..], key as u16);
    e.extend_from_slice(b);
    e
}

// ------------------------------------------------------------------
// Records
// ------------------------------------------------------------------

/// Attributes of a file in $FILE_NAME and $STANDARD_INFORMATION: hidden and of
/// the system; it is a folder; it has indexes that are not of names.
const HIDDEN: u32 = 0x06;
const FOLDER: u32 = 0x1000_0000;
const VIEW: u32 = 0x2000_0000;

/// Where the content of an attribute is.
enum Content<'a> {
    /// in the record
    Here(&'a [u8]),
    /// in clusters: (where, bytes, bytes that have been written)
    There(Vec<Run>, u64, u64),
}
use Content::{Here, There};

fn clusters(runs: &[Run]) -> u64 {
    runs.iter().map(|r| r.1).sum()
}

/// Everything a record needs, before the bytes.
struct Rec<'a> {
    unit: u64,
    size: usize,
    now: u64,
    no: u64,
    /// record flags besides "in use"
    flags: u16,
    security: u32,
    /// name, parent and attributes; no name for the reserved ones
    name: Option<(&'a str, u64, u32)>,
    /// (type, name, content), sorted by type
    attrs: Vec<(u32, &'static str, Content<'a>)>,
}

/// A reference to a record, with its sequence number.
fn reference(no: u64) -> u64 {
    no | u64::from(sequence(no)) << 48
}

/// The records of the system have their own number; the others start at 1.
fn sequence(no: u64) -> u16 {
    if no == 0 || no > 23 {
        1
    } else {
        no as u16
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The head of a record of `size` bytes: `used` says where its attributes
/// start.
fn record_head(size: usize, no: u64, flags: u16) -> (Vec<u8>, usize) {
    let mut r = vec![0u8; size];
    r[..4].copy_from_slice(b"FILE");
    let n = size / 512 + 1;
    wr16(&mut r[4..], 48);
    wr16(&mut r[6..], n as u16);
    wr16(&mut r[16..], sequence(no));
    let at = (48 + 2 * n).next_multiple_of(8);
    wr16(&mut r[20..], at as u16);
    wr16(&mut r[22..], flags);
    wr32(&mut r[28..], size as u32);
    wr32(&mut r[44..], no as u32);
    (r, at)
}

fn record_end(r: &mut [u8], at: usize) {
    wr32(&mut r[at..], 0xFFFF_FFFF);
    wr32(&mut r[24..], at as u32 + 8);
    protect(r);
}

impl Rec<'_> {
    /// (bytes in clusters, bytes) of the file's data, for its name.
    fn sizes(&self) -> (u64, u64) {
        self.attrs
            .iter()
            .find(|a| a.0 == 0x80 && a.1.is_empty())
            .map_or((0, 0), |a| match &a.2 {
                There(runs, bytes, _) => (clusters(runs) * self.unit, *bytes),
                Here(_) => (0, 0),
            })
    }

    /// The $FILE_NAME of the file, which its folder repeats.
    fn file_name(&self) -> Option<Vec<u8>> {
        let (name, parent, attributes) = self.name?;
        let mut v = vec![0u8; 66];
        wr64(&mut v[0..], reference(parent));
        for t in 0..4 {
            wr64(&mut v[8 + 8 * t..], self.now);
        }
        let (space, bytes) = self.sizes();
        wr64(&mut v[40..], space);
        wr64(&mut v[48..], bytes);
        wr32(&mut v[56..], attributes);
        v[64] = name.encode_utf16().count() as u8;
        v[65] = 3; // valid in Windows and in DOS
        v.extend_from_slice(&utf16(name));
        Some(v)
    }

    fn bytes(&self) -> Vec<u8> {
        let (mut r, mut at) = record_head(self.size, self.no, 1 | self.flags);
        let mut id = 0u16;
        let mut add = |ty: u32, name: &str, c: &Content, indexed: bool| {
            let mut a = vec![0u8; if matches!(c, Here(_)) { 24 } else { 64 }];
            wr32(&mut a[0..], ty);
            a[9] = name.len() as u8;
            let head = a.len() as u16;
            wr16(&mut a[10..], head);
            wr16(&mut a[14..], id);
            id += 1;
            a.extend_from_slice(&utf16(name));
            a.resize(a.len().next_multiple_of(8), 0);
            let start = a.len() as u16;
            match c {
                Here(v) => {
                    wr32(&mut a[16..], v.len() as u32);
                    wr16(&mut a[20..], start);
                    a[22] = u8::from(indexed);
                    a.extend_from_slice(v);
                }
                There(runs, bytes, written) => {
                    let n = clusters(runs);
                    a[8] = 1;
                    wr64(&mut a[24..], n - 1);
                    wr16(&mut a[32..], start);
                    wr64(&mut a[40..], n * self.unit);
                    wr64(&mut a[48..], *bytes);
                    wr64(&mut a[56..], *written);
                    a.extend_from_slice(&encode_runs(runs));
                }
            }
            a.resize(a.len().next_multiple_of(8), 0);
            let len = a.len();
            wr32(&mut a[4..], len as u32);
            r[at..at + len].copy_from_slice(&a);
            at += len;
        };

        let mut info = [0u8; 72];
        for t in 0..4 {
            wr64(&mut info[8 * t..], self.now);
        }
        wr32(&mut info[32..], self.name.map_or(HIDDEN, |n| n.2 & !FOLDER));
        wr32(&mut info[52..], self.security);
        // the reserved ones have the first version, which does not say what
        // its permissions are: they are in the record
        let len = if self.name.is_some() { 72 } else { 48 };
        add(0x10, "", &Here(&info[..len]), false);
        if let Some(n) = self.file_name() {
            add(0x30, "", &Here(&n), true);
        }
        for (ty, name, c) in &self.attrs {
            add(*ty, name, c, false);
        }
        wr16(&mut r[40..], id);
        wr16(&mut r[18..], u16::from(self.name.is_some()));
        record_end(&mut r, at);
        r
    }
}

/// An $INDEX_ROOT: `ty` is the type of the attribute it sorts (0: none) and
/// `rule` how. With `big`, its entries are in the first block of the index.
fn index_root(l: &Layout, ty: u32, rule: u32, entries: &[Vec<u8>], big: bool) -> Vec<u8> {
    let mut v = vec![0u8; 16];
    wr32(&mut v[0..], ty);
    wr32(&mut v[4..], rule);
    wr32(&mut v[8..], INDEX as u32);
    // in sectors of 512 bytes if a cluster is larger than a block
    let unit = u64::from(l.unit);
    v[12] = (INDEX / if unit > INDEX { 512 } else { unit }) as u8;
    v.extend_from_slice(&index_body(entries, 16, big, 0));
    v
}

/// The header of an index, its entries and the one that ends them. The first
/// one is `first` bytes after the header, which says that there is room for
/// `room` bytes (0: just what they take).
fn index_body(entries: &[Vec<u8>], first: usize, big: bool, room: u32) -> Vec<u8> {
    let mut v = vec![0u8; first];
    v.extend(entries.iter().flatten());
    let mut end = vec![0u8; if big { 24 } else { 16 }];
    let len = end.len() as u16;
    wr16(&mut end[8..], len);
    wr16(&mut end[12..], if big { 3 } else { 2 });
    v.extend_from_slice(&end);
    let used = v.len() as u32;
    wr32(&mut v[0..], first as u32);
    wr32(&mut v[4..], used);
    wr32(&mut v[8..], if room == 0 { used } else { room });
    v[12] = u8::from(big);
    v
}

/// An index entry for the file with this record and $FILE_NAME.
fn name_entry(no: u64, name: &[u8]) -> Vec<u8> {
    let mut e = vec![0u8; 16];
    wr64(&mut e[0..], reference(no));
    let len = (16 + name.len()).next_multiple_of(8);
    wr16(&mut e[8..], len as u16);
    wr16(&mut e[10..], name.len() as u16);
    e.extend_from_slice(name);
    e.resize(len, 0);
    e
}

/// Sizes of records and index blocks, as the boot sector says them: clusters,
/// or if they are smaller than one, a power of two as a negative number.
fn clusters_or_shift(bytes: u64, unit: u32) -> i8 {
    let unit = u64::from(unit);
    if bytes >= unit {
        (bytes / unit) as i8
    } else {
        -(bytes.trailing_zeros() as i8)
    }
}

/// `now`: 100 ns units since 1601.
pub fn ntfs_plan(l: &Layout, label: &[u16], serial: u64, hidden: u64, now: u64) -> Plan {
    let p = places(l);
    let u = u64::from(l.unit);
    let at = |x: Place| x.0 * u;
    let whole = |x: Place, bytes: u64| There(vec![(Some(x.0), x.1)], bytes, bytes);
    let size = p.rec as usize;
    let rec = |no, name, attrs| Rec {
        unit: u,
        size,
        now,
        no,
        flags: 0,
        security: READ_ONLY,
        name,
        attrs,
    };
    let system = |name| Some((name, ROOT, HIDDEN));

    let mut plan = Plan::default();
    let label: Vec<u8> = label.iter().flat_map(|c| c.to_le_bytes()).collect();
    let info = [0, 0, 0, 0, 0, 0, 0, 0, 3, 1, 0, 0]; // version 3.1, clean
    let (sds, by_hash, by_id) = secure();
    let by_hash = index_root(l, 0, 0x12, &by_hash, false);
    let by_id = index_root(l, 0, 0x10, &by_id, false);
    let names = |e: &[Vec<u8>], big| index_root(l, 0x30, 1, e, big);
    let root = names(&[], true);

    // the files inside $Extend
    let view = |rule| index_root(l, 0, rule, &[], false);
    let (by_owner, by_quota, by_object, by_reparse) = (
        view(0x11),
        {
            // what is allowed to whoever has no limits of its own: everything
            let mut e = vec![0u8; 72];
            wr16(&mut e[0..], 20);
            wr16(&mut e[2..], 48);
            wr16(&mut e[8..], 72);
            wr16(&mut e[10..], 4);
            wr32(&mut e[16..], 1);
            wr32(&mut e[20..], 2);
            wr32(&mut e[24..], 1);
            wr64(&mut e[36..], now);
            wr64(&mut e[44..], u64::MAX);
            wr64(&mut e[52..], u64::MAX);
            index_root(l, 0, 0x10, &[e], false)
        },
        view(0x13),
        view(0x13),
    );
    let inside = |no, name, attrs| Rec {
        flags: 0x000C,
        security: READ_WRITE,
        ..rec(no, Some((name, EXTEND, HIDDEN | VIEW)), attrs)
    };
    let extended = [
        inside(
            24,
            "$Quota",
            vec![(0x90, "$O", Here(&by_owner)), (0x90, "$Q", Here(&by_quota))],
        ),
        inside(25, "$ObjId", vec![(0x90, "$O", Here(&by_object))]),
        inside(26, "$Reparse", vec![(0x90, "$R", Here(&by_reparse))]),
    ];
    // sorted as the index has to be
    let entries: Vec<Vec<u8>> = [1, 0, 2]
        .iter()
        .map(|&i| name_entry(extended[i].no, &extended[i].file_name().unwrap_or_default()))
        .collect();
    let extend = names(&entries, false);

    let mft_bytes = RECORDS * p.rec;
    let mut files = vec![
        rec(
            0,
            system("$MFT"),
            vec![
                (0x80, "", whole(p.mft, mft_bytes)),
                (0xB0, "", whole(p.mftbits, RECORDS / 8)),
            ],
        ),
        rec(
            1,
            system("$MFTMirr"),
            vec![(0x80, "", whole(p.mirr, p.mirr.1 * u))],
        ),
        rec(
            2,
            system("$LogFile"),
            vec![(0x80, "", whole(p.log, p.log_bytes))],
        ),
        Rec {
            security: READ_WRITE,
            ..rec(
                3,
                system("$Volume"),
                vec![
                    (0x60, "", Here(&label)),
                    (0x70, "", Here(&info)),
                    (0x80, "", Here(&[])),
                ],
            )
        },
        rec(
            4,
            system("$AttrDef"),
            vec![(0x80, "", whole(p.attrdef, ATTRDEF_BYTES as u64))],
        ),
        Rec {
            flags: 2,
            security: FOR_EVERYONE,
            ..rec(
                ROOT,
                Some((".", ROOT, HIDDEN | FOLDER)),
                vec![
                    (0x90, "$I30", Here(&root)),
                    (0xA0, "$I30", whole(p.root, INDEX)),
                    (0xB0, "$I30", Here(&[1, 0, 0, 0, 0, 0, 0, 0])),
                ],
            )
        },
        rec(
            6,
            system("$Bitmap"),
            vec![(0x80, "", whole(p.bitmap, bitmap_bytes(l)))],
        ),
        rec(7, system("$Boot"), vec![(0x80, "", whole(p.boot, BOOT))]),
        rec(
            8,
            system("$BadClus"),
            vec![
                (0x80, "", Here(&[])),
                (
                    0x80,
                    "$Bad",
                    There(vec![(None, l.clusters)], l.clusters * u, 0),
                ),
            ],
        ),
        Rec {
            flags: 8,
            security: READ_WRITE,
            ..rec(
                9,
                Some(("$Secure", ROOT, HIDDEN | VIEW)),
                vec![
                    (0x80, "$SDS", whole(p.sds, SDS_COPY + sds.len() as u64)),
                    (0x90, "$SDH", Here(&by_hash)),
                    (0x90, "$SII", Here(&by_id)),
                ],
            )
        },
        rec(
            10,
            system("$UpCase"),
            vec![(0x80, "", whole(p.upcase, TABLE))],
        ),
        Rec {
            flags: 2,
            security: READ_WRITE,
            ..rec(
                EXTEND,
                Some(("$Extend", ROOT, HIDDEN | FOLDER)),
                vec![(0x90, "$I30", Here(&extend))],
            )
        },
    ];
    let mut listed: Vec<(String, Vec<u8>)> = files
        .iter()
        .filter_map(|f| {
            let n = f.name?.0;
            Some((n.to_uppercase(), name_entry(f.no, &f.file_name()?)))
        })
        .collect();
    listed.sort();
    // kept by the system for itself
    let permissions = descriptor(PERMISSIONS[1]);
    files.extend((12..16).map(|no| {
        let attrs = vec![(0x50, "", Here(&permissions[..])), (0x80, "", Here(&[]))];
        rec(no, None, attrs)
    }));
    files.extend(extended);

    let mut mft = Vec::new();
    let mut bits = [0u8; RECORDS as usize / 8];
    for no in 0..RECORDS {
        if let Some(f) = files.iter().find(|f| f.no == no) {
            bits[no as usize / 8] |= 1 << (no % 8);
            mft.extend_from_slice(&f.bytes());
        } else {
            let (mut r, at) = record_head(size, no, 0);
            record_end(&mut r, at);
            mft.extend_from_slice(&r);
        }
    }

    // the block with the names of the root folder
    let mut block = vec![0u8; 24];
    block[..4].copy_from_slice(b"INDX");
    wr16(&mut block[4..], 40);
    wr16(&mut block[6..], INDEX as u16 / 512 + 1);
    let entries: Vec<Vec<u8>> = listed.into_iter().map(|x| x.1).collect();
    block.extend_from_slice(&index_body(&entries, 40, false, INDEX as u32 - 24));
    block.resize(INDEX as usize, 0);
    protect(&mut block);

    let mut head = vec![0u8; HEAD_SECTORS * l.ss as usize];
    let b = &mut head[..l.ss as usize];
    b[..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    wr16(&mut b[11..], l.ss as u16);
    b[13] = (l.unit / l.ss) as u8;
    b[21] = 0xF8;
    wr16(&mut b[24..], 63);
    wr16(&mut b[26..], 255);
    wr32(&mut b[28..], u32::try_from(hidden).unwrap_or(0));
    wr32(&mut b[36..], 0x0080_0080);
    wr64(&mut b[40..], l.sectors - 1); // without the last one, its copy
    wr64(&mut b[48..], p.mft.0);
    wr64(&mut b[56..], p.mirr.0);
    b[64] = clusters_or_shift(p.rec, l.unit) as u8;
    b[68] = clusters_or_shift(INDEX, l.unit) as u8;
    wr64(&mut b[72..], serial);
    b[84..510].fill(0xF4); // not bootable: halt
    b[510] = 0x55;
    b[511] = 0xAA;
    let boot = b.to_vec();

    let ss = u64::from(l.ss);
    let first = head.len() as u64;
    plan.zero = vec![
        (first, at(p.mirr) - first),
        (at(p.attrdef), at(p.mft) - at(p.attrdef)),
    ];
    plan.ones = vec![(at(p.log), p.log.1 * u)];
    let mirror = (p.mirr.1 * u) as usize;
    let used = p.mft.0 + p.mft.1;
    let mut start = vec![0u8; used.div_ceil(8) as usize];
    let boot_clusters = p.boot.1;
    for c in (0..boot_clusters).chain(p.mirr.0..used) {
        start[c as usize / 8] |= 1 << (c % 8);
    }
    // the bits after the last cluster count as used
    let mut end = [0u8; 8];
    for c in l.clusters..bitmap_bytes(l) * 8 {
        let i = c as usize % 64;
        end[i / 8] |= 1 << (i % 8);
    }
    let last = bitmap_bytes(l) - 8;
    if start.len() as u64 > last {
        // a volume so small that both are in the same 8 bytes
        start.resize(bitmap_bytes(l) as usize, 0);
        for (i, x) in end.iter().enumerate() {
            start[last as usize + i] |= x;
        }
    } else {
        plan.data.push((at(p.bitmap) + last, end.to_vec()));
    }
    plan.data.extend([
        (at(p.mirr), mft[..mirror.min(mft.len())].to_vec()),
        (at(p.attrdef), attrdef()),
        (at(p.upcase), upcase()),
        (at(p.bitmap), start),
        (at(p.sds), sds.clone()),
        (at(p.sds) + SDS_COPY, sds),
        (at(p.root), block),
        (at(p.mftbits), bits.to_vec()),
        (at(p.mft), mft),
        ((l.sectors - 1) * ss, boot),
    ]);
    plan.first = head;
    plan
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::format::{layout, tests::image_of, Kind};

    /// A file for `volume`: its name and its streams.
    pub struct TestFile {
        pub name: &'static str,
        pub streams: Vec<(&'static str, Vec<Run>)>,
    }

    /// What cluster `lcn` has in the volumes of the tests.
    pub fn content(lcn: u64, unit: u32) -> Vec<u8> {
        (0..unit).map(|i| (lcn * 7 + u64::from(i)) as u8).collect()
    }

    /// The bytes of a formatted volume with these files, from record 32 on, in
    /// its root folder. They are not in the folder's index, which the engine
    /// does not read.
    pub fn volume(bytes: u64, ss: u32, unit: u32, files: &[TestFile]) -> Vec<u8> {
        let l = layout(Kind::Ntfs, bytes, ss, unit).unwrap();
        let mut img = image_of(&ntfs_plan(&l, &[], 1, 0, 1), bytes);
        let p = places(&l);
        let u = u64::from(unit);
        let at = |x: Place| (x.0 * u) as usize;
        for (no, f) in (32..).zip(files) {
            let r = Rec {
                unit: u,
                size: p.rec as usize,
                now: 1,
                no,
                flags: 0,
                security: FOR_EVERYONE,
                name: Some((f.name, ROOT, 0)),
                attrs: f
                    .streams
                    .iter()
                    .map(|(name, runs)| {
                        let n = clusters(runs) * u;
                        (0x80, *name, There(runs.clone(), n - 1, n - 1))
                    })
                    .collect(),
            };
            let mut b = r.bytes();
            for (_, runs) in &f.streams {
                for c in runs.iter().filter_map(|r| Some(r.0?..r.0? + r.1)).flatten() {
                    img[at((c, 1))..at((c + 1, 1))].copy_from_slice(&content(c, unit));
                    img[at(p.bitmap) + c as usize / 8] |= 1 << (c % 8);
                }
                if runs.iter().any(|r| r.0.is_none()) {
                    crate::ntfs::tests::mark_sparse(&mut b);
                }
            }
            img[at(p.mftbits) + no as usize / 8] |= 1 << (no % 8);
            let o = at(p.mft) + no as usize * r.size;
            img[o..o + r.size].copy_from_slice(&b);
        }
        img
    }

    // Windows finds a descriptor by this hash. Taken from a volume that
    // Windows formatted: its first one has the same permissions.
    #[test]
    fn the_descriptors_of_the_system_files_are_those_of_windows() {
        let d = descriptor(PERMISSIONS[0]);
        assert_eq!(d.len(), 100);
        assert_eq!(descriptor_hash(&d), 0x32FE_C6CB);
    }

    // Names are looked up with this table: with another one, Windows would
    // not find files that exist, and chkdsk would rewrite it. The sum is that
    // of $UpCase in a volume that Windows formatted.
    #[test]
    fn the_up_case_table_is_that_of_windows() {
        assert_eq!(crate::util::crc32_update(0, &upcase()), 0xCEE8_CFFA);
    }

    #[test]
    fn records_fit_in_their_size() {
        for (bytes, ss, unit) in [
            (8 << 20, 512, 1 << 10),
            (1 << 40, 512, 4 << 10),
            (16 << 40, 512, 64 << 10),
            (1 << 40, 4096, 4 << 10),
        ] {
            let l = layout(Kind::Ntfs, bytes, ss, unit).unwrap();
            let p = ntfs_plan(&l, &[0x41; 32], 1, 0, 1);
            // the places do not overlap and end inside the volume
            let mut all: Vec<(u64, u64)> = p.zero.iter().chain(&p.ones).copied().collect();
            all.sort_unstable();
            assert!(all.windows(2).all(|w| w[0].0 + w[0].1 <= w[1].0));
            assert!(p.data.iter().all(|(o, b)| o + b.len() as u64 <= bytes));
        }
    }
}
