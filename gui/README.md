# XFDefrag, la app gráfica

Ventana para usar XFDefrag sin terminal, en Linux y macOS. Está hecha con
Tauri 2 (Rust) y Svelte 5, con componentes de shadcn-svelte y un tema propio.

El trabajo lo hace el motor en Rust ([rust/engine](../rust/engine),
`xfdefrag-engine`), que la app lleva enlazado y ejecuta en su mismo proceso:
recibe los mismos argumentos que el antiguo programa de terminal con
`--json` y devuelve los mismos eventos, que la app pasa a la ventana tal
cual (el contrato está en la documentación del crate,
`rust/engine/src/lib.rs`). Así el código que mueve datos es uno solo y se
prueba en un solo sitio.

## Compilar

Hace falta Rust (stable, instalado con [rustup](https://rustup.rs), que trae los
avisos de licencia que la app enseña) y Node con pnpm 10 (se ha probado con Node 22). En
Linux, además, las bibliotecas de sistema que pide Tauri, que están en sus
[requisitos previos](https://v2.tauri.app/es/start/prerequisites/#linux).

```sh
cd gui
pnpm install
pnpm tauri dev        # ventana con recarga en caliente
pnpm tauri build      # AppImage en Linux; .app y .dmg en macOS
```

El motor se compila con la app, como una dependencia más. En macOS,
`pnpm tauri build --target universal-apple-darwin` saca una app universal
(arm64 + x86_64).

Comprobaciones rápidas:

```sh
pnpm check                                                 # Svelte y TypeScript
pnpm test                                                  # mapa, cola y estado de la ventana
cd src-tauri && cargo clippy --all-targets -- -D warnings  # Rust
cargo test
```

Con `XFD_ENGINE` (la ruta de `xfdefrag-json`) y `XFD_IMAGE` (una imagen de
`rust/eq/mkimg.py`), `pnpm test` desfragmenta y copia además con el motor de verdad.

## Cómo funciona

- **Idioma**: castellano si el idioma del sistema es cualquier variante de
  español (`es`, `es-ES`, `es-MX`…), si no, inglés. Textos en
  `src/lib/i18n/`.
- **Tema**: claro u oscuro según el sistema. Los colores están en
  `src/lib/tokens.css`, que es el mismo archivo que usa la web
  (`web/css/tokens.css`). Si cambias uno, cópialo encima del otro.
- **Permiso, una vez**: al elegir una unidad, la app la abre una sola vez
  (`open_drive`) y la guarda abierta hasta volver a la lista o cerrar la
  ventana. Cada ejecución del motor la recibe con `--fd` y trabaja con una
  copia del descriptor. Así la app nunca se ejecuta como root y la contraseña se pide una vez por
  unidad. Si el usuario cancela, no se toca nada y la ventana vuelve a la
  lista. La app solo la suelta antes (sin montarla) cuando el volumen está sucio y
  hay que repararlo con las herramientas del sistema. Al volver a
  analizarlo, pide permiso otra vez.
- **Linux**: la lista de unidades sale de udisks2 por D-Bus. Al abrirla, la
  app la desmonta y pide a udisks2 que la abra (`OpenDevice`, que pregunta
  la contraseña con polkit).
- **La lista se refresca sola**: mientras está en pantalla se lee cada 3 segundos, contados desde
  que acaba la lectura anterior (`watchDrives` en `src/lib/app.svelte.ts`, ADR-026). No hay botón
  de actualizar.
- **macOS**: la lista sale de la orden `list` del motor. Al abrirla, la app
  pide el permiso con la ventana del sistema (Authorization Services, con el
  nombre de XFDefrag), la desmonta con `diskutil` y `authopen -extauth` la
  abre con ese permiso, sin preguntar nada más (`src-tauri/src/macos.rs`).
- **Parar**: el botón Detener activa la parada del motor (`RunOpts::stop`),
  que abandona el movimiento en curso (o lo termina, si ya escribía el
  cambio) y acaba. Si cierras la ventana mientras trabaja, la app pregunta
  antes y espera a que el motor acabe.
- **Copiar en una pieza**: el análisis pide al motor los huecos libres (`check --gaps`) y la
  pantalla de copia propone el más pequeño donde cabe el archivo (`src/lib/gaps.ts`). Los demás
  donde cabe llevan un punto en el mapa y se eligen con un clic o con los botones «anterior» y
  «siguiente». La copia lleva siempre `--start`: el archivo va justo donde lo enseña el mapa.
- **Cola de copia**: con varios archivos, la app lanza una copia por archivo, de mayor a menor, cada una
  con su `--start` (`src/lib/queue.ts`, ADR-019). `pnpm test` prueba esas reglas.
- **Sin suspensión**: durante cada ejecución del motor, y 3 segundos más para
  que no haya un hueco entre dos archivos de la cola, la app pide al sistema
  que no se suspenda por inactividad
  (`src-tauri/src/awake.rs`). En macOS con `caffeinate -i`. En Linux lo pide
  al escritorio por D-Bus (`org.gnome.SessionManager` en GNOME, Cinnamon y
  MATE; `org.freedesktop.PowerManagement` en KDE y Xfce) y, si no responde
  ninguno, a logind. Si nada de eso funciona, el trabajo sigue igual, y si la
  app muere el permiso se suelta solo.
- **Volver a montar**: solo las unidades que la app desmontó, cuando las
  suelta: al volver a la lista o al cerrar la ventana. La pantalla de
  resultado lo avisa. No se montan mientras el volumen esté sucio o
  incoherente, tenga un trabajo interrumpido que reparar, haya dado un
  error de lectura/escritura (`io`) o del diario (`journal`), o el motor
  haya fallado a medias (un pánico: acaba sin el evento `done`). Eso lo
  decide `src-tauri/src/engine.rs`, así que ningún botón de la ventana puede
  saltárselo. Es igual en Linux y en macOS.

## Pruebas de extremo a extremo

`tests/shots.py` abre la app de verdad (compilación de depuración) bajo Xvfb,
la maneja con WebDriver por todas las pantallas, comprueba qué se pidió a
udisks2 y guarda capturas al doble de resolución. Las unidades son
dispositivos loop sobre imágenes creadas con `rust/eq/mkimg.py`, y udisks2 es
una imitación (`tests/fake_udisks.py`) en un bus D-Bus privado. Necesita root
(losetup), Xvfb, xdotool, WebKitWebDriver, `cargo install tauri-driver` y
python3 con los módulos `dbus` y `gi`. IMÁGENES es la carpeta con las
imágenes de prueba; qué archivos lleva está al principio de `shots.py`.

```sh
pnpm tauri build --debug --no-bundle
sudo python3 tests/shots.py src-tauri/target/debug/xfdefrag-gui IMÁGENES SALIDA --lang es --theme light
```

`tests/slow_writes.c` frena las escrituras de la app (las del motor) para
que dé tiempo a ver el progreso y a detenerlo.
