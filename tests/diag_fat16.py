# TEMPORARY diagnostic (macOS CI): compare what macOS reads with the raw image
import glob, hashlib, os, re, subprocess, sys, struct, unicodedata
sys.path.insert(0, os.path.dirname(__file__))
import fsinspect

def key(p):
    return unicodedata.normalize("NFC", p).lower()

def sfn_dump(img, fs):
    raw = open(img, "rb").read()
    b = raw[:512]
    ss = struct.unpack_from("<H", b, 11)[0]; rsvd = struct.unpack_from("<H", b, 14)[0]
    nf = b[16]; rootents = struct.unpack_from("<H", b, 17)[0]; fsz = struct.unpack_from("<H", b, 22)[0]
    roff = (rsvd + nf * fsz) * ss
    dirs = {"/": raw[roff:roff + rootents * 32]}
    for f in fs.files():
        if f[1]:
            dirs[f[0]] = fs.data(f[3])
    for d, data in dirs.items():
        seen = {}
        for i in range(0, len(data), 32):
            e = data[i:i + 32]
            if e[0] == 0:
                break
            if e[0] == 0xE5 or e[11] == 0x0F:
                continue
            n = e[:11]
            cl = struct.unpack_from("<H", e, 26)[0]; sz = struct.unpack_from("<I", e, 28)[0]
            if n in seen:
                print("  DUPLICATE SFN in", d, n, "at", seen[n], "and", i // 32)
            seen[n] = i // 32
            if d == "/Growing Folder" or (d == "/" and (b"DISK" in n or b"README" in n or b"XFDEF" in n)):
                print("  ", d, i // 32, n, "attr", hex(e[11]), "nt", hex(e[12]), "cl", cl, "hi", struct.unpack_from("<H", e, 20)[0], "size", sz)

imgs = sorted(glob.glob(sys.argv[1] + "/**/*.img", recursive=True) +
              glob.glob(sys.argv[1] + "/**/*.img.orig", recursive=True))
for img in imgs:
    print("=====", img)
    fs = fsinspect.FS(img)
    rawfiles = {key(f[0]): (f[2], hashlib.sha256(fs.data(f[3])[:f[2]]).hexdigest(), f[3][:1])
                for f in fs.files() if not f[1]}
    sfn_dump(img, fs)
    for mode in ("ro", "rw"):
        args = ["hdiutil", "attach", "-imagekey", "diskimage-class=CRawDiskImage", "-nomount", img]
        if mode == "ro":
            args.insert(2, "-readonly")
        out = subprocess.run(args, capture_output=True, text=True).stdout
        dev = re.search(r"(/dev/disk\d+)", out).group(1)
        subprocess.run(["diskutil", "mount"] + (["readOnly"] if mode == "ro" else []) + [dev], capture_output=True)
        mo = subprocess.run(["mount"], capture_output=True, text=True).stdout
        m = re.search(re.escape(dev) + r"\S* on (.*?) \(", mo)
        try:
            if not m:
                print(mode, "mount failed"); continue
            mnt = m.group(1)
            bad = 0
            for root, ds, fns in os.walk(mnt):
                ds[:] = [x for x in ds if not x.startswith(".")]
                for fn in fns:
                    if fn.startswith("."):
                        continue
                    p = os.path.join(root, fn)
                    rel = "/" + os.path.relpath(p, mnt)
                    if os.path.isdir(p): continue
                    data = open(p, "rb").read()
                    r = rawfiles.get(key(rel))
                    if r is None:
                        print(mode, "NOT IN RAW", rel); bad += 1; continue
                    if (len(data), hashlib.sha256(data).hexdigest()) != r[:2]:
                        bad += 1
                        print(mode, "DIFF", rel, "raw size", r[0], "first cl", r[2], "os size", len(data),
                              "os stat size", os.stat(p).st_size)
            print(mode, "mismatching files:", bad)
        finally:
            subprocess.run(["hdiutil", "detach", dev], capture_output=True)
