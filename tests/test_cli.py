#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Non-root CLI, JSON contract, synthetic filesystem, crash-recovery and
corrupt-input tests for xfdefrag.

Runs without root, losetup, mount or mkfs: builds minimal valid FAT32 and
exFAT disk images directly in Python and cross-checks results with
fsinspect.py.  Designed to run cleanly under ASan/UBSan in CI.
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

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
XFDEFRAG = os.path.join(ROOT, "xfdefrag")
sys.path.insert(0, HERE)
import fsinspect  # noqa: E402


def run_cmd(args, env=None, stdin_data=None, pass_fds=()):
    e = dict(os.environ)
    e.setdefault("NO_COLOR", "1")
    if env:
        e.update(env)
    if stdin_data is not None:
        return subprocess.run(
            [XFDEFRAG] + args,
            input=stdin_data,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=e,
            pass_fds=pass_fds,
            timeout=60,
        )
    # Keep stdin open until exit (with --json, closed stdin means "stop").
    p = subprocess.Popen(
        [XFDEFRAG] + args,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=e,
        pass_fds=pass_fds,
    )
    out = p.stdout.read()
    err = p.stderr.read()
    rc = p.wait(timeout=60)
    if p.stdin:
        p.stdin.close()
    return subprocess.CompletedProcess([XFDEFRAG] + args, rc, out, err)


def parse_json_lines(raw):
    text = raw.decode("utf-8", "strict")
    lines = [l for l in text.splitlines() if l.strip()]
    evs = [json.loads(l) for l in lines]
    assert evs and all(ev.get("v") == 1 and "event" in ev for ev in evs), evs
    assert evs[-1]["event"] == "done", evs[-1]
    return evs


# ---------------------------------------------------------------------------
# Pure-Python minimal FAT32 and exFAT image builders
# ---------------------------------------------------------------------------

def _exfat_boot_checksum(boot11):
    s = 0
    for i, b in enumerate(boot11):
        if i in (106, 107, 112):
            continue
        s = (((s & 1) << 31) | (s >> 1)) + b & 0xFFFFFFFF
    return s


def _exfat_entry_checksum(ent):
    s = 0
    for i, b in enumerate(ent):
        if i in (2, 3):
            continue
        s = (((s & 1) << 15) | (s >> 1)) + b & 0xFFFF
    return s


def _exfat_name_hash(name):
    up = name.upper().encode("utf-16-le")
    h = 0
    for b in up:
        h = (((h & 1) << 15) | (h >> 1)) + b & 0xFFFF
    return h


