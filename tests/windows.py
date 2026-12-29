#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""The engine on Windows, on volumes that Windows has mounted (ADR-034).

    python tests/windows.py DIR     as an administrator; DIR for the disks
    python tests/windows.py window DIR     only the disk of gui/tests/window.ps1

For exFAT, FAT32 and NTFS, on a virtual disk made and filled by Windows: the
engine reads the volume while it is in use, refuses to write on it if a file is
open, defragments it after a cut at half way, copies a file onto it and formats
it. Each time, Windows mounts it again by itself, chkdsk finds nothing to
correct and every file is as it was.
"""
import os
import random
import subprocess
import sys
import time

import ntfs
from ntfs import compare, engine, fill, sums

ntfs.ENGINE += ".exe"
DEV = "V:"
ROOT = "V:/"
LABEL = "Año nuevo"
FORMATS = {"exFAT": "fs=exfat", "FAT": "fs=fat32 unit=4096", "NTFS": "fs=ntfs"}


def diskpart(*lines):
    p = subprocess.run(["diskpart"], input="\n".join(lines) + "\nexit\n",
                       capture_output=True, text=True, errors="replace")
    if p.returncode:
        sys.exit(f"diskpart {lines}:\n{p.stdout}")


def make(vhd, fmt, mb=600):
    diskpart(f"create vdisk file={vhd} maximum={mb} type=fixed", f"select vdisk file={vhd}",
             "attach vdisk", "convert mbr", "create partition primary",
             f"format {fmt} quick label=LAB", "assign letter=V")


def back():
    """Windows has the volume again, without anyone asking for it."""
    for _ in range(20):
        if os.path.exists(ROOT):
            return
        time.sleep(0.5)
    sys.exit("the volume did not come back")


def chkdsk(when):
    p = subprocess.run(["chkdsk", DEV, "/f", "/x"], capture_output=True, text=True, errors="replace", input="")
    print(f"  chkdsk {when}: {p.returncode}")
    if p.returncode:
        sys.exit(p.stdout)


def same(want, when):
    back()
    print(f"  {when}:")
    got = sums(ROOT)
    got.pop("XFDEFRAG.JNL", None)  # of a run that was cut
    if not compare(want, got):
        sys.exit(1)


def windows_writes(want, name):
    """Windows writes on the volume. If it remembered the free space from before
    the engine ran, it would write over the files that were moved."""
    back()
    with open(f"{ROOT}{name}", "wb") as f:
        f.write(random.Random(name).randbytes(20_000_000))
    want[name] = sums(ROOT)[name]


def pieces():
    ev = engine("check", DEV)
    return next(e for e in ev if e["event"] == "fragmentation")["files"]


def volume():
    ev = engine("list", "--all")
    if any(e.get("mounted_at", "").upper().startswith("C:") for e in ev):
        sys.exit("the drive of Windows is in the list")
    return next(e for e in ev if e.get("device") == DEV)


def one(fs, where):
    vhd = os.path.join(where, f"{fs}.vhd")
    make(vhd, FORMATS[fs])
    fill(ROOT)
    want = sums(ROOT)
    v = volume()
    if (v["fs"], v["label"], v["mounted_at"]) != (fs, "LAB", "V:\\") or not v["size"]:
        sys.exit(f"list: {v}")
    n = pieces()
    print(f"  {n} files in pieces")
    if not n:
        sys.exit("nothing to do: the test proves nothing")

    with open(f"{ROOT}/tiny.txt", encoding="ascii"):
        ev = engine("defrag", "-y", DEV, rc=1)
        if not any(e.get("code") == "busy" for e in ev):
            sys.exit(f"with a file open: {ev}")
    same(want, "refused with a file open")

    engine("defrag", "-y", DEV, rc=99, XFDEFRAG_CRASH_AFTER="60", XFDEFRAG_CRASH_TORN="1")
    back()
    engine("recover", "-y", DEV)
    windows_writes(want, "after 1.bin")
    same(want, "cut and recovered")
    chkdsk("after the recovery")

    engine("defrag", "-y", "-c", DEV)
    windows_writes(want, "after 2.bin")
    same(want, "defragmented")
    if pieces():
        sys.exit("there are still files in pieces")
    chkdsk("after the defragmentation")

    if fs != "NTFS":
        src = os.path.join(where, "nueva.bin")
        with open(src, "wb") as f:
            f.write(random.Random(3).randbytes(30_000_001))
        engine("copy", src, f"{DEV}:/carpeta con ñ")
        back()
        got = sums(ROOT)
        want["carpeta con ñ/nueva.bin"] = sums(where)["nueva.bin"]
        if not compare(want, got):
            sys.exit(1)
        # in the local time of this computer, as Windows reads it
        if abs(os.path.getmtime(src) - os.path.getmtime(f"{ROOT}carpeta con ñ/nueva.bin")) > 2:
            sys.exit("the date of the copy is another")
        chkdsk("after the copy")

    # killed, with nobody to tell Windows that the volume has changed
    os.mkdir(f"{ROOT}more")
    fill(f"{ROOT}more", small=20, big=4)
    want = sums(ROOT)
    engine("defrag", "-y", DEV, rc=99, XFDEFRAG_CRASH_AFTER="30")
    windows_writes(want, "after 3.bin")
    same(want, "killed and then used")

    for to in FORMATS:
        kind = "fat32" if to == "FAT" else to.lower()
        label = "XFDEFRAG" if to == "FAT" else LABEL    # only ASCII on FAT32
        engine("format", "-y", "--type", kind, "--label", label, DEV)
        back()
        v = volume()
        if (v["fs"], v["label"]) != (to, label):
            sys.exit(f"formatted as {to}: {v}")
        chkdsk(f"formatted as {to}")
        fill(ROOT, small=20, big=2)
        now = sums(ROOT)
        chkdsk(f"with files on {to}")
        same(now, f"written by Windows on {to}")

    # a format that is cut can be done again: the drive is still in the list
    engine("format", "-y", "--type", "exfat", DEV, rc=99, XFDEFRAG_CRASH_AFTER="3")
    time.sleep(1)
    try:
        os.listdir(ROOT)
    except OSError as e:
        print(f"  format cut on NTFS: {e}", flush=True)
    print(f"  format cut on NTFS: in the list as {volume()['fs']}")
    engine("format", "-y", "--type", "exfat", DEV)
    back()
    chkdsk("formatted again")
    diskpart(f"select vdisk file={vhd}", "detach vdisk")


def for_the_window(where):
    """A drive that takes some seconds to defragment."""
    make(os.path.join(where, "window.vhd"), FORMATS["exFAT"], 3000)
    r = random.Random(4)
    files = [open(f"{ROOT}video {i}.bin", "wb", buffering=0) for i in range(4)]
    for _ in range(40):
        for f in files:
            f.write(r.randbytes(5_000_000))
            os.fsync(f.fileno())
    for f in files:
        f.close()


def main():
    where = os.path.abspath(sys.argv[-1])
    os.makedirs(where, exist_ok=True)
    if sys.argv[1] == "window":
        for_the_window(where)
        return
    for fs in FORMATS:
        print(fs, flush=True)
        one(fs, where)


if __name__ == "__main__":
    main()
