#!/usr/bin/env python3
"""Throwaway NTFS lab: reads and moves clusters on an unmounted image or device.

It exists to answer one question: can XFDefrag's move (copy, one small commit,
free) work on NTFS? It is not the engine and has no journal.

  ntfslab.py report IMG            fragments per file, and what cannot be moved
  ntfslab.py defrag IMG            move every fragmented stream it can
      --offset N      start of the volume inside IMG
      --keep-log      leave $LogFile as it is (default: fill it with 0xFF)
      --trace FILE    save every write (pickle), to replay a power cut
      --shuffle       move contiguous files too, to the last free run
"""
import argparse
import os
import pickle
import struct
import sys

LOGFILE, VOLUME, BITMAP, EXTEND, FIRST_USER = 2, 3, 6, 11, 24
END = 0xFFFFFFFF
COMPRESSED, ENCRYPTED, SPARSE = 0x0001, 0x4000, 0x8000


class Refused(Exception):
    pass


class Dev:
    """Aligned I/O: a raw macOS device only takes whole sectors."""

    def __init__(self, path, base, write, trace):
        self.fd = os.open(path, (os.O_RDWR if write else os.O_RDONLY) | getattr(os, "O_BINARY", 0))
        self.base, self.trace = 0, trace
        mbr = self.read(0, 512)
        if base is None:  # first partition of an MBR disk, or no table at all
            base = 0 if mbr[3:7] in (b"NTFS", b"-FVE") else struct.unpack_from("<I", mbr, 454)[0] * 512
        self.base = base

    def read(self, off, n):
        out = b""
        while len(out) < n:
            os.lseek(self.fd, self.base + off + len(out), 0)
            b = os.read(self.fd, min(n - len(out), 1 << 20))
            if not b:
                raise IOError(f"short read at {off}")
            out += b
        return out

    def write(self, off, data, what):
        assert off % 512 == 0 and len(data) % 512 == 0
        if self.trace is not None:
            self.trace.append((what, self.base + off, data))
        done = 0
        while done < len(data):
            os.lseek(self.fd, self.base + off + done, 0)
            done += os.write(self.fd, data[done : done + (1 << 20)])

    def sync(self):
        try:
            os.fsync(self.fd)
        except OSError:
            pass  # a raw character device has nothing to flush here


def fix_in(raw):
    """Undo the update sequence; None if a sector is torn."""
    b = bytearray(raw)
    uo, un = struct.unpack_from("<HH", b, 4)
    usn = b[uo : uo + 2]
    for i in range(1, un):
        e = i * 512 - 2
        if b[e : e + 2] != usn:
            return None
        b[e : e + 2] = b[uo + 2 * i : uo + 2 * i + 2]
    return b


def fix_out(rec):
    b = bytearray(rec)
    uo, un = struct.unpack_from("<HH", b, 4)
    usn = struct.unpack_from("<H", b, uo)[0] + 1
    usn = 1 if usn > 0xFFFE else usn
    struct.pack_into("<H", b, uo, usn)
    for i in range(1, un):
        e = i * 512 - 2
        b[uo + 2 * i : uo + 2 * i + 2] = b[e : e + 2]
        struct.pack_into("<H", b, e, usn)
    return bytes(b)


def runs_in(b):
    """Mapping pairs -> [(length, lcn or None for a hole)]."""
    out, p, lcn = [], 0, 0
    while b[p]:
        ln, on = b[p] & 15, b[p] >> 4
        n = int.from_bytes(b[p + 1 : p + 1 + ln], "little", signed=True)
        if on:
            lcn += int.from_bytes(b[p + 1 + ln : p + 1 + ln + on], "little", signed=True)
            out.append((n, lcn))
        else:
            out.append((n, None))
        p += 1 + ln + on
    return out


def sint(v):
    n = 1
    while not -(1 << (8 * n - 1)) <= v < 1 << (8 * n - 1):
        n += 1
    return v.to_bytes(n, "little", signed=True)