def build_exfat_image(path, files_spec, spc_shift=2, ncl=2048):
    """Build a valid exFAT image.
    files_spec: list of (name, data_bytes, cluster_list, nofatchain)
    Cluster 2: Allocation Bitmap
    Cluster 3: Up-case table (minimal ASCII)
    Cluster 4: Root directory
    Clusters 5+: available for files
    """
    ss = 512
    cs = ss << spc_shift
    fat_off_sec = 24
    fat_secs = ((ncl + 2) * 4 + ss - 1) // ss
    heap_sec = fat_off_sec + fat_secs
    vol_secs = heap_sec + (ncl << spc_shift)

    img = bytearray(vol_secs * ss)

    # Boot sector (sector 0)
    b = bytearray(ss)
    b[0:3] = b"\xEB\x76\x90"
    b[3:11] = b"EXFAT   "
    struct.pack_into("<QQIIIII", b, 64, 0, vol_secs, fat_off_sec, fat_secs, heap_sec, ncl, 4)
    struct.pack_into("<IH", b, 100, 0x12345678, 0x0100)
    b[108] = 9  # 512 B/sector
    b[109] = spc_shift
    b[110] = 1  # 1 FAT
    b[111] = 0x80
    b[510:512] = b"\x55\xAA"

    boot11 = bytearray(11 * ss)
    boot11[0:ss] = b
    for s in range(1, 9):
        boot11[s * ss + 510 : s * ss + 512] = b"\x55\xAA"
    ck = _exfat_boot_checksum(boot11)
    ck_sec = struct.pack("<I", ck) * (ss // 4)
    img[0 : 11 * ss] = boot11
    img[11 * ss : 12 * ss] = ck_sec
    img[12 * ss : 23 * ss] = boot11
    img[23 * ss : 24 * ss] = ck_sec

    fat_base = fat_off_sec * ss
    heap_base = heap_sec * ss

    def fat_set(c, val):
        struct.pack_into("<I", img, fat_base + c * 4, val)

    fat_set(0, 0xFFFFFFF8)
    fat_set(1, 0xFFFFFFFF)

    bmp = bytearray((ncl + 7) // 8)

    def mark_used(c):
        idx = c - 2
        bmp[idx >> 3] |= 1 << (idx & 7)

    # Cluster 2: Allocation Bitmap
    bmp_size = (ncl + 7) // 8
    bmp_clusters = (bmp_size + cs - 1) // cs
    assert bmp_clusters == 1
    fat_set(2, 0xFFFFFFFF)
    mark_used(2)

    # Cluster 3: Up-case table (ASCII upper)
    upcase = bytearray(128 * 2)
    for ch in range(128):
        u = ch - 32 if ord("a") <= ch <= ord("z") else ch
        struct.pack_into("<H", upcase, ch * 2, u)
    up_crc = 0
    # Wait: xfdefrag does not check upcase checksum, it reads upcase entries directly
    img[heap_base + (3 - 2) * cs : heap_base + (3 - 2) * cs + len(upcase)] = upcase
    fat_set(3, 0xFFFFFFFF)
    mark_used(3)

    # Cluster 4: Root directory
    fat_set(4, 0xFFFFFFFF)
    mark_used(4)
    root = bytearray()

    # Volume label entry (0x83)
    lbl = bytearray(32)
    lbl[0] = 0x83
    lbl[1] = 4
    lbl[2:10] = "TEST".encode("utf-16-le")
    root += lbl

    # Allocation bitmap entry (0x81)
    eb = bytearray(32)
    eb[0] = 0x81
    struct.pack_into("<IQ", eb, 20, 2, bmp_size)
    root += eb

    # Up-case table entry (0x82)
    eu = bytearray(32)
    eu[0] = 0x82
    struct.pack_into("<IIQ", eu, 4, up_crc, 0, 0)
    struct.pack_into("<IQ", eu, 20, 3, len(upcase))
    root += eu

    for name, data, clusters, nofatchain in files_spec:
        nchunks = (len(data) + cs - 1) // cs if data else 0
        assert len(clusters) == nchunks
        for i, c in enumerate(clusters):
            mark_used(c)
            chunk = data[i * cs : (i + 1) * cs]
            off = heap_base + (c - 2) * cs
            img[off : off + len(chunk)] = chunk
            if not nofatchain:
                nxt = clusters[i + 1] if i + 1 < len(clusters) else 0xFFFFFFFF
                fat_set(c, nxt)
        u16 = name.encode("utf-16-le")
        nlen = len(name)
        nentries_name = (nlen + 14) // 15
        sc = 1 + nentries_name
        ent = bytearray(32 * (1 + sc))
        # 0x85 File entry
        ent[0] = 0x85
        ent[1] = sc
        struct.pack_into("<H", ent, 4, 0x20)
        # 0xC0 Stream extension
        ent[32] = 0xC0
        ent[33] = 0x01 | (0x02 if nofatchain else 0x00)
        ent[35] = nlen
        struct.pack_into("<H", ent, 36, _exfat_name_hash(name))
        struct.pack_into("<QIIQ", ent, 40, len(data), 0, clusters[0] if clusters else 0, len(data))
        # 0xC1 File name entries
        for k in range(nentries_name):
            part = u16[k * 30 : (k + 1) * 30]
            eoff = 64 + 32 * k
            ent[eoff] = 0xC1
            ent[eoff + 2 : eoff + 2 + len(part)] = part
        struct.pack_into("<H", ent, 2, _exfat_entry_checksum(ent))
        root += ent

    assert len(root) <= cs
    img[heap_base + (4 - 2) * cs : heap_base + (4 - 2) * cs + len(root)] = root
    img[heap_base : heap_base + len(bmp)] = bmp

    with open(path, "wb") as f:
        f.write(img)


def build_fat32_image(path, files_spec, spc=2, ncl=66000):
    """Build a valid minimal FAT32 image (>= 65525 clusters)."""
    ss = 512
    cs = ss * spc
    rsvd = 32
    nfats = 2
    fatsz = ((ncl + 2) * 4 + ss - 1) // ss
    first = rsvd + nfats * fatsz
    tot = first + ncl * spc

    img = bytearray(tot * ss)
    b = bytearray(ss)
    b[0:3] = b"\xEB\x58\x90"
    b[3:11] = b"MSDOS5.0"
    struct.pack_into("<HBHBHHBHHHII", b, 11, ss, spc, rsvd, nfats, 0, 0, 0xF8, 0, 63, 255, 0, tot)
    struct.pack_into("<IHHIHH", b, 36, fatsz, 0, 0, 2, 1, 6)
    b[64] = 0x80
    b[66] = 0x29
    struct.pack_into("<I", b, 67, 0xCAFEBABE)
    b[71:82] = b"TESTFAT32  "
    b[82:90] = b"FAT32   "
    b[510:512] = b"\x55\xAA"

    # FSInfo at sector 1
    fsi = bytearray(ss)
    struct.pack_into("<I", fsi, 0, 0x41615252)
    struct.pack_into("<I", fsi, 484, 0x61417272)
    struct.pack_into("<II", fsi, 488, 0xFFFFFFFF, 0xFFFFFFFF)
    fsi[510:512] = b"\x55\xAA"

    img[0:ss] = b
    img[ss : 2 * ss] = fsi
    img[6 * ss : 7 * ss] = b  # backup boot

    fat0 = rsvd * ss
    fat1 = (rsvd + fatsz) * ss
    heap = first * ss

    def fat_set(c, val):
        struct.pack_into("<I", img, fat0 + c * 4, val)
        struct.pack_into("<I", img, fat1 + c * 4, val)

    fat_set(0, 0x0FFFFFF8)
    fat_set(1, 0x0FFFFFFF)  # clean shutdown + no IO errors
    fat_set(2, 0x0FFFFFFF)  # root dir at cluster 2

    root = bytearray()
    # Volume label entry
    lbl = bytearray(32)
    lbl[0:11] = b"TESTFAT32  "
    lbl[11] = 0x08
    root += lbl

    for idx, (short83, long_name, data, clusters) in enumerate(files_spec):
        assert len(short83) == 11
        nchunks = (len(data) + cs - 1) // cs if data else 0
        assert len(clusters) == nchunks
        for i, c in enumerate(clusters):
            chunk = data[i * cs : (i + 1) * cs]
            off = heap + (c - 2) * cs
            img[off : off + len(chunk)] = chunk
            nxt = clusters[i + 1] if i + 1 < len(clusters) else 0x0FFFFFFF
            fat_set(c, nxt)
        if long_name:
            # LFN checksum
            cks = 0
            for ch in short83:
                cks = (((cks & 1) << 7) + (cks >> 1) + ch) & 0xFF
            u16 = long_name.encode("utf-16-le") + b"\x00\x00"
            while len(u16) % 26 != 0:
                u16 += b"\xFF\xFF"
            n_lfn = len(u16) // 26
            for ordn in range(n_lfn, 0, -1):
                part = u16[(ordn - 1) * 26 : ordn * 26]
                le = bytearray(32)
                le[0] = ordn | (0x40 if ordn == n_lfn else 0)
                le[1:11] = part[0:10]
                le[11] = 0x0F
                le[13] = cks
                le[14:26] = part[10:22]
                le[28:32] = part[22:26]
                root += le
        se = bytearray(32)
        se[0:11] = short83
        se[11] = 0x20
        fc = clusters[0] if clusters else 0
        struct.pack_into("<HHHHI", se, 20, fc >> 16, 0, 0, fc & 0xFFFF, len(data))
        root += se

    assert len(root) <= cs
    img[heap : heap + len(root)] = root

    with open(path, "wb") as f:
        f.write(img)


def wrap_mbr(part_img_path, out_path):
    """Wrap a filesystem image at LBA 2048 inside an MBR partitioned image."""
    with open(part_img_path, "rb") as f:
        pdata = f.read()
    assert len(pdata) % 512 == 0
    lba_start = 2048
    lba_cnt = len(pdata) // 512
    mbr = bytearray(lba_start * 512)
    e = bytearray(16)
    e[4] = 0x0C  # FAT32 LBA
    struct.pack_into("<II", e, 8, lba_start, lba_cnt)
    mbr[446:462] = e
    mbr[510:512] = b"\x55\xAA"
    with open(out_path, "wb") as f:
        f.write(mbr)
        f.write(pdata)


# ---------------------------------------------------------------------------
# Test cases
# ---------------------------------------------------------------------------

def test_cli_validation(tmp):
    # --help / --version
    r = run_cmd(["--version"])
    assert r.returncode == 0 and r.stdout.startswith(b"xfdefrag "), r
    r = run_cmd(["--json", "--version"])
    evs = parse_json_lines(r.stdout)
    assert r.returncode == 0 and evs[0]["event"] == "version", evs

    r = run_cmd(["--help"])
    assert r.returncode == 0 and b"Usage:" in r.stdout, r
    r = run_cmd(["--json", "--help"])
    evs = parse_json_lines(r.stdout)
    assert r.returncode == 0 and [e["event"] for e in evs] == ["done"], evs

    # Invalid --partition values must exit 2 (usage), never silently become 0
    for bad in ("abc", "0", "-1", "9999999999999999999"):
        r = run_cmd(["--json", "--partition", bad, "check", "/dev/null"])
        assert r.returncode == 2, (bad, r.returncode, r.stderr)
        evs = parse_json_lines(r.stdout)
        assert evs[0]["event"] == "error" and evs[0]["code"] == "usage", evs

    # Invalid --fd
    for bad in ("abc", "-5"):
        r = run_cmd(["--json", "--fd", bad, "check", "/dev/null"])
        assert r.returncode == 2, (bad, r.returncode)
        evs = parse_json_lines(r.stdout)
        assert evs[0]["code"] == "usage", evs

    # --json without command / without -y or -n
    r = run_cmd(["--json"])
    assert r.returncode == 2
    assert parse_json_lines(r.stdout)[0]["code"] == "usage"

    r = run_cmd(["--json", "defrag", "/dev/null"])
    assert r.returncode == 2
    assert parse_json_lines(r.stdout)[0]["code"] == "usage"

    # copy wrong arity
    r = run_cmd(["--json", "copy", "-y", "only_one"])
    assert r.returncode == 2
    assert parse_json_lines(r.stdout)[0]["code"] == "usage"

    # list (non-root)
    r = run_cmd(["--json", "list"])
    assert r.returncode == 0
    parse_json_lines(r.stdout)

    # unknown option
    r = run_cmd(["--json", "--no-such-flag"])
    assert r.returncode == 2
    assert parse_json_lines(r.stdout)[0]["code"] == "usage"

    # > 64 -f options handled cleanly without silent truncation
    img = os.path.join(tmp, "many_f.img")
    build_exfat_image(img, [("only.bin", b"A" * 2048, [5], True)])
    many = []
    for i in range(75):
        many += ["-f", f"/missing_{i}.bin"]
    many[-1] = "/only.bin"
    r = run_cmd(["--json", "check", img] + many)
    assert r.returncode == 1, r
    evs = parse_json_lines(r.stdout)
    err = next(e for e in evs if e["event"] == "error")
    assert err["code"] == "no_such_file" and "missing_0.bin" in err["message"], evs


def test_exfat_defrag_copy_crash(tmp):
    jdir = os.path.join(tmp, "j_exfat")
    os.makedirs(jdir, exist_ok=True)
    img = os.path.join(tmp, "exfat.img")

    rng = random.Random(42)
    d1 = rng.randbytes(2048 * 5)   # 5 clusters (2 KiB clusters)
    d2 = rng.randbytes(2048 * 3)   # 3 clusters
    # Interleaved fragmented layout
    build_exfat_image(
        img,
        [
            ("frag_one.bin", d1, [10, 12, 14, 16, 18], False),
            ("frag_two.iso", d2, [11, 13, 15], False),
        ],
    )
    fs = fsinspect.FS(img)
    assert len(fs.files()) == 2

    # Dry run must leave image byte-identical
    before = open(img, "rb").read()
    r = run_cmd(["--json", "defrag", "-n", "-c", "--journal-dir", jdir, img])
    assert r.returncode == 0, r.stderr
    evs = parse_json_lines(r.stdout)
    plan = next(e for e in evs if e["event"] == "plan")
    assert plan["defragment"] == 2 and plan["dry_run"] is True, plan
    assert open(img, "rb").read() == before

    # Check --map + JSON events
    r = run_cmd(["--json", "check", "--map", img])
    assert r.returncode == 0
    evs = parse_json_lines(r.stdout)
    info = next(e for e in evs if e["event"] == "info")
    frag = next(e for e in evs if e["event"] == "fragmentation")
    mp = next(e for e in evs if e["event"] == "map")
    assert info["fs"] == "exFAT" and frag["files"] == 2 and len(mp["cells"]) > 0

    # Stop on stdin -> exit 3
    c_stop = os.path.join(tmp, "exfat_stop.img")
    shutil.copyfile(img, c_stop)
    r = run_cmd(["--json", "defrag", "-y", "--journal-dir", jdir, c_stop], stdin_data=b"stop\n")
    assert r.returncode == 3, (r.returncode, r.stderr)
    evs = parse_json_lines(r.stdout)
    assert any(e["event"] == "result" and e["stopped"] for e in evs)

    # Full defrag + consolidate
    c_ok = os.path.join(tmp, "exfat_ok.img")
    shutil.copyfile(img, c_ok)
    r = run_cmd(["--json", "defrag", "-y", "-c", "--no-map", "--journal-dir", jdir, c_ok])
    assert r.returncode == 0, (r.returncode, r.stderr)
    evs = parse_json_lines(r.stdout)
    recheck = next(e for e in evs if e["event"] == "recheck")
    assert recheck["consistent"] and recheck["fragmented"] == 0, recheck

    fs2 = fsinspect.FS(c_ok)
    got = {}
    for p, isdir, size, cl, nofat in fs2.files():
        assert len(fsinspect.extents(cl)) == 1, (p, cl)
        assert nofat is True, (p, nofat)
        got[p] = fs2.data(cl)[:size]
    assert got["/frag_one.bin"] == d1
    assert got["/frag_two.iso"] == d2

    # Copy onto exFAT + overwrite
    src_file = os.path.join(tmp, "payload.bin")
    payload = rng.randbytes(2048 * 4 + 123)
    with open(src_file, "wb") as f:
        f.write(payload)
    r = run_cmd(["--json", "copy", "-y", "--journal-dir", jdir, src_file, f"{c_ok}:/payload.bin"])
    assert r.returncode == 0, r.stderr
    r = run_cmd(["--json", "copy", "-y", "--journal-dir", jdir, src_file, f"{c_ok}:/payload.bin"])
    assert r.returncode == 1  # exists without --overwrite
    payload2 = rng.randbytes(2048 * 2 + 7)
    with open(src_file, "wb") as f:
        f.write(payload2)
    r = run_cmd(
        ["--json", "copy", "-y", "--overwrite", "--journal-dir", jdir, src_file, f"{c_ok}:/payload.bin"]
    )
    assert r.returncode == 0, r.stderr
    fs3 = fsinspect.FS(c_ok)
    pentry = [x for x in fs3.files() if x[0] == "/payload.bin"][0]
    assert len(fsinspect.extents(pentry[3])) == 1
    assert fs3.data(pentry[3])[: pentry[2]] == payload2

    # Crash simulation + recover (regular and torn write)
    for torn in (False, True):
        c_crash = os.path.join(tmp, f"exfat_crash_{torn}.img")
        shutil.copyfile(img, c_crash)
        env = {"XFDEFRAG_CRASH_AFTER": "5"}
        if torn:
            env["XFDEFRAG_CRASH_TORN"] = "1"
        r = run_cmd(["defrag", "-y", "--no-map", "--journal-dir", jdir, c_crash], env=env)
        assert r.returncode == 99, r
        r = run_cmd(["recover", "--journal-dir", jdir, c_crash])
        assert r.returncode == 0, (torn, r.stderr)
        fs_rec = fsinspect.FS(c_crash)
        rec_data = {p: fs_rec.data(cl)[:sz] for p, _, sz, cl, _ in fs_rec.files()}
        assert rec_data["/frag_one.bin"] == d1
        assert rec_data["/frag_two.iso"] == d2


def test_fat32_and_mbr(tmp):
    jdir = os.path.join(tmp, "j_fat32")
    os.makedirs(jdir, exist_ok=True)
    img = os.path.join(tmp, "fat32.img")

    rng = random.Random(99)
    da = rng.randbytes(1024 * 6)
    db = rng.randbytes(1024 * 4 + 300)
    build_fat32_image(
        img,
        [
            (b"ALPHA   BIN", "alpha-long-name.bin", da, [20, 22, 24, 26, 28, 30]),
            (b"BETA    DAT", "beta.dat", db, [21, 23, 25, 27, 29]),
        ],
    )
    r = run_cmd(["--json", "defrag", "-y", "--no-map", "--journal-dir", jdir, img])
    assert r.returncode == 0, r.stderr
    evs = parse_json_lines(r.stdout)
    assert next(e for e in evs if e["event"] == "recheck")["fragmented"] == 0

    fs = fsinspect.FS(img)
    got = {p: fs.data(cl)[:sz] for p, _, sz, cl, _ in fs.files()}
    assert got["/alpha-long-name.bin"] == da
    assert got["/beta.dat"] == db
    for _, _, _, cl, _ in fs.files():
        assert len(fsinspect.extents(cl)) == 1

    # MBR wrapper with --partition 1 and invalid --partition 2
    mbr_img = os.path.join(tmp, "mbr.img")
    build_fat32_image(
        img,
        [(b"GAMMA   BIN", "gamma.bin", da, [10, 12, 14, 16, 18, 20])],
    )
    wrap_mbr(img, mbr_img)
    r = run_cmd(["--json", "check", "--partition", "1", mbr_img])
    assert r.returncode == 0, r.stderr
    r = run_cmd(["--json", "check", "--partition", "2", mbr_img])
    assert r.returncode == 1
    assert parse_json_lines(r.stdout)[0]["code"] == "not_fat"


def test_fd_adoption(tmp):
    img = os.path.join(tmp, "fd.img")
    build_exfat_image(img, [("f.bin", b"X" * 4096, [5, 7], False)])
    ro = os.open(img, os.O_RDONLY)
    try:
        r = run_cmd(["--json", "check", "--fd", str(ro), img], pass_fds=(ro,))
        assert r.returncode == 0, r.stderr
        r = run_cmd(["--json", "defrag", "-y", "--fd", str(ro), img], pass_fds=(ro,))
        assert r.returncode == 1
        assert parse_json_lines(r.stdout)[0]["code"] == "fd_mismatch"
    finally:
        os.close(ro)

    r = run_cmd(["--json", "check", "--fd", "9999", img])
    assert r.returncode == 1
    assert parse_json_lines(r.stdout)[0]["code"] == "fd_mismatch"


def test_corrupt_corpus(tmp):
    """Ensure malformed/truncated images and corrupt journals fail cleanly
    with exit 1 and zero crashes or memory errors."""
    jdir = os.path.join(tmp, "j_corrupt")
    os.makedirs(jdir, exist_ok=True)

    # 1. Empty, tiny, zeroed, random (not_fat_hint -> exit 2, or exit 1)
    for name, data in [
        ("empty.img", b""),
        ("tiny.img", b"\xEB\x58\x90" + b"\x00" * 100),
        ("zeros.img", b"\x00" * 8192),
        ("random.img", random.Random(7).randbytes(16384)),
    ]:
        p = os.path.join(tmp, name)
        with open(p, "wb") as f:
            f.write(data)
        r = run_cmd(["check", p])
        assert r.returncode in (1, 2), (name, r.returncode)

    # 1b. Corrupt MBR & corrupt GPT headers (have 0x55AA signature so they reach disk_select_partition)
    bad_mbr = bytearray(8192)
    bad_mbr[510:512] = b"\x55\xAA"
    # Partition 1 pointing past EOF
    bad_mbr[446 + 4] = 0x0C
    struct.pack_into("<II", bad_mbr, 446 + 8, 100000, 100)
    p_mbr = os.path.join(tmp, "bad_mbr.img")
    open(p_mbr, "wb").write(bad_mbr)
    assert run_cmd(["check", p_mbr]).returncode == 1

    bad_gpt = bytearray(8192)
    bad_gpt[446 + 4] = 0xEE
    bad_gpt[510:512] = b"\x55\xAA"
    bad_gpt[512:520] = b"EFI PART"
    struct.pack_into("<QII", bad_gpt, 512 + 72, 2, 128, 128)
    p_gpt = os.path.join(tmp, "bad_gpt.img")
    open(p_gpt, "wb").write(bad_gpt)
    assert run_cmd(["check", p_gpt]).returncode == 1

    # 2. Truncated valid exFAT and FAT32 images
    base_exfat = os.path.join(tmp, "base_exfat.img")
    build_exfat_image(base_exfat, [("a.bin", b"A" * 4096, [5, 6], False)])
    raw_exfat = open(base_exfat, "rb").read()
    for cut in (512, 4096, 12 * 512, len(raw_exfat) // 2):
        p = os.path.join(tmp, f"trunc_exfat_{cut}.img")
        with open(p, "wb") as f:
            f.write(raw_exfat[:cut])
        r = run_cmd(["check", p])
        expected = (1, 2) if cut < 4096 else (1,)
        assert r.returncode in expected, (cut, r.returncode)

    # 3. Corrupt exFAT boot checksum
    bad_ck = bytearray(raw_exfat)
    bad_ck[11 * 512] ^= 0xFF
    p = os.path.join(tmp, "bad_exfat_ck.img")
    open(p, "wb").write(bad_ck)
    assert run_cmd(["check", p]).returncode == 1

    # 4. Cyclic FAT chain & out-of-range cluster in FAT32
    base_fat32 = os.path.join(tmp, "base_fat32.img")
    build_fat32_image(base_fat32, [(b"A       BIN", "a.bin", b"Z" * 2048, [10, 11])])
    raw_f32 = bytearray(open(base_fat32, "rb").read())
    fat0 = 32 * 512
    # Cycle: 10 -> 11 -> 10
    cyc = bytearray(raw_f32)
    struct.pack_into("<I", cyc, fat0 + 11 * 4, 10)
    p = os.path.join(tmp, "fat32_cycle.img")
    open(p, "wb").write(cyc)
    assert run_cmd(["check", p]).returncode == 1

    # Out-of-range cluster pointer
    oob = bytearray(raw_f32)
    struct.pack_into("<I", oob, fat0 + 10 * 4, 0x00FFFFFF)
    p = os.path.join(tmp, "fat32_oob.img")
    open(p, "wb").write(oob)
    assert run_cmd(["check", p]).returncode == 1

    # 5. Corrupt host journal during recover
    j_img = os.path.join(tmp, "j_test.img")
    shutil.copyfile(base_exfat, j_img)
    # Mark exFAT dirty and create a garbage journal matching any plausible name
    dirty = bytearray(raw_exfat)
    dirty[106] |= 0x02
    ck = _exfat_boot_checksum(dirty[: 11 * 512])
    dirty[11 * 512 : 12 * 512] = struct.pack("<I", ck) * (512 // 4)
    open(j_img, "wb").write(dirty)
    # Create corrupt journal file in jdir
    jname = os.path.join(jdir, "exfat-12345678.journal")
    open(jname, "wb").write(b"TDFRAGJ1" + b"\xff" * 200)
    r = run_cmd(["recover", "--journal-dir", jdir, j_img])
    assert r.returncode in (0, 1), r  # must not crash


def main():
    if not os.path.exists(XFDEFRAG):
        sys.exit("build xfdefrag first (make)")
    with tempfile.TemporaryDirectory(prefix="xfdefrag-cli-test-") as tmp:
        test_cli_validation(tmp)
        test_exfat_defrag_copy_crash(tmp)
        test_fat32_and_mbr(tmp)
        test_fd_adoption(tmp)
        test_corrupt_corpus(tmp)
    print("test_cli: all tests passed")


if __name__ == "__main__":
    main()
