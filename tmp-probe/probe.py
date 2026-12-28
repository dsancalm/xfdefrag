import ctypes as C, struct, subprocess, sys, os, time
k = C.WinDLL("kernel32", use_last_error=True)
k.CreateFileW.restype = C.c_void_p
k.CreateFileW.argtypes = [C.c_wchar_p, C.c_uint32, C.c_uint32, C.c_void_p, C.c_uint32, C.c_uint32, C.c_void_p]
k.DeviceIoControl.argtypes = [C.c_void_p, C.c_uint32, C.c_void_p, C.c_uint32, C.c_void_p, C.c_uint32, C.c_void_p, C.c_void_p]
for f in ("FlushFileBuffers", "CloseHandle"): getattr(k, f).argtypes = [C.c_void_p]
k.ReadFile.argtypes = k.WriteFile.argtypes = [C.c_void_p, C.c_void_p, C.c_uint32, C.c_void_p, C.c_void_p]
k.SetFilePointerEx.argtypes = [C.c_void_p, C.c_int64, C.c_void_p, C.c_uint32]
k.VirtualAlloc.restype = C.c_void_p
k.VirtualAlloc.argtypes = [C.c_void_p, C.c_size_t, C.c_uint32, C.c_uint32]
buf = k.VirtualAlloc(None, 1 << 20, 0x3000, 4)
LOCK, DISM, DASD = 0x90018, 0x90020, 0x90083
def r(ok): return "ok" if ok else f"err {C.get_last_error()}"
def opn(p, acc, fl=0x20000000):
    h = k.CreateFileW(p, acc, 3, None, 3, fl, None)
    if h in (None, C.c_void_p(-1).value): print("   open", p, hex(acc), "err", C.get_last_error()); return None
    return h
def ctl(h, c):
    n = C.c_uint32(); return r(k.DeviceIoControl(h, c, None, 0, None, 0, C.byref(n), None))
def rd(h, off, n=4096):
    k.SetFilePointerEx(h, off, None, 0); g = C.c_uint32()
    ok = k.ReadFile(h, buf, n, C.byref(g), None); return (r(ok), C.string_at(buf, n))
def wr(h, off, b):
    k.SetFilePointerEx(h, off, None, 0); g = C.c_uint32(); C.memmove(buf, b, len(b))
    return r(k.WriteFile(h, buf, len(b), C.byref(g), None))
def disk(h):
    o = C.create_string_buffer(12); n = C.c_uint32()
    k.DeviceIoControl(h, 0x2D1080, None, 0, o, 12, C.byref(n), None); return struct.unpack("<III", o.raw)[1]
def dp(*l):
    p = subprocess.run(["diskpart"], input="\n".join(l) + "\nexit\n", capture_output=True, text=True)
    if p.returncode: sys.exit(p.stdout)
for fs, f in {"exFAT": "fs=exfat", "FAT": "fs=fat32 unit=4096", "NTFS": "fs=ntfs"}.items():
    v = rf"D:\p{fs}.vhd"
    dp(f"create vdisk file={v} maximum=400 type=fixed", f"select vdisk file={v}", "attach vdisk", "convert mbr", "create partition primary", f"format {f} quick label=LAB", "assign letter=V")
    for dismount in (False, True):
        for through in (0, 0x80000000):
            open(r"V:\HELLO.TXT", "w").write("x" * 5000); os.path.getsize(r"V:\HELLO.TXT"); os.listdir("V:\\")
            time.sleep(1)
            print(fs, "dismount" if dismount else "lock only", hex(through))
            h = opn(r"\\.\V:", 0xC0000000, 0x20000000 | through)
            print("  dasd", ctl(h, DASD)); 
            for i in range(10):
                l = ctl(h, LOCK)
                if l == "ok": break
                time.sleep(.5)
            print("  lock", l)
            if dismount: print("  dismount", ctl(h, DISM))
            pats = {"exFAT": b"\x83\x03" + "LAB".encode("utf-16le"), "FAT": b"LAB        \x08", "NTFS": "LAB".encode("utf-16le")}
            done = 0
            for off in range(0, 200 << 20, 1 << 20):
                s, b = rd(h, off, 1 << 20)
                if s != "ok": print("  read", off, s); break
                i = b.find(pats[fs])
                while i >= 0:
                    j = b.find(b"L", i); a = i & ~4095; q = bytearray(b[a:a + 4096]); q[j - a] = 90; done += 1
                    print("  write", off + a, wr(h, off + a, bytes(q)))
                    i = b.find(pats[fs], i + 1)
                if done: break
            print("  written", done)
            print("  flush volume", r(k.FlushFileBuffers(h)))
            n = disk(h)
            for acc in (0x40000000, 0x100004):
                p = opn(rf"\\.\PhysicalDrive{n}", acc, 0)
                if p:
                    print("  flush disk", hex(acc), r(k.FlushFileBuffers(p)))
                    if acc != 0x40000000: print("  write disk", wr(p, 300 << 20, b"\0" * 4096), "at 0", wr(p, 0, b"\0" * 4096))
                    k.CloseHandle(p)
            print("  other open", opn(r"\\.\V:", 0x80000000))
            k.CloseHandle(h)
            for i in range(20):
                try: print("  then", os.listdir("V:\\")); break
                except OSError as e: print("  ", e); time.sleep(.5)
            print("  label", subprocess.run("vol V:", shell=True, capture_output=True, text=True).stdout.split("\n")[0])
            dp("select volume V", f"format {f} quick label=LAB")
    dp(f"select vdisk file={v}", "detach vdisk")