def runs_out(runs):
    out, prev = b"", 0
    for n, lcn in runs:
        a = sint(n)
        if lcn is None:
            out += bytes([len(a)]) + a
        else:
            d = sint(lcn - prev)
            out += bytes([len(d) << 4 | len(a)]) + a + d
            prev = lcn
    return out + b"\0"


def merge(runs):
    out = []
    for n, lcn in runs:
        if out:
            pn, pl = out[-1]
            if (lcn is None and pl is None) or (None not in (lcn, pl) and pl + pn == lcn):
                out[-1] = (pn + n, pl)
                continue
        out.append((n, lcn))
    return out


class Attr:
    def __init__(self, rec, off):
        self.off = off
        self.type, self.len, self.nonres, nlen, noff, self.flags, self.id = struct.unpack_from(
            "<IIBBHHH", rec, off
        )
        self.name = bytes(rec[off + noff : off + noff + 2 * nlen]).decode("utf-16le")
        if self.nonres:
            self.lo, self.hi, self.mpo = struct.unpack_from("<QQH", rec, off + 16)
            self.runs = runs_in(rec[off + self.mpo : off + self.len])
            if self.lo == 0:
                self.size = struct.unpack_from("<Q", rec, off + 48)[0]
        else:
            n, o = struct.unpack_from("<IH", rec, off + 16)
            self.value = bytes(rec[off + o : off + o + n])


