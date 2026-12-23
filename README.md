<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset=".github/banner-dark.png"><img src=".github/banner.png" width="1280" alt="XFDefrag, desfragmentador de exFAT y FAT32 para macOS y Linux"></picture>
</p>

<p align="center"><img src="gui/icons/icon.svg" width="64" height="64" alt="Logo de XFDefrag"></p>

<p align="center">App para desfragmentar unidades <b>exFAT</b> y <b>FAT32</b> en <b>macOS</b> y <b>Linux</b>.</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/ci.yml?branch=main&amp;label=CI" alt="Estado de CI"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/gui.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/gui.yml?branch=main&amp;label=GUI" alt="Estado de GUI"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/release.yml?branch=main&amp;label=Release" alt="Estado de Release"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/pages.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/pages.yml?branch=main&amp;label=Pages" alt="Estado de Pages"></a>
  <a href="https://dsancalm.github.io/xfdefrag/"><img src="https://img.shields.io/website?url=https%3A%2F%2Fdsancalm.github.io%2Fxfdefrag%2F&amp;label=web" alt="Estado de la web"></a>
</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/releases/latest"><img src="https://img.shields.io/github/v/release/dsancalm/xfdefrag?label=versi%C3%B3n" alt="Última versión"></a>
  <a href="https://github.com/dsancalm/xfdefrag/releases/latest"><img src="https://img.shields.io/github/release-date/dsancalm/xfdefrag?label=publicada" alt="Fecha de la última versión"></a>
  <a href="https://github.com/dsancalm/xfdefrag/releases"><img src="https://img.shields.io/github/downloads/dsancalm/xfdefrag/total?label=descargas" alt="Descargas de todas las versiones"></a>
  <a href="https://github.com/dsancalm/xfdefrag/releases/latest"><img src="https://img.shields.io/github/downloads/dsancalm/xfdefrag/latest/total?label=descargas%20de%20la%20%C3%BAltima" alt="Descargas de la última versión"></a>
</p>

<p align="center">
  <a href="#instalación"><img src="https://img.shields.io/badge/sistemas-Linux%20%7C%20macOS-3A3733" alt="Sistemas: Linux y macOS"></a>
  <a href="#instalación"><img src="https://img.shields.io/badge/procesadores-x86__64%20%7C%20arm64-3A3733" alt="Procesadores: x86_64 y arm64"></a>
  <a href="#características"><img src="https://img.shields.io/badge/unidades-FAT32%20%7C%20exFAT-1B6F44" alt="Unidades: FAT32 y exFAT"></a>
</p>

<p align="center">
  <a href="gui/README.md"><img src="https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Fdsancalm%2Fxfdefrag%2Fmain%2Frust%2FCargo.toml&amp;query=%24.workspace.package.rust-version&amp;label=Rust&amp;suffix=%2B" alt="Versión mínima de Rust para compilar"></a>
  <a href="https://slint.dev"><img src="https://img.shields.io/badge/hecho%20con-Slint-2379F4" alt="Hecho con Slint"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/dsancalm/xfdefrag?label=licencia" alt="Licencia MIT"></a>
  <a href="THIRD-PARTY-NOTICES.md"><img src="https://img.shields.io/badge/terceros-avisos%20y%20licencias-3A3733" alt="Avisos y licencias de terceros"></a>
