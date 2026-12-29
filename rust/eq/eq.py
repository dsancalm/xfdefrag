#!/usr/bin/env python3
"""rust/eq: the 1:1 bench of the move to Rust (ADR-004, ADR-005).

Runs two binaries in --json mode on the same images and scenarios and
compares, per scenario: the exit code of every step, the events (parsed,
without "progress" events and without the time fields below), and the
SHA-256 of the image at the end.

    eq.py BIN_A BIN_B [--quick] [--only SUBSTR] [--dir DIR] [--keep]

BIN_A is the C reference (rust/eq/ref.sh builds it), BIN_B usually
rust/target/*/xfdefrag-json. Images, runs and diffs go to DIR (--dir, or
$EQ_DIR, or the default below): cache/ keeps the generated images, work/
the runs of the current scenario, diffs/ one readable .diff per failing
scenario. Exit code 0 when every scenario is equal.

Determinism: every step runs under faketime (a frozen clock, but real file
times, NO_FAKE_STAT: on Ubuntu 24.04 libfaketime gave Rust the fake time as
the source's mtime and the C the real one, and copy keeps that mtime) with
its own XFDEFRAG_STATE_DIR, stdin an open pipe closed when the process has
ended (with --json, a closed stdin means "stop"), and /dev/urandom replaced by a
fixed file in a private mount namespace (unshare -m), so that the journal's
random generation is the same in both runs and the images can be compared
byte for byte. Without unshare (no privilege), images that differ are
compared by layout and content of their files (tests/fsinspect.py), as
ADR-004 allows, and such a pass is reported as "ok~".

FAT12 and FAT16 (ADR-016): since v1.5 BIN_B refuses them, so on those
images BIN_A is not run: every step of BIN_B must end with exit code 1,
one "old_fat" error and "done", and leave the image as it was ("old").
"""
import difflib
import hashlib
import json
import os
import random
import re
import shutil
import signal
import subprocess
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(REPO, "tests"))
import fsinspect  # noqa: E402

DEFAULT_DIR = os.path.join(os.environ.get("TMPDIR", "/tmp"), "xfdefrag-eq")
FAKETIME = "2024-03-04 05:06:07"
TIMEOUT = 600

# Fields that hold times, dropped from every event before comparing (ADR-004).
TIME_FIELDS = ("elapsed",)
# Events dropped before comparing: how many there are depends on the clock.
DROPPED_EVENTS = ("progress",)
# (event, field) left out on purpose, with why.
IGNORED_FIELDS = {
    ("version", "version"): "the engine reports its own version, not 1.3.0",
    ("volume", "media_removable"): "new in v1.7.1, for the drive's icon",
}
# Texts of "message" that since v1.6.1 say what to do in the app, not in
# the v1.3 CLI: (v1.3 text, new text), each an exact piece of a message;
# "{}" is the device the v1.3 text named and the new one leaves out.
# Applied to both outputs, as the paths are, so REF against REF stays equal.
NO_CLI_TEXTS = (
    ("and the volume was changed since: 'xfdefrag recover' cannot apply it.\n"
     "         Run it on the computer",
     "and the volume was changed since: 'Repair now' cannot apply it.\n"
     "         Use it on the computer"),
    ("here:\n         'xfdefrag recover' cannot apply it.",
     "here:\n         'Repair now' cannot apply it."),
    ("Your files are intact; run 'xfdefrag recover {}' to tidy up.",
     "Your files are intact; choose 'Repair now' in XFDefrag to tidy up."),
    ("Run\n         'xfdefrag recover {}' to finish tidying up.",
     "Choose\n         'Repair now' in XFDefrag to finish tidying up."),
    ("why it cannot be read. Run 'xfdefrag recover {}' first.",
     "why it cannot be read. Choose 'Repair now' in XFDefrag first."),
    ("the volume is marked dirty; run 'xfdefrag recover {}' first",
     "the volume is marked dirty; choose 'Repair now' in XFDefrag first"),
    ("the volume is marked dirty; run 'xfdefrag recover {}' before defragmenting",
     "the volume is marked dirty; choose 'Repair now' in XFDefrag before defragmenting"),
    ("the volume needs 'xfdefrag recover {}'.",
     "the volume needs repairing ('Repair now' in XFDefrag)."),
    ("),\n       or use --force if you are sure it is consistent.", ")."),
    ("back with 'xfdefrag copy'.", "back with 'Copy a file in one piece'."),
    ("Run 'xfdefrag defrag -c {}' to consolidate free space first.",
     "Defragment the drive with 'Also gather the free space' first."),
    ("give its DEVICE instead (see xfdefrag list)", "choose the drive itself instead"),
    ("usage: xfdefrag copy FILE DEVICE:/PATH   or   xfdefrag copy FILE /Volumes/MYDRIVE/PATH",
     "usage: copy FILE DEVICE:/PATH   or   copy FILE /Volumes/MYDRIVE/PATH"),
    ("; use xfdefrag defrag -f PATH to put it in one piece",
     "; defragment the drive to put it in one piece"),
    ("; choose one with --partition N:", "; choose a partition, not the whole disk:"),
    ("it. Fix it, or choose one with --journal-dir.", "it. Fix it."),
    ("Run xfdefrag recover on the computer that last ran it on this",
     "Use 'Repair now' on the computer that last ran XFDefrag on this"),
    ("not running interactively; run 'xfdefrag recover' or add --yes",
     "not running interactively; run 'recover' or add --yes"),
    ("'xfdefrag check' tells whether", "'check' tells whether"),
)
NO_CLI_RE = [(re.compile("([^'\n]+)".join(map(re.escape, old.split("{}")))), new)
             for old, new in NO_CLI_TEXTS]
