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
- Versión de XFDefrag (sale en la ventana de la app) o el *commit* que compilaste.
- Sistema de archivos (exFAT, FAT32, FAT16, FAT12), tamaño del volumen y tamaño de clúster.
- Qué hiciste en la app, paso a paso, y el mensaje que salió (con **Detalles** abierto, si lo
  tiene).
- Si el volumen quedó dañado: la salida de `fsck` (`fsck.exfat`/`fsck.vfat` en Linux, *Primeros
  auxilios* o `fsck_exfat`/`fsck_msdos` en macOS) y si **Recuperar** lo arregló.

Si puedes reproducirlo con una imagen pequeña (`dd`, `mkfs`, unos cuantos archivos), adjunta los
pasos. Es lo que más ayuda. **No subas imágenes con datos personales.**

Si el fallo es de seguridad o puede corromper datos de forma silenciosa, dilo claramente en el
título.

## Proponer una mejora

Abre un *issue* describiendo el problema que resuelve antes de escribir mucho código, sobre todo
si afecta al planificador (`rust/engine/src/defrag.rs`), al diario (`journal.rs`) o al formato
en disco. Así lo
hablamos antes de que le dediques tiempo.

## Preparar el entorno

La app debe compilar y funcionar en **Linux y macOS**. Si solo tienes uno de los dos, indícalo
en el PR para que alguien lo pruebe en el otro.

Necesitas Rust (stable) y, para la app, Node con pnpm 10. Para las pruebas, en Linux:

```sh
# Debian / Ubuntu
sudo apt install git python3 exfatprogs dosfstools
# Fedora
sudo dnf install git python3 exfatprogs dosfstools
```

En macOS, `hdiutil`, `diskutil`, `newfs_exfat`, `newfs_msdos` y `fsck_*` ya vienen con el
sistema.

