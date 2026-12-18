#!/usr/bin/env python3
"""Build a populated, fragmented FAT12/16/32 or exFAT image without mounting.

    mkimg.py IMG FS SIZE_MB SPC SEED FILL [--full]

FAT: mkfs.vfat + mtools populate, then a random subset of files gets its
clusters scattered (FAT chains rewritten, data moved).
exFAT: mkfs.exfat, then folders and files are written directly with
fragmented FAT chains (NoFatChain clear), some contiguous with NoFatChain.
"""
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", ".."))
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, "/home/user/xfdefrag/tests")
import fsinspect  # noqa: E402


def sh(*cmd, **kw):
    env = dict(os.environ, MTOOLS_SKIP_CHECK="1")
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, env=env, **kw)


def rname(rnd, i):
    k = rnd.random()
    if k < 0.4:
        return "F%04d.BIN" % i
    if k < 0.7:
        return "file number %d with a long name.dat" % i
    if k < 0.85:
        return "Mixed_Case_%d.Txt" % i
    return "n%d" % i


def rsize(rnd, cs):
    k = rnd.random()
    if k < 0.1:
        return 0
    if k < 0.5:
        return rnd.randint(1, cs * 3)
    if k < 0.9:
        return rnd.randint(cs, cs * 40)
    return rnd.randint(cs * 40, cs * 200)


# ---------------------------------------------------------------- FAT

