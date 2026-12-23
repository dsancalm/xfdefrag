#!/usr/bin/env python3
"""Mide la app de hoy y el prototipo en las mismas condiciones (Xvfb, 2×, unidad de prueba, escrituras lentas).
    linux.py {tauri|slint} APP IMÁGENES SALIDA [VAR=valor …]
Memoria: PSS (lo compartido se reparte) y USS (solo suyo) del proceso y de sus hijos. CPU: % de un núcleo."""
import os, subprocess, sys, time, json
from types import SimpleNamespace
HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "../../../gui/tests"))
import shots
from PIL import ImageGrab
kind, app, images, out = sys.argv[1:5]
os.makedirs(out, exist_ok=True)
e = shots.Env(SimpleNamespace(app=app, images=images, out=out, lang="es", theme="light"))
HZ = os.sysconf("SC_CLK_TCK")
DRIVE = (250, 150)
SKIP = ("tauri-driver", "WebKitWebDriver", "WebKitWebDriv", "dbus-daemon", "dbus-launch")

def tree(root):
    kids, name = {}, {}
    for p in filter(str.isdigit, os.listdir("/proc")):
        try:
            f = open(f"/proc/{p}/stat").read()
        except OSError:
            continue
        name[int(p)] = f[f.index("(") + 1:f.rindex(")")]
        kids.setdefault(int(f[f.rindex(")") + 2:].split()[1]), []).append(int(p))
    todo, seen = [root], []
    while todo:
        p = todo.pop(); seen.append(p); todo += kids.get(p, [])
    return {p: name[p] for p in seen if p in name and not name[p].startswith(SKIP)}

def mem(ps):
    r = {}
    for p, n in ps.items():
        t = dict(l.split(":") for l in open(f"/proc/{p}/smaps_rollup").read().splitlines()[1:])
        kb = lambda k: int(t[k].split()[0]) / 1024
        a = r.setdefault(n, [0, 0]); a[0] += kb("Pss"); a[1] += kb("Private_Clean") + kb("Private_Dirty")
    return r

def cpu(ps):
    r = 0
    for p in ps:
        v = open(f"/proc/{p}/stat").read(); v = v[v.rindex(")") + 2:].split(); r += int(v[11]) + int(v[12])
    return r

def measure(root, label, t):
    ps = tree(root); c0, t0 = cpu(ps), time.time(); time.sleep(t)
    c = 100 * (cpu(ps) - c0) / HZ / (time.time() - t0); m = mem(ps)
    res[label] = dict(cpu=round(c, 1), pss=round(sum(a[0] for a in m.values())), uss=round(sum(a[1] for a in m.values())),
                      por_proceso={k: round(a[0]) for k, a in m.items()})
    print(label, res[label], flush=True)

def shot(n):
    ImageGrab.grab(xdisplay=":77").crop((0, 0, 2080, 1360)).save(f"{out}/{n}.png")

def first_text(t0):
    """Hasta que se ve texto: píxeles casi negros en la ventana."""
    while time.time() - t0 < 20:
        im = ImageGrab.grab((0, 0, 2080, 1360), xdisplay=":77").convert("L").resize((520, 340), 0)
        h = im.histogram()
        if h[0] < 176000 * .5 and sum(h[20:60]) > 60:
            return round((time.time() - t0) * 1000)
    return None

res = {}
try:
    e.setup()
    for v in sys.argv[5:]:
        k, x = v.split("=", 1)
        if x: e.env[k] = x
        else: e.env.pop(k, None)
    e.env["SLINT_SCALE_FACTOR"] = "2"
    pen = e.loop("pendrive.img")
    e.udisks([{"device": pen, "removable": True, "mounted_at": "/media/usuario/PENDRIVE"}])
    time.sleep(.5)
    starts = []
    for _ in range(5):
        t0 = time.time(); p = subprocess.Popen([app], env=e.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        starts.append(first_text(t0)); time.sleep(.6); p.terminate(); p.wait(); time.sleep(.3)
    res["arranque_ms"] = starts; print("arranque ms", starts, flush=True)
    if kind == "tauri":
        # con clics de verdad: WebDriver le añade trabajo al proceso web
        click = lambda x, y: subprocess.run(["xdotool", "mousemove", str(2 * x), str(2 * y), "click", "1"], env=e.env, check=True)
        p = e.start([app], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); root = p.pid
        time.sleep(3); measure(root, "unidades", 5); shot("1-unidades")
        click(*DRIVE); time.sleep(4); measure(root, "analisis", 5); shot("2-analisis")
        click(708, 446); time.sleep(.3); click(852, 534); time.sleep(3); shot("2b-plan"); click(852, 622)
        time.sleep(3); measure(root, "trabajo", 12); shot("3-trabajo")
    else:
        p = e.start([app], stderr=subprocess.DEVNULL); time.sleep(3); measure(p.pid, "unidades", 5); shot("1-unidades")
        p.terminate(); p.wait(); e.procs.remove(p)
        e.env.update(PROTO_IMAGE=pen, PROTO_AUTO="10")
        p = e.start([app], stderr=subprocess.DEVNULL); time.sleep(4); measure(p.pid, "analisis", 5); shot("2-analisis")
        time.sleep(5); measure(p.pid, "trabajo", 12); shot("3-trabajo")
    json.dump(res, open(out + "/medidas.json", "w"), indent=1, ensure_ascii=False)
finally:
    e.teardown()