# Since v1.8 the messages also name NTFS (new text, the text of v1.3).
NTFS_TEXTS = (
    ("FAT, exFAT or NTFS", "FAT or exFAT"),
    ("FAT, exFAT and NTFS", "FAT and exFAT"),
    ("FAT/exFAT/NTFS", "FAT/exFAT"),
    ("; NTFS: chkdsk in Windows", ""),
)

IMAGES = [  # fs, size_mb, spc, seed, fill
    ("fat12", 2, 1, 1, 0.6), ("fat12", 4, 2, 2, 0.9),
    ("fat16", 16, 1, 3, 0.7), ("fat16", 32, 4, 4, 0.95),
    ("fat32", 64, 1, 5, 0.6), ("fat32", 40, 1, 6, 0.93),
    ("exfat", 16, 1, 7, 0.7), ("exfat", 32, 8, 8, 0.93),
    ("exfat", 64, 64, 9, 0.6), ("exfat", 8, 1, 10, 0.97),
]
QUICK = [IMAGES[0], IMAGES[3], IMAGES[5], IMAGES[7], IMAGES[9]]
OLD_FAT = ("fat12", "fat16")  # refused since v1.5 (ADR-016)


def is_refusal(r):
    """Exit code 1 and one "old_fat" error, then "done" (after the warnings
    of the testing hooks, if any)."""
    ev = [e for e in r["events"] if not (e.get("event") == "warning"
                                         and e.get("message", "").startswith("XFDEFRAG_"))]
    return (r["rc"] == 1 and [e.get("event") for e in ev] == ["error", "done"]
            and ev[0].get("code") == "old_fat" and ev[1].get("exit") == 1)


def image(cache, spec):
    p = os.path.join(cache, "%s_%d_%d_%d_%s.img" % spec)
    if not os.path.exists(p):
        os.makedirs(cache, exist_ok=True)
        fs, mb, spc, seed, fill = spec
        subprocess.run([sys.executable, os.path.join(HERE, "mkimg.py"), p + ".tmp",
                        fs, str(mb), str(spc), str(seed), str(fill)], check=True)
        os.rename(p + ".tmp", p)
    return p


def fsck(img, fs):
    cmd = ["fsck.exfat", "-n", img] if fs == "exfat" else ["fsck.vfat", "-n", img]
    r = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return r.returncode


def once_scenarios():
    """Usage and argument errors: they do not depend on the image."""
    yield "version", ["--version"], {}
    yield "help", ["-h"], {}
    yield "badopt", ["--bogus", "check", "{IMG}"], {}
    yield "ambiguous", ["--no", "check", "{IMG}"], {}
    yield "nocmd", [], {}
    yield "badfd", ["--fd", "2", "check", "{IMG}"], {}
    yield "badpart", ["--partition", "0", "check", "{IMG}"], {}
    yield "needyes", ["defrag", "{IMG}"], {}
    yield "nocmdword", ["{IMG}"], {}
    yield "recoverdry", ["recover", "-n", "{IMG}"], {}
    yield "fdclosed", ["--fd", "999", "check", "{IMG}"], {}
    yield "nopart", ["--partition", "3", "check", "{IMG}"], {}
    yield "notfat", ["check", "{SRC}"], {}
    yield "missing", ["check", "/nonexistent/x.img"], {}
    yield "dashdash", ["check", "--", "{IMG}"], {}


