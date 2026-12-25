#!/usr/bin/env python3
"""Recorre la app en un Mac como una persona: mac.py EJECUTABLE IMÁGENES SALIDA [claro|oscuro] [corto]
Con las unidades conectadas de verdad (imágenes de disco crudas), capturas de
cada pantalla y vídeo de lo que se mueve."""
import json, os, re, subprocess, sys, time, shutil
app, images, out, theme = [*map(os.path.abspath, sys.argv[1:4]), sys.argv[4]]
short = "corto" in sys.argv
here, tmp = os.path.dirname(os.path.abspath(__file__)), f"/tmp/prueba-{theme}"
os.makedirs(out, exist_ok=True); shutil.rmtree(tmp, ignore_errors=True); os.makedirs(tmp)
ax_bin = "/tmp/ax"
if not os.path.exists(ax_bin): subprocess.run(["swiftc", "-O", "-o", ax_bin, f"{here}/ax.swift"], check=True)
sh = lambda *a: subprocess.run(a, capture_output=True, text=True)
sh("osascript", "-e", 'tell application "System Events" to tell appearance preferences to set dark mode to ' + ("true" if theme == "oscuro" else "false"))
P = AX = None; T0 = time.time(); LAST = None; NOTES = []
def note(*a): s = f"[{time.time() - T0:6.1f}] " + " ".join(map(str, a)); print(s, flush=True); NOTES.append(s)

def ax(*a):
    AX.stdin.write(" ".join(map(str, a)) + "\n"); AX.stdin.flush(); return json.loads(AX.stdout.readline() or "[]")