### Compilar

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
cargo build --release --manifest-path rust/Cargo.toml -p xfdefrag-json   # motor y binario de pruebas
```

La app se compila desde `gui/` ([gui/README.md](gui/README.md)). **El código no debe dar avisos**:
el CI pasa `cargo fmt --check` y `cargo clippy --all-targets -- -D warnings`, en Linux y para los
dos destinos de macOS.

## Ejecutar las pruebas

Las pruebas de `tests/` son de extremo a extremo: crean imágenes con el `mkfs` del sistema, las
fragmentan escribiendo con el controlador real del SO y comprueban, tras cada pasada del motor,
que:

- `fsck` del sistema pasa sin errores,
- el SHA-256 de todos los archivos coincide con el original,
- un lector independiente (`tests/fsinspect.py`) confirma que no queda fragmentación.

También simulan cortes de corriente en mitad de una escritura (incluidas escrituras "rotas") y
comprueban que recuperar deja el volumen sano. Lanzan el motor con `xfdefrag-json`, un binario
que solo existe para esto (no se publica) y que recibe los mismos argumentos que la app le pasa
al motor.

Las reglas que no necesitan disco (qué hace recuperar con cada diario, la lectura del sector de
arranque, cómo se interpretan los argumentos) tienen pruebas en el propio motor, con
`cargo test`.

```sh
cargo test --manifest-path rust/Cargo.toml       # pruebas del motor, en segundos
sudo python3 tests/run_tests.py                  # batería completa
sudo python3 tests/run_tests.py --quick          # versión reducida, para iterar
sudo python3 tests/run_tests.py --short          # la mitad de --quick, lo que más depende del SO
sudo python3 tests/run_tests.py --only crash     # solo casos cuyo nombre contiene "crash"
sudo python3 tests/run_tests.py --seeds 8        # más semillas aleatorias
sudo python3 tests/stress_full.py exfat fat32    # volumen casi lleno, el peor caso
```

- **Linux**: necesitan root (`losetup`, `mount`).
- **macOS**: funcionan como usuario normal, sin `sudo` (usan `hdiutil` y `diskutil`).

`rust/eq` compara el motor con el C de la v1.3.0: mismos eventos, mismo código de salida y la
misma imagen byte a byte, en unos 300 escenarios ([rust/eq/README.md](rust/eq/README.md)). Si
tocas el motor, tiene que seguir dando todo igual, salvo que el cambio sea justo para cambiar
ese comportamiento.

En FAT12/16, macOS lee mal algunos archivos aunque el volumen esté sano. Su controlador FAT
guarda en caché cada elemento según la posición de su entrada de directorio, pero en el
directorio raíz de FAT12/16 cuenta esa posición desde 0, así que una entrada de una carpeta
guardada en los primeros clústeres choca con una del raíz y macOS devuelve la que leyó antes
(otro contenido, o una carpeta donde hay un archivo). Es un fallo de macOS, porque `fsck`, Linux
y `fsinspect.py` leen bien esos volúmenes. Las pruebas calculan qué rutas chocan
(`macos_misread` en `tests/run_tests.py`, con las referencias al código de Apple), no las
comparan a través de macOS y lo dicen en la salida. Su contenido se sigue comprobando leyendo
la imagen directamente.

Antes de abrir un PR, como mínimo debe pasar `--quick` en tu sistema. GitHub Actions ejecuta en
cada PR que toca `rust/` o `tests/` las pruebas del motor, el banco 1:1, `--quick` en Linux y
`--short` en macOS (`.github/workflows/ci.yml`), así que verás si se rompe el sistema que no
tienes. En macOS se queda en `--short` también en `main` y al publicar, para que no pase de unos
30 minutos.
Si tocas el planificador, el diario, `fat.rs`/`exfat.rs` o `copy.rs`, ejecuta la batería completa
y `stress_full.py`.

**Nunca pruebes con una unidad que contenga datos que te importen.** Usa imágenes.

### Añadir pruebas

- Los casos están en `tests/run_tests.py` (funciones `case_*`) y se registran en `main()`.
- Cada corrección de un error debería traer un caso que fallaba antes del arreglo.
- Usa una semilla fija para que el caso sea reproducible.
- Para comprobar el resultado usa `fsinspect.py` y el `fsck` del sistema, no el propio motor,
  para que la comprobación sea independiente.

## Estilo de código

Sigue el estilo del código existente y las reglas de [rust/RULES.md](rust/RULES.md):

- Formato de `cargo fmt`; sin avisos de `clippy`.
- Sin `unwrap`/`expect`/`panic!` donde algo puede fallar de verdad: devuelve el error. Donde es
  imposible, explícalo con `// INFALLIBLE: <por qué>`. Cada `unsafe` lleva `// SAFETY:`.
- Mensajes con `msg!`, `vmsg!` (solo en modo detallado), `warnmsg!` y `errmsg!`. Los mensajes del
  motor están en inglés, y así se quedan.
- Antes de `errmsg!`/`warnmsg!`, fija el código con `errcode("...")`, que es el `code` que
  traduce la app. Un código nuevo va en los archivos de idioma de la app (`gui/src/lib/i18n`).
- Comenta el **porqué**, no el qué.
- Lo específico de un sistema operativo va en `rust/engine/src/plat/` (`linux.rs`, `macos.rs`),
  detrás de una función `plat_*`. Lo de FAT12/16 va separado de FAT32/exFAT.

## Reglas de seguridad de los datos

Cualquier código que escriba en el volumen debe respetar el modelo de `defrag.rs` y `journal.rs`:

1. Registrar en el diario **antes** de tocar el disco (`journal_log` escribe la copia del
   ordenador y la del volumen).
2. Copiar los datos a clústeres libres sin modificar los originales.
3. Barrera (`disk_sync`) antes del *commit*.
4. El *commit* es **una sola** escritura (entrada de directorio o de FAT) que cambia de la copia
   antigua a la nueva.
5. Barrera, y solo entonces liberar los clústeres antiguos.