</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/commits/main"><img src="https://img.shields.io/github/last-commit/dsancalm/xfdefrag?label=%C3%BAltimo%20commit" alt="Fecha del último commit"></a>
  <a href="https://github.com/dsancalm/xfdefrag/commits/main"><img src="https://img.shields.io/github/commit-activity/m/dsancalm/xfdefrag?label=commits" alt="Commits al mes"></a>
  <a href="https://github.com/dsancalm/xfdefrag/commits/main"><img src="https://img.shields.io/github/commits-since/dsancalm/xfdefrag/latest" alt="Commits desde la última versión"></a>
  <a href="https://github.com/dsancalm/xfdefrag/issues"><img src="https://img.shields.io/github/issues/dsancalm/xfdefrag?label=issues" alt="Issues abiertos"></a>
  <a href="https://github.com/dsancalm/xfdefrag/pulls"><img src="https://img.shields.io/github/issues-pr/dsancalm/xfdefrag?label=pull%20requests" alt="Pull requests abiertos"></a>
  <a href="https://github.com/dsancalm/xfdefrag/graphs/contributors"><img src="https://img.shields.io/github/contributors/dsancalm/xfdefrag?label=colaboradores" alt="Colaboradores"></a>
  <a href="https://github.com/dsancalm/xfdefrag"><img src="https://img.shields.io/github/languages/top/dsancalm/xfdefrag" alt="Lenguaje principal"></a>
  <a href="https://github.com/dsancalm/xfdefrag"><img src="https://img.shields.io/github/repo-size/dsancalm/xfdefrag?label=repo" alt="Tamaño del repositorio"></a>
  <a href="https://github.com/dsancalm/xfdefrag"><img src="https://img.shields.io/github/languages/code-size/dsancalm/xfdefrag?label=c%C3%B3digo" alt="Tamaño del código"></a>
  <a href="https://github.com/dsancalm/xfdefrag/stargazers"><img src="https://img.shields.io/github/stars/dsancalm/xfdefrag?label=estrellas" alt="Estrellas en GitHub"></a>
  <a href="https://github.com/dsancalm/xfdefrag/forks"><img src="https://img.shields.io/github/forks/dsancalm/xfdefrag?label=forks" alt="Forks"></a>
</p>

<p align="center"><a href="https://dsancalm.github.io/xfdefrag/"><b>dsancalm.github.io/xfdefrag</b></a></p>

Trabaja sobre pendrives, tarjetas SD, discos externos e imágenes de disco. Sirve sobre todo
cuando necesitas que un archivo grande (una imagen `.img`/`.iso`, un disco virtual) quede en una
sola pieza.