def scenarios(spec, img):
    """The scenarios on one image (--json: writing needs -y)."""
    fs = spec[0]
    ents = fsinspect.FS(img).files()
    rnd = random.Random(spec[3])
    frag = [e[0] for e in ents if not e[1] and len(fsinspect.extents(e[3])) > 1]
    dirs = [e[0] for e in ents if e[1]]
    files = [e[0] for e in ents if not e[1]]
    yield "defrag", ["defrag", "-y", "--no-map", "{IMG}"], {}
    yield "consolidate", ["defrag", "-y", "--no-map", "-c", "{IMG}"], {}
    yield "verbose", ["defrag", "-y", "--no-map", "-vv", "--no-verify", "{IMG}"], {}
    yield "check", ["check", "--map", "{IMG}"], {}
    yield "map", ["map", "{IMG}"], {}
    yield "dryrun", ["defrag", "-n", "-c", "{IMG}"], {}
    if frag:
        f1 = rnd.choice(frag)
        yield "onefile", ["defrag", "-y", "--no-map", "{IMG}", "-f", f1], {}
        yield "checkfile", ["check", "{IMG}", "-f", f1], {}
    if dirs:
        yield "onedir", ["defrag", "-y", "--no-map", "{IMG}", "-f", rnd.choice(dirs),
                         "-f", rnd.choice(files)], {}
    yield "badpath", ["defrag", "-y", "--no-map", "{IMG}", "-f", "/nope/x"], {}
    if fs == "exfat":
        yield "keepchains", ["defrag", "-y", "--no-map", "--keep-chains", "{IMG}"], {}
    for n in (1, 3, 17, 60, 250, 1000):
        for torn in (False, True):
            env = {"XFDEFRAG_CRASH_AFTER": str(n)}
            if torn:
                env["XFDEFRAG_CRASH_TORN"] = "1"
            yield "crash%d%s" % (n, "t" if torn else ""), \
                ["defrag", "-y", "--no-map", "-c", "{IMG}"], env, ["recover", "-y", "{IMG}"]
    yield "copynew", ["copy", "{SRC}",
                      "{IMG}:/" + (dirs[0][1:] + "/" if dirs else "") + "NEWFILE.bin"], {}
    if files:
        yield "copyover", ["copy", "--overwrite", "{SRC}", "{IMG}:" + rnd.choice(files)], {}
        yield "copyexists", ["copy", "{SRC}", "{IMG}:" + files[0]], {}
    for n in (2, 9, 40):
        yield "copycrash%d" % n, ["copy", "{SRC}", "{IMG}:/CRASHED.BIN"], \
            {"XFDEFRAG_CRASH_AFTER": str(n), "XFDEFRAG_CRASH_TORN": "1"}, \
            ["recover", "-y", "{IMG}"]


class Pin:
    """/dev/urandom replaced by a fixed file, in a private mount namespace."""

    def __init__(self, base):
        self.fixed = os.path.join(base, "urandom.fixed")
        if not os.path.exists(self.fixed):
            with open(self.fixed, "wb") as f:
                f.write(bytes((i * 37 + 11) & 0xFF or 1 for i in range(4096)))
        self.ok = shutil.which("unshare") is not None and subprocess.run(
            self.wrap(["true"]), stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL).returncode == 0

    def wrap(self, cmd):
        return ["unshare", "-m", "sh", "-c", 'mount --bind "$0" /dev/urandom && exec "$@"',
                self.fixed] + cmd


def normalize(v, subst):
    if isinstance(v, str):
        for a, b in subst:
            v = v.replace(a, b)
        return v
    if isinstance(v, list):
        return [normalize(x, subst) for x in v]
    if isinstance(v, dict):
        return {k: normalize(x, subst) for k, x in v.items()}
    return v


