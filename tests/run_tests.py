#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""End-to-end tests for the XFDefrag engine using real filesystem drivers.

The engine is run through rust/xfdefrag-json, its test driver (ADR-007 in
rust/DECISIONS.md): the --json contract of the v1.3 CLI, events on stdout,
texts for people on stderr, stdin an open pipe ("stop", or its end, stops
it).  Like the app, the engine never unmounts nor mounts (ADR-003): these
tests unmount a volume before writing to it, as the app does.

For each case an image is formatted with the system's own mkfs, mounted,
fragmented by writing files through the OS driver, and unmounted.  Then:

  check / defrag  ->  OS fsck must pass
                  ->  every file's SHA-256 must match (mounted by the OS)
                  ->  an independent reader (fsinspect.py) must agree
                      that nothing is fragmented any more

Crash tests interrupt the engine after N device writes (optionally tearing
the last write), run 'recover', and check the same invariants.

macOS: runs as a normal user (hdiutil/diskutil).
Linux: needs root (losetup, mount) and exfatprogs + dosfstools.

    cargo build --release --manifest-path rust/Cargo.toml -p xfdefrag-json
    python3 tests/run_tests.py            # full suite
    python3 tests/run_tests.py --quick    # a smaller set
    python3 tests/run_tests.py --short    # about half of --quick (macOS CI)
    python3 tests/run_tests.py --bin rust/target/debug/xfdefrag-json
"""
import argparse
import contextlib
import hashlib
import json
import os
import platform
import random
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
XFDEFRAG = os.path.join(REPO, "rust", "target", "release", "xfdefrag-json")  # see --bin
sys.path.insert(0, HERE)
import fsinspect  # noqa: E402

IS_MAC = platform.system() == "Darwin"
TIMEOUT = 1800  # s, per engine run
SKIP_DIRS = {".fseventsd", ".Spotlight-V100", ".Trashes", ".TemporaryItems",
             "System Volume Information", "lost+found"}


def run(cmd, check=True):
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=TIMEOUT)
    r.stdout = r.stdout.decode("utf-8", "replace")  # fsck may print raw 8-bit names
    if check and r.returncode != 0:
        raise RuntimeError("%s failed (%d):\n%s" % (" ".join(cmd), r.returncode, r.stdout))
    return r


# ---------------------------------------------------------------------------
# platform layer
# ---------------------------------------------------------------------------

class Image:
    def __init__(self, path):
        self.path = path
        self.dev = None
        self.mnt = None

    def attach(self, ss=None):
        """'ss': the loop device's sector size (Linux only)."""
        if IS_MAC:
            out = run(["hdiutil", "attach", "-imagekey", "diskimage-class=CRawDiskImage",
                       "-nomount", self.path]).stdout
            self.dev = re.search(r"(/dev/disk\d+)", out).group(1)
        else:
            self.dev = run(["losetup", "--show", "-f", *(["-b", str(ss)] if ss else []),
                            self.path]).stdout.strip()
        return self.dev

    def detach(self):
        if not self.dev:
            return
        for _ in range(10):
            if IS_MAC:
                r = run(["hdiutil", "detach", self.dev], check=False)
            else:
                r = run(["losetup", "-d", self.dev], check=False)
            if r.returncode == 0:
                break
            time.sleep(0.5)
        else:
            raise RuntimeError("could not detach %s: %s" % (self.dev, r.stdout))
        self.dev = None

    def raw(self):
        return self.dev.replace("/dev/disk", "/dev/rdisk") if IS_MAC else self.dev

    def mkfs(self, fs, label, spc=None, ss=None):
        # mkfs.exfat has no sector size option: it takes the device's
        self.attach(ss if fs == "exfat" else None)
        try:
            if IS_MAC:
                if fs == "exfat":
                    cmd = ["newfs_exfat", "-v", label]
                    if spc:
                        cmd += ["-c", str(spc)]
                else:
                    cmd = ["newfs_msdos", "-F", fs[3:], "-v", label]
                    if spc:
                        cmd += ["-c", str(spc)]
            else:
                if fs == "exfat":
                    cmd = ["mkfs.exfat", "-n", label]
                    if spc:
                        cmd += ["-c", str(spc * 512)]
                else:
                    cmd = ["mkfs.vfat", "-F", fs[3:], "-n", label]
                    if spc:
                        cmd += ["-s", str(spc)]
                    if ss:
                        cmd += ["-S", str(ss)]
            run(cmd + [self.raw()])
        finally:
            self.detach()

    def mount(self, readonly=False):
        """Mount the volume.  Checks that only read use readonly: on a
        read-write mount macOS writes .fseventsd."""
        self.attach()
        try:
            if IS_MAC:
                # it has failed once on a volume that fsck and fsinspect.py had
                # just passed, right after being attached: like the detach
                # above, it is tried again, and says so
                for left in reversed(range(5)):
                    r = run(["diskutil", "mount"] + (["readOnly"] if readonly else []) + [self.dev],
                            check=not left)
                    if r.returncode == 0:
                        break
                    print("diskutil could not mount %s, trying again: %s" % (self.dev, r.stdout.strip()), flush=True)
                    time.sleep(1)
                out = run(["mount"]).stdout
                m = re.search(re.escape(self.dev) + r" on (.*?) \(", out)
                self.mnt = m.group(1)
            else:
                self.mnt = tempfile.mkdtemp(prefix="xfdefrag-mnt-")
                # names are UTF-8 everywhere in these tests; vfat's default
                # iocharset depends on the kernel build
                ro = ["-o", "ro"] if readonly else []
                if run(["mount", "-o", "iocharset=utf8"] + ro + [self.dev, self.mnt],
                       check=False).returncode != 0:
                    run(["mount"] + ro + [self.dev, self.mnt])
        except Exception:
            # not mounted: callers only unmount once this returns
            if self.mnt and not IS_MAC:
                os.rmdir(self.mnt)
            self.mnt = None
            self.detach()
            raise
        return self.mnt

    def unmount(self):
        if self.mnt:
            for _ in range(10):
                if IS_MAC:
                    r = run(["diskutil", "unmount", self.dev], check=False)
                else:
                    r = run(["umount", self.mnt], check=False)
                if r.returncode == 0:
                    break
                time.sleep(0.5)
            else:
                # macOS: 'hdiutil detach' below unmounts too, and raises if it cannot
                if not IS_MAC:
                    raise RuntimeError("could not unmount %s: %s" % (self.mnt, r.stdout))
            if not IS_MAC:
                os.rmdir(self.mnt)
            self.mnt = None
        self.detach()

    def fsck(self, fs, repair=False):
        """(passed, output) of the OS fsck; 'repair': let it fix what it finds."""
        flag = "-y" if repair else "-n"
        self.attach()
        try:
            if IS_MAC:
                cmd = ["fsck_exfat" if fs == "exfat" else "fsck_msdos", flag, self.raw()]
            else:
                cmd = ["fsck.exfat" if fs == "exfat" else "fsck.vfat", flag, self.dev]
            r = run(cmd, check=False)
            ok = r.returncode == 0 and "NOT" not in r.stdout.upper().replace("NOT CLEAN", "") \
                if IS_MAC else r.returncode == 0
            return ok, r.stdout
        finally:
            self.detach()


# ---------------------------------------------------------------------------
# workload
# ---------------------------------------------------------------------------

class DiskFull(Exception):
    pass


