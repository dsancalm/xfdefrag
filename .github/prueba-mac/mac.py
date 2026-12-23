#!/usr/bin/env python3
"""Mide en un Mac: mac.py {tauri|slint} EJECUTABLE IMAGEN SALIDA [VAR=valor …]
Memoria: phys_footprint (lo que enseña el Monitor de Actividad), con los procesos de WebKit. CPU: % de un núcleo."""
import json, os, re, subprocess, sys, time, shutil
kind, app, image, out = sys.argv[1:5]
os.makedirs(out, exist_ok=True)
env = dict(os.environ, LANG="es_ES.UTF-8", **dict(a.split("=", 1) for a in sys.argv[5:]))
img = "/tmp/prueba.img"; shutil.copy(image, img)
sh = lambda *a: subprocess.run(a, capture_output=True, text=True)
def procs(pid):
    ps = {pid: "app"}
    for l in sh("ps", "-axo", "pid=,comm=").stdout.splitlines():
        p, c = l.split(None, 1)
        if kind == "tauri" and "com.apple.WebKit" in c: ps[int(p)] = c.rsplit(".", 1)[-1]
    return ps
def cpu(ps):
    t = 0
    for p in ps:
        v = sh("ps", "-o", "time=", "-p", str(p)).stdout.strip()
        if v: m, s = v.rsplit(":", 1); t += float(s) + 60 * int(m.split(":")[-1])
    return t
def mem(p):
    m = re.search(r"phys_footprint: ([\d.]+) (\w+)", sh("sudo", "footprint", "-p", str(p)).stdout)
    return round(float(m[1]) * {"B": 1e-6, "KB": 1e-3, "MB": 1, "GB": 1e3}[m[2]], 1) if m else None
res = {}
def measure(pid, label, t):
    ps = procs(pid); c, t0 = cpu(ps), time.time(); time.sleep(t); c = 100 * (cpu(ps) - c) / (time.time() - t0)
    m = {f"{n} {p}": mem(p) for p, n in ps.items()}
    res[label] = dict(cpu=round(c, 1), mb=round(sum(v or 0 for v in m.values()), 1), por_proceso=m); print(label, res[label], flush=True)
    sh("screencapture", "-x", f"{out}/{label}.png")
def osa(s):
    r = sh("osascript", "-e", s)
    if r.returncode: print("osascript:", r.stderr.strip(), flush=True)
    return r.stdout.strip()
def start(**kw):
    return subprocess.Popen([app], env=dict(env, **kw), stderr=open(f"{out}/err.txt", "a"))

p = start(); time.sleep(6)
measure(p.pid, "unidades", 8)
ev = f'tell application "System Events" to tell (first process whose unix id is {p.pid})\n'
pos = re.findall(r"-?\d+", osa(ev + 'get position of window 1\nend tell')) or [0, 0]
size = re.findall(r"\d+", osa(ev + 'get size of window 1\nend tell')) or [1040, 708]
print("ventana", pos, size)
x0, y0 = int(pos[0]), int(pos[1]) + int(size[1]) - 680
def click(x, y): sh("cliclick", f"c:{x0 + x},{y0 + y}")
shot = lambda n: sh("screencapture", "-x", f"{out}/{n}.png")
key = lambda k: osa(ev + f"set frontmost to true\ndelay 0.3\n{k}\nend tell")
if kind == "slint":
    osa(ev + "get entire contents of window 1\nend tell"); time.sleep(2)
    print("árbol:", osa(ev + "get entire contents of window 1\nend tell")[:3000], flush=True)
    print("nombres:", osa(ev + "set r to {}\nrepeat with e in (entire contents of window 1)\ntry\nset end of r to (role of e & \":\" & (description of e as text) & \":\" & (name of e as text))\nend try\nend repeat\nreturn r\nend tell")[:3000], flush=True)
click(*map(int, ("140,406" if kind == "slint" else "140,383").split(","))); time.sleep(2); shot("dialogo")
key('keystroke "g" using {command down, shift down}\ndelay 1\nkeystroke "' + img + '"\ndelay 1\nkey code 36\ndelay 1\nkey code 36')
time.sleep(5); measure(p.pid, "analisis", 5)
if kind == "slint":
    click(836, 626); time.sleep(2); click(837, 342); time.sleep(.5)
    for k in "axvv": key(f'keystroke "{k}" using command down')
    time.sleep(1); shot("nombre"); click(55, 30); time.sleep(2)
click(691, 446); time.sleep(.5); shot("casilla"); click(852, 534); time.sleep(4); shot("plan"); click(852, 622)
time.sleep(3); measure(p.pid, "trabajo", 12)
if kind == "slint":
    key('keystroke "q" using command down'); time.sleep(1.5)
    print("Cmd+Q a mitad de trabajo:", "sigue abierta" if p.poll() is None else f"se cerró, código {p.returncode}", flush=True); shot("cmd-q")
    key("key code 53"); time.sleep(1); shot("seguir")
    key('keystroke "w" using command down'); time.sleep(1.5); print("Cmd+W a mitad de trabajo:", "sigue abierta" if p.poll() is None else f"se cerró, código {p.returncode}", flush=True); shot("cmd-w"); key("key code 53"); time.sleep(1)
    print("menús:", osa(ev + "get name of every menu item of menu 1 of every menu bar item of menu bar 1\nend tell"), flush=True)
    osa('tell application "System Events" to tell appearance preferences to set dark mode to true'); time.sleep(2); shot("oscuro")
    t0 = time.time()
    r = sh("swift", "-e", f"import AppKit; print(NSRunningApplication(processIdentifier: {p.pid})?.terminate() ?? false)")
    try: print("salir desde el Dock:", r.stdout.strip(), "código", p.wait(20), f"{time.time() - t0:.1f} s", flush=True)
    except subprocess.TimeoutExpired: print("salir desde el Dock: sigue abierta", flush=True)
    r = subprocess.run([os.environ["MOTOR"], "check", img], input="", capture_output=True, text=True); print("imagen después:", r.returncode, r.stdout[-700:], r.stderr[-300:], flush=True)
    # sin trabajo: el aspa cierra y la app acaba
    osa('tell application "System Events" to tell appearance preferences to set dark mode to false')
    p = start(); time.sleep(8); shot("segunda"); ev = f'tell application "System Events" to tell (first process whose unix id is {p.pid})\n'; key('keystroke "q" using command down'); 
    try: print("Cmd+Q sin trabajo: código", p.wait(10), flush=True)
    except subprocess.TimeoutExpired: print("Cmd+Q sin trabajo: sigue abierta", flush=True)
p.poll() is None and p.kill()
json.dump(res, open(f"{out}/medidas.json", "w"), indent=1)
