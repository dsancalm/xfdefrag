# Guía de contribución

En esta guía se explica cómo preparar el entorno de desarrollo, qué normas sigue el código y cómo
enviar cambios.

XFDefrag escribe directamente en discos de otras personas. Por ello, la prioridad es **no perder nunca
datos**. Cualquier cambio en el movimiento de los clústeres o en la escritura de la FAT o del diario
tiene que incluir pruebas.

Quien participa en el proyecto debe respetar el [código de conducta](CODE_OF_CONDUCT.md).

## Índice

- [Informar de un error](#informar-de-un-error)
- [Proponer una mejora](#proponer-una-mejora)
- [Estructura del proyecto](#estructura-del-proyecto)
- [Preparar el entorno](#preparar-el-entorno)
- [Ejecutar las pruebas](#ejecutar-las-pruebas)
- [Estilo de código](#estilo-de-código)
- [Reglas de seguridad de los datos](#reglas-de-seguridad-de-los-datos)
- [Enviar un pull request](#enviar-un-pull-request)
- [Publicar una versión](#publicar-una-versión)
- [Licencia](#licencia)

## Informar de un error

Antes de abrir un *issue* se debe comprobar si ya existe uno parecido. Si no existe, el nuevo tiene que
incluir los siguientes datos:

- Sistema operativo y versión (p. ej. `macOS 14.5 arm64`, `Ubuntu 24.04 x86_64`).
- Versión de XFDefrag, que se muestra en la ventana de la aplicación, o *commit* compilado.
- Sistema de archivos (exFAT, FAT32 o NTFS), tamaño del volumen y tamaño de clúster.
- Pasos realizados en la aplicación y mensaje que se mostró, con **Detalles** abierto si lo tiene.
- Si el volumen quedó dañado, la salida de `fsck` (`fsck.exfat` o `fsck.vfat` en Linux, *Primeros
  auxilios*, `fsck_exfat` o `fsck_msdos` en macOS, `chkdsk` en Windows) y si **Reparar ahora** lo arregló.

Lo más útil es que el error se pueda reproducir con una imagen pequeña (`dd`, `mkfs` y unos cuantos
archivos). En ese caso se deben adjuntar los pasos. **No se deben subir imágenes con datos personales.**

Si el fallo es de seguridad o puede corromper datos de forma silenciosa, se debe indicar claramente en
el título.

## Proponer una mejora

Antes de escribir mucho código se debe abrir un *issue* que describa el problema que resuelve la mejora.
Es especialmente importante si afecta al planificador (`rust/engine/src/defrag.rs`), al diario
(`journal.rs`) o al formato en disco. De este modo se puede acordar la solución antes de dedicarle
tiempo.

## Estructura del proyecto

```
gui/                  la aplicación (Rust y Slint); ver gui/README.md
rust/
  engine/             el motor: lee y escribe FAT/exFAT/NTFS, planifica, diario, copia
  xfdefrag-json/      binario solo para pruebas, no se publica
  eq/                 banco 1:1 contra el C de la v1.3.0
  DECISIONS.md        decisiones de diseño (ADR)
tests/
  run_tests.py        pruebas de extremo a extremo con los controladores reales del SO
  stress_full.py      prueba de estrés con un volumen casi lleno
  ntfs.py, ntfs.ps1   NTFS de extremo a extremo, con chkdsk en Windows
  windows.py          el motor en Windows, sobre volúmenes montados
  fsinspect.py        lector FAT/exFAT independiente usado por las pruebas
web/                  la web (GitHub Pages)
```

El motor que lee y escribe la unidad es el crate [rust/engine](../rust/engine), que la aplicación incluye
como dependencia.

## Preparar el entorno

La aplicación debe compilar y funcionar en **Linux, macOS y Windows**. Si no se dispone de los tres
sistemas, se debe indicar en el PR para que otra persona lo pruebe en los demás.

Es necesario Rust (stable) y, en Linux, las cabeceras de fontconfig para compilar la aplicación
([gui/README.md](../gui/README.md)). Las pruebas de Linux necesitan además los siguientes paquetes:

```sh
# Debian / Ubuntu
sudo apt install git python3 exfatprogs dosfstools
# Fedora
sudo dnf install git python3 exfatprogs dosfstools
```

En macOS, `hdiutil`, `diskutil`, `newfs_exfat`, `newfs_msdos` y `fsck_*` se incluyen con el sistema. En
Windows se incluyen `diskpart` y `chkdsk`, y se compila con MinGW-w64
([cómo prepararlo](../gui/README.md#compilar)).

### Compilar

El motor y el binario de pruebas se construyen mediante los siguientes comandos:

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
cargo build --release --manifest-path rust/Cargo.toml -p xfdefrag-json
```

La aplicación se compila desde `gui/`, como se explica en [gui/README.md](../gui/README.md).

**El código no debe producir avisos.** La integración continua ejecuta `cargo fmt --check` y
`cargo clippy --all-targets -- -D warnings`, en Linux, en Windows y para los dos destinos de macOS.

## Ejecutar las pruebas

Las pruebas de `tests/` son de extremo a extremo. Crean imágenes con el `mkfs` del sistema y las
fragmentan escribiendo con el controlador real del sistema operativo. Después de cada pasada del motor
se comprueba que:

- el `fsck` del sistema termina sin errores,
- el SHA-256 de todos los archivos coincide con el original,
- un lector independiente (`tests/fsinspect.py`) confirma que no queda fragmentación.

También se simulan cortes de corriente en mitad de una escritura, incluidas las escrituras parciales, y
se comprueba que la recuperación deja el volumen sano. El motor se ejecuta con `xfdefrag-json`, un
binario que solo existe para las pruebas y no se publica. Recibe los mismos argumentos que la aplicación
pasa al motor.

Las reglas que no necesitan disco se prueban en el propio motor mediante `cargo test`. Es el caso de lo
que hace la recuperación con cada diario, la lectura del sector de arranque y la interpretación de los
argumentos.

```sh
cargo test --manifest-path rust/Cargo.toml       # pruebas del motor, en segundos
sudo python3 tests/run_tests.py                  # batería completa
sudo python3 tests/run_tests.py --quick          # versión reducida, para iterar
sudo python3 tests/run_tests.py --short          # la mitad de --quick, lo que más depende del SO
sudo python3 tests/run_tests.py --only crash     # solo casos cuyo nombre contiene "crash"
sudo python3 tests/run_tests.py --seeds 8        # más semillas aleatorias
sudo python3 tests/stress_full.py exfat fat32    # volumen casi lleno, el peor caso
```

- **Linux**: es necesario ser root (`losetup`, `mount`).
- **macOS**: se ejecutan como usuario normal, sin `sudo`, y usan `hdiutil` y `diskutil`.
- **Windows**: se usa `python tests/windows.py CARPETA`, desde un terminal con permiso de administrador y con
  la letra `V:` libre. Crea en CARPETA un disco virtual por cada sistema de archivos.

El banco `rust/eq` compara el motor con el C de la v1.3.0. Los eventos, el código de salida y la imagen
byte a byte tienen que ser iguales en unos 300 escenarios (`eq.py`) y unos 4200 más (`eq_more.py`), como
se explica en [rust/eq/README.md](../rust/eq/README.md). Los cambios en el motor deben mantener ese
resultado, salvo que su finalidad sea precisamente cambiar el comportamiento. FAT12 y FAT16 son la
excepción. Desde la v1.5 el motor los rechaza (`old_fat`) y el banco comprueba que lo haga sin modificar
la imagen.

NTFS se prueba aparte, porque solo Windows puede comprobarlo por completo. En `.github/workflows/ntfs.yml`,
Windows crea los volúmenes (`tests/ntfs.ps1`), el motor los desfragmenta, los recupera tras un corte y los
formatea en Linux y en macOS (`tests/ntfs.py`), y Windows revisa el resultado con `chkdsk` y compara todos
los archivos. Se ejecuta en los PR que cambian el motor.

Antes de abrir un PR se debe pasar como mínimo `--quick` en el sistema disponible. En cada PR, GitHub Actions
ejecuta las pruebas del motor, el banco 1:1, `--quick` en Linux, `--short` en macOS y `windows.py` en Windows
(`.github/workflows/ci.yml`), además de las pruebas de la aplicación (`.github/workflows/gui.yml`), por lo que
también se comprueban los otros sistemas.
En macOS se ejecuta `--short` también en `main` y al publicar, para no superar unos 30 minutos. Si se
modifica el planificador, el diario, `fat.rs`, `exfat.rs`, `ntfs.rs` o `copy.rs`, se debe ejecutar la batería
completa y `stress_full.py`.

**Nunca se debe probar con una unidad que contenga datos importantes.** Se deben usar imágenes.

### Añadir pruebas

- Los casos están en `tests/run_tests.py` (funciones `case_*`) y se registran en `main()`.
- Cada corrección de un error debería incluir un caso que fallaba antes del arreglo.
- Se debe usar una semilla fija para que el caso se pueda reproducir.
- El resultado se comprueba con `fsinspect.py` y con el `fsck` del sistema, no con el propio motor, para
  que la comprobación sea independiente.

## Estilo de código

Se debe seguir el estilo del código existente y las reglas de [rust/RULES.md](../rust/RULES.md):

- El formato es el de `cargo fmt` y no se admiten avisos de `clippy`.
- No se usa `unwrap`, `expect` ni `panic!` donde algo puede fallar de verdad, sino que se devuelve el
  error. Donde el fallo es imposible, se explica con `// INFALLIBLE: <por qué>`. Cada `unsafe` lleva
  `// SAFETY:`.
- Los mensajes se escriben con `msg!`, `vmsg!` (solo en modo detallado), `warnmsg!` y `errmsg!`. Los
  mensajes del motor están en inglés y se mantienen en ese idioma.
- Antes de `errmsg!` o `warnmsg!` se fija el código con `errcode("...")`, que es el `code` que traduce la
  aplicación. Cada código nuevo se añade a los textos de la aplicación (`gui/src/i18n.rs`).
- Los comentarios explican el **porqué**, no el qué.
- El código específico de un sistema operativo está en `rust/engine/src/plat/` (`linux.rs`, `macos.rs`, `windows.rs`),
  detrás de una función `plat_*`.

## Reglas de seguridad de los datos

Cualquier código que escriba en el volumen debe respetar el modelo de `defrag.rs` y `journal.rs`:

1. Se registra en el diario **antes** de tocar el disco (`journal_log` escribe la copia del ordenador y
   la del volumen).
2. Se copian los datos a clústeres libres sin modificar los originales.
3. Se ejecuta una barrera (`disk_sync`) antes del *commit*.
4. El *commit* es **una sola** escritura, de una entrada de directorio o de FAT, que cambia de la copia
   antigua a la nueva.
5. Se ejecuta otra barrera y solo entonces se liberan los clústeres antiguos.

En cualquier punto de interrupción, todos los archivos deben seguir íntegros y `recover` debe poder dejar
el volumen limpio. Si un cambio no encaja en este esquema, se debe explicar en el *issue* antes de
implementarlo. También se debe respetar el modo de prueba (`-n`), con el que la aplicación calcula el
plan y en el que no se escribe nada.

## Enviar un pull request

1. Se hace un *fork* y se crea una rama desde `main` con un nombre descriptivo
   (`fix/fat32-cadena-final`, `feat/progreso-json`…).
2. Los cambios deben ser pequeños y centrarse en un solo tema. La refactorización se separa de los
   cambios de comportamiento.
3. Los mensajes de *commit* deben ser claros, en modo imperativo y con una línea corta de resumen (p. ej.
   `Corrige el cálculo de clústeres libres en FAT32`). El detalle va en el cuerpo si hace falta.
4. Se comprueba que el código compila sin avisos y que pasan las [pruebas](#ejecutar-las-pruebas).
5. Si cambia el comportamiento visible, se actualizan los textos de la aplicación y el README en los dos
   idiomas ([README.md](../README.md) y [README.es.md](../README.es.md)). Si cambian los eventos del motor, se
   actualizan su documentación (`rust/engine/src/lib.rs`) y `gui/src/engine.rs`.
6. Si cambian las dependencias de la aplicación (`gui/Cargo.lock`), se vuelve a generar
   [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md) desde `gui/` mediante
   `UPDATE_NOTICES=1 cargo test --test third_party`. Este archivo no se modifica a mano.
7. El título del PR tiene la forma `tipo: resumen` (p. ej. `fix: cadena final en FAT32`). El tipo es
   `feat`, `fix`, `docs`, `refactor`, `test`, `ci` o `chore`, seguido de `!` si el cambio obliga a hacer algo a
   quien ya usa la aplicación. En la descripción se explica:
   - qué problema se resuelve y cómo, con un enlace al *issue* si existe,
   - en qué sistemas se ha probado (Linux, macOS o Windows) y con qué sistemas de archivos,
   - qué pruebas se han ejecutado y cuál ha sido su resultado.

El PR se revisará lo antes posible. Se pueden pedir cambios o más pruebas, sobre todo en el código que
escribe en disco.

## Publicar una versión

La versión, la etiqueta, las notas y la *release* las genera el workflow `.github/workflows/release.yml`. Nada
de ello se hace a mano. El proceso es el siguiente:

1. Al fusionar en `main` un PR que cambia la aplicación (`gui/`, `rust/engine/` o `rust/Cargo.toml`), el
   workflow calcula la versión con los títulos de los PR fusionados desde la última etiqueta. Si alguno lleva
   `!` detrás del tipo (`feat!: …`), aumenta la primera cifra (1.7.0 → 2.0.0). Si hay algún `feat`, aumenta la
   segunda (1.7.0 → 1.8.0) y, si solo hay `fix`, la tercera (1.7.0 → 1.7.1). Los demás tipos no publican nada, y
   los cambios que no afectan a la aplicación tampoco. Por este motivo, la actualización de una dependencia que se
   incluye en la aplicación lleva el tipo `fix`.
2. Las notas de la versión se forman con el título de esos PR. Por este motivo, el título lo tiene que entender
   quien usa la aplicación. Si alguno no tiene la forma `tipo: resumen`, el workflow se detiene hasta que se
   cambie en GitHub y se relance la última ejecución.
3. El workflow compila la aplicación (AppImage de x86_64 y arm64, `.dmg` universal, `.exe` de Windows), revisa el contenido de cada
   paquete, la abre y pasa las pruebas del motor y de la aplicación. Si algo falla, no se publica nada. Si todo
   es correcto, se crea la etiqueta y una *pre-release* con las dos AppImage, el `.dmg`, el `.exe`,
   `SHA256SUMS` y las notas.
4. Los paquetes de la *pre-release* se prueban desde *Releases*. Para convertirla en la versión final se pulsa
   *Edit*, se desmarca *Set as a pre-release* y se marca *Set as the latest release*.

La versión solo está en la etiqueta. En el repositorio es siempre `0.0.0`, que es también la que muestra la
aplicación compilada en local, y el workflow la cambia antes de compilar sin guardar ningún *commit*. Para que
una compilación local muestre otra, por ejemplo al hacer capturas para la web, se usa
`python3 .github/release/version.py set 1.8.0`. Ese cambio no se debe incluir en el PR.

El cálculo lo realiza `.github/release/version.py`, cuyas pruebas se ejecutan mediante
`python3 .github/release/test_version.py`. Las publicaciones se hacen de una en una. Si se fusiona otro PR
durante una publicación, el siguiente espera a que termine. Los PR que cambian la aplicación o el propio
workflow también lo ejecutan, pero solo para compilar los paquetes y comprobar el título.

Si una ejecución falla por un problema pasajero, como un trabajo que supera su tiempo, se usa *Re-run failed
jobs* en esa misma ejecución. Se debe relanzar siempre la última, porque una antigua dejaría fuera lo que se
fusionó después. Si se relanza entera una antigua, se detiene sin publicar. Si es necesario corregir algo, se
corrige con otro PR. Cada fusión en `main`, aunque no cambie la aplicación, publica lo que haya quedado
pendiente. También se puede publicar sin esperar a otra fusión desde *Actions* → *Release* → *Run workflow*, con
la rama `main`.

## Licencia

El proyecto se distribuye con licencia MIT (ver [LICENSE](../LICENSE)). Al contribuir se acepta que el código
aportado se distribuya bajo esa licencia. Los archivos nuevos deben empezar con
`SPDX-License-Identifier: MIT`.
