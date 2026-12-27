#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""A stand-in for xdg-desktop-portal on a private D-Bus: the file chooser,
which answers with the paths written in PICK (one per line; cancelled if it is
empty or missing), and the desktop's settings (dark or light, less motion),
which can be changed with Set while the app runs. Each request to the chooser
adds a line to LOG: title|multiple|names of the filters.

    fake_portal.py PICK LOG [NAMESPACE KEY JSON-VALUE]...
"""
import json
import os
import sys
import urllib.parse

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

PORTAL = "/org/freedesktop/portal/desktop"
SETTINGS = "org.freedesktop.portal.Settings"
MISSING = "org.freedesktop.portal.Error.NotFound"


def wrap(v):
    return dbus.UInt32(v) if type(v) is int else v  # the only numbers are the enums of org.freedesktop.appearance


class Request(dbus.service.Object):
    @dbus.service.signal("org.freedesktop.portal.Request", signature="ua{sv}")
    def Response(self, code, results):
        pass


class Portal(dbus.service.Object):
    def __init__(self, bus, pick, log, settings):
        super().__init__(bus, PORTAL)
        self.bus, self.pick, self.log, self.settings = bus, pick, log, settings

    @dbus.service.method("org.freedesktop.portal.FileChooser", in_signature="ssa{sv}", out_signature="o", sender_keyword="sender")
    def OpenFile(self, parent, title, options, sender):
        with open(self.log, "a") as f:
            f.write("%s|%s|%s\n" % (title, bool(options.get("multiple")), ",".join(n for n, _ in options.get("filters", []))))
        path = "%s/request/%s/%s" % (PORTAL, sender[1:].replace(".", "_"), options.get("handle_token", "t"))
        paths = open(self.pick).read().split("\n") if os.path.exists(self.pick) else []
        uris = ["file://" + urllib.parse.quote(p) for p in paths if p]

        def answer():
            r = Request(self.bus, path)
            r.Response(0 if uris else 1, {"uris": dbus.Array(uris, signature="s")} if uris else {})
            r.remove_from_connection()
        GLib.timeout_add(50, answer)
        return dbus.ObjectPath(path)

    @dbus.service.method(SETTINGS, in_signature="ss", out_signature="v")
    def ReadOne(self, ns, key):
        if (ns, key) not in self.settings:
            raise dbus.exceptions.DBusException("no such setting", name=MISSING)
        return wrap(self.settings[ns, key])

    @dbus.service.method(SETTINGS, in_signature="ss", out_signature="v")
    def Read(self, ns, key):
        return self.ReadOne(ns, key)

    @dbus.service.method(SETTINGS, in_signature="as", out_signature="a{sa{sv}}")
    def ReadAll(self, namespaces):
        out = {}
        for (ns, key), v in self.settings.items():
            out.setdefault(ns, {})[key] = wrap(v)
        return out

    @dbus.service.signal(SETTINGS, signature="ssv")
    def SettingChanged(self, ns, key, value):
        pass

    @dbus.service.method("test.Portal", in_signature="sss")
    def Set(self, ns, key, value):
        self.settings[str(ns), str(key)] = json.loads(value)
        self.SettingChanged(ns, key, wrap(json.loads(value)))

    @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v")
    def Get(self, iface, prop):
        return self.GetAll(iface)[prop]

    @dbus.service.method("org.freedesktop.DBus.Properties", in_signature="s", out_signature="a{sv}")
    def GetAll(self, iface):
        return {"version": dbus.UInt32(4)}


def main():
    pick, log, rest = sys.argv[1], sys.argv[2], sys.argv[3:]
    settings = {(rest[i], rest[i + 1]): json.loads(rest[i + 2]) for i in range(0, len(rest), 3)}
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
    name = dbus.service.BusName("org.freedesktop.portal.Desktop", bus)
    Portal(bus, pick, log, settings)
    print("ready", flush=True)
    GLib.MainLoop().run()
    del name


if __name__ == "__main__":
    main()
