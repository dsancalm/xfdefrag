# Salida para programas: `--json`

Con `--json`, XFDefrag escribe en la salida estándar un objeto JSON por línea
([JSON Lines](https://jsonlines.org/)) y nada más. Es la interfaz que usa la
aplicación gráfica, y la que puede usar cualquier otro programa. Este documento
es el contrato: nombres de eventos, campos, códigos de error y cómo parar.

```
xfdefrag check --map --json /dev/sdb1
xfdefrag defrag -n -c --json /dev/sdb1        # plan, sin cambiar nada
xfdefrag defrag -y -c --json /dev/sdb1        # ejecución
```

## Reglas generales

- Cada línea es un objeto con `"v"` (versión del formato, hoy `1`) y `"event"`
  (qué es). Un programa debe ignorar los eventos y campos que no conozca: se
  pueden añadir en versiones futuras sin cambiar `"v"`. Un cambio incompatible sí
  sube `"v"`.
- La última línea es siempre `done`, con el código de salida. Si falta, el
  proceso murió (por ejemplo, tres Ctrl-C seguidos o un fallo grave). En ese caso,
  usa el código de salida del proceso.
- Los textos para personas (los mismos que sin `--json`) van a la salida de
  error. Sirven de registro; no forman parte del contrato.
- Todas las cadenas son UTF-8 válido. Los nombres que no lo son en el volumen
  llegan con `U+FFFD` en lugar de los bytes inválidos.
- Los números son enteros sin signo, salvo `elapsed` (segundos, con decimales).
- Las rutas de archivos y carpetas son rutas dentro del volumen (`/Fotos/a.jpg`).
- Los mensajes (`message`) están en inglés. Para mostrar un texto traducido, el
  programa usa `code`.
- `--json` exige un comando (sin comando, XFDefrag sería interactivo). `defrag`
  que vaya a escribir exige `-y` (o `-n`): no se puede preguntar porque la
  entrada estándar se usa para parar. `copy` no pregunta; sin `-y` solo falla
  (error `usage`) si antes tiene que reparar una ejecución interrumpida.
- `--no-map` no tiene efecto con `--json`: siempre hay eventos `progress`.
- `-q` calla los textos informativos de la salida de error, no los eventos.

## Parar

Mientras XFDefrag corre con `--json`, lee la entrada estándar. La línea `stop`
(o que se cierre la entrada estándar) equivale al primer Ctrl-C: abandona el
movimiento en curso (el archivo se queda donde estaba; si ya estaba escribiendo el
cambio en la FAT o en la carpeta, lo termina) y para. Nada queda a medias, el
volumen queda consistente y la salida es `3`.

Por eso **la entrada estándar debe ser una tubería abierta** mientras dure el
proceso. Si es `/dev/null` o se cierra, XFDefrag para enseguida. En `check`,
`map`, `list` y `recover` no tiene efecto (una reparación no se interrumpe); la
reparación automática al empezar `defrag`/`copy` también termina antes de parar.
`defrag -n` sí se para (`result` con `stopped: true` y totales incompletos).

La salida de error también hay que leerla sin pausa (o mandarla a un archivo):
con `--json` todos los textos van ahí, y si su tubería se llena XFDefrag se queda
esperando.

Si no se puede escribir en la salida estándar (quien la lee desaparece o hay
cualquier otro error de escritura), XFDefrag para igual que con `stop` en lugar de
morir por `SIGPIPE`; no habrá `done`.

## `--fd N`: un descriptor ya abierto

`--fd N` hace que XFDefrag use el descriptor `N`, heredado del proceso que lo
lanza, en lugar de abrir `DEVICE`. Es lo que usa la aplicación, que abre la unidad
una sola vez al elegirla (en Linux con udisks2, `OpenDevice`; en macOS con el
permiso que da la ventana del sistema y `authopen -extauth`) y no tiene permiso
para abrir el dispositivo por sí misma. `DEVICE` se sigue indicando:

```
xfdefrag defrag -y --json --fd 3 /dev/sdb1
```

- El descriptor tiene que ser `DEVICE`: el mismo dispositivo (`st_rdev`) o, con
  una imagen, el mismo archivo. Si no, error `fd_mismatch`. En macOS XFDefrag usa
  el nodo sin caché (`/dev/rdiskN…`), así que el descriptor tendría que ser de ese.
- Para escribir (`defrag`, `copy`, `recover`) tiene que estar abierto para
  lectura y escritura. Si no, error `fd_mismatch`.
- `N` no puede ser 0, 1 ni 2 (son la entrada, la salida y la salida de error).
- Con `--fd`, XFDefrag no desmonta ni vuelve a montar nada: si el volumen está
  montado y hay que escribir, error `mounted`. Desmontar y montar es cosa de
  quien lanza XFDefrag.
- XFDefrag usa una copia del descriptor y marca el original para que no lo
  hereden los procesos que lance.

Sin `--fd`, en Linux y sin ser root, XFDefrag no se relanza con `pkexec` cuando
lleva `--json` (la entrada es la de `stop`): da el error `permission`. Las
opciones `--pkexec-cwd` y `--pkexec-env` son internas de ese relanzamiento.

## Códigos de salida

Los mismos que sin `--json` (y el campo `exit` de `done`):

| Código | Significado                                                         |
|--------|---------------------------------------------------------------------|
| `0`    | Correcto                                                            |
| `1`    | Error (ver los eventos `error`)                                     |
| `2`    | Uso incorrecto (argumentos)                                         |
| `3`    | Parado (`defrag`/`copy`: `stop`, Ctrl-C o no se puede escribir la salida; `recover`: Ctrl-C al abrir el volumen); los archivos están intactos |
| `4`    | Hace falta `xfdefrag recover DEVICE`; lo que XFDefrag desmontó queda desmontado |

Con `1` y un error `inconsistent` (tras escribir) o cuando solo fsck puede
repararlo, y con `2` si no se confirmó la reparación previa, también queda
desmontado lo que XFDefrag desmontó.

## Eventos

### Comunes

**`error`** y **`warning`**: un error o un aviso.

| Campo     | Tipo   | Descripción                                   |
|-----------|--------|-----------------------------------------------|
| `code`    | cadena | Qué pasó (tabla de códigos más abajo)          |
| `message` | cadena | El mensaje en inglés, como en la terminal      |

**`done`**: siempre la última línea. `exit`: código de salida.

**`version`** (con `-V`): `version`, por ejemplo `"1.1.0"`.

### `list`

**`volume`**, uno por volumen FAT/exFAT encontrado (ninguno si no hay):

| Campo        | Tipo     | Descripción                                    |
|--------------|----------|------------------------------------------------|
| `device`     | cadena   | `/dev/sdb1`, `/dev/disk4s1`                    |
| `fs`         | cadena   | `FAT` o `exFAT` (el tipo exacto, FAT12/16/32, lo da `info` de `check`) |
| `label`      | cadena   | Nombre del volumen (`""` si no tiene)          |
| `mounted_at` | cadena   | Punto de montaje (`""` si no está montado)     |
| `size`       | entero   | Tamaño en bytes                                |
| `removable`  | booleano | Extraíble o externo: en Linux, el indicador `removable` del núcleo, conexión USB o tarjeta SD (`mmcblk`); en macOS, no interno o soporte extraíble o expulsable. Sin `--all`, `list` solo da estos |
| `internal`   | booleano | Disco interno: en macOS, lo que dice el sistema; en Linux, lo contrario de `removable` |

### `check` (también `analyze`, `status`), `map` y el principio de `defrag`

**`info`**, el volumen:

| Campo           | Descripción                                          |
|-----------------|------------------------------------------------------|
| `device`        | Lo indicado como `DEVICE`                            |
| `fs`            | `FAT12`, `FAT16`, `FAT32` o `exFAT`                  |
| `label`         | Nombre del volumen                                   |
| `cluster_size`  | Bytes por clúster                                    |
| `clusters`      | Número de clústeres                                  |
| `total_bytes`   | Capacidad (clústeres × tamaño)                       |
| `free_bytes`    | Espacio libre                                        |
| `files`         | Archivos                                             |
| `folders`       | Carpetas                                             |
| `free_pieces`   | Trozos en que está partido el espacio libre          |
| `largest_free`  | Bytes del trozo libre más grande                     |
| `lost_clusters` | Clústeres ocupados que no son de ningún archivo      |
| `bad_clusters`  | Clústeres defectuosos                                |
| `media`         | `solid` si se sabe seguro que la unidad no tiene piezas móviles (SSD, NVMe, tarjeta SD), `hdd` si el sistema la declara giratoria (disco duro), `unknown` si no se sabe (imágenes, unidades virtuales y en Linux casi todo lo que va por USB) |

**`fragmentation`** (sin `-f`), el resumen:

| Campo           | Descripción                                                    |
|-----------------|----------------------------------------------------------------|
| `files`         | Archivos fragmentados                                          |
| `folders`       | Carpetas fragmentadas que se moverán (solo exFAT: en FAT las carpetas no se mueven y cuentan en `left_in_place`) |
| `bytes`         | Bytes de los fragmentados                                      |
| `pieces`        | Trozos que suman                                               |
| `unflagged`     | exFAT: archivos contiguos sin el indicador *NoFatChain*        |
| `left_in_place` | Carpetas o áreas del sistema fragmentadas que no se mueven     |
| `listed`        | Cuántos eventos `file` siguen (como mucho 500)                 |

Detrás van los eventos **`file`** de los fragmentados, los de más trozos
primero.

**`selection`** (con `-f`), en lugar de `fragmentation`: `items` (archivos y
carpetas elegidos) y `listed` (cuántos `file` siguen, como mucho 500). Detrás, un
`file` por cada uno, fragmentado o no.

**`file`**:

| Campo       | Tipo     | Descripción                                          |
|-------------|----------|------------------------------------------------------|
| `path`      | cadena   | Ruta dentro del volumen                              |
| `folder`    | booleano | Es una carpeta                                       |
| `size`      | entero   | Bytes                                                |
| `pieces`    | entero   | Trozos (1 = contiguo)                                |
| `movable`   | booleano | XFDefrag puede moverlo                               |
| `unflagged` | booleano | exFAT: contiguo pero sin *NoFatChain*                |

**`folder`** (solo `check`/`analyze`/`status`), uno por carpeta del volumen,
después de los `file`: `path`. La raíz `/` no se lista. Sirve para elegir dónde
deja `copy` el archivo sin montar la unidad.

**`map`** (con `check --map`, con `map`, y al empezar `defrag`), el mapa de
clústeres:

| Campo          | Descripción                                               |
|----------------|-----------------------------------------------------------|
| `per`          | Clústeres por celda                                       |
| `cluster_size` | Bytes por clúster                                         |
| `clusters`     | Número de clústeres                                       |
| `cells`        | Una cifra por celda (unas 2048 celdas; la última puede tener menos clústeres) |

Cifras de `cells`, de la primera celda (clúster 2) a la última:

| Cifra | Significado                                                  |
|-------|--------------------------------------------------------------|
| `0`   | Libre                                                        |
| `1`   | En uso                                                       |
| `2`   | Contiene parte de un archivo o carpeta fragmentado que XFDefrag moverá |
| `3`   | Áreas del sistema: carpeta raíz, diario, clústeres perdidos  |
| `4`   | Leyéndose ahora (solo en `progress`)                         |
| `5`   | Escribiéndose ahora (solo en `progress`)                     |

Las demás carpetas, también las fragmentadas que se dejan en su sitio (en FAT,
todas), salen como `1`.

Una celda de varios clústeres toma la clase más importante de los suyos: `2` si
alguno es de algo fragmentado que se moverá; si no, `1` si alguno está en uso; si
no, `3` si alguno es del sistema; si no, `0`.

### `defrag` (también `run`)

Orden: `recover` (solo si había una ejecución interrumpida y se repara), `info`,
`fragmentation` o `selection` con sus `file`, `plan`, y si hay algo que hacer:
`map`, `progress`…, `result`, `recheck` (solo si se escribió), `done`. Los casos
que se salen de ese orden:

- Si falla la escritura que confirma un paso (también la que crea el diario en el
  volumen) o el cierre, no hay `result`. Sale un `error` y la salida es `4`.
- Si falla la copia de los datos, el paso se deshace. Hay `result` y `recheck`, y
  la salida es `1`.
- Si no se puede preparar el diario (después de `plan`), no hay `map` ni `result`.
  Sale un `error` (`journal`/`io`), quizá un `recover` que deshace la marca de
  sucio, y la salida es `1`. Si esa reparación falla, la salida es `4` (o `1` si
  solo fsck puede repararlo).
- Si se para antes de escribir nada, salen `plan`, `result` (`stopped: true`,
  totales a 0) y `done`, con salida `3`.
- Un Ctrl-C o `SIGTERM` mientras se abre el volumen (al desmontarlo o al pedir
  permiso) termina solo con `done` (salida `3`), quizá tras un `error`.

**`plan`**, siempre, también si no hay nada que hacer:

| Campo             | Tipo     | Descripción                                        |
|-------------------|----------|----------------------------------------------------|
| `defragment`      | entero   | Archivos y carpetas (solo exFAT) a desfragmentar   |
| `mark_contiguous` | entero   | exFAT: archivos contiguos a marcar *NoFatChain*    |
| `consolidate`     | booleano | Se agrupará el espacio libre (`-c`)                |
| `nothing_to_do`   | booleano | No hay nada que hacer: después solo viene `done` (quizá tras algún `warning`) |
| `dry_run`         | booleano | Es un plan de `-n`                                 |

El plan de `-n` y el de la ejecución real coinciden (salvo `dry_run`) si el
volumen no ha cambiado entre medias. La aplicación los compara y envía `stop` si
no coinciden.

Los totales que solo se conocen simulando (bytes que se copiarán, pasos, archivos
que se moverán para agrupar) no están en `plan`: salen del `result` de la
ejecución con `-n`, que hace toda la simulación sin escribir (`bytes_copied`,
`steps`, `defragmented`, `packed`, `marked_contiguous`). La ejecución real puede
dar cifras algo distintas (reserva sitio para el diario en la unidad), así que
sirven para el porcentaje y no para comparar.

**`progress`**, como mucho unas cuatro veces por segundo, más uno al empezar y otro
al acabar:

| Campo          | Tipo     | Descripción                                          |
|----------------|----------|------------------------------------------------------|
| `phase`        | cadena   | Qué se hace (tabla siguiente)                        |
| `path`         | cadena   | Archivo en curso (`""` si no hay)                    |
| `item`         | entero   | Con `defragment`: número del archivo en curso        |
| `items`        | entero   | Con `defragment`: archivos a desfragmentar en total  |
| `bytes_copied` | entero   | Bytes copiados hasta ahora                           |
| `files_done`   | entero   | Archivos ya desfragmentados                          |
| `files_packed` | entero   | Archivos ya movidos para agrupar el espacio libre (`-c`) |
| `steps`        | entero   | Pasos (movimientos) hechos                           |
| `elapsed`      | número   | Segundos desde el principio                          |
| `stopping`     | booleano | Se ha pedido parar: está dejando el movimiento en curso |
| `cells`        | cadena   | El mapa ahora, con la misma geometría que `map`      |

`item` puede repetirse o no llegar a `items`: los archivos que se parten al hacer
sitio vuelven a la cola.

| `phase`           | Significado                                         |
|-------------------|-----------------------------------------------------|
| `start`           | Empezando                                           |
| `defragment`      | Desfragmentando `path`                              |
| `make_room`       | Segundo intento: haciendo sitio para `path`         |
| `consolidate`     | Agrupando el espacio libre (`path`: archivo que se mueve) |
| `mark_contiguous` | exFAT: marcando archivos contiguos                  |
| `done`            | Terminado (último `progress`)                       |

**`result`**:

| Campo               | Tipo     | Descripción                                       |
|---------------------|----------|---------------------------------------------------|
| `dry_run`           | booleano | Fue `-n`: no se cambió nada                       |
| `stopped`           | booleano | Se paró antes de terminar                         |
| `defragmented`      | entero   | Archivos y carpetas (solo exFAT) desfragmentados  |
| `failed`            | entero   | Los que no se pudieron desfragmentar (avisos `not_defragmented`) |
| `bytes_copied`      | entero   | Bytes copiados                                    |
| `steps`             | entero   | Pasos                                             |
| `packed`            | entero   | Archivos movidos para agrupar el espacio libre    |
| `marked_contiguous` | entero   | Archivos marcados *NoFatChain*                    |
| `elapsed`           | número   | Segundos                                          |

**`not_defragmented`**, detrás de cada aviso `not_defragmented`: el archivo que
no cupo en una pieza. `path`, `needs` (bytes que necesita contiguos),
`largest_free` (el mayor hueco libre que quedó) y `free_bytes` (libre en total:
puede ser mucho más, pero en huecos menores).

**`recheck`**, después de escribir: XFDefrag vuelve a leer el volumen y lo
comprueba. `consistent` (booleano) y `fragmented` (lo que sigue fragmentado de lo
que se pidió; en `copy`, siempre `0`).

### `copy`

Orden: `recover` (si hacía falta), `copy`, `progress`…, `recheck`, `done`. Con
`-n`: `copy` (`dry_run: true`) y `done` (`-n` no repara: no hay `recover`).
`copy` sale justo antes de copiar los datos: si la copia se para o falla antes
(también mientras hace crecer la carpeta), no hay `copy` ni `progress`, y
`recheck` solo sale si la copia terminó bien. Si se para antes de tocar el
volumen, solo hay `done` (salida `3`); con un Ctrl-C o `SIGTERM` mientras se abre
el volumen (al desmontarlo o al pedir permiso), quizá tras un `error`. Si la
copia se para o falla después de empezar a escribir, XFDefrag deshace lo empezado
y lo cuenta con un evento `recover` antes de `done`. Si falla una confirmación
(commit: la del archivo, la que hace crecer la carpeta o la que crea el diario en
el volumen), el cierre o la reparación automática, no hay `recover`: un `error` y
salida `4` (o `1` si solo fsck puede repararlo). Si falla la copia de los datos, se
deshace (evento `recover`) y la salida es `1`.

**`copy`**: `source` (archivo de origen), `dest` (ruta en el volumen), `size`,
`first_cluster` y `clusters` (dónde queda, en una pieza), `replace` (sustituye un
archivo existente, `--overwrite`) y `dry_run`.

**`progress`** con `phase` `copy`: `bytes_copied`, `bytes_total`, `elapsed` y
`stopping`. Parada: salida `3`; el archivo no se copia (si iba a sustituir a uno
existente, ese queda como estaba), aunque la carpeta de destino, o la raíz, puede
haber crecido un clúster.

### `recover`

Un Ctrl-C o `SIGTERM` mientras se abre el volumen (al desmontarlo o al pedir
permiso) termina solo con `done` (salida `3`), quizá tras un `error`.

**`recover`**:

| Campo               | Tipo     | Descripción                                        |
|---------------------|----------|----------------------------------------------------|
| `found`             | booleano | Había una ejecución interrumpida                   |
| `steps`             | entero   | Con `found`: pasos pendientes en el diario         |
| `rolled_back`       | booleano | Con `found`: se deshizo el último paso a medias    |
| `released_clusters` | entero   | Con `found`: clústeres huérfanos liberados         |
| `resynced`          | booleano | Con `found`: se igualaron las copias de la FAT     |
| `system_changed`    | booleano | Con `found`: el volumen estaba marcado como limpio y el sistema había cambiado lo que tocaba el último paso, así que se dejó como estaba (el volumen se comprueba entero) |
| `dirty`             | booleano | El volumen queda (o estaba) marcado como sucio     |

## Códigos

### Errores (`error`)

| `code`               | Cuándo                                                              |
|----------------------|---------------------------------------------------------------------|
| `usage`              | Argumentos incorrectos; falta `-y`; `--json` sin comando             |
| `not_found`          | `DEVICE` no existe (una ruta `/dev/…`, una imagen que se indica como `DEVICE`). Un nombre que no existe y no parece un dispositivo se toma como ruta dentro del volumen y da `usage` |
| `not_device`         | `DEVICE` no es un dispositivo ni una imagen                         |
| `not_fat`            | No hay un sistema FAT/exFAT (o la partición elegida no lo es). Con una ruta de una unidad de otro formato, la salida es `2` |
| `unsupported`        | Un FAT/exFAT sano que XFDefrag no admite (TexFAT, variantes raras, entradas de directorio desconocidas, demasiados clústeres) |
| `several_partitions` | Hay varias particiones FAT/exFAT, o alguna que no se puede leer: elegir una con `--partition N` |
| `mounted`            | Montado y no se puede desmontar aquí (imagen montada, o `--fd`)      |
| `unmount_failed`     | No se pudo desmontar (algo lo está usando, o falta permiso con udisks) |
| `permission`         | Sin permiso para abrir o desmontar el dispositivo (incluye cancelar la ventana de contraseña del sistema) |
| `busy`               | El dispositivo está en uso                                           |
| `dirty`              | El volumen está marcado como sucio: repararlo (o `--force`)          |
| `inconsistent`       | La estructura del volumen tiene errores, o no los pasa al volver a comprobarlo |
| `io`                 | Error de lectura o escritura, o la verificación de lo copiado falló  |
| `journal`            | No se puede crear o escribir el diario de recuperación, o el del disco está incompleto |
| `source_permission`  | `copy`: no hay permiso para leer el archivo de origen                |
| `source_io`          | `copy`: error al leer el archivo de origen, o se acortó durante la copia (la unidad de destino no tiene la culpa) |
| `no_such_file`       | La ruta de `-f`, el archivo de origen de `copy` o su carpeta de destino no existe, o el origen no es un archivo normal |
| `source_on_dest`     | `copy`: el archivo de origen está en la unidad de destino (en el mismo volumen o en otra partición del mismo disco), que se desmonta antes de leerlo. La salida es `2` |
| `fd_mismatch`        | `--fd N` no es `DEVICE` o no está abierto como hace falta            |
| `exists`             | `copy`: el destino ya existe (usar `--overwrite`; no sirve si es una carpeta o el diario `XFDEFRAG.JNL`), o no queda ningún nombre corto 8.3 libre |
| `no_space`           | `copy`: no hay espacio libre contiguo suficiente, o la carpeta de destino no puede crecer (p. ej. la raíz de FAT12/16 está llena) |
| `too_large`          | `copy`: más de 4 GiB en FAT                                          |
| `invalid_name`       | `copy`: nombre no válido en FAT/exFAT                                |
| `error`              | Otro error                                                           |

### Avisos (`warning`)

| `code`              | Cuándo                                                                |
|---------------------|-----------------------------------------------------------------------|
| `interrupted_run`   | `check`: hay una ejecución interrumpida pendiente: el volumen está marcado como sucio (o es FAT12 sin byte de estado, que no lo dice) y hay un diario de este ordenador o el que se guarda en la unidad (corte en otro ordenador). Con el volumen limpio, ver `interrupted_clean`. Montado, el volumen siempre está marcado como sucio, así que también avisa de un diario de este ordenador que quedó de un volumen reparado de otro modo (`recover` lo descarta). `defrag -y` la repara sola al empezar (evento `recover`). `check`, `defrag -n` y `copy -n` avisan, también junto al error si el volumen no se puede leer (`defrag -n` y `copy -n` en un volumen sucio desmontado y sin `--force` fallan después con `dirty`, que entonces pide `recover`) |
| `interrupted_clean` | `check`, `defrag -n`, `copy -n`: como `interrupted_run`, pero el volumen está marcado como limpio: lo marcó así alguien después del corte (macOS lo hace al montar la unidad otra vez y desmontarla). `recover` aplica el diario igual: deshace el último paso solo si sus sectores siguen como los dejó la ejecución (si no, `system_changed`) y libera lo que quedó reservado. Vale también el diario de este ordenador de una ejecución que nunca tuvo copia en la unidad, sea de cuando sea. No cuenta el de una ejecución que se recuperó en otro ordenador (su copia en la unidad ya no está) ni una copia en la unidad incompleta: `recover` los descarta con un aviso. Igual que `interrupted_run`, también sale junto al error cuando el volumen no se puede leer y `recover` aplicaría el diario (un paso a medias puede ser la causa) |
| `inconsistent`      | `check`, `defrag -n`, `copy -n`: en lugar de `interrupted_run` cuando el único diario es el de este ordenador, de una ejecución que se recuperó en otro ordenador (su copia en la unidad ya no está): `recover` no lo aplica. Hay que ejecutar `recover` en el ordenador de la última ejecución o reparar el volumen |
| `journal`           | `check`, `defrag -n`, `copy -n`: en lugar de `interrupted_run` cuando el diario que vale es la copia que se guarda en la unidad (no hay otro en el ordenador, o el que hay es de una ejecución anterior), está incompleta (el último paso no cabía en ella) y el volumen está marcado como sucio: `recover` no la aplica y sale con el error `journal`. Hay que ejecutar XFDefrag en el ordenador del corte o reparar el volumen |
| `dirty`             | `check`: el volumen está marcado como sucio                            |
| `dirty_kept`        | El volumen estaba sucio antes (`--force`) y sigue marcado así          |
| `not_defragmented`  | Un archivo no se pudo desfragmentar por falta de espacio contiguo      |
| `remount_failed`    | No se pudo volver a montar el volumen                                  |
| `left_unmounted`    | El volumen queda desmontado a propósito: necesita `recover`, o solo `fsck` puede repararlo (ver el error). Solo si lo desmontó XFDefrag |
| `warning`           | Otro aviso                                                             |

## Ejemplo

```
$ xfdefrag defrag -y -c --json usb.img < tuberia-abierta
{"v":1,"event":"info","device":"usb.img","fs":"exFAT","label":"USB","cluster_size":512,"clusters":28672,"total_bytes":14680064,"free_bytes":2782208,"files":1092,"folders":6,"free_pieces":3569,"largest_free":5120,"lost_clusters":0,"bad_clusters":0,"media":"unknown"}
{"v":1,"event":"fragmentation","files":573,"folders":6,"bytes":10550165,"pieces":13021,"unflagged":235,"left_in_place":1,"listed":500}
{"v":1,"event":"file","path":"/music/F1066.BIN","folder":false,"size":100148,"pieces":149,"movable":true,"unflagged":false}
...
{"v":1,"event":"plan","defragment":579,"mark_contiguous":235,"consolidate":true,"nothing_to_do":false,"dry_run":false}
{"v":1,"event":"map","per":14,"cluster_size":512,"clusters":28672,"cells":"3222222222…"}
{"v":1,"event":"progress","phase":"start","path":"","item":0,"items":0,"bytes_copied":0,"files_done":0,"files_packed":0,"steps":0,"elapsed":0.000,"stopping":false,"cells":"3222222222…"}
{"v":1,"event":"progress","phase":"defragment","path":"/Docs/n497","item":7,"items":579,"bytes_copied":684032,"files_done":1,"files_packed":0,"steps":700,"elapsed":0.250,"stopping":false,"cells":"3222222222…"}
...
{"v":1,"event":"progress","phase":"done","path":"","item":0,"items":0,"bytes_copied":25231360,"files_done":563,"files_packed":580,"steps":12666,"elapsed":4.842,"stopping":false,"cells":"3222222222…"}
{"v":1,"event":"result","dry_run":false,"stopped":false,"defragmented":563,"failed":16,"bytes_copied":25231360,"steps":12666,"packed":580,"marked_contiguous":289,"elapsed":4.843}
{"v":1,"event":"recheck","consistent":true,"fragmented":16}
{"v":1,"event":"done","exit":0}
```
