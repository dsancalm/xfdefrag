"""Hard cases on a mounted NTFS folder: a file in thousands of pieces, sparse, compressed, streams, links."""
import os, random, shutil, subprocess, sys
root = sys.argv[1]; win = os.name == "nt"; r = random.Random(2)
os.mkdir(f"{root}/p")
for i in range(6000):
    with open(f"{root}/p/{i:05}", "wb") as f: f.write(r.randbytes(16384))
free = shutil.disk_usage(root).free
with open(f"{root}/lastre", "wb") as f:
    for _ in range((free - (4 << 20)) >> 20): f.write(bytes(1 << 20))
for i in range(0, 6000, 2): os.remove(f"{root}/p/{i:05}")
with open(f"{root}/miles de trozos.bin", "wb") as f:
    for _ in range(24): f.write(r.randbytes(1 << 20))
p = os.path.join(root, "disperso.bin"); open(p, "wb").close()
if win: subprocess.run(["fsutil", "sparse", "setflag", p], check=True)
with open(p, "r+b") as f:
    for i in range(60): f.seek(i * 1_000_000); f.write(r.randbytes(70000))
if win:
    os.mkdir(f"{root}/comp"); subprocess.run(["compact", "/c", os.path.join(root, "comp")], check=True)
    with open(f"{root}/comp/c.txt", "wb") as f:
        for i in range(400): f.write(b"hola que tal %d " % i * 3000)
    shutil.copy(sys.executable, f"{root}/wof.exe"); shutil.copy("C:/Windows/explorer.exe", f"{root}/wof2.exe")
    subprocess.run(["compact", "/c", "/exe:lzx", os.path.join(root, "wof2.exe")])
    with open(f"{root}/flujos.txt:oculto", "wb") as f: f.write(r.randbytes(900_000))
    os.mkdir(f"{root}/efs"); subprocess.run(["cipher", "/e", os.path.join(root, "efs")])
    with open(f"{root}/efs/secreto.bin", "wb") as f: f.write(r.randbytes(700_000))
    os.link(f"{root}/miles de trozos.bin", f"{root}/enlace.bin")
os.remove(f"{root}/lastre")
