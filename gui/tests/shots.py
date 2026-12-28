#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Runs the real app under Xvfb, drives it through every screen as a screen
reader does (a11y.py), checks what the engine and udisks2 were asked to do,
and saves screenshots at 2x (2080 x 1360).

The drives are loop devices on images made with rust/eq/mkimg.py, served
by fake_udisks.py on a private D-Bus, where fake_portal.py acts as the desktop
(file chooser, dark or light, less motion). The engine is the real one, inside
the app, and slow_writes.so slows down the app's writes enough to capture the
work in progress.

It needs root (losetup), Xvfb, xdotool, ImageMagick (import), at-spi2-core,
exfatprogs, a C compiler, and the distribution's python3 with python3-dbus and
python3-gi, which has to run this script.

    shots.py APP IMAGES OUT [--lang es|en] [--theme light|dark]

IMAGES holds pendrive.img, sd.img, nolabel.img (the drive list and the main
flow), interrupted.img and dirty.img (repair screens), journal/ (the
computer's journal of the interrupted run) and old.img (a FAT16 drive, which
cannot be analysed since v1.5, and is formatted as exFAT since v1.6). They are
copied, never changed.
"""
import argparse
import ctypes
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

import dbus

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import a11y  # noqa: E402


CURRENT = {}
APPEARANCE = ("org.freedesktop.appearance", "color-scheme")
# the title of the notice on the analysis of an SSD or SD card, by es
NO_MOVING_PARTS = {True: "Esta unidad no tiene piezas móviles", False: "This drive has no moving parts"}


class Env:
    def __init__(self, args):
        self.args = args
        self.tmp = tempfile.mkdtemp(prefix="xfdefrag-gui-")
        self.procs = []
        self.loops = []
        self.env = dict(os.environ)

    def start(self, cmd, **kw):
        p = subprocess.Popen(cmd, env=self.env, **kw)
        self.procs.append(p)
        return p

    def setup(self, screen="2400x1600x24"):
        self.env["DISPLAY"] = self.args.display
        self.start(["Xvfb", self.args.display, "-screen", "0", screen, "-nolisten", "tcp"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        bus = self.start(["dbus-daemon", "--session", "--nofork", "--print-address"],
                         stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.env["DBUS_SYSTEM_BUS_ADDRESS"] = self.env["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
        so = os.path.join(self.tmp, "slow_writes.so")
        subprocess.run(["cc", "-shared", "-fPIC", "-O2", "-o", so, os.path.join(HERE, "slow_writes.c"), "-ldl"], check=True)
        lang = "es_ES.UTF-8" if self.args.lang == "es" else "en_US.UTF-8"
        self.env.update({
            "LANG": lang, "LC_ALL": lang, "LANGUAGE": "",
            "SLINT_SCALE_FACTOR": "2", "XFDEFRAG_SLOW_US": "1500",
            "XFDEFRAG_STATE_DIR": os.path.join(self.tmp, "journal"),
            "XFDEFRAG_SLOW_FILE": os.path.join(self.tmp, "slower"),
            "XFDEFRAG_FAIL_FILE": os.path.join(self.tmp, "failing"),
        })
        self.preload = {"LD_PRELOAD": so}
        if os.path.isdir(os.path.join(self.args.images, "journal")):
            shutil.copytree(os.path.join(self.args.images, "journal"), self.env["XFDEFRAG_STATE_DIR"])
        # the browser, replaced by an xdg-open that writes down the address it
        # receives
        bin_dir = os.path.join(self.tmp, "bin")
        os.makedirs(bin_dir)
        self.opened = os.path.join(self.tmp, "opened.log")
        with open(os.path.join(bin_dir, "xdg-open"), "w") as f:
            f.write('#!/bin/sh\necho "$@" >> %s\n' % self.opened)
        os.chmod(os.path.join(bin_dir, "xdg-open"), 0o755)
        self.env["PATH"] = bin_dir + os.pathsep + self.env["PATH"]
        self.picks, self.asked = os.path.join(self.tmp, "picks"), os.path.join(self.tmp, "asked")
        portal = self.start([sys.executable, os.path.join(HERE, "fake_portal.py"), self.picks, self.asked,
                             *APPEARANCE, "2" if self.args.theme == "light" else "1"], stdout=subprocess.PIPE, text=True)
        assert portal.stdout.readline().strip() == "ready"
        self.bus = a11y.enable(self.env)

    def desktop(self, ns, key, value):
        """The user changes a setting of the desktop."""
        bus = dbus.bus.BusConnection(self.env["DBUS_SESSION_BUS_ADDRESS"])
        bus.call_blocking("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "test.Portal", "Set",
                          "sss", (ns, key, json.dumps(value)))

    def pick(self, *paths):
        """Files the user will choose in the file dialog from now on. With none, they cancel."""
        with open(self.picks, "w") as f:
            f.write("\n".join(paths))

    def loop(self, name, clean=False):
        """A loop device on a copy of the image; with clean, marked clean
        (as macOS leaves a drive cut off mid-run once it is plugged in)."""
        img = os.path.join(self.tmp, ("clean-" if clean else "") + name)
        shutil.copy(os.path.join(self.args.images, name), img)
        if clean:
            sys.path.insert(0, os.path.join(HERE, "..", "..", "tests"))
            from run_tests import set_dirty
            set_dirty(img, False)
        dev = subprocess.run(["losetup", "-f", "--show", img], capture_output=True, text=True, check=True).stdout.strip()
        self.loops.append(dev)
        return dev

    def udisks(self, drives):
        if getattr(self, "fake", None):
            self.fake.terminate()
            self.fake.wait()
        cfg = os.path.join(self.tmp, "drives.json")
        json.dump(drives, open(cfg, "w"))
        self.log = os.path.join(self.tmp, "udisks.log")
        open(self.log, "w").close()
        self.fake = self.start([sys.executable, os.path.join(HERE, "fake_udisks.py"), cfg, self.log],
                               stdout=subprocess.PIPE, text=True)
        assert self.fake.stdout.readline().strip() == "ready"

    def calls(self):
        return open(self.log).read().split("\n")[:-1]

    def looks(self):
        """How many times the drives were requested."""
        return len(open(self.log + ".looks").readlines())

    def awake(self):
        """What keeps the computer from sleeping (flags=4: not the screen)."""
        return [w.split(" ", 1)[1] for w in open(self.log + ".awake").read().splitlines()]

    def app(self, *args):
        s = a11y.Window(self.bus, dict(self.env, **self.preload), [self.args.app, *args])
        self.procs.append(s.proc)
        CURRENT["s"] = s
        s.wait(s.nodes, 10)
        return s

    def stop_app(self, s, closed=False):
        """Closes the window with no work in progress, so it does not ask."""
        if not closed:  # the window closed itself
            close_window(self, s)
        expect(s.proc.wait(20) == 0, "the app ended with %s" % s.proc.returncode)
        self.procs.remove(s.proc)
        CURRENT.clear()

    def teardown(self):
        for p in reversed(self.procs):
            p.send_signal(signal.SIGTERM)
        for p in self.procs:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()
        for d in self.loops:
            subprocess.run(["losetup", "-d", d])
        shutil.rmtree(self.tmp, ignore_errors=True)
        if getattr(self, "home", None):
            shutil.rmtree(self.home, ignore_errors=True)


def pick_gap(e, s, args, tx, suffix, dev):
    """Copies a small file into a gap chosen with the mouse on the map of the
    drive on screen (many gaps, still in pieces) and checks on the image that
    it went there, then goes back to the analysis."""
    sys.path.insert(0, os.path.join(HERE, "..", "..", "tests"))
    import fsinspect
    from run_tests import exfat_used
    img = os.path.join(e.tmp, "pendrive.img")
    src = os.path.join(e.tmp, "small.bin")
    n = 3
    with open(src, "wb") as f:
        f.write(os.urandom(n * fsinspect.FS(img).cs))
    s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    s.wait_text(tx("Carpeta de destino", "Destination folder"))
    e.pick(src)
    s.click(tx("Elegir archivos", "Choose files"))
    s.wait_text(tx("Es el más pequeño donde cabe", "It’s the smallest one it fits in"), 30)
    fs = fsinspect.FS(img)
    used = exfat_used(img) + [1]
    gaps, at = [], None  # (start, clusters) of the free runs, read from the image
    for c, u in enumerate(used, 2):
        if not u and at is None:
            at = c
        elif u and at is not None:
            gaps.append((at, c - at))
            at = None
    fits = [g for g in gaps if g[1] >= n]
    nth = fits.index(min(fits, key=lambda g: (g[1], g[0]))) + 1
    s.wait_text(tx("Hueco %d de los %d donde cabe", "Gap %d of the %d it fits in") % (nth, len(fits)))
    # the last cell of the map that covers one of those gaps, far from the one
    # proposed
    per = -(-fs.ncl // 2048)
    clickable = [c for c in range(-(-fs.ncl // per)) if any(g[0] < 2 + (c + 1) * per and g[0] + g[1] > 2 + c * per for g in fits)]
    cell = clickable[-1]
    x, y, w, h = s.box(next(n for n in s.all("image") if tx("Mapa de clústeres", "Cluster map") in n.name))
    x, y, w, h = x + 24, y + 24, w - 48, h - 48  # the frame around it: 12 px at scale 2
    # the window chooses the columns, by its height; what is left over goes at both sides
    rows = lambda n: -(-(-(-fs.ncl // per)) // n)
    cols = next(n for n in range(48, 129) if w // (w // n) == n and abs(w // n * rows(n) - h) <= 1)
    pitch = w // cols
    x += (w - cols * pitch) / 2
    at = lambda c: (x + (c % cols + .5) * pitch, y + (c // cols + .5) * pitch)
    other = next(c for c in range(cell, -1, -1) if c not in clickable)
    def shape(c):  # the pointer is followed from the second movement on
        s.mouse(*at(c))
        time.sleep(0.2)
        s.mouse(*at(c + .1))
        time.sleep(0.2)
        return s.pointer()
    expect(shape(other) != shape(cell), "the pointer does not change over a gap that can be chosen")
    s.mouse(*at(cell), "click", "1")
    s.wait_text(tx("Volver al más pequeño", "Back to the smallest"))
    shot(s, args.out, "07c-copia-otro-hueco" + suffix)
    copy_now(s, tx)
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)
    subprocess.run(["sync", dev], check=True)
    got = next(f[3] for f in fsinspect.FS(img).files() if f[0] == "/small.bin")
    lo, hi = 2 + cell * per, 2 + (cell + 1) * per
    want = min((g for g in fits if g[0] < hi and g[0] + g[1] > lo), key=lambda g: (g[1], g[0]))[0]
    expect(got == list(range(want, want + n)), "cell %d: copied to %s, not to %d" % (cell, got, want))
    s.click(tx("Analizar otra vez", "Analyze again"))
    # the analysis screen, once the new check is over (the old one is shown
    # meanwhile)
    s.wait(lambda: s.find(tx("Desfragmentar…", "Defragment…")), 120)


def shot(s, out, name, settle=1):
    """`settle` lets the map and the transitions end. It is shorter where the app keeps working."""
    time.sleep(settle)
    path = os.path.join(out, name + ".png")
    s.screenshot(path)
    print("  ", name)


def focus(s):
    """The name of the element that has the keyboard focus."""
    n = s.focused()
    return n and n.name


def expect(cond, what):
    if not cond:
        raise AssertionError(what)


def copy_queue(e, s, tx, args, suffix, copied):
    """Several files at once, after `copied` (host path) was copied alone.
    The queue shows what cannot be copied and skips a file that fails for a
    reason of its own, and stopping keeps the rest in the queue. Returns {path
    on the drive: host file} and the paths that must not be there."""
    took_away = tx("Quitar ", "Remove "), tx(" de la cola", " from the queue")

    def rows():
        """Reads the queue from the top to the end, because rows out of view are not in the tree."""
        seen = s.all("button", took_away[1])
        return s.down(seen[len(seen) // 2]) if seen else ()  # the first one may be partly out of the list

    def queue():
        names = {}
        for _ in rows():
            names.update((n.name[len(took_away[0]):-len(took_away[1])], 1) for n in s.all("button", took_away[1]))
        return list(names)

    def remove(name):
        any(s.find(took_away[0] + name + took_away[1]) for _ in rows())
        s.click(took_away[0] + name + took_away[1])

    def top():
        next(iter(rows()))
        s.mouse(4, 4)

    def pick(path, *names):
        more = bool(queue())
        e.pick(*sorted(os.path.join(path, f) for f in os.listdir(path) if os.path.isfile(path + f)) if path.endswith("/") else [path])
        s.click(tx("Añadir más archivos", "Add more files") if more else tx("Elegir archivos", "Choose files"))
        s.wait(lambda: not set(names) - set(queue()), 30, "%s in the queue" % (names,))

    def ready():
        return any(n.name == tx("Copiar en una pieza", "Copy in one piece") and n.has(a11y.ENABLED) for n in s.all("button"))

    folder = os.path.dirname(copied) + "/"
    iso = os.path.basename(copied)
    big, mid, small = tx("copia-portátil.img", "laptop-backup.img"), tx("consola.vhd", "console.vhd"), "firmware.bin"
    for name, size in ((small, 700_001), (big, 24_000_000), (mid, 7_340_033)):
        with open(folder + name, "wb") as f:
            f.write(os.urandom(size))
    s.click(tx("Copiar más archivos", "Copy more files"))
    pick(folder, big, mid, small, iso)
    s.wait(lambda: queue() == [big, iso, mid, small], 10, "largest first")
    s.wait_text(tx("Caben los 4, cada uno en una pieza", "All 4 fit, each in one piece"))
    # the same name from another folder would replace the first one
    other = os.path.join(folder, "otra")
    os.mkdir(other)
    with open(os.path.join(other, small.upper()), "wb") as f:
        f.write(b"x")
    pick(os.path.join(other, small.upper()), small.upper())
    s.wait_text(tx("se llama igual que otro de la cola", "it has the same name as another file in the queue"))
    expect(any(tx("Se llama igual que otro de la cola", "Same name as another file in the queue") in s.text() for _ in rows()), s.nodes())
    expect(not ready(), "two files of the same name can be copied")
    top()
    shot(s, args.out, "07d-cola-repetido" + suffix)
    remove(small.upper())
    s.wait(lambda: queue() == [big, iso, mid, small] and ready(), 15, "%s still in the queue" % small.upper())
    # more than fits: a file that fits alone, but not with the others
    with open(os.path.join(other, "z.img"), "wb") as f:
        f.truncate(80_000_000)
    pick(os.path.join(other, "z.img"), "z.img")
    s.wait_text(tx("no cabe en una pieza en el espacio que queda", "it doesn’t fit in one piece in the space that’s left"))
    expect(not ready(), "a queue that does not fit can be copied")
    remove("z.img")
    top()
    shot(s, args.out, "07e-cola" + suffix)

    # iso is already on the drive, so it is skipped and the next ones are copied
    copy_now(s, tx)
    s.wait_text(tx("1 de 4", "1 of 4"))
    shot(s, args.out, "07f-cola-progreso" + suffix, 0.25)
    # the computer does not go to sleep between one file and the next either
    done = tx("Copiados 3 de 4 archivos", "Copied 3 of 4 files")
    asleep, end = threading.Event(), threading.Event()

    def watch():
        while not end.wait(0.002):
            if not e.awake():
                asleep.set()
    watcher = threading.Thread(target=watch)
    watcher.start()
    s.wait_text(done, 300)
    end.set()
    watcher.join()
    expect(not asleep.is_set(), "it could sleep in the middle of the queue")
    s.wait_text(tx("Ya hay un archivo con ese nombre", "There’s already a file with that name"))
    shot(s, args.out, "07g-cola-hecha" + suffix)
    s.click(tx("Volver a la cola", "Back to the queue"))
    s.wait(lambda: queue() == [iso], 10, "only the one that failed is still in the queue")
    with open(copied, "r+b") as f:  # different bytes, which check_copies looks for
        f.write(os.urandom(100_000))
    time.sleep(0.6)
    s.click(tx("Reemplazar y copiar", "Replace and copy"))
    s.wait_text(tx("No reemplazar", "Don’t replace"))
    shot(s, args.out, "07g2-reemplazar" + suffix)
    s.key("Tab", "Return")  # the initial focus of the question is on the button that keeps the file
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)
    s.wait(lambda: not s.find(tx("No reemplazar", "Don’t replace")), 3, "the question is still over the window")

    # stopped during the second of three. The first stays on the drive and the
    # others wait in the queue
    parts = ["a.bin", "b.bin", "c.bin"]
    for i, n in enumerate(parts):
        with open(os.path.join(other, n), "wb") as f:
            f.write(os.urandom(9_000_000 - i * 1_000_000))
    s.click(tx("Copiar más archivos", "Copy more files"))
    for n in parts:
        pick(os.path.join(other, n), n)
    slower = e.env["XFDEFRAG_SLOW_FILE"]
    open(slower, "w").close()  # from the start, because at full speed the second is over before Stop is pressed
    copy_now(s, tx)
    s.wait_text(tx("2 de 3", "2 of 3"))
    s.click(tx("Detener", "Stop"))
    s.wait_text(tx("Deteniendo", "Stopping"))
    os.remove(slower)
    s.wait_text(tx("Copia detenida", "Copy stopped"), 120)
    s.wait_text(tx("Copiados 1 de 3 archivos", "Copied 1 of 3 files"))
    shot(s, args.out, "07h-cola-detenida" + suffix)
    s.click(tx("Volver a la cola", "Back to the queue"))
    s.wait(lambda: queue() == parts[1:], 10, "the ones not copied are still in the queue")

    # the drive fails during the second of three. The repair screen says that
    # the first was copied, and after the repair the rest are still in the queue
    with open(os.path.join(other, "d.bin"), "wb") as f:
        f.write(os.urandom(9_000_000))
    pick(os.path.join(other, "d.bin"), "d.bin")
    open(slower, "w").close()
    copy_now(s, tx)
    # with 9, 8 and 7 MB, the second goes from 37 % to 70 %. Halfway through,
    # its journal is open. Before that there is nothing to repair, and after it
    # the file is already on the drive
    s.wait(lambda: percent(s) >= 45)
    open(e.env["XFDEFRAG_FAIL_FILE"], "w").close()
    os.remove(slower)
    s.wait_text(tx("Hay que repararla", "It needs repairing"), 120)
    cut = tx("Copiados antes del fallo: 1 de 3 archivos", "Copied before the failure: 1 of 3 files")
    s.wait_text(cut)
    shot(s, args.out, "07i-cola-fallo" + suffix)
    os.remove(e.env["XFDEFRAG_FAIL_FILE"])
    s.click(tx("Reparar ahora", "Repair now"))
    s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
    s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    s.wait_text(cut)
    s.wait(lambda: queue() == parts[1:], 10, "the ones not copied are still in the queue")
    on_drive = {"/" + n: folder + n for n in (big, iso, mid, small)}
    for n in ("a.bin", "d.bin"):
        on_drive["/" + n] = os.path.join(other, n)
    return on_drive, ["/b.bin", "/c.bin", "/z.img"]


def copy_now(s, tx):
    # its first half second takes no click, because the double click on the
    # previous button ends on this one
    time.sleep(0.6)
    s.click(tx("Copiar en una pieza", "Copy in one piece"))


def percent(s):
    """The value a screen reader gets from the progress bar, or -1 if there is no bar."""
    bars = s.all("progress")
    try:
        return s.value(bars[0]) if bars else -1
    except dbus.DBusException:
        return -1  # it has just disappeared


IGNORE = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p, ctypes.c_void_p)(lambda *_: 0)


def close_window(e, s):
    """Does the same as the window's close button (WM_DELETE_WINDOW)."""
    # what a window manager sends; there is none here, and xdotool cannot
    c, long = ctypes, ctypes.c_ulong
    x = c.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = c.c_void_p
    x.XInternAtom.restype = long
    x.XInternAtom.argtypes = [c.c_void_p, c.c_char_p, c.c_int]
    x.XSendEvent.argtypes = [c.c_void_p, long, c.c_int, c.c_long, c.c_void_p]
    x.XCloseDisplay.argtypes = [c.c_void_p]
    x.XSetErrorHandler(IGNORE)  # the window may be gone already; without this Xlib ends this process

    class ClientMessage(c.Structure):
        _fields_ = [("type", c.c_int), ("serial", long), ("send_event", c.c_int), ("display", c.c_void_p),
                    ("window", long), ("message_type", long), ("format", c.c_int), ("l", c.c_long * 5),
                    ("pad", c.c_long * 24)]
    d = x.XOpenDisplay(e.env["DISPLAY"].encode())
    ev = ClientMessage(type=33, window=int(s.id), message_type=x.XInternAtom(d, b"WM_PROTOCOLS", 0), format=32)
    ev.l[0] = x.XInternAtom(d, b"WM_DELETE_WINDOW", 0)
    x.XSendEvent(d, int(s.id), 0, 0, c.byref(ev))
    x.XCloseDisplay(d)


