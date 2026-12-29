# rust/eq: banco 1:1 C ↔ Rust

Este banco compara dos binarios en modo `--json` sobre las mismas imágenes y casos (ADR-004, ADR-005). Se comparan el
código de salida de cada paso, los eventos (sin `progress` ni `elapsed`; `version.version` se ignora) y el SHA-256 de
la imagen al final.

Son necesarios `python3`, `faketime`, `dosfstools`, `mtools`, `exfatprogs`, `make` y un compilador de C (para la
referencia). También se necesita `unshare -m` con permiso para montar (root), que fija `/dev/urandom` para que el
diario genere siempre lo mismo. Sin `unshare`, las imágenes distintas se comparan por estructura y contenido
(`tests/fsinspect.py`) y el resultado del caso es `ok~`.

El banco se ejecuta mediante los siguientes comandos:

```sh
REF=$(rust/eq/ref.sh)                      # C v1.3.0 (o 240a191) → $EQ_DIR/bin/
cargo build --manifest-path rust/Cargo.toml -p xfdefrag-json
rust/eq/eq.py "$REF" "$REF" --quick        # el banco es determinista: todo ok
rust/eq/eq.py "$REF" rust/target/debug/xfdefrag-json
```

Se admiten las siguientes opciones:

- `--quick`: usa 5 de las 10 imágenes.
- `--only SUBCADENA`: ejecuta los casos cuyo nombre la contiene, p. ej. `exfat_8_1_10__crash17`.
- `--dir DIR` (o `EQ_DIR`): carpeta de trabajo. Por defecto es `$TMPDIR/xfdefrag-eq`, o `/tmp/xfdefrag-eq`.
- `--keep`: conserva `work/` de los casos que fallan.

En `DIR` se guardan `cache/` (imágenes generadas, ~280 MB con las 10, que se pueden borrar), `work/` (ejecuciones) y
`diffs/` (un `.diff` legible por caso distinto). El código de salida es 0 si todos los casos son iguales.

**Textos sin CLI.** Desde la v1.6.1, los mensajes que remitían a una orden del CLI (`xfdefrag recover DEV`, `--force`,
`--partition N`…) indican qué hacer en la app. Antes de comparar, `NO_CLI_TEXTS` de `eq.py` (que también usa
`eq_more.py`) sustituye en los `message` de las dos salidas cada uno de esos trozos exactos de la v1.3 por el nuevo.
`{}` es el dispositivo que nombraba el texto antiguo. Desde la v1.6.7, el aviso de fallos anteriores de la unidad lleva
el código `media_failure`, que al comparar equivale al `warning` anterior. Desde la v1.8, los mensajes que enumeran los
sistemas de archivos nombran también NTFS, y `NTFS_TEXTS` lo quita antes de comparar.

**FAT12 y FAT16 (ADR-016).** Desde la v1.5 el binario B los rechaza. En esas imágenes, un paso se da por bueno (`old`)
solo si B sale con 1, da el error `old_fat` y deja la imagen igual. Los escenarios de una sola vez pasan a la primera
imagen FAT32 o exFAT. `eq_more.py` hace lo mismo con cada paso en que la v1.3 vio un FAT12/16.

El archivo `mkimg.py` es una copia exacta de `herramientas/equivalencia/mkimg.py` de los archivos del proyecto (banco de
la v1.3). No se debe cambiar, ya que las imágenes dejarían de ser las mismas.

## eq_more.py: el resto de caminos (U7)

En `eq.py` solo se usan imágenes casi llenas. En ellas, la v1.3 no crea la copia del diario en la unidad
(`XFDEFRAG.JNL`), y tampoco se prueban las particiones, los ganchos, `--fd`… En `eq_more.py` se aplican las mismas
reglas (ADR-004; importa `eq.py`) y se comparan, en cada paso de cada caso, el código de salida, los eventos y el
SHA-256 de la imagen tras ese paso.

```sh
rust/eq/eq_more.py "$REF" rust/target/debug/xfdefrag-json [--family jnl,copy] [--quick]
```

Las familias se eligen con `--family`, separadas por comas. Por defecto se ejecutan todas.

