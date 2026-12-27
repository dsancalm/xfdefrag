#!/usr/bin/python3.12
# SPDX-License-Identifier: MIT
"""A stand-in for udisks2 on a private D-Bus, to run the app on Linux
without real drives (tests and screenshots in a container or CI).

It serves the few udisks2 calls the app makes (src/udisks.rs):
ObjectManager.GetManagedObjects, Filesystem.Unmount/Mount and
Block.OpenDevice, for loop devices set up on real images. Mounting only
changes the MountPoints property. Every call is appended to LOG, so a test
can check the order (unmount, open, ... mount).
It also acts as GNOME's session manager, which the app asks not to suspend
(src/awake.rs). LOG.awake has a line while that request is active, and
LOG.looks gets a line each time the drives are requested.

    fake_udisks.py CONFIG.json LOG
CONFIG: [{"device": "/dev/loop0", "removable": true, "mounted_at": "/media/usuario/X",
          "deny": false, "stuck": false}, ...]  (type, version, label and size are read with blkid;
          deny: the user refuses the password; stuck: it cannot be mounted again)

Needs python3-dbus and python3-gi (/usr/bin/python3.12 on Ubuntu 24.04).
"""
import json
import os
import subprocess
import sys

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

ROOT = "/org/freedesktop/UDisks2"
BLOCK = "org.freedesktop.UDisks2.Block"
FS = "org.freedesktop.UDisks2.Filesystem"
DRIVE = "org.freedesktop.UDisks2.Drive"


def ay(s):
    return dbus.Array([dbus.Byte(c) for c in s.encode() + b"\0"], signature="y")


def blkid(dev, tag):
    r = subprocess.run(["blkid", "-p", "-o", "value", "-s", tag, dev], capture_output=True, text=True)
    return r.stdout.strip()


class Obj(dbus.service.Object):
    def __init__(self, bus, path, cfg, log):
        super().__init__(bus, path)
        self.cfg, self.log = cfg, log
        dev = cfg["device"]
        self.dev = dev
        self.mounts = [cfg["mounted_at"]] if cfg.get("mounted_at") else []
        self.drive = "%s/drives/%s" % (ROOT, os.path.basename(dev))
        self.block = {
            "Device": ay(dev), "PreferredDevice": ay(dev),
            "Size": dbus.UInt64(int(subprocess.run(["blockdev", "--getsize64", dev], capture_output=True, text=True).stdout)),
            "IdUsage": "filesystem", "IdType": blkid(dev, "TYPE"), "IdVersion": blkid(dev, "VERSION"),
            "IdLabel": blkid(dev, "LABEL"), "HintSystem": dbus.Boolean(not cfg.get("removable", True)),
            "HintIgnore": dbus.Boolean(False), "Drive": dbus.ObjectPath(self.drive),
        }

    def ifaces(self):
        return {
            BLOCK: self.block,
            FS: {"MountPoints": dbus.Array([ay(m) for m in self.mounts], signature="ay")},
        }

    def note(self, what):
        with open(self.log, "a") as f:
            f.write("%s %s\n" % (what, self.dev))

    @dbus.service.method(FS, in_signature="a{sv}", out_signature="")
    def Unmount(self, options):
        self.note("unmount")
        self.mounts = []

    @dbus.service.method(FS, in_signature="a{sv}", out_signature="s")
    def Mount(self, options):
        self.note("mount")
        if self.cfg.get("stuck"):
            raise dbus.exceptions.DBusException("wrong fs type, bad option, bad superblock", name="org.freedesktop.UDisks2.Error.Failed")
        if self.mounts:
            raise dbus.exceptions.DBusException("mounted", name="org.freedesktop.UDisks2.Error.AlreadyMounted")
        self.mounts = [self.cfg.get("mounted_at") or "/media/usuario/" + (self.block["IdLabel"] or "disk")]
        return self.mounts[0]

    @dbus.service.method(BLOCK, in_signature="sa{sv}", out_signature="h")
    def OpenDevice(self, mode, options):
        self.note("open %s flags=%d" % (mode, int(options.get("flags", 0))))
        if self.cfg.get("deny"):
            raise dbus.exceptions.DBusException("dismissed", name="org.freedesktop.UDisks2.Error.NotAuthorizedDismissed")
        acc = {"r": os.O_RDONLY, "w": os.O_WRONLY, "rw": os.O_RDWR}[mode]
        fd = os.open(self.dev, acc | int(options.get("flags", 0)) | os.O_CLOEXEC)
        try:
            return dbus.types.UnixFd(fd)  # sends a copy
        finally:
            os.close(fd)


class Manager(dbus.service.Object):
    def __init__(self, bus, objs, log):
        super().__init__(bus, ROOT)
        self.objs, self.log = objs, log

    @dbus.service.method("org.freedesktop.DBus.ObjectManager", out_signature="a{oa{sa{sv}}}")
    def GetManagedObjects(self):
        with open(self.log + ".looks", "a") as f:
            f.write("look\n")
        out = {}
        for o in self.objs:
            out[o.__dbus_object_path__] = o.ifaces()
            removable = o.cfg.get("removable", True)
            out[o.drive] = {DRIVE: {"Removable": dbus.Boolean(removable), "MediaRemovable": dbus.Boolean(o.cfg.get("media", removable)),
                                    "ConnectionBus": "usb" if removable else ""}}
        return out


class Session(dbus.service.Object):
    def __init__(self, bus, log):
        super().__init__(bus, "/org/gnome/SessionManager")
        self.bus, self.log, self.held = bus, log, set()
        self.note()

    def note(self):
        with open(self.log + ".new", "w") as f:
            f.writelines(sorted(self.held))
        os.replace(f.name, self.log)  # never seen half written

    @dbus.service.method("org.gnome.SessionManager", in_signature="susu", out_signature="u", sender_keyword="sender")
    def Inhibit(self, app, window, reason, flags, sender):
        line = "%s %s flags=%d\n" % (sender, app, flags)

        def owner(name):
            if not name:  # as in GNOME, it ends when the client that asked leaves the bus
                self.held.discard(line)
                self.note()
        self.held.add(line)
        self.note()
        self.bus.watch_name_owner(sender, owner)
        return 1


def main():
    cfg, log = json.load(open(sys.argv[1])), sys.argv[2]
    DBusGMainLoop(set_as_default=True)
    bus = dbus.bus.BusConnection(os.environ["DBUS_SYSTEM_BUS_ADDRESS"])
    name = dbus.service.BusName("org.freedesktop.UDisks2", bus)
    objs = [Obj(bus, "%s/block_devices/%s" % (ROOT, os.path.basename(c["device"])), c, log) for c in cfg]
    Manager(bus, objs, log)
    session = dbus.service.BusName("org.gnome.SessionManager", bus)
    Session(bus, log + ".awake")
    print("ready", flush=True)
    GLib.MainLoop().run()
    del name, session


if __name__ == "__main__":
    main()
