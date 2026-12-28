"""Fill a mounted folder so that the big files end up in pieces; print hashes."""
import hashlib, os, random, sys
def fill(root, small=600, big=12, bigsize=3_000_000, seed=1):
    r = random.Random(seed)
    for i in range(small):
        with open(f"{root}/s{i:05}.bin", "wb") as f: f.write(r.randbytes(r.randint(4000, 60000)))
    for i in range(0, small, 2): os.remove(f"{root}/s{i:05}.bin")
    os.makedirs(f"{root}/carpeta con ñ/dentro", exist_ok=True)
    fs = [open(f"{root}/carpeta con ñ/dentro/grande{i:02}.dat", "wb") for i in range(big)]
    for _ in range(bigsize // 50000):
        for f in fs: f.write(r.randbytes(50000)); f.flush(); os.fsync(f.fileno())
    for f in fs: f.close()
    open(f"{root}/diminuto.txt", "w").write("residente")
    open(f"{root}/vacio.txt", "w").close()
def sums(root):
    out = {}
    for d, _, fs in os.walk(root):
        if "System Volume Information" in d or "$RECYCLE" in d: continue
        for f in fs:
            p = os.path.join(d, f)
            try: h = hashlib.sha256(open(p, "rb").read()).hexdigest()
            except OSError as e: h = f"unreadable ({e.strerror})"
            out[os.path.relpath(p, root).replace("\\", "/")] = h
    return out
if __name__ == "__main__":
    if sys.argv[1] == "fill": fill(sys.argv[2], *(int(x) for x in sys.argv[3:]))
    else:
        for k, v in sorted(sums(sys.argv[2]).items()): sys.stdout.buffer.write(f"{v}  {k}\n".encode())