def write_interleaved(paths, sizes, chunk, rnd):
    fhs = [open(p, "wb") for p in paths]
    left = list(sizes)
    try:
        while any(x > 0 for x in left):
            order = list(range(len(fhs)))
            rnd.shuffle(order)
            for i in order:
                if left[i] <= 0:
                    continue
                k = min(left[i], rnd.randint(chunk // 2, chunk))
                fhs[i].write(os.urandom(k))
                fhs[i].flush()
                os.fsync(fhs[i].fileno())
                left[i] -= k
    except OSError as e:
        if e.errno != 28:
            raise
        raise DiskFull() from e
    finally:
        for fh in fhs:
            try:
                fh.close()
            except OSError:
                pass


def fragment(mnt, seed, budget, cs):
    """Fill about 'budget' bytes with fragmented files."""
    rnd = random.Random(seed)
    dirs = [mnt]
    for i in range(rnd.randint(1, 4)):
        d = os.path.join(rnd.choice(dirs), "folder %d" % i)
        os.makedirs(d, exist_ok=True)
        dirs.append(d)
    names = ["data", "Disk Image", "Hard Disk 10", "very long file name with spaces and"
             " more words than eight dot three allows", "\u00e9t\u00e9 caf\u00e9", "x"]
    made = []
    counter = [0]

    def newname(ext):
        counter[0] += 1
        n = "%s %d.%s" % (rnd.choice(names), counter[0], ext)
        return os.path.join(rnd.choice(dirs), n)

    def alloc(size):
        return max(1, (size + cs - 1) // cs) * cs

    try:
        _fragment_rounds(rnd, dirs, made, newname, alloc, budget, cs)
    except (DiskFull, OSError):
        pass  # volume is full: good enough


def _fragment_rounds(rnd, dirs, made, newname, alloc, budget, cs):
    used = 0
    unit = max(cs, 16384)  # write granularity: keeps tiny-cluster volumes fast

    # round 1: small/medium files written in parallel
    while used < budget * 0.45:
        k = rnd.randint(2, 6)
        paths = [newname("bin") for _ in range(k)]
        room = int(budget * 0.45) - used
        if room <= 0:
            break
        sizes = [min(room // k, rnd.choice([0, 1, cs - 1, cs, cs + 1, rnd.randint(1, 40 * unit),
                                            rnd.randint(1, 200 * unit)])) for _ in range(k)]
        made += paths
        used += sum(alloc(x) for x in sizes)
        write_interleaved(paths, sizes, unit * rnd.randint(1, 4), rnd)
    # delete about a third to punch holes
    rnd.shuffle(made)
    for p in made[: len(made) // 3]:
        used -= alloc(os.path.getsize(p))
        os.remove(p)
    made = made[len(made) // 3:]
    # round 2: bigger files that have to fill the holes
    while used < budget * 0.85:
        k = rnd.randint(1, 3)
        paths = [newname("img") for _ in range(k)]
        sizes = [rnd.randint(10 * unit, int(budget * 0.08) + 10 * unit) for _ in range(k)]
        if used + sum(alloc(x) for x in sizes) > budget:
            break
        made += paths
        used += sum(alloc(x) for x in sizes)
        write_interleaved(paths, sizes, unit * rnd.randint(1, 8), rnd)
    # round 3: grow some existing files
    for p in rnd.sample(made, min(len(made), 5)):
        if used > budget * 0.95:
            break
        k = rnd.randint(1, 20 * unit)
        used += alloc(k)
        try:
            with open(p, "ab") as f:
                f.write(os.urandom(k))
                f.flush()
                os.fsync(f.fileno())
        except OSError as e:
            if e.errno != 28:
                raise
            raise DiskFull() from e


def manifest(mnt):
    """{path: sha256} as the OS reads it."""
    m = {}
    for root, ds, fs in os.walk(mnt):
        ds[:] = [d for d in ds if d not in SKIP_DIRS]
        rel = os.path.relpath(root, mnt)
        m[rel + "/"] = "dir"
        for f in fs:
            if f.startswith("._") or f == ".DS_Store":
                continue
            p = os.path.join(root, f)
            h = hashlib.sha256()
            with open(p, "rb") as fh:
                for blk in iter(lambda: fh.read(1 << 20), b""):
                    h.update(blk)
            m[os.path.join(rel, f)] = h.hexdigest()
    return m


def image_contents(path):
    """{path: sha256} read straight from the image by fsinspect (no OS)."""
    fs = fsinspect.FS(path)
    out = {}
    for p, isdir, size, cl, _ in fs.files():
        if p.startswith("/.fseventsd") or "/._" in p or p.endswith("/.DS_Store"):
            continue
        if isdir:
            out[p] = "dir"
            continue
        # past exFAT's ValidDataLength a file reads as zeros, whatever is on
        # disk, and xfdefrag does not copy those bytes (copy_data in defrag.rs)
        valid = min(fs.valid.get(p, size), size)
        out[p] = hashlib.sha256(fs.data(cl)[:valid] + bytes(size - valid)).hexdigest()
    return out


def norm(m):
    # macOS may decompose Unicode names; compare normalised
    import unicodedata
    return {unicodedata.normalize("NFC", k): v for k, v in m.items()}


# ---------------------------------------------------------------------------
# tests
# ---------------------------------------------------------------------------

class Skip(str):
    """Returned by a case that could not test anything here."""


class Ctx:
    def __init__(self):
        self.tmp = tempfile.mkdtemp(prefix="xfdefrag-test-")
        self.state = os.path.join(self.tmp, "state")
        os.makedirs(self.state)
        self.failures = []
        self.passed = 0
        self.skipped = 0
        self.refused = 0   # OS-corrupted volumes xfdefrag correctly refused
        self.repaired = 0

    def env(self, **kw):
        e = {k: v for k, v in os.environ.items() if not k.startswith("XFDEFRAG_")}
        e["XFDEFRAG_STATE_DIR"] = self.state
        for k, v in kw.items():
            e[k] = str(v)
        return e

    def xfdefrag(self, *a, check=True, cwd=None, pass_fds=(), **kw):
        """Run the engine with these arguments and XFDEFRAG_* variables;
        'check': its exit code must be 0."""
        r = engine(list(a), self.env(**kw), pass_fds=pass_fds, cwd=cwd)
        if check and r.returncode != 0:
            raise RuntimeError("%s failed (%d):\n%s" % (" ".join(a), r.returncode, r.out))
        return r


class OSCorrupted(Exception):
    """The OS driver itself left the volume inconsistent while we filled it."""

    def __init__(self, img, fs, report):
        super().__init__(report)
        self.img, self.fs = img, fs


def refuses_corrupt(ctx, e, keep=False):
    """xfdefrag must refuse to touch a volume the OS left corrupt."""
    img = e.img
    before = open(img.path, "rb").read()
    r1 = ctx.xfdefrag("check", img.path, check=False)
    r2 = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", check=False)
    if r1.returncode == 0 or r2.returncode == 0:
        raise AssertionError("xfdefrag accepted a volume that fsck reports as corrupt:\n%s\n%s"
                             % (e, r2.out))
    if open(img.path, "rb").read() != before:
        raise AssertionError("xfdefrag modified a corrupt volume")
    ctx.refused += 1
    if keep:
        return None
    os.remove(img.path)
    return "OS driver corrupted the volume while filling it; xfdefrag refused (correct)"


def make_case(ctx, name, fs, size_mb, spc, seed, fill=0.7, ss=None):
    path = os.path.join(ctx.tmp, name + ".img")
    with open(path, "wb") as f:
        f.truncate(size_mb << 20)
    img = Image(path)
    img.mkfs(fs, "T%d" % (seed % 100000), spc, ss)
    mnt = img.mount()
    try:
        st = os.statvfs(mnt)
        free = st.f_bavail * st.f_frsize
        cs = st.f_frsize
        fragment(mnt, seed, int(free * fill), max(cs, 512))
    finally:
        img.unmount()
    ok, out = img.fsck(fs)
    if not ok:
        # The OS driver itself damaged the volume while we filled it (seen with
        # macOS msdosfs on FAT16).  xfdefrag must refuse it and leave it alone;
        # then repair it with the OS fsck and carry on with the test.
        refuses_corrupt(ctx, OSCorrupted(img, fs, out), keep=True)
        img.fsck(fs, repair=True)
        ok, out = img.fsck(fs)
        if not ok:
            raise OSCorrupted(img, fs, out)
        ctx.repaired += 1
    # reference = what actually reached the disk (fresh mount, no caches)
    mnt = img.mount(readonly=True)
    try:
        man = norm(manifest(mnt))
    finally:
        img.unmount()
    img.contents = image_contents(img.path)
    return img, man


def verify(ctx, img, fs, man, label):
    got_img = image_contents(img.path)
    if getattr(img, "contents", None) is not None and got_img != img.contents:
        diff = [k for k in set(got_img) | set(img.contents)
                if got_img.get(k) != img.contents.get(k)]
        raise AssertionError("%s: image contents differ (raw comparison): %s" % (label, diff[:5]))
    ok, out = img.fsck(fs)
    if not ok:
        raise AssertionError("%s: fsck failed:\n%s" % (label, out))
    mnt = img.mount(readonly=True)
    try:
        got = norm(manifest(mnt))
    finally:
        img.unmount()
    if got != man:
        missing = set(man) - set(got)
        extra = set(got) - set(man)
        changed = [k for k in man if k in got and man[k] != got[k]]
        raise AssertionError("%s: content mismatch: missing=%s extra=%s changed=%s" % (
            label, sorted(missing)[:5], sorted(extra)[:5], changed[:5]))
    insp = fsinspect.FS(img.path)
    files = insp.files()
    frag = [f[0] for f in files if len(fsinspect.extents(f[3])) > 1 and
            (fs == "exfat" or not f[1])]
    unflag = [f[0] for f in files if fs == "exfat" and len(fsinspect.extents(f[3])) == 1 and
              f[3] and not f[4]]
    # fsck.exfat -n passes a dirty volume, and Image.fsck ignores "NOT CLEAN" on macOS
    assert not is_dirty(img.path), "%s: left marked dirty" % label
    return frag, unflag


def case_defrag(ctx, fs, size_mb, spc, seed, extra=()):
    label = "%s-%dM-spc%s-seed%d%s" % (fs, size_mb, spc, seed, "".join(extra))
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    shutil.copyfile(img.path, img.path + ".orig")
    files0 = fsinspect.FS(img.path).files()
    before = [f for f in files0 if len(fsinspect.extents(f[3])) > 1]
    r = ctx.xfdefrag("check", img.path)
    ev1(r.events, "fragmentation")
    r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", *extra)
    frag, unflag = verify(ctx, img, fs, man, label)
    if frag and "not_defragmented" not in codes(r.events, "warning"):
        raise AssertionError("%s: still fragmented: %s\n%s" % (label, frag[:5], r.out))
    if unflag and "--keep-chains" not in extra:
        raise AssertionError("%s: contiguous files without NoFatChain: %s" % (label, unflag[:5]))
    if "--keep-chains" in extra:
        # the user asked us to leave NoFatChain alone: no file may gain or lose it
        had = {f[0] for f in files0 if f[4]}
        has = {f[0] for f in fsinspect.FS(img.path).files() if f[4]}
        if had != has:
            raise AssertionError("%s: --keep-chains changed NoFatChain: gained %s, lost %s" % (
                label, sorted(has - had)[:5], sorted(had - has)[:5]))
    r2 = ctx.xfdefrag("defrag", img.path, "-y", "--no-map",
                    *[x for x in extra if x != "-c"])
    if not ev1(r2.events, "plan")["nothing_to_do"] and not frag:
        raise AssertionError("%s: second run was not a no-op:\n%s" % (label, r2.out))
    os.remove(img.path)
    os.remove(img.path + ".orig")
    return "%d fragmented before, %d after" % (len(before), len(frag))


def fat_copies_equal(path):
    """False only for a FAT image whose FAT copies on disk differ."""
    insp = fsinspect.FS(path)
    if insp.kind == "exfat":
        return True
    fatsz = insp.fatsz * insp.ss
    fats = [insp.read((insp.rsvd * insp.ss) + k * fatsz, fatsz) for k in range(insp.nf)]
    return all(f == fats[0] for f in fats)


def dirty_flags(path):
    """(offset, bit, set_means_dirty) of every place the volume's dirty state
    is kept.  exFAT: VolumeDirty in VolumeFlags; FAT32: the "clean shutdown"
    bit of FAT[1], in every copy of the FAT."""
    insp = fsinspect.FS(path)
    if insp.kind == "exfat":
        return [(106, 0x02, True)]
    return [((insp.rsvd + k * insp.fatsz) * insp.ss + 7, 0x08, False) for k in range(insp.nf)]


def is_dirty(path, every=False):
    """Whether the image is marked dirty (with 'every': in every FAT copy)."""
    states = []
    with open(path, "rb") as f:
        for off, bit, set_means_dirty in dirty_flags(path):
            f.seek(off)
            states.append(bool(f.read(1)[0] & bit) == set_means_dirty)
    return (bool(states) and all(states)) if every else any(states)


def set_dirty(path, on):
    """Set or clear the dirty state (cleared, as macOS does when it mounts
    a drive and the drive is then unmounted cleanly); return whether every
    copy was dirty before."""
    was = is_dirty(path, every=True)
    with open(path, "r+b") as f:
        for off, bit, set_means_dirty in dirty_flags(path):
            f.seek(off)
            a = f.read(1)[0]
            f.seek(off)
            f.write(bytes([a | bit if on == set_means_dirty else a & ~bit]))
    return was


def case_crash(ctx, fs, size_mb, spc, seed, torn, elsewhere=False, ss=None):
    """Interrupt a defrag after N device writes, recover, verify.  With
    'elsewhere' the recovery runs without this computer's journal, as on
    another computer: only the copy kept on the volume is available.
    'ss': sector size (Linux only), e.g. 4096 as on 4Kn drives."""
    if ss and IS_MAC:
        return Skip("sector size option is Linux only")
    label = "crash-%s-%dM-seed%d%s%s%s" % (fs, size_mb, seed, "-torn" if torn else "",
                                           "-elsewhere" if elsewhere else "",
                                           "-ss%d" % ss if ss else "")
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, ss=ss)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    if elsewhere:
        # An earlier, successful run leaves its old journal records in the
        # clusters the next run's on-volume journal will likely reuse; they
        # must never be mistaken for the interrupted run's.  Overwriting a
        # file with its own contents is such a run that changes nothing.
        insp = fsinspect.FS(img.path)
        f = min((f for f in insp.files() if not f[1] and f[2] > 0), key=lambda f: f[2])
        tmpf = os.path.join(ctx.tmp, "same-content")
        with open(tmpf, "wb") as fh:
            fh.write(insp.data(f[3])[:f[2]])
        ctx.xfdefrag("copy", "-y", "--overwrite", tmpf, "%s:%s" % (img.path, f[0]))
        os.remove(tmpf)
    pristine = img.path + ".orig"
    shutil.copyfile(img.path, pristine)
    n, a, b = 1, 1, 2
    tried = 0
    while True:
        shutil.copyfile(pristine, img.path)
        kw = {"XFDEFRAG_CRASH_AFTER": n}
        if torn:
            kw["XFDEFRAG_CRASH_TORN"] = 1
        r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", "-c", check=False, **kw)
        if r.returncode == 0:
            break
        if r.returncode != 99:
            raise AssertionError("%s: crash run exited %d:\n%s" % (label, r.returncode, r.out))
        if elsewhere:
            shutil.rmtree(ctx.state)
            os.makedirs(ctx.state)
        same = fat_copies_equal(img.path)
        rr = ctx.xfdefrag("recover", img.path, check=False)
        if rr.returncode != 0:
            raise AssertionError("%s: recover after %d writes failed:\n%s" % (label, n, rr.out))
        rec = ev1(rr.events, "recover")
        # 'resynced' means copies that had diverged, not the FAT sectors
        # recovery itself changed
        if same and rec.get("resynced"):
            raise AssertionError("%s: recover after %d writes reported a FAT resync, but the "
                                 "copies were identical:\n%s" % (label, n, rr.out))
        if elsewhere and not rec["found"]:
            # cut off before the journal file existed, or after it was removed
            # but before the volume was marked clean: only the dirty flag
            # had been set, which fsck clears.  If the cut came after the
            # journal file's clusters were reserved but before its entry was
            # written, fsck saves that chain as a file of its own: delete it.
            assert rec["dirty"], (label, n, rr.out)
            img.fsck(fs, repair=True)
            mnt = img.mount()
            try:
                for e in os.listdir(mnt):
                    p = os.path.join(mnt, e)
                    if re.fullmatch(r"(?i)(FSCK\d+\.REC|FILE\d+\.CHK)", e):
                        os.remove(p)
                    elif e.upper() == "LOST.DIR" and os.path.isdir(p):
                        shutil.rmtree(p)
            finally:
                img.unmount()
        elif is_dirty(img.path):
            raise AssertionError("%s: recover after %d writes left the volume marked dirty:\n%s"
                                 % (label, n, rr.out))
        verify(ctx, img, fs, man, "%s after crash at write %d" % (label, n))
        # finishing the job afterwards must work too
        ctx.xfdefrag("defrag", img.path, "-y", "--no-map")
        verify(ctx, img, fs, man, "%s re-run after crash at write %d" % (label, n))
        tried += 1
        a, b = b, a + b
        n = a + random.Random(seed + n).randint(0, a // 3)
    os.remove(pristine)
    os.remove(img.path)
    if not tried:
        return Skip("defrag made no writes")
    return "%d crash points survived" % tried


def case_select(ctx, fs, size_mb, spc, seed):
    """Defragment one file, named the way a user would: on macOS by its path
    on the mounted volume in Finder's (decomposed) Unicode form, on Linux with -f."""
    import unicodedata
    label = "select-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    files = fsinspect.FS(img.path).files()
    frag = sorted((f for f in files if not f[1] and len(fsinspect.extents(f[3])) > 1),
                  key=lambda f: -f[2])
    if not frag:
        os.remove(img.path)
        return Skip("nothing fragmented")
    target = frag[0][0]
    whole = {f[0] for f in files if len(fsinspect.extents(f[3])) <= 1}
    if IS_MAC:
        # the engine reads a mounted volume live for a dry run; writing needs
        # it unmounted, which is the app's job (ADR-003), so the run itself
        # goes by -f on the image below
        mnt = img.mount(readonly=True)
        try:
            p = unicodedata.normalize("NFD", mnt + target)
            r = ctx.xfdefrag("defrag", p, "-n")
        finally:
            img.unmount()
        assert ev1(r.events, "plan")["defragment"] == 1, r.out
    r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", "-f", target.upper())
    assert ev1(r.events, "plan")["defragment"] == 1, r.out
    left, _ = verify(ctx, img, fs, man, label)
    after = fsinspect.FS(img.path).files()
    pieces = {f[0]: len(fsinspect.extents(f[3])) for f in after}
    assert pieces[target] == 1, "%s still in %d pieces" % (target, pieces[target])
    split = [k for k in whole if pieces.get(k, 1) > 1]
    assert not split, "files split while making room: %s" % split[:5]
    os.remove(img.path)
    return "%s now in one piece (%d other fragmented files not selected)" % (
        target.split("/")[-1][:30], len(frag) - 1)


def case_args(ctx, fs, size_mb, spc, seed):
    """Device plus a path inside the (unmounted) volume, typed in every
    possible way, from a directory where that name does not exist."""
    label = "args-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    files = fsinspect.FS(img.path).files()
    frag = sorted((f for f in files if not f[1] and len(fsinspect.extents(f[3])) > 1),
                  key=lambda f: -f[2])
    if not frag:
        os.remove(img.path)
        return Skip("nothing fragmented")
    target = frag[0][0]           # "/folder 0/Disk Image 12.img"
    rel = target.lstrip("/")      # as typed, without the leading slash
    elsewhere = tempfile.mkdtemp(dir=ctx.tmp)
    forms = [["-f", "-n", rel, img.path], [img.path, "-f", "-n", rel], [img.path, rel, "-n"],
             ["-n", rel, img.path], ["defrag", img.path, "-f", target, "-n"]]
    for form in forms:
        r = ctx.xfdefrag(*form, cwd=elsewhere)
        res = ev1(r.events, "result")
        assert res["dry_run"] and res["defragmented"] == 1, (form, r.out)
    r = ctx.xfdefrag(img.path, "-n", "no such file.img", cwd=elsewhere, check=False)
    assert r.returncode != 0 and codes(r.events) == ["no_such_file"] and \
        "no such file or folder on the volume" in messages(r.events), r.out
    ctx.xfdefrag(img.path, "-f", rel, "-y", "--no-map", cwd=elsewhere)
    verify(ctx, img, fs, man, label)
    pieces = {f[0]: len(fsinspect.extents(f[3])) for f in fsinspect.FS(img.path).files()}
    assert pieces[target] == 1, "%s still in %d pieces" % (target, pieces[target])
    os.remove(img.path)
    return "%d command forms, then defragmented %s" % (len(forms), target.split("/")[-1][:24])


def mbr_image(size, entries):
    """'size' bytes that start with an MBR of these (type, first LBA, sectors)."""
    m = bytearray(size)
    for k, (typ, lba, cnt) in enumerate(entries):
        e = 446 + 16 * k
        m[e + 4] = typ
        m[e + 8:e + 16] = struct.pack("<II", lba, cnt)
    m[510:512] = b"\x55\xaa"
    return m


def cli_guards_linux(ctx, label):
    """Linux's own plat_device_of and plat_partition_of: a copy whose source
    is on the destination drive, and a path on a partition given with the
    whole disk as DEVICE, are refused (exit 2) before the drive is opened,
    so the app does not unmount it for nothing.  p1 is FAT, p2 ext4 (defrag
    -f cannot help a source there)."""
    part = Image(os.path.join(ctx.tmp, label + "-part.img"))
    with open(part.path, "wb") as f:
        f.write(mbr_image(1 << 20, [(0x0C, 2048, (16 << 20) // 512),
                                    (0x83, 2048 + 32768, (8 << 20) // 512)]))
        f.truncate(25 << 20)
    disk = part.dev = run(["losetup", "-P", "--show", "-f", part.path]).stdout.strip()
    mnts = []
    try:
        if shutil.which("udevadm"):  # it can take the nodes away and create them again
            run(["udevadm", "settle"])
        for _ in range(50):  # udev may take a moment to create the nodes
            if os.path.exists(disk + "p2"):
                break
            time.sleep(0.1)
        run(["mkfs.vfat", "-n", "PART", disk + "p1"])
        run(["mkfs.ext4", "-q", disk + "p2"])
        for p in ("p1", "p2"):
            mnts.append(tempfile.mkdtemp(prefix="xfdefrag-mnt-"))
            run(["mount", disk + p, mnts[-1]])
        fat, ext = (os.path.join(m, "x.bin") for m in mnts)
        for path in (fat, ext):
            with open(path, "wb") as f:
                f.write(b"x")
        for src, said in ((fat, "defragment the drive to put it in one piece"),
                          (ext, "copy it to another drive first")):
            r = ctx.xfdefrag("copy", src, disk + ":/x", check=False)
            assert r.returncode == 2 and codes(r.events) == ["source_on_dest"] and \
                said in messages(r.events), (src, r.out)
        for form in (["-f", fat, disk], [disk, fat], [fat, disk]):
            r = ctx.xfdefrag(*form, "-n", check=False)
            assert r.returncode == 2 and "a partition of" in messages(r.events), (form, r.out)
        for m in mnts:
            assert os.path.ismount(m), "%s: unmounted for a refused run" % m
    finally:
        for m in mnts:
            run(["umount", m], check=False)
            os.rmdir(m)
        part.detach()
    os.remove(part.path)
    return "copy from a partition of the destination drive and a path on a partition " \
        "of DEVICE refused"


def case_cli(ctx, fs, size_mb, spc, seed):
    """Arguments that name a file on a mounted volume that has just been
    written to (so it is flagged dirty while mounted): '-f -n FILE' reads it
    live; 'FILE -y' is refused (error 'mounted': the engine never unmounts,
    ADR-003); then, as the app does, the volume is unmounted and the device
    opened and handed over with --fd, and 'check FILE' on the mounted volume
    shows the file in one piece.  Then the usage errors that must come
    before the drive is opened: a copy whose source is on the destination
    drive, and a path on a partition given with the whole disk as DEVICE.
    Linux runs only these refusals: its mounted-volume forms need an
    unmounted device."""
    label = "cli-%s-%dM-seed%d" % (fs, size_mb, seed)
    if not IS_MAC:
        return cli_guards_linux(ctx, label)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, fill=0.4)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    mnt = img.mount()
    try:
        big = [os.path.join(mnt, "fragged", n) for n in ("ubuntu-26.04.1-desktop-amd64.iso", "b.iso")]
        os.makedirs(os.path.dirname(big[0]), exist_ok=True)
        write_interleaved(big, [6 << 20, 4 << 20], 64 << 10, random.Random(seed))
        man = norm(manifest(mnt))
        r = ctx.xfdefrag("-f", "-n", big[0])
        res = ev1(r.events, "result")
        assert res["dry_run"] and res["defragmented"] == 1, r.out
        r = ctx.xfdefrag(big[0], "-y", "--no-map", check=False)
        assert r.returncode == 1 and codes(r.events) == ["mounted"], r.out
        assert os.path.ismount(mnt), "unmounted by the engine"
        run(["diskutil", "unmount", img.dev])
        fd = os.open(img.raw(), os.O_RDWR)
        try:
            r = ctx.xfdefrag("defrag", "-y", "-f", big[0][len(mnt):], "--fd", str(fd), img.dev,
                             pass_fds=(fd,))
        finally:
            os.close(fd)
        assert ev1(r.events, "result")["defragmented"] == 1, r.out
        run(["diskutil", "mount", img.dev])
        mnt = img.mnt = re.search(re.escape(img.dev) + r" on (.*?) \(",
                                  run(["mount"]).stdout).group(1)
        big = [os.path.join(mnt, "fragged", os.path.basename(b)) for b in big]
        r = ctx.xfdefrag("check", big[0])
        f = ev1(r.events, "file")
        assert f["path"].endswith("ubuntu-26.04.1-desktop-amd64.iso") and f["pieces"] == 1, r.out
        # the drive would be unmounted before the source is read
        for dst in (os.path.join(mnt, "copy.iso"), img.dev + ":/copy.iso"):
            r = ctx.xfdefrag("copy", big[1], dst, check=False)
            assert r.returncode == 2 and codes(r.events) == ["source_on_dest"] and \
                "is on the destination drive" in messages(r.events), (dst, r.out)
            assert os.path.ismount(mnt), "%s: unmounted for a refused copy" % dst
    finally:
        img.unmount()
    img.contents = None  # the volume was written through the OS after the baseline
    verify(ctx, img, fs, man, label)
    os.remove(img.path)
    # a path on a partition, with the whole disk as DEVICE: one refusal
    # whatever the order, and the partition stays mounted
    part = Image(os.path.join(ctx.tmp, label + "-part.img"))
    with open(part.path, "wb") as f:
        f.write(mbr_image(1 << 20, [(0x0C, 2048, (16 << 20) // 512)]))
        f.truncate(17 << 20)
    disk = part.attach()
    try:
        run(["newfs_msdos", "-v", "PART", part.raw() + "s1"])
        run(["diskutil", "mount", disk + "s1"], check=False)  # may be mounted already
        pmnt = re.search(re.escape(disk + "s1") + r" on (.*?) \(", run(["mount"]).stdout).group(1)
        inside = os.path.join(pmnt, "x.bin")
        with open(inside, "wb") as f:
            f.write(b"x")
        for form in (["-f", inside, disk], [disk, inside], [inside, disk]):
            r = ctx.xfdefrag(*form, "-n", check=False)
            assert r.returncode == 2 and "a partition of" in messages(r.events), (form, r.out)
            assert os.path.ismount(pmnt), "%s: unmounted for a refused run" % form
    finally:
        part.detach()
    os.remove(part.path)
    return "-f -n and check on a mounted, dirty volume, defrag refused there and run " \
        "with --fd once unmounted; copy from it and a path on a partition of DEVICE refused"


def case_copy(ctx, fs, size_mb, spc, seed):
    """xfdefrag copy: names, short-name aliases, folder growth, overwrite."""
    label = "copy-%s-%dM-spc%d" % (fs, size_mb, spc)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, fill=0.25)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    rnd = random.Random(seed)
    srcdir = os.path.join(ctx.tmp, label + "-src")
    os.makedirs(srcdir, exist_ok=True)
    expect = {}

    def src(name, size):
        p = os.path.join(srcdir, name)
        with open(p, "wb") as f:
            f.write(os.urandom(size))
        return p

    cs = 512 * spc
    jobs = [("/Disk Image 1.44MB.img", 1474560), ("/README.TXT", 1000),
            ("/readme.txt.bak", 3 * cs), ("/Mixed Case Name With Spaces.img", 2 * 1024 * 1024),
            ("/été ☃ snow.img", 5 * cs + 7), ("/empty.bin", 0),
            ("/name.with.many.dots.tar.gz", cs), ("/LONGFILENAME1.BIN", cs),
            ("/LONGFILENAME2.BIN", cs)]
    # many entries in one new folder forces it to grow
    os.makedirs(os.path.join(srcdir, "x"), exist_ok=True)
    mnt = img.mount()
    try:
        os.makedirs(os.path.join(mnt, "Growing Folder"), exist_ok=True)
    finally:
        img.unmount()
    for i in range(40):
        jobs.append(("/Growing Folder/file number %02d with a long name.bin" % i, rnd.randint(0, 3 * cs)))
    for dst, size in jobs:
        p = src("f%d" % len(expect), size)
        ctx.xfdefrag("copy", p, img.path + ":" + dst)
        expect[dst] = hashlib.sha256(open(p, "rb").read()).hexdigest()
    # IMAGE:/PATH relative to the current folder, not taken for a host path
    p = src("rel", cs + 3)
    ctx.xfdefrag("copy", p, os.path.basename(img.path) + ":/relative.bin",
                 cwd=os.path.dirname(img.path))
    expect["/relative.bin"] = hashlib.sha256(open(p, "rb").read()).hexdigest()
    # copy goes without --yes (it would ask only to repair an interrupted run)
    p = src("json", 2 * cs)
    rc, ev, _ = xjson(ctx, "copy", p, img.path + ":/json copy.bin")
    assert rc == 0 and ev1(ev, "copy")["size"] == 2 * cs, (rc, ev[-3:])
    expect["/json copy.bin"] = hashlib.sha256(open(p, "rb").read()).hexdigest()
    # refusing to clobber, then overwriting
    p = src("over", 3 * 1024 * 1024 + 5)
    r = ctx.xfdefrag("copy", p, img.path + ":/readme.TXT.BAK", check=False)
    assert r.returncode != 0 and codes(r.events) == ["exists"], r.out
    ctx.xfdefrag("copy", p, img.path + ":/readme.TXT.BAK", "--overwrite")
    expect["/readme.txt.bak"] = hashlib.sha256(open(p, "rb").read()).hexdigest()
    r = ctx.xfdefrag("copy", p, img.path + ":/no such folder/x.bin", check=False)
    assert r.returncode != 0 and codes(r.events) == ["no_such_file"], r.out
    r = ctx.xfdefrag("copy", p, img.path + ":/bad:name", check=False)
    assert r.returncode != 0 and codes(r.events) == ["invalid_name"], r.out

    ok, out = img.fsck(fs)
    if not ok:
        raise AssertionError("%s: fsck failed after copy:\n%s" % (label, out))
    assert not is_dirty(img.path), "%s: copy left the volume marked dirty" % label
    insp = fsinspect.FS(img.path)
    files = {f[0]: f for f in insp.files()}
    for dst, h in expect.items():
        key = next((k for k in files if k.lower() == dst.lower()), None)
        assert key, "%s missing from the image" % dst
        f = files[key]
        assert hashlib.sha256(insp.data(f[3])[:f[2]]).hexdigest() == h, dst + " differs"
        assert len(fsinspect.extents(f[3])) <= 1, dst + " is fragmented"
    # the existing files are untouched, read from the image
    got_img = image_contents(img.path)
    for k, v in img.contents.items():
        assert got_img.get(k) == v, "pre-existing %s changed (raw comparison)" % k
    mnt = img.mount(readonly=True)
    try:
        got = norm(manifest(mnt))
    finally:
        img.unmount()
    import unicodedata
    for dst, h in expect.items():
        k = unicodedata.normalize("NFC", "." + dst if dst.count("/") == 1 else dst.lstrip("/"))
        k = k if k in got else next((x for x in got if x.lower() == k.lower()), k)
        assert got.get(k) == h, "%s: wrong content via the OS (%s)" % (dst, k)
    # the existing files are untouched
    for k, v in man.items():
        assert got.get(k) == v, "pre-existing %s changed" % k
    os.remove(img.path)
    return "%d files copied" % len(expect)


def case_copy_grow(ctx, size_mb, spc):
    """A full exFAT sub-folder right before the free area grows in place when
    a file is copied into it: the space set aside for the file is the end of
    that free run, so it must not push the folder elsewhere (a whole rewrite,
    or no room at all when that run is the only one big enough)."""
    label = "copygrow-exfat-%dM-spc%d" % (size_mb, spc)
    path = os.path.join(ctx.tmp, label + ".img")
    with open(path, "wb") as f:
        f.truncate(size_mb << 20)
    img = Image(path)
    img.mkfs("exfat", "GROW", spc)
    mnt = img.mount()
    try:
        os.mkdir(os.path.join(mnt, "D"))
    finally:
        img.unmount()

    def folder():
        return next(f[3] for f in fsinspect.FS(path).files() if f[0] == "/D")

    before = folder()
    insp = fsinspect.FS(path)
    if exfat_used(path)[before[-1] + 1 - 2]:
        return Skip("the OS put the folder before a used cluster")
    src = os.path.join(ctx.tmp, label + ".src")
    open(src, "wb").close()
    # empty files with short names take 3 entries each: fill the folder
    for i in range(len(before) * insp.cs // 32 // 3):
        ctx.xfdefrag("copy", src, "%s:/D/e%02d" % (path, i))
    with open(src, "wb") as f:
        f.write(os.urandom(16 * insp.cs))
    ctx.xfdefrag("copy", src, path + ":/D/big.bin")
    after = folder()
    assert after == list(range(before[0], before[0] + len(before) + 1)), \
        "folder moved or split: %s -> %s" % (fsinspect.extents(before), fsinspect.extents(after))
    ok, out = img.fsck("exfat")
    assert ok, out
    assert not is_dirty(path)
    os.remove(src)
    os.remove(path)
    return "folder grew in place at cluster %d" % before[0]


def case_copy_grow_exact(ctx, size_mb, spc):
    """On a nearly full exFAT volume, a full one-cluster sub-folder is
    followed by a one-cluster free run, and the only other free run is one
    cluster too.  Copying a one-cluster file into the folder must still
    work: the folder grows in place and the file takes the other run.  (The
    run after the folder is the one set aside for the file, and moving the
    folder needs two clusters in a row, which are not there.)"""
    label = "copyexact-exfat-%dM-spc%d" % (size_mb, spc)
    path = os.path.join(ctx.tmp, label + ".img")
    with open(path, "wb") as f:
        f.truncate(size_mb << 20)
    img = Image(path)
    img.mkfs("exfat", "EXACT", spc)
    mnt = img.mount()
    try:
        os.mkdir(os.path.join(mnt, "D"))
    finally:
        img.unmount()

    def where(name):
        return next(f[3] for f in fsinspect.FS(path).files() if f[0] == name)

    d = where("/D")
    insp = fsinspect.FS(path)
    cs, end = insp.cs, insp.ncl + 2
    one, empty, big = (os.path.join(ctx.tmp, label + x) for x in (".one", ".empty", ".big"))
    with open(one, "wb") as f:
        f.write(os.urandom(cs))
    open(empty, "wb").close()
    # the layout: D, free, B, free, C up to the end of the volume
    ctx.xfdefrag("copy", one, path + ":/A")
    if len(d) != 1 or where("/A") != [d[0] + 1]:
        return Skip("the OS did not put a one-cluster folder right before the free space")
    nb = (end - d[0] - 2) // 2
    with open(big, "wb") as f:
        f.write(os.urandom(nb * cs))
    ctx.xfdefrag("copy", big, path + ":/B")
    ctx.xfdefrag("copy", one, path + ":/G")
    with open(big, "wb") as f:
        f.write(os.urandom((end - d[0] - 3 - nb) * cs))
    ctx.xfdefrag("copy", big, path + ":/C")
    ctx.xfdefrag("copy", "--overwrite", empty, path + ":/A")
    ctx.xfdefrag("copy", "--overwrite", empty, path + ":/G")
    gap = d[0] + 2 + nb
    assert (where("/B"), where("/C")) == (list(range(d[0] + 2, gap)), list(range(gap + 1, end))), \
        "layout not as planned"
    # empty files with short names take 3 entries each: fill the folder
    for i in range(cs // 32 // 3):
        ctx.xfdefrag("copy", empty, "%s:/D/e%02d" % (path, i))
    ctx.xfdefrag("copy", one, path + ":/D/f")
    assert where("/D") == [d[0], d[0] + 1], "folder moved: %s" % where("/D")
    assert where("/D/f") == [gap], where("/D/f")
    ok, out = img.fsck("exfat")
    assert ok, out
    assert not is_dirty(path)
    assert image_contents(path)["/D/f"] == hashlib.sha256(open(one, "rb").read()).hexdigest()
    for p in (one, empty, big, path):
        os.remove(p)
    return "folder grew in place at cluster %d, file at %d" % (d[0] + 1, gap)


def entry_of(path, name):
    """fsinspect's record of 'name' in the image."""
    return next(f for f in fsinspect.FS(path).files() if f[0] == name)


def exfat_used(path):
    """An exFAT image's allocation bitmap: [c - 2] is cluster c."""
    insp = fsinspect.FS(path)
    root = insp.data(insp.chain(insp.root))
    bm = next(i for i in range(0, len(root), 32) if root[i] == 0x81)
    bmc = struct.unpack_from("<I", root, bm + 20)[0]
    bits = insp.read(insp.heap + (bmc - 2) * insp.cs, (insp.ncl + 7) // 8)
    return [bits[i // 8] >> (i % 8) & 1 for i in range(insp.ncl)]


def exfat_root_set(path, name, edit):
    """Apply edit(entries) to the entry set of 'name' (at most 15 characters)
    in an exFAT image's root folder, then fix the set's checksum."""
    fs = fsinspect.FS(path)
    cl = fs.chain(fs.root)
    root = fs.data(cl)
    u = name.encode("utf-16-le")
    i = next(i for i in range(0, len(root), 32) if root[i] == 0x85 and
             root[i + 35] == len(name) and root[i + 66:i + 66 + len(u)] == u)
    ent = bytearray(root[i:i + 32 * (root[i + 1] + 1)])
    edit(ent)
    struct.pack_into("<H", ent, 2, fsinspect.FS.checksum(ent))
    with open(path, "r+b") as f:
        f.seek(fs.heap + (cl[i // fs.cs] - 2) * fs.cs + i % fs.cs)
        f.write(ent)


def exfat_name_hash(name):
    """An exFAT NameHash, over the up-cased name."""
    h = 0
    for c in name.upper().encode("utf-16-le"):
        h = (((h & 1) << 15) | (h >> 1)) + c & 0xFFFF
    return h


def exfat_empty_set(name):
    """The 3-entry set of an empty file named 'name' (at most 15 characters)."""
    e = bytearray(96)
    e[0], e[1], e[4] = 0x85, 2, 0x20
    e[32], e[33], e[35] = 0xC0, 0x01, len(name)
    struct.pack_into("<H", e, 36, exfat_name_hash(name))
    e[64] = 0xC1
    e[66:66 + 2 * len(name)] = name.encode("utf-16-le")
    struct.pack_into("<H", e, 2, fsinspect.FS.checksum(e))
    return bytes(e)


def case_copy_dir_crash(ctx, layout, torn):
    """'copy' into a full one-cluster exFAT sub-folder, cut after every
    write: each time 'recover' must leave a volume that fsck accepts, not
    marked dirty, the other files as they were and the new file absent or
    whole.  The folder uses its FAT chain, as another OS or --keep-chains
    leaves it, except in 'linked-nofat'.  'after': the cluster after it is
    free, so it grows in place (the link to that cluster must be part of
    the commit: written before it, a cut leaves a chain longer than the
    folder, which recovery cannot open); 'moved': that cluster is used, so
    the folder is copied to two free clusters in a row (and read back);
    'linked', 'linked-nofat': only single clusters are free, so one is
    linked to the folder, which from then on uses its FAT chain."""
    label = "copydir-%s%s" % (layout, "-torn" if torn else "")
    path = os.path.join(ctx.tmp, label + ".img")
    with open(path, "wb") as f:
        f.truncate(8 << 20)
    img = Image(path)
    img.mkfs("exfat", "DIR", 128)  # 64 KiB clusters: few enough to fill one by one
    cs = fsinspect.FS(path).cs
    one, empty = os.path.join(ctx.tmp, label + ".one"), os.path.join(ctx.tmp, label + ".empty")
    open(empty, "wb").close()
    # the folder: a one-cluster file of empty files' entry sets (3 entries
    # each, so at most 2 entries stay free), then marked a folder
    sets = b"".join(exfat_empty_set("F%04d" % i) for i in range(cs // 96))
    with open(one, "wb") as f:
        f.write(sets + bytes(cs - len(sets)))
    nofat = layout == "linked-nofat"
    ctx.xfdefrag("copy", *(() if nofat else ("--keep-chains",)), one, path + ":/D")
    exfat_root_set(path, "D", lambda e: struct.pack_into("<H", e, 4, 0x10))
    d = entry_of(path, "/D")
    assert len(d[3]) == 1 and d[4] == nofat, d
    d0 = d[3][0]
    with open(one, "wb") as f:
        f.write(os.urandom(cs))
    if layout == "moved":
        ctx.xfdefrag("copy", one, path + ":/B")
        assert entry_of(path, "/B")[3] == [d0 + 1], "layout not as planned"
    elif layout != "after":
        # fill the volume one cluster at a time, then free every other one
        k = 0
        while ctx.xfdefrag("copy", one, "%s:/L%03d" % (path, k), check=False).returncode == 0:
            k += 1
        for i in range(1, k, 2):
            ctx.xfdefrag("copy", "--overwrite", empty, "%s:/L%03d" % (path, i))
        used = exfat_used(path)
        assert used[d0 + 1 - 2] and not any(not a and not b for a, b in zip(used, used[1:])), \
            "layout not as planned: two free clusters in a row"
    ok, out = img.fsck("exfat")
    assert ok, out
    pristine = path + ".orig"
    shutil.copyfile(path, pristine)
    before = image_contents(path)
    h = hashlib.sha256(open(one, "rb").read()).hexdigest()
    if layout == "moved":
        # the folder's copy is read back like any data: on a drive that does
        # not keep what was written it stays where it was
        r = ctx.xfdefrag("copy", one, path + ":/D/NEW.BIN", check=False,
                         XFDEFRAG_CORRUPT_READBACK=1)
        assert r.returncode == 1 and codes(r.events) == ["io"] and \
            "verification failed" in messages(r.events), r.out
        assert entry_of(path, "/D")[3] == [d0] and image_contents(path) == before, \
            "folder moved though its copy did not read back right"
        ok, out = img.fsck("exfat")
        assert ok, out
    n = 0
    while True:
        n += 1
        shutil.copyfile(pristine, path)
        kw = {"XFDEFRAG_CRASH_AFTER": n}
        if torn:
            kw["XFDEFRAG_CRASH_TORN"] = 1
        r = ctx.xfdefrag("copy", one, path + ":/D/NEW.BIN", check=False, **kw)
        if r.returncode == 0:
            break
        if r.returncode != 99:
            raise AssertionError("%s: crash run exited %d:\n%s" % (label, r.returncode, r.out))
        rr = ctx.xfdefrag("recover", path, check=False)
        if rr.returncode != 0:
            raise AssertionError("%s: recover after %d writes failed:\n%s" % (label, n, rr.out))
        if is_dirty(path):
            raise AssertionError("%s: recover after %d writes left the volume marked dirty:\n%s"
                                 % (label, n, rr.out))
        ok, out = img.fsck("exfat")
        if not ok:
            raise AssertionError("%s: fsck failed after crash at %d:\n%s" % (label, n, out))
        got = image_contents(path)
        new = got.pop("/D/NEW.BIN", None)
        if got != before:
            raise AssertionError("%s: existing files changed after crash at %d" % (label, n))
        if new not in (None, h):
            raise AssertionError("%s: half-written file visible after crash at %d" % (label, n))
    ok, out = img.fsck("exfat")
    assert ok, out
    assert not is_dirty(path)
    got = image_contents(path)
    assert got.pop("/D/NEW.BIN") == h and got == before, label + ": wrong contents"
    d = entry_of(path, "/D")
    if layout == "after":
        assert d[3] == [d0, d0 + 1], "folder did not grow in place: %s" % d[3]
    elif layout == "moved":
        assert d[3] == [d[3][0], d[3][0] + 1] and d0 not in d[3], "folder not moved: %s" % d[3]
    else:
        assert d[3][0] == d0 and len(d[3]) == 2 and not d[4], "no cluster linked: %s" % (d,)
    for p in (one, empty, pristine, path):
        os.remove(p)
    return "%d crash points survived; folder at %s" % (n - 1, fsinspect.extents(d[3]))


def case_copy_start(ctx, fs, size_mb, spc):
    """copy --start: the file goes exactly where it was asked to, also when
    the full root folder would grow into that place or the journal would take
    it (the end of the last free run), and wherever the copy is cut off.  A
    place that is not free is refused and nothing is written."""
    label = "copystart-%s-%dM-spc%d" % (fs, size_mb, spc)
    path, pristine, src, empty = (os.path.join(ctx.tmp, label + x)
                                  for x in (".img", ".orig", ".src", ".empty"))
    with open(path, "wb") as f:
        f.truncate(size_mb << 20)
    img = Image(path)
    img.mkfs(fs, "START", spc)
    open(empty, "wb").close()
    insp = fsinspect.FS(path)
    cs, end = insp.cs, insp.ncl + 2

    def write(n):
        with open(src, "wb") as f:
            f.write(os.urandom(n * cs - 5))

    def where(name):
        return entry_of(path, name)[3]

    def gaps():
        runs = ev1(xjson(ctx, "check", "--gaps", path)[1], "gaps")["runs"]
        return list(zip(runs[::2], runs[1::2]))

    # free runs of 5, 20 and 9 clusters, then the rest of the volume
    for name, n in (("A", 5), ("B", 1), ("C", 20), ("D", 1), ("E", 9), ("F", 1)):
        write(n)
        ctx.xfdefrag("copy", src, path + ":/" + name)
    a, c, e = where("/A")[0], where("/C")[0], where("/E")[0]
    for name in "ACE":
        ctx.xfdefrag("copy", "--overwrite", empty, path + ":/" + name)
    # empty files up to the last one the root folder has room for
    root, k = len(insp.chain(insp.root)), 0
    while True:
        shutil.copyfile(path, pristine)
        ctx.xfdefrag("copy", empty, path + ":/e%03d" % k)
        if len(fsinspect.FS(path).chain(insp.root)) > root:
            break
        k += 1
    shutil.copyfile(pristine, path)
    free = gaps()
    assert {(a, 5), (c, 20), (e, 9)} <= set(free) and free == sorted(free), free
    assert free[-1][0] + free[-1][1] == end, free

    write(4)
    h = hashlib.sha256(open(src, "rb").read()).hexdigest()
    before = image_contents(path)
    raw = open(path, "rb").read()
    dst = "/n000"
    # without --start: the smallest run, never the largest
    rc, ev, err = xjson(ctx, "copy", "-n", src, path + ":" + dst)
    assert rc == 0 and ev1(ev, "copy")["first_cluster"] == a, (rc, ev, err)
    for bad in (0, 1, c + 17, c + 20, end - 3, end, 2 ** 32 - 1):
        for dry in ((), ("-n",)):
            rc, ev, err = xjson(ctx, "copy", *dry, "--start", str(bad), src, path + ":" + dst)
            assert rc == 1 and codes(ev) == ["gap_taken"], (bad, rc, ev, err)
    for bad in ("x", "-1", str(2 ** 32)):
        rc, ev, err = xjson(ctx, "copy", "--start", bad, src, path + ":" + dst)
        assert rc == 2 and codes(ev) == ["usage"], (bad, rc, ev, err)
    assert open(path, "rb").read() == raw, "a refused copy changed the image"

    cuts = 0
    for start in (a, c + 3, end - 4):
        n = 1
        while True:
            shutil.copyfile(pristine, path)
            r = ctx.xfdefrag("copy", "--start", str(start), src, path + ":" + dst,
                             check=False, XFDEFRAG_CRASH_AFTER=n)
            if r.returncode == 0:
                break
            assert r.returncode == 99, "exit %d:\n%s" % (r.returncode, r.out)
            ctx.xfdefrag("recover", path)
            ok, out = img.fsck(fs)
            assert ok and not is_dirty(path), "cut at %d, start %d:\n%s" % (n, start, out)
            got = image_contents(path)
            assert got.pop(dst, h) == h and got == before, "cut at %d, start %d" % (n, start)
            n += 1
        cuts += n - 1
        assert where(dst) == list(range(start, start + 4)), (start, where(dst))
        assert len(fsinspect.FS(path).chain(insp.root)) > root, "the root folder did not grow"
        ok, out = img.fsck(fs)
        assert ok and not is_dirty(path), out
        got = image_contents(path)
        assert got.pop(dst) == h and got == before
    # replacing a file: its new clusters go where asked too
    ctx.xfdefrag("copy", "--overwrite", "--start", str(e + 5), src, path + ":" + dst)
    assert where(dst) == list(range(e + 5, e + 9)), where(dst)
    # an empty file takes no clusters, so --start has no effect
    ctx.xfdefrag("copy", "--overwrite", "--start", str(a), empty, path + ":" + dst)
    assert where(dst) == [], where(dst)
    ok, out = img.fsck(fs)
    assert ok and not is_dirty(path), out
    for p in (path, pristine, src, empty):
        os.remove(p)
    return "3 places, %d crash points survived" % cuts


def case_copy_start_journal(ctx):
    """copy --start into a volume that it nearly fills: the place held for
    the file still counts as free when deciding whether the journal fits on
    the volume, so the copy cut off can be recovered on another computer."""
    path = os.path.join(ctx.tmp, "startjnl.img")
    with open(path, "wb") as f:
        f.truncate(64 << 20)
    img = Image(path)
    img.mkfs("exfat", "STARTJNL", 8)
    start, free = ev1(xjson(ctx, "check", "--gaps", path)[1], "gaps")["runs"][-2:]
    src = os.path.join(ctx.tmp, "startjnl.src")
    with open(src, "wb") as f:
        f.truncate((free - 300) * fsinspect.FS(path).cs)
    r = ctx.xfdefrag("copy", "--start", str(start), src, path + ":/BIG.BIN", check=False,
                     XFDEFRAG_CRASH_AFTER=12)
    assert r.returncode == 99, r.out
    shutil.rmtree(ctx.state)
    os.makedirs(ctx.state)
    ev = ev1(ctx.xfdefrag("recover", path).events, "recover")
    assert ev["found"] and not is_dirty(path), ev
    ok, out = img.fsck("exfat")
    assert ok, out
    os.remove(src)
    os.remove(path)
    return "recovered without this computer's journal"


def case_copy_too_big(ctx):
    """A source larger than all the free space (sparse here, and with more
    clusters than 32 bits can count) is refused before anything is written:
    error no_space, the image byte for byte as it was."""
    path = os.path.join(ctx.tmp, "toobig.img")
    with open(path, "wb") as f:
        f.truncate(8 << 20)
    Image(path).mkfs("exfat", "FULL", 1)
    src = os.path.join(ctx.tmp, "toobig.src")
    with open(src, "wb") as f:
        f.truncate((1 << 41) + 512)
    before = open(path, "rb").read()
    rc, ev, err = xjson(ctx, "copy", "-y", src, path + ":/BIG.BIN")
    assert rc == 1 and codes(ev) == ["no_space"], (rc, codes(ev), err)
    assert open(path, "rb").read() == before, "the refused copy changed the image"
    os.remove(src)
    os.remove(path)
    return "no_space, image unchanged"


def case_dir_damage(ctx, fs):
    """Damaged folders are refused as soon as the damage shows, without
    writing.  'loop': a folder holds an entry for itself.  It must be reported
    the first time that folder turns up again ("/LOOP/LOOP", exFAT names its
    parent), not once it has been read again for every cluster of the volume
    (minutes or "out of memory" on a large card, with a path 256 folders
    deep).  'big': a FAT32 folder whose chain runs on into a large file, or an
    exFAT folder whose size is over 256 MiB, must stop at the largest folder
    the format allows, not be read whole as folder entries."""
    pristine = os.path.join(ctx.tmp, "dirdmg-%s.img" % fs)
    with open(pristine, "wb") as f:
        f.truncate((64 if fs == "fat32" else 512) << 20)  # sparse
    Image(pristine).mkfs(fs, "DIRDMG", 1 if fs == "fat32" else None)
    insp = fsinspect.FS(pristine)
    cs, root = insp.cs, insp.chain(insp.root)
    if fs == "fat32":
        free = [c for c in range(2, insp.ncl + 2) if insp.fat_next(c) == 0]
    else:
        free = [i + 2 for i, u in enumerate(exfat_used(pristine)) if not u]
    rdata = insp.data(root)
    slot = next(i for i in range(0, len(rdata), 32) if rdata[i] == 0)
    slot_off = insp.heap + (root[slot // cs] - 2) * cs + slot % cs

    def at(f, c, data, off=0):
        f.seek(insp.heap + (c - 2) * cs + off)
        f.write(data)

    def fat_link(f, c, val):  # every FAT copy
        for k in range(insp.nf):
            f.seek((insp.rsvd + k * insp.fatsz) * insp.ss + 4 * c)
            f.write(struct.pack("<I", val))

    def sfn(name, attr, first, size=0):
        e = bytearray(name.ljust(11).encode() + bytes(21))
        e[11] = attr
        struct.pack_into("<H", e, 20, first >> 16)
        struct.pack_into("<HI", e, 26, first & 0xFFFF, size)
        return bytes(e)

    def exfat_dir(name, first, size):
        e = bytearray(exfat_empty_set(name))
        e[4], e[33] = 0x10, 0x03  # a folder; allocated, NoFatChain
        struct.pack_into("<Q", e, 40, size)
        struct.pack_into("<IQ", e, 52, first, size)
        struct.pack_into("<H", e, 2, fsinspect.FS.checksum(e))
        return bytes(e)

    want = {"loop": "/LOOP/LOOP: folder structure loops back on itself" if fs == "fat32"
            else "/LOOP: folder structure loops back on itself",
            "big": "/DIR: folder is larger than %s allows" % ("FAT" if fs == "fat32" else "exFAT")}
    for kind in ("loop", "big"):
        img = pristine + "." + kind
        shutil.copyfile(pristine, img)
        d = free[0]
        with open(img, "r+b") as f:
            if fs == "fat32" and kind == "loop":
                fat_link(f, d, 0x0FFFFFFF)
                f.seek(slot_off)
                f.write(sfn("LOOP", 0x10, d))
                at(f, d, sfn(".", 0x10, d) + sfn("..", 0x10, 0) + sfn("LOOP", 0x10, d))
            elif fs == "fat32":
                n = (2 << 20) // cs + 100  # a file larger than a FAT folder can be
                big = free[1:1 + n]
                for a, b in zip(big, big[1:] + [0x0FFFFFFF]):
                    fat_link(f, a, b)
                fat_link(f, d, big[0])  # the folder's chain runs on into it
                f.seek(slot_off)
                f.write(sfn("DIR", 0x10, d) + sfn("BIG", 0x20, big[0], n * cs))
                at(f, d, sfn(".", 0x10, d) + sfn("..", 0x10, 0))
            elif kind == "loop":
                f.seek(slot_off)
                f.write(exfat_dir("LOOP", d, cs))
                at(f, d, exfat_dir("LOOP", d, cs))
            else:
                f.seek(slot_off)
                f.write(exfat_dir("DIR", d, (256 << 20) + cs))
        before = open(img, "rb").read()
        rc, ev, err = xjson(ctx, "check", img)
        msgs = [e["message"] for e in ev if e["event"] == "error"]
        assert rc == 1 and codes(ev) == ["inconsistent"], (kind, rc, ev[-3:], err)
        assert msgs[0].startswith(want[kind]), (kind, msgs)
        assert open(img, "rb").read() == before, "%s: 'check' changed the image" % kind
        os.remove(img)
    os.remove(pristine)
    return "a looped folder and an oversized one refused at once, images unchanged"


def case_recover_wiped(ctx):
    """A journal file on the drive whose header was wiped (what recovery
    leaves when it cannot remove it: journal_file_invalidate) records no
    run.  With no journal on this computer, 'check' must not ask for
    'recover', and 'recover' must report that there is nothing to do."""
    path = os.path.join(ctx.tmp, "wiped.img")
    with open(path, "wb") as f:
        f.truncate(32 << 20)
    Image(path).mkfs("exfat", "WIPED", 8)
    src = os.path.join(ctx.tmp, "wiped.src")
    with open(src, "wb") as f:
        f.write(os.urandom(1 << 20))
    pristine = path + ".orig"
    shutil.copyfile(path, pristine)
    for n in range(1, 100):  # the first cut that leaves the journal file
        shutil.copyfile(pristine, path)
        # each cut on a fresh copy: the last cut's journal here is of
        # another run (it would be applied, the volume being clean)
        shutil.rmtree(ctx.state)
        os.makedirs(ctx.state)
        r = ctx.xfdefrag("copy", src, path + ":/NEW.BIN", check=False, XFDEFRAG_CRASH_AFTER=n)
        assert r.returncode == 99, (n, r.returncode, r.out)
        insp = fsinspect.FS(path)
        jf = [f for f in insp.files() if f[0] == "/XFDEFRAG.JNL"]
        if jf and insp.read(insp.heap + (jf[0][3][0] - 2) * insp.cs, 8) == b"TDFRAGJ1":
            break
    else:
        raise AssertionError("no cut left a journal file on the drive")
    assert is_dirty(path)
    shutil.rmtree(ctx.state)
    os.makedirs(ctx.state)
    rc, ev, err = xjson(ctx, "check", path)
    assert "interrupted_run" in codes(ev, "warning"), (n, codes(ev, "warning"), err)
    with open(path, "r+b") as f:
        f.seek(insp.heap + (jf[0][3][0] - 2) * insp.cs + 8)
        f.write(bytes(504))
    rc, ev, err = xjson(ctx, "check", path)
    assert "interrupted_run" not in codes(ev, "warning"), (codes(ev, "warning"), err)
    rc, ev, err = xjson(ctx, "recover", path)
    e = ev1(ev, "recover")
    assert rc == 0 and e["found"] is False and e["dirty"] is True, (rc, e, err)
    for p in (src, pristine, path):
        os.remove(p)
    return "cut after %d writes: wiped journal file ignored" % n


def case_journal_drive_copy(ctx):
    """When the largest fragmented file is larger than every free run, the
    journal's copy on the drive is still made (in a run other than the
    largest), so a defrag cut short can be recovered on another computer:
    here with an empty journal folder."""
    label = "jdrive-exfat"
    path = os.path.join(ctx.tmp, label + ".img")
    with open(path, "wb") as f:
        f.truncate(8 << 20)
    img = Image(path)
    img.mkfs("exfat", "JDRIVE", 128)  # 64 KiB clusters: a 4-cluster journal
    cs, m = fsinspect.FS(path).cs, 10
    src = os.path.join(ctx.tmp, label + ".src")

    def put(name, ncl):
        with open(src, "wb") as f:
            f.write(os.urandom(ncl * cs))
        ctx.xfdefrag("copy", "--keep-chains", src, "%s:/%s" % (path, name))

    # P, X, Q, then three files of m clusters with one-cluster ones between,
    # then one that takes all the rest
    for name, ncl in (("P", m), ("X", 1), ("Q", m), ("A1", m), ("S1", 1), ("A2", m), ("S2", 1),
                      ("A3", m), ("S3", 1)):
        put(name, ncl)
    put("FILL", exfat_used(path).count(0))
    # P takes Q's clusters as its second piece: 2m clusters around X
    p, q = entry_of(path, "/P")[3], entry_of(path, "/Q")[3]
    insp = fsinspect.FS(path)
    with open(path, "r+b") as f:
        f.seek(insp.fat_off * insp.ss + p[-1] * 4)
        f.write(struct.pack("<I", q[0]))

    def grow(e):
        struct.pack_into("<Q", e, 40, 2 * m * cs)
        struct.pack_into("<Q", e, 56, 2 * m * cs)

    def delete(e):
        for k in range(0, len(e), 32):
            e[k] &= 0x7F

    exfat_root_set(path, "P", grow)
    exfat_root_set(path, "Q", delete)
    open(src, "wb").close()
    for name in ("A1", "A2", "A3"):  # three free runs of m clusters
        ctx.xfdefrag("copy", "--overwrite", src, "%s:/%s" % (path, name))
    assert len(fsinspect.extents(entry_of(path, "/P")[3])) == 2, "layout not as planned"
    ok, out = img.fsck("exfat")
    assert ok, out
    pristine = path + ".orig"
    shutil.copyfile(path, pristine)
    before = image_contents(path)
    n, drive = 0, False
    while True:
        n += 1
        shutil.copyfile(pristine, path)
        r = ctx.xfdefrag("defrag", path, "-y", "--no-map", check=False, XFDEFRAG_CRASH_AFTER=n)
        if r.returncode == 0:
            break
        if r.returncode != 99:
            raise AssertionError("%s: crash run exited %d:\n%s" % (label, r.returncode, r.out))
        shutil.rmtree(ctx.state)
        os.makedirs(ctx.state)
        rr = ctx.xfdefrag("recover", path, check=False)
        found = rr.returncode == 0 and ev1(rr.events, "recover")["found"]
        if rr.returncode == 0 and not found and is_dirty(path):
            # cut before the journal file was written or after it was
            # removed at the end: only the dirty mark is left
            if image_contents(path) != before:
                raise AssertionError("%s: files changed after crash at %d" % (label, n))
            continue
        drive |= found
        if rr.returncode != 0 or is_dirty(path):
            raise AssertionError("%s: recover after %d writes failed:\n%s" % (label, n, rr.out))
        ok, out = img.fsck("exfat")
        if not ok:
            raise AssertionError("%s: fsck failed after crash at %d:\n%s" % (label, n, out))
        if image_contents(path) != before:
            raise AssertionError("%s: files changed after crash at %d" % (label, n))
    assert "this computer only" not in messages(r.events, "warning"), r.out
    assert drive, "%s: no cut was recovered from the journal on the drive" % label
    assert image_contents(path) == before, label + ": files changed"
    for p in (src, pristine, path):
        os.remove(p)
    return "%d crash points, recovered from the drive's journal" % (n - 1)


def case_guards(ctx, fs, size_mb, spc, seed):
    """What xfdefrag must leave alone: a user's own file named like its
    journal on the volume, and an image file that is mounted (through a
    loop device on Linux, hdiutil on macOS)."""
    label = "guards-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, fill=0.4)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    mnt = img.mount()
    try:
        with open(os.path.join(mnt, "xfdefrag.jnl"), "wb") as f:
            f.write(os.urandom(300000))
        man = norm(manifest(mnt))
    finally:
        img.unmount()
    img.contents = None  # the volume was written through the OS after the baseline
    if fs != "exfat":
        # with the system attribute, as xfdefrag's own journal has: still the
        # user's file, since it does not start with a journal header
        insp = fsinspect.FS(img.path)
        insp.files()
        dircl, i = insp.where["/xfdefrag.jnl"]
        off = insp.root_off + i if dircl is None else \
            insp.heap + (dircl[i // insp.cs] - 2) * insp.cs + i % insp.cs
        with open(img.path, "r+b") as f:
            f.seek(off + 11)
            a = f.read(1)[0]
            f.seek(off + 11)
            f.write(bytes([a | 0x04]))
    before = open(img.path, "rb").read()
    img.mount(readonly=True)
    try:
        r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", check=False)
    finally:
        img.unmount()
    assert r.returncode != 0 and codes(r.events) == ["mounted"], r.out
    assert open(img.path, "rb").read() == before, "a mounted image was modified"
    # marked dirty: --force works on it, but must not hide that from the
    # user's repair tool by marking it clean at the end.
    set_dirty(img.path, True)
    if not IS_MAC:
        # marked dirty and mounted: check and a dry run on the image file read
        # it live, as on a device, where "dirty" is normal (macOS is not
        # tried: what it does when mounting a dirty image is not checked here).
        # Reading live is only reported in the log, the texts for people.
        img.mount(readonly=True)
        try:
            rs = [ctx.xfdefrag("check", img.path, check=False),
                  ctx.xfdefrag("defrag", "-n", img.path, "--no-map", check=False)]
        finally:
            img.unmount()
        for r in rs:
            assert r.returncode == 0 and "reading it live" in r.log and \
                "dirty" not in r.out, r.out
    r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", "-c", "--force")
    assert "keeping the recovery journal on this computer only" in \
        messages(r.events, "warning"), r.out
    assert "dirty_kept" in codes(r.events, "warning"), r.out
    assert set_dirty(img.path, False), "--force marked a dirty volume clean"
    verify(ctx, img, fs, man, label)
    os.remove(img.path)
    return "mounted image refused; own file named like the journal kept; dirty flag kept"


def picked_old(r, no, fs, off):
    """A run with -v found FAT12/16 partition 'no' at byte 'off' and then
    refused it (old_fat, v1.5): the partition is still found, only not
    opened.  These small FATs keep the partition images small."""
    return r.returncode == 1 and codes(r.events) == ["old_fat"] and \
        "Using partition %d (%s) at offset %d" % (no, fs, off) in r.log


def case_mbr4k(ctx):
    """A whole 4Kn disk with an MBR: its LBAs count 4096-byte sectors, both
    on the device and in an image file of it (whose block size is unknown).
    An image with a 512-byte table is not read with 4096-byte LBAs, and one
    entry that finds another partition's filesystem at 512-byte LBAs does
    not keep a 4Kn image's table at 512.  A tie goes to the scale whose
    fitting entry has a FAT/exFAT type.  (FAT12/16 partitions: picked_old.)"""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    fsimg = os.path.join(ctx.tmp, "fs4k.img")
    with open(fsimg, "wb") as f:
        f.truncate(32 << 20)
    run(["mkfs.vfat", "-F", "16", "-S", "4096", "-s", "1", "-n", "MBR4K", fsimg])
    disk = os.path.join(ctx.tmp, "mbr4k.img")
    with open(disk, "wb") as f:
        f.write(mbr_image(1 << 20, [(0x0E, (1 << 20) // 4096, (32 << 20) // 4096)]))
        f.write(open(fsimg, "rb").read())
    r = ctx.xfdefrag("check", disk, "-v", check=False)
    assert picked_old(r, 1, "FAT16", 1 << 20), r.out
    done = "image file"
    if not IS_MAC:  # losetup -b: Linux only
        dev = run(["losetup", "-b", "4096", "--show", "-f", disk]).stdout.strip()
        try:
            r = ctx.xfdefrag("check", dev, "-v", check=False)
        finally:
            run(["losetup", "-d", dev], check=False)
        assert picked_old(r, 1, "FAT16", 1 << 20), r.out
        done += " and device"
    # A 512-byte table must not be read with 4096-byte LBAs: partition 1 is
    # not FAT at LBA 2048, while 2048 x 4096 = 8 MiB is where partition 2's
    # FAT starts (LBA 16384 x 512). Auto-select must still pick partition 2.
    run(["mkfs.vfat", "-F", "16", "-n", "MBR512", fsimg])
    with open(disk, "wb") as f:
        f.write(mbr_image(8 << 20, [(0x83, 2048, 2048), (0x0E, 16384, (32 << 20) // 512)]))
        f.write(open(fsimg, "rb").read())
    r = ctx.xfdefrag("check", disk, "-v", check=False)
    assert picked_old(r, 2, "FAT16", 16384 * 512), r.out
    r = ctx.xfdefrag("check", disk, "--partition", "1", check=False)
    assert r.returncode != 0 and codes(r.events) == ["not_fat"] and "partition 1 of" in \
        messages(r.events) and "is not a FAT/exFAT/NTFS filesystem" in messages(r.events), r.out
    # 4Kn: partition 1 at LBA 256 (7 MiB), partition 2 at LBA 2048.  At
    # 512-byte LBAs partition 2 starts at 1 MiB, where partition 1's FAT is:
    # that FAT is larger than partition 2's 512-byte length, so it does not
    # count, and each --partition must open its own filesystem.
    parts = []
    for label, mb, fat in (("P1", 7, ()), ("P2", 32, ("-F", "16"))):
        with open(fsimg, "wb") as f:
            f.truncate(mb << 20)
        run(["mkfs.vfat", *fat, "-S", "4096", "-s", "1", "-n", label, fsimg])
        parts.append(open(fsimg, "rb").read())
    with open(disk, "wb") as f:
        f.write(mbr_image(1 << 20, [(0x0E, 256, (7 << 20) // 4096),
                                    (0x0E, 2048, (32 << 20) // 4096)]))
        for b in parts:
            f.write(b)
    for no, fs, lba in ((1, "FAT12", 256), (2, "FAT16", 2048)):
        r = ctx.xfdefrag("check", disk, "--partition", str(no), "-v", check=False)
        assert picked_old(r, no, fs, lba * 4096), r.out
    # A tie: a FAT at 1 MiB fits entry 1 (LBA 256, 1792) at 4096-byte LBAs
    # and entry 2 (LBA 2048, 14336) at 512-byte LBAs.  Only the types tell
    # which: the FAT/exFAT-typed entry is the one, and the FAT must open
    # under its number (and bound), never under the type-83 entry's.
    with open(fsimg, "wb") as f:
        f.truncate(7 << 20)
    run(["mkfs.vfat", "-F", "12", "-n", "TIE", fsimg])
    fat = open(fsimg, "rb").read()
    for fatno, types in ((1, (0x06, 0x83)), (2, (0x83, 0x06))):
        mbr = mbr_image(64 << 20, zip(types, (256, 2048), (1792, 14336)))
        mbr[1 << 20:(1 << 20) + len(fat)] = fat
        with open(disk, "wb") as f:
            f.write(mbr)
        # which entry was used is only reported in the log (-v), the texts for people
        r = ctx.xfdefrag("check", disk, "-v", check=False)
        assert picked_old(r, fatno, "FAT12", 1 << 20), r.out
        r = ctx.xfdefrag("check", disk, "--partition", str(3 - fatno), check=False)
        assert r.returncode != 0 and codes(r.events) == ["not_fat"] and \
            "is not a FAT/exFAT/NTFS filesystem" in messages(r.events), r.out
    # an unreadable partition boot sector is a failing drive, not "no FAT"
    rc, ev, _ = xjson(ctx, "check", disk, env=ctx.env(XFDEFRAG_FAIL_READ_AT=1 << 20))
    assert rc == 1 and codes(ev)[-1:] == ["io"], ev
    os.remove(fsimg)
    os.remove(disk)
    return "partition found at LBA 256 x 4096 (%s); 512-byte table kept; " \
        "4Kn table kept with a 512-byte coincidence; a tie settled by type" % done


def case_gpt(ctx):
    """Valid 512- and 4Kn GPTs work, but overflowing table and partition
    LBAs must not wrap around and make an unrelated FAT volume selectable.
    (Their FAT12 partitions are found, then refused: picked_old.)"""
    def put_fat12(image, offset, ss, sectors, label):
        fatsz = 9 if ss == 512 else 1
        boot = bytearray(ss)
        boot[:3] = b"\xeb\x3c\x90"
        boot[3:11] = b"MSDOS5.0"
        struct.pack_into("<H", boot, 11, ss)
        boot[13] = 1
        struct.pack_into("<H", boot, 14, 1)
        boot[16] = 2
        struct.pack_into("<H", boot, 17, 224)
        struct.pack_into("<H", boot, 19, sectors)
        boot[21] = 0xF0
        struct.pack_into("<H", boot, 22, fatsz)
        struct.pack_into("<H", boot, 24, 18)
        struct.pack_into("<H", boot, 26, 2)
        boot[38] = 0x29
        struct.pack_into("<I", boot, 39, 0x12345678)
        boot[43:54] = label.encode("ascii").ljust(11)
        boot[54:62] = b"FAT12   "
        boot[510:512] = b"\x55\xaa"
        image[offset:offset + ss] = boot
        for copy in range(2):
            fat = offset + (1 + copy * fatsz) * ss
            image[fat:fat + 3] = b"\xf0\xff\xff"

    def make_gpt(path, lb, start_lba, part_sectors, label,
                 entry_first=None, entry_last=None, table_lba=2,
                 first_usable=None):
        total_sectors = 8192 if lb == 512 else 1024
        count, entry_size = 128, 128
        entries = bytearray(count * entry_size)
        first = start_lba if entry_first is None else entry_first
        last = first + part_sectors - 1 if entry_last is None else entry_last
        entries[:16] = bytes.fromhex("a2a0d0ebe5b9334487c068b6b72699c7")
        entries[16:32] = bytes(range(1, 17))
        struct.pack_into("<QQ", entries, 32, first, last)
        table_lbas = (len(entries) + lb - 1) // lb
        if first_usable is None:
            first_usable = 2 + table_lbas
        last_usable = total_sectors - 2 - table_lbas
        image = bytearray(total_sectors * lb)

        # Protective MBR; its sector count is in 512-byte units, even on 4Kn.
        image[446 + 4] = 0xEE
        struct.pack_into("<II", image, 446 + 8, 1, len(image) // 512 - 1)
        image[510:512] = b"\x55\xaa"

        # Keep the actual entry array at LBA 2 even when testing a wrapped
        # table pointer in the primary header.
        array = bytes(entries)
        image[2 * lb:2 * lb + len(array)] = array
        backup_array_lba = total_sectors - 1 - table_lbas
        backup_array_off = backup_array_lba * lb
        image[backup_array_off:backup_array_off + len(array)] = array
        array_crc = zlib.crc32(array) & 0xFFFFFFFF

        def put_header(off, current, backup, array_lba):
            header = bytearray(lb)
            header[:8] = b"EFI PART"
            struct.pack_into("<II", header, 8, 0x00010000, 92)
            struct.pack_into("<QQQQ", header, 24, current, backup,
                             first_usable, last_usable)
            header[56:72] = bytes(range(17, 33))
            struct.pack_into("<QII", header, 72, array_lba, count, entry_size)
            struct.pack_into("<I", header, 88, array_crc)
            struct.pack_into("<I", header, 16, zlib.crc32(header[:92]) & 0xFFFFFFFF)
            image[off:off + lb] = header

        put_header(lb, 1, total_sectors - 1, table_lba)
        put_header((total_sectors - 1) * lb, total_sectors - 1, 1, backup_array_lba)
        put_fat12(image, start_lba * lb, lb, part_sectors, label)
        with open(path, "wb") as f:
            f.write(image)

    for lb, start, count, label in ((512, 2048, 2847, "GPT512"),
                                    (4096, 16, 320, "GPT4K")):
        path = os.path.join(ctx.tmp, label + ".img")
        make_gpt(path, lb, start, count, label)
        r = ctx.xfdefrag("check", path, "-v", check=False)
        assert picked_old(r, 1, "FAT12", start * lb), r.out
        os.remove(path)

    # Linux (is_pte_valid in block/partitions/efi.c) keeps an entry outside
    # the usable range, and does not check where the array lies against it:
    # a partition Linux shows must stay selectable here too.
    # first_usable 1 overlaps the header itself, 20 the array; at 4000 the
    # partition starts before it
    for first_usable in (1, 20, 4000):
        path = os.path.join(ctx.tmp, "gpt-usable-%d.img" % first_usable)
        make_gpt(path, 512, 2048, 2847, "USABLE", first_usable=first_usable)
        r = ctx.xfdefrag("check", path, "-v", check=False)
        assert picked_old(r, 1, "FAT12", 2048 * 512), r.out
        os.remove(path)

    alias_lba = (1 << 55) + 2048  # x 512 wraps to the FAT volume at 1 MiB
    bad = (("partition-start", alias_lba, alias_lba + 2847 - 1, 2),
           # a sane start whose sector count x 512 wraps to 2847 sectors
           ("partition-size", 2048, 2048 + (1 << 55) + 2847 - 1, 2),
           ("table-pointer", 2048, 2048 + 2847 - 1, (1 << 55) + 2))
    for name, first, last, table_lba in bad:
        path = os.path.join(ctx.tmp, "gpt-%s.img" % name)
        make_gpt(path, 512, 2048, 2847, "ALIAS", first, last, table_lba)
        r = ctx.xfdefrag("check", path, check=False)
        assert r.returncode != 0 and codes(r.events) == ["not_fat"] and \
            "does not contain a FAT, exFAT or NTFS filesystem" in messages(r.events), r.out
        os.remove(path)
    return "512-byte and 4Kn GPTs selected, also outside the usable range; " \
        "wrapped table and partition LBAs refused"


def case_fsinfo(ctx):
    """The FAT32 FSInfo free count is advisory: a read or write error on its
    sector is one warning, not an error, and the run still succeeds and
    leaves the volume clean (a failed write must not keep it dirty and
    journaled for good, as 'recover' would fail at the same sector).  An
    unreadable boot sector is an I/O error, never "not FAT" (the GUI shows
    the last error: "not FAT" invites a reformat of a failing drive)."""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    img = os.path.join(ctx.tmp, "fsinfo.img")
    with open(img, "wb") as f:
        f.truncate(40 << 20)
    run(["mkfs.vfat", "-F", "32", "-s", "1", "-n", "FSINFO", img])
    with open(img, "rb") as f:
        boot = f.read(512)
    fsinfo = struct.unpack_from("<H", boot, 48)[0] * struct.unpack_from("<H", boot, 11)[0]
    src = os.path.join(ctx.tmp, "fsinfo.src")
    with open(src, "wb") as f:
        f.write(os.urandom(100000))
    rc, ev, _ = xjson(ctx, "copy", "-y", src, img + ":/a.bin",
                      env=ctx.env(XFDEFRAG_FAIL_READ_AT=fsinfo))
    warns = [e["message"] for e in ev if e["event"] == "warning"
             and "XFDEFRAG_FAIL_READ_AT" not in e["message"]]
    assert rc == 0 and codes(ev) == [], ev
    assert len(warns) == 1 and "FSInfo" in warns[0], warns
    ctx.xfdefrag("check", img)
    rc, ev, _ = xjson(ctx, "copy", "-y", src, img + ":/b.bin",
                      env=ctx.env(XFDEFRAG_FAIL_WRITE_AT=fsinfo))
    warns = [e["message"] for e in ev if e["event"] == "warning"
             and "XFDEFRAG_FAIL_WRITE_AT" not in e["message"]]
    assert rc == 0 and codes(ev) == [], ev
    assert len(warns) == 1 and "FSInfo" in warns[0], warns
    assert not is_dirty(img), "a failed FSInfo write left the volume dirty"
    rc, ev, _ = xjson(ctx, "check", img)
    assert rc == 0 and codes(ev) == [] and codes(ev, "warning") == [], ev  # not dirty
    rc, ev, _ = xjson(ctx, "check", img, env=ctx.env(XFDEFRAG_FAIL_READ_AT=0))
    assert rc == 1 and codes(ev) == ["io"], ev
    os.remove(src)
    os.remove(img)
    return "FSInfo read and write errors: exit 0, one warning, no error event, clean"


def case_old_fat(ctx, fs):
    """FAT12 and FAT16 are refused since v1.5, by every command and before
    anything is written: "old_fat" (which the app explains), the image
    untouched. The volume is the OS's own, with a file in it."""
    label = "old-%s" % fs
    path = os.path.join(ctx.tmp, label + ".img")
    with open(path, "wb") as f:
        f.truncate((4 if fs == "fat12" else 32) << 20)
    img = Image(path)
    img.mkfs(fs, "OLDFAT")
    mnt = img.mount()
    try:
        with open(os.path.join(mnt, "A.BIN"), "wb") as f:
            f.write(os.urandom(100000))
    finally:
        img.unmount()
    before = open(path, "rb").read()
    src = os.path.join(ctx.tmp, label + ".src")
    with open(src, "wb") as f:
        f.write(os.urandom(5000))
    for args in (["check", path], ["map", path], ["defrag", "-y", "-c", path],
                 ["defrag", "-n", path], ["recover", "-y", path],
                 ["copy", src, path + ":/NEW.BIN"]):
        r = ctx.xfdefrag(*args, check=False)
        assert r.returncode == 1 and codes(r.events) == ["old_fat"], r.out
        assert fs.upper() in messages(r.events), r.out
        assert open(path, "rb").read() == before, "%s changed the image" % args[0]
    for p in (path, src):
        os.remove(p)
    return "check, map, defrag, recover and copy refused it; image untouched"


def case_format(ctx, start, to, unit, size_mb, label):
    """v1.6: the engine formats a volume the OS made ('start', also an old
    FAT16), and the OS takes the new one: its fsck passes, it mounts it with
    the label asked for, files written through its driver read back the same,
    by the OS and by fsinspect, and the engine checks it clean."""
    name = "fmt-%s-%s-%d" % (start, to, unit)
    path = os.path.join(ctx.tmp, name + ".img")
    with open(path, "wb") as f:
        f.truncate(size_mb << 20)
    img = Image(path)
    img.mkfs(start, "OLD")
    r = ctx.xfdefrag("format", "-y", "--type", to, "--unit", str(unit), "--label", label, path)
    f = ev1(r.events, "format")
    assert (f["fs"], f["cluster_size"]) == ({"exfat": "exFAT", "fat32": "FAT32"}[to], unit), f
    ok, out = img.fsck(to)
    assert ok, "fsck of the new volume failed:\n" + out
    mnt = img.mount()
    try:
        if IS_MAC and label:
            # diskutil mounts it under its label
            import unicodedata
            want = label.upper() if to == "fat32" else label
            assert unicodedata.normalize("NFC", os.path.basename(mnt)) == want, mnt
        st = os.statvfs(mnt)
        assert st.f_frsize == unit or IS_MAC, (st.f_frsize, unit)
        rnd = random.Random(unit)
        os.mkdir(os.path.join(mnt, "dir"))
        for i in range(12):
            with open(os.path.join(mnt, "dir" if i % 2 else "", "f%02d.bin" % i), "wb") as fh:
                fh.write(rnd.randbytes(rnd.randint(1, 3 * unit + 5000)))
    finally:
        img.unmount()
    mnt = img.mount(readonly=True)
    try:
        man = norm(manifest(mnt))
    finally:
        img.unmount()
    ok, out = img.fsck(to)
    assert ok, "fsck after writing files failed:\n" + out
    hashes = lambda m: sorted(v for v in m.values() if v != "dir")  # noqa: E731
    assert hashes(image_contents(path)) == hashes(man), "fsinspect reads other files than the OS"
    r = ctx.xfdefrag("check", path)
    info = ev1(r.events, "info")
    # plus what macOS writes on a read-write mount (.fseventsd and its files)
    extra = [d for p, d, *_ in fsinspect.FS(path).files()
             if p.startswith("/.fseventsd") or "/._" in p or p.endswith("/.DS_Store")]
    want = (unit, 12 + extra.count(False), 1 + extra.count(True))
    assert (info["cluster_size"], info["files"], info["folders"]) == want, (want, info)
    if not IS_MAC and label:
        lab = run(["blkid", "-o", "value", "-s", "LABEL", path], check=False).stdout.strip()
        assert lab == (label.upper() if to == "fat32" else label), lab
    os.remove(path)
    return "%s -> %s, %d KiB clusters: fsck, mount, files, label" % (start, to, unit >> 10)


def case_format_cut(ctx, to):
    """A format cut short (power loss after N writes) leaves the old boot
    region, so the system still sees the old file system, the app still
    lists the drive and can format it again; the second format gives a
    clean volume. The head (sectors 0 to 11: an exFAT boot region with its
    checksum) is the last write."""
    path = os.path.join(ctx.tmp, "fmtcut-%s.img" % to)
    seen = set()
    old = "vfat" if to == "exfat" else "exfat"
    blkid = shutil.which("blkid")
    for n in range(0, 40):
        with open(path, "wb") as f:
            f.truncate(256 << 20)
        img = Image(path)
        img.mkfs("fat32" if to == "exfat" else "exfat", "OLD")
        before = open(path, "rb").read(12 * 512)
        r = ctx.xfdefrag("format", "-y", "--type", to, path, check=False,
                         XFDEFRAG_CRASH_AFTER=n)
        if r.returncode == 0:
            break  # n is more than the writes a format makes
        assert r.returncode == 99, r.out
        assert open(path, "rb").read(12 * 512) == before, "cut after %d writes: boot region changed" % n
        if blkid:  # what udisks2 lists the drive by
            seen_as = run([blkid, "-p", "-o", "value", "-s", "TYPE", path], check=False).stdout.strip()
            assert seen_as == old, "cut after %d writes: blkid sees %r, not %s" % (n, seen_as, old)
        seen.add(n)
        ctx.xfdefrag("format", "-y", "--type", to, path)
        ok, out = img.fsck(to)
        assert ok, "cut after %d writes, formatted again: fsck failed:\n%s" % (n, out)
    else:
        raise AssertionError("a format made more than 40 writes")
    os.remove(path)
    return "cut after 0..%d writes: old boot region kept, formatted again clean" % max(seen)


def case_closed_fds(ctx):
    """Started with stdout or stderr closed, the engine must not let the
    device take fd 1 or 2: its own output (written at offset 0) would destroy
    the boot sector."""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    img = os.path.join(ctx.tmp, "closedfd.img")
    with open(img, "wb") as f:
        f.truncate(64 << 20)
    run(["mkfs.vfat", "-F", "32", "-n", "CLOSEDFD", img])
    with open(img, "rb") as f:
        boot = f.read(512)
    # stdin is a pipe left open (its end means "stop").  The stream left
    # open shows the run opened and read the volume: with stdout closed the
    # log says "Nothing to do"; with stderr closed there is an "info" event
    # before the error (an open error exits 1 too)
    for args, close, rc in ((["defrag", "-y", img], "1>&-", 0),
                            (["defrag", "-y", img, "-f", "no such file.img"], "2>&-", 1)):
        rfd, wfd = os.pipe()
        try:
            r = subprocess.run(["sh", "-c", '"$@" ' + close, "sh", XFDEFRAG] + args,
                               stdin=rfd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                               env=ctx.env(), timeout=TIMEOUT)
        finally:
            os.close(rfd)
            os.close(wfd)
        if close == "1>&-":
            out = r.stderr.decode(errors="replace")
            ok = "Nothing to do" in out
        else:
            out = r.stdout.decode(errors="replace")
            ev = parse_events(r.stdout, r.returncode)
            ok = [e["event"] for e in ev][:1] == ["info"] and codes(ev) == ["no_such_file"]
        assert r.returncode == rc and ok, "%s %s: exit %d\n%s" % (
            " ".join(args), close, r.returncode, out)
        with open(img, "rb") as f:
            assert f.read(512) == boot, "%s %s wrote over the boot sector" % (
                " ".join(args), close)
    os.remove(img)
    return "stdout and stderr closed: boot sector untouched"


def case_upcase(ctx):
    """A damaged exFAT up-case table gets one answer from every command,
    before anything is written: "inconsistent", the image untouched.
    'recover' never needs the table (xfdefrag never writes it, so the damage
    predates any run it would recover) and still works."""
    img = Image(os.path.join(ctx.tmp, "upcase.img"))
    with open(img.path, "wb") as f:
        f.truncate(32 << 20)
    img.mkfs("exfat", "UPCASE")
    src = os.path.join(ctx.tmp, "upcase.src")
    with open(src, "wb") as f:
        f.write(os.urandom(100000))
    fs = fsinspect.FS(img.path)
    root = fs.data(fs.chain(fs.root))
    i = next(i for i in range(0, len(root), 32) if root[i] == 0x82)  # up-case table entry
    off = fs.heap + (struct.unpack_from("<I", root, i + 20)[0] - 2) * fs.cs + 10
    with open(img.path, "r+b") as f:
        f.seek(off)
        b = f.read(1)
        f.seek(off)
        f.write(bytes([b[0] ^ 1]))
    h = hashlib.sha256(open(img.path, "rb").read()).hexdigest()
    for a in (["check", img.path], ["check", img.path, "-f", "/x"],
              ["defrag", "-y", img.path], ["copy", "-y", src, img.path + ":/b.bin"]):
        rc, ev, _ = xjson(ctx, *a)
        assert rc == 1 and codes(ev) == ["inconsistent"], (a, rc, ev)
        assert hashlib.sha256(open(img.path, "rb").read()).hexdigest() == h, a
    rc, ev, _ = xjson(ctx, "recover", img.path)
    rec = [e for e in ev if e["event"] == "recover"]
    assert rc == 0 and codes(ev) == [] and len(rec) == 1 and not rec[0]["found"], ev
    assert hashlib.sha256(open(img.path, "rb").read()).hexdigest() == h, "recover"
    os.remove(src)
    os.remove(img.path)
    return "check, check -f, defrag, copy: inconsistent, nothing written; recover: exit 0"


def case_nfd(ctx):
    """exFAT keeps names that differ only in Unicode composition apart, so a
    folder can hold 'café' both precomposed (NFC) and decomposed (NFD).
    'copy --overwrite' to the NFC name replaces that file, never the NFD one,
    though macOS calls the two names equal (and the NFD one comes first)."""
    img = Image(os.path.join(ctx.tmp, "nfd.img"))
    with open(img.path, "wb") as f:
        f.truncate(32 << 20)
    img.mkfs("exfat", "NFD")
    nfc, nfd = "caf\u00e9", "cafe\u0301"
    src = os.path.join(ctx.tmp, "nfd.src")
    want = {}
    # each file under an ASCII name of the same length, then renamed in place
    for name, tmp in ((nfd, "cafeX"), (nfc, "cafY")):
        data = os.urandom(5000)
        want["/" + name] = hashlib.sha256(data).hexdigest()
        with open(src, "wb") as f:
            f.write(data)
        ctx.xfdefrag("copy", src, img.path + ":/" + tmp)

        def rename(ent):
            ent[66:66 + 2 * len(name)] = name.encode("utf-16-le")
            struct.pack_into("<H", ent, 36, exfat_name_hash(name))
        exfat_root_set(img.path, tmp, rename)
    assert image_contents(img.path) == want, image_contents(img.path)
    data = os.urandom(7000)
    with open(src, "wb") as f:
        f.write(data)
    ctx.xfdefrag("copy", "-y", "--overwrite", src, img.path + ":/" + nfc)
    want["/" + nfc] = hashlib.sha256(data).hexdigest()
    assert image_contents(img.path) == want, image_contents(img.path)
    ok, out = img.fsck("exfat")
    assert ok, out
    assert not is_dirty(img.path)
    os.remove(src)
    os.remove(img.path)
    return "copy --overwrite to the NFC name left the NFD file alone"


def case_recover_fsck(ctx):
    """When recovery after a failed copy finds the volume unreadable (here: a
    read error on the root folder's new cluster), 'recover' cannot do better:
    exit 1 with one error that says so ("inconsistent", fsck), not exit 4 with
    a second one that sends the user to 'Repair now'."""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    img = os.path.join(ctx.tmp, "rfsck.img")
    with open(img, "wb") as f:
        f.truncate(40 << 20)
    run(["mkfs.vfat", "-F", "32", "-s", "1", img])
    small, big = os.path.join(ctx.tmp, "rfsck.small"), os.path.join(ctx.tmp, "rfsck.big")
    with open(small, "wb") as f:
        f.write(os.urandom(1000))
    with open(big, "wb") as f:
        f.write(os.urandom(200000))
    probe = img + ".probe"

    def root_chain(p):
        fs = fsinspect.FS(p)
        return fs.chain(fs.root), fs

    # fill the root folder until the next copy has to give it a new cluster
    for k in range(64):
        shutil.copyfile(img, probe)
        ctx.xfdefrag("copy", big, probe + ":/BIG.BIN")
        grown, fs = root_chain(probe)
        if len(grown) > len(root_chain(img)[0]):
            break
        ctx.xfdefrag("copy", small, img + ":/F%02d.BIN" % k)
    else:
        raise AssertionError("the root folder never had to grow")
    os.remove(probe)
    bad = fs.heap + (grown[-1] - 2) * fs.cs  # that cluster cannot be read
    rc, ev, err = xjson(ctx, "copy", "-y", big, img + ":/BIG.BIN",
                        env=ctx.env(XFDEFRAG_FAIL_READ_AT=bad))
    errs = [e for e in ev if e["event"] == "error"]
    assert rc == 1, (rc, err)
    assert errs and errs[-1]["code"] == "inconsistent", errs
    assert codes(ev).count("inconsistent") == 1, errs
    assert not any("Repair now" in e["message"] for e in errs), errs
    for p in (img, small, big):
        os.remove(p)
    return "exit 1, one 'inconsistent' error, no 'recover' advice"


def case_recover_rerun(ctx, fs):
    """Recovery cut off at any point, also after it removed XFDEFRAG.JNL from
    the root folder (where 'copy' had just added an entry), runs again: the
    second 'recover' succeeds and leaves a clean volume (no lost clusters)
    with the new file either absent or complete.  Also when the first
    'recover' ran elsewhere (an empty state dir: only the drive's copy of the
    journal), since removing that copy must not leave nothing to run again.
    An uncut 'recover' run elsewhere that finds no journal must report the
    volume 'marked dirty', and 'fsck -y' must then leave it clean."""
    mkfs = "mkfs.exfat" if fs == "exfat" else "mkfs.vfat"
    if not shutil.which(mkfs):
        return Skip("needs " + mkfs)
    img = os.path.join(ctx.tmp, "rerun-%s.img" % fs)
    pristine, cut = img + ".orig", img + ".cut"
    with open(pristine, "wb") as f:
        f.truncate(64 << 20)
    run([mkfs, pristine] if fs == "exfat" else [mkfs, "-F", "32", "-s", "1", pristine])
    src = os.path.join(ctx.tmp, "rerun.src")
    with open(src, "wb") as f:
        f.write(os.urandom(300000))
    h = hashlib.sha256(open(src, "rb").read()).hexdigest()
    sd, sd_cut = os.path.join(ctx.tmp, "rerun-state"), os.path.join(ctx.tmp, "rerun-state.cut")
    fsck = ["fsck.exfat" if fs == "exfat" else "fsck.vfat", "-n", img]

    def settled(r, what):
        """After the recover 'r' that ran to the end: a clean volume (no lost
        clusters), with /NEW.BIN absent or complete."""
        where = "%s, cut points %d/%d (torn=%s, elsewhere=%s)" % (what, n, m, torn, elsewhere)
        # fsck.exfat does not report a volume left marked dirty
        assert not is_dirty(img), "%s left it dirty:\n%s" % (where, r.out)
        f = run(fsck, check=False)
        assert f.returncode == 0, "fsck after %s:\n%s" % (where, f.stdout)
        got = image_contents(img)
        assert set(got) <= {"/NEW.BIN"} and got.get("/NEW.BIN", h) == h, (where, got)

    tried = 0
    for torn in (False, True):
        kw = {"XFDEFRAG_STATE_DIR": sd}
        if torn:
            kw["XFDEFRAG_CRASH_TORN"] = 1
        n = 1
        while True:
            shutil.copyfile(pristine, img)
            shutil.rmtree(sd, ignore_errors=True)
            os.makedirs(sd)
            r = ctx.xfdefrag("copy", src, img + ":/NEW.BIN", check=False,
                             XFDEFRAG_CRASH_AFTER=n, **kw)
            if r.returncode == 0:
                break
            assert r.returncode == 99, "copy cut at %d exited %d:\n%s" % (n, r.returncode, r.out)
            shutil.copyfile(img, cut)
            shutil.rmtree(sd_cut, ignore_errors=True)
            shutil.copytree(sd, sd_cut)
            for elsewhere in (False, True):
                m = 1
                while True:
                    shutil.copyfile(cut, img)
                    shutil.rmtree(sd)
                    if elsewhere:
                        os.makedirs(sd)
                    else:
                        shutil.copytree(sd_cut, sd)
                    rr = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_CRASH_AFTER=m, **kw)
                    if rr.returncode == 0 and elsewhere and \
                            not ev1(rr.events, "recover")["found"]:
                        # the copy was cut before the journal file existed on
                        # the volume, or after it was removed but before the
                        # volume was marked clean: only the dirty flag is left
                        # (on FAT maybe the journal's clusters, lost), which
                        # 'recover' rightly sends to fsck
                        where = "uncut recover, cut point %d (torn=%s)" % (n, torn)
                        assert ev1(rr.events, "recover")["dirty"], (where, rr.out)
                        got = image_contents(img)
                        assert set(got) <= {"/NEW.BIN"} and got.get("/NEW.BIN", h) == h, \
                            (where, got)
                        run([fsck[0], "-y", img], check=False)
                        f = run(fsck, check=False)
                        assert f.returncode == 0, "fsck after repairing %s:\n%s" % (where, f.stdout)
                        assert not is_dirty(img), "%s: still dirty after fsck" % where
                        break
                    if rr.returncode == 0:
                        settled(rr, "uncut recover")
                        break
                    assert rr.returncode == 99, "recover cut at %d/%d (elsewhere=%s) exited " \
                        "%d:\n%s" % (n, m, elsewhere, rr.returncode, rr.out)
                    r2 = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=sd)
                    assert r2.returncode == 0, "recover after a recover cut at %d/%d (torn=%s, " \
                        "elsewhere=%s) failed:\n%s" % (n, m, torn, elsewhere, r2.out)
                    settled(r2, "recover after a recover cut")
                    tried += 1
                    m += 1
            n += 1
    for p in (img, pristine, cut, src):
        os.remove(p)
    shutil.rmtree(sd, ignore_errors=True)
    shutil.rmtree(sd_cut, ignore_errors=True)
    assert tried > 0, "no crash point was reached"
    return "%d cut recoveries run again" % tried


def case_recover_fat1(ctx, fs):
    """A run cut off on FAT32 leaves the volume marked dirty in FAT[1]
    only.  When 'recover' cannot read that sector it cannot tell whether the
    volume was cleanly unmounted since, so it must keep the journal (the only
    record that can roll back the cut-off step), not discard it as old.
    Once the sector reads again, 'recover' finishes the job."""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    img = os.path.join(ctx.tmp, "fat1-%s.img" % fs)
    pristine = img + ".orig"
    with open(pristine, "wb") as f:
        f.truncate(40 << 20)
    run(["mkfs.vfat", "-F", fs[3:], "-s", "1" if fs == "fat32" else "4", pristine])
    src = os.path.join(ctx.tmp, "fat1.src")
    with open(src, "wb") as f:
        f.write(os.urandom(300000))
    sd = os.path.join(ctx.tmp, "fat1-state")
    for n in range(1, 50):
        shutil.copyfile(pristine, img)
        shutil.rmtree(sd, ignore_errors=True)
        os.makedirs(sd)
        r = ctx.xfdefrag("copy", src, img + ":/NEW.BIN", check=False,
                         XFDEFRAG_CRASH_AFTER=n, XFDEFRAG_STATE_DIR=sd)
        assert r.returncode == 99, "copy cut at %d exited %d:\n%s" % (n, r.returncode, r.out)
        if is_dirty(img) and os.listdir(sd):
            break
    else:
        raise AssertionError("no crash point left the volume dirty with a journal")
    insp = fsinspect.FS(img)
    fat1 = insp.rsvd * insp.ss  # the sector of FAT[1] in the first (active) FAT
    r = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=sd,
                     XFDEFRAG_FAIL_READ_AT=fat1)
    assert "cleanly" not in messages(r.events, "warning"), r.out
    assert os.listdir(sd), "the journal was discarded:\n" + r.out
    r = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=sd)
    assert r.returncode == 0, r.out
    assert not is_dirty(img), "recover left it dirty:\n" + r.out
    f = run(["fsck.vfat", "-n", img], check=False)
    assert f.returncode == 0, f.stdout
    for p in (img, pristine, src):
        os.remove(p)
    shutil.rmtree(sd, ignore_errors=True)
    return "journal kept when FAT[1] cannot be read (cut at %d)" % n


def drive_journal(path):
    """Whether the volume holds a live copy of a run's journal."""
    insp = fsinspect.FS(path)
    jf = [f for f in insp.files() if f[0] == "/XFDEFRAG.JNL"]
    return bool(jf) and insp.read(insp.heap + (jf[0][3][0] - 2) * insp.cs, 8) == b"TDFRAGJ1"


def clean_drive_copy_cases(ctx, img, cut, state_cut, label, at):
    """For case_recover_clean, on a cut that left the journal on the drive.
    A repair cut off in turn must leave the volume marked dirty: else, once
    marked clean, it would look fine with the step half undone.  And a copy
    on the drive too small for the last step (flagged incomplete), read on
    another computer, cannot be applied; on a clean volume, which may be
    repaired already, check and recover must agree there is nothing to do,
    or the app would ask for a repair forever.  On a volume still marked
    dirty, check must ask for the repair that recover asks for, not send
    the user to recover first."""
    shutil.copyfile(cut, img.path)
    shutil.rmtree(ctx.state)
    shutil.copytree(state_cut, ctx.state)
    set_dirty(img.path, False)
    r = ctx.xfdefrag("recover", img.path, "-y", check=False, XFDEFRAG_CRASH_AFTER=1)
    assert r.returncode == 99 and is_dirty(img.path), (label, at, r.returncode, r.out)
    rc, ev, err = xjson(ctx, "recover", img.path)
    assert rc == 0 and ev1(ev, "recover")["found"] is True and not is_dirty(img.path), (label, at, err)
    for clean in (True, False):
        shutil.copyfile(cut, img.path)
        shutil.rmtree(ctx.state)
        os.makedirs(ctx.state)
        insp = fsinspect.FS(img.path)
        jf = [f for f in insp.files() if f[0] == "/XFDEFRAG.JNL"][0]
        off = insp.heap + (jf[3][0] - 2) * insp.cs
        with open(img.path, "r+b") as f:
            f.seek(off)
            h = bytearray(f.read(64))
            struct.pack_into("<I", h, 40, struct.unpack_from("<I", h, 40)[0] | 1)  # incomplete
            struct.pack_into("<I", h, 60, zlib.crc32(bytes(h[:60])) & 0xFFFFFFFF)
            f.seek(off)
            f.write(h)
        if clean:
            set_dirty(img.path, False)
        else:
            assert is_dirty(img.path), (label, at)
        rc, ev, err = xjson(ctx, "check", img.path)
        warned = set(codes(ev, "warning"))
        assert not {"interrupted_clean", "interrupted_run"} & warned, (label, at, clean, err)
        assert clean or "journal" in warned, (label, at, err)
        rc, ev, err = xjson(ctx, "recover", img.path)
        if clean:
            assert rc == 0 and ev1(ev, "recover")["found"] is False, (label, at, rc, err)
        else:
            assert rc == 1 and "journal" in codes(ev), (label, at, rc, err)


def case_recover_clean(ctx, fs, size_mb, spc, seed):
    """A defrag cut off, then the volume marked clean by someone else: macOS
    does so when the drive is plugged in again (it mounts it, and the app
    unmounts it).  The journal is of a run nothing recovered since, so
    'check' must still say so (interrupted_clean) and 'recover' must apply
    it: roll back a torn step, free what the run left reserved, every file
    intact.  When the system changed the volume since (fsck here), the step
    is left as it is and the volume must still come out clean.  (A journal
    of a run recovered elsewhere is discarded: recover-stale.)"""
    fsck = {"fat32": "fsck.vfat", "exfat": "fsck.exfat"}[fs]
    if not shutil.which(fsck):
        return Skip("needs " + fsck)
    label = "clean-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    pristine, cut = img.path + ".orig", img.path + ".cut"
    shutil.copyfile(img.path, pristine)
    state_cut = ctx.state + ".cut"
    n, a, b = 1, 1, 2
    tried = rolled = changed = on_drive = 0
    while True:
        shutil.copyfile(pristine, img.path)
        shutil.rmtree(ctx.state)
        os.makedirs(ctx.state)
        r = ctx.xfdefrag("defrag", img.path, "-y", "--no-map", "-c", check=False,
                         XFDEFRAG_CRASH_AFTER=n, XFDEFRAG_CRASH_TORN=1)
        if r.returncode == 0:
            break
        assert r.returncode == 99, "%s: cut at %d exited %d:\n%s" % (label, n, r.returncode, r.out)
        a, b = b, a + b
        at, n = n, a + random.Random(seed + n).randint(0, a // 3)
        if not is_dirty(img.path):
            continue
        shutil.copyfile(img.path, cut)
        shutil.rmtree(state_cut, ignore_errors=True)
        shutil.copytree(ctx.state, state_cut)
        set_dirty(img.path, False)
        rc, ev, err = xjson(ctx, "check", img.path)
        w = set(codes(ev, "warning"))
        rc, ev, err = xjson(ctx, "recover", img.path)
        e = ev1(ev, "recover")
        if not os.listdir(state_cut) and not drive_journal(cut):
            assert not {"interrupted_clean", "interrupted_run"} & w, (label, at, w)
            assert rc == 0 and e["found"] is False, (label, at, rc, err)
            continue
        on_drive += drive_journal(cut)
        assert "interrupted_clean" in w and "interrupted_run" not in w, (label, at, w, err)
        assert rc == 0 and e["found"] is True and e["system_changed"] is False, (label, at, rc, e, err)
        assert not is_dirty(img.path), (label, at, err)
        rolled += e["rolled_back"]
        verify(ctx, img, fs, man, "%s recovered on a clean volume after write %d" % (label, at))
        tried += 1
        if drive_journal(cut) and on_drive == 1:
            clean_drive_copy_cases(ctx, img, cut, state_cut, label, at)
        # the system repaired it first: recover leaves the step as it is
        # if it was changed, and the volume comes out clean all the same
        shutil.copyfile(cut, img.path)
        shutil.rmtree(ctx.state)
        shutil.copytree(state_cut, ctx.state)
        run([fsck, "-y" if fs == "exfat" else "-a", img.path], check=False)
        set_dirty(img.path, False)
        rc, ev, err = xjson(ctx, "recover", img.path)
        e = ev1(ev, "recover")
        assert rc == 0 and e["found"] is True, (label, at, rc, e, err)
        changed += e["system_changed"]
        f = run([fsck, "-n", img.path], check=False)
        assert f.returncode == 0 and not is_dirty(img.path), (label, at, f.stdout)
    for p in (pristine, cut, img.path):
        os.remove(p)
    shutil.rmtree(state_cut, ignore_errors=True)
    if not tried:
        return Skip("no cut left the run's journal on the drive")
    return "%d cuts recovered on a clean volume (%d from the drive's copy, %d rolled back, " \
        "%d changed by fsck)" % (tried, on_drive, rolled, changed)


def case_recover_stale(ctx):
    """Run 1 is cut off with a copy of its journal on the drive, and recovered
    on another computer (another state dir) from that copy; this computer's
    journal of run 1 stays behind.  Run 2, there, keeps its journal on that
    computer only (a copy to the journal's own name) and is cut off too.
    Back here, the volume is dirty and has no journal copy: applying run 1's
    old journal would mark run 2's half-done step clean, so 'recover' must
    refuse it (exit 1, nothing written) and leave the job to run 2's own
    journal, which must still recover the volume to a clean state."""
    if not shutil.which("mkfs.vfat"):
        return Skip("needs mkfs.vfat (dosfstools)")
    img = os.path.join(ctx.tmp, "stale.img")
    pristine, cut = img + ".orig", img + ".cut"
    with open(img, "wb") as f:
        f.truncate(64 << 20)
    run(["mkfs.vfat", "-F", "32", "-s", "1", img])
    src, small = os.path.join(ctx.tmp, "stale.src"), os.path.join(ctx.tmp, "stale.small")
    with open(src, "wb") as f:
        f.write(os.urandom(300000))
    with open(small, "wb") as f:
        f.write(b"x" * 100)
    here, there = os.path.join(ctx.tmp, "stale-here"), os.path.join(ctx.tmp, "stale-there")

    def fresh(d):
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(d)

    # 20 files: the last one's entry is in another root sector than the
    # journal file's, so recovering run 1 elsewhere (which deletes that
    # file) leaves run 1's last step looking untouched, not foreign
    fresh(here)
    for i in range(1, 21):
        ctx.xfdefrag("copy", "-y", small, "%s:/F%02d.BIN" % (img, i), XFDEFRAG_STATE_DIR=here)
    shutil.copyfile(img, pristine)
    for n in range(1, 200):
        shutil.copyfile(pristine, img)
        fresh(here)
        fresh(there)
        r = ctx.xfdefrag("copy", "-y", "--overwrite", src, img + ":/F20.BIN", check=False,
                         XFDEFRAG_STATE_DIR=here, XFDEFRAG_CRASH_AFTER=n)
        assert r.returncode == 99, "copy cut at %d exited %d:\n%s" % (n, r.returncode, r.out)
        rr = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=there)
        # 'there' is empty: a journal found can only be the drive's copy
        if rr.returncode == 0 and ev1(rr.events, "recover")["found"] and \
                ev1(rr.events, "recover")["steps"] == 2:
            break
    else:
        raise AssertionError("no cut point left run 1's last step in the drive's journal")
    assert not is_dirty(img), "recover elsewhere left it dirty:\n" + rr.out
    shutil.copyfile(img, cut)
    for m in range(1, 50):
        shutil.copyfile(cut, img)
        fresh(there)
        r = ctx.xfdefrag("copy", "-y", src, img + ":/XFDEFRAG.JNL", check=False,
                         XFDEFRAG_STATE_DIR=there, XFDEFRAG_CRASH_AFTER=m)
        assert r.returncode == 99, "run 2 cut at %d exited %d:\n%s" % (m, r.returncode, r.out)
        if m >= 5 and is_dirty(img):  # past the dirty mark: its data is being written
            break
    else:
        raise AssertionError("no cut point of run 2 left the volume dirty")
    before = open(img, "rb").read()
    # check must not promise a recovery that 'recover' then refuses
    rc, ev, err = xjson(ctx, "check", img, env=ctx.env(XFDEFRAG_STATE_DIR=here))
    w = codes(ev, "warning")
    assert "interrupted_run" not in w and "inconsistent" in w, (w, err)
    r = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=here)
    assert r.returncode == 1 and not any(e["found"] for e in r.events if e["event"] == "recover"), \
        r.out
    assert codes(r.events) == ["inconsistent"], r.out
    assert "recovered elsewhere" in messages(r.events), r.out
    assert "on the computer that last ran XFDefrag" in messages(r.events), r.out
    assert open(img, "rb").read() == before, "the refused journal changed the volume"
    r = ctx.xfdefrag("recover", img, check=False, XFDEFRAG_STATE_DIR=there)
    assert r.returncode == 0 and ev1(r.events, "recover")["found"], r.out
    assert not is_dirty(img), "run 2's recover left it dirty:\n" + r.out
    f = run(["fsck.vfat", "-n", img], check=False)
    assert f.returncode == 0, f.stdout
    for p in (img, pristine, cut, src, small):
        os.remove(p)
    for d in (here, there):
        shutil.rmtree(d, ignore_errors=True)
    return "old journal refused (run 1 cut at %d, run 2 at %d)" % (n, m)


def case_copy_crash(ctx, fs, size_mb, spc, seed, torn):
    """Interrupt 'xfdefrag copy' at many points; the new file must be either
    absent or complete, and nothing else may change."""
    label = "copycrash-%s-%dM%s" % (fs, size_mb, "-torn" if torn else "")
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, fill=0.3)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    pristine = img.path + ".orig"
    shutil.copyfile(img.path, pristine)
    before = dict(img.contents)
    srcp = os.path.join(ctx.tmp, label + ".src")
    with open(srcp, "wb") as f:
        f.write(os.urandom(3 * 1024 * 1024 + 123))
    h = hashlib.sha256(open(srcp, "rb").read()).hexdigest()
    dst = "/folder 0/A brand new disk image with a long name.img"
    n, tried = 1, 0
    while True:
        shutil.copyfile(pristine, img.path)
        kw = {"XFDEFRAG_CRASH_AFTER": n}
        if torn:
            kw["XFDEFRAG_CRASH_TORN"] = 1
        r = ctx.xfdefrag("copy", srcp, img.path + ":" + dst, check=False, **kw)
        if r.returncode == 0:
            break
        if r.returncode != 99:
            raise AssertionError("%s: crash run exited %d:\n%s" % (label, r.returncode, r.out))
        rr = ctx.xfdefrag("recover", img.path, check=False)
        if rr.returncode != 0:
            raise AssertionError("%s: recover after %d writes failed:\n%s" % (label, n, rr.out))
        if is_dirty(img.path):
            raise AssertionError("%s: recover after %d writes left the volume marked dirty:\n%s"
                                 % (label, n, rr.out))
        ok, out = img.fsck(fs)
        if not ok:
            raise AssertionError("%s: fsck failed after crash at %d:\n%s" % (label, n, out))
        got = image_contents(img.path)
        new = got.pop(dst, None)
        if got != before:
            raise AssertionError("%s: existing files changed after crash at %d" % (label, n))
        if new is not None and new != h:
            raise AssertionError("%s: half-written file visible after crash at %d" % (label, n))
        tried += 1
        n += 1  # copy makes few writes: try every single crash point
    assert not is_dirty(img.path), "%s: the full copy left the volume marked dirty" % label
    got = image_contents(img.path)
    assert got.pop(dst) == h and got == before
    os.remove(pristine)
    os.remove(img.path)
    assert tried > 0, "no crash point was reached"
    return "%d crash points survived" % tried


def case_copy_verify(ctx, fs, size_mb, spc, seed):
    """'copy' reads the data back before the new entry points at it.  On a
    drive that does not keep what was written (simulated by
    XFDEFRAG_CORRUPT_READBACK) it must fail and leave the volume as it was,
    never report the file as copied; --no-verify skips the read-back."""
    label = "copyverify-%s-%dM" % (fs, size_mb)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed, fill=0.3)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    before = dict(img.contents)
    srcp = os.path.join(ctx.tmp, label + ".src")
    with open(srcp, "wb") as f:
        f.write(os.urandom(1024 * 1024 + 77))
    h = hashlib.sha256(open(srcp, "rb").read()).hexdigest()
    dst = "/verified copy.bin"
    r = ctx.xfdefrag("copy", srcp, img.path + ":" + dst, check=False,
                     XFDEFRAG_CORRUPT_READBACK=1)
    # no "recheck": that only comes after a copy that ended well
    if r.returncode != 1 or codes(r.events) != ["io"] or \
            "verification failed" not in messages(r.events) or \
            [e for e in r.events if e["event"] == "recheck"]:
        raise AssertionError("%s: bad data read back was not caught (exit %d):\n%s"
                             % (label, r.returncode, r.out))
    ok, out = img.fsck(fs)
    if not ok:
        raise AssertionError("%s: fsck failed after the refused copy:\n%s" % (label, out))
    assert not is_dirty(img.path), "%s: the refused copy left the volume marked dirty" % label
    if image_contents(img.path) != before:
        raise AssertionError("%s: the refused copy changed the files on the volume" % label)
    # with --no-verify nothing is read back, so the simulated fault never fires
    ctx.xfdefrag("copy", "--no-verify", srcp, img.path + ":" + dst, XFDEFRAG_CORRUPT_READBACK=1)
    got = image_contents(img.path)
    assert got.pop(dst, None) == h and got == before, label + ": --no-verify copy is wrong"
    assert not is_dirty(img.path), "%s: the --no-verify copy left the volume marked dirty" % label
    os.remove(img.path)
    return "read-back caught the bad data; --no-verify skipped it"


def case_journal_home(ctx, fs, size_mb, spc, seed):
    """With no journal directory chosen, the journal goes to ~/.xfdefrag, and
    one left where earlier versions kept it is still found by recover."""
    label = "jhome-%s-%dM" % (fs, size_mb)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    home = os.path.join(ctx.tmp, "home")
    new_dir = os.path.join(home, ".xfdefrag")
    old_dir = os.path.join(home, "Library", "Application Support", "xfdefrag") if IS_MAC \
        else os.path.join(home, ".local", "state", "xfdefrag")

    def run_home(*a, **kw):
        e = ctx.env(HOME=home, **kw)
        for k in ("XFDEFRAG_STATE_DIR", "XDG_STATE_HOME", "SUDO_UID", "SUDO_GID", "SUDO_USER"):
            e.pop(k, None)
        return engine(list(a), e)

    for legacy in (False, True):
        shutil.rmtree(home, ignore_errors=True)
        os.makedirs(home)
        r = run_home("defrag", img.path, "-y", "--no-map", "-c", XFDEFRAG_CRASH_AFTER=5)
        if r.returncode != 99:
            raise AssertionError("%s: crash run exited %d:\n%s" % (label, r.returncode, r.out))
        js = os.listdir(new_dir)
        if len(js) != 1 or not js[0].endswith(".journal"):
            raise AssertionError("%s: expected one journal in %s, found %s" % (label, new_dir, js))
        if legacy:
            os.makedirs(old_dir)
            os.rename(os.path.join(new_dir, js[0]), os.path.join(old_dir, js[0]))
        rr = run_home("recover", img.path)
        if rr.returncode != 0 or not ev1(rr.events, "recover")["found"]:
            raise AssertionError("%s: recover (legacy=%s) failed:\n%s" % (label, legacy, rr.out))
        left = os.listdir(old_dir if legacy else new_dir)
        if left:
            raise AssertionError("%s: journal not removed after recover: %s" % (label, left))
        verify(ctx, img, fs, man, "%s after recover (legacy=%s)" % (label, legacy))
    os.remove(img.path)
    return "journal in ~/.xfdefrag; old location still recovered"


# ---------------------------------------------------------------------------
# the engine's events (the --json contract, rust/engine/src/lib.rs): what the app
# relies on
# ---------------------------------------------------------------------------

def parse_events(out, rc):
    """Every line of stdout is a JSON object of format 1 with an "event";
    the last one, and only that one, is "done" with the exit code (none only
    after a simulated crash, exit 99: a run that died, as on a panic, fails
    here)."""
    evs = [json.loads(l) for l in out.decode("utf-8").splitlines()]
    for e in evs:
        assert isinstance(e, dict) and e.get("v") == 1 and isinstance(e.get("event"), str), e
    kinds = [e["event"] for e in evs]
    if rc != 99:
        assert kinds.count("done") == 1 and kinds[-1] == "done", (rc, kinds[-5:])
        assert evs[-1]["exit"] == rc, (evs[-1], rc)
    return evs


@contextlib.contextmanager
def watchdog(p, what):
    """Kill 'p' after TIMEOUT: reading its stdout has no timeout, so a
    hung run would otherwise block until the CI job's time limit."""
    killed = []
    t = threading.Timer(TIMEOUT, lambda: (killed.append(True), p.kill()))
    t.start()
    try:
        yield
    finally:
        t.cancel()
        if killed:  # whatever the reads then raised, this is why
            raise AssertionError("xfdefrag-json %s hung for %d min" % (what, TIMEOUT // 60))


class Ran:
    """A finished engine run: 'returncode', 'events' (stdout), 'log' (stderr:
    the texts for people, not part of the contract, ADR-003) and 'out', both
    for an error message."""

    def __init__(self, rc, events, log):
        self.returncode, self.events, self.log = rc, events, log
        self.out = log + "".join("\n" + json.dumps(e, ensure_ascii=False) for e in events)


def engine(args, env, stdin=None, pass_fds=(), cwd=None):
    """Run xfdefrag-json with 'args'.  stdin is a pipe that stays open until
    it exits (its end means "stop"), unless 'stdin' is given."""
    with tempfile.TemporaryFile() as err:
        p = subprocess.Popen([XFDEFRAG] + list(args), stdout=subprocess.PIPE, stderr=err,
                             stdin=subprocess.PIPE if stdin is None else stdin,
                             env=env, pass_fds=pass_fds, cwd=cwd)
        with watchdog(p, " ".join(args)):
            out = p.stdout.read()
            rc = p.wait(timeout=TIMEOUT)
        p.stdout.close()
        if p.stdin:
            p.stdin.close()
        err.seek(0)
        log = err.read().decode("utf-8", "replace")
    return Ran(rc, parse_events(out, rc), log)


def xjson(ctx, *a, stdin=None, env=None, pass_fds=()):
    """Run the engine; returns (exit code, events, stderr)."""
    r = engine(a, env or ctx.env(), stdin=stdin, pass_fds=pass_fds)
    return r.returncode, r.events, r.log


def ev1(evs, kind):
    got = [e for e in evs if e["event"] == kind]
    assert len(got) == 1, "expected one %r event, got %d: %s" % (kind, len(got), evs[-5:])
    return got[0]


def codes(evs, kind="error"):
    return [e["code"] for e in evs if e["event"] == kind]


def messages(evs, kind="error"):
    """The messages of the 'kind' events, one per line."""
    return "\n".join(e["message"] for e in evs if e["event"] == kind)


def case_json(ctx, fs, size_mb, spc, seed):
    """The events, error codes, "stop" on stdin, a closed stdout and --fd.
    A run with --fd must leave the volume exactly as one without it."""
    label = "json-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    pristine = open(img.path, "rb").read()

    def copy_of(tag):
        c = Image(img.path + "." + tag)
        with open(c.path, "wb") as f:
            f.write(pristine)
        c.contents = img.contents
        return c

    # analysis: what the GUI shows before asking
    rc, ev, _ = xjson(ctx, "check", "--map", img.path)
    assert rc == 0, ev
    info, frag, m = ev1(ev, "info"), ev1(ev, "fragmentation"), ev1(ev, "map")
    assert info["fs"].lower() == fs and info["clusters"] == m["clusters"], (info, fs)
    files = [e for e in ev if e["event"] == "file"]
    assert len(files) == frag["listed"] <= 500 and frag["files"] + frag["folders"] > 0, frag
    assert all(f["pieces"] > 1 for f in files), files[:3]
    ncells = -(-m["clusters"] // m["per"])
    assert len(m["cells"]) == ncells and set(m["cells"]) <= set("0123"), m["per"]

    # "this drive has no moving parts" (event info) only when sure: an
    # image, also attached as a device (loop, hdiutil), is a file on some other
    # drive, so telling its user that fragmentation costs no speed would be a guess
    assert info["media"] == "unknown", info
    dev = img.attach()
    try:
        rc, ev, _ = xjson(ctx, "check", dev)
        assert rc == 0 and ev1(ev, "info")["media"] == "unknown", ev
    finally:
        img.detach()
    for media in ("solid", "hdd", "unknown"):
        rc, ev, _ = xjson(ctx, "check", img.path, env=ctx.env(XFDEFRAG_MEDIA=media))
        assert ev1(ev, "info")["media"] == media, ev

    # mistakes the GUI must be told about by code, with the volume untouched
    rc, ev, _ = xjson(ctx, "defrag", img.path)
    assert rc == 2 and codes(ev) == ["usage"], ev
    rc, ev, _ = xjson(ctx)
    assert rc == 2 and codes(ev) == ["usage"], ev
    rc, ev, _ = xjson(ctx, "check", "/dev/xfdefrag-no-such-device")
    assert rc == 1 and codes(ev) == ["not_found"], ev
    rc, ev, _ = xjson(ctx, "check", img.path, "-f", "/no/such/file")
    assert rc == 1 and codes(ev) == ["no_such_file"], ev
    rc, ev, _ = xjson(ctx, "-V")
    assert rc == 0 and ev1(ev, "version")["version"], ev
    # the engine has no help text (ADR-003): -h only ends, as the CLI did with --json
    rc, ev, _ = xjson(ctx, "-h")
    assert rc == 0 and [e["event"] for e in ev] == ["done"], ev
    assert open(img.path, "rb").read() == pristine, "an error run changed the volume"
    # a closed stdin is a stop, which recover ignores: a failed open stays exit 1
    # with its own error, not exit 3 "stopped"
    junk = os.path.join(ctx.tmp, label + "-notfat.img")
    with open(junk, "wb") as f:
        f.write(bytes(510) + b"\x55\xaa")
        f.truncate(4 << 20)
    rc, ev, _ = xjson(ctx, "recover", junk, stdin=subprocess.DEVNULL)
    assert rc == 1 and codes(ev) == ["not_fat"], (rc, ev)
    os.remove(junk)

    # recover on a corrupt volume (FATs zeroed) must fail ("inconsistent"),
    # so that the app does not mount it again (keep_after in
    # gui/src/engine.rs)
    if fs != "exfat":
        c = copy_of("corrupt")
        insp = fsinspect.FS(c.path)
        with open(c.path, "r+b") as f:
            f.seek(insp.rsvd * insp.ss)
            f.write(bytes(insp.nf * insp.fatsz * insp.ss))
        rc, ev, _ = xjson(ctx, "recover", c.path)
        assert rc == 1 and "inconsistent" in codes(ev), ev
        os.remove(c.path)

    # the plan of a dry run is the plan of the real run
    rc, ev, _ = xjson(ctx, "defrag", "-n", "-c", img.path)
    plan = ev1(ev, "plan")
    assert rc == 0 and plan["dry_run"] and ev1(ev, "result")["dry_run"], ev[-3:]
    assert not plan["nothing_to_do"], plan
    assert open(img.path, "rb").read() == pristine, "--dry-run changed the volume"

    # "stop" on stdin, and stdin closed: stop without leaving anything half-moved (exit 3)
    for how in ("stop", "closed"):
        c = copy_of(how)
        if how == "stop":
            p = subprocess.Popen([XFDEFRAG, "defrag", "-y", "-c", c.path],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL, env=ctx.env())
            with watchdog(p, "defrag (stop on stdin)"):
                p.stdin.write(b"stop\n")
                p.stdin.flush()
                out = p.stdout.read()
                rc = p.wait(timeout=TIMEOUT)
            p.stdin.close()
            ev = parse_events(out, rc)
        else:
            rc, ev, _ = xjson(ctx, "defrag", "-y", "-c", c.path, stdin=subprocess.DEVNULL)
        assert rc == 3 and ev1(ev, "result")["stopped"], (how, rc, ev[-3:])
        p2 = dict(ev1(ev, "plan"), dry_run=True)
        assert p2 == plan, (how, p2, plan)
        # stopped before the first write (the usual case here): nothing was
        # touched, so there is nothing to re-check
        rck = [e for e in ev if e["event"] == "recheck"]
        assert all(e["consistent"] for e in rck), ev[-3:]
        if not rck:
            assert ev1(ev, "result")["steps"] == 0, ev[-3:]
            assert open(c.path, "rb").read() == pristine, "%s: a stop before writing wrote" % how
        verify(ctx, c, fs, man, "%s stopped (%s)" % (label, how))
        os.remove(c.path)

    # the reader of stdout goes away: stop cleanly instead of dying of SIGPIPE
    c = copy_of("pipe")
    p = subprocess.Popen([XFDEFRAG, "defrag", "-y", "-c", c.path],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, env=ctx.env())
    with watchdog(p, "defrag (stdout closed)"):
        json.loads(p.stdout.readline())  # gone after the first line
        p.stdout.close()
        rc = p.wait(timeout=TIMEOUT)
    p.stdin.close()
    assert rc == 3, "closed stdout: exit %d, expected 3 (stopped)" % rc
    verify(ctx, c, fs, man, label + " stdout closed")
    os.remove(c.path)

    # --fd: the descriptor must be DEVICE, and open for writing to write
    c = copy_of("fd")
    other = copy_of("other")
    ro = os.open(c.path, os.O_RDONLY)
    wrong = os.open(other.path, os.O_RDWR)
    try:
        rc, ev, _ = xjson(ctx, "defrag", "-y", "--fd", str(wrong), c.path, pass_fds=(wrong,))
        assert rc == 1 and codes(ev) == ["fd_mismatch"], ev
        rc, ev, _ = xjson(ctx, "defrag", "-y", "--fd", str(ro), c.path, pass_fds=(ro,))
        assert rc == 1 and codes(ev) == ["fd_mismatch"], ev
        rc, ev, _ = xjson(ctx, "check", "--fd", str(ro), c.path, pass_fds=(ro,))
        assert rc == 0 and ev1(ev, "info"), ev[-3:]
    finally:
        os.close(ro)
        os.close(wrong)
    # mounted: the engine never unmounts (ADR-003), it refuses
    fd = os.open(c.path, os.O_RDWR)
    c.mount(readonly=True)
    try:
        rc, ev, _ = xjson(ctx, "defrag", "-y", "--fd", str(fd), c.path, pass_fds=(fd,))
    finally:
        c.unmount()
        os.close(fd)
    assert rc == 1 and codes(ev) == ["mounted"], ev
    assert open(c.path, "rb").read() == pristine, "a refused --fd run changed the volume"
    fd = os.open(c.path, os.O_RDWR)
    try:
        rc, ev, _ = xjson(ctx, "defrag", "-y", "-c", "--fd", str(fd), c.path, pass_fds=(fd,))
    finally:
        os.close(fd)
    assert rc == 0 and ev1(ev, "recheck")["consistent"], ev[-3:]
    verify(ctx, c, fs, man, label + " --fd")
    os.remove(other.path)

    # the full run: progress, result; the same layout as another run and the --fd one
    rc, ev, _ = xjson(ctx, "defrag", "-y", "-c", img.path)
    assert rc == 0 and not ev1(ev, "result")["stopped"], ev[-3:]
    prog = [e for e in ev if e["event"] == "progress"]
    assert prog and prog[-1]["phase"] == "done", prog[-1:]
    phases = {"start", "defragment", "make_room", "consolidate", "mark_contiguous", "done"}
    assert {e["phase"] for e in prog} <= phases, {e["phase"] for e in prog}
    assert all(len(e["cells"]) == ncells and set(e["cells"]) <= set("012345") for e in prog)
    plain = copy_of("plain")
    ctx.xfdefrag("defrag", "-y", "--no-map", "-c", plain.path)
    # every file and folder where the other runs put it (the bytes of
    # the images differ where the journal kept on the volume was: its
    # deleted entry has the time of the run, its header a random run id)
    def layout(path):
        return sorted(fsinspect.FS(path).files())
    la, lp, lc = layout(img.path), layout(plain.path), layout(c.path)
    if not la == lp == lc:
        diff = [x for x in la + lc if x not in lp] + [x for x in lp if x not in la or x not in lc]
        raise AssertionError("--fd or a second run changed what defrag does: %s" %
                             sorted({x[0] for x in diff})[:5])
    a, b = open(img.path, "rb").read(), open(plain.path, "rb").read()
    nbytes = sum(1 for x, y in zip(a, b) if x != y)
    os.remove(c.path)
    os.remove(plain.path)
    verify(ctx, img, fs, man, label)

    # copy, then an interrupted run and its recovery
    src = os.path.join(ctx.tmp, "json-src.bin")
    with open(src, "wb") as f:
        f.write(random.Random(seed).randbytes(700000))
    rc, ev, _ = xjson(ctx, "copy", "-y", src, img.path + ":/STOPPED.BIN", stdin=subprocess.DEVNULL)
    assert rc == 3 and "STOPPED.BIN" not in str(fsinspect.FS(img.path).files()), ev[-3:]
    rc, ev, _ = xjson(ctx, "copy", "-y", src, img.path + ":/JSONCOPY.BIN")
    cp = ev1(ev, "copy")
    assert rc == 0 and cp["size"] == 700000 and not cp["dry_run"], ev[-3:]
    assert [e for e in ev if e["event"] == "progress"][-1]["bytes_copied"] == 700000, ev[-4:]
    assert ev1(ev, "recheck")["consistent"], ev[-3:]
    rc, ev, _ = xjson(ctx, "recover", img.path)
    assert rc == 0 and not ev1(ev, "recover")["found"], ev
    # a copy cut short, as if on another computer: only the journal kept on
    # the volume is left, and check must still say a run was interrupted
    rc, ev, _ = xjson(ctx, "copy", "-y", src, img.path + ":/CUT.BIN",
                      env=ctx.env(XFDEFRAG_CRASH_AFTER=9))
    assert rc == 99, "crash run exited %d" % rc
    for j in os.listdir(ctx.state):
        os.remove(os.path.join(ctx.state, j))
    rc, ev, _ = xjson(ctx, "check", img.path)
    assert rc == 0 and "interrupted_run" in codes(ev, "warning"), ev[:3]
    rc, ev, _ = xjson(ctx, "recover", img.path)
    assert rc == 0 and ev1(ev, "recover")["found"], ev
    # fsck.exfat does not report a volume left marked dirty
    assert not is_dirty(img.path), "recover from the volume's journal left it dirty"
    rc, ev, _ = xjson(ctx, "check", img.path)
    assert "interrupted_run" not in codes(ev, "warning"), ev[:3]
    assert {e["path"] for e in ev if e["event"] == "folder"} == \
        {e[0] for e in fsinspect.FS(img.path).files() if e[1]}, "folder events"
    os.remove(src)
    ok, out = img.fsck(fs)
    assert ok, out
    rc, ev, _ = xjson(ctx, "list")
    assert rc == 0 and {e["event"] for e in ev} <= {"volume", "done"}, ev
    os.remove(img.path)
    return "events, codes, stop by stdin/EOF/closed stdout, --fd; same layout in three " \
        "runs (%d bytes differ)" % nbytes


def live_map_errors(ev, end):
    """What a user would see wrong on the live map of a run: its events, all
    of them (XFDEFRAG_ALL_PROGRESS), against `end`, the cells of a later
    `check --map`.  A cell, here one cluster, may change only where the step
    under way reads or writes; when a file begins or is given up, what it has
    in place may also turn from in pieces to in use, or back (ADR-021)."""
    cells = list(ev1(ev, "map")["cells"])
    prog = [e for e in ev if e["event"] == "progress"]
    bad, work, steps, name, begun = [], set(), 0, None, 0
    for n, e in enumerate(prog):
        gave_up = e["steps"] != steps  # maybe: after the last step it could take
        if gave_up:
            work, steps = set(), e["steps"]
        # the new path comes one event before the map knows where it goes
        begun = 2 if (e["phase"], e["path"]) != name else begun - 1
        name = (e["phase"], e["path"])
        for i, c in enumerate(e["cells"]):
            if c in "45":
                work.add(i)
            elif c != cells[i]:
                if c == "3" and end[i] != "3":
                    bad.append("event %d: cell %d shows as system" % (n, i))
                elif i not in work and not (begun > 0 and cells[i] + c in ("12", "21")) \
                        and not (gave_up and cells[i] + c == "12"):
                    bad.append("event %d: cell %d goes %s>%s with nothing done there" % (n, i, cells[i], c))
                cells[i] = c
    # the recovery journal is on the drive from before the first map, and goes
    # after the last
    if any(a != b and a + b + ev1(ev, "map")["cells"][i] != "303"
           for i, (a, b) in enumerate(zip(prog[-1]["cells"], end))):
        bad.append("the last map is not the drive's")
    return bad


def case_live_map(ctx, fs, size_mb, spc, seed):
    """The window's map shows the work, event by event."""
    label = "live-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    rc, ev, _ = xjson(ctx, "defrag", "-y", "-c", img.path, env=ctx.env(XFDEFRAG_ALL_PROGRESS=1))
    assert rc == 0, ev[-3:]
    _, ck, _ = xjson(ctx, "check", "--map", img.path)
    assert ev1(ck, "map")["per"] == 1
    bad = live_map_errors(ev, ev1(ck, "map")["cells"])
    assert not bad, "%d: %s" % (len(bad), bad[:5])
    # every byte written is read back and reported, because the time left depends on it
    end = [e for e in ev if e["event"] == "progress"][-1]
    assert end["bytes_verified"] == end["bytes_copied"] > 0, end
    steps = ev1(ev, "result")["steps"]
    assert steps > 0, "nothing was moved: the map was not tried"
    os.remove(img.path)
    return "%d steps, every cell changed where the work was" % steps


def case_json_stop(ctx, fs, size_mb, spc, seed):
    """"stop" on stdin once a step has been written (the GUI's Stop
    button mid-run): it stops between steps, closes the journal and re-checks
    the volume (exit 3).  case_json only reaches the stop before writing."""
    label = "jsonstop-%s-%dM-seed%d" % (fs, size_mb, seed)
    try:
        img, man = make_case(ctx, label, fs, size_mb, spc, seed)
    except OSCorrupted as e:
        return refuses_corrupt(ctx, e)
    jdir = os.path.join(ctx.tmp, label + ".journals")
    os.makedirs(jdir)
    p = subprocess.Popen([XFDEFRAG, "defrag", "-y", "-c", img.path],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, env=ctx.env(XFDEFRAG_STATE_DIR=jdir))
    out, sent, sent_steps = b"", False, 0
    with watchdog(p, "defrag (stop after a step)"):
        for line in p.stdout:
            out += line
            e = json.loads(line)
            if not sent and e["event"] == "progress" and e["steps"] >= 1 \
                    and e["phase"] != "done":
                try:
                    p.stdin.write(b"stop\n")
                    p.stdin.flush()
                    sent, sent_steps = True, e["steps"]
                except BrokenPipeError:  # it had already exited
                    pass
        rc = p.wait(timeout=TIMEOUT)
    with contextlib.suppress(BrokenPipeError):  # "stop" still buffered for an exited run
        p.stdin.close()
    ev = parse_events(out, rc)
    # progress events come every 0.25 s at most: the stop can come after the
    # last step, or never ("Nothing to do" has no result event).  A stop read
    # after the last step's final check lets the run finish (exit 0, maybe
    # after a 'stopping' event).  Once sent, at most one more step may
    # complete before the stdin thread reads it, however many events the
    # reader had not read yet.
    if rc == 0 and not any(e["stopped"] for e in ev if e["event"] == "result"):
        if sent:
            last = [e["steps"] for e in ev if e["event"] == "progress" and e["phase"] != "done"][-1]
            assert last - sent_steps <= 1, "stop ignored: %d steps after the send" \
                % (last - sent_steps)
        os.remove(img.path)
        return Skip("the run ended before a stop after a step written reached it")
    res = ev1(ev, "result")
    assert rc == 3 and res["stopped"] and res["steps"] >= 1, (rc, ev[-3:])
    assert ev1(ev, "recheck")["consistent"], ev[-3:]
    assert os.listdir(jdir) == [], "%s: journal left after the stop: %s" % (label, os.listdir(jdir))
    verify(ctx, img, fs, man, label)
    os.remove(img.path)
    return "stopped after %d step(s); journal closed, volume consistent" % res["steps"]


def check_can_run():
    """Stop with a message, not a losetup/mkfs error later on."""
    if not os.path.exists(XFDEFRAG):
        sys.exit("%s not found: build it first (cargo build --release --manifest-path "
                 "rust/Cargo.toml -p xfdefrag-json), or give it with --bin" % XFDEFRAG)
    if not IS_MAC and os.geteuid() != 0:
        sys.exit("on Linux the tests need root (losetup/mount)")


# Phrases of the engine's messages that some cases only test for in an 'if'
# or a 'not in': reworded, those checks would stop checking without failing.
# So they must stay in the sources word for word; change a case before its
# phrase.  (A phrase a case asserts is there fails that case when reworded.)
CONDITION_PHRASES = ("this computer only", "cleanly", "Repair now")


def check_condition_phrases():
    src = os.path.join(REPO, "rust", "engine", "src")
    text = "".join(open(os.path.join(d, f), encoding="utf-8").read()
                   for d, _, fs in sorted(os.walk(src)) for f in sorted(fs) if f.endswith(".rs"))
    gone = [p for p in CONDITION_PHRASES if p not in text]
    if gone:
        sys.exit("tests rely on these phrases, no longer in rust/engine/src: %s" % gone)


def main():
    global XFDEFRAG
    check_condition_phrases()
    ap = argparse.ArgumentParser()
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--short", action="store_true",
                    help="about half of --quick: what matters most on a slow runner (macOS CI)")
    ap.add_argument("--only", default="")
    ap.add_argument("--seeds", type=int, default=0)
    ap.add_argument("--bin", default=XFDEFRAG,
                    help="the engine's test driver (default: %(default)s)")
    args = ap.parse_args()
    XFDEFRAG = os.path.abspath(args.bin)
    check_can_run()
    ctx = Ctx()

    if args.short:
        args.quick = True
    seeds = list(range(1, (args.seeds or (1 if args.short else 2 if args.quick else 4)) + 1))
    cases = []

    def add(kind, fn, a, short=True):
        """'short=False': left out with --short, which CI runs on macOS
        (pull requests, main and releases: about 30 min).  The cases that
        set a sector size or call mkfs.vfat/mkfs.exfat or fsck.vfat/fsck.exfat
        (not installed on the macOS job) are reported there as SKIP.  A
        case's name, its kind and args, must be unique: --only and the
        FAILED lines go by it."""
        if short or not args.short:
            cases.append((kind, fn, a))

    for s in seeds:
        add("defrag", case_defrag, ("exfat", 64, 1, s))      # 512 B clusters
        add("defrag", case_defrag, ("exfat", 96, 8, s))      # 4 KiB clusters
        add("defrag", case_defrag, ("exfat", 128, 64, s, ("-c",)))
        add("defrag", case_defrag, ("fat32", 96, 1, s))
    add("old-fat", case_old_fat, ("fat12",))
    add("old-fat", case_old_fat, ("fat16",))
    add("format", case_format, ("fat32", "exfat", 64 << 10, 256, "Fotos ñandú"))
    add("format", case_format, ("exfat", "fat32", 4 << 10, 384, "mi usb"))
    add("format", case_format, ("fat16", "exfat", 1 << 20, 128, "GRANDE"), short=False)
    add("format", case_format, ("exfat", "fat32", 1 << 10, 160, ""), short=False)
    add("format-cut", case_format_cut, ("exfat",))
    add("format-cut", case_format_cut, ("fat32",), short=False)
    add("defrag", case_defrag, ("exfat", 64, 8, 77, ("--keep-chains",)), short=False)
    add("defrag", case_defrag, ("fat32", 96, 2, 78, ("-c",)), short=False)
    add("args", case_args, ("exfat", 64, 8, 51), short=False)
    add("args", case_args, ("fat32", 96, 1, 52))           # a FAT32 long name typed as a path
    add("cli", case_cli, ("exfat", 64, 8, 41))
    add("cli", case_cli, ("fat32", 96, 1, 42))
    add("select", case_select, ("exfat", 64, 8, 31))
    add("select", case_select, ("fat32", 96, 1, 32))
    add("copy", case_copy, ("exfat", 64, 1, 5), short=False)
    add("copy", case_copy, ("exfat", 64, 8, 6))
    add("copy", case_copy, ("fat32", 96, 1, 7))
    add("copy", case_copy_verify, ("exfat", 48, 4, 23))
    add("copy-grow", case_copy_grow, (32, 8), short=False)
    add("copy-exact", case_copy_grow_exact, (32, 8), short=False)
    add("copy", case_copy_verify, ("fat32", 64, 1, 24), short=False)
    for layout in ("after", "moved", "linked", "linked-nofat"):
        for torn in (False, True):
            add("copy-dir", case_copy_dir_crash, (layout, torn), short=False)
    add("copy-nospace", case_copy_too_big, (), short=False)
    add("copy-start", case_copy_start, ("exfat", 32, 8))
    add("copy-start", case_copy_start, ("fat32", 40, 1))
    add("copy-start", case_copy_start_journal, ())
    add("recover-wiped", case_recover_wiped, (), short=False)
    add("dir-damage", case_dir_damage, ("fat32",), short=False)
    add("dir-damage", case_dir_damage, ("exfat",), short=False)
    add("crash-jdrive", case_journal_drive_copy, (), short=False)
    add("guards", case_guards, ("exfat", 64, 8, 61))
    add("guards", case_guards, ("fat32", 96, 1, 62), short=False)
    add("crash", case_crash, ("exfat", 32, 8, 16, True, False, 4096))
    add("mbr4k", case_mbr4k, ())
    add("gpt", case_gpt, ())
    add("fsinfo", case_fsinfo, ())
    add("fds", case_closed_fds, ())
    add("upcase", case_upcase, ())
    add("names", case_nfd, ())
    add("recover", case_recover_fsck, ())
    add("recover-rerun", case_recover_rerun, ("fat32",))
    add("recover-rerun", case_recover_rerun, ("exfat",))
    add("recover-fat1", case_recover_fat1, ("fat32",))
    add("recover-stale", case_recover_stale, ())
    add("recover-clean", case_recover_clean, ("fat32", 64, 1, 81))
    add("recover-clean", case_recover_clean, ("exfat", 32, 4, 82))
    add("crash", case_journal_home, ("fat32", 64, 1, 17))
    add("json", case_json, ("exfat", 64, 8, 71))
    add("json", case_json, ("fat32", 96, 1, 72), short=False)
    add("live-map", case_live_map, ("exfat", 16, 16, 3))  # a cell for each cluster
    add("jsonstop", case_json_stop, ("fat32", 96, 1, 72), short=False)
    for torn in (False, True):
        add("crash", case_copy_crash, ("exfat", 48, 4, 21, torn), short=torn)
        add("crash", case_copy_crash, ("fat32", 64, 1, 22, torn), short=torn)
        add("crash", case_crash, ("exfat", 32, 4, 11, torn), short=torn)
        # in --short also cut cleanly: only a clean cut leaves a multi-block
        # write that never started
        add("crash", case_crash, ("fat32", 64, 1, 12, torn))
        add("crash", case_crash, ("exfat", 32, 4, 14, torn, True), short=torn)
        add("crash", case_crash, ("fat32", 64, 1, 15, torn, True), short=torn)

    for kind, fn, a in cases:
        name = "%s %s" % (kind, " ".join(str(x) for x in a))
        if args.only and args.only not in name:
            continue
        t0 = time.time()
        try:
            info = fn(ctx, *a)
            if isinstance(info, Skip):
                ctx.skipped += 1
                print("SKIP  %-46s %5.1fs  %s" % (name, time.time() - t0, info), flush=True)
            else:
                ctx.passed += 1
                print("PASS  %-46s %5.1fs  %s" % (name, time.time() - t0, info), flush=True)
        except Exception as e:  # noqa: BLE001
            if not isinstance(e, AssertionError):
                import traceback
                e = RuntimeError(traceback.format_exc())
            ctx.failures.append((name, e))
            print("FAIL  %-46s %5.1fs\n%s" % (name, time.time() - t0, e), flush=True)
    if ctx.passed + ctx.skipped + len(ctx.failures) == 0:
        shutil.rmtree(ctx.tmp, ignore_errors=True)
        sys.exit("no test case matches --only %r" % args.only)
    for name, e in ctx.failures:
        print("\n--- FAILED: %s\n%s" % (name, e))
    if ctx.refused:
        print("\nThe OS driver corrupted %d test volume(s) while filling them; xfdefrag refused "
              "each one and left it untouched (%d were then repaired with fsck and tested)."
              % (ctx.refused, ctx.repaired))
    print("\n%d passed, %d skipped, %d failed" % (ctx.passed, ctx.skipped, len(ctx.failures)))
    if not ctx.failures:
        shutil.rmtree(ctx.tmp, ignore_errors=True)
    else:
        print("work directory:", ctx.tmp)
    sys.exit(1 if ctx.failures else 0)


if __name__ == "__main__":
    main()
