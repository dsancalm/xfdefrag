# TEMPORARY diagnostic (macOS CI): where does the OS read differ from the raw image?
import glob, os, re, subprocess, sys, struct
sys.path.insert(0, os.path.dirname(__file__))
import fsinspect
for img in sorted(glob.glob(sys.argv[1] + "/**/*.img", recursive=True)):
    print("=====", img, os.path.getsize(img))
    fs = fsinspect.FS(img)
    print("kind", fs.kind, "cs", fs.cs, "ncl", fs.ncl, "heap", fs.heap)
    b = open(img, "rb").read(512)
    print("boot: ss", struct.unpack_from("<H", b, 11)[0], "spc", b[13], "rsvd", struct.unpack_from("<H", b, 14)[0],
          "nfats", b[16], "rootents", struct.unpack_from("<H", b, 17)[0], "tot16", struct.unpack_from("<H", b, 19)[0],
          "fatsz", struct.unpack_from("<H", b, 22)[0], "tot32", struct.unpack_from("<I", b, 32)[0], "state", hex(b[37]))
    # compare FAT copies
    ss = struct.unpack_from("<H", b, 11)[0]; rsvd = struct.unpack_from("<H", b, 14)[0]; fsz = struct.unpack_from("<H", b, 22)[0] or struct.unpack_from("<I", b, 36)[0]
    raw = open(img, "rb").read()
    f0 = raw[rsvd*ss:(rsvd+fsz)*ss]; f1 = raw[(rsvd+fsz)*ss:(rsvd+2*fsz)*ss]
    print("FAT copies equal:", f0 == f1, "FAT[0:4]", f0[:4].hex(), "FAT2[0:4]", f1[:4].hex())
    files = fs.files()
    out = subprocess.run(["hdiutil", "attach", "-readonly", "-imagekey", "diskimage-class=CRawDiskImage", img],
                         capture_output=True, text=True).stdout
    print(out)
    m = re.search(r"(/dev/disk\d+)\S*\s+\S+\s+(/Volumes/.*)$", out, re.M)
    if not m:
        continue
    dev, mnt = m.group(1), m.group(2).strip()
    try:
        for f in files:
            if f[1]:
                continue
            p = os.path.join(mnt, f[0].lstrip("./").lstrip("/"))
            try:
                osd = open(p, "rb").read()
            except OSError as e:
                print("cannot read", f[0], e); continue
            rd = fs.data(f[3])[:f[2]]
            if osd != rd:
                ex = fsinspect.extents(f[3])
                i = next((k for k in range(min(len(osd), len(rd))) if osd[k] != rd[k]), min(len(osd), len(rd)))
                ci = i // fs.cs
                print("DIFF", f[0], "size", f[2], "os len", len(osd), "first diff at", i, "cluster index", ci,
                      "cluster", f[3][ci] if ci < len(f[3]) else None, "extents", ex)
                nd = sum(1 for k in range(0, min(len(osd), len(rd)), fs.cs) if osd[k:k+fs.cs] != rd[k:k+fs.cs])
                print("   differing clusters:", nd)
                blk = osd[ci*fs.cs:(ci+1)*fs.cs]
                pos = raw.find(blk[:512]) if blk else -1
                print("   OS data at that cluster found raw at", pos, "-> cluster", (pos - fs.heap)//fs.cs + 2 if pos >= fs.heap else "metadata", "zeros?", blk[:512] == bytes(512))
    finally:
        subprocess.run(["hdiutil", "detach", dev], capture_output=True)
