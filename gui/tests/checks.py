#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Checks what shots.py does not cover: the keyboard alone, the smallest window,
the scales of the screen, odd names, a drive that is unplugged and plugged in
again, closing the window at every moment, being killed halfway, and changing
the desktop's settings while the app runs. It has the same requirements as
shots.py, plus mtools, dosfstools and ntfs-3g, and creates its own drives.

    checks.py APP OUT [CHECK...] [--lang es|en] [--theme light|dark]

Without CHECK, it runs all of them. CI uses `short`, which takes a couple of
minutes and goes all the way from the list to a formatted drive.
"""
import argparse
import contextlib
import hashlib
import inspect
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path[:0] = [HERE, os.path.join(HERE, "..", "..", "tests")]
import a11y  # noqa: E402
import fsinspect  # noqa: E402
import ntfs as ntfs_files  # noqa: E402
import shots  # noqa: E402
from shots import close_window, copy_now, expect, focus, percent  # noqa: E402

MKIMG = os.path.join(HERE, "..", "..", "rust", "eq", "mkimg.py")


class Run(shots.Env):
    def __init__(self, args):
        super().__init__(args)
        self.es = args.lang == "es"
        self.setup()

    def tx(self, es, en):
        return es if self.es else en

    def drive(self, name, *made, **cfg):
        """A drive on an image made with mkimg.py (FS SIZE_MB SPC SEED FILL);
        without that, on an image that already exists. Returns its udisks2 entry."""
        img = os.path.join(self.args.images, name)
        if made and not os.path.exists(img):
            subprocess.run([sys.executable, MKIMG, img, *map(str, made)], check=True)
        dev = self.loop(name)
        return {"device": dev, "removable": True, "mounted_at": "/media/usuario/TESTVOL", **cfg}

    def img(self, name):
        return os.path.join(self.tmp, name)

    def shot(self, s, name, settle=1):
        shots.shot(s, self.args.out, name, settle)

    # ---- the path through the screens
    def choose(self, s, name="TESTVOL"):
        s.wait(lambda: s.find(name), 20, name)
        s.click(name)
        self.analyzed(s)

    def analyzed(self, s):
        s.wait(lambda: s.find(self.tx("Copiar archivos en una pieza", "Copy files in one piece")), 60, "the analysis")  # an empty drive has no «Desfragmentar…»

    def defragment(self, s, gather=False):
        if gather:
            s.click(self.tx("Agrupar también", "Also gather"), "checkbox")
        s.click(self.tx("Desfragmentar…", "Defragment…"))
        go = self.tx("Desfragmentar ahora", "Defragment now")
        s.wait(lambda: s.find(go), 60, go)
        s.click(go)

    def slow(self, on=True):
        slower = self.env["XFDEFRAG_SLOW_FILE"]
        if on:
            open(slower, "w").close()
        elif os.path.exists(slower):
            os.remove(slower)

    def mounted_again(self, dev):
        for _ in range(300):
            if not self.awake() and self.calls()[-1:] == ["mount " + dev]:
                return
            time.sleep(0.1)
        raise AssertionError("not mounted again: %s, awake: %s" % (self.calls(), self.awake()))


def contents(img):
    fs = fsinspect.FS(img)
    return {p: hashlib.sha256(fs.data(cl)[:size]).hexdigest() for p, folder, size, cl, _ in fs.files() if not folder}


def in_pieces(img):
    return sum(1 for f in fsinspect.FS(img).files() if not f[1] and len(fsinspect.extents(f[3])) > 1)


def fsck(img):
    subprocess.run(["sync"], check=True)
    tool = "fsck.exfat" if fsinspect.FS(img).kind == "exfat" else "fsck.vfat"
    r = subprocess.run([tool, "-n", img], capture_output=True, text=True)
    expect(r.returncode == 0, "%s: %s%s" % (img, r.stdout, r.stderr))


def whole(img, before):
    """Checks that the drive is sound and every file is unchanged."""
    fsck(img)
    now = contents(img)
    expect(now == before, "%s changed: %s" % (img, sorted(k for k in now.keys() | before.keys() if now.get(k) != before.get(k))))


# ---- the checks ------------------------------------------------------------

def short(e):
    """From the list to a formatted drive: analyze, defragment, stop, carry on, copy, format."""
    tx = e.tx
    d = e.drive("usb.img", "exfat", 32, 8, 3, 0.5)
    img, before = e.img("usb.img"), None
    before = contents(img)
    expect(in_pieces(img) > 5, "the drive is not in pieces")
    e.udisks([d])
    s = e.app()
    e.choose(s)
    e.shot(s, "short-1-analysis")
    e.defragment(s)
    s.wait(lambda: percent(s) >= 20, 120)
    e.slow()
    s.click(tx("Detener", "Stop"))
    s.wait_text(tx("Deteniendo", "Stopping"))
    s.wait_text(tx("Espera para detener de forma segura", "Wait to stop safely"), 5)
    s.wait(lambda: s.find(tx("Detener ya", "Stop now")), 5)
    e.shot(s, "short-2-stopping", 0.2)
    e.slow(False)
    s.wait_text(tx("Detenido antes de terminar", "Stopped before finishing"))
    whole(img, before)
    s.click(tx("Seguir desfragmentando", "Carry on defragmenting"))
    go = tx("Desfragmentar ahora", "Defragment now")
    s.wait(lambda: s.find(go))
    s.click(go)
    s.wait_text(tx("Ningún archivo en piezas", "No files in pieces"), 180)
    e.shot(s, "short-3-result")
    whole(img, before)
    expect(in_pieces(img) == 0, "%d files are still in pieces" % in_pieces(img))
    src = os.path.join(e.tmp, "copy me.bin")
    with open(src, "wb") as f:
        f.write(os.urandom(200_001))
    s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    e.pick(src)
    s.click(tx("Elegir archivos", "Choose files"))
    copy_now(s, tx)
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"))
    whole(img, {**before, "/copy me.bin": hashlib.sha256(open(src, "rb").read()).hexdigest()})
    s.click(tx("Unidades", "Drives"))
    e.mounted_again(d["device"])
    e.choose(s)
    s.click(tx("Formatear…", "Format…"))
    s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
    s.click(tx("Formatear…", "Format…"))
    erase = tx("Borrar y formatear", "Erase and format")
    s.wait(lambda: s.find(erase))
    s.click(erase)
    s.wait_text(tx("Unidad formateada", "Drive formatted"))
    e.stop_app(s)
    whole(img, {})
    expect(e.calls()[-1] == "mount " + d["device"], e.calls())


def fat32(e):
    """The whole path with FAT32, also gathering the free space."""
    d = e.drive("fat32.img", "fat32", 64, 1, 5, 0.4)
    img = e.img("fat32.img")
    before = contents(img)
    e.udisks([d])
    s = e.app()
    e.choose(s)
    e.defragment(s, gather=True)
    s.wait_text(e.tx("La unidad se vuelve a montar cuando vuelvas", "The drive is mounted again when you go back"), 400)
    e.shot(s, "fat32-result")
    e.stop_app(s)
    whole(img, before)
    expect(in_pieces(img) == 0, "%d files are still in pieces" % in_pieces(img))


def ntfs(e):
    """An NTFS drive: defragmented, no files copied onto it, and formatted as NTFS."""
    tx = e.tx
    made = os.path.join(e.args.images, "ntfs.img")

    @contextlib.contextmanager
    def files(img, *options):
        """Mounts it with ntfs-3g for the length of a `with`."""
        with tempfile.TemporaryDirectory() as m:
            subprocess.run(["ntfs-3g", *options, img, m], check=True)
            try:
                yield m
            finally:
                subprocess.run(["umount", m], check=True)

    if not os.path.exists(made):
        with open(made, "wb") as f:
            f.truncate(96 << 20)
        subprocess.run(["mkntfs", "-F", "-Q", "-L", "TESTVOL", made], check=True, capture_output=True)
        with files(made) as m:
            ntfs_files.fill(m, 200, 6)
    def choose():
        s.wait(lambda: s.find("TESTVOL"), 20)
        s.click("TESTVOL")
        s.wait_text(tx("se copian con el sistema", "files are copied with the system"))

    d = e.drive("ntfs.img")
    img = e.img("ntfs.img")
    with files(img, "-o", "ro") as m:
        before = ntfs_files.sums(m)
    e.udisks([d])
    s = e.app()
    choose()
    expect(not s.find(tx("Copiar archivos en una pieza", "Copy files in one piece")), "it offers to copy files")
    e.shot(s, "ntfs-1-analysis")
    e.defragment(s, gather=True)
    s.wait_text(tx("Ningún archivo en piezas", "No files in pieces"), 180)
    e.shot(s, "ntfs-2-result")
    subprocess.run(["sync"], check=True)
    with files(img, "-o", "ro") as m:
        expect(ntfs_files.compare(before, ntfs_files.sums(m)), "the files changed")
    s.click(tx("Unidades", "Drives"))
    e.mounted_again(d["device"])
    choose()
    s.click(tx("Formatear…", "Format…"))
    s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
    expect(s.find("NTFS", "radio").has(a11y.CHECKED), "NTFS is not the one proposed for an NTFS drive")
    name = "Un nombre de más de 11 letras"
    s.fill(s.all("entry")[0], name)
    e.shot(s, "ntfs-3-format")
    s.click(tx("Formatear…", "Format…"))
    erase = tx("Borrar y formatear", "Erase and format")
    s.wait(lambda: s.find(erase))
    s.click(erase)
    s.wait_text(tx("Unidad formateada", "Drive formatted"))
    e.shot(s, "ntfs-4-formatted")
    e.stop_app(s)
    subprocess.run(["sync"], check=True)
    with files(img, "-o", "ro") as m:
        expect(ntfs_files.sums(m) == {}, "it is not empty")
    label = subprocess.run(["blkid", "-p", "-o", "value", "-s", "LABEL", img], capture_output=True, text=True).stdout.strip()
    expect(label == name, "its name is %r" % label)


def keyboard(e):
    """From the list to the result, a copy and a format, with the keyboard only."""
    tx = e.tx
    d = e.drive("usb.img", "exfat", 32, 8, 3, 0.5)
    e.udisks([d])
    s = e.app()
    s.wait_text("TESTVOL")

    def tab(key="Tab"):
        """The app may be busy drawing, and a fixed wait would read the focus before the key arrives."""
        was = s.focused()
        s.key(key)
        s.wait(lambda: s.focused() and s.focused().path != (was and was.path), 5, "%s does not leave %r" % (key, was))

    def reach(name, key="Tab"):
        """Presses Tab until `name` has the focus. Returns the controls it went through."""
        seen = []
        for _ in range(40):
            f = s.focused()
            if f and f.role != "window" and f.role != "text" and name in f.name + f.desc:
                return f
            seen.append(f)
            tab(key)
        raise AssertionError("the keyboard does not reach %r: %s" % (name, seen))

    # once around, going through every enabled control and nothing else
    names = [n.name for n in s.nodes() if n.role in ("button", "checkbox", "switch", "combobox", "entry") and n.has(a11y.ENABLED)]
    seen = []
    for _ in range(2 * len(names) + 4):
        tab()
        seen.append(focus(s))
    expect(not set(names) - set(seen), "without the keyboard: %s; went through %s" % (set(names) - set(seen), seen))
    reach("TESTVOL")
    e.shot(s, "keyboard-1-list", 0.5)
    s.key("shift+Tab")
    time.sleep(0.2)
    expect("TESTVOL" not in (focus(s) or ""), "Shift+Tab does not go back")
    reach("TESTVOL")
    s.key("Return")
    e.analyzed(s)
    s.wait(lambda: tx("archivos en piezas", "files in pieces") in (focus(s) or ""), 5, "the heading has the keyboard: %s" % s.focused())
    reach(tx("Agrupar también", "Also gather"))
    s.key("space")
    s.wait(lambda: s.all("checkbox")[0].has(a11y.CHECKED), 5, "the space bar ticks the box")
    s.key("space")
    reach(tx("Desfragmentar…", "Defragment…"))
    e.shot(s, "keyboard-2-analysis", 0.5)
    s.key("space")
    go = tx("Desfragmentar ahora", "Defragment now")
    s.wait(lambda: s.find(go))
    reach(go)
    time.sleep(0.6)  # as in copy_now, its first half second takes no key either
    s.key("Return")
    s.wait(lambda: percent(s) >= 5)
    e.slow()
    reach(tx("Detener", "Stop"))
    s.key("Return")
    s.wait_text(tx("Deteniendo", "Stopping"))
    e.slow(False)
    s.wait_text(tx("Detenido antes de terminar", "Stopped before finishing"))
    reach(tx("Unidades", "Drives"))
    s.key("Return")
    s.wait_text("TESTVOL")
    reach("TESTVOL")
    time.sleep(0.5)  # the same
    s.key("Return")
    e.analyzed(s)
    # copy: choose the file, the folder with the arrows and the gap with its
    # buttons
    src = os.path.join(e.tmp, "k.bin")
    with open(src, "wb") as f:
        f.write(os.urandom(20_000))
    e.pick(src)
    reach(tx("Copiar archivos", "Copy files"))
    s.key("Return")
    s.wait_text(tx("Carpeta de destino", "Destination folder"))
    reach(tx("Elegir archivos", "Choose files"))
    s.key("Return")
    s.wait_text("k.bin")
    reach(tx("Hueco siguiente", "Next gap") if s.find(tx("Hueco siguiente", "Next gap")) else tx("Hueco anterior", "Previous gap"))
    s.key("Return")
    s.wait_text(tx("Volver al más pequeño", "Back to the smallest"), 5)
    folder = s.all("combobox")[0]
    reach(folder.name)
    s.key("Return")
    s.wait_text("/DEEP/a", 5)
    # a screen reader is told about each option highlighted with an arrow or
    # with its letter
    lit = lambda name: s.wait(lambda: s.focused() and (s.focused().role, s.focused().name) == ("item", name), 5, "%s has the focus: %s" % (name, s.focused()))
    s.key("Down")
    lit("/DEEP")
    s.key("m")
    lit("/music")
    s.key("Home")
    lit(tx("/ (carpeta principal)", "/ (top folder)"))
    s.key("Down", "Return")
    s.wait(lambda: "/DEEP/a" not in s.text() and "/D" in str(s.under(s.all("combobox")[0])), 5, "the arrows choose a folder: %s" % s.nodes())
    e.shot(s, "keyboard-3-copy", 0.5)
    copy = tx("Copiar en una pieza", "Copy in one piece")
    reach(copy)
    s.key("Return")
    s.wait_text(tx("Copiado en una pieza", "Copied in one piece"))
    reach(tx("Analizar otra vez", "Analyze again"))
    s.key("Return")
    time.sleep(0.5)
    e.analyzed(s)
    # format: choose the file system and the size with the arrows, and close the
    # question with Escape
    reach(tx("Formatear…", "Format…"))
    s.key("Return")
    s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
    reach(s.all("combobox")[0].name)
    s.key("Return")
    s.wait(lambda: any(n.name == "1 MB" for n in s.nodes()), 5)
    s.key("Escape")
    s.wait(lambda: not any(n.name == "1 MB" for n in s.nodes()), 5, "Escape closes the list")
    s.key("Tab")
    s.wait(lambda: s.focused() and s.focused().role == "entry", 5, "the name has the keyboard: %s" % s.focused())
    s.key("ctrl+a", "T", "e", "c", "l", "a")
    s.wait(lambda: s.read(s.all("entry")[0]) == "Tecla", 5, "the name can be written")
    reach(tx("Formatear…", "Format…"))
    s.key("Return")
    s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
    s.wait(lambda: focus(s) == tx("Cancelar", "Cancel"), 5, "Cancel has the keyboard: %s" % s.focused())
    # the keyboard does not leave the question
    seen = []
    for _ in range(5):
        tab()
        seen.append(focus(s))
    keep, erase = tx("Cancelar", "Cancel"), tx("Borrar y formatear", "Erase and format")
    expect(seen == [erase, keep, erase, keep, erase], "the keyboard leaves the question: %s" % seen)
    s.key("Escape")
    s.wait(lambda: tx("¿Borrar todo", "Erase everything") not in s.text(), 5, "Escape closes the question")
    reach(tx("Formatear…", "Format…"))
    time.sleep(0.5)  # any sooner, it is the second half of a double click (view.rs, double)
    s.key("Return")
    s.wait_text(tx("¿Borrar todo lo que hay en", "Erase everything on"))
    time.sleep(0.3)
    reach(tx("Borrar y formatear", "Erase and format"))
    s.key("Return")
    s.wait_text(tx("Unidad formateada", "Drive formatted"))
    s.wait_text("Tecla")
    # and the licences
    reach(tx("Unidades", "Drives"))
    s.key("Return")
    s.wait_text(tx("Elige una unidad", "Choose a drive"))
    reach(tx("Licencias", "Licenses"))
    s.key("Return")
    s.wait_text(tx("Licencias de terceros", "Third-party licenses"), 10)
    s.key("Escape")
    s.wait(lambda: tx("Licencias de terceros", "Third-party licenses") not in s.text(), 5, "Escape closes the licences")
    s.wait(lambda: focus(s) == tx("Licencias", "Licenses"), 5, "the keyboard goes back to the button: %s" % s.focused())
    e.stop_app(s)


def tour(e, s, tag, size=None):
    """Takes a picture of every screen with a drive and checks that all the controls are inside the window."""
    tx = e.tx

    def look(name):
        time.sleep(1)
        e.shot(s, "%s-%s" % (tag, name), 0)
        w, h = [int(v) for v in s.xdotool("getwindowgeometry", "--shell", s.id)[3:5] for v in [v.split("=")[1]]]
        if size:
            expect((w, h) == size, "the window is %dx%d, not %dx%d" % (w, h, *size))
        for n in s.nodes():
            if n.role in ("button", "checkbox", "combobox", "entry", "radio", "heading"):
                x, y, bw, bh = s.box(n)
                expect(x >= 0 and x + bw <= w and bw > 0 and bh > 0, "%s: %r is out of the window: %s in %dx%d" % (name, n, (x, y, bw, bh), w, h))

    s.wait_text("TESTVOL")
    look("1-list")
    s.click(tx("Licencias", "Licenses"))
    s.wait_text(tx("Licencias de terceros", "Third-party licenses"), 10)
    look("2-licences")
    s.click(tx("Cerrar", "Close"))
    e.choose(s)
    look("3-analysis")
    s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    src = os.path.join(e.tmp, "un nombre bastante largo para la cola de copias.bin")
    with open(src, "wb") as f:
        f.write(os.urandom(200_000))
    e.pick(src)
    s.click(tx("Elegir archivos", "Choose files"))
    s.wait_text("un nombre bastante")
    look("4-copy")
    s.act(s.all("combobox")[0])
    look("5-copy-folders")
    s.key("Escape")
    s.click(tx("Análisis", "Analysis"))
    e.analyzed(s)
    s.click(tx("Formatear…", "Format…"))
    s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
    look("6-format")
    s.act(s.all("combobox")[0])
    look("7-format-sizes")
    s.key("Escape")
    s.click(tx("Análisis", "Analysis"))
    e.analyzed(s)
    s.click(tx("Agrupar también", "Also gather"), "checkbox")
    s.click(tx("Desfragmentar…", "Defragment…"))
    go = tx("Desfragmentar ahora", "Defragment now")
    s.wait(lambda: s.find(go))
    look("8-plan")
    s.click(go)
    s.wait(lambda: percent(s) >= 10)
    look("9-progress")
    close_window(e, s)
    s.wait_text(tx("¿Detener y cerrar?", "Stop and close?"))
    look("A-close")
    s.click(tx("Seguir", "Keep going"))
    s.wait(lambda: s.find(tx("Detener", "Stop")), 5)
    s.click(tx("Detener", "Stop"))
    s.wait_text(tx("Detenido antes de terminar", "Stopped before finishing"))
    look("B-stopped")
    e.stop_app(s)


def mouse(e):
    """Every kind of control responds to the first mouse click, on its mark and on its text."""
    tx = e.tx
    e.udisks([e.drive("big.img", "exfat", 128, 16, 7, 0.55)])
    s = e.app()
    s.wait_text("TESTVOL")

    def toggles(name, role):
        def on():
            n = s.wait(lambda: s.find(name, role), 3)
            return n.has(a11y.CHECKED) or n.has(a11y.PRESSED)  # a switch is «pressed»
        time.sleep(0.5)  # what is above it has made room
        for dx in (10, None):  # the mark, the text
            was = on()
            s.press(name, role, dx)
            s.wait(lambda: on() != was, 3, "%s: the first click at %s does nothing" % (name, dx or "the middle"))
            s.key("Tab")  # the next one starts without the keyboard focus, like the first
            time.sleep(0.3)

    toggles(tx("discos no extraíbles", "non-removable disks"), "switch")
    s.press(tx("Licencias", "Licenses"))
    s.wait_text(tx("Licencias de terceros", "Third-party licenses"), 5)
    s.press(tx("Cerrar", "Close"))
    s.wait(lambda: tx("Licencias de terceros", "Third-party licenses") not in s.text(), 5)
    s.press("TESTVOL", dx=10)
    e.analyzed(s)
    toggles(tx("Agrupar también", "Also gather"), "checkbox")
    s.press(tx("Ver todos", "Show all"))  # the few from before all fit, so nothing would scroll
    time.sleep(1)
    row = lambda: s.box(next(n for n in s.nodes() if n.name.startswith("/") and tx(" piezas, ", " pieces, ") in n.name))
    x, y, w, h = was = row()
    s.mouse(x + w / 2, y + h / 2, "click", "1")
    s.key("Down")
    s.wait(lambda: row() != was, 3, "after a click on the list the arrows scroll it")
    s.press(tx("Formatear…", "Format…"))
    s.wait(lambda: s.all("radio"), 5)
    for fs in ("FAT32", "exFAT"):
        s.press(fs, "radio", 10)
        s.wait(lambda: s.find(fs, "radio").has(a11y.CHECKED), 3, "%s: the first click does nothing" % fs)
    s.press("", "combobox")
    s.wait(lambda: s.find("8 KB", "item"), 3)
    s.press("8 KB", "item")
    s.wait(lambda: s.all("combobox", ": 8 KB"), 3)
    s.press("", "entry")
    s.key("ctrl+a", "h", "o", "l", "a")
    s.wait(lambda: s.read(s.all("entry")[0]).lower() == "hola", 3)
    s.press(tx("Análisis", "Analysis"))
    e.analyzed(s)
    s.press(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    src = os.path.join(e.tmp, "s.bin")
    open(src, "wb").write(os.urandom(5000))
    e.pick(src)
    s.press(tx("Elegir archivos", "Choose files"))
    s.wait_text("s.bin")
    toggles(tx("Reemplazar", "Replace"), "checkbox")
    s.press(tx("Hueco siguiente", "Next gap"))
    s.wait_text(tx("Volver al más pequeño", "Back to the smallest"), 3)
    s.press(tx("Volver al más pequeño", "Back to the smallest"))
    s.wait(lambda: not s.find(tx("Volver al más pequeño", "Back to the smallest")), 3)
    s.press(tx("Quitar", "Remove"))
    s.wait(lambda: "s.bin" not in s.text(), 3)
    e.stop_app(s)


def smallest(e):
    """Everything fits in the smallest window, 880 x 600."""
    e.udisks([e.drive("usb.img", "exfat", 32, 8, 3, 0.5)])
    s = e.app()
    s.wait_text("TESTVOL")
    # there is no window manager here to refuse a smaller size, so this checks
    # the minimum the window requests
    hints = subprocess.run(["xprop", "-id", s.id, "WM_NORMAL_HINTS"], env=e.env, capture_output=True, text=True).stdout
    expect("minimum size: 1760 by 1200" in hints, hints)
    s.xdotool("windowsize", s.id, "1760", "1200")
    time.sleep(0.5)
    tour(e, s, "smallest", (1760, 1200))


def scale(e, factor):
    e.env["SLINT_SCALE_FACTOR"] = factor
    e.udisks([e.drive("usb.img", "exfat", 32, 8, 3, 0.5)])
    tour(e, e.app(), "scale-" + factor, (round(1040 * float(factor)), round(680 * float(factor))))


def scale_1(e):
    """The window at 1x."""
    scale(e, "1")


def scale_1_5(e):
    """The window at 1.5x."""
    scale(e, "1.5")


def odd_names(e):
    """Long names, accents, Chinese, Arabic, emoji: on the drive, its folders and its files."""
    tx = e.tx
    img = os.path.join(e.args.images, "odd.img")
    subprocess.run([sys.executable, os.path.join(HERE, "odd_names.py"), img], check=True)
    d = e.drive("odd.img", mounted_at="/media/usuario/" + "Una carpeta con un nombre larguísimo/" * 3 + "写真🎮")
    before = contents(e.img("odd.img"))
    e.udisks([d])
    s = e.app()
    s.wait_text("Cañón 写真🎮")
    e.shot(s, "odd-1-list")
    e.choose(s, "Cañón 写真🎮")
    more = tx("Ver todos", "Show all")
    if s.find(more):  # in a tall window they all fit
        s.click(more)
    names, seen = {"写真のバックアップ_2024年12月_家族旅行.img", "🎮 Partidas guardadas 💾🕹️.bin", "W" * 120 + ".bin"}, set()
    time.sleep(0.5)
    for i, _ in enumerate(s.down(next(n for n in s.nodes() if re.search(r", \d+ (piezas|pieces), ", n.name)))):
        seen |= {name for name in names if any("/" + name + ", " in n.name for n in s.nodes())}  # a row: path, pieces, size
        if i % 6 == 0:
            e.shot(s, "odd-2-analysis-%d" % (i // 6), 0)
    expect(not names - seen, "not in the list: %s" % (names - seen))
    s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
    folder = os.path.join(e.tmp, "carpeta ñ 写真 🎮", "otra carpeta con un nombre muy largo para que no quepa")
    os.makedirs(folder)
    names = ["Ñandú «copia» 写真🎮 con un nombre largo que no cabe en la cola.iso", "ok 1.bin"]
    for n in names:
        with open(os.path.join(folder, n), "wb") as f:
            f.write(os.urandom(90_000))
    with open(os.path.join(folder, "malo?.bin"), "wb") as f:  # not a valid name in exFAT
        f.write(b"x" * 5000)
    e.pick(*(os.path.join(folder, n) for n in names + ["malo?.bin"]))
    s.click(tx("Elegir archivos", "Choose files"))
    s.wait_text(names[0])
    e.shot(s, "odd-6-queue")
    # this is reported before copying, and only that file has to be removed
    expect(not s.find(tx("Copiar en una pieza", "Copy in one piece")), "it lets copy a name that is not valid")
    s.click("malo?.bin")
    copy_now(s, tx)
    s.wait_text(tx("Copiados 2 de 2", "Copied 2 of 2"), 60)
    e.shot(s, "odd-7-copied")
    s.click(tx("Analizar otra vez", "Analyze again"))
    time.sleep(0.5)
    e.analyzed(s)
    e.defragment(s)
    s.wait_text(tx("Ningún archivo en piezas", "No files in pieces"), 120)
    e.stop_app(s)
    whole(e.img("odd.img"), {**before, **{"/" + n: hashlib.sha256(open(os.path.join(folder, n), "rb").read()).hexdigest() for n in names}})


def unplugged(e):
    """The drive is unplugged while its analysis is on screen and while it is being worked on, and then it comes back."""
    tx = e.tx
    d = e.drive("usb.img", "exfat", 32, 8, 3, 0.5)
    img = e.img("usb.img")
    before = contents(img)
    e.udisks([d])
    s = e.app()
    e.choose(s)
    # the drive is gone and nothing answers any more (the image is empty under
    # the loop device)
    kept = img + ".kept"
    os.rename(img, kept)
    shutil.copy(kept, img + ".whole")
    os.truncate(kept, 0)
    subprocess.run(["blockdev", "--flushbufs", d["device"]])
    e.udisks([])
    s.click(tx("Analizar otra vez", "Analyze again"))
    s.wait_text(tx("No se pudo leer la unidad", "The drive could not be read"), 30)
    e.shot(s, "unplugged-1-gone")
    s.click(tx("Unidades", "Drives"))
    s.wait_text(tx("No hay ninguna unidad", "No FAT, exFAT or NTFS drive"), 15)
    e.shot(s, "unplugged-2-list")
    # the drive is back
    with open(img + ".whole", "rb") as a, open(kept, "r+b") as b:
        shutil.copyfileobj(a, b)
    os.rename(kept, img)
    subprocess.run(["losetup", "-c", d["device"]], check=True)
    subprocess.run(["blockdev", "--flushbufs", d["device"]])
    e.udisks([d])
    e.choose(s)
    # halfway through the work, every write fails
    e.defragment(s)
    s.wait(lambda: percent(s) >= 20)
    open(e.env["XFDEFRAG_FAIL_FILE"], "w").close()
    s.wait_text(tx("Hay que repararla", "It needs repairing"), 60)
    e.shot(s, "unplugged-3-cut")
    s.click(tx("Unidades", "Drives"))
    os.remove(e.env["XFDEFRAG_FAIL_FILE"])
    expect(not any(c.startswith("mount") for c in e.calls()), "mounted with a move half-done: %s" % e.calls())
    s.wait(lambda: s.find("TESTVOL"))
    s.click("TESTVOL")
    s.wait_text(tx("Hay que repararla", "It needs repairing"))
    s.click(tx("Reparar ahora", "Repair now"))
    s.wait_text(tx("Unidad reparada", "Drive repaired"))
    e.stop_app(s)
    whole(img, before)


def without_udisks(e):
    """The system does not mount the drive again. Then udisks2 is missing, and later it is available."""
    tx = e.tx
    d = e.drive("usb.img", "exfat", 32, 8, 3, 0.5)
    e.udisks([{**d, "stuck": True}])
    s = e.app()
    e.choose(s)
    s.click(tx("Unidades", "Drives"))
    s.wait_text(tx("No se pudo volver a montar TESTVOL", "Couldn’t mount TESTVOL again"), 20)
    e.shot(s, "udisks-1-not-mounted")
    said = lambda: [s.read(n) for n in s.all("entry")]
    expect(not said(), "the details show without asking for them: %s" % said())
    s.press(tx("Detalles", "Details"))
    s.wait(lambda: "bad superblock" in " ".join(said()), 5, "what the system said: %s" % said())
    e.shot(s, "udisks-2-details")
    e.fake.terminate()
    e.fake.wait()
    s.wait_text(tx("No se pueden buscar", "Can’t look for"), 20)
    e.shot(s, "udisks-3-missing")
    e.fake = None
    e.udisks([d])
    s.wait(lambda: s.find("TESTVOL"), 20, "the drive shows once udisks2 is back")
    e.stop_app(s)


def closing(e):
    """Closes the window at every moment, with and without work in progress."""
    tx = e.tx
    d = e.drive("big.img", "exfat", 128, 16, 7, 0.55)
    img = e.img("big.img")
    before = contents(img)
    e.udisks([d])
    dev = d["device"]
    src = os.path.join(e.tmp, "c.bin")
    with open(src, "wb") as f:
        f.write(os.urandom(110_000_000))  # some 4 MB per write, so it takes a while

    def fresh():
        open(e.log, "w").close()
        s = e.app()
        s.wait(lambda: s.find("TESTVOL"), 20)
        return s

    def answer(s, title, go):
        s.wait_text(title, 10)
        s.wait(lambda: focus(s) == tx("Seguir", "Keep going"), 5, "the harmless button has the keyboard: %s" % s.focused())
        s.click(go)
        expect(s.proc.wait(60) == 0, "ended with %s" % s.proc.returncode)
        e.procs.remove(s.proc)

    stop = tx("¿Detener y cerrar?", "Stop and close?"), tx("Detener y cerrar", "Stop and close")
    finish = tx("¿Cerrar al terminar?", "Close when it finishes?"), tx("Terminar y cerrar", "Finish and close")

    def copying(s):
        s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
        e.pick(src)
        s.click(tx("Elegir archivos", "Choose files"))
        s.wait_text("c.bin")
        e.slow()
        copy_now(s, tx)
        s.wait(lambda: percent(s) >= 10)

    def working(s):
        e.defragment(s)
        s.wait(lambda: percent(s) >= 10)
        e.slow()

    # with nothing in progress: the list, the analysis, the plan, a queue and
    # the format
    for where in ("list", "analysis", "plan", "copy", "format"):
        s = fresh()
        if where != "list":
            e.choose(s)
        if where == "plan":
            s.click(tx("Desfragmentar…", "Defragment…"))
            s.wait(lambda: s.find(tx("Desfragmentar ahora", "Defragment now")))
        elif where == "copy":
            s.click(tx("Copiar archivos en una pieza", "Copy files in one piece"))
        elif where == "format":
            s.click(tx("Formatear…", "Format…"))
            s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
        e.stop_app(s)
        want = [] if where == "list" else ["unmount " + dev, "open rw flags=128 " + dev, "mount " + dev]
        expect(e.calls() == want, "%s: %s" % (where, e.calls()))
        whole(img, before)
        print("   closed at the", where)

    def stopped(name, work, after):
        s = fresh()
        e.choose(s)
        work(s)
        close_window(e, s)
        s.wait_text(stop[0], 10)
        # Escape means «keep going», so the work goes on
        s.key("Escape")
        s.wait(lambda: stop[0] not in s.text(), 5, "Escape closes the question")
        expect(e.awake() and percent(s) >= 10, "Escape stopped the work")
        close_window(e, s)
        e.shot(s, "closing-" + name, 0.6)
        s.wait_text(stop[0], 10)
        s.click(stop[1])
        time.sleep(0.3)
        close_window(e, s)  # again, while it stops, and nothing worse happens
        time.sleep(0.3)
        e.slow(False)
        expect(s.proc.wait(60) == 0, "ended with %s" % s.proc.returncode)
        e.procs.remove(s.proc)
        e.mounted_again(dev)
        whole(img, after)
        print("   closed while", name)

    stopped("defragmenting", working, before)

    # ended by force (a signal is not caught, as in 1.6.9), so the drive is left
    # half done and the repair fixes it
    for sig in (signal.SIGTERM, signal.SIGKILL):
        s = fresh()
        e.choose(s)
        working(s)
        s.proc.send_signal(sig)
        s.proc.wait(10)
        e.procs.remove(s.proc)
        e.slow(False)
        s = fresh()
        s.click("TESTVOL")
        s.wait_text(tx("Hay que repararla", "It needs repairing"), 60)
        if sig == signal.SIGTERM:
            s.click(tx("Reparar ahora", "Repair now"))
            s.wait_text(tx("Unidad reparada", "Drive repaired"))
            e.stop_app(s)
            whole(img, before)
        print("   ended by", sig.name)
    # closed at the repair screen. The drive is not mounted, because it is not
    # sound
    e.stop_app(s)
    expect(not any(c.startswith("mount") for c in e.calls()), "mounted with a move half-done: %s" % e.calls())
    # closed during the repair, which finishes first
    s = fresh()
    s.click("TESTVOL")
    s.wait_text(tx("Hay que repararla", "It needs repairing"), 60)
    e.slow()
    s.click(tx("Reparar ahora", "Repair now"))
    time.sleep(0.3)
    close_window(e, s)
    s.wait_text(finish[0], 5)
    s.click(finish[1])  # at once, because the question closes when the repair ends
    e.slow(False)
    expect(s.proc.wait(60) == 0, "ended with %s" % s.proc.returncode)
    e.procs.remove(s.proc)
    whole(img, before)
    print("   closed while repairing")

    # while formatting, which cannot be stopped, it finishes and then closes
    e.udisks([d])  # mounted, as when it is plugged in
    s = fresh()
    e.choose(s)
    s.click(tx("Formatear…", "Format…"))
    s.wait(lambda: any(n.has(a11y.CHECKED) for n in s.all("radio")))
    s.click(tx("Formatear…", "Format…"))
    erase = tx("Borrar y formatear", "Erase and format")
    s.wait(lambda: s.find(erase))
    e.slow()
    s.click(erase)
    s.wait_text(tx("ya no se puede recuperar", "can no longer be recovered"))
    close_window(e, s)
    s.wait_text(finish[0], 10)
    s.click(finish[1])
    s.wait_text(tx("Terminando…", "Finishing…"), 5)
    e.slow(False)
    expect(s.proc.wait(60) == 0, "ended with %s" % s.proc.returncode)
    e.procs.remove(s.proc)
    e.mounted_again(dev)
    whole(img, {})
    # on the empty drive, where it fits
    stopped("copying", copying, {})


def desktop(e):
    """Changes to dark, light and less motion while the app is open."""
    e.udisks([e.drive("usb.img", "exfat", 32, 8, 3, 0.5)])
    s = e.app()
    s.wait_text("TESTVOL")

    def corner():
        """How bright the window's background is, 0 to 255."""
        out = subprocess.run(["import", "-silent", "-window", s.id, "-crop", "4x4+8+8", "-resize", "1x1!", "-depth", "8", "gray:-"],
                             env=e.env, capture_output=True, check=True).stdout
        return out[0]
    for value, dark in ((1, True), (2, False), (1, True), (0, False)):
        e.desktop(*shots.APPEARANCE, value)
        s.wait(lambda: (corner() < 100) == dark, 3, "color-scheme %d: the background is at %d" % (value, corner()))
        e.shot(s, "desktop-%s-%d" % ("dark" if dark else "light", value), 0.5)
    e.stop_app(s)


