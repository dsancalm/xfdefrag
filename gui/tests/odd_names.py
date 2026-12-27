#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""An exFAT image like those of rust/eq/mkimg.py with names that are
difficult to draw: long, without spaces, accented, Chinese, Japanese, Korean,
right to left, and with emoji.

    odd_names.py IMG
"""
import os
import random
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "..", "..", "rust", "eq"))
import mkimg  # noqa: E402

LABEL = "Cañón 写真🎮"
NAMES = [
    "Ñandú, cigüeña y pingüino — año 2024 «final» (copia).iso",
    "写真のバックアップ_2024年12月_家族旅行.img",
    "게임 콘솔 저장 데이터.vhd",
    "🎮 Partidas guardadas 💾🕹️.bin",
    "نسخة احتياطية من الصور.img",
    "Ελληνικά και Русский — ċōmbïńêd.dat",
    "W" * 120 + ".bin",
    "un nombre larguísimo con muchas palabras para ver dónde se corta " * 3 + ".img",
    "e\u0301 separado, ﬁ, ™, ½, €, → y ✓.txt",
    "x",
]


def entry_set(name, attr, first, length, nofat, ts):
    """The same as in mkimg, with names outside the 16-bit plane."""
    raw = name.encode("utf-16-le")
    units = struct.unpack("<%dH" % (len(raw) // 2), raw)
    nn = -(-len(units) // 15)
    e = bytearray(32 * (2 + nn))
    e[0], e[1] = 0x85, 1 + nn
    struct.pack_into("<H", e, 4, attr)
    for o in (8, 12, 16):
        struct.pack_into("<I", e, o, ts)
    e[32], e[33], e[35] = 0xC0, 1 | (2 if nofat else 0), len(units)
    up = b"".join((c.upper() if len(c.upper()) == 1 else c).encode("utf-16-le") for c in name)
    h = 0
    for byte in up:
        h = ((((h & 1) << 15) | (h >> 1)) + byte) & 0xFFFF
    struct.pack_into("<H", e, 36, h)
    struct.pack_into("<Q", e, 40, length)
    struct.pack_into("<I", e, 52, first)
    struct.pack_into("<Q", e, 56, length)
    for k in range(nn):
        o = 64 + 32 * k
        e[o] = 0xC1
        part = raw[k * 30:(k + 1) * 30]
        e[o + 2:o + 2 + len(part)] = part
    struct.pack_into("<H", e, 2, mkimg.fsinspect.FS.checksum(e))
    return bytes(e)


def main():
    img = sys.argv[1]
    mkimg.rname = lambda rnd, i: NAMES[i] if i < len(NAMES) else "n%d" % i
    mkimg.rsize = lambda rnd, cs: rnd.randint(cs * 20, cs * 60)
    mkimg.entry_set = entry_set
    mkimg.build_exfat(img, 16, 8, random.Random(3), 0.3)
    subprocess.run(["exfatlabel", img, LABEL], check=True, stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    main()
