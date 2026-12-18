# XFDefrag, la app gráfica

Ventana para usar XFDefrag sin terminal, en Linux y macOS. Está hecha con
Tauri 2 (Rust) y Svelte 5, con componentes de shadcn-svelte y un tema propio.

La app no desfragmenta nada por sí misma: lleva dentro el programa de
terminal `xfdefrag` y lo ejecuta con `--json`, leyendo sus eventos línea a
línea (el contrato está en [docs/json.md](../docs/json.md)). Así el código que
mueve datos es uno solo y se prueba en un solo sitio.

## Compilar

Hace falta Rust (stable), Node con pnpm 10 (se ha probado con Node 22) y un
compilador de C para el programa de terminal. En Linux, además, las
bibliotecas de sistema que pide Tauri, que están en sus
[requisitos previos](https://v2.tauri.app/es/start/prerequisites/#linux).

```sh
cd gui
pnpm install
pnpm tauri dev        # ventana con recarga en caliente
pnpm tauri build      # AppImage en Linux; .app y .dmg en macOS
```

Antes de compilar la app, `scripts/cli.sh` compila el programa de terminal
desde la raíz del repositorio y lo deja en `src-tauri/binaries/` con el
nombre que espera Tauri. En macOS, `pnpm tauri build --target
universal-apple-darwin` saca una app universal (arm64 + x86_64). Con
`XFDEFRAG_CLI=/ruta/al/xfdefrag` copia ese binario en vez de compilarlo. Es lo
que hace el flujo de Release, que mete en la AppImage el binario estático de
Linux y en el `.dmg` el universal.

Comprobaciones rápidas:

```sh
pnpm check                                   # Svelte y TypeScript
cd src-tauri && cargo clippy -- -D warnings  # Rust
```

## Cómo funciona

- **Idioma**: castellano si el idioma del sistema es cualquier variante de
  español (`es`, `es-ES`, `es-MX`…), si no, inglés. Textos en
  `src/lib/i18n/`.
- **Tema**: claro u oscuro según el sistema. Los colores están en
  `src/lib/tokens.css`, que es el mismo archivo que usa la web
  (`web/css/tokens.css`). Si cambias uno, cópialo encima del otro.
- **Permiso, una vez**: al elegir una unidad, la app la abre una sola vez
  (`open_drive`) y la guarda abierta hasta volver a la lista o cerrar la
  ventana. Cada ejecución del programa de terminal la recibe con `--fd`.
  Así la app nunca se ejecuta como root y la contraseña se pide una vez por
  unidad. Si el usuario cancela, no se toca nada y la ventana vuelve a la
  lista. La app solo la suelta antes (sin montarla) cuando el volumen está sucio y
  hay que repararlo con las herramientas del sistema. Al volver a
  analizarlo, pide permiso otra vez.
- **Linux**: la lista de unidades sale de udisks2 por D-Bus. Al abrirla, la
  app la desmonta y pide a udisks2 que la abra (`OpenDevice`, que pregunta
  la contraseña con polkit).
- **macOS**: la lista sale de `xfdefrag list --json`. Al abrirla, la app
  pide el permiso con la ventana del sistema (Authorization Services, con el
  nombre de XFDefrag), la desmonta con `diskutil` y `authopen -extauth` la
  abre con ese permiso, sin preguntar nada más (`src-tauri/src/macos.rs`).
- **Parar**: el botón Detener escribe `stop` en la entrada del programa, que
  termina el movimiento en curso y sale. Si cierras la ventana mientras
  trabaja, la app pregunta antes y espera a que el programa acabe.
- **Volver a montar**: solo las unidades que la app desmontó, cuando las
  suelta: al volver a la lista o al cerrar la ventana. La pantalla de
  resultado lo avisa. No se montan mientras el volumen esté sucio o
  incoherente, tenga un trabajo interrumpido que reparar, haya dado un
  error de lectura/escritura (`io`) o del diario (`journal`), o el programa
  de terminal haya muerto a medias. Eso lo decide la parte en
  Rust (`src-tauri/src/cli.rs`), así que ningún botón de la ventana puede
  saltárselo. Es igual en Linux y en macOS.

## Pruebas de extremo a extremo

`tests/shots.py` abre la app de verdad (compilación de depuración) bajo Xvfb,
la maneja con WebDriver por todas las pantallas, comprueba qué se pidió a
udisks2 y guarda capturas al doble de resolución. Las unidades son
dispositivos loop sobre imágenes creadas con `mkimg.py`, y udisks2 es una
imitación (`tests/fake_udisks.py`) en un bus D-Bus privado. Necesita root
(losetup), Xvfb, xdotool, WebKitWebDriver, `cargo install tauri-driver` y
python3 con los módulos `dbus` y `gi`. IMÁGENES es la carpeta con las
imágenes de prueba; qué archivos lleva está al principio de `shots.py`.

```sh
pnpm tauri build --debug --no-bundle
sudo python3 tests/shots.py src-tauri/target/debug/xfdefrag-gui IMÁGENES SALIDA --lang es --theme light
```

`tests/slow_writes.c` frena las escrituras del programa de terminal para que
dé tiempo a ver el progreso y a detenerlo.
