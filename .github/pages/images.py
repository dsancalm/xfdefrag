#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Convert 2x PNG screenshots into the files the landing page serves.

    python3 .github/pages/images.py SRC.png NAME [SRC.png NAME ...]

For each source (captured at deviceScaleFactor 2) writes web/img/NAME-2x.avif,
NAME-2x.webp, NAME.avif, NAME.webp and NAME.png (1x, the fallback).
The page in English has its own: the same NAME with -en (app-copia-claro-en).
Needs Pillow 11.3 or later (AVIF support).
"""
import os
import sys

from PIL import Image

OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "web", "img")


def main():
    args = sys.argv[1:]
    for src, name in zip(args[::2], args[1::2]):
        big = Image.open(src).convert("RGB")
        small = big.resize((big.width // 2, big.height // 2), Image.LANCZOS)
        base = os.path.join(OUT, name)
        big.save(base + "-2x.avif", quality=60, speed=4)
        big.save(base + "-2x.webp", quality=80, method=6)
        small.save(base + ".avif", quality=64, speed=4)
        small.save(base + ".webp", quality=82, method=6)
        small.save(base + ".png", optimize=True)
        print(name, big.size, small.size)


if __name__ == "__main__":
    main()
