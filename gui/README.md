# XFDefrag, la app gráfica

Ventana para usar XFDefrag sin terminal, en Linux y macOS. Está hecha en Rust con
[Slint](https://slint.dev), con los componentes de
[shadcn-slint](https://github.com/dsancalm/shadcn-slint) y un tema propio (ADR-027 en
[rust/DECISIONS.md](../rust/DECISIONS.md)).

El trabajo lo hace el motor en Rust ([rust/engine](../rust/engine),
`xfdefrag-engine`), que la app lleva enlazado y ejecuta en su mismo proceso:
recibe los mismos argumentos que el antiguo programa de terminal con
`--json` y devuelve los mismos eventos, que la app pasa a la ventana tal
cual (el contrato está en la documentación del crate,
`rust/engine/src/lib.rs`). Así el código que mueve datos es uno solo y se
prueba en un solo sitio.

## Compilar

Hace falta Rust (stable, instalado con [rustup](https://rustup.rs), que trae los avisos de licencia
que la app enseña). En Linux, además, las cabeceras de fontconfig (`libfontconfig1-dev` en Debian y
Ubuntu, `fontconfig-devel` en Fedora); en macOS, las herramientas de Xcode, y red la
primera vez: el crate `skia-bindings` se descarga Skia ya compilada.

```sh
cd gui
cargo run                                          # la app, en compilación de depuración
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                                         # mapa, cola, textos y estado de la ventana
```

El motor se compila con la app, como una dependencia más. Con `XFD_IMAGE` (la ruta de
una imagen de `rust/eq/mkimg.py`), `cargo test` desfragmenta y copia además con el motor de verdad.

Los paquetes los hace [cargo-packager](https://github.com/crabnebula-dev/cargo-packager), con lo que
dice `Cargo.toml` (`[package.metadata.packager]`), y salen en `target/package/`:

```sh
cargo install cargo-packager --version 0.11.8 --locked
cargo build --release
cargo packager --release --formats appimage        # en Linux
cargo packager --release --formats app,dmg         # en macOS
```

La AppImage hay que hacerla en Debian o Ubuntu, y solo arranca donde la glibc sea al menos la de ese
sistema: las publicadas se compilan en Ubuntu 22.04. Lleva dentro las bibliotecas que winit abre al
arrancar en X11 y sus licencias (`appimage-licenses.sh`). La app universal de macOS (arm64 y x86_64)
se hace uniendo dos compilaciones con `lipo`; las órdenes están en
`.github/workflows/release.yml`.

## Cómo funciona

- **Idioma**: castellano si el idioma del sistema es cualquier variante de
  español (`es`, `es-ES`, `es-MX`…), si no, inglés. Textos en
  `src/i18n.rs`.
- **Tema**: claro u oscuro según el sistema. Los colores están en
  `ui/theme/tokens.slint` y son los de la web (`web/css/tokens.css`). Si cambias uno, cambia el
  otro: el CI comprueba que no difieren (`.github/pages/tokens.py`). Las letras son Atkinson
  Hyperlegible Next y Mono (licencia OFL); la primera, modificada: sus cifras son las tabulares, todas
  del mismo ancho.
- **Permiso, una vez**: al elegir una unidad, la app la abre una sola vez
  (`open_drive`) y la guarda abierta hasta volver a la lista o cerrar la
  ventana. Cada ejecución del motor la recibe con `--fd` y trabaja con una
  copia del descriptor. Así la app nunca se ejecuta como root y la contraseña se pide una vez por
  unidad. Si el usuario cancela, no se toca nada y la ventana vuelve a la
  lista. La app solo la suelta antes (sin montarla) cuando el volumen está sucio y
  hay que repararlo con las herramientas del sistema. Al volver a
  analizarlo, pide permiso otra vez.
- **La lista se refresca sola**: mientras está en pantalla se lee cada 3 segundos, contados desde
  que acaba la lectura anterior (`watch_drives` en `src/flow.rs`, ADR-026). No hay botón
  de actualizar.
- **Linux**: la lista de unidades sale de udisks2 por D-Bus. Al abrirla, la
  app la desmonta y pide a udisks2 que la abra (`OpenDevice`, que pregunta
  la contraseña con polkit).
- **macOS**: la lista sale de la orden `list` del motor. Al abrirla, la app
  pide el permiso con la ventana del sistema (Authorization Services, con el
  nombre de XFDefrag), la desmonta con `diskutil` y `authopen -extauth` la
  abre con ese permiso, sin preguntar nada más (`src/macos.rs`).
- **Parar**: al desfragmentar, el botón Detener pide al motor que acabe
  cuando el archivo que mueve esté en su sitio (`RunOpts::stop_after_file`) y
  un aviso rojo dice cuánto falta (ADR-030). Pasa entonces a ser «Detener
  ya», que activa la parada del motor (`RunOpts::stop`): abandona el
  movimiento en curso (o lo termina, si ya escribía el cambio) y acaba. Si
  cierras la ventana mientras trabaja, la app pregunta antes y espera a que el
  motor acabe.
- **Copiar en una pieza**: el análisis pide al motor los huecos libres (`check --gaps`) y la
  pantalla de copia propone el más pequeño donde cabe el archivo (`src/gaps.rs`). Los demás
  donde cabe van en verde en el mapa y se eligen con un clic o con los botones «anterior» y
  «siguiente». La copia lleva siempre `--start`: el archivo va justo donde lo enseña el mapa.
- **Cola de copia**: con varios archivos, la app lanza una copia por archivo, de mayor a menor, cada una
  con su `--start` (`src/queue.rs`, ADR-019). `cargo test` prueba esas reglas.
- **Sin suspensión**: durante cada ejecución del motor, y 3 segundos más para
  que no haya un hueco entre dos archivos de la cola, la app pide al sistema
  que no se suspenda por inactividad
  (`src/awake.rs`). En macOS con `caffeinate -i`. En Linux lo pide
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
  decide `src/engine.rs`, así que ningún botón de la ventana puede
  saltárselo. Es igual en Linux y en macOS.

## Pruebas de extremo a extremo

Las dos pruebas abren la app de verdad bajo Xvfb y la manejan por AT-SPI, la interfaz de los lectores de
pantalla, así que también comprueban lo que oiría quien usa uno. Las unidades son dispositivos loop
sobre imágenes creadas con `rust/eq/mkimg.py`, y udisks2 es una imitación (`tests/fake_udisks.py`) en
un bus D-Bus privado. Necesitan root (losetup) y los paquetes que instala
`.github/workflows/gui.yml`.

`tests/checks.py` recorre la app (analizar, desfragmentar, detener, copiar, formatear) y comprueba el
resultado en la unidad; con `short` es la que pasa el CI. `tests/shots.py` pasa por todas las
pantallas, comprueba qué se pidió a udisks2 y guarda capturas al doble de resolución. IMÁGENES es la
carpeta con las imágenes de prueba; qué archivos lleva está al principio de `shots.py`.

```sh
cargo build
sudo /usr/bin/python3 tests/checks.py target/debug/xfdefrag-gui SALIDA short
sudo /usr/bin/python3 tests/shots.py target/debug/xfdefrag-gui IMÁGENES SALIDA --lang es --theme light
```

`tests/slow_writes.c` frena las escrituras de la app (las del motor) para
que dé tiempo a ver el progreso y a detenerlo.