> **El programa de terminal (CLI) está obsoleto.** La v1.3.0 es la última versión que lo trae.
> Sigue disponible en la [release v1.3.0](https://github.com/dsancalm/xfdefrag/releases/tag/v1.3.0),
> con su documentación en el [README de la v1.3.0](https://github.com/dsancalm/xfdefrag/blob/v1.3.0/README.md),
> pero ya no se actualiza. Desde la v1.4 solo se publica la app.

> **Haz una copia de seguridad antes de usarla.** XFDefrag nunca deja un archivo a medio
> mover, pero los discos fallan.

## Características

- **exFAT y FAT32**, en macOS y Linux. Desde la v1.5 ya no admite FAT12 ni FAT16: la app
  no las desfragmenta y te dice por qué, aunque sí puede formatearlas. La [v1.4.0](https://github.com/dsancalm/xfdefrag/releases/tag/v1.4.0) todavía las admite.
- **Aguanta los cortes de luz**: apunta cada movimiento en un diario (*journal*) antes de
  hacerlo, y lo guarda en el ordenador y en un archivo oculto de la propia unidad. Si algo lo
  corta, los archivos quedan intactos y **Recuperar** deja la unidad limpia, también si la
  conectas a otro ordenador. Recupera también los cortes de la v1.3.
- **Comprueba lo que copia**: vuelve a leer cada copia y la compara con el original, y al terminar
  relee toda la unidad para ver que es coherente.
- **Plan antes de tocar nada**: calcula el trabajo sin escribir y te lo enseña para que lo revises.
- **Espacio libre agrupado** en menos huecos y más grandes, si lo pides.
- **Copia en una pieza**: copia a la unidad uno o varios archivos y se asegura de que cada uno queda
  en un solo bloque. Va al hueco más pequeño donde cabe (el más cercano al principio, si hay varios
  iguales), o al que elijas con un clic en el mapa si es uno solo. Si eliges varios forman una cola
  (desde la v1.6.4): van uno detrás de otro, del más grande al más pequeño, y la app te dice antes de
  empezar cuáles no caben en una pieza.
- **Formatear** (desde la v1.6): crea un exFAT o un FAT32 nuevo y vacío en la unidad, con el
  tamaño de clúster que elijas, de 1 KB a 1 MB (64 KB por defecto). FAT32 llega a 64 KB y
  necesita al menos 65.525 clústeres, así que la app solo te ofrece los tamaños que caben. Sirve
  también para pasar a FAT32 o exFAT una unidad FAT12 o FAT16. Formatea el volumen, sin tocar la
  tabla de particiones, y escribe el arranque al final: si se corta a mitad, la unidad sigue
  apareciendo en la lista y puedes volver a formatearla.
- **El ordenador no se duerme a mitad**: mientras trabaja, la app evita que el equipo se suspenda
  por inactividad. La pantalla puede apagarse (en Xfce se queda encendida) y cerrar la tapa sigue
  suspendiendo. En algunos escritorios de Linux, Suspender pide confirmación o no actúa hasta que
  termina.
- **Carpetas**: en exFAT se desfragmentan también; en FAT se dejan en su sitio (moverlas
  obligaría a reescribir las entradas `..` de sus subcarpetas).
- **exFAT**: marca los archivos contiguos con el indicador *NoFatChain*.
- **Aviso en SSD y tarjetas**: si sabe con seguridad que la unidad no tiene piezas móviles (SSD,
  NVMe, tarjeta SD en un lector interno), te recuerda que la fragmentación no la hace más lenta y
  que desfragmentarla solo sirve si necesitas archivos en una pieza. En Linux, casi nada de lo que
  va por USB se puede distinguir de un disco duro, y ahí no avisa.
- En castellano o en inglés, según el idioma del sistema, con tema claro u oscuro.

## Instalación

Cada versión publicada en [Releases](https://github.com/dsancalm/xfdefrag/releases) trae la app
lista para usar.

| Sistema                                      | Archivo                              |
|----------------------------------------------|--------------------------------------|
| Linux x86_64                                 | `xfdefrag-gui-linux-x86_64.AppImage` |
| Linux ARM de 64 bits (aarch64)               | `xfdefrag-gui-linux-arm64.AppImage`  |
| macOS 11 o posterior (Apple Silicon e Intel) | `xfdefrag-gui-macos-universal.dmg`   |

Cómo funciona por dentro y cómo se compila: [gui/README.md](gui/README.md).

<a href="https://slint.dev"><picture><source media="(prefers-color-scheme: dark)" srcset="web/img/made-with-slint-dark.svg"><img src="web/img/made-with-slint-light.svg" alt="#MadeWithSlint" height="64"></picture></a>

**macOS.** Abre el `.dmg` y arrastra XFDefrag a Aplicaciones. La app no está firmada con un
certificado de Apple, así que la primera vez macOS no la deja abrir: cierra el aviso, ve a
**Ajustes del Sistema › Privacidad y seguridad**, baja hasta el mensaje sobre XFDefrag y pulsa
**Abrir igualmente**. Desde macOS 15 (Sequoia) ya no basta con Control-clic › Abrir. También
puedes quitarle la marca de cuarentena desde la terminal:

```sh
xattr -dr com.apple.quarantine /Applications/XFDefrag.app
```

**Linux.** Hace falta una distribución con glibc 2.35 o posterior (Ubuntu 22.04, Debian 12,
Fedora 36 o más nuevas), udisks2 y un escritorio que pida contraseñas (agente de polkit), que
traen casi todos los escritorios. Dale permiso de ejecución y ábrela:

```sh
chmod +x xfdefrag-gui-linux-x86_64.AppImage
./xfdefrag-gui-linux-x86_64.AppImage
```

La AppImage necesita FUSE, en concreto el programa `fusermount3` o `fusermount`, que viene con
casi todos los escritorios (no hace falta `libfuse2`). Si no arranca y dice `No suitable
fusermount binary found`, instala el paquete `fuse3` (`sudo apt install fuse3` o
`sudo dnf install fuse3`), o ábrela sin FUSE con
`./xfdefrag-gui-linux-x86_64.AppImage --appimage-extract-and-run`. Sin udisks2 o sin
agente de polkit la app no puede abrir las unidades, pero sí imágenes de disco. Las ventanas para
elegir archivos son las del escritorio: las abre `xdg-desktop-portal`, que traen casi todos, o, si
no está, el programa `zenity`.

Cada versión incluye también `SHA256SUMS` para comprobar las descargas:

```sh
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS         # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS     # macOS
```

## Compilar

La app se compila con Rust y Node; los pasos están en [gui/README.md](gui/README.md). El motor
que lee y escribe la unidad es el crate [rust/engine](rust/engine), que la app lleva dentro.

## Cómo funciona

XFDefrag lee el sistema de archivos directamente del dispositivo (la app lo desmonta antes de
escribir y lo vuelve a montar al soltarlo, si está sano) y solo cambia la ubicación de los datos
mediante una operación atómica, el *movimiento*:

1. Registra la intención en el diario (en el ordenador y en el volumen).
2. Copia los datos a clústeres libres, escribe la nueva cadena FAT y marca esos clústeres como
   ocupados.
3. Barrera (vaciado de la caché del dispositivo) y, opcionalmente, relectura y comparación.
4. *Commit*: una sola entrada de directorio o de FAT pasa a apuntar a la copia.
5. Barrera.
6. Libera los clústeres antiguos.

Hasta el paso 4, el archivo apunta a sus datos originales, que siguen intactos. A partir de ahí
apunta a la copia, que ya está escrita entera. Un corte en cualquier momento deja todos los
archivos enteros.

Sobre esa operación, el planificador coloca cada archivo fragmentado en el hueco más barato que
contenga solo clústeres libres o del propio archivo. Si no existe, saca de la zona más barata
los clústeres de otros archivos: los trozos de archivos fragmentados, uno a uno, y los archivos
contiguos, siempre enteros, sin fragmentarlos nunca. Si pides agrupar el espacio libre, al final
agrupa más abajo los archivos contiguos para juntarlo en huecos más grandes (consolidación).

### Recuperación tras una interrupción

La unidad se marca como *sucia* durante todo el trabajo. Si se corta (se va la luz, se
desconecta la unidad, se cierra la app a la fuerza), al volver a abrir esa unidad la app te
ofrece **Recuperar**, que:

1. deshace el último *commit* si quedó a medio escribir,
2. libera los clústeres del diario que ya no son de ningún archivo,
3. resincroniza las copias de la FAT y marca la unidad como limpia.

Si después del corte el sistema dejó la unidad marcada como limpia (macOS lo hace al volver a
conectarla, porque la monta), el diario se aplica igual. El último paso solo se deshace si sigue
tal como lo dejó el trabajo. Si el sistema ya lo cambió, lo deja como está y comprueba la
unidad entera. Mientras repara, la unidad vuelve a estar marcada como sucia, por si hay otro corte.

Con **Detener**, el trabajo para limpiamente: abandona el movimiento en curso (el archivo se
queda donde estaba; si ya estaba escribiendo el cambio, lo termina), así que nada queda a medias.

El diario se guarda en dos sitios, con el mismo formato que la v1.3:

- **En el ordenador**: en `~/.xfdefrag`, tanto en Linux como en macOS. Las versiones anteriores
  a la 1.2 lo guardaban en `~/.local/state/xfdefrag` (o `$XDG_STATE_HOME/xfdefrag`) en Linux y en
  `~/Library/Application Support/xfdefrag` en macOS; si un corte de esas versiones dejó allí su
  diario, Recuperar lo sigue encontrando y lo borra al terminar.

- **En la unidad**: un archivo oculto de sistema, `XFDEFRAG.JNL`, en la carpeta raíz (al menos
  256 KiB; hasta 4 MiB según el tamaño del volumen, o un clúster entero, de 16 MiB como mucho, en
  volúmenes de clústeres grandes). Se crea al empezar, en el hueco libre más cercano al final del
  volumen (la zona que la desfragmentación usa en último lugar), y se borra al terminar. Si la
  unidad se desconecta a mitad y la conectas a otro ordenador, Recuperar usa esta copia. No se
  crea si no hay espacio libre suficiente, ni si ya hay en
  la raíz un archivo tuyo con ese nombre (que no se toca); en esos casos solo queda el diario del
  ordenador.

  Si un trabajo con esta copia se recuperó en otro ordenador y la unidad volvió a quedar
  interrumpida después, el diario que quedó en el primer ordenador es antiguo: Recuperar no lo
  aplica y pide reparar la unidad (o recuperarla en el ordenador del último trabajo).

## Estructura del proyecto

```
gui/                  la app (Rust y Slint); ver gui/README.md
rust/
  engine/             el motor: lee y escribe FAT/exFAT, planifica, diario, copia
  xfdefrag-json/      binario solo para pruebas, no se publica
  eq/                 banco 1:1 contra el C de la v1.3.0
  DECISIONS.md        decisiones del paso a Rust (ADR)
tests/
  run_tests.py        pruebas de extremo a extremo con los controladores reales del SO
  stress_full.py      prueba de estrés con un volumen casi lleno
  fsinspect.py        lector FAT/exFAT independiente usado por las pruebas
web/                  la web (GitHub Pages)
```

## Pruebas

Las pruebas formatean imágenes con el `mkfs` del sistema, las fragmentan escribiendo a través del
controlador del SO y, después de cada pasada del motor, comprueban que `fsck` pasa, que el
SHA-256 de todos los archivos coincide y que un lector independiente (`fsinspect.py`) confirma
que ya no hay fragmentación. También simulan cortes de corriente en mitad de una escritura.
Usan `xfdefrag-json`, un binario que solo existe para las pruebas y que ejecuta el motor igual
que la app.

```sh
cargo build --release --manifest-path rust/Cargo.toml -p xfdefrag-json
sudo python3 tests/run_tests.py --quick     # versión reducida
sudo python3 tests/run_tests.py --only copy # solo los casos cuyo nombre contiene "copy"
cargo test --manifest-path rust/Cargo.toml  # pruebas del motor, sin disco
```

- **macOS**: funciona como usuario normal, sin `sudo` (usa `hdiutil` y `diskutil`).
- **Linux**: necesita root (`losetup`, `mount`) y los paquetes `exfatprogs` y `dosfstools`.

`rust/eq` compara el motor con el C de la v1.3.0 escenario por escenario: mismos eventos, mismo
código de salida y la misma imagen byte a byte ([rust/eq/README.md](rust/eq/README.md)).

Cada *pull request* que toca `rust/` o `tests/` pasa por GitHub Actions: `cargo fmt`, `clippy`
(también para macOS), las pruebas del motor, el banco 1:1, `--quick` en Linux y `--short` en
macOS. Al fusionar en `main` un cambio de versión de la app, GitHub Actions compila la app y la
publica en *Releases* (ver [CONTRIBUTING.md](CONTRIBUTING.md#publicar-una-versión)).

## Contribuir

Si quieres ayudar, lee antes la [guía de contribución](CONTRIBUTING.md) y luego abre un *issue* o
un *pull request*.

## Licencia

Licencia MIT. El texto completo está en [LICENSE](LICENSE), y cada archivo de código lo indica con
`SPDX-License-Identifier: MIT`.

Los iconos de la app y de la web son de [Lucide](https://lucide.dev), con licencia ISC (algunos
vienen de Feather, con licencia MIT; el texto está en [web/img/LICENSE-lucide.txt](web/img/LICENSE-lucide.txt)),
salvo el logo de GitHub, que es de Octicons (MIT).
La app trae en su pantalla inicial, en **Licencias**, los avisos de copyright y las licencias de los
iconos, las fuentes y las bibliotecas de Rust que lleva dentro. En la AppImage también salen los de
las pocas bibliotecas del sistema que la acompañan (las de X11 y del teclado, de Ubuntu), con la
dirección del código fuente de cada una, y en macOS, los de Skia, que dibuja la ventana. La lista completa, con las de Linux y las de macOS, está en
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

La ventana está hecha con [Slint](https://slint.dev), que las descargas llevan dentro con su licencia
*Royalty-free Desktop, Mobile, and Web Applications 2.0*. No es una licencia libre: permite repartir Slint dentro de una
app de escritorio como esta, pero no suelto ni en sistemas embebidos. Slint también se ofrece con la
GPL-3.0 y con una licencia comercial.
