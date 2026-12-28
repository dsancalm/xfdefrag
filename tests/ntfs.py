#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""NTFS from end to end, with Windows as the judge (ADR-032, ADR-033).

Windows makes the volumes and, once the engine has worked on them, chkdsk
and the hashes of the files say whether they are still right: no other system
has a complete check of NTFS. .github/workflows/ntfs.yml runs the three parts:

    tests/ntfs.ps1 make DIR     Windows: volumes full of files in pieces
    tests/ntfs.py engine DIR    Linux: defragment, cut, recover, format
    tests/ntfs.py mac DIR       macOS: the same on a disk, and mount it
    tests/ntfs.ps1 check DIR    Windows: chkdsk, and every file as it was

The other commands are for those: 'fill' and 'hard' write the files, 'sums'
keeps their hashes and 'compare' checks them.
"""
import hashlib
import json
import os
import random
import shutil
import struct
import subprocess
import sys
import tempfile
import unicodedata

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ENGINE = os.path.join(REPO, "rust", "target", "release", "xfdefrag-json")
SKIP_DIRS = {"System Volume Information", "$RECYCLE.BIN", ".Spotlight-V100",
             ".fseventsd", ".Trashes"}
STREAM = "streams.txt:hidden"
UNITS = [1, 2, 4, 8, 16, 32, 64]  # KiB


# ------------------------------------------------------------------
# Files
# ------------------------------------------------------------------

def fill(root, small=600, big=8):
    """Files written in turns, so that they end up in pieces."""
    r = random.Random(1)
    for i in range(small):
        with open(f"{root}/s{i:05}.bin", "wb") as f:
            f.write(r.randbytes(r.randint(4000, 60000)))
    for i in range(0, small, 2):
        os.remove(f"{root}/s{i:05}.bin")
    os.makedirs(f"{root}/carpeta con ñ/dentro")
    files = [open(f"{root}/carpeta con ñ/dentro/big{i:02}.dat", "wb") for i in range(big)]
    for _ in range(60):
        for f in files:
            f.write(r.randbytes(50000))
            f.flush()
            os.fsync(f.fileno())
    for f in files:
        f.close()
    with open(f"{root}/tiny.txt", "w") as f:
        f.write("in its own record")
    open(f"{root}/empty.txt", "w").close()


def hard(root):
    """Windows only: a file in thousands of pieces, whose list takes several
    records, and one of each kind that is stored in another way."""
    r = random.Random(2)
    os.mkdir(f"{root}/p")
    for i in range(6000):
        with open(f"{root}/p/{i:05}", "wb") as f:
            f.write(r.randbytes(16384))
    with open(f"{root}/ballast", "wb") as f:
        for _ in range((shutil.disk_usage(root).free - (4 << 20)) >> 20):
            f.write(bytes(1 << 20))
    for i in range(0, 6000, 2):
        os.remove(f"{root}/p/{i:05}")
    with open(f"{root}/thousands.bin", "wb") as f:
        for _ in range(24):
            f.write(r.randbytes(1 << 20))
    sparse = os.path.join(root, "sparse.bin")
    open(sparse, "wb").close()
    subprocess.run(["fsutil", "sparse", "setflag", sparse], check=True)
    with open(sparse, "r+b") as f:
        for i in range(60):
            f.seek(i * 1_000_000)
            f.write(r.randbytes(70000))
    os.remove(f"{root}/ballast")
    os.mkdir(f"{root}/comp")
    subprocess.run(["compact", "/c", os.path.join(root, "comp")], check=True)
    with open(f"{root}/comp/c.txt", "wb") as f:
        for i in range(400):
            f.write(b"compressed line %d " % i * 3000)
    shutil.copy("C:/Windows/explorer.exe", f"{root}/wof.exe")
    subprocess.run(["compact", "/c", "/exe:lzx", os.path.join(root, "wof.exe")], check=True)
    with open(f"{root}/{STREAM}", "wb") as f:
        f.write(r.randbytes(900_000))
    os.mkdir(f"{root}/efs")
    subprocess.run(["cipher", "/e", os.path.join(root, "efs")], check=True)
    with open(f"{root}/efs/secret.bin", "wb") as f:
        f.write(r.randbytes(700_000))
    os.link(f"{root}/thousands.bin", f"{root}/link.bin")


def sums(root):
    """name -> hash; None for what this system cannot read (encrypted files,
    or compressed in a way that only Windows knows)."""
    out = {}
    names = [STREAM] if os.path.exists(f"{root}/streams.txt") and sys.platform != "darwin" else []
    for d, dirs, files in os.walk(root):
        dirs[:] = [x for x in dirs if x not in SKIP_DIRS]
        names += [os.path.relpath(os.path.join(d, f), root) for f in files]
    for n in names:
        try:
            with open(os.path.join(root, n), "rb") as f:
                h = hashlib.file_digest(f, "sha256").hexdigest()
        except OSError:
            h = None
        out[unicodedata.normalize("NFC", n.replace("\\", "/"))] = h
    return out


def compare(want, got, may_fail=lambda n: False):
    """Whether every file is there and is as it was."""
    ok = True
    for n in sorted(want.keys() | got.keys()):
        if n not in got or n not in want:
            print(f"  {'missing' if n in want else 'new'}: {n}")
            ok = False
        elif want[n] != got[n] and not (got[n] is None and may_fail(n)):
            print(f"  different: {n} ({want[n]} -> {got[n]})")
            ok = False
    print(f"  {len(want)} files, {'equal' if ok else 'NOT EQUAL'}")
    return ok


def only_windows(n):
    return n.startswith("efs/") or n == "wof.exe"


# ------------------------------------------------------------------
# The engine
# ------------------------------------------------------------------

def engine(*args, rc=0, **env):
    """Runs the engine; its events. `rc`: how it has to end."""
    p = subprocess.Popen([ENGINE, "--json", *args], stdin=subprocess.PIPE,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, env={**os.environ, **env})
    with p.stdin, p.stdout, p.stderr:
        out = p.stdout.read()
        err = p.stderr.read()
        code = p.wait()
    if code != rc:
        sys.exit(f"{' '.join(args)}: {code} instead of {rc}\n{err}\n{out[-3000:]}")
    return [json.loads(x) for x in out.splitlines()]


def check(img, pieces=None):
    ev = engine("check", img)
    warnings = [e for e in ev if e["event"] in ("warning", "error")]
    if warnings:
        sys.exit(f"{img}: {warnings}")
    n = next(e for e in ev if e["event"] == "fragmentation")["files"]
    if pieces is not None and n != pieces:
        sys.exit(f"{img}: {n} files in pieces, not {pieces}")
    return n


def mounted_sums(img):
    """The hashes as ntfs-3g reads the volume; encrypted files, as they are."""
    with open(img, "rb") as f:
        start = struct.unpack_from("<I", f.read(512), 454)[0] * 512  # first partition
    dev = subprocess.run(["losetup", "-f", "-o", str(start), "--show", img], check=True,
                         capture_output=True, text=True).stdout.strip()
    m = tempfile.mkdtemp()
    try:
        subprocess.run(["ntfs-3g", "-o", "ro,efs_raw,streams_interface=windows",
                        dev, m], check=True)
        try:
            return sums(m)
        finally:
            subprocess.run(["umount", m], check=True)
    finally:
        os.rmdir(m)
        subprocess.run(["losetup", "-d", dev], check=True)


def linux(where):
    """The volumes in `where`, defragmented; two of them cut at half way, one
    of which is recovered; and one formatted with each cluster size."""
    os.chdir(where)
    os.environ["XFDEFRAG_STATE_DIR"] = os.path.abspath("state")
    ok = True
    for name in ("cut", "recovered"):
        shutil.copyfile("4K.vhd", f"{name}.vhd")
        engine("defrag", "-y", "-c", f"{name}.vhd", rc=99, XFDEFRAG_CRASH_AFTER="900",
               XFDEFRAG_CRASH_TORN="1")
        # the journal in this computer is lost: only the one on the volume is
        shutil.rmtree("state")
    before = mounted_sums("4K.vhd")
    engine("recover", "-y", "recovered.vhd")
    check("recovered.vhd")
    print("recovered")
    ok &= compare(before, mounted_sums("recovered.vhd"))
    for name in ("4K", "512", "64K"):
        before = mounted_sums(f"{name}.vhd")
        print(f"{name}: {check(f'{name}.vhd')} files in pieces")
        engine("defrag", "-y", "-c", f"{name}.vhd")
        check(f"{name}.vhd", 0)
        ok &= compare(before, mounted_sums(f"{name}.vhd"))
    for u in UNITS:
        img = f"format-{u}K.vhd"
        shutil.copyfile("empty.vhd", img)
        engine("format", "-y", "--type", "ntfs", "--unit", str(u << 10), "--label",
               f"Año {u}K", img)
        check(img, 0)
    return ok


def mac(where):
    """On a disk, as the app does, and with the driver of macOS."""
    ok = True

    def attached(img):
        raw = shutil.copyfile(img, img.replace(".vhd", ".img"))
        out = subprocess.run(["hdiutil", "attach", "-nomount", "-imagekey",
                              "diskimage-class=CRawDiskImage", raw],
                             check=True, capture_output=True, text=True).stdout
        return out.split()[0]

    def mounted(part):
        subprocess.run(["diskutil", "mount", part], check=True)
        out = subprocess.run(["mount"], check=True, capture_output=True, text=True).stdout
        line = next(x for x in out.splitlines() if x.startswith(f"{part} on "))
        print(line)
        return line[len(part) + 4:line.rindex(" (")]

    os.chdir(where)
    dev = attached("4K.vhd")
    engine("defrag", "-y", "-c", f"{dev}s1")
    check(f"{dev}s1", 0)
    with open("4K.json", encoding="utf-8") as f:
        want = json.load(f)
    want.pop(STREAM)
    ok &= compare(want, sums(mounted(f"{dev}s1")), only_windows)
    subprocess.run(["hdiutil", "detach", "-force", dev], check=True)

    dev = attached("empty.vhd")
    engine("format", "-y", "--type", "ntfs", "--label", "Año", f"{dev}s1")
    check(f"{dev}s1", 0)
    root = mounted(f"{dev}s1")
    ok &= unicodedata.normalize("NFC", root).startswith("/Volumes/Año")
    ok &= compare({}, sums(root))
    subprocess.run(["hdiutil", "detach", "-force", dev], check=True)
    return ok


def main():
    cmd, where, *rest = sys.argv[1:]
    if cmd == "fill":
        fill(where)
    elif cmd == "hard":
        hard(where)
    elif cmd == "sums":
        with open(rest[0], "w", encoding="utf-8") as f:
            json.dump(sums(where), f)
    elif cmd == "compare":
        with open(rest[0], encoding="utf-8") as f:
            # another Windows does not have the key of the encrypted files
            sys.exit(not compare(json.load(f), sums(where), lambda n: n.startswith("efs/")))
    else:
        sys.exit(not {"engine": linux, "mac": mac}[cmd](where))


if __name__ == "__main__":
    main()