class Ntfs:
    def __init__(self, path, base=None, write=False, trace=None):
        self.d = Dev(path, base, write, trace)
        b = self.d.read(0, 512)
        if b[3:11] != b"NTFS    ":
            raise Refused("not NTFS (BitLocker says -FVE-FS-)")
        self.ss = struct.unpack_from("<H", b, 11)[0]
        spc = b[13]
        self.cs = self.ss * (spc if spc <= 0x80 else 1 << (256 - spc))
        self.ncl = struct.unpack_from("<Q", b, 40)[0] * self.ss // self.cs
        mft = struct.unpack_from("<Q", b, 48)[0]
        c = struct.unpack_from("<b", b, 64)[0]
        self.rs = c * self.cs if c > 0 else 1 << -c
        self.mft = [(-(-self.rs // self.cs) or 1, mft)]
        r0 = self.record(0)
        if any(a.type == 0x20 for a in self.attrs(r0)):
            raise Refused("$MFT has an attribute list (not in this lab)")
        a = next(a for a in self.attrs(r0) if a.type == 0x80)
        self.mft, self.nrec = a.runs, a.size // self.rs
        a = next(a for a in self.attrs(self.record(BITMAP)) if a.type == 0x80 and not a.name)
        self.bmp_runs = a.runs
        self.bmp = bytearray(b"".join(self.d.read(l * self.cs, n * self.cs) for n, l in a.runs))

    def where(self, no):
        off = no * self.rs
        for n, l in self.mft:
            if off < n * self.cs:
                return l * self.cs + off
            off -= n * self.cs
        raise IOError("record outside $MFT")

    def record(self, no):
        raw = self.d.read(self.where(no), self.rs)
        if raw[:4] != b"FILE":
            return None
        r = fix_in(raw)
        if r is None:
            raise Refused(f"record {no} is torn")
        return r

    def attrs(self, rec):
        p = struct.unpack_from("<H", rec, 20)[0]
        out = []
        while struct.unpack_from("<I", rec, p)[0] != END:
            a = Attr(rec, p)
            out.append(a)
            p += a.len
        return out

    # ---- state of the volume

    def check_state(self):
        vi = next(a for a in self.attrs(self.record(VOLUME)) if a.type == 0x70)
        if struct.unpack_from("<H", vi.value, 10)[0] & 1:
            raise Refused("the volume is marked dirty: chkdsk first")
        a = next(a for a in self.attrs(self.record(LOGFILE)) if a.type == 0x80)
        page = self.d.read(a.runs[0][1] * self.cs, 4096)
        if page[:4] == b"RSTR":
            r = struct.unpack_from("<H", fix_in(page), 24)[0]
            inuse, flags = struct.unpack_from("<HH", fix_in(page), r + 12)
            if inuse != 0xFFFF and not flags & 2:
                raise Refused("$LogFile has work to replay: mount it in Windows first")
            minor, major = struct.unpack_from("<HH", page, 26)
            self.log = f"RSTR {major}.{minor} in_use={inuse:#x} flags={flags:#x}"
        elif page[:4] == b"\xff" * 4:
            self.log = "empty (0xFF)"
        else:
            raise Refused(f"$LogFile not understood: {page[:4]!r}")
        self.log_runs = a.runs

    def set_dirty(self, on):
        rec = self.record(VOLUME)
        a = next(a for a in self.attrs(rec) if a.type == 0x70)
        o = a.off + struct.unpack_from("<H", rec, a.off + 20)[0] + 10
        f = struct.unpack_from("<H", rec, o)[0]
        struct.pack_into("<H", rec, o, f | 1 if on else f & ~1)
        out = fix_out(rec)
        self.put(VOLUME, out, "dirty")
        self.d.sync()

    def put(self, no, out, what):
        self.d.write(self.where(no), out, what)
        # the mirror holds four records, or a cluster of them if that is more
        m = next(a for a in self.attrs(self.record(1)) if a.type == 0x80)
        if no < m.size // self.rs:
            self.d.write(m.runs[0][1] * self.cs + no * self.rs, out, what + "-mirror")

    # ---- clusters

    def busy(self, c):
        return self.bmp[c >> 3] >> (c & 7) & 1

    def mark(self, lcn, n, on):
        for c in range(lcn, lcn + n):
            assert self.busy(c) != on
            self.bmp[c >> 3] ^= 1 << (c & 7)
        first, last = (lcn >> 3) // self.cs, ((lcn + n - 1) >> 3) // self.cs
        vcn = 0
        for rn, l in self.bmp_runs:
            for k in range(max(first, vcn), min(last + 1, vcn + rn)):
                self.d.write((l + k - vcn) * self.cs, bytes(self.bmp[k * self.cs : (k + 1) * self.cs]), "bitmap")
            vcn += rn
        self.d.sync()

    def gaps(self):
        out, c = [], 0
        while c < self.ncl:
            if self.bmp[c >> 3] == 0xFF and not c & 7:
                c += 8
                continue
            if self.busy(c):
                c += 1
                continue
            s = c
            while c < self.ncl and not self.busy(c):
                c += 1
            out.append((s, c - s))
        return out

    # ---- streams: {(base record, type, name): [(record, attr)] in vcn order}

    def streams(self):
        found, parent, names = {}, {}, {}
        for no in range(self.nrec):
            rec = self.record(no)
            if rec is None or not struct.unpack_from("<H", rec, 22)[0] & 1:
                continue
            base = struct.unpack_from("<Q", rec, 32)[0] & (1 << 48) - 1 or no
            for a in self.attrs(rec):
                if a.type == 0x30:
                    parent[base] = struct.unpack_from("<Q", a.value)[0] & (1 << 48) - 1
                    names[base] = a.value[66:].decode("utf-16le", "replace")
                if a.nonres:
                    found.setdefault((base, a.type, a.name), []).append((no, a))
        for k in found:
            found[k].sort(key=lambda x: x[1].lo)
        self.parent, self.names = parent, names
        return found

    def is_system(self, base):
        for _ in range(64):
            if base == EXTEND or (base < FIRST_USER and base != 5):
                return True
            up = self.parent.get(base, base)
            if up == base:
                return False
            base = up
        return True

    # ---- the move

    def move(self, no, a, dst):
        """One step: attribute piece `a` of record `no` goes to `dst` on."""
        old = [(n, l) for n, l in a.runs if l is not None]
        total = sum(n for n, _ in old)
        new, at = [], dst
        for n, l in a.runs:
            new.append((n, None if l is None else at))
            at += 0 if l is None else n
        rec = self.record(no)
        cur = next(x for x in self.attrs(rec) if x.off == a.off)
        assert (cur.type, cur.name, cur.runs) == (a.type, a.name, a.runs)
        mp = runs_out(merge(new))
        room = a.len - a.mpo
        if len(mp) > room:  # a farther cluster number takes more bytes
            grow = -(-(len(mp) - room) // 8) * 8
            used, alloc = struct.unpack_from("<II", rec, 24)
            if used + grow > alloc:
                return False
            rec[a.off + a.len + grow : used + grow] = rec[a.off + a.len : used]
            struct.pack_into("<I", rec, 24, used + grow)
            struct.pack_into("<I", rec, a.off + 4, a.len + grow)
            room += grow
        rec[a.off + a.mpo : a.off + a.mpo + room] = mp.ljust(room, b"\0")

        self.mark(dst, total, 1)
        at = dst
        for n, l in old:
            self.d.write(at * self.cs, self.d.read(l * self.cs, n * self.cs), "data")
            at += n
        self.d.sync()
        self.put(no, fix_out(rec), "commit")
        self.d.sync()
        for n, l in old:
            self.mark(l, n, 0)
        a.runs = merge(new)
        return True


def layout(pieces):
    return merge([r for _, a in pieces for r in a.runs])


def fragments(pieces):
    """Breaks between data runs, holes aside."""
    data = [r for r in layout(pieces) if r[1] is not None]
    return len(merge(data))


def kind(pieces):
    f = pieces[0][1].flags
    return "".join(t for bit, t in ((COMPRESSED, "C"), (SPARSE, "S"), (ENCRYPTED, "E")) if f & bit)


def report(v, title):
    st = v.streams()
    user = {k: p for k, p in st.items() if not v.is_system(k[0])}
    frag = {k: p for k, p in user.items() if fragments(p) > 1}
    gaps = v.gaps()
    print(
        f"{title}: cluster={v.cs} record={v.rs} records={v.nrec} streams={len(user)} "
        f"fragmented={len(frag)} pieces={sum(fragments(p) for p in frag.values())} "
        f"split={sum(len(p) > 1 for p in user.values())} "
        f"compressed={sum('C' in kind(p) for p in user.values())} "
        f"sparse={sum('S' in kind(p) for p in user.values())} "
        f"free_runs={len(gaps)} biggest={max((n for _, n in gaps), default=0)}"
    )
    return st


def defrag(v, keep_log, shuffle):
    v.check_state()
    print("$LogFile:", v.log)
    st = report(v, "before")
    v.set_dirty(True)
    if not keep_log:
        for n, l in v.log_runs:
            v.d.write(l * v.cs, b"\xff" * (n * v.cs), "log")
        v.d.sync()
    skipped = moved = 0
    for k, pieces in sorted(st.items(), key=lambda x: x[0]):
        if v.is_system(k[0]) or (fragments(pieces) < 2 and not shuffle):
            continue
        need = sum(n for _, a in pieces for n, l in a.runs if l is not None)
        fit = [g for g in v.gaps() if g[1] >= need]
        if not need or not fit:
            skipped += need > 0
            continue
        dst = max(fit)[0] if shuffle else min(fit, key=lambda g: g[1])[0]
        # a stream split over several records moves record by record: each
        # one is a commit of its own and the attribute list never changes
        for no, a in pieces:
            n = sum(n for n, l in a.runs if l is not None)
            if n and not v.move(no, a, dst):
                skipped += 1
                break
            dst += n
            moved += 1
    v.set_dirty(False)
    print(f"commits={moved} skipped={skipped}")
    report(v, "after")


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("cmd", choices=["report", "defrag"])
    ap.add_argument("img")
    ap.add_argument("--offset", type=int)
    ap.add_argument("--keep-log", action="store_true")
    ap.add_argument("--shuffle", action="store_true")
    ap.add_argument("--trace")
    o = ap.parse_args()
    trace = [] if o.trace else None
    try:
        vol = Ntfs(o.img, o.offset, o.cmd == "defrag", trace)
        if o.cmd == "report":
            vol.check_state()
            report(vol, "report")
        else:
            defrag(vol, o.keep_log, o.shuffle)
    except Refused as e:
        sys.exit(f"refused: {e}")
    if o.trace:
        with open(o.trace, "wb") as f:
            pickle.dump(trace, f)
