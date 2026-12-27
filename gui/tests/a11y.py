# SPDX-License-Identifier: MIT
"""Drives the app the way a screen reader does, over AT-SPI (what Slint
publishes through AccessKit) and without any code of the app. A control that is
missing, has no name or no action, or is disabled, cannot be pressed.

It uses plain D-Bus. AccessKit serves the whole window in one call
(org.a11y.atspi.Cache), so everything read belongs to the same moment."""
import ctypes
import subprocess
import time

import dbus

# org.a11y.atspi.Accessible roles and states used here (atspi-constants.h)
ROLES = {2: "alert", 7: "checkbox", 11: "combobox", 16: "dialog", 23: "window", 27: "image", 29: "text",
         31: "list", 32: "item", 42: "progress", 43: "button", 44: "radio", 61: "entry", 62: "switch", 79: "entry",
         83: "heading", 98: "group", 99: "group"}
CHECKED, ENABLED, EXPANDED, FOCUSED, PRESSED, SELECTED = 4, 8, 10, 12, 20, 23


class Node:
    def __init__(self, item):
        (_, self.path), _, (_, self.parent), _, _, self.ifaces, self.name, role, self.desc, states = item
        self.role = ROLES.get(int(role), int(role))
        self.bits = int(states[0]) | int(states[1]) << 32
        self.name, self.desc = str(self.name), str(self.desc)

    def has(self, state):
        return bool(self.bits >> state & 1)

    def __repr__(self):
        marks = [w for s, w in ((CHECKED, "checked"), (FOCUSED, "focused"), (EXPANDED, "expanded")) if self.has(s)]
        if self.role in ("button", "checkbox", "radio", "combobox", "entry") and not self.has(ENABLED):
            marks.append("off")
        return " ".join(["%s %r" % (self.role, self.name), *([repr(self.desc)] if self.desc else []), *marks])


def enable(env):
    """What a screen reader does when it starts. Returns the accessibility bus."""
    session = dbus.bus.BusConnection(env["DBUS_SESSION_BUS_ADDRESS"])
    bus = session.get_object("org.a11y.Bus", "/org/a11y/bus")
    bus.Set("org.a11y.Status", "IsEnabled", True, dbus_interface="org.freedesktop.DBus.Properties")
    return dbus.bus.BusConnection(str(bus.GetAddress(dbus_interface="org.a11y.Bus")))


