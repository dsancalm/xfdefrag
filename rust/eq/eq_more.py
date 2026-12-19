#!/usr/bin/env python3
"""rust/eq/eq_more.py: the wider 1:1 bench (U7), beside eq.py.

eq.py runs the scenarios of the v1.3 bench on ten nearly full images. This
script covers what those images cannot reach: the journal's copy on the
drive (XFDEFRAG.JNL), recovery in every situation, dirty volumes, options,
the test hooks of ADR-008, partition tables (also 4096-byte sectors and a
loop device), --fd, stopping, copy in its corners, damaged volumes, list,
and random images. Same rules as eq.py (ADR-004): per step the exit code,
the events (without "progress" and the time fields) and the SHA-256 of the
image after the step; after a stop, the image too.

    eq_more.py BIN_A BIN_B [--family F[,F...]] [--only SUBSTR] [--random N]
                           [--quick] [--dir DIR] [--keep] [--jobs N] [--list]

Families: jnl dirty opts hooks part fd stop copy damage list rand.
--random N: N random images per FAT type and cluster size in "rand"
(default 1). --quick: fewer cut points and images. --jobs: cases run in
parallel (default: number of CPUs). --list: print the case names only.

Images are built once into DIR/cache (from mkimg.py, with the changes each
family needs: free space kept in one piece, 4096-byte sectors, a small FAT
root, partition tables, damage); cut counts of the reference are cached in
DIR/cache/writes.json. Exit code 0 when every case is equal.

FAT12 and FAT16 (ADR-016): since v1.5 BIN_B refuses them. In a case whose
image holds one (at its start or in a partition), a step of BIN_B may
differ from BIN_A's only by being that refusal: exit code 1, one "old_fat"
error and "done", the image as the step found it. Where the image starts
with one, every step in which BIN_A reported such a volume ("info") must
be refused. Such a case is reported "old".
"""
import concurrent.futures
import difflib
import fcntl
import hashlib
import json
import os
import random
import shutil
import struct
import subprocess
import sys
import termios
import threading
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import eq  # noqa: E402  (also puts tests/ on sys.path)
import fsinspect  # noqa: E402
import mkimg  # noqa: E402

F_SETPIPE_SZ = 1031
BLOCK_SIZES = (4096, 8192, 16384, 32768)

# ------------------------------------------------------------------ images


def fat_kind(b):
    """vol_probe in Python: "fat12", "fat16", "fat32", "exfat" or None;
    as old_fat_refused, a FAT32 layout is never FAT12/16."""
    if len(b) < 512:
        return None
    if b[3:11] == b"EXFAT   ":
        return "exfat"
    if b[510:512] != b"\x55\xaa" or b[0] not in (0xEB, 0xE9):
        return None
    bps, spc, rsvd, nf, rootent, tot16, fat16 = struct.unpack_from("<HBHBHHxH", b, 11)
    tot = tot16 or struct.unpack_from("<I", b, 32)[0]
    fatsz = fat16 or struct.unpack_from("<I", b, 36)[0]
    if bps not in (512, 1024, 2048, 4096) or not spc or spc & (spc - 1) or not rsvd or not nf:
        return None
    if not tot or not fatsz:
        return None
    first = rsvd + nf * fatsz + (rootent * 32 + bps - 1) // bps
    if first >= tot:
        return None
    ncl = (tot - first) // spc
    if not rootent and not fat16:
        return "fat32"  # laid out as FAT32: not an old FAT, even when too small
    return "fat12" if ncl < 4085 else "fat16" if ncl < 65525 else "fat32"


def old_fat(path):
    """(at the start, anywhere): does the image hold a FAT12/16 volume at its
    start, or at the start of an MBR or GPT partition (512- or 4096-byte
    sectors)?"""
    if not path or not os.path.isfile(path):
        return False, False
    size = os.path.getsize(path)
    with open(path, "rb") as f:
        def at(off):
            if off >= size:  # a damaged table's LBAs can point anywhere
                return False
            f.seek(off)
            return fat_kind(f.read(4096)) in eq.OLD_FAT
        f.seek(0)
        head = f.read(8192)
        start = at(0)
        offs = []
        if head[510:512] == b"\x55\xaa":
            for k in range(4):
                lba = struct.unpack_from("<I", head, 446 + 16 * k + 8)[0]
                offs += [lba * 512, lba * 4096]
        for lb in (512, 4096):
            if head[lb:lb + 8] == b"EFI PART":
                lba, n, sz = struct.unpack_from("<QII", head, lb + 72)
                if lba * lb >= size or not sz:
                    continue
                f.seek(lba * lb)
                arr = f.read(min(n, 128) * sz)
                for k in range(len(arr) // sz):
                    offs.append(struct.unpack_from("<Q", arr, k * sz + 32)[0] * lb)
        return start, start or any(at(o) for o in offs if o)


def is_refusal(step):
    return eq.is_refusal(step) and step["before"] == step["image"]


def refused_old(s, t):
    """B's step t refused an old FAT, and A's step s did not work on a
    FAT32 or exFAT volume (else a wrong partition would pass as "old")."""
    return is_refusal(t) and not any(
        e.get("event") == "info" and e.get("fs") in ("FAT32", "exFAT") for e in s["events"])


def same_after_refusal(s, t):
    """Equal, or equal but for the image: once B has refused a step that A
    carried out, the two images differ, and a later step that writes on
    neither of them must only say the same."""
    return s == t or (s["rc"] == t["rc"] and s["events"] == t["events"]
                      and s["before"] == s["image"] and t["before"] == t["image"])


def reports_old(step):
    return any(e.get("event") == "info" and e.get("fs") in ("FAT12", "FAT16")
               for e in step["events"])


class Img:
    """Builds and caches the base images."""

    def __init__(self, cache):
        self.cache = cache
        self.lock = threading.Lock()
        os.makedirs(cache, exist_ok=True)

    def path(self, name):
        return os.path.join(self.cache, name + ".img")

    def get(self, name, build):
        p = self.path(name)
        with self.lock:
            if not os.path.exists(p):
                tmp = p + ".tmp"
                build(tmp)
                os.rename(tmp, p)
        return p

    def mk(self, fs, mb, spc, seed, fill, low=None, ss=512, rootent=None, onefat=False):
        """mkimg.py's image; low: fragments only in the first part of the free
        space (so that one large free run is left for the journal's copy);
        ss: sector size; rootent: FAT12/16 root entries; onefat: FAT32
        with mirroring off (only FAT 1 active)."""
        name = "%s_%d_%d_%d_%s" % (fs, mb, spc, seed, fill)
        if low:
            name += "_low%s" % low
        if ss != 512:
            name += "_ss%d" % ss
        if rootent:
            name += "_root%d" % rootent
        if onefat:
            name += "_onefat"
        if not (low or ss != 512 or rootent or onefat):
            return eq.image(self.cache, (fs, mb, spc, seed, fill))

        def build(tmp):
            orig_sh, orig_scatter = mkimg.sh, mkimg.scatter

            def sh(*cmd, **kw):
                cmd = list(cmd)
                if cmd[0] == "mkfs.vfat":
                    if ss != 512:
                        cmd[1:1] = ["-S", str(ss)]
                    if rootent:
                        cmd[1:1] = ["-r", str(rootent)]
                    if onefat:
                        cmd[1:1] = ["-f", "2"]
                if cmd[0] == "mkfs.exfat" and ss != 512:
                    dev = subprocess.run(["losetup", "-b", str(ss), "--show", "-f", cmd[-1]],
                                         check=True, stdout=subprocess.PIPE).stdout.decode().strip()
                    try:
                        return orig_sh(*(cmd[:-1] + [dev]), **kw)
                    finally:
                        subprocess.run(["losetup", "-d", dev])
                return orig_sh(*cmd, **kw)

            def scatter(rnd, need, free_sorted, free_set, maxrun):
                lim = free_sorted[int(len(free_sorted) * low)]
                part = [c for c in free_sorted if c < lim]
                if sum(c in free_set for c in part) < need:  # too full: anywhere
                    part = free_sorted
                return orig_scatter(rnd, need, part, free_set, maxrun)
            mkimg.sh = sh
            if low:
                mkimg.scatter = scatter
            try:
                rnd = random.Random(seed)
                if fs == "exfat":
                    mkimg.build_exfat(tmp, mb, spc, rnd, fill)
                else:
                    mkimg.build_fat(tmp, fs, mb, spc, rnd, fill)
            finally:
                mkimg.sh, mkimg.scatter = orig_sh, orig_scatter
            if onefat:
                with open(tmp, "r+b") as f:
                    f.seek(40)
                    f.write(struct.pack("<H", 0x80))  # mirroring off, FAT 0 active
        return self.get(name, build)

    def empty(self, fs, mb, spc, extra=()):
        name = "empty_%s_%d_%d%s" % (fs, mb, spc, "".join(extra).replace("-", "_"))

        def build(tmp):
            with open(tmp, "wb") as f:
                f.truncate(mb << 20)
            if fs == "exfat":
                run(["mkfs.exfat", "-c", str(spc * 512), "-L", "EMPTY", *extra, tmp])
            else:
                run(["mkfs.vfat", "-F", fs[3:], "-s", str(spc), "-i", "1234ABCD", "-n", "EMPTY",
                     *extra, tmp])
        return self.get(name, build)

    def derived(self, name, base, edit):
        """A copy of image 'base' changed by edit(path)."""
        def build(tmp):
            shutil.copyfile(base, tmp)
            edit(tmp)
        return self.get(name, build)


def run(cmd, **kw):
    return subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                          env=dict(os.environ, MTOOLS_SKIP_CHECK="1"), **kw)


# ------------------------------------------------------------------ image facts and edits

def fsx(path, offset=0):
    return fsinspect.FS(path, offset)


def coff(fs, c):
    return fs.heap + (c - 2) * fs.cs


def dirty_flags(fs):
    """(offset, bit, set_means_dirty) of every dirty mark (as run_tests.py)."""
    if fs.kind == "exfat":
        return [(106, 2, True)]
    if fs.kind == "fat12":
        return [(37, 1, True)]
    out = [(65 if fs.kind == "fat32" else 37, 1, True)]
    for k in range(fs.nf):
        base = (fs.rsvd + k * fs.fatsz) * fs.ss
        out.append((base + 7, 0x08, False) if fs.kind == "fat32" else (base + 3, 0x80, False))
    return out


def set_dirty(path, on, which=None):
    fs = fsx(path)
    flags = dirty_flags(fs)
    if which is not None:
        flags = [flags[i] for i in which]
    with open(path, "r+b") as f:
        for off, bit, smd in flags:
            f.seek(off)
            b = f.read(1)[0]
            f.seek(off)
            f.write(bytes([b | bit if on == smd else b & ~bit & 0xFF]))


def patch(path, off, data):
    with open(path, "r+b") as f:
        f.seek(off)
        f.write(data)


def read(path, off, n):
    with open(path, "rb") as f:
        f.seek(off)
        return f.read(n)


def drive_copy(path):
    """(offset, size) of a live XFDEFRAG.JNL in the root folder, else None."""
    fs = fsx(path)
    if fs.kind == "fat12":
        return None
    root = fs.read(fs.root_off, fs.root_len) if fs.kind == "fat16" else fs.data(fs.chain(fs.root))
    o = 0
    while o + 32 <= len(root):
        e = root[o:o + 32]
        if e[0] == 0:
            break
        if fs.kind == "exfat":
            step = 32
            if e[0] == 0x85:
                step = 32 * (1 + e[1])
                s = root[o + 32:o + 64]
                n = root[o + 66:o + 90].decode("utf-16-le", "replace").upper()
                if e[1] >= 2 and s[3] == 12 and n == "XFDEFRAG.JNL":
                    fc, size = struct.unpack_from("<IQ", s, 20)
                    if fc and read(path, coff(fs, fc), 8) == b"TDFRAGJ1":
                        return coff(fs, fc), size
            o += step
        else:
            if e[0] != 0xE5 and e[11] & 0x3F != 0x0F and e[:11] == b"XFDEFRAGJNL":
                fc = struct.unpack_from("<H", e, 26)[0]
                if fs.kind == "fat32":
                    fc |= struct.unpack_from("<H", e, 20)[0] << 16
                if fc and read(path, coff(fs, fc), 8) == b"TDFRAGJ1":
                    return coff(fs, fc), struct.unpack_from("<I", e, 28)[0]
            o += 32
    return None


