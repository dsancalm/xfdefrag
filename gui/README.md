# XFDefrag, la aplicación gráfica

Este directorio contiene la aplicación de escritorio de XFDefrag para Linux, macOS y Windows. Está hecha en Rust
con [Slint](https://slint.dev), con los componentes de
[shadcn-slint](https://github.com/dsancalm/shadcn-slint) y un tema propio (ADR-027 en
[rust/DECISIONS.md](../rust/DECISIONS.md)).

El trabajo sobre las unidades lo realiza el motor en Rust ([rust/engine](../rust/engine),
`xfdefrag-engine`), que se enlaza con la aplicación y se ejecuta en su mismo proceso. El motor recibe los
mismos argumentos que el antiguo programa de terminal con `--json` y devuelve los mismos eventos, que la
aplicación pasa a la ventana sin modificarlos. El contrato está en la documentación del crate
(`rust/engine/src/lib.rs`). De este modo, el código que mueve los datos es uno solo y se prueba en un solo
sitio.

## Compilar

Es necesario Rust (stable) instalado con [rustup](https://rustup.rs), que incluye los avisos de licencia que
muestra la aplicación. En Linux se necesitan además las cabeceras de fontconfig (`libfontconfig1-dev` en
Debian y Ubuntu, `fontconfig-devel` en Fedora). En macOS se necesitan las herramientas de Xcode y, la primera
vez, conexión de red, porque el crate `skia-bindings` descarga Skia ya compilada. En Windows se necesitan
[MinGW-w64](https://www.mingw-w64.org), con binutils 2.45 o posterior en el `PATH`, y el Rust que lo usa
(`rustup default stable-x86_64-pc-windows-gnu`).

La aplicación se compila y se prueba mediante los siguientes comandos:

```sh
cd gui
cargo run                                          # la aplicación, en compilación de depuración
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                                         # mapa, cola, textos y estado de la ventana
```

El motor se compila con la aplicación, como una dependencia más. Si se indica en `XFD_IMAGE` la ruta de una
imagen de `rust/eq/mkimg.py`, `cargo test` desfragmenta y copia además con el motor real.

Los paquetes se generan con [cargo-packager](https://github.com/crabnebula-dev/cargo-packager), según la
configuración de `Cargo.toml` (`[package.metadata.packager]`), y se guardan en `target/package/`:

```sh
cargo install cargo-packager --version 0.11.8 --locked
cargo build --release
cargo packager --release --formats appimage        # en Linux
cargo packager --release --formats app,dmg         # en macOS
```

La AppImage se debe generar en Debian o Ubuntu y solo arranca en sistemas con una glibc igual o posterior a
la de ese equipo. Las que se publican se compilan en Ubuntu 22.04. Incluye las bibliotecas que winit abre al
arrancar en X11 y sus licencias (`appimage-licenses.sh`). La aplicación universal de macOS (arm64 y x86_64)
se obtiene uniendo dos compilaciones con `lipo`, con los comandos de `.github/workflows/release.yml`.

En Windows no hay paquete. `cargo build --release` crea `target/release/xfdefrag-gui.exe`, que lo contiene todo,
incluidas la biblioteca de C de MinGW-w64 y las fuentes, y se publica tal cual. El icono, los datos de la
versión y el manifiesto los añade `build.rs`.

## Cómo funciona

- **Idioma**: se usa el castellano si el idioma del sistema es cualquier variante de español (`es`, `es-ES`,
  `es-MX`…) y el inglés en los demás casos. Los textos están en `src/i18n.rs`.
- **Tema**: es claro u oscuro según el sistema. Los colores están en `ui/theme/tokens.slint` y son los mismos
  que los de la web (`web/css/tokens.css`). Al cambiar uno se debe cambiar el otro, ya que la integración
  continua comprueba que no difieren (`.github/pages/tokens.py`). Las fuentes son Atkinson Hyperlegible Next y
  Mono, con licencia OFL. La primera está modificada para que todas las cifras tengan el mismo ancho
  (tabulares).
- **Permiso único**: al elegir una unidad, la aplicación la abre una sola vez (`open_drive`) y la mantiene
  abierta hasta volver a la lista o cerrar la ventana. Cada ejecución del motor la recibe con `--fd` y trabaja
  con una copia del descriptor. Así, la aplicación nunca se ejecuta como root y la contraseña se pide una vez
  por unidad. Si el usuario cancela, no se modifica nada y se vuelve a la lista. La unidad solo se suelta antes,
  sin montarla, cuando el volumen está sucio y se tiene que reparar con las herramientas del sistema. Al volver
  a analizarla se pide permiso de nuevo.
- **Actualización de la lista**: mientras está en pantalla, la lista se lee cada 3 segundos, contados desde que
  acaba la lectura anterior (`watch_drives` en `src/flow.rs`, ADR-026). No hay botón de actualizar.
- **Linux**: la lista de unidades se obtiene de udisks2 por D-Bus. Al elegir una unidad, la aplicación la
  desmonta y pide a udisks2 que la abra (`OpenDevice`, que pide la contraseña con polkit).
- **macOS**: la lista se obtiene de la orden `list` del motor. Al elegir una unidad, la aplicación pide el
  permiso con la ventana del sistema (Authorization Services, con el nombre de XFDefrag) y la desmonta con
  `diskutil`. Después, `authopen -extauth` la abre con ese permiso, sin volver a preguntar (`src/macos.rs`).
- **Windows**: la lista se obtiene de la orden `list` del motor. Al elegir una unidad, la aplicación ejecuta con
  permiso de administrador una segunda copia de sí misma, que solo abre el volumen, lo bloquea, entrega el
  identificador a la aplicación y termina (`src/windows.rs`, ADR-034).
- **Parada**: al desfragmentar, el botón «Detener» pide al motor que acabe cuando el archivo que mueve esté en
  su sitio (`RunOpts::stop_after_file`), y un aviso rojo indica cuánto falta (ADR-030). El botón pasa entonces a
  ser «Detener ya», que activa la parada del motor (`RunOpts::stop`). Con ella se abandona el movimiento en
  curso, o se termina si ya se estaba escribiendo el cambio. Si se cierra la ventana durante el trabajo, la
  aplicación pregunta antes y espera a que el motor acabe.
- **Copia en una pieza**: el análisis pide al motor los huecos libres (`check --gaps`) y la pantalla de copia
  propone el más pequeño donde cabe el archivo (`src/gaps.rs`). Los demás huecos donde cabe se muestran en verde
  en el mapa y se eligen con un clic o con los botones «Hueco anterior» y «Hueco siguiente». La copia lleva
  siempre `--start`, por lo que el archivo se coloca exactamente donde indica el mapa.
- **Cola de copia**: con varios archivos se hace una copia por archivo, de mayor a menor, cada una con su
  `--start` (`src/queue.rs`, ADR-019). Estas reglas se prueban con `cargo test`.
- **Suspensión del equipo**: durante cada ejecución del motor se pide al sistema que no se suspenda por
  inactividad (`src/awake.rs`). La petición se mantiene 3 segundos más, para que no haya una pausa entre dos
  archivos de la cola. En macOS se usa IOKit (`IOPMAssertionCreateWithName`) y en Windows, `PowerCreateRequest`. En Linux se pide al escritorio por
  D-Bus (`org.gnome.SessionManager` en GNOME, Cinnamon y MATE; `org.freedesktop.PowerManagement` en KDE y Xfce)
  y, si ninguno responde, a logind. Si nada de esto funciona, el trabajo continúa igualmente. Si la aplicación se
  cierra de forma inesperada, la petición se retira sola.
- **Montaje**: solo se vuelven a montar las unidades que la aplicación desmontó, y se hace al soltarlas, es
  decir, al volver a la lista o al cerrar la ventana. La pantalla de resultado avisa de ello. No se montan si el
  volumen está sucio o incoherente, si tiene un trabajo interrumpido que reparar, si ha dado un error de lectura
  o escritura (`io`) o del diario (`journal`), ni si el motor ha fallado durante el trabajo (un pánico, que acaba
  sin el evento `done`). Esta decisión la toma `src/engine.rs`, de modo que ningún botón de la ventana puede
  omitirla. El comportamiento es el mismo en Linux y en macOS. En Windows, la unidad queda siempre
  disponible al soltarla, porque el sistema monta el volumen en cuanto alguien lo usa.

## Pruebas de extremo a extremo

Las dos pruebas abren la aplicación real bajo Xvfb y la manejan por AT-SPI, la interfaz de los lectores de
pantalla. Así se comprueba también lo que oiría quien usa uno. Las unidades son dispositivos loop sobre imágenes
creadas con `rust/eq/mkimg.py`, y udisks2 se sustituye por una imitación (`tests/fake_udisks.py`) en un bus D-Bus
privado. Es necesario ser root (`losetup`) y tener los paquetes que instala `.github/workflows/gui.yml`.

- `tests/checks.py`: recorre la aplicación (analizar, desfragmentar, detener, copiar, formatear) y comprueba el
  resultado en la unidad. Con `short` es la prueba que pasa la integración continua.
- `tests/shots.py`: pasa por todas las pantallas, comprueba qué se pidió a udisks2 y guarda capturas al doble de
  resolución. IMÁGENES es la carpeta con las imágenes de prueba, cuyos archivos se indican al principio de
  `shots.py`.

```sh
cargo build
sudo /usr/bin/python3 tests/checks.py target/debug/xfdefrag-gui SALIDA short
sudo /usr/bin/python3 tests/shots.py target/debug/xfdefrag-gui IMÁGENES SALIDA --lang es --theme light
```

En Windows, `tests/window.ps1` abre la aplicación real y la maneja con UI Automation sobre el disco virtual que crea
`python ../tests/windows.py window CARPETA`. Los argumentos se indican al principio del archivo.

El archivo `tests/slow_writes.c` ralentiza las escrituras de la aplicación, que son las del motor, para que dé
tiempo a ver el progreso y a detenerlo.
