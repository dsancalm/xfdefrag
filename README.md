# XFDefrag

[![CI](https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml/badge.svg)](https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml)

Desfragmentador para volúmenes **exFAT** y **FAT12/16/32** en **macOS** y **Linux**.

Trabaja directamente sobre particiones, discos completos (con una sola partición FAT/exFAT) o
imágenes de disco. Está pensado para pendrives, tarjetas SD y discos externos, y en especial para
los casos en los que importa que un archivo grande (una imagen `.img`/`.iso`, un disco virtual)
quede en una sola pieza.

```
$ xfdefrag
XFDefrag 1.1.0 - defragment FAT and exFAT drives

  1) disk4s1        exFAT  64.0 GB    PENDRIVE

Which one? [1-1, q to quit]
```

> **Haz una copia de seguridad antes de usarlo.** XFDefrag nunca deja un archivo a medio
> mover, pero los discos fallan.

## Características

- **exFAT, FAT12, FAT16 y FAT32**, en macOS y Linux.
- **Seguro ante cortes de corriente**: cada movimiento se registra antes en un diario (*journal*)
  guardado en el ordenador y, además, en un archivo oculto del propio volumen. Si el proceso se
  interrumpe, los archivos quedan intactos y `xfdefrag recover` deja el volumen limpio, también
  si conectas la unidad a otro ordenador.
- **Verificación**: los datos copiados se vuelven a leer y comparar, y al terminar se relee todo
  el volumen para comprobar que es coherente.
- **Desfragmentación selectiva**: los archivos o carpetas que indiques (`-f`); para hacerles
  sitio se pueden mover otros archivos (los fragmentados, además, se desfragmentan).
- **Carpetas**: en exFAT se desfragmentan también; en FAT se dejan en su sitio (moverlas
  obligaría a reescribir las entradas `..` de sus subcarpetas).
- **Consolidación del espacio libre** opcional (`-c`).
- **exFAT**: marca los archivos contiguos con el indicador *NoFatChain*.
- **Copia contigua** (`copy`): copia un archivo al volumen garantizando que queda en una pieza.
- **Mapa en vivo** del volumen mientras trabaja, y modo interactivo sin argumentos.
- **Modo de prueba** (`-n`) que muestra lo que haría sin tocar nada.
- **Aviso en SSD y tarjetas**: si sabe con seguridad que la unidad no tiene piezas móviles (SSD,
  NVMe, tarjeta SD en un lector interno), recuerda que la fragmentación no la hace más lenta y que
  desfragmentarla solo sirve si necesitas archivos en una pieza. En Linux, casi nada de lo que va
  por USB se puede distinguir de un disco duro, y ahí no avisa.
- Escrito en C11 sin dependencias externas.

## Instalación