En cualquier punto de interrupción, todos los archivos deben seguir íntegros y `recover` debe
poder dejar el volumen limpio. Si tu cambio no encaja en este esquema, explícalo en el *issue*
antes de implementarlo. Respeta también el modo de prueba (`-n`, con el que la app calcula el
plan): en ese modo no se escribe nada.

## Enviar un pull request

1. Haz un *fork* y crea una rama desde `main` con un nombre descriptivo
   (`fix/fat12-cadena-final`, `feat/progreso-json`…).
2. Haz cambios pequeños y centrados en un solo tema. Separa la refactorización de los cambios
   de comportamiento.
3. Escribe mensajes de *commit* claros, en modo imperativo y en una línea corta de resumen
   (p. ej. `Corrige el cálculo de clústeres libres en FAT12`), con más detalle en el cuerpo si
   hace falta.
4. Comprueba que compila sin avisos y que pasan las pruebas (ver arriba).
5. Si cambias el comportamiento visible, actualiza el [README](README.md) y los textos de la
   app. Si cambian los eventos del motor, actualiza su documentación (`rust/engine/src/lib.rs`)
   y `gui/src/lib/api.ts`.
6. Abre el PR explicando:
   - qué problema resuelve y cómo (enlaza el *issue* si existe),
   - en qué sistemas lo has probado (Linux, macOS, ambos) y con qué sistemas de archivos,
   - qué pruebas has ejecutado y su resultado.

Revisaremos el PR lo antes posible. Puede que pidamos cambios o más pruebas, sobre todo en código
que escribe en disco.

## Publicar una versión

Las versiones las publica el workflow `.github/workflows/release.yml`, que también crea las
etiquetas:

1. Cambia la versión en `gui/src-tauri/tauri.conf.json` y, con el mismo valor, en
   `gui/package.json`, `gui/src-tauri/Cargo.toml` (y su `Cargo.lock`, entradas `xfdefrag-gui` y
   `xfdefrag-engine`), `rust/engine/Cargo.toml`, `rust/xfdefrag-json/Cargo.toml` y
   `rust/Cargo.lock`.
2. Fusiona el cambio en `main`. Al llegar a `main` un cambio de `tauri.conf.json` cuya versión aún
   no tiene etiqueta, el workflow publica la *release* y crea la etiqueta `v` + la versión en ese
   *commit*. Si la etiqueta ya existe (el archivo cambió por otra cosa), solo compila.

También se puede lanzar desde la web: pestaña *Actions* → *Release* → *Run workflow*, con la rama
`main` (falla sin publicar nada si la etiqueta ya existe).

Antes de publicar, el workflow comprueba que la versión es la misma en todos esos sitios,
compila la app (AppImage de x86_64 y arm64, `.dmg` universal), comprueba que arranca y pasa las
pruebas del CI. Si algo falla, no publica nada. Si todo va bien, crea la *release* con las dos
AppImage, el `.dmg`, `SHA256SUMS` y notas generadas a partir de los PR fusionados. Una versión
con guion (`1.4.0-rc.1`) se publica como *pre-release*. Los PR que cambian `gui/`,
`rust/engine/` o ese workflow lo ejecutan también, pero sin publicar nada.

Si una ejecución falla por algo pasajero (un trabajo que se pasa de tiempo, una prueba que falla
una vez), usa *Re-run failed jobs* en esa misma ejecución. Así publica el mismo *commit*, con los
workflows (y sus límites de tiempo) de ese *commit*. Si hay que corregir algo, también en los
workflows, corrígelo en `main` y lánzala con *Run workflow*, que publica lo que haya en `main` en
ese momento.

## Licencia

El proyecto usa la licencia MIT (ver [LICENSE](LICENSE)). Al contribuir aceptas que tu código se
distribuya bajo esa licencia. Los archivos nuevos deben empezar con
`SPDX-License-Identifier: MIT`.
