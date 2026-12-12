# xfdefrag (`tinydefrag`)

Desfragmentador para volúmenes **exFAT** y **FAT12/16/32** en **macOS** y **Linux**.

Trabaja directamente sobre particiones, discos completos (con una sola partición FAT/exFAT) o
imágenes de disco. Está pensado para pendrives, tarjetas SD y discos externos, y en especial para
los casos en los que importa que un archivo grande (una imagen `.img`/`.iso`, un disco virtual)
quede en una sola pieza.

```
$ tinydefrag
tinydefrag 1.0.0 - defragment FAT and exFAT drives

  1) disk4s1        exFAT  64.0 GB    PENDRIVE

Which one? [1-1, q to quit]
```

> **Haz una copia de seguridad antes de usarlo.** `tinydefrag` nunca deja un archivo a medio
> mover, pero los discos fallan.

## Características

- **exFAT, FAT12, FAT16 y FAT32**, en macOS y Linux.
- **Seguro ante cortes de corriente**: cada movimiento se registra antes en un diario (*journal*)
  guardado en el ordenador, no en el volumen. Si el proceso se interrumpe, los archivos quedan
  intactos y `tinydefrag recover` deja el volumen limpio.
- **Verificación**: los datos copiados se vuelven a leer y comparar, y al terminar se relee todo
  el volumen para comprobar que es coherente.
- **Desfragmentación selectiva**: solo los archivos o carpetas que indiques (`-f`).
- **Consolidación del espacio libre** opcional (`-c`).
- **exFAT**: marca los archivos contiguos con el indicador *NoFatChain*.
- **Copia contigua** (`copy`): copia un archivo al volumen garantizando que queda en una pieza.
- **Mapa en vivo** del volumen mientras trabaja, y modo interactivo sin argumentos.
- **Modo de prueba** (`-n`) que muestra lo que haría sin tocar nada.
- Escrito en C11 sin dependencias externas.

## Instalación