def motion(e):
    """The animations run at the frame rate of the screen, nothing is painted at rest, and with less motion nothing moves."""
    tx = e.tx
    e.udisks([e.drive("moving.img", "exfat", 64, 8, 3, 0.5)])

    def rate(frames, ms=None):
        """Frames a second, and the longest wait between two."""
        t = [f[0] for f in frames if ms is None or f[0] - frames[0][0] <= ms]
        gaps = [b - a for a, b in zip(t, t[1:])]
        return (len(gaps) * 1000 / (t[-1] - t[0]), max(gaps)) if gaps else (0, 0)

    def after(what, seconds):
        """Everything painted from just before `what`."""
        threading.Timer(0.1, what).start()
        return s.frames(seconds)

    say = lambda name, f: print("   %-34s %4d frames, %5.1f/s, longest wait %3.0f ms, %4.1f%% of the window" % (
        name, len(f), *rate(f), 100 * sum(p for _, p in f) / max(len(f), 1) / (2080 * 1360)), flush=True)

    for less in (False, True):
        e.desktop("org.freedesktop.appearance", "reduced-motion", int(less))
        print("   less motion:" if less else "   full motion:")
        s = e.app()
        s.wait_text("TESTVOL")
        time.sleep(2)
        idle = s.frames(4)
        say("list, only «Scanning…» turns", idle)
        s.click("TESTVOL")
        e.analyzed(s)
        time.sleep(2)
        still = s.frames(3)
        say("analysis, at rest", still)
        come = after(lambda: s.click(tx("Copiar archivos en una pieza", "Copy files in one piece")), 2)
        say("a screen comes in", come)
        s.click(tx("Análisis", "Analysis"))
        time.sleep(1.5)
        e.defragment(s, gather=True)
        s.wait(lambda: percent(s) >= 5)
        work = s.frames(4)
        say("defragmenting", work)
        s.click(tx("Detener", "Stop"))
        done = tx("Detenido antes de terminar", "Stopped before finishing")
        s.wait_text(done)
        time.sleep(2)
        end = s.frames(2)
        say("result, at rest", end)
        # ended by force, to see the repair screen
        s.click(tx("Seguir desfragmentando", "Carry on defragmenting"))
        s.click(tx("Desfragmentar ahora", "Defragment now"))
        s.wait(lambda: percent(s) >= 5)
        s.proc.kill()
        s.proc.wait(10)
        e.procs.remove(s.proc)
        s = e.app()
        s.click("TESTVOL")
        s.wait_text(tx("Hay que repararla", "It needs repairing"), 60)
        time.sleep(2)
        half = s.frames(3)
        say("to repair, at rest", half)
        s.click(tx("Reparar ahora", "Repair now"))
        s.wait_text(tx("Unidad reparada", "Drive repaired"))
        e.stop_app(s)
        expect(not still and not end and not half, "it paints at rest: %d, %d and %d frames" % (len(still), len(end), len(half)))
        if less:
            expect(len(idle) <= 4, "«Scanning…» turns with less motion: %d frames" % len(idle))
            expect(come[-1][0] - come[0][0] < 100, "the screen comes in moving with less motion: %s" % come)
        else:
            # the icon is drawn at 25 steps per second
            for name, f, ms, least in (("Scanning", idle, None, 20), ("a screen", come, 400, 45), ("the map at work", work, None, 45)):
                expect(rate(f, ms)[0] >= least, "%s: %.0f frames a second" % (name, rate(f, ms)[0]))


