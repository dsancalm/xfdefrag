# Guía de contribución

Esta guía explica cómo preparar el entorno, cómo tiene que ser el código y cómo mandar cambios.

XFDefrag escribe directamente en discos de otras personas. Por eso lo primero es **no perder
nunca datos**, y cualquier cambio en cómo se mueven los clústeres o se escriben la FAT o el diario
tiene que venir con pruebas.

## Índice

- [Informar de un error](#informar-de-un-error)
- [Proponer una mejora](#proponer-una-mejora)
- [Preparar el entorno](#preparar-el-entorno)
- [Ejecutar las pruebas](#ejecutar-las-pruebas)
- [Estilo de código](#estilo-de-código)
- [Reglas de seguridad de los datos](#reglas-de-seguridad-de-los-datos)
- [Enviar un pull request](#enviar-un-pull-request)
- [Publicar una versión](#publicar-una-versión)
- [Licencia](#licencia)

## Informar de un error

Antes de abrir un *issue*, busca si ya existe uno parecido. Si no, incluye:

- Sistema operativo y versión (p. ej. `macOS 14.5 arm64`, `Ubuntu 24.04 x86_64`).
- Versión de XFDefrag (`xfdefrag --version`) o el *commit* que compilaste.
- Sistema de archivos (exFAT, FAT32, FAT16, FAT12), tamaño del volumen y tamaño de clúster.
- El comando exacto y la salida completa, a ser posible con `-vv`.
- Si el volumen quedó dañado: la salida de `fsck` (`fsck.exfat`/`fsck.vfat` en Linux, *Primeros
  auxilios* o `fsck_exfat`/`fsck_msdos` en macOS) y si `xfdefrag recover` lo arregló.

Si puedes reproducirlo con una imagen pequeña (`dd`, `mkfs`, unos cuantos archivos), adjunta los
pasos. Es lo que más ayuda. **No subas imágenes con datos personales.**

Si el fallo es de seguridad o puede corromper datos de forma silenciosa, dilo claramente en el
título.

## Proponer una mejora

Abre un *issue* describiendo el problema que resuelve antes de escribir mucho código, sobre todo
si afecta al motor (`defrag.c`), al diario (`journal.c`) o al formato en disco. Así lo
hablamos antes de que le dediques tiempo.

## Preparar el entorno

El programa debe compilar y funcionar en **Linux y macOS**. Si solo tienes uno de los dos,
indícalo en el PR para que alguien lo pruebe en el otro.

### Linux

```sh
# Debian / Ubuntu
sudo apt install build-essential git python3 exfatprogs dosfstools
# Fedora
sudo dnf install gcc make git python3 exfatprogs dosfstools
```

### macOS

```sh
xcode-select --install
```

`hdiutil`, `diskutil`, `newfs_exfat`, `newfs_msdos` y `fsck_*` ya vienen con el sistema.

### Compilar

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
make
./xfdefrag --version
```

El `Makefile` compila con `-std=c11 -Wall -Wextra -Wshadow`. **El código no debe introducir
avisos nuevos** con `gcc` ni con `clang`. Para depurar:

```sh
make clean && make CFLAGS="-O0 -g -fsanitize=address,undefined" LDFLAGS="-fsanitize=address,undefined"
```

## Ejecutar las pruebas

Las pruebas de `tests/` son de extremo a extremo: crean imágenes con el `mkfs` del sistema, las
fragmentan escribiendo con el controlador real del SO y comprueban, tras cada ejecución, que:

- `fsck` del sistema pasa sin errores,
- el SHA-256 de todos los archivos coincide con el original,
- un lector independiente (`tests/fsinspect.py`) confirma que no queda fragmentación.

También simulan cortes de corriente en mitad de una escritura (incluidas escrituras "rotas") y
verifican que `xfdefrag recover` deja el volumen sano.

Las reglas que no necesitan disco (qué hace `recover` con cada diario, la lectura del sector de
arranque y cómo se interpretan los argumentos) tienen además pruebas unitarias en C, en
`tests/unit/`. Usan una plataforma falsa (`tests/unit/fake_plat.c`) en lugar de
`platform_*.c`, así que no piden root ni montan nada.

```sh
make check-unit                           # pruebas unitarias, en segundos
make test                                 # batería completa
python3 tests/run_tests.py --quick        # versión reducida, para iterar
python3 tests/run_tests.py --short        # la mitad de --quick, lo que más depende del SO
python3 tests/run_tests.py --only crash   # solo casos cuyo nombre contiene "crash"
python3 tests/run_tests.py --seeds 8      # más semillas aleatorias
python3 tests/stress_full.py exfat fat32  # volumen casi lleno, el peor caso
```

- **Linux**: necesitan root (`losetup`, `mount`). Ejecuta `sudo make test` o
  `sudo python3 tests/run_tests.py`.
- **macOS**: funcionan como usuario normal (usan `hdiutil` y `diskutil`).

En FAT12/16, macOS lee mal algunos archivos aunque el volumen esté sano. Su controlador FAT
guarda en caché cada elemento según la posición de su entrada de directorio, pero en el
directorio raíz de FAT12/16 cuenta esa posición desde 0, así que una entrada de una carpeta
guardada en los primeros clústeres choca con una del raíz y macOS devuelve la que leyó antes
(otro contenido, o una carpeta donde hay un archivo). Es un fallo de macOS, porque `fsck`, Linux
y `fsinspect.py` leen bien esos volúmenes. Las pruebas calculan qué rutas chocan
(`macos_misread` en `tests/run_tests.py`, con las referencias al código de Apple), no las
comparan a través de macOS y lo dicen en la salida. Su contenido se sigue comprobando leyendo
la imagen directamente.

Antes de abrir un PR, como mínimo debe pasar `--quick` en tu sistema. GitHub Actions compila con
`-Werror` y ejecuta en cada PR `--quick` en Linux y `--short` en macOS, donde `--quick` tarda
unos 50 minutos (`.github/workflows/ci.yml`), así que verás si se rompe el sistema que no
tienes. Al llegar a `main`, y antes de publicar una versión, ejecuta `--quick` también en macOS.
Si tocas el motor, el diario, `fat.c`/`exfat.c` o `copy.c`, ejecuta la batería completa y
`stress_full.py`.

**Nunca pruebes con una unidad que contenga datos que te importen.** Usa imágenes.

### Añadir pruebas

- Los casos están en `tests/run_tests.py` (funciones `case_*`) y se registran en `main()`.
- Cada corrección de un error debería traer un caso que fallaba antes del arreglo.
- Usa una semilla fija para que el caso sea reproducible.
- Para comprobar el resultado usa `fsinspect.py` y el `fsck` del sistema, no el propio
  `xfdefrag`, para que la comprobación sea independiente.

## Estilo de código

Sigue el estilo del código existente:

- C11, sin dependencias externas más allá de libc y, en macOS, los frameworks del sistema.
- Indentación con **tabuladores**; líneas de hasta unos 100 caracteres.
- Llaves de función en su propia línea; llaves de bloques en la misma línea (estilo kernel).
- Nombres en `snake_case`; tipos con sufijo `_t`; prefijos por módulo (`disk_`, `vol_`,
  `journal_`, `plat_`…).
- Funciones que pueden fallar devuelven `0` si todo va bien y `-1` en error, tras informar con
  `errmsg()`. La excepción son las funciones con más de un tipo de fallo, que devuelven un enum
  de `xfdefrag.h`. Las que escriben en el volumen usan `MV_*` (`MV_STOPPED`, `MV_FATAL`…) para
  distinguir parar de fallar a mitad, y `journal_recover` usa `JR_*`.
- Usa `xmalloc`/`xcalloc`/`xstrdup` de `util.c` en lugar de `malloc` directo.
- Mensajes al usuario con `msg`, `vmsg` (solo con `-v`), `warnmsg` y `errmsg`. Los mensajes del
  programa están en inglés, y así se quedan.
- Antes de `errmsg`/`warnmsg`, fija el código con `errcode("...")`, que es el `code` que
  traduce la app. Un código nuevo va en [docs/json.md](docs/json.md) y en los archivos de idioma de la
  app (`gui/src/lib/i18n`).
- Lee siempre valores del disco con `rd16`/`rd32`/`rd64` y escribe con `wr16`/`wr32`/`wr64`
  (little-endian), nunca con conversiones de puntero.
- Comenta el **porqué**, no el qué. Cada archivo empieza con un comentario que explica su papel.
- Lo específico de un sistema operativo va en `platform_linux.c` o `platform_macos.c`, detrás de
  una función `plat_*` declarada en `xfdefrag.h`. No uses `#ifdef __APPLE__` en el resto.

## Reglas de seguridad de los datos

Cualquier código que escriba en el volumen debe respetar el modelo de `defrag.c` y `journal.c`:

1. Registrar en el diario **antes** de tocar el disco (`journal_log` escribe la copia del
   ordenador y la del volumen).
2. Copiar los datos a clústeres libres sin modificar los originales.
3. Barrera (`disk_sync`) antes del *commit*.
4. El *commit* es **una sola** escritura (entrada de directorio o de FAT) que cambia de la copia
   antigua a la nueva.
5. Barrera, y solo entonces liberar los clústeres antiguos.

En cualquier punto de interrupción, todos los archivos deben seguir íntegros y `recover` debe
poder dejar el volumen limpio. Si tu cambio no encaja en este esquema, explícalo en el *issue*
antes de implementarlo. Respeta también `--dry-run`: en ese modo no se escribe nada.

## Enviar un pull request

1. Haz un *fork* y crea una rama desde `main` con un nombre descriptivo
   (`fix/fat12-cadena-final`, `feat/progreso-json`…).
2. Haz cambios pequeños y centrados en un solo tema. Separa la refactorización de los cambios
   de comportamiento.
3. Escribe mensajes de *commit* claros, en modo imperativo y en una línea corta de resumen
   (p. ej. `Corrige el cálculo de clústeres libres en FAT12`), con más detalle en el cuerpo si
   hace falta.
4. Comprueba que compila sin avisos y que pasan las pruebas (ver arriba).
5. Si cambias opciones o comportamiento visible, actualiza la ayuda (`usage()` en `main.c`), el
   [README](README.md) y, si cambia la salida `--json`, [docs/json.md](docs/json.md).
6. Abre el PR explicando:
   - qué problema resuelve y cómo (enlaza el *issue* si existe),
   - en qué sistemas lo has probado (Linux, macOS, ambos) y con qué sistemas de archivos,
   - qué pruebas has ejecutado y su resultado.

Revisaremos el PR lo antes posible. Puede que pidamos cambios o más pruebas, sobre todo en código
que escribe en disco.

## Publicar una versión

Las versiones las publica el workflow `.github/workflows/release.yml`, que normalmente también
crea las etiquetas:

1. Cambia la versión en `src/xfdefrag.h` (`XFDEFRAG_VERSION`) y, con el mismo valor, en
   `gui/src-tauri/tauri.conf.json`, `gui/src-tauri/Cargo.toml` (y su `Cargo.lock`) y
   `gui/package.json`.
2. Fusiona el cambio en `main`. Al llegar a `main` un cambio de `src/xfdefrag.h` cuya versión aún
   no tiene etiqueta, el workflow publica la *release* y crea la etiqueta `v` +
   `XFDEFRAG_VERSION` en ese *commit*. Si la etiqueta ya existe (el archivo cambió por otra cosa),
   solo compila.

También se puede lanzar desde la web: pestaña *Actions* → *Release* → *Run workflow*, con la rama
`main` (falla sin publicar nada si la etiqueta ya existe), o subiendo la etiqueta a mano:
`git tag vX.Y.Z && git push origin vX.Y.Z` (debe coincidir con `XFDEFRAG_VERSION`).

Antes de publicar, el workflow comprueba que la versión de la app coincide con
`XFDEFRAG_VERSION`, compila los binarios estáticos de Linux (x86_64 y arm64, con musl en Alpine)
y el binario universal de macOS, empaqueta con ellos la app (AppImage de x86_64 y arm64, `.dmg`
universal), comprueba que todo arranca, prueba los binarios publicados (los dos de Linux y el
universal de macOS) con los casos `defrag` y pasa las pruebas del CI. Si algo falla, no publica
nada.
Si todo va bien, crea la *release* con los `.tar.gz`, las AppImage, el `.dmg`, `SHA256SUMS` y
notas generadas a partir de los PR fusionados. Una versión con guion (`1.1.0-rc.1`) se publica
como *pre-release*. Los PR que cambian `src/`, `gui/`, `tests/`, el `Makefile` o ese workflow
lo ejecutan también, pero sin publicar nada.

Si una ejecución falla por algo pasajero (un trabajo que se pasa de tiempo, una prueba que falla
una vez), usa *Re-run failed jobs* en esa misma ejecución. Así publica el mismo *commit*, con los
workflows (y sus límites de tiempo) de ese *commit*. Si hay que corregir algo, también en los
workflows, corrígelo en `main` y lánzala con *Run workflow*, que publica lo que haya en `main` en
ese momento.

## Licencia

El proyecto usa la licencia MIT (ver [LICENSE](LICENSE)). Al contribuir aceptas que tu código se
distribuya bajo esa licencia. Los archivos nuevos deben empezar con
`SPDX-License-Identifier: MIT`.
