#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Asking for permission once, as a normal user, on a device only root can
open (plat_authorize in src/platform_*.c).

Linux: xfdefrag runs itself again as root through pkexec. A polkit rule
stands in for the password window: it allows, then refuses.
macOS: xfdefrag asks for the right to open the device (Authorization
Services) and hands it to authopen (-extauth). Rules in the authorization
database stand in for the password window: allow, then deny.

Run it as a normal user who can use sudo without a password (GitHub's
runners). Linux also needs pkexec and polkitd, dosfstools, and the vfat
driver.

    python3 tests/permission_test.py ./xfdefrag
"""
import os
import platform
import pwd
import re
import subprocess
import sys
import tempfile
import time

IS_MAC = platform.system() == "Darwin"
FAILS = []


def run(cmd, check=True, **kw):
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kw)
    if check and r.returncode != 0:
        raise RuntimeError("%s failed (%d):\n%s" % (" ".join(cmd), r.returncode, r.stdout))
    return r


def expect(cond, what, out=""):
    print(("ok    " if cond else "FAIL  ") + what)
    if not cond:
        FAILS.append(what)
        print(out)


# ---------------------------------------------------------------- Linux

RULE = "/etc/polkit-1/rules.d/49-xfdefrag-test.rules"


def polkit(result):
    """pkexec for this user: YES (as if the password was typed) or NO."""
    rule = ('polkit.addRule(function(action, subject) {\n'
            '    if (action.id == "org.freedesktop.policykit.exec" && subject.user == "%s")\n'
            '        return polkit.Result.%s;\n});\n' % (pwd.getpwuid(os.getuid()).pw_name, result))
    run(["sudo", "tee", RULE], input=rule)
    run(["sudo", "systemctl", "restart", "polkit"], check=False)
    time.sleep(2)


def fragment(dev, tmp):
    """Two files written in turns, so that both end up in pieces."""
    mnt = os.path.join(tmp, "mnt")
    os.makedirs(mnt)
    run(["sudo", "mount", "-t", "vfat", dev, mnt])
    script = ("import os\n"
              "a = open(%r, 'wb'); b = open(%r, 'wb')\n"
              "for i in range(200):\n"
              "    for f in (a, b):\n"
              "        f.write(os.urandom(4096)); f.flush(); os.fsync(f.fileno())\n"
              % (os.path.join(mnt, "A.BIN"), os.path.join(mnt, "B.BIN")))
    run(["sudo", "python3", "-c", script])
    run(["sudo", "umount", mnt])


def linux(xf):
    tmp = tempfile.mkdtemp(prefix="xfdefrag-perm-")
    img = os.path.join(tmp, "t.img")
    run(["truncate", "-s", "64M", img])
    run(["mkfs.vfat", "-F", "16", "-n", "PERMTEST", img])
    dev = run(["sudo", "losetup", "--show", "-f", img]).stdout.strip()
    try:
        run(["sudo", "chown", "root:root", dev])
        run(["sudo", "chmod", "600", dev])
        fragment(dev, tmp)
        home = os.path.expanduser("~")
        journal = os.path.join(home, ".xfdefrag")
        run(["sudo", "rm", "-rf", journal])
        sub = os.path.join(tmp, "sub")
        os.makedirs(sub)
        rel = os.path.relpath(xf, sub)  # a relative path: pkexec starts in root's home

        polkit("YES")
        r = run([rel, "check", dev], check=False, cwd=sub)
        expect(r.returncode == 0 and "Asking for permission" in r.stdout and "PERMTEST" in r.stdout,
               "check runs again as root", r.stdout)
        r = run([rel, "defrag", "-y", "--no-map", dev], check=False, cwd=sub)
        expect(r.returncode == 0 and "Defragmented" in r.stdout, "defrag runs again as root", r.stdout)
        st = os.stat(journal) if os.path.isdir(journal) else None
        expect(st is not None and st.st_uid == os.getuid(),
               "the journal folder is the user's (PKEXEC_UID), not root's", str(st))
        run(["sudo", "fsck.vfat", "-n", dev])

        polkit("NO")
        r = run([rel, "defrag", "-y", "--no-map", dev], check=False, cwd=sub)
        expect(r.returncode == 1 and "not allowed to open" in r.stdout, "a refusal is a permission error", r.stdout)
        r = run([xf, "check", "--json", dev], check=False)
        expect('"code":"permission"' in r.stdout and r.stdout.rstrip().endswith('{"v":1,"event":"done","exit":1}'),
               "--json does not run again as root", r.stdout)
    finally:
        run(["sudo", "rm", "-f", RULE], check=False)
        run(["sudo", "losetup", "-d", dev], check=False)


# ---------------------------------------------------------------- macOS

# "allow" names a rule of the database; a refusal is written as a definition
# (on stdin), since writing "deny" is refused on the runners (-60005).
DENY = '<plist version="1.0"><dict><key>class</key><string>deny</string></dict></plist>'


def rights(raw, rule):
    for kind in ("readonly", "readwrite"):
        cmd = ["sudo", "security", "authorizationdb", "write", "sys.openfile.%s.%s" % (kind, raw)]
        if rule == "allow":
            run(cmd + ["allow"])
        else:
            run(cmd, input=DENY)


def attach(tmp, name):
    """A FAT16 raw image only root can open; returns its /dev/diskN."""
    img = os.path.join(tmp, name + ".img")
    run(["dd", "if=/dev/zero", "of=" + img, "bs=1m", "count=64"])
    out = run(["hdiutil", "attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nomount", img]).stdout
    dev = re.search(r"(/dev/disk\d+)", out).group(1)
    raw = dev.replace("/dev/disk", "/dev/rdisk")
    run(["newfs_msdos", "-F", "16", "-v", name, raw])
    run(["sudo", "chown", "root:wheel", dev, raw])
    run(["sudo", "chmod", "600", dev, raw])
    return dev


def macos(xf):
    tmp = tempfile.mkdtemp(prefix="xfdefrag-perm-")
    devs = []
    try:
        dev = attach(tmp, "PERMTEST")
        devs.append(dev)
        rights(dev.replace("/dev/disk", "/dev/rdisk"), "allow")
        r = run([xf, "check", dev[5:]], check=False)
        expect(r.returncode == 0 and "Requesting access" in r.stdout and "PERMTEST" in r.stdout,
               "check opens the device with the right (authopen -extauth)", r.stdout)
        r = run([xf, "defrag", "-y", "--no-map", dev[5:]], check=False)
        expect(r.returncode == 0, "defrag opens the device read-write with the right", r.stdout)

        # Each device gets its rights written once: refuse on a new one.
        dev = attach(tmp, "DENYTEST")
        devs.append(dev)
        rights(dev.replace("/dev/disk", "/dev/rdisk"), "deny")
        r = run([xf, "check", dev[5:]], check=False)
        expect(r.returncode == 1 and "not allowed to open" in r.stdout, "a refusal is a permission error", r.stdout)
    finally:
        for dev in devs:
            for kind in ("readonly", "readwrite"):
                run(["sudo", "security", "authorizationdb", "remove",
                     "sys.openfile.%s.%s" % (kind, dev.replace("/dev/disk", "/dev/rdisk"))], check=False)
            run(["hdiutil", "detach", dev], check=False)


def main():
    xf = os.path.abspath(sys.argv[1] if len(sys.argv) > 1 else "./xfdefrag")
    if os.geteuid() == 0:
        sys.exit("run this as a normal user (with sudo)")
    (macos if IS_MAC else linux)(xf)
    if FAILS:
        sys.exit("%d failed" % len(FAILS))
    print("all passed")


if __name__ == "__main__":
    main()
