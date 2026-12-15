#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Record the live map of `xfdefrag defrag -c` and print one frame as HTML.

    python3 web/datos/captura-terminal.py XFDEFRAG IMAGE FRAME

Runs the real binary in an 80x60 pseudo-terminal (TERM=xterm-256color),
replays the output with pyte (pip install pyte) and prints frame FRAME: the
map rows, the legend and the two status lines.  Block characters become
<span>s with a class per colour, because the page's monospace font has no
block glyphs.  Without FRAME it lists the frames, which depend on timing, so
the same number gives a different frame on each run (and each run changes
the image: build it again first).  The capture on the page was picked by hand
from a run of 1.0.0 on an image built with
`mkimg.py pendrive.img exfat 256 64 7 0.6`; 1.1.0 draws the live map with the
same code.
"""
import fcntl
import html
import os
import pty
import re
import struct
import sys
import termios

import pyte

COLS, ROWS = 80, 60
# put_cell() in src/report.c: 256-colour index per class.
CLASS = {"444444": "free", "5fafff": "used", "ff0000": "frag", "8a8a8a": "sys",
         "ffff00": "read", "00ff00": "write"}
BLOCKS = "█░▓"


def record(cmd):
    pid, fd = pty.fork()
    if pid == 0:
        os.environ.update(TERM="xterm-256color", LANG="C.UTF-8")
        os.execvp(cmd[0], cmd)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
    out = b""
    while True:
        try:
            d = os.read(fd, 65536)
        except OSError:
            break
        if not d:
            break
        out += d
    os.waitpid(pid, 0)
    return out.decode("utf-8", "replace")


def frames(raw):
    scr = pyte.Screen(COLS, ROWS)
    st = pyte.Stream(scr)
    for part in re.split(r"(?=\r\x1b\[\d+A)", raw):  # each redraw of the live map
        st.feed(part)
        yield [[(scr.buffer[y][x].data, scr.buffer[y][x].fg) for x in range(COLS)]
               for y in range(ROWS)]


def line_html(cells):
    out, i = [], 0
    while i < len(cells):
        ch, fg = cells[i]
        if ch in BLOCKS:
            j = i
            while j < len(cells) and cells[j] == (ch, fg):
                j += 1
            out.append('<span class="t-%s">%s</span>' % (CLASS[fg], " " * (j - i)))
            i = j
        else:
            out.append(html.escape(ch))
            i += 1
    return "".join(out).rstrip()


def main():
    xf, img = sys.argv[1], sys.argv[2]
    fs = list(frames(record([xf, "defrag", "-y", "-c", img])))
    if len(sys.argv) < 4:
        for n, f in enumerate(fs):
            text = ["".join(c for c, _ in row).strip() for row in f]
            print(n, [t for t in text if t.startswith(("Defragmenting", "Packing"))])
        return
    f = fs[int(sys.argv[3])]
    legend = next(y for y, row in enumerate(f) if "".join(c for c, _ in row).find(" in use ") > 0)
    top = legend
    while top > 0 and any(c in BLOCKS for c, _ in f[top - 1]):
        top -= 1
    print("\n".join(line_html(row) for row in f[top:legend + 3]))


if __name__ == "__main__":
    main()
