#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Regenerate antes-despues.json, the data behind the before/after chart.

    python3 web/datos/generar.py MKIMG XFDEFRAG [WORKDIR]

MKIMG is mkimg.py, the tool that builds a fragmented exFAT image without
mounting anything (it needs mkfs.exfat and tests/fsinspect.py; it is not
in this repository yet); XFDEFRAG is
the binary built with `make`.  The image is fixed by its seed, so the same
binaries give the same numbers.
"""
import json
import os
import re
import subprocess
import sys
import tempfile

IMAGE = ["exfat", "256", "64", "7", "0.6"]  # FS, MiB, sectors per cluster, seed, fill
TOP = 8

ROW = re.compile(r"^\s+(\d+)\s+([\d.]+ \w+)\s+(/.*)$")


def check(xf, img):
    out = subprocess.run([xf, "check", "-v", img], check=True, capture_output=True,
                         text=True).stdout
    s = {"files": {}}
    for line in out.splitlines():
        m = ROW.match(line)
        if m:
            s["files"][m.group(3)] = {"pieces": int(m.group(1)), "size": m.group(2)}
        m = re.match(r"Free space:\s+(\d+) pieces?, largest (.+)$", line)
        if m:
            s["free_pieces"], s["largest_free"] = int(m.group(1)), m.group(2)
        m = re.match(r"Fragmentation:\s+(\d+) files? in pieces \(.* in (\d+) pieces\)", line)
        if m:
            s["fragmented_files"], s["pieces"] = int(m.group(1)), int(m.group(2))
        if line.startswith("Fragmentation:") and "none" in line:
            s["fragmented_files"], s["pieces"] = 0, 0
        m = re.match(r"Used:\s+(.+?) \(([\d.]+)%\)", line)
        if m:
            s["used"], s["used_pct"] = m.group(1), float(m.group(2))
        m = re.match(r"Contents:\s+(\d+) files", line)
        if m:
            s["files_total"] = int(m.group(1))
    return s


def main():
    mkimg, xf = sys.argv[1], os.path.abspath(sys.argv[2])
    work = sys.argv[3] if len(sys.argv) > 3 else tempfile.mkdtemp()
    img = os.path.join(work, "pendrive.img")
    subprocess.run([sys.executable, mkimg, img] + IMAGE, check=True)
    before = check(xf, img)
    run = subprocess.run([xf, "defrag", "-y", "--no-map", img], check=True,
                         capture_output=True, text=True)
    after = check(xf, img)
    top = sorted(before["files"].items(), key=lambda kv: -kv[1]["pieces"])[:TOP]
    data = {
        "command": ["mkimg.py pendrive.img " + " ".join(IMAGE),
                    "xfdefrag defrag -y --no-map pendrive.img"],
        "version": subprocess.run([xf, "--version"], capture_output=True,
                                  text=True).stdout.strip(),
        "summary": [l for l in (run.stdout + run.stderr).splitlines() if l.strip()][-3:],
        "volume": {k: before[k] for k in ("used", "used_pct", "files_total")},
        "before": {k: before[k] for k in ("fragmented_files", "pieces", "free_pieces",
                                          "largest_free")},
        "after": {k: after[k] for k in ("fragmented_files", "pieces", "free_pieces",
                                         "largest_free")},
        "files": [{"path": p, "size": v["size"], "before": v["pieces"],
                   "after": after["files"].get(p, {"pieces": 1})["pieces"]}
                  for p, v in top],
    }
    out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "antes-despues.json")
    with open(out, "w") as f:
        json.dump(data, f, indent=2, ensure_ascii=False)
        f.write("\n")
    print(out)


if __name__ == "__main__":
    main()