def events(stdout, subst):
    out = []
    for line in stdout.decode("utf-8", "replace").splitlines():
        try:
            e = json.loads(line)
        except ValueError:
            e = None
        if not isinstance(e, dict):
            out.append({"unparsable": normalize(line, subst)})
            continue
        if e.get("event") in DROPPED_EVENTS:
            continue
        for k in TIME_FIELDS:
            e.pop(k, None)
        for (ev, k) in IGNORED_FIELDS:
            if e.get("event") == ev:
                e.pop(k, None)
        e = normalize(e, subst)
        if isinstance(e.get("message"), str):
            for pat, new in NO_CLI_RE:
                e["message"] = pat.sub(lambda _: new, e["message"])
            e["message"] = normalize(e["message"], NTFS_TEXTS)
        if e.get("code") == "media_failure":  # v1.6.7 tells this warning apart
            e["code"] = "warning"
        out.append(e)
    return out


def kill_all(p):
    """Kill the step and the binary faketime runs in a child of its own (a
    kill of p alone leaves that one holding stdout, and the read waits)."""
    try:
        os.killpg(p.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


def run_step(binary, args, env, pin, errpath):
    cmd = ["faketime", "-f", FAKETIME, binary, "--json"] + args
    if pin.ok:
        cmd = pin.wrap(cmd)
    with open(errpath, "ab") as err:
        p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=err, env=env, start_new_session=True)
        timer = threading.Timer(TIMEOUT, kill_all, (p,))
        timer.start()
        try:
            out = p.stdout.read()
            rc = p.wait()
        finally:
            timer.cancel()
            p.stdin.close()  # only now: a closed stdin stops a --json run
            p.stdout.close()
    return rc, out