`tinydefrag` es un programa de terminal. Se compila desde el código fuente igual en Linux y en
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
make                    # genera ./tinydefrag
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
make                    # genera ./tinydefrag para tu arquitectura
make universal          # opcional: binario para Apple Silicon e Intel a la vez
sudo make install       # instala en /usr/local/bin
```

### Comprobar la instalación

```sh
tinydefrag --version
tinydefrag list
```

Otros objetivos del `Makefile`:

| Objetivo           | Qué hace                                                    |
|--------------------|-------------------------------------------------------------|
| `make`             | Compila `./tinydefrag` para esta máquina                    |
| `make universal`   | macOS: binario universal (arm64 + x86_64)                   |
| `make test`        | Ejecuta la batería de pruebas (en Linux necesita root)      |
| `make install`     | Instala en `$(PREFIX)/bin` (por defecto `/usr/local`)       |
| `make clean`       | Borra el binario y los objetos                              |

Se puede cambiar el destino con `make install PREFIX=$HOME/.local` y empaquetar con `DESTDIR`.

## Uso

### Primeros pasos en Linux

```sh
tinydefrag list                       # localiza la unidad, p. ej. /dev/sdb1
tinydefrag check /dev/sdb1 --map      # mira cómo está (se puede hacer montada)
sudo umount /dev/sdb1                 # en Linux hay que desmontarla a mano
sudo tinydefrag defrag /dev/sdb1      # muestra el plan y pide confirmación
```

### Primeros pasos en macOS

```sh
tinydefrag                            # modo interactivo: elige la unidad y listo
# o bien, paso a paso:
tinydefrag list                       # localiza la unidad, p. ej. disk4s1
tinydefrag check disk4s1 --map
tinydefrag defrag disk4s1             # desmonta, desfragmenta y vuelve a montar
```

Si macOS deniega el acceso al dispositivo, ejecuta el comando con `sudo`.

### Referencia de comandos

```
tinydefrag                           interactivo: elige una unidad y desfragmenta
tinydefrag list                      lista los volúmenes FAT/exFAT
tinydefrag check   DEVICE [-f PATH]  informe de fragmentación (solo lectura)
tinydefrag map     DEVICE            muestra un mapa del volumen
tinydefrag defrag  DEVICE [-f PATH]  desfragmenta (todo, o solo PATH)
tinydefrag copy    FILE DEST         copia un archivo al volumen en una sola pieza
tinydefrag recover DEVICE            repara tras una ejecución interrumpida
tinydefrag FILE... o DEVICE          equivale a 'tinydefrag defrag ...'
```

`check` también acepta los alias `analyze` y `status`, y `defrag` acepta `run`.

### Qué es `DEVICE`

- Una partición: en macOS `/dev/disk4s1` o simplemente `disk4s1`; en Linux `/dev/sdb1`,
  `/dev/mmcblk0p1`…
- Un disco completo con una única partición FAT/exFAT (o usa `--partition N`).
- Un archivo de imagen de disco.

Para localizar la unidad usa `tinydefrag list`, `diskutil list` (macOS) o `lsblk` (Linux).

También puedes pasar archivos o carpetas tal y como aparecen en la unidad montada; `tinydefrag`
deduce el dispositivo solo (en macOS puedes arrastrarlos desde el Finder al Terminal):

```sh
tinydefrag defrag /Volumes/MIUNIDAD/disco.img
tinydefrag defrag -f /Volumes/MIUNIDAD/a.img -f /Volumes/MIUNIDAD/b.img
tinydefrag copy imagen.iso /Volumes/MIUNIDAD/      # DEST también puede ser DEVICE:/RUTA
tinydefrag defrag disk4s1 -f "/Imagenes de disco/a.img"   # ruta dentro del volumen
```

### Opciones

| Opción                | Descripción                                                          |
|-----------------------|----------------------------------------------------------------------|
| `-f`, `--file PATH`   | Solo este archivo o carpeta (se puede repetir)                       |
| `-n`, `--dry-run`     | Muestra lo que se haría sin cambiar nada                             |
| `-y`, `--yes`         | No pide confirmación                                                 |
| `-c`, `--consolidate` | Además agrupa los archivos para que el espacio libre quede en un bloque |
| `-v`, `--verbose`     | Más detalle (`-vv` para aún más)                                     |
| `-q`, `--quiet`       | Solo errores                                                         |
| `--map`               | Con `check`: dibuja también el mapa de clústeres                    |
| `--no-map`            | Sin mapa en vivo durante la desfragmentación                         |
| `--keep-chains`       | exFAT: no activa el indicador de contiguo (*NoFatChain*)             |
| `--no-verify`         | No relee los datos copiados para verificarlos                        |
| `--no-remount`        | macOS: deja el volumen desmontado al terminar                        |
| `--partition N`       | Usa la partición N de un disco o imagen particionados                |
| `--force`             | Trabaja sobre un volumen marcado como *sucio* (¡repáralo antes!)     |
| `--overwrite`         | `copy`: reemplaza un archivo existente                               |
| `--journal-dir D`     | Directorio donde guardar el diario de recuperación                   |
| `--all`               | `list`: incluye también los volúmenes no extraíbles                  |
| `-h`, `--help`        | Ayuda                                                                |
| `-V`, `--version`     | Versión                                                              |

Las opciones pueden ir antes o después del comando y sus argumentos.

### Ejemplos

```sh
# Ver cómo de fragmentada está una tarjeta SD, con mapa
tinydefrag check /dev/mmcblk0p1 --map

# Simular la desfragmentación sin escribir nada (Linux)
sudo tinydefrag defrag -n /dev/sdb1

# Desfragmentar y consolidar el espacio libre, sin preguntar (macOS)
tinydefrag defrag -c -y disk4s1

# Desfragmentar solo una carpeta (macOS)
tinydefrag defrag disk4s1 -f "/Juegos"

# Trabajar sobre una imagen de disco (no hace falta root)
tinydefrag defrag pendrive.img