def fat_set(path, fs, c, val):
    """Set FAT entry c in every FAT copy (FAT12/16/32)."""
    with open(path, "r+b") as f:
        for k in range(fs.nf):
            base = (fs.rsvd + k * fs.fatsz) * fs.ss
            if fs.kind == "fat32":
                f.seek(base + 4 * c)
                old = struct.unpack("<I", f.read(4))[0]
                f.seek(base + 4 * c)
                f.write(struct.pack("<I", (old & 0xF0000000) | val))
            elif fs.kind == "fat16":
                f.seek(base + 2 * c)
                f.write(struct.pack("<H", val))
            else:
                o = base + c + c // 2
                f.seek(o)
                v = struct.unpack("<H", f.read(2))[0]
                v = (v & 0x000F) | (val << 4) if c & 1 else (v & 0xF000) | val
                f.seek(o)
                f.write(struct.pack("<H", v))


def exfat_fat_set(path, fs, c, val):
    patch(path, fs.fat_off * fs.ss + 4 * c, struct.pack("<I", val))


def eoc(fs):
    return {"fat32": 0x0FFFFFFF, "fat16": 0xFFFF, "fat12": 0xFFF, "exfat": 0xFFFFFFFF}[fs.kind]


def entry_off(fs, p):
    """Byte offset of the short entry (FAT) of path p (fs.files() first)."""
    dircl, i = fs.where[p]
    return fs.root_off + i if dircl is None else coff(fs, dircl[i // fs.cs]) + i % fs.cs


def exfat_sets(fs):
    """[(path, offset of the 0x85 entry, set bytes)] of every file (exFAT)."""
    out = []

    def walk(cl, path):
        d = fs.data(cl)
        i = 0
        while i + 32 <= len(d):
            if d[i] == 0:
                break
            if d[i] != 0x85:
                i += 32
                continue
            n = 32 * (d[i + 1] + 1)
            ent = d[i:i + n]
            nlen = ent[35]
            name = b"".join(ent[64 + 32 * k + 2:64 + 32 * k + 32]
                            for k in range((nlen + 14) // 15))[:nlen * 2].decode("utf-16-le")
            off = coff(fs, cl[i // fs.cs]) + i % fs.cs
            out.append((path + "/" + name, off, bytes(ent)))
            if struct.unpack_from("<H", ent, 4)[0] & 0x10:
                fc, dlen = struct.unpack_from("<IQ", ent, 52)
                k = (dlen + fs.cs - 1) // fs.cs
                sub = list(range(fc, fc + k)) if ent[33] & 2 else fs.chain(fc, k)
                walk(sub, path + "/" + name)
            i += n
    walk(fs.chain(fs.root), "")
    return out


def exfat_write_set(path, off, ent):
    ent = bytearray(ent)
    struct.pack_into("<H", ent, 2, fsinspect.FS.checksum(ent))
    patch(path, off, bytes(ent))


def exfat_root_entry(fs, typ):
    root = fs.data(fs.chain(fs.root))
    i = next(i for i in range(0, len(root), 32) if root[i] == typ)
    return root[i:i + 32]


def fragmented(fs):
    return [e for e in fs.files() if not e[1] and len(fsinspect.extents(e[3])) > 1]


def free_clusters(path):
    fs = fsx(path)
    if fs.kind == "exfat":
        bm = exfat_root_entry(fs, 0x81)
        bits = read(path, coff(fs, struct.unpack_from("<I", bm, 20)[0]), (fs.ncl + 7) // 8)
        return [c for c in range(2, fs.ncl + 2) if not bits[(c - 2) // 8] >> ((c - 2) % 8) & 1]
    return [c for c in range(2, fs.ncl + 2) if fs.fat_next(c) == 0]


# ------------------------------------------------------------------ cases


class Step:
    def __init__(self, args, env=None, pre=(), stdin="pipe", fds=()):
        self.args, self.env, self.pre = list(args), dict(env or {}), list(pre)
        self.stdin, self.fds = stdin, list(fds)


class Case:
    def __init__(self, family, name, base, steps):
        self.family, self.name, self.base = family, name, base
        self.steps = steps


def S(*args, **kw):
    return Step(args, **kw)


def CUT(n, torn=False):
    e = {"XFDEFRAG_CRASH_AFTER": str(n)}
    if torn:
        e["XFDEFRAG_CRASH_TORN"] = "1"
    return e


# hooks: f(ctx); ctx has d, img, state, base, subst, cleanup


def h_rm_state(ctx):
    shutil.rmtree(ctx["state"])
    os.makedirs(ctx["state"])


def h_mark_clean(ctx):
    set_dirty(ctx["img"], False)


def h_stash_state(name):
    def h(ctx):
        dst = os.path.join(ctx["d"], name)
        shutil.rmtree(dst, ignore_errors=True)
        shutil.copytree(ctx["state"], dst)
    return h


def h_take_state(name):
    """Replace the state folder's journals by the stashed ones, renamed to the
    current journal's name if there is one (another run of the same volume)."""
    def h(ctx):
        src = os.path.join(ctx["d"], name)
        cur = sorted(os.listdir(ctx["state"]))
        old = sorted(os.listdir(src))
        h_rm_state(ctx)
        for k, x in enumerate(old):
            shutil.copyfile(os.path.join(src, x),
                            os.path.join(ctx["state"], cur[k] if k < len(cur) else x))
    return h


def h_restore_image(ctx):
    shutil.copyfile(ctx["base"], ctx["img"])


def h_drive(edit):
    """edit(bytearray header 0..64) of the drive's live journal copy; the CRC
    at 60 is kept wrong unless edit returns True (then recomputed)."""
    def h(ctx):
        dc = drive_copy(ctx["img"])
        if dc is None:
            return
        hd = bytearray(read(ctx["img"], dc[0], 64))
        if edit(hd):
            struct.pack_into("<I", hd, 60, zlib.crc32(bytes(hd[:60])) & 0xFFFFFFFF)
        patch(ctx["img"], dc[0], bytes(hd))
    return h


def e_zero_crc(hd):
    hd[60:64] = bytes(4)


def e_incomplete(hd):
    struct.pack_into("<I", hd, 40, struct.unpack_from("<I", hd, 40)[0] | 1)
    return True


def h_drive_body(ctx):
    """Flip a byte past the header of the drive's copy (a record)."""
    dc = drive_copy(ctx["img"])
    if dc is None:
        return
    b = read(ctx["img"], dc[0] + 600, 1)[0]
    patch(ctx["img"], dc[0] + 600, bytes([b ^ 0x5A]))


def h_losetup(block=512, part=False, key="LOOP"):
    def h(ctx):
        cmd = ["losetup", "-b", str(block), "--show", "-f"] + (["-P"] if part else []) + [ctx["img"]]
        dev = subprocess.run(cmd, check=True, stdout=subprocess.PIPE).stdout.decode().strip()
        ctx["vars"][key] = dev
        ctx["subst"].insert(0, (dev, "<" + key + ">"))
        ctx["cleanup"].append(lambda: subprocess.run(["losetup", "-d", dev]))
        # list reads labels that udev finds in the new devices: wait for it,
        # or the first run may see a label the second one sees (CI)
        if shutil.which("udevadm"):
            subprocess.run(["udevadm", "settle", "--timeout=10"])
    return h


def h_fakemount(key="LOOP"):
    """A mount whose source is the loop device {key}: tmpfs, since the
    kernel here may have no vfat, but /proc/self/mounts names the device,
    and that is what the engine reads to refuse a mounted volume."""
    def h(ctx):
        mnt = os.path.join(ctx["d"], "mnt")
        os.makedirs(mnt, exist_ok=True)
        subprocess.run(["mount", "-t", "tmpfs", ctx["vars"][key], mnt], check=True)
        ctx["cleanup"].insert(0, lambda: subprocess.run(["umount", mnt]))
    return h


# ---- family jnl: room for XFDEFRAG.JNL, cuts and every kind of recovery

JNL_IMAGES = [("exfat", 32, 1, 21, 0.05), ("exfat", 32, 8, 22, 0.12), ("fat16", 32, 1, 23, 0.05),
              ("fat32", 64, 1, 24, 0.03), ("fat32", 64, 2, 25, 0.05), ("fat12", 2, 1, 26, 0.3)]


class Writes:
    """How many writes a run of the reference makes (cut points), cached."""

    def __init__(self, ref, cache):
        self.ref, self.path = ref, os.path.join(cache, "writes.json")
        self.lock = threading.Lock()
        self.db = {}
        if os.path.exists(self.path):
            with open(self.path) as f:
                self.db = json.load(f)
        self.tmp = os.path.join(cache, "writes.tmp")

    def count(self, base, args):
        key = "%s|%s|%s" % (os.path.basename(base), " ".join(args), os.path.getsize(self.ref))
        with self.lock:
            if key in self.db:
                return self.db[key]
            n = self._count(base, args)
            self.db[key] = n
            with open(self.path + ".new", "w") as f:  # a run killed here keeps the old file
                json.dump(self.db, f, indent=0, sort_keys=True)
            os.replace(self.path + ".new", self.path)
            return n

    def _count(self, base, args):
        d = self.tmp

        def rc(n):
            shutil.rmtree(d, ignore_errors=True)
            os.makedirs(d + "/st")
            shutil.copyfile(base, d + "/a.img")
            env = dict(os.environ, XFDEFRAG_STATE_DIR=d + "/st", XFDEFRAG_CRASH_AFTER=str(n))
            a = []
            for x in args:
                x = x.replace("{IMG}", d + "/a.img")
                for k, v in SRCS.items():
                    x = x.replace("{%s}" % k.upper(), v)
                a.append(x)
            p = subprocess.Popen([self.ref, "--json"] + a, stdin=subprocess.PIPE,
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
            r = p.wait()
            p.stdin.close()
            return r
        lo, hi = 0, 1
        while rc(hi) == 99:
            lo, hi = hi, hi * 2
        while lo + 1 < hi:
            m = (lo + hi) // 2
            if rc(m) == 99:
                lo = m
            else:
                hi = m
        shutil.rmtree(d, ignore_errors=True)
        return lo


def cut_points(w, quick, seed):
    """1..8, then points spread to the last write, and the last three."""
    if w <= 0:
        return []
    pts = set(range(1, min(w, 8) + 1)) | {max(1, w - 2), max(1, w - 1), w}
    rnd = random.Random(seed)
    k = 8 if quick else 24
    for i in range(k):
        pts.add(max(1, min(w, int(w ** ((i + 1) / k)))))
        pts.add(rnd.randint(1, w))
    return sorted(pts)


def fam_jnl(ctx):
    imgs = JNL_IMAGES[::2] if ctx.quick else JNL_IMAGES
    for spec in imgs:
        base = ctx.img.mk(*spec, low=0.3)
        tag = "%s_%d_%d_%d" % spec[:4]
        yield Case("jnl", tag + "__defrag", base, [S("defrag", "-y", "{IMG}"), S("check", "{IMG}")])
        yield Case("jnl", tag + "__consolidate", base, [S("defrag", "-y", "-c", "{IMG}")])
        yield Case("jnl", tag + "__noverify", base, [S("defrag", "-y", "-c", "--no-verify", "{IMG}")])
        yield Case("jnl", tag + "__again", base, [S("defrag", "-y", "{IMG}"),
                                                    S("defrag", "-y", "-c", "{IMG}"),
                                                    S("defrag", "-y", "-c", "{IMG}")])
        yield Case("jnl", tag + "__jdir", base, [S("defrag", "-y", "--journal-dir", "{D}/jd", "{IMG}",
                                                   env=CUT(40)),
                                                 S("check", "--journal-dir", "{D}/jd", "{IMG}"),
                                                 S("recover", "-y", "--journal-dir", "{D}/jd", "{IMG}")])
        args = ["defrag", "-y", "-c", "{IMG}"]
        w = ctx.writes.count(base, args)
        pts = cut_points(w, ctx.quick, spec[3])
        many = pts[::3] if ctx.quick else pts[::2]
        for i, n in enumerate(pts):
            torn = i % 2 == 1
            cut = S(*args, env=CUT(n, torn))
            nm = "%s__cut%d%s" % (tag, n, "t" if torn else "")
            yield Case("jnl", nm, base, [cut, S("check", "{IMG}"), S("recover", "-y", "{IMG}"),
                                         S("check", "{IMG}")])
            if n not in many:
                continue
            yield Case("jnl", nm + "_nohost", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state]), S("recover", "-y", "{IMG}"),
                        S("check", "{IMG}")])
            yield Case("jnl", nm + "_clean", base,
                       [cut, S("check", "{IMG}", pre=[h_mark_clean]), S("recover", "-y", "{IMG}"),
                        S("check", "{IMG}")])
            yield Case("jnl", nm + "_nohost_clean", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state, h_mark_clean]),
                        S("recover", "-y", "{IMG}")])
            yield Case("jnl", nm + "_badcrc", base,
                       [cut, S("check", "{IMG}", pre=[h_drive(e_zero_crc)]),
                        S("recover", "-y", "{IMG}"), S("check", "{IMG}")])
            yield Case("jnl", nm + "_badcrc_nohost", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state, h_drive(e_zero_crc)]),
                        S("recover", "-y", "{IMG}")])
            yield Case("jnl", nm + "_badbody_nohost", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state, h_drive_body]),
                        S("recover", "-y", "{IMG}")])
            yield Case("jnl", nm + "_incomplete", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state, h_drive(e_incomplete)]),
                        S("recover", "-y", "{IMG}")])
            yield Case("jnl", nm + "_incomplete_clean", base,
                       [cut, S("check", "{IMG}", pre=[h_rm_state, h_drive(e_incomplete),
                                                      h_mark_clean]),
                        S("recover", "-y", "{IMG}")])
            m = pts[(i + len(pts) // 2) % len(pts)]
            yield Case("jnl", nm + "_stale%d" % m, base,
                       [S(*args, env=CUT(m)),
                        S(*args, env=CUT(n, torn),
                          pre=[h_stash_state("stale"), h_restore_image, h_rm_state]),
                        S("check", "{IMG}", pre=[h_take_state("stale")]),
                        S("recover", "-y", "{IMG}"), S("check", "{IMG}")])
            for k in (1, 2, 4):
                yield Case("jnl", nm + "_reccut%d" % k, base,
                           [cut, S("recover", "-y", "{IMG}", env=CUT(k, k == 2)),
                            S("check", "{IMG}"), S("recover", "-y", "{IMG}"), S("check", "{IMG}")])
            yield Case("jnl", nm + "_clean_reccut", base,
                       [cut, S("recover", "-y", "{IMG}", env=CUT(1), pre=[h_mark_clean]),
                        S("recover", "-y", "{IMG}")])
            yield Case("jnl", nm + "_then_copy", base,
                       [cut, S("copy", "{SRC}", "{IMG}:/AFTER.BIN"), S("recover", "-y", "{IMG}"),
                        S("copy", "{SRC}", "{IMG}:/AFTER.BIN"), S("defrag", "-y", "{IMG}")])


# ---- family dirty

def no_ext_sig(path):
    patch(path, 38, b"\0")  # FAT12/16: no extended boot signature


def fam_dirty(ctx):
    specs = [("fat12", 2, 1, 1, 0.6), ("fat16", 16, 1, 3, 0.7), ("fat32", 64, 1, 5, 0.6),
             ("exfat", 16, 1, 7, 0.7)]
    if not ctx.quick:
        specs += [("fat16", 32, 1, 23, 0.05, 0.3), ("exfat", 32, 1, 21, 0.05, 0.3),
                  ("fat32", 64, 1, 24, 0.03, 0.3)]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5] if len(spec) > 5 else None)
        tag = "%s_%d_%d_%d" % spec[:4]
        fs = spec[0]

        def dirty(which=None):
            return lambda c: set_dirty(c["img"], True, which)
        steps = [S("check", "{IMG}", pre=[dirty()]), S("defrag", "-y", "{IMG}"),
                 S("defrag", "-n", "{IMG}"), S("copy", "{SRC}", "{IMG}:/D.BIN"),
                 S("recover", "-y", "{IMG}"), S("defrag", "-y", "-c", "--force", "{IMG}"),
                 S("check", "{IMG}"), S("copy", "--force", "{SRC}", "{IMG}:/D.BIN"),
                 S("check", "{IMG}")]
        yield Case("dirty", tag + "__all", base, steps)
        yield Case("dirty", tag + "__forcecut", base,
                   [S("defrag", "-y", "--force", "{IMG}", env=CUT(30), pre=[dirty()]),
                    S("check", "{IMG}"), S("recover", "-y", "{IMG}"), S("check", "{IMG}")])
        yield Case("dirty", tag + "__forcecut_nohost", base,
                   [S("defrag", "-y", "--force", "{IMG}", env=CUT(12, True), pre=[dirty()]),
                    S("recover", "-y", "{IMG}", pre=[h_rm_state]), S("check", "{IMG}")])
        if fs in ("fat16", "fat32"):
            yield Case("dirty", tag + "__bootonly", base,
                       [S("check", "{IMG}", pre=[dirty([0])]), S("defrag", "-y", "{IMG}"),
                        S("defrag", "-y", "--force", "{IMG}")])
            yield Case("dirty", tag + "__fat1only", base,
                       [S("check", "{IMG}", pre=[dirty([1])]), S("defrag", "-y", "{IMG}"),
                        S("defrag", "-y", "--force", "{IMG}")])
            yield Case("dirty", tag + "__fat2only", base,
                       [S("check", "{IMG}", pre=[dirty([2])]), S("defrag", "-y", "{IMG}")])
        if fs in ("fat12", "fat16"):
            ne = ctx.img.derived(tag + "_noext", base, no_ext_sig)
            yield Case("dirty", tag + "__noext", ne,
                       [S("check", "{IMG}"), S("defrag", "-y", "{IMG}"),
                        S("defrag", "-y", "--force", "{IMG}", env=CUT(9)),
                        S("check", "{IMG}"), S("recover", "-y", "{IMG}"),
                        S("defrag", "-y", "--force", "{IMG}"), S("copy", "{SRC}", "{IMG}:/N.BIN")])
    one = ctx.img.mk("fat32", 64, 1, 27, 0.4, onefat=True)
    yield Case("dirty", "fat32_onefat__defrag", one,
               [S("check", "{IMG}"), S("defrag", "-y", "-c", "{IMG}"),
                S("copy", "{SRC}", "{IMG}:/O.BIN")])
    yield Case("dirty", "fat32_onefat__cut", one,
               [S("defrag", "-y", "{IMG}", env=CUT(25, True)), S("check", "{IMG}"),
                S("recover", "-y", "{IMG}")])
    yield Case("dirty", "fat32_onefat__dirty", one,
               [S("check", "{IMG}", pre=[lambda c: set_dirty(c["img"], True)]),
                S("defrag", "-y", "--force", "{IMG}")])