def memory(e):
    """Memory does not grow with as many progress events as in two hours of work, one after another."""
    tx = e.tx
    e.env["XFDEFRAG_ALL_PROGRESS"] = "1"  # the engine's test hook, which sends all of them instead of four a second
    e.env["XFDEFRAG_SLOW_US"] = "3000"
    e.udisks([e.drive("long.img", "exfat", 512, 8, 9, 0.6)])
    s = e.app()
    e.choose(s)

    def used():
        """The memory private to the app, in MB."""
        lines = open("/proc/%d/smaps_rollup" % s.proc.pid).read().splitlines()[1:]
        return sum(int(v.split()[1]) for v in lines if v.startswith("Private")) / 1024
    e.defragment(s, gather=True)
    s.wait(lambda: percent(s) >= 1)
    time.sleep(10)
    shown, was, seen, took = 0, None, [], time.time()
    end = tx("La unidad se vuelve a montar cuando vuelvas", "The drive is mounted again when you go back")
    while shown < 4 * 7200:
        now = s.text()
        if end in now:
            break
        shown += len(s.frames(10))  # more events arrive than frames, so each frame uses a new one
        seen.append(used())
        if len(seen) % 6 == 1:
            print("   %4.0f s, %6d updates, %5.1f MB, %2d %%" % (time.time() - took, shown, seen[-1], percent(s)), flush=True)
    s.click(tx("Detener", "Stop")) if s.find(tx("Detener", "Stop")) else None
    s.wait_text(end, 60)
    expect(shown >= 4 * 7200, "the work ended after %d updates: a larger drive is needed" % shown)
    e.stop_app(s)
    first, last = seen[len(seen) // 10], max(seen[-len(seen) // 10:])
    expect(last < first + 5, "from %.1f MB to %.1f MB" % (first, last))


CHECKS = [f for n, f in list(globals().items()) if inspect.isfunction(f) and f.__module__ == __name__
          and list(inspect.signature(f).parameters) == ["e"]]


def main():
    ap = argparse.ArgumentParser(epilog="checks: " + ", ".join(f.__name__ for f in CHECKS))
    ap.add_argument("app")
    ap.add_argument("out")
    ap.add_argument("check", nargs="*")
    ap.add_argument("--lang", default="es")
    ap.add_argument("--theme", default="light")
    ap.add_argument("--display", default=":78")
    args = ap.parse_args()
    os.makedirs(args.out, exist_ok=True)
    args.app = os.path.abspath(args.app)
    args.images = os.path.join(args.out, "drives")
    os.makedirs(args.images, exist_ok=True)
    unknown = set(args.check) - {f.__name__ for f in CHECKS}
    if unknown:
        ap.error("no such check: %s" % ", ".join(unknown))
    failed = []
    for f in CHECKS:
        if args.check and f.__name__ not in args.check:
            continue
        print("%s: %s" % (f.__name__, f.__doc__), flush=True)
        t, e = time.time(), Run(args)
        try:
            f(e)
            print("   ok, %.0f s" % (time.time() - t), flush=True)
        except Exception:
            traceback.print_exc()
            failed.append(f.__name__)
            s = shots.CURRENT.get("s")
            if s and s.proc.poll() is None:
                s.screenshot(os.path.join(args.out, "FAILED-%s.png" % f.__name__))
                print(*s.nodes(), sep="\n")
        finally:
            e.teardown()
            shots.CURRENT.clear()
    if failed:
        sys.exit("failed: " + ", ".join(failed))


if __name__ == "__main__":
    main()