class Window:
    def __init__(self, bus, env, cmd, title="XFDefrag", **kw):
        self.bus, self.env = bus, env
        self.proc = subprocess.Popen(cmd, env=env, **kw)
        self.name = self.wait(self._on_bus, 30)
        self.id = self.wait(lambda: self.xdotool("search", "--onlyvisible", "--pid", str(self.proc.pid), "--name", title), 30)[-1]
        # there is no window manager under Xvfb, so nothing else gives it the
        # keyboard
        self.xdotool("windowfocus", "--sync", self.id)

    def _on_bus(self):
        """The app's name on the accessibility bus."""
        if self.proc.poll() is not None:
            raise AssertionError("the app ended by itself: %d" % self.proc.returncode)
        dbus_ = self.bus.get_object("org.freedesktop.DBus", "/org/freedesktop/DBus")
        for n in dbus_.ListNames():
            if not n.startswith(":"):
                continue
            try:
                if dbus_.GetConnectionUnixProcessID(n) == self.proc.pid:
                    return str(n)
            except dbus.DBusException:
                pass  # it left the bus meanwhile

    def call(self, path, iface, method, *args):
        return self.bus.call_blocking(self.name, path, iface, method, None, args)

    def nodes(self):
        try:
            items = self.call("/org/a11y/atspi/cache", "org.a11y.atspi.Cache", "GetItems")
        except dbus.DBusException:
            if self.proc.poll() is not None:
                raise AssertionError("the app ended by itself: %d" % self.proc.returncode)
            return []
        return [Node(i) for i in items]

    def text(self):
        """All the text that can be read in the window, one line per element."""
        return "\n".join(t for n in self.nodes() for t in (n.name, n.desc) if t)

    def under(self, node):
        """`node` and its descendants."""
        out, paths = [], {node.path}
        for n in self.nodes():
            if n.path in paths or n.parent in paths:
                paths.add(n.path)
                out.append(n)
        return out

    def all(self, role, name=""):
        return [n for n in self.nodes() if n.role == role and name in n.name]

    def find(self, name, role="button"):
        """The first enabled control with `name` in its name, or None."""
        return next((n for n in self.all(role, name) if n.has(ENABLED)), None)

    def wait(self, cond, timeout=60, what=None):
        end = time.time() + timeout
        while time.time() < end:
            v = cond()
            if v:
                return v
            time.sleep(0.03)
        raise TimeoutError(what or getattr(cond, "__name__", "?"))

    def wait_text(self, text, timeout=60):
        return self.wait(lambda: text in self.text(), timeout, text)

    def click(self, name, role="button"):
        """Triggers the action of the first enabled one, as a screen reader does."""
        def still():
            """Its final position. While a screen changes, the old elements can be found
            too, and each part that disappears changes the names of all the nodes."""
            n = self.find(name, role)
            for _ in range(6 if n else 0):
                time.sleep(0.15)
                again = self.find(name, role)
                if not again or again.path != n.path:
                    return None
            return n
        self.act(self.wait(still, 10, "no %s with %r" % (role, name)))

    def act(self, node):
        if not self.call(node.path, "org.a11y.atspi.Action", "DoAction", dbus.Int32(0)):
            raise AssertionError("%r does nothing" % node)

    def fill(self, node, text):
        if not self.call(node.path, "org.a11y.atspi.EditableText", "SetTextContents", text):
            raise AssertionError("%r cannot be written" % node)

    def read(self, node):
        return str(self.call(node.path, "org.a11y.atspi.Text", "GetText", dbus.Int32(0), dbus.Int32(-1)))

    def value(self, node):
        return float(self.call(node.path, "org.freedesktop.DBus.Properties", "Get", "org.a11y.atspi.Value", "CurrentValue"))

    def focused(self):
        return next((n for n in self.nodes() if n.has(FOCUSED)), None)

    def box(self, node):
        """x, y, width, height in the window, in real pixels."""
        return tuple(int(v) for v in self.call(node.path, "org.a11y.atspi.Component", "GetExtents", dbus.UInt32(1)))

    # ---- the keyboard, the mouse and the screen, for things that are not
    # controls
    def xdotool(self, *args):
        return subprocess.run(["xdotool", *args], env=self.env, capture_output=True, text=True).stdout.split()

    def key(self, *keys):
        self.xdotool("key", "--delay", "40", *keys)

    def mouse(self, x, y, *then):
        self.xdotool("mousemove", "--window", self.id, str(round(x)), str(round(y)), *then)

    def press(self, name, role="button", dx=None):
        """Like click(), but with the mouse, `dx` pixels into the control or in its middle."""
        n = self.wait(lambda: self.find(name, role), 10, "no %s with %r" % (role, name))
        x, y, w, h = self.box(n)
        self.mouse(x + (w / 2 if dx is None else dx), y + h / 2)
        time.sleep(0.1)
        self.xdotool("click", "1")

    def down(self, node):
        """Turns the wheel over `node` from the top to the end, a notch each
        time: what is scrolled out of sight is not in the tree."""
        x, y, w, h = self.box(node)
        self.mouse(x + w / 2, y + h / 2, "click", "--repeat", "40", "--delay", "5", "4")
        time.sleep(0.25)
        def quiet():
            """The visible content, once it no longer moves."""
            last = None
            while True:
                try:
                    now = [(n.path, self.box(n)) for n in self.nodes() if n.role in ("button", "text")]
                except dbus.DBusException:
                    now = None  # one of them has just disappeared
                if now and now == last:
                    return now
                last = now
                time.sleep(0.25)
        last = None
        while True:
            now = quiet()
            if now == last:
                return
            last = now
            yield
            self.xdotool("click", "5")
            time.sleep(0.25)

    def pointer(self):
        """The shape of the mouse pointer, to compare it with another."""
        class Image(ctypes.Structure):  # XFixesCursorImage
            _fields_ = [("x", ctypes.c_short), ("y", ctypes.c_short), ("w", ctypes.c_ushort), ("h", ctypes.c_ushort),
                        ("xhot", ctypes.c_ushort), ("yhot", ctypes.c_ushort), ("serial", ctypes.c_ulong),
                        ("pixels", ctypes.POINTER(ctypes.c_ulong))]
        x, fixes = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXfixes.so.3")
        x.XOpenDisplay.restype = ctypes.c_void_p
        x.XCloseDisplay.argtypes = fixes.XFixesGetCursorImage.argtypes = [ctypes.c_void_p]
        fixes.XFixesGetCursorImage.restype = ctypes.POINTER(Image)
        d = x.XOpenDisplay(self.env["DISPLAY"].encode())
        c = fixes.XFixesGetCursorImage(d).contents
        shape = c.w, c.h, tuple(c.pixels[:c.w * c.h])
        x.XCloseDisplay(d)
        return shape

    def frames(self, seconds):
        """When the window was painted in the next `seconds`, in ms, and how
        many pixels of it (the XDamage extension): what the screen gets, not
        what the app meant to paint."""
        c, long = ctypes, ctypes.c_ulong

        class Damage(c.Structure):  # XDamageNotifyEvent
            _fields_ = [("type", c.c_int), ("serial", long), ("send_event", c.c_int), ("display", c.c_void_p),
                        ("drawable", long), ("damage", long), ("level", c.c_int), ("more", c.c_int), ("time", long),
                        ("x", c.c_short), ("y", c.c_short), ("w", c.c_ushort), ("h", c.c_ushort), ("pad", c.c_long * 24)]
        x, ext = c.CDLL("libX11.so.6"), c.CDLL("libXdamage.so.1")
        x.XOpenDisplay.restype = c.c_void_p
        for f in (x.XPending, x.XCloseDisplay):
            f.argtypes = [c.c_void_p]
        x.XNextEvent.argtypes = [c.c_void_p, c.c_void_p]
        ext.XDamageQueryExtension.argtypes = [c.c_void_p, c.c_void_p, c.c_void_p]
        ext.XDamageCreate.argtypes = [c.c_void_p, long, c.c_int]
        d = x.XOpenDisplay(self.env["DISPLAY"].encode())
        ext.XDamageQueryExtension(d, c.byref(c.c_int()), c.byref(c.c_int()))
        ext.XDamageCreate(d, int(self.id), 0)  # each rectangle as it is painted
        x.XSync.argtypes = [c.c_void_p, c.c_int]
        x.XSync(d, 1)  # the first one is the whole window, painted or not
        out, ev, start = [], Damage(), time.monotonic()
        while (now := time.monotonic() - start) < seconds:
            while x.XPending(d):
                x.XNextEvent(d, c.byref(ev))
                if out and now * 1000 - out[-1][0] < 3:  # another piece of the same frame
                    out[-1][1] += ev.w * ev.h
                else:
                    out.append([now * 1000, ev.w * ev.h])
            time.sleep(0.0005)
        x.XCloseDisplay(d)
        return out

    def screenshot(self, path):
        subprocess.run(["import", "-silent", "-window", self.id, path], env=self.env, check=True)

    def close(self):
        self.proc.terminate()
        self.proc.wait(20)