def step_env(state, extra):
    """A step's environment: no XFDEFRAG_* of the caller's but its own state
    folder and the step's variables, and a fixed locale and time zone."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("XFDEFRAG_")}
    env.update(XFDEFRAG_STATE_DIR=state, NO_COLOR="1", TERM="dumb", TZ="UTC", LC_ALL="C",
               NO_FAKE_STAT="1")
    env.update(extra)
    return env


def run_one(binary, d, base, steps, src, pin):
    shutil.rmtree(d, ignore_errors=True)
    os.makedirs(os.path.join(d, "state"))
    img = os.path.join(d, "vol.img")
    shutil.copyfile(base, img)
    subst = [(d, "<D>"), (binary, "<BIN>")]
    res = []
    for args, extra in steps:
        env = step_env(os.path.join(d, "state"), extra)
        a = [x.replace("{IMG}", img).replace("{SRC}", src) for x in args]
        rc, out = run_step(binary, a, env, pin, os.path.join(d, "stderr.txt"))
        res.append({"args": normalize(" ".join(a), subst), "rc": rc,
                    "events": events(out, subst)})
    with open(img, "rb") as f:
        h = hashlib.sha256(f.read()).hexdigest()
    return img, h, res


def layout(img):
    """Files, folders, their clusters and contents (ADR-004's fallback)."""
    try:
        fs = fsinspect.FS(img)
        out = []
        for p, isdir, size, cl, nofat in fs.files():
            data = b"" if isdir or p.upper() == "/XFDEFRAG.JNL" else fs.data(cl)[:size]
            out.append((p, isdir, size, cl, nofat, hashlib.sha256(data).hexdigest()))
        return out
    except Exception as e:  # an unreadable image is a result too
        return "unreadable: %r" % e


def byte_diff(ia, ib, most=20):
    """The first runs of bytes that differ between two images, in hex, so
    that a diff in CI (whose artifacts may be out of reach) can be read in
    its log."""
    with open(ia, "rb") as fa, open(ib, "rb") as fb:
        da, db = fa.read(), fb.read()
    out, i, n = [], 0, min(len(da), len(db))
    if len(da) != len(db):
        out.append("sizes %d | %d" % (len(da), len(db)))
    while i < n and len(out) < most:
        if da[i] == db[i]:
            i += 1
            continue
        j = i
        while j < n and da[j] != db[j]:
            j += 1
        out.append("%#x+%d: %s | %s" % (i, j - i, da[i:min(j, i + 32)].hex(),
                                         db[i:min(j, i + 32)].hex()))
        i = j
    return out


def dump(res):
    lines = []
    for k, step in enumerate(res):
        lines.append("--- step %d: %s" % (k + 1, step["args"]))
        lines.append("rc=%d" % step["rc"])
        lines.extend(json.dumps(e, ensure_ascii=False, sort_keys=False) for e in step["events"])
    return lines


def main():
    argv = sys.argv[1:]
    if len(argv) < 2:
        sys.exit(__doc__)
    a, b = os.path.abspath(argv[0]), os.path.abspath(argv[1])
    quick = "--quick" in argv
    keep = "--keep" in argv
    only = argv[argv.index("--only") + 1] if "--only" in argv else None
    base_dir = os.path.abspath(argv[argv.index("--dir") + 1] if "--dir" in argv
                               else os.environ.get("EQ_DIR", DEFAULT_DIR))
    cache = os.path.join(base_dir, "cache")
    work = os.path.join(base_dir, "work")
    diffs = os.path.join(base_dir, "diffs")
    os.makedirs(work, exist_ok=True)
    shutil.rmtree(diffs, ignore_errors=True)
    os.makedirs(diffs)
    pin = Pin(base_dir)
    if not pin.ok:
        print("note: cannot pin /dev/urandom (unshare -m failed); images that differ are "
              "compared by fsinspect", flush=True)
    src = os.path.join(base_dir, "src.bin")
    if not os.path.exists(src):
        with open(src, "wb") as f:
            f.write(random.Random(99).randbytes(300000))
    fails = total = 0
    specs = QUICK if quick else IMAGES
    once = True
    for spec in specs:
        base = image(cache, spec)
        tagbase = "%s_%d_%d_%d" % spec[:4]
        groups = list(scenarios(spec, base))
        old = spec[0] in OLD_FAT
        if once and not old:
            once = False
            groups = [("once_" + s[0],) + tuple(s[1:]) for s in once_scenarios()] + groups
        for sc in groups:
            name, args, env = sc[0], sc[1], sc[2]
            tag = "%s__%s" % (tagbase, name)
            if only and only not in tag:
                continue
            steps = [(args, env)] + ([(sc[3], {})] if len(sc) > 3 else [])
            da, db = os.path.join(work, tag + ".A"), os.path.join(work, tag + ".B")
            if old:
                ib, hb, rb = run_one(b, db, base, steps, src, pin)
                with open(base, "rb") as f:
                    ok = hb == hashlib.sha256(f.read()).hexdigest() and all(map(is_refusal, rb))
                total += 1
                print("%-50s %s" % (tag, "old" if ok else "DIFF not refused"), flush=True)
                if not ok:
                    fails += 1
                    with open(os.path.join(diffs, tag + ".diff"), "w") as f:
                        f.write("# %s: B must refuse it (old_fat)\n# image B %s\n" % (tag, hb))
                        f.write("\n".join(dump(rb)) + "\n")
                if ok or not keep:
                    shutil.rmtree(db, ignore_errors=True)
                continue
            ia, ha, ra = run_one(a, da, base, steps, src, pin)
            ib, hb, rb = run_one(b, db, base, steps, src, pin)
            total += 1
            same_out = ra == rb
            same_img = ha == hb
            approx = False
            if not same_img and not pin.ok:
                approx = layout(ia) == layout(ib)
            ok = same_out and (same_img or approx)
            msg = ("ok~" if approx else "ok ") if ok else "DIFF"
            if not same_out:
                msg += " output"
            if not same_img and not approx:
                msg += " image"
            fa = fsck(ia, spec[0])
            if fa != 0:
                msg += " (fsck A rc=%d)" % fa
            print("%-50s %s" % (tag, msg), flush=True)
            if not ok:
                fails += 1
                with open(os.path.join(diffs, tag + ".diff"), "w") as f:
                    f.write("# %s\n# image A %s\n# image B %s\n" % (tag, ha, hb))
                    f.write("\n".join(dump(ra)) + "\n")
                    oa, ob = dump(ra), dump(rb)
                    f.write("\n=== diff A (C) -> B\n")
                    f.write("\n".join(difflib.unified_diff(oa, ob, "A", "B", lineterm="")))
                    f.write("\n")
                    if not same_img:
                        f.write("\n=== image bytes that differ (offset: A | B)\n")
                        f.write("\n".join(byte_diff(ia, ib)) + "\n")
            if ok or not keep:
                shutil.rmtree(da, ignore_errors=True)
                shutil.rmtree(db, ignore_errors=True)
    print("%d/%d equal" % (total - fails, total))
    sys.exit(1 if fails else 0)


if __name__ == "__main__":
    main()
