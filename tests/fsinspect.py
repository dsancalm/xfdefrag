#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Independent, read-only exFAT/FAT reader used to cross-check xfdefrag.

It shares no code with xfdefrag: it walks the directory tree of an image file
and reports, for every file, its cluster extents and (exFAT) whether the
NoFatChain flag is set.  It also validates exFAT entry-set checksums.

    python3 fsinspect.py IMAGE            # summary
    python3 fsinspect.py IMAGE --list     # every file with its extents
"""
import struct
import sys


class FS:
    def __init__(self, path, offset=0):
        self.f = open(path, "rb")
        self.base = offset
        b = self.read(0, 512)
        if b[3:11] == b"EXFAT   ":
            self._init_exfat(b)
        else:
            self._init_fat(b)

    def read(self, off, n):
        self.f.seek(self.base + off)
        return self.f.read(n)

    # ---------------- exFAT ----------------
    def _init_exfat(self, b):
        self.kind = "exfat"
        (self.fat_off, self.fat_len, heap, self.ncl, root) = struct.unpack_from("<IIIII", b, 80)
        bps, spc = b[108], b[109]
        self.ss = 1 << bps
        self.cs = self.ss << spc
        self.heap = heap * self.ss
        self.fat = self.read(self.fat_off * self.ss, (self.ncl + 2) * 4)
        self.root = root

    def fat_next(self, c):
        if self.kind in ("exfat", "fat32"):
            v = struct.unpack_from("<I", self.fat, c * 4)[0]
            return v & 0x0FFFFFFF if self.kind == "fat32" else v
        if self.kind == "fat16":
            return struct.unpack_from("<H", self.fat, c * 2)[0]
        v = struct.unpack_from("<H", self.fat, c + c // 2)[0]
        return v >> 4 if c & 1 else v & 0xFFF

    def is_eoc(self, v):
        return v >= {"exfat": 0xFFFFFFF8, "fat32": 0x0FFFFFF8, "fat16": 0xFFF8, "fat12": 0xFF8}[self.kind]

    def chain(self, first, count=None):
        out, c = [], first
        while True:
            if c < 2 or c >= self.ncl + 2:
                raise ValueError("bad cluster %d" % c)
            out.append(c)
            if count is not None and len(out) == count:
                break
            n = self.fat_next(c)
            if self.is_eoc(n):
                break
            c = n
            if len(out) > self.ncl:
                raise ValueError("loop")
        if count is not None and len(out) != count:
            raise ValueError("short chain")
        return out

    def data(self, clusters):
        return b"".join(self.read(self.heap + (c - 2) * self.cs, self.cs) for c in clusters)

    @staticmethod
    def checksum(entries):
        s = 0
        for i, x in enumerate(entries):
            if i in (2, 3):
                continue
            s = (((s & 1) << 15) | (s >> 1)) + x & 0xFFFF
        return s

    def walk_exfat(self, clusters, path, out):
        d = self.data(clusters)
        i = 0
        while i + 32 <= len(d):
            t = d[i]
            if t == 0:
                break
            if t != 0x85:
                i += 32
                continue
            sc = d[i + 1]
            ent = d[i:i + 32 * (sc + 1)]
            if self.checksum(ent) != struct.unpack_from("<H", ent, 2)[0]:
                raise ValueError("checksum mismatch in %s at %d" % (path, i))
            attr = struct.unpack_from("<H", ent, 4)[0]
            flags, nlen = ent[33], ent[35]
            vdl, = struct.unpack_from("<Q", ent, 40)
            fc, dlen = struct.unpack_from("<IQ", ent, 52)
            name = b"".join(ent[64 + 32 * k + 2:64 + 32 * k + 32] for k in range((nlen + 14) // 15))
            name = name[:nlen * 2].decode("utf-16-le")
            n = (dlen + self.cs - 1) // self.cs
            if fc == 0 or n == 0:
                cl = []
            elif flags & 2:
                cl = list(range(fc, fc + n))
            else:
                cl = self.chain(fc, n)
            p = path + "/" + name
            self.valid[p] = vdl
            out.append((p, bool(attr & 0x10), dlen, cl, bool(flags & 2)))
            if attr & 0x10:
                self.walk_exfat(cl, p, out)
            i += 32 * (sc + 1)

    # ---------------- FAT ----------------
    def _init_fat(self, b):
        ss, spc, rsvd, nf, rootent = struct.unpack_from("<HBHBH", b, 11)
        tot = struct.unpack_from("<H", b, 19)[0] or struct.unpack_from("<I", b, 32)[0]
        fatsz = struct.unpack_from("<H", b, 22)[0] or struct.unpack_from("<I", b, 36)[0]
        rootsec = (rootent * 32 + ss - 1) // ss
        first = rsvd + nf * fatsz + rootsec
        self.ncl = (tot - first) // spc
        self.kind = "fat12" if self.ncl < 4085 else "fat16" if self.ncl < 65525 else "fat32"
        self.ss, self.cs = ss, ss * spc
        self.rsvd, self.nf, self.fatsz = rsvd, nf, fatsz
        self.heap = first * ss
        self.fat = self.read(rsvd * ss, fatsz * ss)
        self.root_off = (rsvd + nf * fatsz) * ss
        self.root_len = rootent * 32
        self.root = struct.unpack_from("<I", b, 44)[0] if self.kind == "fat32" else None

    def walk_fat(self, raw, path, out, dircl=None):
        """dircl: the folder's clusters (None for the FAT12/16 root).  Records
        where each short-name entry lies in self.where[path] = (dircl, offset)."""
        lfn = {}
        for i in range(0, len(raw) - 31, 32):
            e = raw[i:i + 32]
            if e[0] == 0:
                break
            if e[0] == 0xE5:
                lfn = {}
                continue
            if e[11] & 0x3F == 0x0F:
                if e[0] & 0x40:  # the last piece comes first: a new name
                    lfn = {}
                ordn = e[0] & 0x1F
                lfn[ordn] = (e[13], e[1:11] + e[14:26] + e[28:32])
                continue
            if e[11] & 0x08 or e[0:2] in (b". ", b".."):
                lfn = {}
                continue
            ck = 0
            for c in e[0:11]:
                ck = (((ck & 1) << 7) + (ck >> 1) + c) & 0xFF
            if any(lfn[k][0] != ck for k in lfn):
                lfn = {}  # pieces left over from a name that is gone
            if lfn:
                s = b"".join(lfn[k][1] for k in sorted(lfn)).decode("utf-16-le", "replace")
                name = s.split("\x00")[0]
            else:
                base = e[0:8].rstrip().decode("cp437")
                ext = e[8:11].rstrip().decode("cp437")
                if e[12] & 0x08:
                    base = base.lower()
                if e[12] & 0x10:
                    ext = ext.lower()
                name = base + ("." + ext if ext else "")
            lfn = {}
            fc = struct.unpack_from("<H", e, 26)[0]
            if self.kind == "fat32":
                fc |= struct.unpack_from("<H", e, 20)[0] << 16
            size = struct.unpack_from("<I", e, 28)[0]
            isdir = bool(e[11] & 0x10)
            p = path + "/" + name
            if isdir:
                cl = self.chain(fc)
            else:
                n = (size + self.cs - 1) // self.cs
                cl = self.chain(fc, n) if n else []
            out.append((p, isdir, size, cl, False))
            self.where[p] = (dircl, i)
            if isdir:
                self.walk_fat(self.data(cl), p, out, cl)

    def files(self):
        out = []
        self.where = {}
        self.valid = {}  # exFAT ValidDataLength by path
        if self.kind == "exfat":
            self.walk_exfat(self.chain(self.root), "", out)
        elif self.kind == "fat32":
            root = self.chain(self.root)
            self.walk_fat(self.data(root), "", out, root)
        else:
            self.walk_fat(self.read(self.root_off, self.root_len), "", out)
        return out


def extents(cl):
    ex = []
    for c in cl:
        if ex and ex[-1][0] + ex[-1][1] == c:
            ex[-1][1] += 1
        else:
            ex.append([c, 1])
    return ex


def main():
    fs = FS(sys.argv[1])
    files = fs.files()
    frag = [f for f in files if len(extents(f[3])) > 1]
    flagless = [f for f in files if fs.kind == "exfat" and len(extents(f[3])) == 1 and not f[4]]
    used = set()
    for f in files:
        for c in f[3]:
            if c in used:
                raise SystemExit("cross-linked cluster %d in %s" % (c, f[0]))
            used.add(c)
    print("kind=%s files=%d fragmented=%d fragmented_files=%d unflagged=%d" % (
        fs.kind, len(files), len(frag), len([f for f in frag if not f[1]]), len(flagless)))
    if "--list" in sys.argv:
        for p, isdir, size, cl, nofat in files:
            print("%-50s %s %10d %s%s" % (p, "d" if isdir else "f", size, extents(cl),
                                          " nofat" if nofat else ""))


if __name__ == "__main__":
    main()