class FatW:
    def __init__(self, path):
        self.path = path
        self.fs = fsinspect.FS(path)
        b = open(path, "rb").read(512)
        self.ss, spc, self.rsvd, self.nf = struct.unpack_from("<HBHB", b, 11)
        self.fatsz = struct.unpack_from("<H", b, 22)[0] or struct.unpack_from("<I", b, 36)[0]
        self.fat = bytearray(self.fs.fat)
        self.img = bytearray(open(path, "rb").read())

    def get(self, c):
        k = self.fs.kind
        if k == "fat32":
            return struct.unpack_from("<I", self.fat, c * 4)[0] & 0x0FFFFFFF
        if k == "fat16":
            return struct.unpack_from("<H", self.fat, c * 2)[0]
        v = struct.unpack_from("<H", self.fat, c + c // 2)[0]
        return v >> 4 if c & 1 else v & 0xFFF

    def set(self, c, val):
        k = self.fs.kind
        if k == "fat32":
            old = struct.unpack_from("<I", self.fat, c * 4)[0]
            struct.pack_into("<I", self.fat, c * 4, (old & 0xF0000000) | val)
        elif k == "fat16":
            struct.pack_into("<H", self.fat, c * 2, val)
        else:
            o = c + c // 2
            v = struct.unpack_from("<H", self.fat, o)[0]
            v = (v & 0x000F) | (val << 4) if c & 1 else (v & 0xF000) | val
            struct.pack_into("<H", self.fat, o, v)

    def eoc(self):
        return {"fat32": 0x0FFFFFFF, "fat16": 0xFFFF, "fat12": 0xFFF}[self.fs.kind]

    def coff(self, c):
        return self.fs.heap + (c - 2) * self.fs.cs

    def save(self):
        for i in range(self.nf):
            o = (self.rsvd + i * self.fatsz) * self.ss
            self.img[o:o + len(self.fat)] = self.fat
        open(self.path, "wb").write(self.img)


def scatter(rnd, need, free_sorted, free_set, maxrun):
    out = []
    while len(out) < need:
        while True:
            c = free_sorted[rnd.randrange(len(free_sorted))]
            if c in free_set:
                break
        run = rnd.randint(1, maxrun)
        while c in free_set and run and len(out) < need:
            out.append(c)
            free_set.discard(c)
            c += 1
            run -= 1
    return out


def fat_fragment(path, rnd, share):
    w = FatW(path)
    fs = w.fs
    ents = fs.files()
    files = [e for e in ents if not e[1] and e[3] and rnd.random() < share]
    pool = set()
    for e in files:
        pool.update(e[3])
    for c in range(2, fs.ncl + 2):
        if w.get(c) == 0:
            pool.add(c)
    data = {e[0]: b"".join(bytes(w.img[w.coff(c):w.coff(c) + fs.cs]) for c in e[3]) for e in files}
    for e in files:
        for c in e[3]:
            w.set(c, 0)
    free_sorted = sorted(pool)
    free_set = set(pool)
    for e in files:
        new = scatter(rnd, len(e[3]), free_sorted, free_set, 4)
        for a, b in zip(new, new[1:]):
            w.set(a, b)
        w.set(new[-1], w.eoc())
        d = data[e[0]]
        for k, c in enumerate(new):
            w.img[w.coff(c):w.coff(c) + fs.cs] = d[k * fs.cs:(k + 1) * fs.cs]
        dircl, i = fs.where[e[0]]
        if dircl is None:
            off = fs.root_off + i
        else:
            off = w.coff(dircl[i // fs.cs]) + i % fs.cs
        struct.pack_into("<H", w.img, off + 26, new[0] & 0xFFFF)
        if fs.kind == "fat32":
            struct.pack_into("<H", w.img, off + 20, new[0] >> 16)
    w.save()


def build_fat(img, fstype, size_mb, spc, rnd, fill):
    if os.path.exists(img):
        os.unlink(img)
    sh("mkfs.vfat", "-F", fstype[3:], "-s", str(spc), "-i", "1234ABCD", "-n", "TESTVOL",
       "-C", img, str(size_mb * 1024))
    cs = fsinspect.FS(img).cs
    cap = os.path.getsize(img) * fill
    tmp = tempfile.mkdtemp()
    try:
        used = 0
        dirs = ["", "Docs", "Docs/Sub Folder", "music", "DEEP", "DEEP/a", "DEEP/a/b"]
        for d in dirs[1:]:
            sh("mmd", "-i", img, "::/" + d)
        i = 0
        made = []
        for rnd_round in range(3):
            batch = []
            while used < cap * (rnd_round + 1) / 3:
                sz = rsize(rnd, cs)
                if used + sz > cap * (rnd_round + 1) / 3 and batch:
                    break
                d = rnd.choice(dirs)
                n = rname(rnd, i)
                i += 1
                lp = os.path.join(tmp, "src%d" % i)
                with open(lp, "wb") as f:
                    f.write(rnd.randbytes(sz))
                batch.append((lp, d, n))
                used += sz + cs
            for lp, d, n in batch:
                r = subprocess.run(["mcopy", "-i", img, lp, "::/" + (d + "/" if d else "") + n],
                                   env=dict(os.environ, MTOOLS_SKIP_CHECK="1"),
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                if r.returncode == 0:
                    made.append(((d + "/" if d else "") + n))
                os.unlink(lp)
            # delete some to leave holes
            for p in list(made):
                if rnd.random() < 0.3:
                    sh("mdel", "-i", img, "::/" + p)
                    made.remove(p)
                    used -= 0
    finally:
        shutil.rmtree(tmp)
    fat_fragment(img, rnd, 0.7)


# ---------------------------------------------------------------- exFAT

class ExW:
    def __init__(self, path):
        self.path = path
        self.img = bytearray(open(path, "rb").read())
        b = self.img
        (self.fat_off, self.fat_len, heap, self.ncl, self.root) = struct.unpack_from("<IIIII", b, 80)
        self.ss = 1 << b[108]
        self.cs = self.ss << b[109]
        self.heap = heap * self.ss
        self.fatb = self.fat_off * self.ss
        rd = self.chain(self.root)
        raw = b"".join(bytes(self.cdata(c)) for c in rd)
        self.bitmap_c = self.upcase = None
        for i in range(0, len(raw), 32):
            if raw[i] == 0x81:
                self.bitmap_c, self.bitmap_len = struct.unpack_from("<IQ", raw, i + 20)
        self.bm_off = self.coff(self.bitmap_c)

    def coff(self, c):
        return self.heap + (c - 2) * self.cs

    def cdata(self, c):
        return self.img[self.coff(c):self.coff(c) + self.cs]

    def fget(self, c):
        return struct.unpack_from("<I", self.img, self.fatb + c * 4)[0]

    def fset(self, c, v):
        struct.pack_into("<I", self.img, self.fatb + c * 4, v)

    def chain(self, c):
        out = []
        while True:
            out.append(c)
            n = self.fget(c)
            if n >= 0xFFFFFFF8:
                return out
            c = n

    def used(self, c):
        i = c - 2
        return self.img[self.bm_off + i // 8] >> (i % 8) & 1

    def mark(self, c):
        i = c - 2
        self.img[self.bm_off + i // 8] |= 1 << (i % 8)

    def free_list(self):
        return [c for c in range(2, self.ncl + 2) if not self.used(c)]

    def save(self):
        open(self.path, "wb").write(self.img)


def name_hash(u):
    h = 0
    for ch in u.upper():
        c = ord(ch)
        for byte in (c & 0xFF, c >> 8):
            h = ((((h & 1) << 15) | (h >> 1)) + byte) & 0xFFFF
    return h


def entry_set(name, attr, first, length, nofat, ts):
    u = name
    nn = (len(u) + 14) // 15
    e = bytearray(32 * (2 + nn))
    e[0] = 0x85
    e[1] = 1 + nn
    struct.pack_into("<H", e, 4, attr)
    for o in (8, 12, 16):
        struct.pack_into("<I", e, o, ts)
    e[32] = 0xC0
    e[33] = 1 | (2 if nofat else 0)
    e[35] = len(u)
    struct.pack_into("<H", e, 36, name_hash(u))
    struct.pack_into("<Q", e, 40, length)
    struct.pack_into("<I", e, 52, first)
    struct.pack_into("<Q", e, 56, length)
    for k in range(nn):
        o = 64 + 32 * k
        e[o] = 0xC1
        part = u[k * 15:(k + 1) * 15].encode("utf-16-le")
        e[o + 2:o + 2 + len(part)] = part
    struct.pack_into("<H", e, 2, fsinspect.FS.checksum(e))
    return bytes(e)


def build_exfat(img, size_mb, spc, rnd, fill):
    if os.path.exists(img):
        os.unlink(img)
    with open(img, "wb") as f:
        f.truncate(size_mb << 20)
    sh("mkfs.exfat", "-c", str(spc * 512), "-L", "TESTVOL", img)
    w = ExW(img)
    cs = w.cs
    free = w.free_list()
    free_set = set(free)
    ts = 0x5A2E0000

    def alloc(n, frag):
        if not frag:
            # contiguous run
            for _ in range(200):
                s = free[rnd.randrange(len(free))]
                if all((s + k) in free_set for k in range(n)):
                    run = list(range(s, s + n))
                    for c in run:
                        free_set.discard(c)
                    return run
        return scatter(rnd, n, free, free_set, 3)

    def write_chain(cl, nofat):
        for c in cl:
            w.mark(c)
        if not nofat:
            for a, b in zip(cl, cl[1:]):
                w.fset(a, b)
            w.fset(cl[-1], 0xFFFFFFFF)

    # directories: name -> (clusters, entries bytearray)
    dirs = {"": None}
    root_cl = w.chain(w.root)
    root_raw = bytearray(b"".join(bytes(w.cdata(c)) for c in root_cl))
    root_used = 0
    while root_raw[root_used] != 0:
        root_used += 32
    dirs[""] = [root_cl, root_raw, root_used, None]

    def add_entry(d, es):
        cl, raw, used, setref = dirs[d]
        while used + len(es) > len(raw):
            nc = alloc(1, True)[0]
            w.mark(nc)
            w.fset(cl[-1], nc)
            w.fset(nc, 0xFFFFFFFF)
            cl.append(nc)
            raw += bytes(cs)
            if setref is not None:  # grow the dir's own size in its parent entry
                pd, off = setref
                praw = dirs[pd][1]
                for o in (40, 56):
                    struct.pack_into("<Q", praw, off + 32 + o - 32, len(raw))
                struct.pack_into("<H", praw, off + 2, fsinspect.FS.checksum(
                    praw[off:off + 32 * (praw[off + 1] + 1)]))
        raw[used:used + len(es)] = es
        dirs[d][2] = used + len(es)
        return used

    for d in ["Docs", "Docs/Sub Folder", "music", "DEEP", "DEEP/a", "DEEP/a/b"]:
        parent, _, nm = d.rpartition("/")
        n = rnd.randint(1, 2)
        cl = alloc(n, rnd.random() < 0.5)
        nofat = False
        write_chain(cl, nofat)
        off = add_entry(parent, entry_set(nm, 0x10, cl[0], n * cs, nofat, ts))
        dirs[d] = [cl, bytearray(n * cs), 0, (parent, off)]

    cap = (size_mb << 20) * fill
    used = 0
    i = 0
    while used < cap:
        sz = rsize(rnd, cs)
        n = (sz + cs - 1) // cs
        if n > len(free_set) - 64:
            break
        d = rnd.choice(list(dirs))
        frag = rnd.random() < 0.65
        nofat = not frag and rnd.random() < 0.7
        if n:
            cl = alloc(n, frag)
            if not cl:
                continue
            nofat = nofat and cl == list(range(cl[0], cl[0] + n))
            write_chain(cl, nofat)
            data = rnd.randbytes(sz)
            for k, c in enumerate(cl):
                chunk = data[k * cs:(k + 1) * cs]
                w.img[w.coff(c):w.coff(c) + len(chunk)] = chunk
            first = cl[0]
        else:
            first, nofat = 0, False
        add_entry(d, entry_set(rname(rnd, i), 0x20, first, sz, nofat, ts))
        i += 1
        used += n * cs
    # random deletes: mark some file entries deleted and free their clusters
    for d, (cl, raw, u, _) in dirs.items():
        pass
    # write directory contents back
    for d, (cl, raw, u, _) in dirs.items():
        for k, c in enumerate(cl):
            w.img[w.coff(c):w.coff(c) + cs] = raw[k * cs:(k + 1) * cs]
    w.save()


def main():
    img, fs, size_mb, spc, seed, fill = sys.argv[1:7]
    rnd = random.Random(int(seed))
    if fs == "exfat":
        build_exfat(img, int(size_mb), int(spc), rnd, float(fill))
    else:
        build_fat(img, fs, int(size_mb), int(spc), rnd, float(fill))


if __name__ == "__main__":
    main()
