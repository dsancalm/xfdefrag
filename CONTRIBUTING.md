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
- Sistema de archivos (exFAT o FAT32), tamaño del volumen y tamaño de clúster.
- Qué hiciste en la app, paso a paso, y el mensaje que salió (con **Detalles** abierto, si lo
  tiene).
- Si el volumen quedó dañado: la salida de `fsck` (`fsck.exfat`/`fsck.vfat` en Linux, *Primeros
  auxilios* o `fsck_exfat`/`fsck_msdos` en macOS) y si **Reparar ahora** lo arregló.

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

Necesitas Rust (stable); en Linux, la app pide además las cabeceras de fontconfig
([gui/README.md](gui/README.md)). Para las pruebas, en Linux:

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
misma imagen byte a byte, en unos 300 escenarios (`eq.py`) y unos 4200 más (`eq_more.py`)
([rust/eq/README.md](rust/eq/README.md)). Si tocas el motor, tiene que seguir dando todo igual,
salvo que el cambio sea justo para cambiar ese comportamiento. FAT12 y FAT16 son la excepción:
desde la v1.5 el motor los rechaza (`old_fat`) y el banco comprueba que lo haga sin tocar la
imagen.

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
  traduce la app. Un código nuevo va en los textos de la app (`gui/src/i18n.rs`).
- Comenta el **porqué**, no el qué.
- Lo específico de un sistema operativo va en `rust/engine/src/plat/` (`linux.rs`, `macos.rs`),
  detrás de una función `plat_*`.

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
   (`fix/fat32-cadena-final`, `feat/progreso-json`…).
2. Haz cambios pequeños y centrados en un solo tema. Separa la refactorización de los cambios
   de comportamiento.
3. Escribe mensajes de *commit* claros, en modo imperativo y en una línea corta de resumen
   (p. ej. `Corrige el cálculo de clústeres libres en FAT32`), con más detalle en el cuerpo si
   hace falta.
4. Comprueba que compila sin avisos y que pasan las pruebas (ver arriba).
5. Si cambias el comportamiento visible, actualiza el [README](README.md) y los textos de la
   app. Si cambian los eventos del motor, actualiza su documentación (`rust/engine/src/lib.rs`)
   y `gui/src/engine.rs`.
6. Si cambias las dependencias de la app (`gui/Cargo.lock`), vuelve a escribir
   [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md) desde `gui/`, con
   `UPDATE_NOTICES=1 cargo test --test third_party`. No lo cambies a mano.
7. Abre el PR con un título `tipo: resumen` (p. ej. `fix: cadena final en FAT32`). El tipo es
   `feat`, `fix`, `docs`, `refactor`, `test`, `ci` o `chore`. Explica:
   - qué problema resuelve y cómo (enlaza el *issue* si existe),
   - en qué sistemas lo has probado (Linux, macOS, ambos) y con qué sistemas de archivos,
   - qué pruebas has ejecutado y su resultado.

Revisaremos el PR lo antes posible. Puede que pidamos cambios o más pruebas, sobre todo en código
que escribe en disco.

## Publicar una versión

La versión, la lista de cambios, la etiqueta y la *release* las hace el workflow
`.github/workflows/release.yml`. No cambies a mano la versión ni [CHANGELOG.md](CHANGELOG.md).

1. Al fusionar en `main` un PR `feat` o `fix` que cambia la app (`gui/`, `rust/engine/` o
   `rust/Cargo.toml`), el workflow calcula la versión con los títulos de los PR fusionados desde la última
   etiqueta: con algún `feat` sube la segunda cifra (1.7.0 → 1.8.0) y, si solo hay `fix`, la tercera
   (1.7.0 → 1.7.1). Los demás tipos no publican nada, y lo que solo cambia la web, tampoco.
2. Escribe la versión en todos sus sitios y una sección en `CHANGELOG.md`, con una línea por cada PR
   `feat` o `fix`: su título. Por eso el título tiene que entenderlo quien usa la app. Si alguno no es
   `tipo: resumen`, se para hasta que lo cambies en GitHub y relances la ejecución. Lo guarda en un *commit*
   en `main` y, con ese *commit*, crea la etiqueta y publica una *pre-release*.
3. En *Releases*, prueba los paquetes de la *pre-release*. Para hacerla final: *Edit*, desmarca
   *Set as a pre-release* y marca *Set as the latest release*.

Para publicar sin un `feat` o un `fix` (por ejemplo, dependencias nuevas): pestaña *Actions* → *Release* →
*Run workflow*, con la rama `main`. Sube la tercera cifra, y falla sin crear nada si la app no ha
cambiado desde la última versión.

Las cuentas las hace `.github/release/version.py`, y sus pruebas son
`python3 .github/release/test_version.py`. Las publicaciones van de una en una: si fusionas otro PR mientras
corre una, espera a que acabe.

Antes de publicar, el workflow comprueba que la versión es la misma en todos sus sitios,
compila la app (AppImage de x86_64 y arm64, `.dmg` universal), revisa lo que lleva cada paquete, la
abre y pasa las pruebas del motor y de la app. Si algo falla, no publica nada. Si todo va bien, crea la
*pre-release* con las dos AppImage, el `.dmg`, `SHA256SUMS` y las notas, que son la sección de
`CHANGELOG.md`. Los PR que cambian la app o el propio workflow lo ejecutan también, pero sin publicar
nada: compilan los paquetes y comprueban el título.

Si una ejecución falla por algo pasajero (un trabajo que se pasa de tiempo, una prueba que falla
una vez), usa *Re-run failed jobs* en esa misma ejecución. Así sale del mismo *commit*, con los
workflows (y sus límites de tiempo) de ese *commit*. Relanza siempre la última: si otra posterior ya
escribió su versión en `main`, la antigua se para sin publicar. Si hay que corregir algo, también en los
workflows, corrígelo en `main` y lánzala con *Run workflow*, que compila lo que haya en `main` en
ese momento y rehace la sección de la versión que no llegó a salir.

## Licencia

El proyecto usa la licencia MIT (ver [LICENSE](LICENSE)). Al contribuir aceptas que tu código se
distribuya bajo esa licencia. Los archivos nuevos deben empezar con
`SPDX-License-Identifier: MIT`.