def start(**kw):
    global P, AX
    env = dict(os.environ, XFDEFRAG_STATE_DIR=f"{tmp}/journal", DYLD_INSERT_LIBRARIES="/tmp/lento.dylib", XFDEFRAG_SLOW_US="1500", **kw)
    P = subprocess.Popen([app], env=env, stderr=open(f"{out}/err.txt", "a"))
    AX = subprocess.Popen([ax_bin, str(P.pid)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def stop():
    P.terminate(); P.wait(20); AX.kill(); sh("diskutil", "list")
name = lambda n: " | ".join(n[k] for k in ("title", "desc", "value", "help") if n.get(k))
def nodes(): return [n for n in ax("dump") if n.get("role") != "AXMenuBar"]
def text(): return "\n".join(filter(None, map(name, nodes())))
def wait(f, t=60, what="?"):
    end = time.time() + t
    while time.time() < end:
        if P.poll() is not None: raise SystemExit(f"la app se cerró sola: {P.returncode}")
        v = f()
        if v: return v
        time.sleep(.15)
    shot("FALLO-" + re.sub(r"\W+", "-", what)[:30]); print(text()); raise TimeoutError(what)
def see(s, t=60): return wait(lambda: s in text(), t, s)
def find(s, role=None): return next((n for n in nodes() if s in name(n) and n["on"] and (role in n["role"] if role else n["role"] in ("AXButton", "AXCheckBox", "AXRadioButton", "AXPopUpButton", "AXComboBox", "AXTextField", "AXDisclosureTriangle", "AXLink"))), None)
def click(s, role=None, t=15):
    def still():
        a = find(s, role); time.sleep(.2); b = find(s, role); return b if a and b and a["box"] == b["box"] else None
    x, y, w, h = wait(still, t, f"botón {s}")["box"]; ax("click", x + w / 2, y + h / 2)
def window(): return next(n for n in nodes() if n["role"] == "AXWindow")["box"]
def shot(n, settle=0):
    time.sleep(settle)
    try: x, y, w, h = window()
    except StopIteration: x, y, w, h = 0, 0, 1200, 800
    sh("screencapture", "-x", "-R", f"{x:.0f},{y:.0f},{w:.0f},{h:.0f}", f"{out}/{n}.png"); note("captura", n)
def video(n, secs):
    """Empieza a grabar y vuelve cuando ya graba; se acaba solo."""
    p = subprocess.Popen(["screencapture", "-x", "-v", "-V", str(secs), f"{out}/{n}.mov"], stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL); time.sleep(1.2); note("vídeo", n); return p
def procs():
    """La app y, si es la 1.6.9, los procesos de WebKit que dibujan su ventana."""
    web = [l.split()[0] for l in sh("ps", "-axo", "pid=,comm=").stdout.splitlines() if "com.apple.WebKit" in l]
    return [str(P.pid)] + web
def cpu():
    t = 0
    for p in procs():
        v = sh("ps", "-o", "time=", "-p", p).stdout.strip()
        if v: m, s = v.rsplit(":", 1); t += float(s) + 60 * int(m.split(":")[-1])
    return t
RES = {}
def measure(label, t):
    c, t0 = cpu(), time.time(); time.sleep(t); c = 100 * (cpu() - c) / (time.time() - t0)
    m = [re.search(r"phys_footprint: ([\d.]+) (\w+)", sh("sudo", "footprint", "-p", p).stdout) for p in procs()]
    RES[label] = dict(cpu=round(c, 1), mb=[f"{x[1]} {x[2]}" for x in m if x]); note("medida", label, RES[label])
    if c > 3: sh("sample", str(P.pid), "2", "-file", f"{out}/muestra-{label}.txt")
DEVS = []
def attach(img, mount=True):
    f = f"{tmp}/{img}"; shutil.copy(f"{images}/{img}", f)
    r = sh("hdiutil", "attach", "-imagekey", "diskimage-class=CRawDiskImage", *([] if mount else ["-nomount"]), f); note(r.stdout.strip(), r.stderr.strip()); DEVS.append(r.stdout.split()[0] if r.stdout else ""); return DEVS[-1]
def paste(s):
    """Pega con ⌘V; si no entra, lo dice y lo escribe."""
    subprocess.run(["pbcopy"], input=s, text=True); ax("key", 9, 1); time.sleep(.6); subprocess.run(["pbcopy"], input="nada", text=True); ax("key", 0, 1); time.sleep(.3); ax("key", 8, 1); time.sleep(.5)
    got = sh("pbpaste").stdout; note("⌘V en el panel:", got == s, got[-40:])
    if got != s: ax("type", s)
def pick(path):
    time.sleep(2); shot("dialogo-archivos") if not os.path.exists(f"{out}/dialogo-archivos.png") else None
    ax("key", 5, 3); time.sleep(1.2); paste(path); time.sleep(.8); ax("key", 36, 0); time.sleep(1); ax("key", 36, 0); time.sleep(1)

def main():
    if os.path.isdir(f"{images}/journal"): shutil.copytree(f"{images}/journal", f"{tmp}/journal")
    attach("pendrive.img"); attach("sd.img"); attach("interrupted.img", False)
    v = video("01-primera-apertura", 7); start(); v.wait(); ax("front"); see("PENDRIVE", 30); shot("01-unidades"); measure("unidades", 5)
    if theme == "claro": open(f"{out}/arbol.txt", "w").write("\n".join(f"{n['role']} {name(n)} {n['box']}" for n in nodes()))
    for m in ax("menu"): note("menú", m)
    v = video("02-analisis", 7); click("PENDRIVE"); v.wait(); see("Los más troceados"); shot("02-analisis"); measure("analisis-quieto", 4)
    for w, h in ((900, 640), (1500, 950)): ax("size", w, h); shot(f"02-analisis-{w}", 1.5)
    ax("size", 1080, 740)
    v = video("03-copiar", 7); click("Copiar archivos en una pieza"); see("Carpeta de destino"); v.wait(); shot("03-copiar")
    src = f"{tmp}/pelicula.mkv"; open(src, "wb").write(os.urandom(150_000)); click("Elegir archivos"); pick(src)
    v = video("04-huecos", 7); see("cabe", 30); v.wait(); shot("04-huecos")
    m = next(n for n in nodes() if "Mapa de cl" in name(n))["box"]; note("mapa", m)
    v = video("04b-pasar-por-el-mapa", 6)
    for i in range(24): ax("move", m[0] + m[2] * (i + .5) / 24, m[1] + m[3] * .4); time.sleep(.12)
    v.wait(); before = text()
    for k in range(40):
        ax("click", m[0] + m[2] * (.99 - k * .02), m[1] + m[3] * .5); time.sleep(.3)
        if text() != before: break
    note("clics hasta un hueco:", k + 1); shot("04c-otro-hueco", 1)
    if "mini" in sys.argv: return stop()
    time.sleep(.6); click("Copiar en una pieza"); v = video("05-copiando", 5); v.wait(); see("Copiado en una pieza", 200); shot("05-copiado", 1)
    click("Analizar otra vez"); see("Agrupar también", 60); click("Agrupar también"); shot("06-agrupar", 1); click("Desfragmentar…"); see("Revisa el plan"); shot("06-plan", 1)
    time.sleep(.6); click("Desfragmentar ahora"); time.sleep(3); v = video("07-desfragmentando", 8); v.wait(); shot("07-desfragmentando"); measure("desfragmentando", 10)
    if short: click("Detener"); see("Detenido", 60); shot("07b-detenido", 1)
    else: see("Analizar otra vez", 400); shot("08-resultado", 1.5)
    click("Unidades"); see("SD_CAMARA", 60); shot("01b-unidades-otra-vez", 1)
    click("FOTOS"); see("repararla", 60); shot("09-reparar", 1); click("Reparar ahora"); see("Unidad reparada", 120); shot("09b-reparada", 1)
    click("Unidades"); see("SD_CAMARA"); click("SD_CAMARA"); see("Formatear…"); time.sleep(1); click("Formatear…"); see("Sistema de archivos"); shot("10-formatear", 1.5)
    f = find("", "AXTextField")
    if f and "nueva" in sys.argv:
        x, y, w, h = f["box"]; ax("click", x + w / 2, y + h / 2); time.sleep(.4); ax("key", 0, 1); ax("type", "ABC"); time.sleep(.4); ax("key", 0, 1); ax("key", 8, 1); time.sleep(.3); ax("key", 9, 1); ax("key", 9, 1); time.sleep(.5)
        note("⌘A ⌘C ⌘V ⌘V en el nombre:", name(find("", "AXTextField"))); shot("10e-nombre")
    c = find("", "AXPopUpButton") or find("", "AXComboBox")
    if c: x, y, w, h = c["box"]; ax("click", x + w / 2, y + h / 2); shot("10b-tamanos", .8); ax("key", 53, 0); time.sleep(.5)
    click("Formatear…"); see("¿Borrar todo"); shot("10c-confirmar", .8); click("Borrar y formatear"); see("Unidad formateada", 120); shot("10d-formateada", 1.5)
    click("Unidades"); see("PENDRIVE")
    b = find("licencia") or find("Licencia")
    if b: click(name(b).split(" | ")[0]); shot("11-licencias", 1.5); ax("key", 53, 0)
    stop()
    # un disco duro externo: cada lectura tarda
    start(XFDEFRAG_SLOW_READ_US="600000"); see("PENDRIVE", 30); ax("front"); v = video("12-disco-lento", 12); click("PENDRIVE"); time.sleep(1.5); shot("12-disco-lento-leyendo"); v.wait(); see("Agrupar también", 200); shot("12b-disco-lento", 1)
    if "nueva" in sys.argv:
        click("Analizar otra vez"); time.sleep(2); shot("12c-releyendo"); t = time.time(); click("Cancelar"); see("Elige una unidad", 60); note("cancelar", round(time.time() - t, 1)); shot("12d-cancelado", 1); see("PENDRIVE", 30)
        click("PENDRIVE"); time.sleep(2); t = time.time(); P.terminate(); P.wait(60); note("cerrar leyendo", round(time.time() - t, 1)); return
    stop()
try: main()
except BaseException as e: note("ERROR", repr(e)); shot("ERROR"); raise
finally:
    if P and P.poll() is None: P.kill()
    for d in DEVS: note(sh("hdiutil", "detach", "-force", d).stderr.strip()) if d else None
    open(f"{out}/notas.txt", "w").write("\n".join(NOTES) + "\n" + json.dumps(RES, indent=1))