# ---- family opts

def fam_opts(ctx):
    specs = [("fat12", 2, 1, 1, 0.6, None), ("fat16", 16, 1, 3, 0.7, None),
             ("exfat", 16, 1, 7, 0.7, None), ("fat32", 64, 1, 24, 0.03, 0.3),
             ("exfat", 32, 1, 21, 0.05, 0.3)]
    if ctx.quick:
        specs = specs[1:3]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        fs = fsx(base)
        ents = fs.files()
        frag = [e[0] for e in fragmented(fs)]
        dirs = [e[0] for e in ents if e[1]]
        files = [e[0] for e in ents if not e[1]]
        contig = [e[0] for e in ents if not e[1] and len(fsinspect.extents(e[3])) == 1]
        empty = [e[0] for e in ents if not e[1] and not e[3]]
        rnd = random.Random(spec[3] + 100)
        cases = {
            "keepchains": ["defrag", "-y", "--keep-chains", "{IMG}"],
            "keepchains_c": ["defrag", "-y", "-c", "--keep-chains", "{IMG}"],
            "noverify_c": ["defrag", "-y", "-c", "--no-verify", "{IMG}"],
            "dry_vv": ["defrag", "-n", "-c", "-vv", "{IMG}"],
            "quiet": ["defrag", "-y", "-q", "{IMG}"],
            "verbose_check": ["check", "-v", "--map", "{IMG}"],
            "analyze": ["analyze", "{IMG}"],
            "status": ["status", "{IMG}"],
            "run": ["run", "-y", "{IMG}"],
            "noremount": ["defrag", "-y", "--no-remount", "{IMG}"],
            "map_nomap": ["check", "--map", "--no-map", "{IMG}"],
            "f_root": ["defrag", "-y", "{IMG}", "-f", "/"],
            "f_missing": ["defrag", "-y", "{IMG}", "-f", "/nope.bin"],
            "check_f_missing": ["check", "{IMG}", "-f", "/nope.bin", "-f", "/Docs/none"],
            "f_slash": ["defrag", "-y", "{IMG}", "-f", "/Docs/"],
            "f_rel": ["defrag", "-y", "{IMG}", "-f", "Docs"],
            "f_dotdot": ["defrag", "-y", "{IMG}", "-f", "/Docs/../music"],
            "f_double": ["defrag", "-y", "{IMG}", "-f", "//Docs//Sub Folder"],
            "f_empty_arg": ["defrag", "-y", "{IMG}", "-f", ""],
            "copy_keepchains": ["copy", "--keep-chains", "{SRC}", "{IMG}:/K.BIN"],
            "copy_dry": ["copy", "-n", "{SRC}", "{IMG}:/K.BIN"],
            "copy_noverify": ["copy", "--no-verify", "{SRC}", "{IMG}:/K.BIN"],
        }
        if frag:
            f1, f2 = frag[0], frag[-1]
            cases.update({
                "f_two": ["defrag", "-y", "{IMG}", "-f", f1, "-f", f2],
                "f_two_c": ["defrag", "-y", "-c", "{IMG}", "-f", f1, "-f", f2],
                "f_upper": ["defrag", "-y", "{IMG}", "-f", f1.upper()],
                "f_lower": ["defrag", "-y", "{IMG}", "-f", f1.lower()],
                "f_dup": ["defrag", "-y", "{IMG}", "-f", f1, "-f", f1],
                "f_and_missing": ["defrag", "-y", "{IMG}", "-f", f1, "-f", "/nope.bin"],
                "f_dry": ["defrag", "-n", "{IMG}", "-f", f2],
                "check_f_upper": ["check", "{IMG}", "-f", f1.upper(), "-f", f2],
                "f_keep": ["defrag", "-y", "--keep-chains", "{IMG}", "-f", f2],
                "f_eq": ["defrag", "-y", "{IMG}", "--file=" + f1],
            })
        if dirs:
            d1 = rnd.choice(dirs)
            cases.update({
                "f_dir": ["defrag", "-y", "{IMG}", "-f", d1],
                "f_dir_c": ["defrag", "-y", "-c", "{IMG}", "-f", d1],
                "f_dir_upper": ["defrag", "-y", "{IMG}", "-f", d1.upper()],
                "check_f_dir": ["check", "{IMG}", "-f", d1],
                "map_f_dir": ["map", "{IMG}", "-f", d1],
                "f_dir_file": ["defrag", "-y", "{IMG}", "-f", d1, "-f", rnd.choice(files)],
            })
        if contig:
            cases["f_contig"] = ["defrag", "-y", "{IMG}", "-f", contig[0]]
            cases["check_f_contig"] = ["check", "{IMG}", "-f", contig[-1]]
        if empty:
            cases["f_empty"] = ["defrag", "-y", "{IMG}", "-f", empty[0]]
        for name, a in sorted(cases.items()):
            yield Case("opts", "%s__%s" % (tag, name), base, [S(*a)])