| Familia | Qué cubre |
| --- | --- |
| `jnl` | Imágenes con sitio para `XFDEFRAG.JNL` (los trozos solo en la primera parte del espacio libre): defrag, `-c`, `--no-verify`, `--journal-dir`, cortes en ~30 puntos (1…8, repartidos y los tres últimos; enteros y a medias) y, en la mitad, recuperación sin el diario del ordenador, marcado limpio, con la copia de la unidad rota (CRC, un registro) o «incompleta», con el diario del ordenador de otra ejecución, con `recover` cortado a su vez, y `copy` antes de recuperar |
| `dirty` | Sucio en todas sus marcas o en una sola (arranque, FAT 1, FAT 2): rechazo sin `--force`, con `--force`, cortes; FAT12/16 sin firma extendida; FAT32 con una sola FAT activa |
| `opts` | `--keep-chains`, `--no-verify`, `-c`, `-n -vv`, `-q`, alias de órdenes, varios `-f` (archivos, carpetas, mayúsculas distintas, inexistentes, relativas, `..`, vacías) |
| `hooks` | `XFDEFRAG_FAIL_READ_AT`/`_WRITE_AT` en el arranque, su copia, FAT 1 y 2, FSInfo, mapa de bits, up-case, raíz, datos de un archivo y huecos libres; `XFDEFRAG_CORRUPT_READBACK`; `XFDEFRAG_MEDIA`; `XFDEFRAG_CRASH_AFTER` no numérico o 0 |
| `part` | MBR y GPT con sectores de 512 y 4096, `--partition 1…5`, GPT con LBA que desbordan, imágenes sin sistema de archivos válido, sistemas de archivos con sectores de 4096, dispositivos loop (`losetup -b 512/4096`, también `-P` y sus `pN`), una carpeta, `/dev/null` |
| `fd` | `--fd` de lectura y escritura, solo lectura para escribir, de otro archivo, de una carpeta, de `/dev/null`, números no válidos, corte y recuperación con `--fd` |
| `stop` | Entrada estándar cerrada desde el principio (`check`, `recover`, `list`) y «stop» o fin de la entrada mientras el proceso está parado escribiendo en una salida llena (tuberías de 4, 8, 16 y 32 KiB) |
| `copy` | Nombres (largos, acentos, NFC/NFD, no válidos, 8.3), 0 bytes, 3 MiB, que no cabe (200 MiB y 2 TiB dispersos), carpeta que crece, raíz FAT12 llena (`-r 16`), carpeta con 65536 entradas (FAT_DIR_MAX), sobrescribir (también con otra caja y `XFDEFRAG.JNL`), destinos y orígenes que no existen, cortes en cada escritura (o ~30 puntos) con y sin el diario del ordenador, y `recover` cortado |
| `damage` | Cadenas rotas, cruzadas, en bucle, a clústeres libres o fuera del volumen, FAT distintas o a cero, tamaños que no casan, entradas de carpeta dañadas, carpetas en bucle o demasiado grandes, FSInfo y copia del arranque malas, mapa de bits de exFAT, sumas de entradas y del arranque, up-case mala; cada una con `check`, `defrag`, `--force`, `copy` y `recover` |
| `list` | `list` con dispositivos loop puestos (los dos binarios ven los mismos) |
| `rand` | `--random N` imágenes aleatorias (por defecto 1) por tipo de FAT y tamaño de clúster: defrag, `-c`, copy y cortes |

Las imágenes se generan una vez en `DIR/cache` (unos 5 GB con todas, que se pueden borrar). El número de escrituras de
la referencia, que sirve para elegir los puntos de corte, se guarda en `DIR/cache/writes.json`. Con `--jobs N` se
indica cuántos casos se ejecutan en paralelo (por defecto, los núcleos) y con `--list` se muestran solo los nombres.
`--only`, `--keep` y `--dir` funcionan como en `eq.py`. Los casos distintos dejan su `.diff` en `DIR/diffs-more/`.
También es necesario `losetup` (root).

Con 4 núcleos y las imágenes generadas, todos los casos (4233) tardan ~11,5 min, y `--quick --random 0` (1287 casos),
~5 min. Los casos de `list` se ejecutan solos al final, porque ven los loop de los demás.

Los siguientes casos quedan fuera, porque la propia v1.3 no da siempre el mismo resultado o porque el contenedor no lo
permite:

- `defrag`/`copy` con la entrada cerrada desde el principio: el hilo que la lee compite con la comprobación de la
  parada, también en C.
- «stop» a mitad de una desfragmentación: con el reloj parado solo hay eventos `progress` al principio y al final, así
  que la salida llena solo detiene la ejecución antes de escribir. La salida de error no sirve, porque Rust no escribe
  los textos de informe (ADR-003).
- Un volumen montado: el núcleo del contenedor no tiene `vfat`.