Cada versión publicada en [Releases](https://github.com/dsancalm/xfdefrag/releases) trae la app
con ventana y el programa de terminal, listos para usar.

### App con ventana

| Sistema                                      | Archivo                              |
|----------------------------------------------|--------------------------------------|
| Linux x86_64                                 | `xfdefrag-gui-linux-x86_64.AppImage` |
| Linux ARM de 64 bits (aarch64)               | `xfdefrag-gui-linux-arm64.AppImage`  |
| macOS 11 o posterior (Apple Silicon e Intel) | `xfdefrag-gui-macos-universal.dmg`   |

La app lleva dentro el programa de terminal; no hace falta instalarlo aparte. Cómo funciona y
cómo se compila: [gui/README.md](gui/README.md).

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
agente de polkit la app no puede abrir las unidades: usa entonces el programa de terminal.

### Programa de terminal

Sin dependencias:

| Sistema                                         | Archivo                           |
|-------------------------------------------------|-----------------------------------|
| Linux x86_64                                    | `xfdefrag-linux-x86_64.tar.gz`    |
| Linux ARM de 64 bits (aarch64)                  | `xfdefrag-linux-arm64.tar.gz`     |
| macOS 10.13 o posterior (Apple Silicon e Intel) | `xfdefrag-macos-universal.tar.gz` |

Los de Linux están enlazados de forma estática, así que funcionan en cualquier distribución.

```sh
# Linux (en ARM cambia x86_64 por arm64)
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/xfdefrag-linux-x86_64.tar.gz
tar xzf xfdefrag-linux-x86_64.tar.gz
sudo install -m 755 xfdefrag-linux-x86_64/xfdefrag /usr/local/bin/

# macOS
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/xfdefrag-macos-universal.tar.gz
tar xzf xfdefrag-macos-universal.tar.gz
sudo mkdir -p /usr/local/bin
sudo install -m 755 xfdefrag-macos-universal/xfdefrag /usr/local/bin/
```

El binario de macOS no está firmado con un certificado de Apple. Si macOS lo bloquea la primera
vez (puede pasar si descargas el archivo con el navegador en vez de con `curl`), quítale la marca
de cuarentena con `sudo xattr -d com.apple.quarantine /usr/local/bin/xfdefrag`.

Cada versión incluye también `SHA256SUMS` para comprobar las descargas:

```sh
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS         # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS     # macOS
```

## How to build

XFDefrag es un programa de terminal. Se compila desde el código fuente igual en Linux y en
macOS; solo cambian las herramientas que necesitas tener instaladas.

### Linux

Necesitas un compilador de C y `make` (glibc). Por ejemplo:

```sh
# Debian / Ubuntu
sudo apt install build-essential git
# Fedora
sudo dnf install gcc make git
# Arch
sudo pacman -S base-devel git
```

Compila e instala:

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
make                    # genera ./xfdefrag
sudo make install       # instala en /usr/local/bin
```

Para ejecutar las pruebas instala también `python3`, `exfatprogs` y `dosfstools`.

### macOS

Requiere macOS 10.13 o posterior. Instala las herramientas de línea de comandos de Xcode (traen
`clang`, `make` y `git`); los frameworks que usa (CoreFoundation, DiskArbitration e IOKit) vienen
con el sistema:

```sh
xcode-select --install
```

Compila e instala:

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
make                    # genera ./xfdefrag para tu arquitectura
make universal          # opcional: binario para Apple Silicon e Intel a la vez
sudo make install       # instala en /usr/local/bin
```

### Comprobar la instalación

```sh
xfdefrag --version
xfdefrag list
```

Otros objetivos del `Makefile`:

| Objetivo           | Qué hace                                                    |
|--------------------|-------------------------------------------------------------|
| `make`             | Compila `./xfdefrag` para esta máquina                    |
| `make universal`   | macOS: binario universal (arm64 + x86_64)                   |
| `make test`        | Ejecuta la batería de pruebas (en Linux necesita root)      |
| `make install`     | Instala en `$(PREFIX)/bin` (por defecto `/usr/local`)       |
| `make clean`       | Borra el binario y los objetos                              |

Se puede cambiar el destino con `make install PREFIX=$HOME/.local` y empaquetar con `DESTDIR`.

## Uso

### Primeros pasos en Linux

```sh
xfdefrag list                    # localiza la unidad, p. ej. /dev/sdb1
xfdefrag check /dev/sdb1 --map   # mira cómo está (se puede hacer montada)
xfdefrag defrag /dev/sdb1        # desmonta, muestra el plan, desfragmenta y vuelve a montar
```

Sin `sudo`, cuando la unidad no se puede abrir, XFDefrag se vuelve a lanzar como root con
`pkexec`: el sistema muestra su ventana de contraseña (o la pide en la terminal si no hay
escritorio), una vez por orden. Si se cancela, no se toca nada. Con `sudo` funciona igual que
siempre. Si `pkexec` no está instalado, ejecuta el comando con `sudo`. `xfdefrag list` también
pide permiso cuando hay unidades que no puede leer; si se cancela, muestra solo las que sí puede.

### Primeros pasos en macOS

```sh
xfdefrag                            # modo interactivo: elige la unidad y listo
# o bien, paso a paso:
xfdefrag list                       # localiza la unidad, p. ej. disk4s1
xfdefrag check disk4s1 --map
xfdefrag defrag disk4s1             # desmonta, desfragmenta y vuelve a montar
```

Cuando hace falta permiso para abrir la unidad, macOS muestra su ventana de contraseña con el
nombre de XFDefrag, una vez por orden. Si no puede mostrarla (por ejemplo, por ssh), ejecuta el
comando con `sudo`.

### Referencia de comandos

```
xfdefrag                           interactivo: elige una unidad y desfragmenta
xfdefrag list                      lista los volúmenes FAT/exFAT
xfdefrag check   DEVICE [-f PATH]  informe de fragmentación (solo lectura)
xfdefrag map     DEVICE            muestra un mapa del volumen
xfdefrag defrag  DEVICE [-f PATH]  desfragmenta (todo, o solo PATH)
xfdefrag copy    FILE DEST         copia un archivo al volumen en una sola pieza
xfdefrag recover DEVICE            repara tras una ejecución interrumpida
xfdefrag FILE... o DEVICE          equivale a 'xfdefrag defrag ...'
```

`check` también acepta los alias `analyze` y `status`, y `defrag` acepta `run`.

### Qué es `DEVICE`

- Una partición: en macOS `/dev/disk4s1` o simplemente `disk4s1`; en Linux `/dev/sdb1`,
  `/dev/mmcblk0p1`…
- Un disco completo con una única partición FAT/exFAT (o usa `--partition N`). Una partición
  lógica (dentro de una partición extendida MBR) se indica con su propio dispositivo
  (`/dev/sdb5`, `disk4s5`).
- Un archivo de imagen de disco.

Para localizar la unidad usa `xfdefrag list`, `diskutil list` (macOS) o `lsblk` (Linux).

También puedes pasar archivos o carpetas tal y como aparecen en la unidad montada; XFDefrag
deduce el dispositivo solo (en macOS puedes arrastrarlos desde el Finder al Terminal):

```sh
xfdefrag defrag /Volumes/MIUNIDAD/disco.img
xfdefrag defrag -f /Volumes/MIUNIDAD/a.img -f /Volumes/MIUNIDAD/b.img
xfdefrag copy imagen.iso /Volumes/MIUNIDAD/      # DEST también puede ser DEVICE:/RUTA
xfdefrag defrag disk4s1 -f "/Imagenes de disco/a.img"   # ruta dentro del volumen
```

### Opciones

| Opción                | Descripción                                                          |
|-----------------------|----------------------------------------------------------------------|
| `-f`, `--file PATH`   | Solo este archivo o carpeta (se puede repetir); para hacerle sitio se pueden mover otros archivos (los fragmentados, además, se desfragmentan) |
| `-n`, `--dry-run`     | Muestra lo que se haría sin cambiar nada                             |
| `-y`, `--yes`         | No pide confirmación                                                 |
| `-c`, `--consolidate` | Además agrupa los archivos para que el espacio libre quede en un bloque (mueve archivos de todo el volumen, también con `-f`) |
| `-v`, `--verbose`     | Más detalle (`-vv` para aún más)                                     |
| `-q`, `--quiet`       | Solo errores y avisos                                                |
| `--map`               | Con `check`: dibuja también el mapa de clústeres                    |
| `--no-map`            | Sin mapa en vivo durante la desfragmentación                         |
| `--keep-chains`       | exFAT: no activa el indicador de contiguo (*NoFatChain*)             |
| `--no-verify`         | No relee los datos copiados para verificarlos                        |
| `--no-remount`        | Deja el volumen desmontado al terminar                               |
| `--partition N`       | Usa la partición N de un disco o imagen particionados                |
| `--force`             | Trabaja sobre un volumen marcado como *sucio* (¡repáralo antes!); el volumen sigue marcado como sucio al terminar |
| `--overwrite`         | `copy`: reemplaza un archivo existente                               |
| `--journal-dir D`     | Directorio donde guardar el diario de recuperación                   |
| `--all`               | `list`: incluye también los volúmenes no extraíbles                  |
| `--json`              | Salida para programas: un objeto JSON por línea; la línea `stop` en la entrada estándar para como Ctrl-C (ver [docs/json.md](docs/json.md)) |
| `--fd N`              | Usa el descriptor abierto `N` para `DEVICE` en lugar de abrirlo (ver [docs/json.md](docs/json.md#--fd-n-un-descriptor-ya-abierto)) |
| `-h`, `--help`        | Ayuda                                                                |
| `-V`, `--version`     | Versión                                                              |

Las opciones pueden ir antes o después del comando y sus argumentos.

### Ejemplos

```sh
# Ver cómo de fragmentada está una tarjeta SD, con mapa
sudo xfdefrag check /dev/mmcblk0p1 --map

# Simular la desfragmentación sin escribir nada (Linux)
sudo xfdefrag defrag -n /dev/sdb1

# Desfragmentar y consolidar el espacio libre, sin preguntar (macOS)
xfdefrag defrag -c -y disk4s1

# Desfragmentar solo una carpeta (macOS)
xfdefrag defrag disk4s1 -f "/Juegos"

# Trabajar sobre una imagen de disco (no hace falta root)
xfdefrag defrag pendrive.img

# Recuperar tras un corte de luz
sudo xfdefrag recover /dev/sdb1
```

**Montaje.** XFDefrag desmonta el volumen mientras trabaja y lo vuelve a montar al acabar. En
macOS usa `diskutil`. En Linux, con `sudo` usa `umount`/`mount`, y lo monta en el mismo sitio y
con las mismas opciones si lo montaba el controlador del núcleo; con un controlador FUSE
(`exfat-fuse`) solo conserva `ro`/`rw`. Sin `sudo` se lo pide a udisks (el automontador del
escritorio), que lo permite en unidades extraíbles y lo monta con sus opciones por defecto. Si
`defrag`, `copy` o `recover` terminan con el volumen pendiente de `xfdefrag recover`, o falla la
comprobación que `defrag` y `copy` hacen al terminar, dejan desmontado lo que desmontaron, para
que el sistema no lo revise ni escriba en ello antes de repararlo. En macOS, la reparación
(`recover`, o `defrag`/`copy`, que la hacen solos al empezar)
lo vuelve a montar al terminar; en Linux hay que montarlo a mano (o desconectar y conectar la
unidad). Escribir en un dispositivo de bloque requiere permisos de root o
pertenecer al grupo `disk`. `check`, `map` y `defrag -n` pueden leer un volumen montado sin
desmontarlo.

## Cómo funciona

XFDefrag lee el sistema de archivos directamente del dispositivo (desmontándolo antes de
escribir) y solo cambia la ubicación de los datos mediante una operación atómica, el
*movimiento*:

1. Registra la intención en el diario (en el ordenador y en el volumen).
2. Copia los datos a clústeres libres, escribe la nueva cadena FAT y marca esos clústeres como
   ocupados.
3. Barrera (vaciado de la caché del dispositivo) y, opcionalmente, relectura y comparación.
4. *Commit*: una sola entrada de directorio o de FAT pasa a apuntar a la copia.
5. Barrera.
6. Libera los clústeres antiguos.

Antes del paso 4 los datos originales siguen intactos y referenciados; después, lo está la copia.
Una interrupción en cualquier momento deja todos los archivos íntegros.

Sobre esa operación, el planificador coloca cada archivo fragmentado en el hueco más barato que
contenga solo clústeres libres o del propio archivo. Si no existe, saca de la zona más barata
los clústeres de otros archivos: los trozos de archivos fragmentados, uno a uno, y los archivos
contiguos, siempre enteros, sin fragmentarlos nunca. Con `-c`, al final agrupa más abajo los
archivos contiguos para juntar el espacio libre (consolidación).

### Recuperación tras una interrupción

El volumen se marca como *sucio* durante toda la ejecución. Si se interrumpe (Ctrl-C tres veces,
corte de luz, cable desconectado), al volver a ejecutar `xfdefrag` sobre esa unidad, o con
`xfdefrag recover DEVICE`, se:

1. deshace el último *commit* si quedó a medio escribir,
2. liberan los clústeres del diario que ya no pertenecen a ningún archivo,
3. resincronizan las copias de la FAT y se marca el volumen como limpio.

Si después del corte el sistema dejó la unidad marcada como limpia (macOS lo hace al volver a
conectarla, porque la monta), el diario se aplica igual. El último paso solo se deshace si sigue
tal como lo dejó la ejecución; si el sistema ya lo cambió, se deja como está y se comprueba el
volumen entero. Mientras repara, la unidad vuelve a estar marcada como sucia, por si hay otro corte.

Con un Ctrl-C, el programa se detiene limpiamente: abandona el movimiento en curso (el archivo se
queda donde estaba; si ya estaba escribiendo el cambio, lo termina), así que nada queda a medias.

El diario se guarda en dos sitios:

- **En el ordenador**: en `~/.xfdefrag`, tanto en Linux como en macOS. Si se ejecuta con
  `sudo` (o se relanza con `pkexec`), es la carpeta personal del usuario que lo invocó (no la
  de root), y los archivos del diario quedan a su nombre. Se puede cambiar con `--journal-dir` o con la variable de
  entorno `XFDEFRAG_STATE_DIR`.

  Con `sudo`, por seguridad, no se usa `~/.xfdefrag` si es un enlace simbólico, si es de otro
  usuario (que no sea root) o si otros pueden escribir en ella: `defrag` y `copy` se detienen
  con un error antes de tocar la unidad, y `recover` avisa de que no la lee.

  Las versiones anteriores guardaban el diario en `~/.local/state/xfdefrag` (o
  `$XDG_STATE_HOME/xfdefrag`) en Linux y en `~/Library/Application Support/xfdefrag` en macOS.
  Si una ejecución con una de esas versiones se interrumpió, `xfdefrag recover` sigue
  encontrando allí su diario y lo borra al terminar (salvo que se elija otro directorio con
  `--journal-dir` o `XFDEFRAG_STATE_DIR`: entonces solo se busca en ese). Con `sudo`, esa
  carpeta pasa la misma comprobación de seguridad que `~/.xfdefrag`.

- **En el volumen**: un archivo oculto de sistema, `XFDEFRAG.JNL`, en la carpeta raíz (al menos
  256 KiB; hasta 4 MiB según el tamaño del volumen, o un clúster entero, de 16 MiB como mucho, en
  volúmenes de clústeres grandes). Se crea al empezar, en el hueco libre más
  cercano al final del volumen (la zona que la desfragmentación usa en último lugar), y se borra al terminar. Si
  la unidad se desconecta a mitad y la conectas a otro ordenador, `xfdefrag recover` usa esta
  copia. No se crea en FAT12 (volúmenes de pocos MiB), ni si no hay espacio libre suficiente,
  ni si ya hay en la raíz un archivo tuyo con ese nombre (que no se toca); en esos casos solo
  queda el diario del ordenador.

  Si una ejecución con esta copia se recuperó en otro ordenador y el volumen volvió a quedar
  interrumpido después, el diario que quedó en el primer ordenador es antiguo: `recover` no lo
  aplica y pide reparar el volumen (o recuperarlo en el ordenador de la última ejecución).

### Códigos de salida

| Código | Significado                                                       |
|--------|-------------------------------------------------------------------|
| `0`    | Correcto                                                          |
| `1`    | Error                                                             |
| `2`    | Uso incorrecto (argumentos)                                       |
| `3`    | Detenido (`defrag`/`copy`: Ctrl-C, `stop` o no se puede escribir la salida; `recover`: Ctrl-C al abrir el volumen); archivos intactos |
| `4`    | Hace falta `xfdefrag recover`; lo que XFDefrag desmontó queda desmontado |

## Estructura del proyecto

```
src/
  main.c              línea de comandos y comandos
  xfdefrag.h          definiciones compartidas
  disk.c              acceso al dispositivo o imagen, particiones
  vol.c               modelo del volumen (árbol de archivos, extensiones, mapa de clústeres)
  fat.c, exfat.c      lectura y escritura de cada sistema de archivos
  defrag.c            motor de desfragmentación y planificador
  copy.c              comando copy (copia contigua)
  journal.c           diario de recuperación ante fallos
  report.c            informes, mapa y vista en vivo
  util.c              utilidades (mensajes, memoria, UTF-16, CRC…)
  json.c              salida --json y parada por la entrada estándar
  platform_linux.c    integración con Linux (montajes, listado de volúmenes)
  platform_macos.c    integración con macOS (DiskArbitration, IOKit)
tests/
  run_tests.py        pruebas de extremo a extremo con los controladores reales del SO
  stress_full.py      prueba de estrés con un volumen casi lleno
  fsinspect.py        lector FAT/exFAT independiente usado por las pruebas
docs/
  json.md             contrato de la salida --json (eventos, campos, códigos)
```

## Pruebas

Las pruebas formatean imágenes con el `mkfs` del sistema, las fragmentan escribiendo a través del
controlador del SO y, después de cada ejecución de XFDefrag, comprueban que `fsck` pasa, que
el SHA-256 de todos los archivos coincide y que un lector independiente (`fsinspect.py`) confirma
que ya no hay fragmentación. También simulan cortes de corriente en mitad de una escritura.

```sh
make test                              # batería completa
python3 tests/run_tests.py --quick     # versión reducida
python3 tests/run_tests.py --only copy # solo los casos cuyo nombre contiene "copy"
python3 tests/stress_full.py exfat     # prueba de estrés
```

- **macOS**: funciona como usuario normal (usa `hdiutil` y `diskutil`).
- **Linux**: necesita root (`losetup`, `mount`) y los paquetes `exfatprogs` y `dosfstools`.

Cada *pull request* se compila automáticamente con GitHub Actions en Linux (gcc y clang) y en
macOS (incluido el binario universal), y se prueba con `--quick` en Linux (gcc) y `--short` en
macOS.
Al fusionar en `main` un cambio de `XFDEFRAG_VERSION` (o al subir una etiqueta de versión
`vX.Y.Z`), GitHub Actions compila los binarios y los publica
en *Releases* (ver [CONTRIBUTING.md](CONTRIBUTING.md#publicar-una-versión)).

Más detalles en [CONTRIBUTING.md](CONTRIBUTING.md).

## Contribuir

Las contribuciones son bienvenidas. Lee la [guía de contribución](CONTRIBUTING.md) antes de abrir
un *issue* o un *pull request*.

## Licencia

Distribuido bajo la licencia MIT. Consulta el archivo [LICENSE](LICENSE). Cada archivo de código
lo indica con `SPDX-License-Identifier: MIT`.
