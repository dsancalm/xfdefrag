#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Stress test: a nearly full volume (about 97%) with heavily interleaved files.

Big disk images are written in parallel in small chunks after half of many
small files were deleted, which is about the worst layout a volume can get.
The engine (rust/xfdefrag-json, built as run_tests.py says) is run twice;
after each run the OS fsck must pass, every file must be byte-identical, and
no file that was in one piece may have been split.

    python3 tests/stress_full.py [exfat|fat32 ...]
"""
import os
import random
import shutil
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import fsinspect as F  # noqa: E402
import run_tests as T  # noqa: E402


def pieces(path):
    return {f[0]: len(F.extents(f[3])) for f in F.FS(path).files() if not f[1]}


def main():
    kinds = sys.argv[1:] or ["exfat", "fat32"]
    T.check_can_run()  # the engine's test driver, as run_tests.py builds it
    work = tempfile.mkdtemp(prefix="xfdefrag-stress-")
    env = dict(os.environ, XFDEFRAG_STATE_DIR=os.path.join(work, "state"))
    ok_all = True
    tested = 0
    for fs in kinds:
        p = os.path.join(work, "full-%s.img" % fs)
        with open(p, "wb") as f:
            f.truncate(512 << 20)
        img = T.Image(p)
        img.mkfs(fs, "FULL", 16 if fs == "exfat" else 8)
        mnt = img.mount()
        rnd = random.Random(9)
        try:
            small = [os.path.join(mnt, "s%04d.bin" % i) for i in range(800)]
            for i in range(0, 800, 40):
                T.write_interleaved(small[i:i + 40],
                                    [rnd.randint(4096, 300000) for _ in range(40)], 32768, rnd)
            for q in small[::2]:
                os.remove(q)
            st = os.statvfs(mnt)
            free = st.f_bavail * st.f_frsize
            big = [os.path.join(mnt, "IMG%d.img" % i) for i in range(5)]
            T.write_interleaved(big, [int(free * 0.97 / 5)] * 5, 65536, rnd)
        except (OSError, T.DiskFull) as e:
            print("fill stopped early:", e)
        finally:
            img.unmount()
        ok, out = img.fsck(fs)
        if not ok:
            print(fs, ": the OS left the volume inconsistent; skipped")
            os.remove(p)
            continue
        tested += 1
        before = T.image_contents(p)
        fs_ok = True
        for rnd_no in (1, 2):
            start = pieces(p)
            t0 = time.time()
            r = T.engine(["defrag", p, "-y"], env)
            el = time.time() - t0
            end = pieces(p)
            fsck_ok, _ = img.fsck(fs)
            dirty = T.is_dirty(p)
            same = T.image_contents(p) == before
            split = [k for k, n in end.items() if n > 1 and start.get(k, 1) <= 1]
            frag0 = sum(1 for n in start.values() if n > 1)
            frag1 = sum(1 for n in end.values() if n > 1)
            res = [e for e in r.events if e["event"] == "result"]
            summary = "defragmented %(defragmented)d, failed %(failed)d" % res[0] if res \
                else "nothing to do"
            print("%s run %d: rc=%d %4.0fs  fragmented %d -> %d  fsck=%s dirty=%s identical=%s split=%d  %s"
                  % (fs, rnd_no, r.returncode, el, frag0, frag1, fsck_ok, dirty, same, len(split),
                     summary))
            if r.returncode != 0 or not fsck_ok or dirty or not same or split:
                ok_all = fs_ok = False
                print(r.out[-4000:])
        if fs_ok:
            os.remove(p)
    if ok_all:
        shutil.rmtree(work)
    else:
        print("work directory:", work)
    if not tested:
        sys.exit("nothing tested: the OS left every volume inconsistent")
    sys.exit(0 if ok_all else 1)


if __name__ == "__main__":
    main()
