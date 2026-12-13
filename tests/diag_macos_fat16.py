# TEMPORARY diagnostic (macOS CI): reproduce the FAT12/16 misread with macOS
# alone, no xfdefrag involved, and check it matches macos_misread's prediction.
import hashlib, os, sys, tempfile
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fsinspect
from run_tests import Image, macos_misread, vkey

tmp = tempfile.mkdtemp()
path = os.path.join(tmp, "repro.img")
with open(path, "wb") as f:
    f.truncate(32 << 20)
img = Image(path)
img.mkfs("fat16", "REPRO", 1)                  # 512-byte clusters, 512 root entries
mnt = img.mount()                              # written by macOS only
try:
    os.mkdir(os.path.join(mnt, "SUB"))
    for i in range(12):
        with open(os.path.join(mnt, "SUB", "S%02d.BIN" % i), "wb") as f:
            f.write(b"sub file %d\n" % i * 50)
    for i in range(300):
        with open(os.path.join(mnt, "R%03d.BIN" % i), "wb") as f:
            f.write(b"root file %d\n" % i * 30)
finally:
    img.unmount()
ok, out = img.fsck("fat16")
print("fsck_msdos -n clean:", ok)
print(out)
fs = fsinspect.FS(path)
raw = {vkey(f[0]): (f[1], hashlib.sha256(fs.data(f[3])[:f[2]]).hexdigest())
       for f in fs.files()}
print("SUB clusters:", [f[3] for f in fs.files() if f[0] == "/SUB"])
pred = macos_misread(path)
print("predicted collisions (%d):" % len(pred), sorted(pred))

for order in ("root first", "SUB first"):
    mnt = img.mount(readonly=True)
    try:
        paths = []
        for root, ds, fns in os.walk(mnt, topdown=True):
            ds[:] = [d for d in ds if not d.startswith(".")]
            for fn in fns:
                if not fn.startswith("."):
                    paths.append(os.path.join(root, fn))
        if order == "SUB first":
            paths.sort(key=lambda p: "/SUB/" not in p)
        bad = []
        for p in paths:
            k = vkey("/" + os.path.relpath(p, mnt))
            try:
                got = (False, hashlib.sha256(open(p, "rb").read()).hexdigest())
            except IsADirectoryError:
                got = (True, "dir")
            if raw.get(k) != got:
                bad.append(k)
        print(order, ": macOS misread %d file(s):" % len(bad), bad)
        print("  all predicted:", set(bad) <= pred)
    finally:
        img.unmount()