def cannot_be_undone(e, tx, args, suffix):
    """Closing in the middle of a run stops it before the drive is mounted
    again. It also checks what the window says when it is closed while
    formatting, or when the format fails halfway."""
    slower, failing = e.env["XFDEFRAG_SLOW_FILE"], e.env["XFDEFRAG_FAIL_FILE"]
    sd = e.loop("sd.img")
    e.udisks([{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}])
    s = e.app()
    s.wait_text("SD_CAMARA")

    def dialog(title):
        """All the text of the question on top."""
        s.wait_text(title, 30)
        return "\n".join(n.name + "\n" + n.desc for n in s.under(next(n for n in s.nodes() if title in n.name)))

    def format_it():
        s.click(tx("Formatear…", "Format…"))
        s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
        s.click(tx("Formatear…", "Format…"))
        s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
        s.click(tx("Borrar y formatear", "Erase and format"))
        s.wait_text(tx("Lo que había en la unidad ya no se puede recuperar", "What was on the drive can no longer be recovered"))

    s.click("SD_CAMARA")
    s.wait_text(tx("Los más troceados", "Most fragmented"))
    s.click(tx("Desfragmentar…", "Defragment…"))
    s.wait_text(tx("Desfragmentar ahora", "Defragment now"))
    open(slower, "w").close()
    s.click(tx("Desfragmentar ahora", "Defragment now"))
    s.wait(lambda: percent(s) >= 1, 120)
    close_window(e, s)
    said = dialog(tx("¿Detener y cerrar?", "Stop and close?"))
    expect(tx("quedan enteros", "intact") in said, said)
    shot(s, args.out, "09c-cerrar-trabajando" + suffix)
    # nothing is stopped or mounted until the question is answered
    expect(e.awake() and not any(c.startswith("mount") for c in e.calls()), e.calls())
    s.click(tx("Detener y cerrar", "Stop and close"))
    os.remove(slower)
    for _ in range(300):
        if not e.awake() and e.calls()[-1].startswith("mount"):
            break
        time.sleep(0.1)
    expect(e.calls()[-1] == "mount " + sd and e.awake() == [], e.calls())
    subprocess.run(["sync", sd], check=True)
    r = subprocess.run(["fsck.exfat", "-n", os.path.join(e.tmp, "sd.img")], capture_output=True, text=True)
    expect(r.returncode == 0, r.stdout + r.stderr)
    e.stop_app(s, closed=True)

    s = e.app()
    s.wait_text("SD_CAMARA")
    s.click("SD_CAMARA")
    s.wait_text(tx("Copiar archivos en una pieza", "Copy files in one piece"), 60)
    # the question about closing in the middle of a format promises nothing
    # about the files
    open(slower, "w").close()
    format_it()
    close_window(e, s)
    said = dialog(tx("¿Cerrar al terminar?", "Close when it finishes?"))
    expect(tx("no se puede deshacer", "can’t be undone") in said and tx("enteros", "intact") not in said, said)
    shot(s, args.out, "09-cerrar-formateando" + suffix)
    s.click(tx("Seguir", "Keep going"))
    os.remove(slower)
    s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)

    # when a format fails, the files it erased are not shown again
    open(slower, "w").close()
    format_it()
    open(failing, "w").close()
    os.remove(slower)
    s.wait_text(tx("puede haberse perdido", "may be lost"), 60)
    os.remove(failing)
    expect(tx("Análisis", "Analysis") not in s.text().split("\n"), s.text())
    shot(s, args.out, "09b-formateo-a-medias" + suffix)
    open(slower, "w").close()
    format_it()
    os.remove(slower)
    s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)
    e.stop_app(s)