# Recuperar tras un corte de luz
sudo tinydefrag recover /dev/sdb1
```

**Montaje.** En macOS, `tinydefrag` desmonta el volumen mientras trabaja y lo vuelve a montar al
acabar. En Linux no lo hace por ti: desmonta la unidad antes (`sudo umount /media/...`) y
ejecuta el programa con `sudo`, ya que escribir en dispositivos de bloque requiere permisos de
root. `check`, `map` y `defrag -n` pueden leer un volumen montado sin desmontarlo.

## Cómo funciona

`tinydefrag` lee el sistema de archivos directamente del dispositivo (desmontándolo antes de
escribir) y solo cambia la ubicación de los datos mediante una operación atómica, el
*movimiento*:

1. Registra la intención en el diario (en el ordenador).
2. Copia los datos a clústeres libres, escribe la nueva cadena FAT y marca esos clústeres como
   ocupados.
3. Barrera (vaciado de la caché del dispositivo) y, opcionalmente, relectura y comparación.
4. *Commit*: una sola entrada de directorio o de FAT pasa a apuntar a la copia.
5. Barrera.
6. Libera los clústeres antiguos.

Antes del paso 4 los datos originales siguen intactos y referenciados; después, lo está la copia.
Una interrupción en cualquier momento deja todos los archivos íntegros.

Sobre esa operación, el planificador coloca cada archivo fragmentado en el hueco más barato que
contenga solo clústeres libres o del propio archivo. Si no existe, empaqueta otros archivos más
abajo (consolidación) y, como último recurso, reubica archivos contiguos enteros sin
fragmentarlos nunca.

### Recuperación tras una interrupción

El volumen se marca como *sucio* durante toda la ejecución. Si se interrumpe (Ctrl-C tres veces,
corte de luz, cable desconectado), al volver a ejecutar `tinydefrag` sobre esa unidad, o con
`tinydefrag recover DEVICE`, se:

1. deshace el último *commit* si quedó a medio escribir,
2. liberan los clústeres del diario que ya no pertenecen a ningún archivo,
3. resincronizan las copias de la FAT y se marca el volumen como limpio.

Con un Ctrl-C, el programa termina el paso en curso y se detiene limpiamente.

El diario se guarda en:

| Sistema | Ruta por defecto                                                              |
|---------|-------------------------------------------------------------------------------|
| Linux   | `$XDG_STATE_HOME/tinydefrag` o `~/.local/state/tinydefrag`                    |
| macOS   | `~/Library/Application Support/tinydefrag`                                    |

Se puede cambiar con `--journal-dir` o con la variable de entorno `TINYDEFRAG_STATE_DIR`. Si se
ejecuta con `sudo`, los archivos del diario quedan a nombre del usuario que lo invocó.

### Códigos de salida

| Código | Significado                                                       |
|--------|-------------------------------------------------------------------|
| `0`    | Correcto                                                          |
| `1`    | Error                                                             |
| `2`    | Uso incorrecto (argumentos)                                       |
| `3`    | Detenido por el usuario antes de terminar (archivos intactos)    |
| `4`    | Hace falta ejecutar `tinydefrag recover`                          |

## Estructura del proyecto

```
src/
  main.c              línea de comandos y comandos
  tinydefrag.h        definiciones compartidas
  disk.c              acceso al dispositivo o imagen, particiones
  vol.c               modelo del volumen (árbol de archivos, extensiones, mapa de clústeres)
  fat.c, exfat.c      lectura y escritura de cada sistema de archivos
  defrag.c            motor de desfragmentación y planificador
  copy.c              comando copy (copia contigua)
  journal.c           diario de recuperación ante fallos
  report.c            informes, mapa y vista en vivo
  util.c              utilidades (mensajes, memoria, UTF-16, CRC…)
  platform_linux.c    integración con Linux (montajes, listado de volúmenes)
  platform_macos.c    integración con macOS (DiskArbitration, IOKit)
tests/
  run_tests.py        pruebas de extremo a extremo con los controladores reales del SO
  stress_full.py      prueba de estrés con un volumen casi lleno
  fsinspect.py        lector FAT/exFAT independiente usado por las pruebas
```

## Pruebas

Las pruebas formatean imágenes con el `mkfs` del sistema, las fragmentan escribiendo a través del
controlador del SO y, después de cada ejecución de `tinydefrag`, comprueban que `fsck` pasa, que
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

Más detalles en [CONTRIBUTING.md](CONTRIBUTING.md).

## Contribuir

Las contribuciones son bienvenidas. Lee la [guía de contribución](CONTRIBUTING.md) antes de abrir
un *issue* o un *pull request*.

## Licencia

Distribuido bajo la licencia MIT. Consulta el archivo [LICENSE](LICENSE).