# ---- family hooks (ADR-008)

def offsets(path):
    fs = fsx(path)
    b = read(path, 0, 512)
    out = {"boot": 0}
    if fs.kind == "exfat":
        out["fat"] = fs.fat_off * fs.ss
        out["bootbak"] = 12 * fs.ss
        out["bitmap"] = coff(fs, struct.unpack_from("<I", exfat_root_entry(fs, 0x81), 20)[0])
        out["upcase"] = coff(fs, struct.unpack_from("<I", exfat_root_entry(fs, 0x82), 20)[0])
        out["root"] = coff(fs, fs.root)
    else:
        out["fat"] = fs.rsvd * fs.ss
        out["fat2"] = (fs.rsvd + fs.fatsz) * fs.ss
        if fs.kind == "fat32":
            out["fsinfo"] = struct.unpack_from("<H", b, 48)[0] * fs.ss
            out["bootbak"] = struct.unpack_from("<H", b, 50)[0] * fs.ss
            out["root"] = coff(fs, fs.root)
        else:
            out["root"] = fs.root_off
    fr = fragmented(fs)
    if fr:
        ext = fsinspect.extents(fr[0][3])
        out["frag1"] = coff(fs, fr[0][3][0])
        out["frag2"] = coff(fs, ext[1][0])
    free = free_clusters(path)
    if free:
        out["free0"] = coff(fs, free[0])
        out["free1"] = coff(fs, free[len(free) // 2])
        out["freeN"] = coff(fs, free[-1])
    return out


def fam_hooks(ctx):
    specs = [("fat12", 2, 1, 1, 0.6, None), ("fat16", 16, 1, 3, 0.7, None),
             ("fat32", 64, 1, 24, 0.03, 0.3), ("exfat", 32, 1, 21, 0.05, 0.3),
             ("exfat", 16, 1, 7, 0.7, None)]
    if ctx.quick:
        specs = specs[2:4]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        for where, off in sorted(offsets(base).items()):
            r = {"XFDEFRAG_FAIL_READ_AT": str(off)}
            w = {"XFDEFRAG_FAIL_WRITE_AT": str(off)}
            yield Case("hooks", "%s__read_%s" % (tag, where), base,
                       [S("check", "{IMG}", env=r), S("defrag", "-y", "-c", "{IMG}", env=r),
                        S("copy", "{SRC}", "{IMG}:/R.BIN", env=r), S("recover", "-y", "{IMG}", env=r),
                        S("check", "{IMG}")])
            yield Case("hooks", "%s__write_%s" % (tag, where), base,
                       [S("defrag", "-y", "-c", "{IMG}", env=w), S("check", "{IMG}"),
                        S("recover", "-y", "{IMG}", env=w), S("recover", "-y", "{IMG}"),
                        S("check", "{IMG}")])
            yield Case("hooks", "%s__copywrite_%s" % (tag, where), base,
                       [S("copy", "{BIG}", "{IMG}:/W.BIN", env=w), S("check", "{IMG}"),
                        S("recover", "-y", "{IMG}")])
            yield Case("hooks", "%s__recwrite_%s" % (tag, where), base,
                       [S("defrag", "-y", "{IMG}", env=CUT(20)),
                        S("recover", "-y", "{IMG}", env=w), S("check", "{IMG}"),
                        S("recover", "-y", "{IMG}")])
        cr = {"XFDEFRAG_CORRUPT_READBACK": "1"}
        yield Case("hooks", tag + "__readback", base,
                   [S("defrag", "-y", "-c", "{IMG}", env=cr), S("check", "{IMG}"),
                    S("recover", "-y", "{IMG}")])
        yield Case("hooks", tag + "__readback_noverify", base,
                   [S("defrag", "-y", "--no-verify", "{IMG}", env=cr)])
        yield Case("hooks", tag + "__readback_copy", base,
                   [S("copy", "{BIG}", "{IMG}:/RB.BIN", env=cr), S("check", "{IMG}")])
        for m in ("hdd", "solid", "unknown", "floppy", ""):
            yield Case("hooks", "%s__media_%s" % (tag, m or "empty"), base,
                       [S("check", "{IMG}", env={"XFDEFRAG_MEDIA": m}),
                        S("defrag", "-n", "{IMG}", env={"XFDEFRAG_MEDIA": m})])
        yield Case("hooks", tag + "__media_solid_defrag", base,
                   [S("defrag", "-y", "-c", "{IMG}", env={"XFDEFRAG_MEDIA": "solid"})])
        yield Case("hooks", tag + "__cut_badnum", base,
                   [S("defrag", "-y", "{IMG}", env={"XFDEFRAG_CRASH_AFTER": "abc"}),
                    S("defrag", "-y", "{IMG}", env={"XFDEFRAG_CRASH_AFTER": "0"}),
                    S("check", "{IMG}"), S("recover", "-y", "{IMG}")])


# ---- family part: partition tables, sector sizes, not a filesystem

def mbr(entries, size, ss=512):
    """entries: [(type, lba, count)] in units of ss."""
    m = bytearray(size)
    for k, (typ, lba, cnt) in enumerate(entries):
        e = 446 + 16 * k
        m[e + 4] = typ
        m[e + 8:e + 16] = struct.pack("<II", lba, cnt)
    m[510:512] = b"\x55\xaa"
    return m


def build_mbr(parts, out, ss=512, gap=1 << 20, extra_entries=()):
    """parts: [(type, image path)] put one after the other from 'gap'."""
    ents, data, at = [], [], gap
    for typ, p in parts:
        sz = os.path.getsize(p)
        ents.append((typ, at // ss, sz // ss))
        data.append((at, p))
        at += sz
    ents += list(extra_entries)
    with open(out, "wb") as f:
        f.write(mbr(ents, gap, ss))
        for off, p in data:
            f.seek(off)
            with open(p, "rb") as s:
                shutil.copyfileobj(s, f)
        f.truncate(at + (1 << 20))


def build_gpt(out, lb, parts, total, wrap=None):
    """parts: [(first_lba, image path)]; total: sectors; wrap: (first, last,
    table_lba) overrides for the first entry (run_tests.case_gpt)."""
    count, esz = 128, 128
    ents = bytearray(count * esz)
    for k, (first, p) in enumerate(parts):
        n = os.path.getsize(p) // lb
        e = k * esz
        ents[e:e + 16] = bytes.fromhex("a2a0d0ebe5b9334487c068b6b72699c7")
        ents[e + 16:e + 32] = bytes(range(1 + k, 17 + k))
        struct.pack_into("<QQ", ents, e + 32, first, first + n - 1)
    table_lba = 2
    if wrap:
        struct.pack_into("<QQ", ents, 32, wrap[0], wrap[1])
        table_lba = wrap[2]
    tl = (len(ents) + lb - 1) // lb
    img = bytearray(total * lb)
    img[446 + 4] = 0xEE
    struct.pack_into("<II", img, 446 + 8, 1, min(len(img) // 512 - 1, 0xFFFFFFFF))
    img[510:512] = b"\x55\xaa"
    img[2 * lb:2 * lb + len(ents)] = ents
    bal = total - 1 - tl
    img[bal * lb:bal * lb + len(ents)] = ents
    crc = zlib.crc32(bytes(ents)) & 0xFFFFFFFF

    def header(off, cur, bak, arr):
        h = bytearray(lb)
        h[:8] = b"EFI PART"
        struct.pack_into("<II", h, 8, 0x00010000, 92)
        struct.pack_into("<QQQQ", h, 24, cur, bak, 2 + tl, total - 2 - tl)
        h[56:72] = bytes(range(17, 33))
        struct.pack_into("<QII", h, 72, arr, count, esz)
        struct.pack_into("<I", h, 88, crc)
        struct.pack_into("<I", h, 16, zlib.crc32(bytes(h[:92])) & 0xFFFFFFFF)
        img[off:off + lb] = h
    header(lb, 1, total - 1, table_lba)
    header((total - 1) * lb, total - 1, 1, bal)
    for first, p in parts:
        d = open(p, "rb").read()
        img[first * lb:first * lb + len(d)] = d
    with open(out, "wb") as f:
        f.write(img)


def fam_part(ctx):
    im = ctx.img
    f16 = im.mk("fat16", 16, 1, 3, 0.7)
    ex = im.mk("exfat", 16, 1, 7, 0.7)
    f12 = im.mk("fat12", 2, 1, 1, 0.6)
    f16k = im.mk("fat16", 32, 1, 31, 0.4, ss=4096)
    f32k = im.mk("fat32", 300, 1, 32, 0.01, ss=4096) if not ctx.quick else None
    exk = im.mk("exfat", 32, 8, 33, 0.3, ss=4096)
    disks = {
        "mbr2": im.get("disk_mbr2", lambda o: build_mbr([(0x0E, f16), (0x07, ex)], o)),
        "mbr_83": im.get("disk_mbr83", lambda o: build_mbr([(0x83, f12), (0x0C, f16)], o)),
        "mbr_one": im.get("disk_mbr_one", lambda o: build_mbr([(0x0E, f16)], o)),
        "mbr4k": im.get("disk_mbr4k", lambda o: build_mbr([(0x0E, f16k), (0x07, exk)], o, ss=4096)),
        "gpt512": im.get("disk_gpt512", lambda o: build_gpt(o, 512, [(2048, f16), (2048 + 32768 + 2048, ex)],
                                                            2048 * 3 + 32768 * 2)),
        "gpt4k": im.get("disk_gpt4k", lambda o: build_gpt(o, 4096, [(256, f16k), (256 + 8192 + 256, exk)],
                                                          256 * 3 + 8192 + 8192)),
        "gpt_wrapstart": im.get("disk_gpt_wrapstart", lambda o: build_gpt(
            o, 512, [(2048, f12)], 8192, wrap=((1 << 55) + 2048, (1 << 55) + 2048 + 4095, 2))),
        "gpt_wraptable": im.get("disk_gpt_wraptable", lambda o: build_gpt(
            o, 512, [(2048, f12)], 8192, wrap=(2048, 2048 + 4095, (1 << 55) + 2))),
        "zeros": im.get("disk_zeros", lambda o: open(o, "wb").truncate(4 << 20)),
        "sig_only": im.get("disk_sig", lambda o: open(o, "wb").write(bytes(510) + b"\x55\xaa" +
                                                                   bytes((4 << 20) - 512))),
        "garbage": im.get("disk_garbage", lambda o: open(o, "wb").write(
            random.Random(5).randbytes(4 << 20))),
        "tiny": im.get("disk_tiny", lambda o: open(o, "wb").write(b"\xeb\x3c\x90MSDOS5.0")),
        "empty": im.get("disk_empty", lambda o: open(o, "wb").close()),
        "badbps": im.derived("f16_badbps", f16, lambda p: patch(p, 11, struct.pack("<H", 0))),
        "badspc": im.derived("f16_badspc", f16, lambda p: patch(p, 13, b"\x03")),
        "nofats": im.derived("f16_nofats", f16, lambda p: patch(p, 16, b"\x00")),
        "ex_badcsum": im.derived("ex_bootcsum", ex, lambda p: patch(p, 11 * 512, bytes(8))),
        "ex_bootdata": im.derived("ex_bootdata", ex, lambda p: patch(p, 100, b"\x7f")),
        "ex_nosig": im.derived("ex_nosig", ex, lambda p: patch(p, 510, b"\0\0")),
        "f16k": f16k,
        "exk": exk,
    }
    if f32k:
        disks["f32k"] = f32k
    for name, path in sorted(disks.items()):
        yield Case("part", name + "__check", path, [S("check", "-v", "{IMG}")])
        yield Case("part", name + "__parts", path,
                   [S("check", "--partition", str(k), "{IMG}") for k in (1, 2, 3, 4, 5)])
        yield Case("part", name + "__defrag", path,
                   [S("defrag", "-y", "-c", "{IMG}"), S("check", "{IMG}")])
        yield Case("part", name + "__defrag_p2", path,
                   [S("defrag", "-y", "--partition", "2", "{IMG}"), S("check", "--partition", "2", "{IMG}")])
        yield Case("part", name + "__copy", path,
                   [S("copy", "{SRC}", "{IMG}:/P.BIN"),
                    S("copy", "--partition", "2", "{SRC}", "{IMG}:/P.BIN")])
        yield Case("part", name + "__cut", path,
                   [S("defrag", "-y", "{IMG}", env=CUT(15, True)), S("check", "{IMG}"),
                    S("recover", "-y", "{IMG}"), S("check", "{IMG}")])
        yield Case("part", name + "__cut_p2", path,
                   [S("defrag", "-y", "--partition", "2", "{IMG}", env=CUT(11)),
                    S("recover", "-y", "{IMG}"), S("recover", "-y", "--partition", "2", "{IMG}")])
        yield Case("part", name + "__readfail", path,
                   [S("check", "{IMG}", env={"XFDEFRAG_FAIL_READ_AT": str(1 << 20)}),
                    S("check", "{IMG}", env={"XFDEFRAG_FAIL_READ_AT": "0"}),
                    S("check", "{IMG}", env={"XFDEFRAG_FAIL_READ_AT": "512"})])
        yield Case("part", name + "__dryrun", path, [S("defrag", "-n", "-c", "{IMG}")])
    for blk in (512, 4096):
        for name in ("mbr4k", "gpt4k", "f16k", "exk", "mbr2", "gpt512", "zeros"):
            if blk == 512 and name not in ("mbr2", "gpt512", "zeros"):
                continue
            if blk == 4096 and name in ("mbr2", "gpt512"):
                continue
            path = disks[name]
            yield Case("part", "loop%d_%s__check" % (blk, name), path,
                       [S("check", "{LOOP}", pre=[h_losetup(blk)]),
                        S("check", "--partition", "2", "{LOOP}")])
            yield Case("part", "loop%d_%s__defrag" % (blk, name), path,
                       [S("defrag", "-y", "-c", "{LOOP}", pre=[h_losetup(blk)]),
                        S("copy", "{SRC}", "{LOOP}:/L.BIN"),
                        S("defrag", "-y", "{LOOP}", env=CUT(13)),
                        S("recover", "-y", "{LOOP}"), S("check", "{LOOP}")])
    path = disks["mbr2"]
    yield Case("part", "loopP_mbr2__check", path,
               [S("check", "{LOOP}", pre=[h_losetup(512, part=True)]),
                S("check", "{LOOP}p1"), S("check", "{LOOP}p2"),
                S("defrag", "-y", "{LOOP}p2"), S("check", "--partition", "1", "{LOOP}p1")])
    # the image on two loop devices, the second one mounted: v1.3 looked at
    # every loop device of the image, so the image counts as mounted
    for key in ("LOOP", "LOOP2"):
        yield Case("part", "imgloops_%s_mounted" % key.lower(), ctx.img.mk("fat16", 16, 1, 3, 0.7),
                   [S("defrag", "-y", "{IMG}", pre=[h_losetup(512), h_losetup(512, key="LOOP2"),
                                                    h_fakemount(key)]),
                    S("copy", "{SRC}", "{IMG}:/M.BIN"), S("recover", "-y", "{IMG}"),
                    S("defrag", "-n", "{IMG}"), S("check", "{IMG}")])
    yield Case("part", "notdev__dir", None, [S("check", "{D}"), S("defrag", "-y", "{D}"),
                                            S("check", "/dev/null"), S("check", "/dev/zero")])


# ---- family fd

def fam_fd(ctx):
    specs = [("fat16", 16, 1, 3, 0.7, None), ("exfat", 32, 1, 21, 0.05, 0.3)]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        rw, ro = ("vol.img", os.O_RDWR), ("vol.img", os.O_RDONLY)
        other = ("other.img", os.O_RDWR)

        def mk_other(c):
            shutil.copyfile(c["base"], os.path.join(c["d"], "other.img"))
        cases = {
            "check_rw": [S("check", "--fd", "{FD0}", "{IMG}", fds=[rw])],
            "check_ro": [S("check", "--fd", "{FD0}", "{IMG}", fds=[ro])],
            "defrag_rw": [S("defrag", "-y", "-c", "--fd", "{FD0}", "{IMG}", fds=[rw])],
            "defrag_ro": [S("defrag", "-y", "--fd", "{FD0}", "{IMG}", fds=[ro])],
            "dry_ro": [S("defrag", "-n", "--fd", "{FD0}", "{IMG}", fds=[ro])],
            "copy_rw": [S("copy", "--fd", "{FD0}", "{SRC}", "{IMG}:/FD.BIN", fds=[rw])],
            "copy_ro": [S("copy", "--fd", "{FD0}", "{SRC}", "{IMG}:/FD.BIN", fds=[ro])],
            "other": [S("defrag", "-y", "--fd", "{FD0}", "{IMG}", fds=[other], pre=[mk_other]),
                      S("check", "--fd", "{FD0}", "{IMG}", fds=[other])],
            "dirfd": [S("check", "--fd", "{FD0}", "{IMG}", fds=[(".", os.O_RDONLY)])],
            "devnull": [S("check", "--fd", "{FD0}", "{IMG}", fds=[("/dev/null", os.O_RDWR)])],
            "cut_recover": [S("defrag", "-y", "--fd", "{FD0}", "{IMG}", fds=[rw], env=CUT(17)),
                            S("check", "--fd", "{FD0}", "{IMG}", fds=[ro]),
                            S("recover", "-y", "--fd", "{FD0}", "{IMG}", fds=[ro]),
                            S("recover", "-y", "--fd", "{FD0}", "{IMG}", fds=[rw])],
            "badnum": [S("check", "--fd", "-1", "{IMG}"), S("check", "--fd", "x", "{IMG}"),
                       S("check", "--fd", "1", "{IMG}"), S("check", "--fd", "99999999999", "{IMG}"),
                       S("check", "--fd", "{FD0}", "/nonexistent.img", fds=[rw])],
            "list_fd": [S("list", "--fd", "{FD0}", fds=[rw])],
        }
        for name, steps in sorted(cases.items()):
            yield Case("fd", "%s__%s" % (tag, name), base, steps)


# ---- family stop

def fam_stop(ctx):
    specs = [("fat16", 16, 1, 3, 0.7, None), ("exfat", 32, 1, 21, 0.05, 0.3),
             ("fat32", 64, 1, 24, 0.03, 0.3), ("fat12", 2, 1, 1, 0.6, None)]
    if ctx.quick:
        specs = specs[:2]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        # stdin closed from the start: only where the outcome cannot depend on
        # when the stdin thread sees it (a defrag or copy would race it)
        for name, a in (("check", ["check", "--map", "{IMG}"]),
                        ("recover", ["recover", "-y", "{IMG}"]), ("list", ["list"])):
            yield Case("stop", "%s__closed_%s" % (tag, name), base,
                       [S(*a, stdin="null"), S("check", "{IMG}")])
        yield Case("stop", tag + "__closed_after_cut", base,
                   [S("defrag", "-y", "{IMG}", env=CUT(10)), S("recover", "-y", "{IMG}", stdin="null"),
                    S("check", "{IMG}")])
        # stdout a pipe of P bytes that is not read until the run is stuck
        # writing to it: then "stop" (or the end of stdin) is sent, so the
        # stop is seen at the first check after that event, in both runs
        for k in BLOCK_SIZES:
            for how in ("stop", "eof"):
                yield Case("stop", "%s__block%dk_%s_defrag" % (tag, k // 1024, how), base,
                           [S("defrag", "-y", "-c", "{IMG}", stdin=("block", k, how)),
                            S("check", "{IMG}"), S("recover", "-y", "{IMG}")])
            yield Case("stop", "%s__block%dk_copy" % (tag, k // 1024), base,
                       [S("copy", "{SRC}", "{IMG}:/S.BIN", stdin=("block", k, "stop")),
                        S("check", "{IMG}")])
            yield Case("stop", "%s__block%dk_recover" % (tag, k // 1024), base,
                       [S("defrag", "-y", "{IMG}", env=CUT(30)),
                        S("recover", "-y", "{IMG}", stdin=("block", k, "stop")), S("check", "{IMG}")])


# ---- family copy

LONG = "L" * 200 + ".bin"


def build_fulldir(path):
    """FAT16: a folder /FULL of FAT_DIR_MAX entries (65536), every one used."""
    fs = fsx(path)
    n = 65536 * 32 // fs.cs
    free = free_clusters(path)
    run_ = None
    for i in range(len(free) - n):
        if free[i + n - 1] - free[i] == n - 1:
            run_ = free[i:i + n]
            break
    for a, b in zip(run_, run_[1:]):
        fat_set(path, fs, a, b)
    fat_set(path, fs, run_[-1], eoc(fs))

    def sfn(name, attr, first, size=0):
        e = bytearray(name.encode().ljust(11) + bytes(21))
        e[11] = attr
        struct.pack_into("<HI", e, 26, first & 0xFFFF, size)
        struct.pack_into("<H", e, 20, first >> 16)
        return bytes(e)
    body = bytearray(sfn(".", 0x10, run_[0]) + sfn("..", 0x10, 0))
    for i in range(65534):
        body += sfn("F%07d" % i, 0x20, 0)
    patch(path, coff(fs, run_[0]), bytes(body))
    root = read(path, fs.root_off, fs.root_len)
    slot = next(i for i in range(0, len(root), 32) if root[i] in (0, 0xE5))
    patch(path, fs.root_off + slot, sfn("FULL", 0x10, run_[0]))


def fam_copy(ctx):
    specs = [("fat16", 32, 1, 23, 0.05, 0.3), ("exfat", 32, 1, 21, 0.05, 0.3),
             ("fat32", 64, 1, 24, 0.03, 0.3), ("fat12", 2, 1, 26, 0.3, 0.3),
             ("fat16", 16, 1, 3, 0.7, None), ("exfat", 8, 1, 10, 0.97, None)]
    if ctx.quick:
        specs = specs[:2]
    names = ["été ☃ snow.img", "cafe\u0301.txt", "caf\u00e9.txt", LONG, "a" * 255, "b" * 256,
             "UPPER.TXT", "lower.txt", "MiXeD.Txt", "two  spaces.bin", " lead.bin", "trail.bin.",
             "dots...x", "name.with.many.dots.tar.gz", "bad:name", "a*b", "q?.bin", "x\\y",
             "pipe|x", "tab\tx", "ctl\x01x", "日本語.txt", "emoji\U0001F600.bin", "8CHARSXX.EXT",
             "lower.EXT", "MIX.ext", "+plus.bin", "[br].bin", "semi;colon", "x" * 9 + ".abcd"]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        fs = fsx(base)
        ents = fs.files()
        files = [e[0] for e in ents if not e[1]]
        dirs = [e[0] for e in ents if e[1]]
        d0 = dirs[0] if dirs else ""
        cases = {
            "new": [S("copy", "{SRC}", "{IMG}:/NEW.BIN"), S("check", "{IMG}")],
            "big": [S("copy", "{BIG}", "{IMG}:/BIG.BIN"), S("defrag", "-y", "{IMG}")],
            "zero": [S("copy", "{ZERO}", "{IMG}:/ZERO.BIN"), S("copy", "{ZERO}", "{IMG}:" + d0 + "/z")],
            "one": [S("copy", "{ONE}", "{IMG}:/ONE.BIN")],
            "subdir": [S("copy", "{SRC}", "{IMG}:" + d0 + "/NEW.BIN")],
            "subdir_case": [S("copy", "{SRC}", "{IMG}:" + d0.lower() + "/NEW.BIN")],
            "nodir": [S("copy", "{SRC}", "{IMG}:/no such folder/x.bin")],
            "nosrc": [S("copy", "/nonexistent/src.bin", "{IMG}:/x.bin")],
            "srcdir": [S("copy", "{D}", "{IMG}:/x.bin")],
            "srcdev": [S("copy", "/dev/null", "{IMG}:/x.bin")],
            "huge": [S("copy", "{HUGE}", "{IMG}:/HUGE.BIN")],
            "over": [S("copy", "{OVER}", "{IMG}:/OVER.BIN")],
            "noroot": [S("copy", "{SRC}", "{IMG}:")],
            "slash": [S("copy", "{SRC}", "{IMG}:/")],
            "nocolon": [S("copy", "{SRC}", "{IMG}")],
            "dst_dir": [S("copy", "{SRC}", "{IMG}:" + (d0 or "/"))],
            "dst_dir_over": [S("copy", "--overwrite", "{SRC}", "{IMG}:" + (d0 or "/"))],
            "jnl": [S("copy", "{SRC}", "{IMG}:/XFDEFRAG.JNL"), S("defrag", "-y", "{IMG}"),
                    S("copy", "--overwrite", "{ONE}", "{IMG}:/xfdefrag.jnl"), S("check", "{IMG}"),
                    S("defrag", "-y", "{IMG}", env=CUT(14)), S("recover", "-y", "{IMG}", pre=[h_rm_state])],
            "rel": [S("copy", "{SRC}", "{IMG}:REL.BIN")],
            "twice": [S("copy", "{SRC}", "{IMG}:/T.BIN"), S("copy", "{SRC}", "{IMG}:/t.bin"),
                      S("copy", "--overwrite", "{BIG}", "{IMG}:/t.BIN"),
                      S("copy", "--overwrite", "{ZERO}", "{IMG}:/T.bin"),
                      S("copy", "--overwrite", "{ONE}", "{IMG}:/T.BIN")],
            "grow": [S("copy", "{ONE}", "{IMG}:%s/grow file number %02d with a long name.bin" % (d0, i))
                     for i in range(45)],
            "rootfill": [S("copy", "{ZERO}", "{IMG}:/root entry number %03d with a long name" % i)
                         for i in range(60)],
            "cut_then_force": [S("copy", "{BIG}", "{IMG}:/C.BIN", env=CUT(6)),
                               S("copy", "{SRC}", "{IMG}:/D.BIN"),
                               S("copy", "--force", "{SRC}", "{IMG}:/D.BIN"),
                               S("recover", "-y", "{IMG}")],
        }
        for i, n in enumerate(names):
            cases["name%02d" % i] = [S("copy", "{ONE}", "{IMG}:/" + n), S("check", "{IMG}")]
        if files:
            f = files[len(files) // 2]
            cases.update({
                "exists": [S("copy", "{SRC}", "{IMG}:" + f)],
                "exists_case": [S("copy", "{SRC}", "{IMG}:" + f.upper())],
                "overwrite": [S("copy", "--overwrite", "{SRC}", "{IMG}:" + f), S("check", "{IMG}")],
                "overwrite_case": [S("copy", "--overwrite", "{BIG}", "{IMG}:" + f.swapcase())],
                "overwrite_zero": [S("copy", "--overwrite", "{ZERO}", "{IMG}:" + f)],
                "overwrite_dry": [S("copy", "-n", "--overwrite", "{BIG}", "{IMG}:" + f)],
                "into_file": [S("copy", "{SRC}", "{IMG}:" + f + "/x.bin")],
            })
        for name, steps in sorted(cases.items()):
            yield Case("copy", "%s__%s" % (tag, name), base, steps)
        # cuts at every write of a copy, then recovery
        for what, src, dst, over in (("new", "{SRC}", "/CUT.BIN", False),
                                     ("over", "{SRC}", files[0] if files else "/CUT.BIN", True)):
            a = ["copy"] + (["--overwrite"] if over else []) + [src, "{IMG}:" + dst]
            w = ctx.writes.count(base, a)
            pts = range(1, w + 1) if w < 60 else cut_points(w, ctx.quick, 7)
            if ctx.quick:
                pts = list(pts)[::4]
            for n in pts:
                torn = n % 2 == 0
                nm = "%s__copycut_%s%d%s" % (tag, what, n, "t" if torn else "")
                cut = S(*a, env=CUT(n, torn))
                yield Case("copy", nm, base, [cut, S("check", "{IMG}"), S("recover", "-y", "{IMG}"),
                                              S("check", "{IMG}")])
                if n % 3 == 0:
                    yield Case("copy", nm + "_nohost", base,
                               [cut, S("check", "{IMG}", pre=[h_rm_state]), S("recover", "-y", "{IMG}"),
                                S("check", "{IMG}")])
                    yield Case("copy", nm + "_reccut", base,
                               [cut, S("recover", "-y", "{IMG}", env=CUT(2)), S("recover", "-y", "{IMG}")])
    small = ctx.img.mk("fat12", 2, 1, 28, 0.2, rootent=16)
    yield Case("copy", "fat12_root16__fill", small,
               [S("copy", "{ZERO}", "{IMG}:/r%02d" % i) for i in range(18)] +
               [S("copy", "{ONE}", "{IMG}:/long name that needs entries.bin")])
    yield Case("copy", "fat12_root16__fill_defrag", small,
               [S("copy", "{ONE}", "{IMG}:/f%02d.bin" % i) for i in range(14)] +
               [S("defrag", "-y", "{IMG}", env=CUT(5)), S("recover", "-y", "{IMG}")])
    full = ctx.img.derived("fat16_fulldir", ctx.img.empty("fat16", 32, 1), build_fulldir)
    yield Case("copy", "fat16_fulldir__copy", full,
               [S("copy", "{ONE}", "{IMG}:/FULL/x.bin"), S("check", "{IMG}"),
                S("copy", "{ONE}", "{IMG}:/x.bin"), S("defrag", "-y", "-c", "{IMG}")])
    exg = ctx.img.empty("exfat", 8, 128)
    yield Case("copy", "exfat_64k__grow", exg,
               [S("copy", "{ZERO}", "{IMG}:/e%04d" % i) for i in range(700)] +
               [S("copy", "{BIG}", "{IMG}:/big.bin"), S("check", "{IMG}")])
    yield Case("copy", "exfat_64k__fillup", exg,
               [S("copy", "{BIG}", "{IMG}:/b%d.bin" % i) for i in range(4)] +
               [S("copy", "--overwrite", "{ZERO}", "{IMG}:/b1.bin"),
                S("copy", "{BIG}", "{IMG}:/b9.bin"), S("defrag", "-y", "-c", "{IMG}")])


# ---- family damage

def dmg_fat(path, kind):
    fs = fsx(path)
    ents = fs.files()
    fr = [e for e in ents if not e[1] and len(e[3]) > 2]
    a, b = fr[0], fr[-1]
    free = free_clusters(path)
    if kind == "chain_free":  # a file's chain runs on into a free cluster
        fat_set(path, fs, a[3][-1], free[0])
        fat_set(path, fs, free[0], eoc(fs))
    elif kind == "chain_short":
        fat_set(path, fs, a[3][1], eoc(fs))
    elif kind == "chain_tofree":
        fat_set(path, fs, a[3][0], free[0])
    elif kind == "cross":
        fat_set(path, fs, b[3][0], a[3][1])
    elif kind == "loop":
        fat_set(path, fs, a[3][-1], a[3][0])
    elif kind == "bad":
        fat_set(path, fs, a[3][1], {"fat12": 0xFF7, "fat16": 0xFFF7, "fat32": 0x0FFFFFF7}[fs.kind])
    elif kind == "badfree":
        fat_set(path, fs, free[1], {"fat12": 0xFF7, "fat16": 0xFFF7, "fat32": 0x0FFFFFF7}[fs.kind])
    elif kind == "oob":
        o = entry_off(fs, a[0])
        patch(path, o + 26, struct.pack("<H", min(fs.ncl + 5, 0xFFF0) & 0xFFFF))
    elif kind == "oob_link":
        fat_set(path, fs, a[3][0], min(fs.ncl + 10, 0xFFEF if fs.kind == "fat16" else 0xFEF
                                       if fs.kind == "fat12" else 0x0FFFFFEF))
    elif kind == "fatdiff":
        with open(path, "r+b") as f:
            o = (fs.rsvd + fs.fatsz) * fs.ss + (4 * a[3][1] if fs.kind == "fat32" else
                                                 2 * a[3][1] if fs.kind == "fat16" else a[3][1] * 3 // 2)
            f.seek(o)
            v = f.read(1)[0]
            f.seek(o)
            f.write(bytes([v ^ 0x01]))
    elif kind == "fatzero":
        patch(path, fs.rsvd * fs.ss, bytes(fs.nf * fs.fatsz * fs.ss))
    elif kind == "lost":
        fat_set(path, fs, free[3], free[4])
        fat_set(path, fs, free[4], eoc(fs))
    elif kind == "size_big":  # size says more clusters than the chain has
        patch(path, entry_off(fs, a[0]) + 28, struct.pack("<I", (len(a[3]) + 3) * fs.cs))
    elif kind == "size_small":
        patch(path, entry_off(fs, a[0]) + 28, struct.pack("<I", fs.cs))
    elif kind == "dir_attr":  # a file marked a folder
        o = entry_off(fs, a[0])
        patch(path, o + 11, b"\x10")
    elif kind == "dir_volattr":
        patch(path, entry_off(fs, a[0]) + 11, b"\x08")
    elif kind == "lfn_orphan":  # break the LFN checksum of a long name
        o = entry_off(fs, a[0])
        n = read(path, o, 11)
        patch(path, o, bytes([n[0] ^ 0x01]) + n[1:])
    elif kind == "dot_bad":  # a sub-folder's "." points elsewhere
        d = next(e for e in ents if e[1])
        patch(path, coff(fs, d[3][0]) + 26, struct.pack("<H", 0))
    elif kind == "e5_first":  # name starts with 0x05 (means 0xE5)
        o = entry_off(fs, a[0])
        patch(path, o, b"\x05")
    elif kind == "fsinfo_sig":
        o = struct.unpack_from("<H", read(path, 0, 512), 48)[0] * fs.ss
        patch(path, o, b"XXXX")
    elif kind == "fsinfo_count":
        o = struct.unpack_from("<H", read(path, 0, 512), 48)[0] * fs.ss
        patch(path, o + 488, struct.pack("<II", 0x7FFFFFF0, 0xFFFFFFF0))
    elif kind == "bootbak":
        o = struct.unpack_from("<H", read(path, 0, 512), 50)[0] * fs.ss
        patch(path, o + 67, b"\x99\x99")
    elif kind == "dirloop":
        d = next(e for e in ents if e[1])
        o = coff(fs, d[3][0]) + 64
        e = bytearray(read(path, o, 32))
        e[:11] = b"LOOP       "
        e[11] = 0x10
        struct.pack_into("<H", e, 26, d[3][0] & 0xFFFF)
        struct.pack_into("<H", e, 20, d[3][0] >> 16 if fs.kind == "fat32" else 0)
        sub = read(path, o, 32 * 64)
        slot = next(i for i in range(0, len(sub), 32) if sub[i] in (0, 0xE5))
        patch(path, o + slot, bytes(e))
    elif kind == "dir_into_file":  # a folder's chain runs on into a file
        d = next(e for e in ents if e[1])
        fat_set(path, fs, d[3][-1], b[3][0])


def dmg_exfat(path, kind):
    fs = fsx(path)
    ents = fs.files()
    sets = {p: (o, e) for p, o, e in exfat_sets(fs)}
    fr = [e for e in ents if not e[1] and len(e[3]) > 2 and not e[4]]
    nf = [e for e in ents if not e[1] and len(e[3]) > 1 and e[4]]
    a, b = fr[0], fr[-1]
    free = free_clusters(path)
    bm_c = struct.unpack_from("<I", exfat_root_entry(fs, 0x81), 20)[0]

    def bit(c, on):
        o = coff(fs, bm_c) + (c - 2) // 8
        v = read(path, o, 1)[0]
        m = 1 << ((c - 2) % 8)
        patch(path, o, bytes([v | m if on else v & ~m & 0xFF]))
    if kind == "bm_free":
        bit(a[3][1], False)
    elif kind == "bm_lost":
        bit(free[2], True)
    elif kind == "chain_free":
        exfat_fat_set(path, fs, a[3][-1], free[0])
        exfat_fat_set(path, fs, free[0], 0xFFFFFFFF)
    elif kind == "chain_short":
        exfat_fat_set(path, fs, a[3][1], 0xFFFFFFFF)
    elif kind == "cross":
        exfat_fat_set(path, fs, b[3][0], a[3][1])
    elif kind == "loop":
        exfat_fat_set(path, fs, a[3][-1], a[3][0])
    elif kind == "bad":
        exfat_fat_set(path, fs, a[3][1], 0xFFFFFFF7)
    elif kind == "setcsum":
        o, e = sets[a[0]]
        patch(path, o + 2, bytes([e[2] ^ 0xFF]))
    elif kind == "validlen":
        o, e = sets[a[0]]
        e = bytearray(e)
        struct.pack_into("<Q", e, 40, struct.unpack_from("<Q", e, 56)[0] + 4096)
        exfat_write_set(path, o, e)
    elif kind == "validlen_small":
        o, e = sets[a[0]]
        e = bytearray(e)
        struct.pack_into("<Q", e, 40, 1)
        exfat_write_set(path, o, e)
    elif kind == "nofat_oob" and nf:
        o, e = sets[nf[0][0]]
        e = bytearray(e)
        struct.pack_into("<I", e, 52, fs.ncl)
        exfat_write_set(path, o, e)
    elif kind == "oob":
        o, e = sets[a[0]]
        e = bytearray(e)
        struct.pack_into("<I", e, 52, fs.ncl + 9)
        exfat_write_set(path, o, e)
    elif kind == "size_big":
        o, e = sets[a[0]]
        e = bytearray(e)
        struct.pack_into("<Q", e, 56, (len(a[3]) + 5) * fs.cs)
        exfat_write_set(path, o, e)
    elif kind == "namehash":
        o, e = sets[a[0]]
        e = bytearray(e)
        e[36] ^= 0x55
        exfat_write_set(path, o, e)
    elif kind == "secondary_count":
        o, e = sets[a[0]]
        patch(path, o + 1, b"\x01")
    elif kind == "upcase":
        uc = coff(fs, struct.unpack_from("<I", exfat_root_entry(fs, 0x82), 20)[0]) + 10
        patch(path, uc, bytes([read(path, uc, 1)[0] ^ 1]))
    elif kind == "upcase_csum":
        root = fs.data(fs.chain(fs.root))
        i = next(i for i in range(0, len(root), 32) if root[i] == 0x82)
        patch(path, coff(fs, fs.chain(fs.root)[i // fs.cs]) + i % fs.cs + 4, b"\0\0\0\0")
    elif kind == "bootcsum":
        patch(path, 11 * fs.ss, bytes(8))
    elif kind == "boot_dirty_bak":
        patch(path, 12 * fs.ss + 106, b"\x02")
    elif kind == "dirloop":
        d = next(e for e in ents if e[1])
        o, e = sets[d[0]]
        sub = fs.data(d[3])
        slot = next(i for i in range(0, len(sub), 32) if sub[i] in (0,) or sub[i] < 0x80)
        if slot + len(e) <= len(sub):
            patch(path, coff(fs, d[3][slot // fs.cs]) + slot % fs.cs, e)
    elif kind == "bigdir":
        d = next(e for e in ents if e[1])
        o, e = sets[d[0]]
        e = bytearray(e)
        struct.pack_into("<Q", e, 40, (256 << 20) + fs.cs)
        struct.pack_into("<Q", e, 56, (256 << 20) + fs.cs)
        exfat_write_set(path, o, e)
    elif kind == "bitmap_entry":
        root = fs.data(fs.chain(fs.root))
        i = next(i for i in range(0, len(root), 32) if root[i] == 0x81)
        patch(path, coff(fs, fs.chain(fs.root)[i // fs.cs]) + i % fs.cs + 24, struct.pack("<Q", 3))
    elif kind == "label_long":
        root = fs.data(fs.chain(fs.root))
        i = next((i for i in range(0, len(root), 32) if root[i] in (0x83, 0x03)), None)
        if i is not None:
            patch(path, coff(fs, fs.chain(fs.root)[i // fs.cs]) + i % fs.cs + 1, b"\x20")
    elif kind == "deleted_set":  # a deleted primary with live secondaries
        o, e = sets[a[0]]
        patch(path, o, b"\x05")


FAT_DAMAGE = ["chain_free", "chain_short", "chain_tofree", "cross", "loop", "bad", "badfree", "oob",
              "oob_link", "fatdiff", "fatzero", "lost", "size_big", "size_small", "dir_attr",
              "dir_volattr", "lfn_orphan", "dot_bad", "e5_first", "dirloop", "dir_into_file"]
FAT32_DAMAGE = ["fsinfo_sig", "fsinfo_count", "bootbak"]
EXFAT_DAMAGE = ["bm_free", "bm_lost", "chain_free", "chain_short", "cross", "loop", "bad", "setcsum",
                "validlen", "validlen_small", "nofat_oob", "oob", "size_big", "namehash",
                "secondary_count", "upcase", "upcase_csum", "bootcsum", "boot_dirty_bak", "dirloop",
                "bigdir", "bitmap_entry", "label_long", "deleted_set"]


def fam_damage(ctx):
    specs = [("fat12", 2, 1, 1, 0.6, None), ("fat16", 16, 1, 3, 0.7, None),
             ("fat32", 64, 1, 24, 0.03, 0.3), ("exfat", 16, 1, 7, 0.7, None),
             ("exfat", 32, 1, 21, 0.05, 0.3)]
    if ctx.quick:
        specs = specs[1:4]
    for spec in specs:
        base = ctx.img.mk(*spec[:5], low=spec[5])
        tag = "%s_%d_%d_%d" % spec[:4]
        fs = spec[0]
        kinds = EXFAT_DAMAGE if fs == "exfat" else FAT_DAMAGE + (FAT32_DAMAGE if fs == "fat32" else [])
        for k in kinds:
            edit = dmg_exfat if fs == "exfat" else dmg_fat
            p = ctx.img.derived("%s_dmg_%s" % (tag, k), base, lambda q, k=k, edit=edit: edit(q, k))
            yield Case("damage", "%s__%s_check" % (tag, k), p,
                       [S("check", "--map", "{IMG}"), S("check", "{IMG}", "-f", "/Docs")])
            yield Case("damage", "%s__%s_defrag" % (tag, k), p,
                       [S("defrag", "-y", "-c", "{IMG}"), S("check", "{IMG}")])
            yield Case("damage", "%s__%s_force" % (tag, k), p,
                       [S("defrag", "-y", "--force", "{IMG}")])
            yield Case("damage", "%s__%s_copy" % (tag, k), p,
                       [S("copy", "{SRC}", "{IMG}:/DMG.BIN"),
                        S("copy", "--overwrite", "{ONE}", "{IMG}:/DMG.BIN")])
            yield Case("damage", "%s__%s_recover" % (tag, k), p,
                       [S("recover", "-y", "{IMG}"), S("recover", "-n", "{IMG}")])
        if fs == "fat32":
            off = offsets(base)["fsinfo"]
            yield Case("damage", tag + "__fsinfo_io", base,
                       [S("copy", "{SRC}", "{IMG}:/a.bin", env={"XFDEFRAG_FAIL_READ_AT": str(off)}),
                        S("copy", "{SRC}", "{IMG}:/b.bin", env={"XFDEFRAG_FAIL_WRITE_AT": str(off)}),
                        S("check", "{IMG}"),
                        S("defrag", "-y", "{IMG}", env={"XFDEFRAG_FAIL_WRITE_AT": str(off)}),
                        S("check", "{IMG}", env={"XFDEFRAG_FAIL_READ_AT": "0"})])


# ---- family list

def fam_list(ctx):
    a = ctx.img.mk("fat16", 16, 1, 3, 0.7)

    # mkimg labels every image TESTVOL, and /dev/disk/by-label/TESTVOL can
    # name only one of the two partitions: which one depends on udev's
    # order, so each run could see the label on another one (CI)
    def relabel(o):
        shutil.copyfile(a, o)
        subprocess.run(["mlabel", "-i", o, "::FATVOL"], check=True,
                       env=dict(os.environ, MTOOLS_SKIP_CHECK="1"))
    a2 = ctx.img.get("fat16_16_1_3_0.7_fatvol", relabel)
    disk = ctx.img.get("disk_mbr2_labels", lambda o: build_mbr(
        [(0x0E, a2), (0x07, ctx.img.mk("exfat", 16, 1, 7, 0.7))], o))
    yield Case("list", "list__plain", None, [S("list"), S("list", "--all"), S("list", "-v")])
    yield Case("list", "list__loops", disk,
               [S("list", pre=[h_losetup(512, part=True), h_losetup(512, key="LOOP2")]),
                S("list", "--all"), S("list", "extra-arg"), S("list", "-n")])
    yield Case("list", "list__loop4k", ctx.img.mk("fat16", 32, 1, 31, 0.4, ss=4096),
               [S("list", pre=[h_losetup(4096)]), S("list", "--all")])


# ---- family rand

def fam_rand(ctx):
    rnd = random.Random(20261218)
    combos = [("fat12", [1, 4], [2, 4]), ("fat16", [1, 8], [16, 32]), ("fat32", [1, 8], [40, 64]),
              ("exfat", [1, 8, 64], [16, 32])]
    for fs, spcs, sizes in combos:
        for spc in spcs:
            for i in range(ctx.random):
                mb = rnd.choice(sizes)
                if fs == "fat12" and spc == 1:
                    mb = 2
                seed = rnd.randint(1000, 99999)
                fill = rnd.choice([0.05, 0.2, 0.5, 0.8, 0.95])
                low = rnd.choice([None, 0.3, 0.6])
                try:
                    base = ctx.img.mk(fs, mb, spc, seed, fill, low=low)
                except Exception as e:  # mkfs refuses some combinations
                    print("rand: skipped %s %d %d: %s" % (fs, mb, spc, e), flush=True)
                    continue
                tag = "%s_%d_%d_%d_%s%s" % (fs, mb, spc, seed, fill, "_low%s" % low if low else "")
                yield Case("rand", tag + "__defrag", base, [S("defrag", "-y", "{IMG}"), S("check", "{IMG}")])
                yield Case("rand", tag + "__consolidate", base, [S("defrag", "-y", "-c", "{IMG}")])
                yield Case("rand", tag + "__copy", base, [S("copy", "{BIG}", "{IMG}:/R.BIN"),
                                                          S("defrag", "-y", "-c", "{IMG}")])
                w = ctx.writes.count(base, ["defrag", "-y", "-c", "{IMG}"])
                for n in sorted({1, 2, 5, max(1, w // 7), max(1, w // 3), max(1, w * 2 // 3),
                                 max(1, w - 1)}):
                    if n > w:
                        continue
                    yield Case("rand", "%s__cut%d" % (tag, n), base,
                               [S("defrag", "-y", "-c", "{IMG}", env=CUT(n, n % 2 == 0)),
                                S("check", "{IMG}"), S("recover", "-y", "{IMG}"),
                                S("check", "{IMG}")])
                    yield Case("rand", "%s__cut%d_nohost" % (tag, n), base,
                               [S("defrag", "-y", "-c", "{IMG}", env=CUT(n, n % 2 == 1)),
                                S("recover", "-y", "{IMG}", pre=[h_rm_state]), S("check", "{IMG}")])


FAMILIES = {"jnl": fam_jnl, "dirty": fam_dirty, "opts": fam_opts, "hooks": fam_hooks, "part": fam_part,
            "fd": fam_fd, "stop": fam_stop, "copy": fam_copy, "damage": fam_damage, "list": fam_list,
            "rand": fam_rand}

# ------------------------------------------------------------------ running

SRCS = {}
FD_BASE = 60  # where a step's descriptors go (fds=): the same numbers in both runs
FD_LOCK = threading.Lock()
NULL_FD = None


def reserve_fds(n):
    """Keep FD_BASE.. open on /dev/null for the whole run, so that no file or
    pipe of another job can get those numbers: a step's dup2 onto one then
    replaces only that placeholder."""
    global NULL_FD
    NULL_FD = os.open(os.devnull, os.O_RDONLY)
    for k in range(n):
        os.dup2(NULL_FD, FD_BASE + k)


def make_srcs(base_dir):
    d = os.path.join(base_dir, "srcs")
    os.makedirs(d, exist_ok=True)
    want = {"src": lambda: random.Random(99).randbytes(300000),
            "big": lambda: random.Random(98).randbytes(3 * 1024 * 1024 + 5),
            "one": lambda: random.Random(97).randbytes(4096),
            "zero": lambda: b""}
    for k, gen in want.items():
        p = os.path.join(d, k + ".bin")
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.write(gen())
        SRCS[k] = p
    for k, size in (("huge", (1 << 41) + 512), ("over", 200 << 20)):
        p = os.path.join(d, k + ".bin")
        if not os.path.exists(p):
            with open(p, "wb") as f:
                f.truncate(size)
        SRCS[k] = p


def tasks(pid):
    """Every thread of pid and of its descendants."""
    out = []
    stack = [pid]
    while stack:
        p = stack.pop()
        try:
            for t in os.listdir("/proc/%d/task" % p):
                out.append("/proc/%d/task/%s" % (p, t))
                try:
                    stack += [int(c) for c in open("/proc/%d/task/%s/children" % (p, t)).read().split()]
                except OSError:
                    pass
        except OSError:
            pass
    return out


def fionread(fd):
    b = fcntl.ioctl(fd, termios.FIONREAD, b"\0\0\0\0")
    return struct.unpack("i", b)[0]


def wait_blocked(p, rfd):
    """Until the run is stuck writing to a full stdout (or has ended)."""
    prev, stable = None, 0
    while p.poll() is None:
        st = []
        for t in tasks(p.pid):
            try:
                st.append(open(t + "/stat").read().rsplit(")", 1)[1].split()[0])
            except OSError:
                pass
        n = fionread(rfd)
        if st and all(s in ("S", "Z") for s in st) and n == prev:
            stable += 1
            if stable >= 8:
                return
        else:
            stable = 0
        prev = n
        time.sleep(0.02)


def run_step(binary, args, env, pin, errpath, stdin, fds):
    cmd = ["faketime", "-f", eq.FAKETIME, binary, "--json"] + args
    if pin.ok:
        cmd = pin.wrap(cmd)
    with open(errpath, "ab") as err:
        r, w = os.pipe()
        if isinstance(stdin, tuple):
            # nothing is read before the run is stuck: how the kernel packs
            # the writes into the pipe's pages then depends on them alone
            fcntl.fcntl(w, F_SETPIPE_SZ, stdin[1])
        p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL if stdin == "null" else subprocess.PIPE,
                             stdout=w, stderr=err, env=env, pass_fds=fds)
        os.close(w)
        timer = threading.Timer(eq.TIMEOUT, p.kill)
        timer.start()
        chunks = []
        try:
            if isinstance(stdin, tuple):
                wait_blocked(p, r)
                if p.poll() is None:
                    try:
                        if stdin[2] == "stop":
                            p.stdin.write(b"stop\n")
                            p.stdin.flush()
                            while p.poll() is None and fionread(p.stdin.fileno()) > 0:
                                time.sleep(0.01)
                        else:
                            p.stdin.close()
                        time.sleep(0.2)
                    except BrokenPipeError:
                        pass
            while True:
                c = os.read(r, 65536)
                if not c:
                    break
                chunks.append(c)
            rc = p.wait()
        finally:
            timer.cancel()
            if p.stdin and not p.stdin.closed:
                try:
                    p.stdin.close()
                except BrokenPipeError:
                    pass
            os.close(r)
    return rc, b"".join(chunks)


def sha(path):
    if not os.path.exists(path) or os.path.getsize(path) == 0 and not os.path.isfile(path):
        return None
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def run_case(binary, d, case, pin):
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(os.path.join(d, "state"))
    img = os.path.join(d, "vol.img")
    if case.base:
        shutil.copyfile(case.base, img)
    ctx = {"d": d, "img": img, "state": os.path.join(d, "state"), "base": case.base,
           "subst": [(d, "<D>"), (binary, "<BIN>")], "cleanup": [], "vars": {}}
    res = []
    try:
        for st in case.steps:
            for h in st.pre:
                h(ctx)
            env = dict(os.environ, XFDEFRAG_STATE_DIR=ctx["state"], NO_COLOR="1", TERM="dumb",
                       TZ="UTC", LC_ALL="C",
                   NO_FAKE_STAT="1")
            for k in [k for k in env if k.startswith("XFDEFRAG_") and k != "XFDEFRAG_STATE_DIR"]:
                del env[k]
            env.update(st.env)
            fds = [FD_BASE + k for k in range(len(st.fds))]
            sub = {"{IMG}": img, "{D}": d}
            for k, v in SRCS.items():
                sub["{%s}" % k.upper()] = v
            for k, v in ctx["vars"].items():
                sub["{%s}" % k] = v
            for k, fd in enumerate(fds):
                sub["{FD%d}" % k] = str(fd)
            a = []
            for x in st.args:
                for k, v in sub.items():
                    x = x.replace(k, v)
                a.append(x)
            before = sha(img) if pin.ok else None
            if st.fds:  # fixed numbers: one such step at a time
                FD_LOCK.acquire()
            try:
                for fd, (rel, flags) in zip(fds, st.fds):
                    f = os.open(rel if rel.startswith("/") else os.path.join(d, rel), flags)
                    os.dup2(f, fd)
                    os.close(f)
                rc, out = run_step(binary, a, env, pin, os.path.join(d, "stderr.txt"), st.stdin,
                                   tuple(fds))
            finally:
                for fd in fds:
                    os.dup2(NULL_FD, fd)
                if st.fds:
                    FD_LOCK.release()
            subst = ctx["subst"] + [(v, "<%s>" % k) for k, v in SRCS.items()]
            res.append({"args": eq.normalize(" ".join(a), subst), "rc": rc,
                        "events": eq.events(out, subst),
                        "before": before, "image": sha(img) if pin.ok else None})
    finally:
        for c in ctx["cleanup"]:
            c()
    return img, res


class Ctx:
    pass


def main():
    argv = sys.argv[1:]
    if len(argv) < 2:
        sys.exit(__doc__)

    def opt(name, default=None):
        return argv[argv.index(name) + 1] if name in argv else default
    a, b = os.path.abspath(argv[0]), os.path.abspath(argv[1])
    base_dir = os.path.abspath(opt("--dir", os.environ.get("EQ_DIR", eq.DEFAULT_DIR)))
    fams = opt("--family", ",".join(FAMILIES)).split(",")
    only = opt("--only")
    keep = "--keep" in argv
    jobs = int(opt("--jobs", str(os.cpu_count() or 2)))
    ctx = Ctx()
    ctx.quick = "--quick" in argv
    ctx.random = int(opt("--random", "1"))
    ctx.img = Img(os.path.join(base_dir, "cache"))
    ctx.writes = Writes(a, ctx.img.cache)
    make_srcs(base_dir)
    work = os.path.join(base_dir, "work")
    diffs = os.path.join(base_dir, "diffs-more")
    os.makedirs(work, exist_ok=True)
    shutil.rmtree(diffs, ignore_errors=True)
    os.makedirs(diffs)
    pin = eq.Pin(base_dir)
    if not pin.ok:
        print("note: cannot pin /dev/urandom (unshare -m failed); final images that differ are "
              "compared by fsinspect", flush=True)
    cases = []
    for f in fams:
        for c in FAMILIES[f](ctx):
            if only and only not in "%s/%s" % (c.family, c.name):
                continue
            cases.append(c)
    if "--list" in argv:
        for c in cases:
            print("%s/%s" % (c.family, c.name))
        print("%d cases" % len(cases))
        return
    reserve_fds(max((len(st.fds) for c in cases for st in c.steps), default=0))
    lock = threading.Lock()
    stats = {}
    t0 = time.time()

    def one(c):
        tag = "%s__%s" % (c.family, c.name)
        da, db = os.path.join(work, tag + ".A"), os.path.join(work, tag + ".B")
        ia, ra = run_case(a, da, c, pin)
        ib, rb = run_case(b, db, c, pin)
        ok = ra == rb
        old = False
        if not ok and pin.ok:
            starts, holds = old_fat(c.base)
            if holds and any(is_refusal(t) for t in rb):
                old = ok = all(refused_old(s, t) or same_after_refusal(s, t)
                               for s, t in zip(ra, rb)) and not any(
                    starts and reports_old(s) and not is_refusal(t) for s, t in zip(ra, rb))
        elif ok and pin.ok and old_fat(c.base)[0] and any(reports_old(s) for s in ra):
            ok = False  # B read a FAT12/16 volume as A did: not refused
        approx = False
        if not pin.ok and ok and c.base:
            ok = approx = eq.layout(ia) == eq.layout(ib)
        msg = ("old" if old else "ok~" if approx else "ok ") if ok else "DIFF"
        if not ok:
            outs = [s["rc"] != t["rc"] or s["events"] != t["events"] for s, t in zip(ra, rb)]
            imgs = [s["image"] != t["image"] for s, t in zip(ra, rb)]
            if any(outs):
                msg += " output@%d" % (outs.index(True) + 1)
            if any(imgs):
                msg += " image@%d" % (imgs.index(True) + 1)
        with lock:
            fam = stats.setdefault(c.family, [0, 0])
            fam[1] += 1
            fam[0] += ok
            print("%-64s %s" % (tag, msg), flush=True)
            if not ok:
                with open(os.path.join(diffs, tag + ".diff"), "w") as f:
                    f.write("# %s\n" % tag)
                    for k, (s, t) in enumerate(zip(ra, rb)):
                        f.write("--- step %d: %s\nA rc=%d image=%s\nB rc=%d image=%s\n"
                                % (k + 1, s["args"], s["rc"], s["image"], t["rc"], t["image"]))
                        la = [json.dumps(e, ensure_ascii=False) for e in s["events"]]
                        lb = [json.dumps(e, ensure_ascii=False) for e in t["events"]]
                        if la == lb:
                            f.write("  (same events)\n")
                        else:
                            f.write("\n".join(difflib.unified_diff(la, lb, "A", "B", lineterm="")))
                            f.write("\n")
        if ok or not keep:
            shutil.rmtree(da, ignore_errors=True)
            shutil.rmtree(db, ignore_errors=True)
        return ok

    # list sees every loop device of the system, and so does the search for
    # the loop devices of an image (imgloops): none of another case's may
    # come and go while they run.  Alone, the two loop devices of imgloops
    # are the same two every time, so the variant that mounts the one the
    # search meets second always tells whether the search goes on.
    def is_alone(c):
        return c.family == "list" or "imgloops" in c.name
    alone = [c for c in cases if is_alone(c)]
    with concurrent.futures.ThreadPoolExecutor(jobs) as ex:
        results = list(ex.map(one, [c for c in cases if not is_alone(c)]))
    results += [one(c) for c in alone]
    for f in fams:
        if f in stats:
            print("%-8s %d/%d equal" % (f, stats[f][0], stats[f][1]))
    print("%d/%d equal in %.0f s" % (sum(results), len(results), time.time() - t0))
    sys.exit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