def check_copies(img, on_drive, absent):
    """Checks that each file is on the image, intact and in one piece (tests/fsinspect.py,
    not the engine), and the system's fsck finds nothing."""
    sys.path.insert(0, os.path.join(HERE, "..", "..", "tests"))
    import fsinspect
    fs = fsinspect.FS(img)
    files = {f[0]: f for f in fs.files()}
    for path, src in on_drive.items():
        _, _, size, clusters, _ = files[path]
        data = open(src, "rb").read()
        expect(size == len(data) and fs.data(clusters)[:size] == data, "%s differs from %s" % (path, src))
        expect(len(fsinspect.extents(clusters)) == 1, "%s is in pieces" % path)
    for path in absent:
        expect(path not in files, "%s is on the drive" % path)
    r = subprocess.run(["fsck.exfat", "-n", img], capture_output=True, text=True)
    expect(r.returncode == 0, r.stdout + r.stderr)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("app")
    ap.add_argument("images")
    ap.add_argument("out")
    ap.add_argument("--lang", default="es")
    ap.add_argument("--theme", default="light")
    ap.add_argument("--display", default=":77")
    args = ap.parse_args()
    os.makedirs(args.out, exist_ok=True)
    es = args.lang == "es"
    tx = (lambda a, b: a if es else b)
    suffix = "-%s-%s" % (args.lang, "claro" if args.theme == "light" else "oscuro")

    e = Env(args)
    try:
        e.setup()
        # ---- main flow: three drives -------------------------------------
        pen, sd, nol = e.loop("pendrive.img"), e.loop("sd.img"), e.loop("nolabel.img")
        e.udisks([
            {"device": pen, "removable": True, "mounted_at": "/media/usuario/PENDRIVE"},
            {"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"},
            {"device": nol, "removable": True, "deny": True},
        ])
        s = e.app()
        s.wait_text("PENDRIVE")
        shot(s, args.out, "01-unidades" + suffix, 2)
        s.click(tx("Ver el código en GitHub", "View the source on GitHub"))
        for _ in range(50):
            if os.path.exists(e.opened):
                break
            time.sleep(0.1)
        expect(os.path.exists(e.opened) and open(e.opened).read() == "https://github.com/dsancalm/xfdefrag\n",
               "the GitHub button did not open the repository")

        # Cancelled password: back to the list, with nothing changed
        s.click(tx("Sin nombre", "No name"))
        for _ in range(100):
            if e.calls():
                break
            time.sleep(0.1)
        expect(e.calls() == ["open rw flags=128 %s" % nol], e.calls())  # not mounted: no unmount
        for _ in range(30):  # the analysis comes and goes, maybe too fast to be seen
            if "PENDRIVE" not in s.text():
                break
            time.sleep(0.1)
        s.wait(lambda: "PENDRIVE" in s.text() and tx("No se pudo leer la unidad", "The drive could not be read") not in s.text(), 30)

        # Analysis: 02
        open(e.log, "w").close()
        s.click("PENDRIVE")
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        expect(NO_MOVING_PARTS[es] not in s.text(), "no-moving-parts notice on a loop device")
        shot(s, args.out, "02-analisis" + suffix)
        n = e.looks()
        time.sleep(4)
        expect(e.looks() == n, "it looks for drives with one chosen")

        # Copy into a gap chosen on the map: 07c
        pick_gap(e, s, args, tx, suffix, pen)

        # Plan with "gather the free space": 03
        s.click(tx("Agrupar también", "Also gather"), "checkbox")
        s.click(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("Revisa el plan", "Review the plan"))
        shot(s, args.out, "03-plan" + suffix)

        # Work in progress: 04, then the result: 05
        s.click(tx("Desfragmentar ahora", "Defragment now"))
        s.wait(lambda: percent(s) >= 1 and re.search(r"[1-9]\d?\s?%", s.text()) and tx("Agrupando", "Gathering") in s.text(), 120)
        expect(set(e.awake()) == {"XFDefrag flags=4"}, e.awake())  # no sleep while it works
        s.wait(lambda: focus(s) == tx("Desfragmentando", "Defragmenting"), 5, "the focus on the heading")
        shot(s, args.out, "04-progreso" + suffix, 0.25)
        # held until going back to the list, so the password was asked once
        s.wait_text(tx("La unidad se vuelve a montar cuando vuelvas", "The drive is mounted again when you go back"), 600)
        for _ in range(100):
            if not e.awake():
                break
            time.sleep(0.1)
        expect(e.awake() == [], e.awake())  # the drive is still held, but the computer may sleep
        expect(not any(c.startswith("mount") for c in e.calls()), e.calls())
        expect(len([c for c in e.calls() if c.startswith("open")]) == 1, e.calls())
        shot(s, args.out, "05-resultado" + suffix)
        # analyzing again asks for nothing
        s.click(tx("Analizar otra vez", "Analyze again"))
        # the analysis screen, once the new check is over (the old one is shown
        # meanwhile)
        s.wait(lambda: s.find(tx("Desfragmentar…", "Defragment…")), 120)
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        # the free space cannot be gathered any more, so no empty plan is
        # offered
        s.click(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("No hay nada que hacer", "Nothing to do"), 120)
        s.click(tx("Análisis", "Analysis"))
        s.wait_text(tx("Copiar archivos en una pieza", "Copy files in one piece"))

        # Copy in one piece: 07 (the file is picked in the system's dialog)
        # a home-like path, since it shows on the screen; removed in teardown
        e.home = "/home/usuario"
        assert not os.path.exists(e.home), e.home
        os.makedirs(os.path.join(e.home, tx("Descargas", "Downloads")))
        src = os.path.join(e.home, tx("Descargas", "Downloads"), tx("imagen-disco.iso", "disk-image.iso"))
        with open(src, "wb") as f:
            f.write(os.urandom(1024 * 1024) * 12)
        s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
        s.wait_text(tx("Carpeta de destino", "Destination folder"))
        e.pick()  # cancelled: the same screen, with nothing to say
        s.click(tx("Elegir archivos", "Choose files"))
        s.wait(lambda: len(open(e.asked).readlines()) == 2)
        time.sleep(0.5)
        expect(s.find(tx("Elegir archivos", "Choose files")) and not s.find(tx("Copiar en una pieza", "Copy in one piece")), s.nodes())
        e.pick(src)
        s.click(tx("Elegir archivos", "Choose files"))
        s.wait_text(src.rsplit("/", 1)[1], 30)
        s.wait_text(tx("Cabe en una pieza", "It fits in one piece"))
        shot(s, args.out, "07-copia" + suffix)
        copy_now(s, tx)
        s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        shot(s, args.out, "07b-copia-hecha" + suffix)
        on_drive, absent = copy_queue(e, s, tx, args, suffix, src)
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())  # still held
        s.click(tx("Análisis", "Analysis"))

        # Stop halfway on the other drive: 04b stopping, 05b stopped
        s.click(tx("Unidades", "Drives"))
        s.wait_text("SD_CAMARA")
        expect(e.calls()[-1] == "mount " + pen, e.calls())  # mounted again on Back
        subprocess.run(["sync"], check=True)
        check_copies(os.path.join(e.tmp, "pendrive.img"), on_drive, absent)
        open(e.log, "w").close()
        s.click("SD_CAMARA")
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        s.click(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("Revisa el plan", "Review the plan"))
        s.click(tx("Desfragmentar ahora", "Defragment now"))
        # stop at about a third, so that the map shows real progress
        s.wait(lambda: percent(s) >= 30, 600)
        slower = e.env["XFDEFRAG_SLOW_FILE"]
        open(slower, "w").close()  # the move in progress now takes a while
        s.click(tx("Detener", "Stop"))
        s.wait_text(tx("Deteniendo", "Stopping"))
        shot(s, args.out, "04b-progreso-deteniendo" + suffix, 0.25)
        expect(tx("Deteniendo", "Stopping") in s.text(), "stopped before the shot")
        os.remove(slower)
        s.wait_text(tx("Detenido antes de terminar", "Stopped before finishing"), 120)
        expect(e.calls() == ["unmount " + sd, "open rw flags=128 " + sd], e.calls())
        shot(s, args.out, "05b-resultado-detenido" + suffix)
        # "Carry on" opens a new plan for what is left
        s.click(tx("Seguir desfragmentando", "Carry on defragmenting"))
        s.wait_text(tx("Revisa el plan", "Review the plan"), 120)
        e.stop_app(s)

        # ---- repair screens ------------------------------------------------
        intr, dirty = e.loop("interrupted.img"), e.loop("dirty.img")
        e.udisks([
            {"device": intr, "removable": True, "mounted_at": "/media/usuario/FOTOS"},
            {"device": dirty, "removable": True},
        ])
        s = e.app()
        s.wait_text("FOTOS")
        s.click("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        expect(e.calls() == ["unmount " + intr, "open rw flags=128 " + intr], e.calls())
        shot(s, args.out, "06-recuperar" + suffix)
        # Going back to the list must not mount the drive while a move is half
        # done
        s.click(tx("Unidades", "Drives"))
        s.wait_text("CAMARA2")
        expect(not any(c.startswith("mount") for c in e.calls()), e.calls())
        s.click("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        expect(e.calls()[-1] == "open rw flags=128 " + intr, e.calls())
        opens = len([c for c in e.calls() if c.startswith("open")])
        s.click(tx("Reparar ahora", "Repair now"))
        s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        expect(len([c for c in e.calls() if c.startswith("open")]) == opens, e.calls())  # still held
        s.click(tx("Unidades", "Drives"))
        s.wait_text("CAMARA2")
        expect("mount " + intr in e.calls(), e.calls())  # repaired: mounted again on Back
        s.click("CAMARA2")
        s.wait_text(tx("Repárala con el sistema", "Repair it with the system"))
        shot(s, args.out, "06b-recuperar-sucia" + suffix)
        e.stop_app(s)

        # ---- cut off, then marked clean by the system (macOS, plugged in
        # again): the same repair screen, and the repair still runs
        shutil.rmtree(e.env["XFDEFRAG_STATE_DIR"])
        shutil.copytree(os.path.join(args.images, "journal"), e.env["XFDEFRAG_STATE_DIR"])
        clean = e.loop("interrupted.img", clean=True)
        e.udisks([{"device": clean, "removable": True, "mounted_at": "/media/usuario/FOTOS"}])
        s = e.app()
        s.wait_text("FOTOS")
        s.click("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        s.wait_text(tx("el sistema la marcó como correcta", "system then marked it as fine"))
        shot(s, args.out, "06c-recuperar-limpia" + suffix)
        s.click(tx("Reparar ahora", "Repair now"))
        s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
        shot(s, args.out, "06d-reparada" + suffix)
        e.stop_app(s)

        # ---- a drive without moving parts (the engine is told so, only in
        # tests)
        e.env["XFDEFRAG_MEDIA"] = "solid"
        e.udisks([{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}])
        s = e.app()
        s.wait_text("SD_CAMARA")
        s.click("SD_CAMARA")
        s.wait_text(NO_MOVING_PARTS[es])
        shot(s, args.out, "02c-analisis-sin-piezas-moviles" + suffix)
        e.stop_app(s)
        del e.env["XFDEFRAG_MEDIA"]

        # ---- FAT16: listed with the reason, and since v1.6 it can be chosen
        # to format it: the analysis says why it cannot read it and offers to
        old = e.loop("old.img")
        e.udisks([{"device": old, "removable": True}])
        s = e.app()
        s.wait_text(tx("solo formatear", "format only"))
        shot(s, args.out, "01c-unidades-fat16" + suffix)
        s.click(tx("solo formatear", "format only"))
        s.wait_text(tx("solo desfragmenta FAT32, exFAT y NTFS", "only defragments FAT32, exFAT and NTFS"))
        expect(e.calls() == ["open rw flags=128 " + old], e.calls())
        s.click(tx("Formatear…", "Format…"))
        s.wait_text(tx("Sistema de archivos", "File system"))
        s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
        expect([n.name.split(".")[0] for n in s.all("radio") if n.has(a11y.CHECKED)] == ["exFAT"],
               "exFAT is not the file system offered for a FAT16 drive")
        expect(any("64 KB" in n.name + n.desc for n in s.under(s.all("combobox")[0])), "64 KB is not the size offered")
        s.fill(s.all("entry")[0], "Nueva")
        shot(s, args.out, "08-formatear" + suffix)
        # the cluster sizes. FAT32 has none above 64 KB
        s.act(s.all("combobox")[0])
        s.wait(lambda: any(n.name == "1 MB" for n in s.nodes()), 5)
        shot(s, args.out, "08b-formatear-clusteres" + suffix)
        s.key("Escape")
        s.wait(lambda: not any(n.name == "1 MB" for n in s.nodes()), 5)
        s.click(tx("Formatear…", "Format…"))
        s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
        # the destructive button does not have the focus
        expect(focus(s) == tx("Cancelar", "Cancel"),
               "the erase button has the focus")
        shot(s, args.out, "08c-formatear-confirmar" + suffix)
        s.click(tx("Borrar y formatear", "Erase and format"))
        s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)
        s.wait_text("Nueva")
        expect(e.calls() == ["open rw flags=128 " + old], e.calls())  # opened once
        shot(s, args.out, "08d-formateada" + suffix)
        s.click(tx("Unidades", "Drives"))
        s.wait_text(tx("Elige una unidad", "Choose a drive"))
        expect(not any(c.startswith("mount") for c in e.calls()), e.calls())  # it was not mounted
        e.stop_app(s)
        r = subprocess.run(["blkid", "-o", "value", "-s", "TYPE", os.path.join(e.tmp, "old.img")],
                           capture_output=True, text=True)
        expect(r.stdout.strip() == "exfat", "old.img is %r, not exfat" % r.stdout.strip())

        cannot_be_undone(e, tx, args, suffix)

        # ---- no drives -----------------------------------------------------
        e.udisks([])
        s = e.app()
        s.wait_text(tx("No hay ninguna unidad", "No FAT, exFAT or NTFS drive"))
        shot(s, args.out, "01b-unidades-vacio" + suffix, 2)
        # plugged in and then unplugged, with nobody touching the window (each
        # time the stand-in is a new process, as if udisks2 had restarted)
        plugged = [{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}]
        e.udisks(plugged)
        s.wait_text("SD_CAMARA", 10)
        # a new look finds no changes, so the row is the same and is not drawn
        # again (it would lose the keyboard focus)
        for _ in range(20):
            if "SD_CAMARA" in (focus(s) or ""):
                break
            s.key("Tab")
            time.sleep(0.1)
        n = e.looks()
        s.wait(lambda: e.looks() >= n + 2, 15)
        expect("SD_CAMARA" in (focus(s) or ""), "the list is drawn again at every look: %s" % s.focused())
        e.udisks([])
        s.wait_text(tx("No hay ninguna unidad", "No FAT, exFAT or NTFS drive"), 10)
        # Tab and screen readers continue from the heading instead of starting
        # over
        s.wait(lambda: focus(s) == tx("Elige una unidad", "Choose a drive"), 5)
        e.stop_app(s)
        print("udisks calls ok; screenshots in", args.out)
    except Exception:
        if CURRENT.get("s"):
            try:
                CURRENT["s"].screenshot(os.path.join(args.out, "FAILED%s.png" % suffix))
                print(*CURRENT["s"].nodes(), sep="\n")
            except Exception:
                pass
        raise
    finally:
        e.teardown()


if __name__ == "__main__":
    main()
