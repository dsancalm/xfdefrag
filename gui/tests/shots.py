#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Runs the real app (debug build) under Xvfb, drives it with WebDriver
through every screen, checks what the engine and udisks2 were asked to do, and
saves screenshots at 2x (2080 x 1360).

The drives are loop devices on images made with rust/eq/mkimg.py, served
by fake_udisks.py on a private D-Bus. The engine is the real one, inside the
app; slow_writes.so slows the app's writes down enough to catch the work in
progress.

Needs root (losetup), Xvfb, xdotool, WebKitWebDriver, tauri-driver, and a
python3 with the dbus and gi modules for fake_udisks.py (the distribution's
python3-dbus and python3-gi; FAKE_UDISKS_PYTHON names that python if it is
not the first python3 in PATH).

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
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from webdriver import Session  # noqa: E402


CURRENT = {}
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

    def setup(self):
        self.env["DISPLAY"] = ":77"
        self.start(["Xvfb", ":77", "-screen", "0", "2400x1600x24", "-nolisten", "tcp"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        bus = self.start(["dbus-daemon", "--session", "--nofork", "--print-address"],
                         stdout=subprocess.PIPE, text=True)
        self.env["DBUS_SYSTEM_BUS_ADDRESS"] = self.env["DBUS_SESSION_BUS_ADDRESS"] = bus.stdout.readline().strip()
        so = os.path.join(self.tmp, "slow_writes.so")
        subprocess.run(["cc", "-shared", "-fPIC", "-O2", "-o", so, os.path.join(HERE, "slow_writes.c"), "-ldl"], check=True)
        lang = "es_ES.UTF-8" if self.args.lang == "es" else "en_US.UTF-8"
        self.env.update({
            "LANG": lang, "LC_ALL": lang, "LANGUAGE": "",
            "GDK_SCALE": "2", "LD_PRELOAD": so, "XFDEFRAG_SLOW_US": "1500",
            "XFDEFRAG_STATE_DIR": os.path.join(self.tmp, "journal"),
            "XFDEFRAG_SLOW_FILE": os.path.join(self.tmp, "slower"),
            "XFDEFRAG_FAIL_FILE": os.path.join(self.tmp, "failing"),
            "GTK_THEME": "Adwaita:dark" if self.args.theme == "dark" else "Adwaita",
            "WEBKIT_DISABLE_COMPOSITING_MODE": "1",
        })
        shutil.copytree(os.path.join(self.args.images, "journal"), self.env["XFDEFRAG_STATE_DIR"])
        # the browser: an xdg-open that writes down the address it was given
        bin_dir = os.path.join(self.tmp, "bin")
        os.makedirs(bin_dir)
        self.opened = os.path.join(self.tmp, "opened.log")
        with open(os.path.join(bin_dir, "xdg-open"), "w") as f:
            f.write('#!/bin/sh\necho "$@" >> %s\n' % self.opened)
        os.chmod(os.path.join(bin_dir, "xdg-open"), 0o755)
        self.env["PATH"] = bin_dir + os.pathsep + self.env["PATH"]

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
        self.fake = self.start([os.environ.get("FAKE_UDISKS_PYTHON", "python3"), os.path.join(HERE, "fake_udisks.py"), cfg, self.log],
                               stdout=subprocess.PIPE, text=True)
        assert self.fake.stdout.readline().strip() == "ready"

    def calls(self):
        return open(self.log).read().split("\n")[:-1]

    def looks(self):
        """How many times the drives were asked for."""
        return len(open(self.log + ".looks").readlines())

    def awake(self):
        """What keeps the computer from sleeping (flags=4: not the screen)."""
        return [w.split(" ", 1)[1] for w in open(self.log + ".awake").read().splitlines()]

    def app(self):
        self.driver = self.start(["tauri-driver", "--port", "4444"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        s = Session(self.args.app)
        CURRENT["s"] = s
        s.wait("return document.fonts.status === 'loaded' && !!document.querySelector('h1')")
        return s

    def stop_app(self, s, closed=False):
        if not closed:  # the window closed itself
            s.close()
        self.driver.terminate()
        self.driver.wait()
        self.procs.remove(self.driver)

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


def pick_in_gtk_dialog(env, path):
    """Types `path` into the GTK file chooser (there is no window manager
    under Xvfb, so the dialog is focused by hand). A folder (a path ending in
    /): picks all the files in it."""
    x = lambda *a: subprocess.run(["xdotool", *a], env=env, capture_output=True, text=True).stdout.split()
    for _ in range(50):
        wins = x("search", "--onlyvisible", "--name", ".")
        if len(wins) >= 2:
            break
        time.sleep(0.2)
    time.sleep(1)
    dlg = wins[-1]
    x("windowfocus", "--sync", dlg)
    x("key", "--window", dlg, "ctrl+l")
    time.sleep(0.3)
    x("type", "--window", dlg, "--delay", "15", path)
    time.sleep(0.5)
    x("key", "--window", dlg, "Return")
    if path.endswith("/"):
        time.sleep(1)  # it goes into the folder, with the focus on the list
        x("key", "--window", dlg, "ctrl+a")
        time.sleep(0.3)
        x("key", "--window", dlg, "Return")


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
    s.click_text(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    s.wait_text(tx("Carpeta de destino", "Destination folder"))
    s.click_text(tx("Elegir archivos", "Choose files"))
    pick_in_gtk_dialog(e.env, src)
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
    # a click on each cell of the map until one changes the gap: from the end,
    # far from the one proposed
    cell = s.js("""
        const c = document.querySelector('canvas'), r = c.getBoundingClientRect(), p = r.width / 64;
        for (let i = Math.floor(r.height / p) * 64 - 1; i >= 0; i--) {
            const at = { bubbles: true, clientX: r.left + (i % 64 + .5) * p, clientY: r.top + (Math.floor(i / 64) + .5) * p };
            c.dispatchEvent(new MouseEvent('mousemove', at));
            if (c.style.cursor !== 'pointer') continue;
            c.dispatchEvent(new MouseEvent('click', at));
            return i;
        }""")
    s.wait_text(tx("Volver al más pequeño", "Back to the smallest"))
    shot(s, args.out, "07c-copia-otro-hueco" + suffix)
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)
    subprocess.run(["sync", dev], check=True)
    got = next(f[3] for f in fsinspect.FS(img).files() if f[0] == "/small.bin")
    per = -(-fs.ncl // 2048)
    lo, hi = 2 + cell * per, 2 + (cell + 1) * per
    want = min((g for g in fits if g[0] < hi and g[0] + g[1] > lo), key=lambda g: (g[1], g[0]))[0]
    expect(got == list(range(want, want + n)), "cell %d: copied to %s, not to %d" % (cell, got, want))
    s.click_text(tx("Analizar otra vez", "Analyze again"))
    # the analysis screen, once the new check is over (the old one shows meanwhile)
    s.wait("return [...document.querySelectorAll('button')].some(b => b.textContent.includes(arguments[0]) && !b.disabled)",
           120, tx("Desfragmentar…", "Defragment…"))


def shot(s, out, name, settle=1):
    """`settle`: for the map and the transitions to end; less where the app works on."""
    time.sleep(settle)
    path = os.path.join(out, name + ".png")
    s.screenshot(path)
    print("  ", name)


def expect(cond, what):
    if not cond:
        raise AssertionError(what)


def expect_seen(s, selector):
    """That all of it shows: innerText also has what the panel cuts off."""
    s.wait("""const e = document.querySelector(arguments[0]), r = e?.getBoundingClientRect();
              return !!r && [r.top + 2, r.bottom - 2].every((y) => e.contains(document.elementFromPoint(r.left + r.width / 2, y)))""",
           5, selector)


def copy_queue(e, s, tx, args, suffix, copied):
    """Several files at once, after `copied` (host path) was copied alone:
    the queue says what cannot go, skips a file that fails for a reason of its
    own, and stopping leaves the rest in it. Returns {path on the drive: host
    file} and the paths that must not be there."""
    def queue():
        return s.js("return [...document.querySelectorAll('aside ul b')].map(b => b.textContent)")

    def pick(path, *names):
        s.click_text(tx("Añadir más archivos", "Add more files") if queue() else tx("Elegir archivos", "Choose files"))
        pick_in_gtk_dialog(e.env, path)
        for n in names:
            s.wait_text(n, 30)

    def ready():
        return s.js("return [...document.querySelectorAll('button')].some(b => b.textContent.trim() === arguments[0] && !b.disabled)",
                    tx("Copiar en una pieza", "Copy in one piece"))

    folder = os.path.dirname(copied) + "/"
    iso = os.path.basename(copied)
    big, mid, small = tx("copia-portátil.img", "laptop-backup.img"), tx("consola.vhd", "console.vhd"), "firmware.bin"
    for name, size in ((small, 700_001), (big, 24_000_000), (mid, 7_340_033)):
        with open(folder + name, "wb") as f:
            f.write(os.urandom(size))
    s.click_text(tx("Copiar más archivos", "Copy more files"))
    pick(folder, big, mid, small, iso)
    expect(queue() == [big, iso, mid, small], queue())  # largest first
    s.wait_text(tx("Caben los 4, cada uno en una pieza", "All 4 fit, each one in one piece"))
    # the same name from another folder would replace the first one
    other = os.path.join(folder, "otra")
    os.mkdir(other)
    with open(os.path.join(other, small.upper()), "wb") as f:
        f.write(b"x")
    pick(os.path.join(other, small.upper()), small.upper())
    s.wait_text(tx("Se llama igual que otro de la cola", "Same name as another file in the queue"))
    expect(not ready(), "two files of the same name can be copied")
    shot(s, args.out, "07d-cola-repetido" + suffix)
    s.js("document.querySelector('button[aria-label*=\"%s\"]').click()" % small.upper())
    expect(queue() == [big, iso, mid, small] and ready(), queue())
    # more than fits: one that fits alone, but not with the others
    with open(os.path.join(other, "z.img"), "wb") as f:
        f.truncate(80_000_000)
    pick(os.path.join(other, "z.img"), "z.img")
    s.wait_text(tx("no cabe en una pieza junto con los demás", "it doesn’t fit in one piece along with the others"))
    expect(not ready(), "a queue that does not fit can be copied")
    s.js("document.querySelector('button[aria-label*=\"z.img\"]').click()")
    shot(s, args.out, "07e-cola" + suffix)

    # iso is on the drive already: skipped, and the ones after it are copied
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    s.wait("return document.body.innerText.includes(arguments[0])", 60, tx("1 de 4", "1 of 4"))
    shot(s, args.out, "07f-cola-progreso" + suffix, 0.25)
    # nor does the computer get to sleep between one file and the next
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
    s.wait_text(tx("Ya hay algo con ese nombre", "There’s already something with that name"))
    shot(s, args.out, "07g-cola-hecha" + suffix)
    s.click_text(tx("Volver a la cola", "Back to the queue"))
    expect(queue() == [iso], queue())
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    s.wait_text(tx("No se copió nada", "Nothing was copied"), 120)
    expect_seen(s, "aside [role=alert]")
    with open(copied, "r+b") as f:  # other bytes: check_copies looks for them
        f.write(os.urandom(100_000))
    s.click_text(tx("Reemplazar", "Replace"), "label")
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)

    # stopped in the second of three: the first stays, the others wait
    parts = ["a.bin", "b.bin", "c.bin"]
    for i, n in enumerate(parts):
        with open(os.path.join(other, n), "wb") as f:
            f.write(os.urandom(9_000_000 - i * 1_000_000))
    s.click_text(tx("Copiar más archivos", "Copy more files"))
    for n in parts:
        pick(os.path.join(other, n), n)
    slower = e.env["XFDEFRAG_SLOW_FILE"]
    open(slower, "w").close()  # from the start: at full speed the second is over before Stop is pressed
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    s.wait("return document.body.innerText.includes(arguments[0])", 60, tx("2 de 3", "2 of 3"))
    s.click_text(tx("Detener", "Stop"))
    s.wait_text(tx("Deteniendo", "Stopping"))
    os.remove(slower)
    s.wait_text(tx("Copia detenida", "Copy stopped"), 120)
    s.wait_text(tx("Copiados 1 de 3 archivos", "Copied 1 of 3 files"))
    shot(s, args.out, "07h-cola-detenida" + suffix)
    s.click_text(tx("Volver a la cola", "Back to the queue"))
    expect(queue() == parts[1:], queue())

    # the drive fails in the second of three: the repair screen says that the
    # first was copied, and after the repair the rest are still in the queue
    with open(os.path.join(other, "d.bin"), "wb") as f:
        f.write(os.urandom(9_000_000))
    pick(os.path.join(other, "d.bin"), "d.bin")
    open(slower, "w").close()
    s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
    # 9, 8 and 7 MB: the second goes from 37 % to 70 %. Halfway its journal is
    # open; before, there is nothing to repair, and after, it is on the drive
    s.wait("return document.querySelector('[role=progressbar]')?.ariaValueNow >= 45", 60)
    open(e.env["XFDEFRAG_FAIL_FILE"], "w").close()
    os.remove(slower)
    s.wait_text(tx("Hay que repararla", "It needs repairing"), 120)
    cut = tx("Copiados antes del fallo: 1 de 3 archivos", "Copied before the failure: 1 of 3 files")
    s.wait_text(cut)
    shot(s, args.out, "07i-cola-fallo" + suffix)
    os.remove(e.env["XFDEFRAG_FAIL_FILE"])
    s.click_text(tx("Reparar ahora", "Repair now"))
    s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
    s.click_text(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    s.wait_text(cut)
    expect(queue() == parts[1:], queue())
    on_drive = {"/" + n: folder + n for n in (big, iso, mid, small)}
    for n in ("a.bin", "d.bin"):
        on_drive["/" + n] = os.path.join(other, n)
    return on_drive, ["/b.bin", "/c.bin", "/z.img"]


def close_window(e):
    """As the window's close button does (WM_DELETE_WINDOW)."""
    win = subprocess.run(["xdotool", "search", "--onlyvisible", "--name", "XFDefrag"], env=e.env,
                         capture_output=True, text=True, check=True).stdout.split()[-1]
    # what a window manager sends; there is none here, and xdotool cannot
    c, long = ctypes, ctypes.c_ulong
    x = c.CDLL("libX11.so.6")
    x.XOpenDisplay.restype = c.c_void_p
    x.XInternAtom.restype = long
    x.XInternAtom.argtypes = [c.c_void_p, c.c_char_p, c.c_int]
    x.XSendEvent.argtypes = [c.c_void_p, long, c.c_int, c.c_long, c.c_void_p]
    x.XCloseDisplay.argtypes = [c.c_void_p]

    class ClientMessage(c.Structure):
        _fields_ = [("type", c.c_int), ("serial", long), ("send_event", c.c_int), ("display", c.c_void_p),
                    ("window", long), ("message_type", long), ("format", c.c_int), ("l", c.c_long * 5),
                    ("pad", c.c_long * 24)]
    d = x.XOpenDisplay(e.env["DISPLAY"].encode())
    ev = ClientMessage(type=33, window=int(win), message_type=x.XInternAtom(d, b"WM_PROTOCOLS", 0), format=32)
    ev.l[0] = x.XInternAtom(d, b"WM_DELETE_WINDOW", 0)
    x.XSendEvent(d, int(win), 0, 0, c.byref(ev))
    x.XCloseDisplay(d)


def cannot_be_undone(e, tx, args, suffix):
    """Formatting: what the window says when it is closed or fails half-way,
    and that a page loaded again in the middle of a run (WebKit's menu) does
    not get the drive mounted under the engine."""
    slower, failing = e.env["XFDEFRAG_SLOW_FILE"], e.env["XFDEFRAG_FAIL_FILE"]
    sd = e.loop("sd.img")
    e.udisks([{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}])
    s = e.app()
    s.wait_text("SD_CAMARA")

    def text():
        return s.js("return document.body.innerText")

    def dialog():
        s.wait("return !!document.querySelector('[role=alertdialog]')", 30)
        return s.js("return document.querySelector('[role=alertdialog]').innerText")

    def format_it():
        s.click_text(tx("Formatear…", "Format…"))
        s.wait("return [...document.querySelectorAll('[role=radio]')].some(b => b.getAttribute('aria-checked') === 'true')")
        s.click_text(tx("Formatear…", "Format…"))
        s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
        s.click_text(tx("Borrar y formatear", "Erase and format"))
        s.wait_text(tx("Lo que había en la unidad ya no se puede recuperar", "What was on the drive can no longer be recovered"))

    s.click_text("SD_CAMARA")
    s.wait_text(tx("Los más troceados", "Most fragmented"))
    # WebKit's menu, which can reload the page, does not come up
    expect(s.js("return !document.querySelector('h1').dispatchEvent(new MouseEvent('contextmenu',{bubbles:true,cancelable:true}))"),
           "the menu with Reload can be opened")
    # the page loaded again all the same: the run goes on, and the drive is
    # not mounted until closing has stopped it
    s.click_text(tx("Desfragmentar…", "Defragment…"))
    s.wait_text(tx("Desfragmentar ahora", "Defragment now"))
    open(slower, "w").close()
    s.click_text(tx("Desfragmentar ahora", "Defragment now"))
    s.wait("return /\\b[1-9]\\d?\\s?%/.test(document.body.innerText)", 120)
    s.js("location.reload()")
    time.sleep(2)
    s.wait_text("SD_CAMARA")
    s.click_text("SD_CAMARA")
    s.wait_text(tx("Ya hay un trabajo en marcha", "A job is already running"))
    s.click_text(tx("Unidades", "Drives"))
    s.wait_text(tx("No se pudo volver a montar", "Couldn’t mount"))
    expect(e.awake() and not any(c.startswith("mount") for c in e.calls()), e.calls())
    os.remove(slower)
    close_window(e)
    for _ in range(300):
        if not e.awake() and e.calls()[-1].startswith("mount"):
            break
        time.sleep(0.1)
    expect(e.calls()[-1] == "mount " + sd and e.awake() == [], e.calls())
    r = subprocess.run(["fsck.exfat", "-n", os.path.join(e.tmp, "sd.img")], capture_output=True, text=True)
    expect(r.returncode == 0, r.stdout + r.stderr)
    e.stop_app(s, closed=True)

    s = e.app()
    s.wait_text("SD_CAMARA")
    s.click_text("SD_CAMARA")
    s.wait_text(tx("Copiar archivos en una pieza", "Copy files in one piece"), 60)
    # closing in the middle of a format promises nothing about the files
    open(slower, "w").close()
    format_it()
    close_window(e)
    said = dialog()
    expect(tx("no se puede deshacer", "can’t be undone") in said and tx("enteros", "whole") not in said, said)
    shot(s, args.out, "09-cerrar-formateando" + suffix)
    s.click_text(tx("Seguir", "Keep going"))
    os.remove(slower)
    s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)

    # a format that fails: the files it erased are not shown again
    open(slower, "w").close()
    format_it()
    open(failing, "w").close()
    os.remove(slower)
    s.wait_text(tx("puede haberse perdido", "may be lost"), 60)
    os.remove(failing)
    expect(tx("Análisis", "Analysis") not in text().split("\n"), text())
    shot(s, args.out, "09b-formateo-a-medias" + suffix)
    format_it()
    s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)
    e.stop_app(s)


def check_copies(img, on_drive, absent):
    """Each file is on the image, whole and in one piece (tests/fsinspect.py,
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
        s.js("document.querySelector('button[aria-label=\"%s\"]').click()" % tx("Ver el código en GitHub", "View the source on GitHub"))
        for _ in range(50):
            if os.path.exists(e.opened):
                break
            time.sleep(0.1)
        expect(os.path.exists(e.opened) and open(e.opened).read() == "https://github.com/dsancalm/xfdefrag\n",
               "the GitHub button did not open the repository")

        # Cancelled password: straight back to the list, nothing changed
        s.click_text(tx("Sin nombre", "No name"))
        for _ in range(100):
            if e.calls():
                break
            time.sleep(0.1)
        expect(e.calls() == ["open rw flags=128 %s" % nol], e.calls())  # not mounted: no unmount
        s.wait("return document.body.innerText.includes(arguments[0]) && !document.body.innerText.includes(arguments[1])",
               30, "PENDRIVE", tx("No se pudo leer la unidad", "The drive could not be read"))

        # Analysis: 02
        open(e.log, "w").close()
        s.click_text("PENDRIVE")
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        expect(NO_MOVING_PARTS[es] not in s.js("return document.body.innerText"), "no-moving-parts notice on a loop device")
        shot(s, args.out, "02-analisis" + suffix)
        n = e.looks()
        time.sleep(4)
        expect(e.looks() == n, "it looks for drives with one chosen")

        # Copy into a gap chosen on the map: 07c
        pick_gap(e, s, args, tx, suffix, pen)

        # Plan with "gather the free space": 03
        s.click_text(tx("Agrupar también", "Also gather"), "label")
        s.click_text(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("Revisa el plan", "Review the plan"))
        shot(s, args.out, "03-plan" + suffix)

        # Work in progress: 04, then the result: 05
        s.click_text(tx("Desfragmentar ahora", "Defragment now"))
        s.wait("return document.querySelector('[role=progressbar]') && /[1-9]\\d?\\s?%/.test(document.body.innerText) && document.body.innerText.includes(arguments[0])",
               120, tx("Agrupando", "Gathering"))
        expect(set(e.awake()) == {"XFDefrag flags=4"}, e.awake())  # no sleep while it works
        expect(s.js("return document.activeElement.tagName") == "H1", "the focus is not on the heading")
        shot(s, args.out, "04-progreso" + suffix, 0.25)
        # held until going back to the list: the password was asked once
        s.wait_text(tx("La unidad se vuelve a montar cuando vuelvas", "The drive is mounted again when you go back"), 600)
        for _ in range(100):
            if not e.awake():
                break
            time.sleep(0.1)
        expect(e.awake() == [], e.awake())  # the drive is still held, but it may sleep
        expect(not any(c.startswith("mount") for c in e.calls()), e.calls())
        expect(len([c for c in e.calls() if c.startswith("open")]) == 1, e.calls())
        shot(s, args.out, "05-resultado" + suffix)
        # analyzing again asks for nothing
        s.click_text(tx("Analizar otra vez", "Analyze again"))
        # the analysis screen, once the new check is over (the old one shows meanwhile)
        s.wait("return [...document.querySelectorAll('button')].some(b => b.textContent.includes(arguments[0]) && !b.disabled)",
               120, tx("Copiar archivos en una pieza", "Copy files in one piece"))
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        # the free space cannot be gathered any more: no empty plan to start
        s.click_text(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("No hay nada que hacer", "Nothing to do"), 120)
        s.click_text(tx("Análisis", "Analysis"))
        s.wait_text(tx("Copiar archivos en una pieza", "Copy files in one piece"))

        # Copy in one piece: 07 (the file is picked in the GTK dialog)
        # a home-like path, since it shows on the screen; removed in teardown
        e.home = "/home/usuario"
        assert not os.path.exists(e.home), e.home
        os.makedirs(os.path.join(e.home, tx("Descargas", "Downloads")))
        src = os.path.join(e.home, tx("Descargas", "Downloads"), tx("imagen-disco.iso", "disk-image.iso"))
        with open(src, "wb") as f:
            f.write(os.urandom(1024 * 1024) * 12)
        s.click_text(tx("Copiar archivos en una pieza", "Copy files in one piece"))
        s.wait_text(tx("Carpeta de destino", "Destination folder"))
        s.click_text(tx("Elegir archivos", "Choose files"))
        pick_in_gtk_dialog(e.env, src)
        s.wait_text(src.rsplit("/", 1)[1], 30)
        s.wait_text(tx("Cabe en una pieza", "It fits in one piece"))
        shot(s, args.out, "07-copia" + suffix)
        s.click_text(tx("Copiar en una pieza", "Copy in one piece"))
        s.wait_text(tx("Copiado en una pieza", "Copied in one piece"), 300)
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())
        shot(s, args.out, "07b-copia-hecha" + suffix)
        on_drive, absent = copy_queue(e, s, tx, args, suffix, src)
        expect(e.calls() == ["unmount " + pen, "open rw flags=128 " + pen], e.calls())  # still held
        s.click_text(tx("Análisis", "Analysis"))

        # Stop half way on the other drive: 04b stopping, 05b stopped
        s.click_text(tx("Unidades", "Drives"))
        s.wait_text("SD_CAMARA")
        expect(e.calls()[-1] == "mount " + pen, e.calls())  # mounted again on Back
        subprocess.run(["sync"], check=True)
        check_copies(os.path.join(e.tmp, "pendrive.img"), on_drive, absent)
        open(e.log, "w").close()
        s.click_text("SD_CAMARA")
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        s.click_text(tx("Desfragmentar…", "Defragment…"))
        s.wait_text(tx("Revisa el plan", "Review the plan"))
        s.click_text(tx("Desfragmentar ahora", "Defragment now"))
        # stop at about a third, so that the map shows real progress
        s.wait("return /\\b[3-9]\\d\\s?%/.test(document.body.innerText)", 600)
        slower = e.env["XFDEFRAG_SLOW_FILE"]
        open(slower, "w").close()  # the move in progress now takes a while
        s.click_text(tx("Detener", "Stop"))
        s.wait_text(tx("Deteniendo", "Stopping"))
        shot(s, args.out, "04b-progreso-deteniendo" + suffix, 0.25)
        expect(tx("Deteniendo", "Stopping") in s.js("return document.body.innerText"), "stopped before the shot")
        os.remove(slower)
        s.wait_text(tx("Detenido antes de terminar", "Stopped before finishing"), 120)
        expect(e.calls() == ["unmount " + sd, "open rw flags=128 " + sd], e.calls())
        shot(s, args.out, "05b-resultado-detenido" + suffix)
        # "Carry on" opens a fresh plan for what is left
        s.click_text(tx("Seguir desfragmentando", "Carry on defragmenting"))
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
        s.click_text("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        expect(e.calls() == ["unmount " + intr, "open rw flags=128 " + intr], e.calls())
        shot(s, args.out, "06-recuperar" + suffix)
        # Going back to the list must not mount it while a move is half-done
        s.click_text(tx("Unidades", "Drives"))
        s.wait_text("CAMARA2")
        expect(not any(c.startswith("mount") for c in e.calls()), e.calls())
        s.click_text("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        expect(e.calls()[-1] == "open rw flags=128 " + intr, e.calls())
        opens = len([c for c in e.calls() if c.startswith("open")])
        s.click_text(tx("Reparar ahora", "Repair now"))
        s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
        s.wait_text(tx("Los más troceados", "Most fragmented"))
        expect(len([c for c in e.calls() if c.startswith("open")]) == opens, e.calls())  # still held
        s.click_text(tx("Unidades", "Drives"))
        s.wait_text("CAMARA2")
        expect("mount " + intr in e.calls(), e.calls())  # repaired: mounted again on Back
        s.click_text("CAMARA2")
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
        s.click_text("FOTOS")
        s.wait_text(tx("Hay que repararla", "It needs repairing"))
        s.wait_text(tx("el sistema la marcó como correcta", "system then marked it as fine"))
        shot(s, args.out, "06c-recuperar-limpia" + suffix)
        s.click_text(tx("Reparar ahora", "Repair now"))
        s.wait_text(tx("Unidad reparada", "Drive repaired"), 120)
        shot(s, args.out, "06d-reparada" + suffix)
        e.stop_app(s)

        # ---- a drive without moving parts (the engine is told so: testing only)
        e.env["XFDEFRAG_MEDIA"] = "solid"
        e.udisks([{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}])
        s = e.app()
        s.wait_text("SD_CAMARA")
        s.click_text("SD_CAMARA")
        s.wait_text(NO_MOVING_PARTS[es])
        shot(s, args.out, "02c-analisis-sin-piezas-moviles" + suffix)
        e.stop_app(s)
        del e.env["XFDEFRAG_MEDIA"]

        # ---- FAT16: listed with the reason, and since v1.6 it can be chosen
        # to format it: the analysis says why it cannot read it and offers to
        old = e.loop("old.img")
        e.udisks([{"device": old, "removable": True}])
        s = e.app()
        s.wait_text(tx("solo se puede formatear", "can only be formatted"))
        shot(s, args.out, "01c-unidades-fat16" + suffix)
        s.js("document.querySelector('main ul button').click()")
        s.wait_text(tx("solo admite FAT32 y exFAT", "only supports FAT32 and exFAT"))
        expect(e.calls() == ["open rw flags=128 " + old], e.calls())
        s.click_text(tx("Formatear…", "Format…"))
        s.wait_text(tx("Sistema de archivos", "File system"))
        s.wait("return [...document.querySelectorAll('[role=radio]')].some(b => b.getAttribute('aria-checked') === 'true')")
        expect(s.js("return document.querySelector('[role=radio][aria-checked=true]').textContent.includes('exFAT')"),
               "exFAT is not the file system offered for a FAT16 drive")
        expect(s.js("return document.body.innerText.includes('64 KB')"), "64 KB is not the size offered")
        s.js("const i=document.getElementById('fmt-label');i.value='Nueva';i.dispatchEvent(new Event('input',{bubbles:true}))")
        shot(s, args.out, "08-formatear" + suffix)
        # the cluster sizes: FAT32 has none above 64 KB
        s.js("document.querySelector('[data-slot=select-trigger]').click()")
        s.wait_text("1 MB")
        shot(s, args.out, "08b-formatear-clusteres" + suffix)
        s.js("document.dispatchEvent(new KeyboardEvent('keydown',{key:'Escape',bubbles:true}))")
        time.sleep(0.5)
        s.click_text(tx("Formatear…", "Format…"))
        s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
        # the destructive button does not have the focus
        expect(not s.js("const a=document.activeElement;return a.tagName==='BUTTON'&&a.textContent.includes(arguments[0])", tx("Borrar y formatear", "Erase and format")),
               "the erase button has the focus")
        shot(s, args.out, "08c-formatear-confirmar" + suffix)
        s.click_text(tx("Borrar y formatear", "Erase and format"))
        s.wait_text(tx("Unidad formateada", "Drive formatted"), 120)
        s.wait_text("Nueva")
        expect(e.calls() == ["open rw flags=128 " + old], e.calls())  # opened once
        shot(s, args.out, "08d-formateada" + suffix)
        s.click_text(tx("Unidades", "Drives"))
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
        s.wait_text(tx("No hay ninguna unidad", "No FAT or exFAT drive"))
        shot(s, args.out, "01b-unidades-vacio" + suffix, 2)
        # plugged in, then pulled out, with nobody touching the window (the
        # stand-in is another process each time: udisks2 restarted, too)
        plugged = [{"device": sd, "removable": True, "mounted_at": "/media/usuario/SD_CAMARA"}]
        e.udisks(plugged)
        s.wait_text("SD_CAMARA", 10)
        # a look finds nothing new: the row is the same, not drawn again
        s.js("window.row = document.querySelector('main ul li')")
        time.sleep(4)
        expect(s.js("return window.row.isConnected"), "the list is drawn again at every look")
        s.js("document.querySelector('main ul button').focus()")
        e.udisks([])
        s.wait_text(tx("No hay ninguna unidad", "No FAT or exFAT drive"), 10)
        # Tab and screen readers carry on from the heading, not from nowhere
        s.wait("return document.activeElement.tagName === 'H1'", 5)
        e.stop_app(s)
        print("udisks calls ok; screenshots in", args.out)
    except Exception:
        if CURRENT.get("s"):
            try:
                CURRENT["s"].screenshot(os.path.join(args.out, "FAILED.png"))
                subprocess.run(["import", "-window", "root", os.path.join(args.out, "FAILED-screen.png")], env=e.env)
                print(CURRENT["s"].js("return document.body.innerText"))
            except Exception:
                pass
        raise
    finally:
        e.teardown()


if __name__ == "__main__":
    main()
