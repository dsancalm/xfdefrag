# Decisiones de diseño (ADR)

En este documento se registran las decisiones del paso de XFDefrag de C a Rust (v1.4) y las posteriores.
El paso a Rust siguió el método de la skill [rust-anything](https://github.com/erkamyaman/rust-anything)
en su modo «app completa». Las decisiones están numeradas en orden. Cuando una cambia, se sustituye por
otra nueva y nunca se renumera. Las tomó Dioni o, por delegación suya (18 dic 2026: «toma tú todas las
decisiones que sigan las buenas prácticas»), Claude.

## ADR-001: El motor pasa a Rust y la interfaz se queda
Status: accepted (2026-12-18)
Context: La v1.3 es un CLI en C (`src/`, ~11.500 líneas) y una app Tauri 2 + Svelte que ejecuta ese CLI con
`--json`. Dioni pide «la app entera en Rust» y quitar el CLI. La parte de Tauri ya es Rust, y la interfaz
Svelte está probada y se muestra en la web.
Decision: Todo `src/` pasa a un crate de biblioteca, `rust/engine` (`xfdefrag-engine`), que la app enlaza
directamente. La interfaz (Svelte) no cambia.
Consequences: Ya no hay programa aparte ni sidecar. Un fallo del motor ocurre en el mismo proceso que la
ventana (ver ADR-006).

## ADR-002: El motor conserva el contrato `--json`
Status: accepted (2026-12-18)
Context: La app se comunica con el CLI mediante argumentos y eventos JSON Lines (`docs/json.md` de la v1.3).
La interfaz ya entiende esos eventos.
Decision: La entrada del motor es
`xfdefrag_engine::run(args: &[String], opts: RunOpts, sink: &mut dyn FnMut(serde_json::Value)) -> i32`.
Recibe los mismos argumentos que el CLI con `--json` (sin el nombre del programa). Devuelve los mismos
eventos, con los mismos campos y valores, y el mismo código de salida, que también se incluye en el último
evento `done`. La app sigue construyendo los mismos argumentos y pasa los eventos a la ventana sin
modificarlos.
Consequences: `gui/src` no cambia. El contrato se documenta en el crate (`rust/engine/src/lib.rs`) en lugar
de en `docs/json.md`.

## ADR-003: Solo se porta el modo `--json`
Status: accepted (2026-12-18)
Context: Sin CLI, nadie usa la salida de texto, el mapa en vivo del terminal, los colores, el modo
interactivo, la ayuda ni el relanzado con pkexec. La app ya desmonta y monta (udisks2 en Linux, diskutil en
macOS) y abre la unidad (udisks2 / authopen) antes de llamar al motor con `--fd`.
Decision: Se portan todos los comandos y opciones válidos con `--json` (`list`, `check`/`analyze`/`status`,
`map`, `defrag`/`run`, `copy`, `recover`, `-n -y -c -f --force --keep-chains --no-verify --overwrite
--partition --fd --version`). No se portan la salida de texto y el mapa de terminal (`report.c` salvo los
eventos), el modo interactivo y `ask_yes_no`, `usage()`, `plat_authorize`/`plat_run_as_root`/pkexec y
`--pkexec-*`, ni las funciones de desmontar y volver a montar (`plat_unmount`, `plat_remount`,
`disk_remount`, `run_cmd`). Con una unidad montada, el motor responde lo mismo que el CLI con `--fd`: error
`mounted`. Los textos para personas que el CLI escribía en la salida de error con `--json` se envían a
`RunOpts::log` (opcional) y no forman parte del contrato.
Consequences: Hay menos código que mantener. Las pruebas que comprobaban frases del texto pasan a comprobar
eventos y códigos.

## ADR-004: Qué cuenta como igual (equivalencia 1:1)
Status: accepted (2026-12-18)
Context: La v1.3.0 es la referencia. Su salida tiene partes que cambian de una ejecución a otra: los tiempos
(`elapsed`, velocidades), el número de eventos `progress` (depende del reloj) y el id aleatorio del diario en
la unidad.
Decision: En cada escenario, Rust y C deben dar el mismo código de salida y la misma lista de eventos. Los
eventos se comparan como objetos JSON, sin los `progress` y sin los campos de tiempo (`elapsed` y los que el
banco declare). También deben coincidir el mensaje (`message`) y el código (`code`) de `error` y `warning`, y
la imagen byte a byte. Cuando el diario en la unidad hace que dos ejecuciones del mismo binario ya difieran,
se comparan la disposición y el contenido de los archivos (`tests/fsinspect.py`) y `fsck`. La salida de error
no se compara.
Consequences: Una diferencia es un fallo del port, nunca del caso (regla de rust-anything). Para cambiar un
caso son necesarios la aprobación de Dioni y un ADR.

## ADR-005: El banco 1:1 es `rust/eq`, no `app record`
Status: accepted (2026-12-18)
Context: Las herramientas `app record`/`front-door`/`wire`/`lift` de rust-anything suponen que el resultado es
un CLI que sustituye al original. En este caso el producto es una biblioteca dentro de una app gráfica, el
estado que importa es una imagen de disco y `analyze --whole-app` no analiza el C (ver
`research/rust-anything.md`).
Decision: Se sigue el método de la skill (preguntas y ADR, glosario, mapa con reservas, unidades por olas,
traducción fiel primero, revisión por un agente distinto, `gate`). El banco de pruebas es `rust/eq/eq.py`, que
ejecuta el CLI de C de la v1.3.0 (compilado desde la etiqueta `v1.3.0`) y `xfdefrag-json` (un binario de
pruebas, ver ADR-007) sobre las mismas imágenes y escenarios, y los compara según el ADR-004. La integración
continua lo ejecuta en Linux.
Consequences: Para superar el «gate», cada unidad debe pasar `cargo fmt --check`, `cargo clippy -D warnings` y
`cargo test`, y no puede tener ningún `todo!`/`unimplemented!`. Tampoco puede haber ningún
`unwrap`/`expect`/`panic!` donde el C devuelve error (si el C lo da por imposible: `// INFALLIBLE: <por
qué>`). Cada `unsafe` debe llevar `// SAFETY:`, y los escenarios de `rust/eq` que afectan a la unidad deben
dar el mismo resultado.

## ADR-006: Estado global por ejecución
Status: accepted (2026-12-18)
Context: El C usa variables globales: `g_stop`, `g_signalled`, `g_writing`, `g_changed`, `g_abort_msg`,
`g_verbose`, `g_quiet`, `g_json`, `g_fd`, el código de error siguiente y el de ámbito (`errcode`,
`errcode_scope`) y el estado del mapa en vivo.
Decision: Pasan a un contexto por ejecución (`out::Run`) guardado en un `thread_local!`, que `run()` crea al
empezar y retira al acabar (una ejecución por hilo). `g_stop` es un `Arc<AtomicBool>` que se recibe en
`RunOpts::stop`. La app lo activa con «Parar». `xfdefrag-json` lo activa al leer `stop` o el fin de la entrada
estándar (como `json.c`), y también si no puede escribir un evento (como `stdout_retry`). La app no cierra la
ventana hasta que el motor acaba. Un pánico dentro de `run()` termina solo el hilo del motor y se trata como
un CLI que murió: no hay `done`, el código es 1 y la app deja la unidad desmontada (política de `keep_after` en
`gui/src-tauri/src/engine.rs`).
Consequences: Las funciones portadas llaman a `out::msg`, `out::errmsg`, `out::errcode`… igual que en C, sin
tener que pasar un contexto a todas ellas.

## ADR-007: Binario de pruebas `xfdefrag-json`, que no se publica
Status: accepted (2026-12-18)
Context: Las pruebas 1:1 y las de extremo a extremo (`tests/run_tests.py`, con los controladores del sistema en
Linux y macOS) necesitan ejecutar el motor desde fuera.
Decision: `rust/xfdefrag-json` es un binario mínimo. Lee los argumentos y llama a `run()` con `--json`
implícito. Escribe cada evento como una línea en la salida estándar y los textos en la salida de error, y
vigila la entrada estándar por si llega `stop`. Solo se compila en la integración continua y en local, y no se
incluye en ningún paquete.
Consequences: No es un CLI para usuarios, ya que no tiene ayuda ni modo texto.

## ADR-008: Ganchos de prueba por variables de entorno, como en C
Status: accepted (2026-12-18)
Decision: `XFDEFRAG_CRASH_AFTER`, `XFDEFRAG_CRASH_TORN`, `XFDEFRAG_FAIL_READ_AT`, `XFDEFRAG_FAIL_WRITE_AT`,
`XFDEFRAG_CORRUPT_READBACK`, `XFDEFRAG_MEDIA` y `XFDEFRAG_STATE_DIR` se leen del entorno igual que en C. El
corte simulado termina el proceso con 99 (`std::process::exit`), como `_exit(99)`.
Consequences: Se mantienen el comportamiento de la v1.3 y las mismas pruebas. La app nunca tiene esas
variables.

## ADR-009: Formatos en disco y del diario sin cambios
Status: accepted (2026-12-18)
Decision: El diario en el ordenador (ubicación, nombre y formato, incluidas las carpetas de versiones
anteriores) y `XFDEFRAG.JNL` en la unidad son idénticos a los de la v1.3.0. La v1.4 puede recuperar un corte de
la v1.3 y al revés.
Consequences: `journal.rs` es una traducción literal de `journal.c`.

## ADR-010: FAT12 y FAT16 se portan tal cual
Status: accepted (2026-12-18); en la v1.5 la sustituye ADR-016
Context: Dejarán de admitirse en la v1.5 (Dioni lo eligió en el hilo de esa versión).
Decision: Se portan para poder comparar 1:1 con la v1.3. Lo propio de FAT12/16 (raíz fija, entradas de 12/16
bits, bit de limpio de FAT16) se mantiene en ramas `match` o funciones aparte, separado de FAT32 y exFAT.
Consequences: En la v1.5 se podrá quitar borrando ramas.

## ADR-011: Plataformas, crates y `unsafe`
Status: accepted (2026-12-18)
Decision: Las plataformas son Linux x86_64 y arm64 y macOS universal (arm64 + x86_64). Se usa Rust estable (el
mismo que la app). Las dependencias son `libc`, `serde` y `serde_json` y, en macOS, las de FFI que indique
`research/macos-ffi.md`. `unsafe` se usa solo para llamadas al sistema y FFI, en funciones pequeñas de
`plat`/`disk`, cada una con `// SAFETY:`.
Consequences: El código de macOS se comprueba en local con `cargo check --target aarch64-apple-darwin` y se
ejecuta en la integración continua.

## ADR-012: Entrega
Status: accepted (2026-12-18)
Decision: Solo se publican `xfdefrag-gui-linux-x86_64.AppImage`, `xfdefrag-gui-linux-arm64.AppImage` y
`xfdefrag-gui-macos-universal.dmg` (los mismos nombres que ya enlaza la web). Primero se publica `1.4.0-rc.1`
como pre-release y, tras probarla, `1.4.0`. Los binarios del CLI dejan de publicarse, y la v1.3.0 queda como la
última con CLI.
Consequences: La web enlaza el CLI de la v1.3.0 con enlaces fijos y lo marca como obsoleto, y el README incluye
un aviso. `docs/json.md` se quita.

## ADR-013: Corte
Status: accepted (2026-12-18)
Decision: El C (`src/`, `Makefile`, `tests/unit`) se quita en el mismo cambio que incorpora el motor a la app,
cuando `rust/eq` da el mismo resultado en todo. La etiqueta `v1.3.0` lo conserva. `tests/run_tests.py` pasa a
ejecutar `xfdefrag-json` y, como la app, abre la unidad y le entrega el descriptor con `--fd`.
Consequences: El corte se hace en un solo PR para la v1.4.0-rc.1.

## ADR-014: El corte simulado sale con `_exit(99)`
Status: accepted (2026-12-18); sustituye la última frase de ADR-008
Context: `std::process::exit` vacía la salida estándar y ejecuta los `atexit`, mientras que el C usa
`_exit(99)`, que no hace nada de eso (`research/linux-sys.md`).
Decision: El corte simulado llama a `libc::_exit(99)`.
Consequences: Igual que en C, lo que no se haya escrito en ese momento se pierde.

## ADR-015: `plat_open` de macOS sin authopen
Status: accepted (2026-12-18)
Context: En C, `plat_open` de macOS recurre a authopen (`authopen_fd`) si no puede abrir. La app ya abre la
unidad con authopen y pasa `--fd` (`gui/src-tauri/src/macos.rs`).
Decision: En el motor, `plat_open` de macOS solo llama a `open()`. Si falla, se devuelve el error de permiso
habitual.
Consequences: El motor no muestra ventanas de permiso. De ellas se encarga la app.

## ADR-016: Sin FAT12 ni FAT16 desde la v1.5
Status: accepted (2026-12-19); sustituye a ADR-010
Context: Dioni pidió quitarlos en la v1.5 y dejar solo FAT32 y exFAT.
Decision: Un volumen FAT12 o FAT16 se rechaza con el código `old_fat` antes de leer nada más de él y sin
escribir, en `open_volume` (tras elegir partición) y en `vol_load`. El mensaje indica que la v1.4 todavía los
admite. `vol_probe` los sigue reconociendo y la elección de partición los sigue contando, para no cambiar qué
partición se usa. Para ello, `Disk` guarda el tipo que encontró (`fs`), un dato que el C no tenía. Un volumen
con forma de FAT32 pero con menos de 65525 clústeres es FAT16 según la regla de Microsoft, pero no es un FAT
antiguo, por lo que se rechaza como en la v1.3 (`unsupported`, con su mensaje). Se borra todo lo demás que solo
usaban FAT12/16 (raíz fija, entradas de 12/16 bits, bit de limpio de FAT16). En Linux, la app los muestra en la
lista de unidades con el aviso de que solo se pueden formatear, ya que udisks2 indica el tipo (hasta la v1.6
aparecían desactivados). En macOS, DiskArbitration solo indica «msdos», así que el motivo se muestra al elegir
la unidad (`err.old_fat`).
Consequences: Con FAT32 y exFAT, `rust/eq` debe dar el mismo resultado que la v1.3.0. Con FAT12/16, cada paso
debe ser ese rechazo, sin modificar la imagen. Para recuperar un corte de una v1.4 en FAT12/16 es necesaria la
v1.4.

## ADR-017: `format`, un formateador propio (v1.6)
Status: accepted (2026-12-19)
Context: Dioni pidió poder formatear en exFAT y FAT32 eligiendo el clúster de 1 KB a 1024 KB, 64 KB por
defecto. FAT32 llega solo a 64 KB (128 sectores) y necesita al menos 65525 clústeres. exFAT llega a 32 MB.
Decision: El motor tiene un comando nuevo, `format` (`rust/engine/src/format.rs`), que no usa mkfs ni newfs. Es
igual en Linux y en macOS y no necesita paquetes del sistema. Formatea el volumen que elige
`disk_select_partition` (también un FAT12/16, que no rechaza con `old_fat`) y no modifica la tabla de
particiones, ni siquiera el tipo de la partición MBR. `format -n` indica, en un evento `format_sizes` por
sistema, qué tamaños caben y cuál se usa por defecto (64 KB o el mayor por debajo que quepa). `format -y --type
exfat|fat32 [--unit BYTES] [--label TEXT]` hace el formateo. Las opciones nuevas no vuelven ambiguo ningún
prefijo de las de la v1.3. Primero se escribe todo lo demás y, tras una barrera, los sectores 0 a 11 (la región
de arranque de exFAT, con su suma de control; en FAT32, el arranque, FSInfo y su copia). Si hay un corte, la
región de arranque anterior queda entera, el sistema sigue viendo el volumen anterior y la unidad sigue en la
lista, por lo que se puede formatear otra vez. Si las tablas nuevas encajan con la geometría anterior, `check`
la lee como el volumen anterior, vacío y con su número de serie. Solo un corte dentro de esa última escritura
(12 sectores en una sola petición) puede dejar un exFAT que el sistema no ve. En ese caso su región de copia ya
es la nueva y `fsck.exfat` la restaura. Es un formateo rápido, así que los datos anteriores de los clústeres no
se borran. El número de serie nuevo nunca coincide con el anterior, porque los diarios del ordenador se nombran
con él. La tabla up-case es la recomendada por Microsoft, obtenida de un volumen de mkfs.exfat.
Consequences: Es la única parte del motor sin equivalente en la v1.3.0, así que `rust/eq` no la cubre. La cubren
las pruebas de `format.rs` y `case_format` / `case_format_cut` de `tests/run_tests.py` (fsck y montaje del
sistema, en Linux y macOS). La palabra `format` como primer argumento ya no se interpreta como un archivo que
desfragmentar.

## ADR-018: el que llama elige el hueco de una copia (v1.6.3)
Status: accepted (2026-12-21)
Context: Dioni pidió poder elegir con el ratón a qué hueco va un archivo al copiarlo en una pieza y, si no se
elige, que vaya al más pequeño donde quepa y más cerca del principio. El motor ya hacía lo segundo, pero la app
marcaba en el mapa el hueco más grande.
Decision: Se añaden dos opciones. `check --gaps` envía un evento `gaps` con todos los huecos, y `copy --start
CLUSTER` coloca el archivo a partir de ese clúster, o falla con `gap_taken` sin escribir nada. Son opciones y no
un cambio de `check` ni de `copy` para que no cambie la equivalencia con la v1.3.0 (ADR-004). Mientras el diario
y la carpeta de destino buscan su sitio, el del archivo figura como ocupado solo en `Vol::busy` (memoria), así
que ningún camino de asignación necesita conocerlo. La app pasa siempre `--start`. De este modo se hace lo que
muestra el mapa, también cuando el diario parte un hueco y el motor habría elegido otro. El archivo empieza donde
empieza el hueco, para no partir en dos el espacio que sobra.
Consequences: `rust/eq` no cubre `--start`. Lo cubre `case_copy_start` de `tests/run_tests.py`, con un corte en
cada escritura.

## ADR-019: La cola de copia vive en la app (v1.6.4)
Status: accepted (2026-12-21)
Context: Dioni pidió copiar varios archivos de una vez, cada uno en una pieza, como una cola. El motor copia uno
por ejecución: abre la unidad, escribe el diario, copia, confirma y vuelve a leer el volumen.
Decision: La app hace una ejecución de `copy` por archivo, una detrás de otra (`copy` en
`gui/src/lib/app.svelte.ts`), y el motor no cambia. La cola se ordena de mayor a menor (`gui/src/lib/queue.ts`).
Cada archivo se coloca en el hueco más pequeño donde cabe y, con ese orden, los pequeños no ocupan los huecos que
necesitan los grandes. Antes de empezar se calcula con el evento `gaps` dónde iría cada uno. Si alguno no cabe,
es demasiado grande para FAT32 o se llama igual que otro, no se permite empezar. Cada copia lleva el `--start`
previsto (ADR-018). Sin él, el diario parte un hueco antes de que el motor elija y el último archivo de una cola
que llena el espacio puede no caber. Si una carpeta que creció ocupó ese sitio (`gap_taken`, sin escribir nada),
se repite ese archivo sin `--start`. Un error que afecta a un solo archivo (ya existe, no se puede leer…) hace que
se salte ese archivo y se continúe. Un error de la unidad detiene la cola. Los archivos no copiados se quedan en
ella.
Consequences: Un corte o una parada afecta como máximo al archivo en curso, con las mismas garantías y pruebas que
una copia individual, y `rust/eq` no cambia. A cambio, la unidad se lee dos veces por archivo, lo que se nota con
muchos archivos pequeños en una unidad grande. El cálculo previo no cuenta el clúster que puede ocupar una carpeta
al crecer. Si por eso un archivo ya no cabe, falla con `no_space` y la cola continúa.

## ADR-020: El mapa de la app se anima, y el movimiento explica algo (v1.6.5)
Status: accepted (2026-12-21)
Context: Dioni pidió una interfaz más premium, con más movimiento y más actual. La ventana puede pasar horas
abierta junto al motor, y WebKitGTK dibuja sin tarjeta gráfica en muchos equipos, por lo que una animación
continua resta procesador al trabajo.
Decision: Cada animación muestra un cambio. Las celdas pasan de una clase a otra, el mapa de una pantalla empieza
donde acabó el de la anterior y las cifras del resultado van de antes a ahora. `MapView` (`gui/src/lib/map.ts`)
dibuja solo las celdas que se mueven, a unos 16 cuadros por segundo mientras cambian pocas, y no pide ninguno en
reposo. Las curvas y duraciones del CSS están en `gui/src/app.css`, y las del lienzo y las transiciones de Svelte,
en `map.ts` y `motion.ts`. No se añaden bibliotecas. Si en el sistema está activado «reducir movimiento», todo
aparece de golpe.
Consequences: Según las medidas hechas al desfragmentar, a doble resolución y sin tarjeta gráfica, el proceso web
usa el 33 % de un núcleo, frente al 14 % anterior. `gui/src/lib/map.test.ts` falla si el mapa en reposo pide
cuadros o si dibuja celdas que no cambian.

## ADR-021: El mapa en vivo enseña cada clúster según el trabajo en curso (v1.6.6)
Status: accepted (2026-12-22)
Context: Al desfragmentar, el mapa no seguía al trabajo. Lo que ya estaba escrito en su sitio volvía a «en piezas»
hasta acabar el archivo, y entonces todo pasaba a «en uso» de golpe, también donde no se estaba escribiendo. Los
destinos reservados y sin escribir aparecían como «del sistema», y lo leído y lo escrito quedaba marcado hasta el
final del paso.
Decision: En los eventos `progress`, un clúster del archivo en curso que ya está en su sitio se muestra como «en
uso» aunque el archivo siga en piezas. El destino de un paso se muestra como «libre» hasta que se escribe, y solo
se marca lo leído y escrito desde el evento anterior. La relectura de comprobación también se marca como lectura
(si coincide con una escritura en el mismo evento, tiene prioridad la escritura). El motor conoce el sitio por
`Live::target` y `Live::step` (`rust/engine/src/report.rs`), que solo usa el mapa. No cambian el planificador, el
diario ni lo que se escribe. En la app, durante el trabajo las celdas cambian a la vez, sin el barrido del
ADR-020. El mapa se dibuja entre copia y copia, así que se mira cada pieza de una vez y no clúster a clúster. De lo
contrario, con un archivo de 1 TB se tardaba más en dibujar que en copiar.
Consequences: Una pieza que se queda donde está pasa a «en uso» al empezar su archivo, sin que se escriba en ella.
Si se para a medias, o si el motor deja el archivo por falta de sitio, el mapa final vuelve a mostrarlo en piezas.
`check --map` y el evento `map` no cambian, y `rust/eq` tampoco (no compara `progress`).

## ADR-022: La copia también dibuja el mapa, y las leyes del mapa se prueban (v1.6.7)
Status: accepted (2026-12-22)
Context: En una auditoría se comprobó que el mapa no se movía al copiar y que el motor no enviaba nada durante la
relectura de la copia, por lo que con un archivo grande la app parecía parada. El fallo del ADR-021 había superado
todas las pruebas porque ninguna comprobaba `cells`.
Decision: `copy` envía los mismos `progress` con `cells` que `defrag`, y la fase `verify` mientras vuelve a leer lo
escrito. Dibujar en una unidad enorme tiene un coste (57 ms con 32 millones de clústeres), así que el intervalo de
250 ms aumenta para no superar la décima parte del tiempo. `XFDEFRAG_ALL_PROGRESS=1` quita el intervalo, solo para
las pruebas. Con él, `live_map_errors` (`tests/run_tests.py`) comprueba en cada evento que solo cambian las celdas
donde se trabaja, y `gui/src/lib/app.test.ts` prueba el motor real con el estado de la ventana.
Consequences: Los eventos nuevos son solo de `progress`, que `rust/eq` no compara. Los archivos que se copian no
cambian.

## ADR-023: Un solo trabajo a la vez por unidad o imagen (v1.6.7)
Status: accepted (2026-12-22)
Context: Dos ventanas sobre la misma imagen corrompían archivos, porque cada una deshacía los movimientos de la otra.
En Linux, `O_EXCL` ya protegía los dispositivos. En macOS nada impedía que otro programa montara la unidad mientras
el motor escribía.
Decision: El motor bloquea la imagen con `flock` (exclusivo si va a escribir, compartido si solo lee) y responde
`busy` si ya está bloqueada. En macOS, la app abre el dispositivo con `O_EXLOCK`, también a través de `authopen`.
Entonces `dkopen` (`IOMediaBSDClient.cpp` de Apple) rechaza cualquier otra apertura y, con ella, el montaje.
`gui.yml` lo prueba en un Mac. Al volver a la lista o cerrar, la app no monta nada mientras haya un trabajo, sino que
lo para y espera. Cmd-Q pregunta igual que el botón de cerrar. El cierre desde el Dock y el cierre de sesión no se
pueden rechazar, así que en esos casos se para el trabajo y se monta la unidad antes de salir.
Consequences: En un sistema de archivos sin `flock`, la imagen queda sin bloquear, como antes.

## ADR-024: Lo escrito sale de la caché de Linux trozo a trozo (v1.6.7)
Status: accepted (2026-12-22)
Context: Linux acepta las escrituras en memoria y las envía a la unidad en el `fsync` del final del paso. Con una
memoria USB lenta, la app llegaba enseguida al 99 % con una velocidad que no era la de la unidad y se quedaba
parada. Al pulsar «Detener» se esperaba el mismo tiempo.
Decision: Una escritura de 1 MB o más espera con `sync_file_range` a salir de la caché (`disk.rs`, `WRITE_OUT`). No
es una barrera, ya que el orden del diario lo siguen garantizando los mismos `fsync`. En macOS no hace falta, porque
el dispositivo en crudo no tiene caché.
Consequences: El porcentaje y la velocidad son los de la unidad. Los bytes escritos y su orden no cambian, así que
`rust/eq` da el mismo resultado.

## ADR-025: El tiempo restante se calcula en la app, contando también los pasos (v1.6.8)
Status: accepted (2026-12-22)
Context: Dioni pidió ver el tiempo restante junto al transcurrido. Dividir los bytes que faltan entre la velocidad
da mucho error por tres motivos. Cada paso (un movimiento, un archivo que se marca o se abre) requiere escrituras del
diario y barreras aunque mueva un solo clúster, el motor deja los archivos pequeños para el final y, al copiar, falta
además volver a leer lo escrito.
Decision: `Remaining` (`gui/src/lib/remaining.ts`) lleva el trabajo hecho y el que falta en tres cuentas (bytes
escritos, bytes releídos y pasos) y mide cuánto tarda últimamente cada una. El motor no conoce el total, que procede
del ensayo del plan o de la cola entera (ADR-019), así que el cálculo se hace en la app. El motor solo añade
`bytes_verified` a los `progress`. Mientras una cuenta no se ha medido, se estima a partir de las otras: volver a leer
cuesta la mitad que escribir, y un paso equivale a 2 MiB. El tiempo mostrado baja como una cuenta atrás y se corrige si
se aparta más de un 10 %, para que no suba y baje continuamente. Un trozo cuenta como máximo el triple de lo que debía
tardar. Si no fuera así, una pausa de la unidad de un minuto lo elevaría a horas. El valor se muestra redondeado. En
los tres primeros segundos, al detener y en la comprobación final, cuya duración no se conoce, se muestra un guion.
Consequences: Con los eventos de tres desfragmentaciones y cinco copias del motor y tiempos simulados de disco duro,
memoria USB y SSD, el error medio es de un 8 % de la duración total (un 11 % si los tiempos varían mucho). Solo por
bytes sería de un 29 %, y de más del 80 % con miles de archivos pequeños. El peor caso, de un tercio, es una cola que
empieza por archivos grandes y sigue con muchos pequeños en un disco que tarda en abrir cada uno. Al copiar un solo
archivo, la estimación es excesiva hasta que se empieza a releerlo si la unidad lee mucho más deprisa de lo que
escribe, y aumenta mucho durante unos segundos si antes tarda en vaciar su caché. El porcentaje sigue siendo de bytes,
como el texto que lo acompaña. `rust/eq` no compara `progress`.

## ADR-026: La lista de unidades se lee sola cada 3 segundos (v1.6.9)
Status: accepted (2026-12-22)
Context: Al conectar una unidad había que pulsar «Actualizar» para verla, y una ya desconectada seguía en la lista.
Decision: Mientras la lista está en pantalla, la app la lee al entrar y, después, 3 segundos tras acabar cada lectura,
así que una lectura lenta no coincide con la siguiente. `App.watchDrives` es el único sitio que inicia la lectura, y la
pantalla la detiene al cerrarse, por lo que con una unidad elegida no empieza ninguna. Una lectura no cambia lo que se
ve hasta tener respuesta. El aviso de que una unidad no se pudo volver a montar se quita cuando ya está montada o
desconectada, no en la lectura siguiente. Los lectores de pantalla anuncian la lista cada vez que cambia. El botón
desaparece y, en su sitio, el icono gira con «Escaneando…» (quieto si el sistema pide menos movimiento), a 8 pasos por
segundo. Con un giro continuo la ventana gastaba un 14 % de un núcleo, frente al 4 % actual (medido con `/proc` bajo
Xvfb, sin GPU; leer la lista no llega al 0,5 %). Se descartó escuchar las señales de udisks2 y de DiskArbitration, ya
que serían dos mecanismos, uno por sistema, para ganar menos de 3 segundos, y leer la lista no toca las unidades.
Consequences: Una unidad tarda hasta 3 segundos en aparecer o en desaparecer. Si udisks2 deja de responder y vuelve, la
lista se recupera sola.

## ADR-027: La ventana pasa de Tauri y Svelte a Rust y Slint (v1.7.0)
Status: accepted (2026-12-23)
Context: La ventana era una página web dentro de WebKit. Al desfragmentar en Linux sin tarjeta gráfica gastaba un 59 %
de un núcleo (el motor solo, un 5 %) y 302 MB de memoria. La AppImage ocupaba 82 MB con WebKitGTK y GTK dentro, y en
macOS dependía de la versión de Safari. Para gastar menos, en el ADR-020 y el ADR-026 se habían recortado animaciones.
Un prototipo en Slint con las mismas pantallas, en el mismo equipo, gastó un 19 % y 33 MB, y se abrió en 0,1 s en vez
de 1,1 s.
Decision: La app es un solo crate de Rust, `gui/`, con la ventana en Slint 1.19 (`gui/ui/`) y los componentes de
shadcn-slint. Hace y dice lo mismo que la v1.6.9. `flow.rs` es la traducción de `app.svelte.ts` y de sus pruebas,
también de las que usan el motor real. `ui/state.slint` es lo único que comparten las pantallas y Rust. No se usan Node,
Svelte, Tauri ni WebKit, ni al compilar ni en los paquetes, que se generan con cargo-packager. Los avisos de licencia
proceden de `gui/third_party.rs`: los de la app se generan al compilar y `THIRD-PARTY-NOTICES.md` se compara en un test.
`gui/deny.toml` indica qué licencias se admiten.
Slint se incluye con su licencia Royalty-free 2.0 (el código de XFDefrag sigue siendo MIT). Esta licencia pide mostrar
la insignia #MadeWithSlint en una página pública o una pantalla «Acerca de» con su logo. La insignia está en el README y
en la web, junto a las descargas, y la ventana queda como estaba. Se descartó la GPL-3.0, que obligaría a repartir la app
entera con ella.
En Linux se dibuja con el procesador (`renderer-software`). Con OpenGL y sin tarjeta gráfica, la misma ventana gastaba
151 MB y dos núcleos y medio. En macOS se dibuja con Metal, por Skia. Allí, el pintor por software repinta la ventana
entera en cada cuadro, porque softbuffer indica siempre que el búfer es nuevo (softbuffer 0.4.8, `src/backends/cg.rs`,
`age()` devuelve 0).
Las medidas se hicieron en el mismo Linux, sin tarjeta gráfica y sin nada más en marcha, a escala 2 (CPU, en % de un
núcleo; memoria, PSS de todos los procesos). La v1.6.9 y la v1.7.0 gastan: en la lista, 4,8 % y 249 MB frente a 3,1 % y
28 MB; con el análisis en pantalla y nada en marcha, 2,4 % y 263 MB frente a 0,0 % y 34 MB; desfragmentando con el mismo
plan y hasta el mismo punto, 51 % y 279 MB a unos 29 cuadros por segundo frente a 24 % y 36 MB a unos 62. La ventana
tarda en aparecer 1,3-1,5 s frente a 0,25-0,39 s. Las medidas hechas entonces en un Mac no son válidas, porque tenía
activado «Reducir movimiento» y el mapa no se movía. Se repitieron con la v1.7.1 en un Mac de GitHub (Apple Silicon,
escala 1, máquina virtual; memoria, `phys_footprint`). La v1.6.9 y la v1.7.1 gastan: en la lista, 6 % y 90 MB frente a
6-12 % y 54-70 MB; con el análisis en pantalla y nada en marcha, 0 % y 111 MB frente a 0 % y 83-93 MB; desfragmentando,
24 % y 152 MB frente a 28-35 % y 132-151 MB, con el mapa a la frecuencia de la pantalla.
Consequences: Sustituye la forma de empaquetar del ADR-012 (se mantienen los tres ficheros, sus nombres y el
identificador de la app) y los recortes del ADR-020 (mapa a 16 cuadros por segundo) y del ADR-026 (icono a 8 pasos por
segundo). El mapa se dibuja a la frecuencia de la pantalla mientras algo se mueve y el icono gira de forma continua. Se
mantiene que en reposo no se pide ningún cuadro, que con «reducir movimiento» todo aparece de golpe y, del ADR-021, que
durante el trabajo cada celda cambia cuando cambia de verdad. La AppImage baja de 82 a unos 12 MB, ya que solo lleva ocho
bibliotecas del sistema, las de X11 y el teclado que winit abre al arrancar. Deja de ser necesario Safari 16.4 en macOS.
En Linux, las ventanas para elegir archivos ya no las muestra GTK desde dentro de la app, sino `xdg-desktop-portal` o, si
no está, `zenity`. Las pruebas de extremo a extremo manejan la app por AT-SPI, como un lector de pantalla.

## ADR-028: Parar corta también la primera lectura, si quien llama lo pide (v1.7.1)
Status: accepted (2026-12-25)
Context: El motor solo comprobaba la parada entre pasos. Si se cerraba la app mientras leía la unidad, había que esperar
a que la leyera entera: 14,5 s medidos con un disco frenado, minutos con uno grande y lento. La v1.3.0 hace lo mismo, y
`rust/eq` lo compara (`stop`, con la entrada cerrada desde el principio, y el `plan` que envía `defrag` aunque se pare
enseguida).
Decision: Se añade `RunOpts::stop_reading`. Con él, la primera lectura del volumen (`open_first` en `commands.rs`) se hace
en trozos de 1 MiB y se comprueba la parada antes de cada uno. Si llega, la ejecución acaba con 3, sin `info`, sin errores
ni avisos y sin consultar el diario, que a medio leer podría parecer roto. Solo se aplica mientras no se ha escrito nada.
Tras un `recover` que cambió algo, en el diario, en la verificación y en la comprobación final se lee como siempre. Es un
campo de `RunOpts` y no un cambio del motor para que `xfdefrag-json`, que no lo activa, siga igual que la v1.3.0
(ADR-004). La app lo activa siempre. Una ejecución que acaba con 3 sin `info` no indica nada del volumen, así que la app
mantiene lo que ya sabía sobre si se puede montar (`gui/src/engine.rs`).
Consequences: La espera se reduce a la del trozo en curso y, en FAT32, a la de contar los clústeres ya leídos. Lo prueban
`a_stop_ends_the_first_reading_at_once…` y `a_stop_at_any_read_of_a_defragmentation…` (`vol.rs`), que paran en cada una de
las lecturas.

## ADR-029: La app comprueba que la unidad es la que se eligió antes de tocarla (v1.7.1)
Status: accepted (2026-12-25)
Context: El sistema asigna los nombres de dispositivo (`/dev/sdb1`, `disk4s1`) por orden de conexión. Si se desconecta una
unidad y se conecta otra, la segunda puede recibir el nombre de la primera. La app abría lo que hubiera con ese nombre. En
el laboratorio se comprobó que una unidad recién conectada se podía formatear tras una pregunta que nombraba a la
anterior.
Decision: Se usa `Identity` (`gui/src/flow.rs`), formada por el tamaño y el número de serie del volumen, que asigna quien
lo formatea. Si no hay FAT ni exFAT, se usa el primer sector entero. Se lee del mismo descriptor con el que va a trabajar
el motor (`identity` en `gui/src/system.rs`) cada vez que se abre la unidad. Si no coincide, la app suelta la unidad sin
escribir y muestra un aviso. Tras un formateo que termina bien solo se compara el tamaño, porque el número es nuevo. La
cola de copia guarda a qué unidad corresponde y se vacía si se abre otra.
Consequences: Una unidad formateada fuera de la app, o cuyo formateo se cortó, tampoco se reconoce si se vuelve a conectar,
por lo que hay que volver a la lista y elegirla. Dos copias exactas (clonadas) no se distinguen. Un formateo ya confirmado
no se repite automáticamente si la unidad se desconecta, sino que hay que volver a confirmarlo.

## ADR-030: «Detener» espera al archivo que se está moviendo (v1.7.2)
Status: accepted (2026-12-26)
Context: Un archivo en una pieza se mueve entero, en un solo paso, para no fragmentarlo nunca, y al parar se deshacía el
paso en curso. Al agrupar el espacio libre se empieza por los archivos más grandes. Dioni paró al 4 %, cuando el primero no
había terminado, y el disco quedó como al principio.
Decision: Se añade `RunOpts::stop_after_file`. Con él, `defrag` termina el archivo en curso, no empieza otro y acaba con 3.
Desde ese momento, los `progress` incluyen `stop_bytes` y `stop_steps`, que indican lo que falta para parar. Con ellos la
app calcula el tiempo según el ritmo que ya había medido (ADR-025). Lo muestra en un aviso rojo, con una cuenta atrás que
sigue el reloj de la ventana, porque el motor puede no enviar nada durante varios segundos mientras la unidad escribe. El
primer «Detener» tiene este efecto, y el botón pasa a «Detener ya», que es la parada de siempre (`stop`). Al cerrar la app,
al marcar archivos y al copiar a la unidad se sigue parando enseguida.
Lo que falta no se estima. `rehearse` (`defrag.rs`) ejecuta el mismo `place` en una copia del modelo, sin disco, y cuenta.
Calcularlo con reglas aparte fallaba con archivos en piezas (indicaba 115 s y eran 14). Se descartó dejar el archivo
partido donde se parara, porque un disco sin nada fragmentado acabaría con un archivo en dos piezas.
Consequences: Detener puede tardar minutos si el archivo es enorme, y se muestra cuántos. Un archivo en una pieza no
necesita ensayo, porque es el paso en curso. En los demás casos, la copia del modelo ocupa unos 4 bytes por clúster
mientras dura. El ensayo se detiene a los 2.000 pasos o al segundo, porque mientras tanto no se copia nada. El resto se
calcula en proporción y se repite de vez en cuando, como máximo una décima parte del tiempo. Es un campo de `RunOpts`, así
que `xfdefrag-json` y `rust/eq` siguen igual que la v1.3.0 (ADR-004). Lo prueba
`a_stop_after_the_file_under_way_loses_nothing…` (`vol.rs`), que para en cada una de las lecturas en exFAT y en FAT32.

## ADR-031: La versión solo está en la etiqueta
Status: accepted (2026-12-27)
Context: Desde la v1.7.1, `release.yml` escribía la versión y `CHANGELOG.md` en un *commit* en `main`. Dioni pidió que la
publicación no escriba en `main`, para poder protegerla, y que la versión esté solo en la etiqueta.
Decision: En el repositorio, la versión de los tres crates es siempre `0.0.0`. `version.py next` calcula la siguiente con los
títulos de los PR fusionados desde la última etiqueta, y cada trabajo la escribe en su copia con `version.py set` antes de
compilar. Las notas de cada *release* son la lista de cambios, por lo que `CHANGELOG.md` se quita. Un `!` detrás del tipo
aumenta la primera cifra. Ya no se publica a mano una versión sin `feat` ni `fix`. Una dependencia que se distribuye con la
app se actualiza con un `fix`.
Consequences: Una compilación local muestra `0.0.0`. Cada fusión en `main` comprueba si hay algo pendiente, de modo que lo
que no se publicó por un fallo sale con la siguiente. Como las pruebas ya no reciben el *commit* por un parámetro, comprueban
el mismo que ha lanzado la publicación.

## ADR-032: NTFS, leído y escrito en crudo como los demás
Status: accepted (2026-12-28)
Context: Dioni pidió que la app trabaje con NTFS igual que con exFAT en la v1.8.0. macOS solo lee NTFS, y en Linux hay dos
controladores distintos. `libntfs-3g` es GPL y no se puede enlazar.
Decision: `ntfs.rs` lee `$MFT` entera y llena el mismo modelo (`Vol`) que FAT y exFAT, por lo que el planificador, el
diario, el mapa y la ventana son los mismos. El clúster `c` del motor es el `c - 2` de NTFS. Cada flujo o atributo con
clústeres propios es un nodo, porque se mueve por separado. Los huecos de los archivos dispersos y comprimidos se
conservan en la lista de trozos, pero no se cuentan. El *commit* cambia la lista de trozos de un registro, y se
divide para que cada paso cambie uno solo, con todos los datos ya copiados antes del primero, para que parar no lo deje
repartido entre dos sitios. Un archivo disperso o comprimido, o con poco sitio en su registro para una lista
más larga, solo se mueve entero (`NF_WHOLE`), a un hueco libre donde quepa. Si no hay ninguno, en la segunda pasada se le
hace sitio apartando archivos de una pieza, pero antes se comprueba que todos caben en otro lado y que la lista nueva cabe
en su registro. Si la lista nueva de otro archivo no cabe (un destino más lejano ocupa más bytes), se queda donde está
(`NF_STUCK`) y se busca otra ventana sin contar con él. No se crean registros, para no tocar la estructura de `$MFT`. Los registros 0 a 15, lo que está bajo `$Extend` y las instantáneas de volumen no se mueven.
`$LogFile` se rellena con 0xFF antes de empezar, que es como Windows deja un registro sin usar, y solo si no tiene nada
pendiente. La página que dice que está cerrado se rellena la última, para que un corte no lo deje a medias. Dentro va la
copia del diario, así que en la unidad no se crea `XFDEFRAG.JNL`. Si Windows la abre antes que
`recover`, escribe en el registro, y de ese modo se sabe que esa copia ya no vale. El diario del ordenador sí se aplica, si
los registros del último paso siguen como él dice, pero la unidad sigue marcada como sucia, porque la marca puede ser de
algo posterior. La marca de sucio son dos bytes de
un sector, en `$MFT` y en `$MFTMirr`, y no necesita diario. No se escribe si Windows está hibernado (`hibernated`), si el
registro tiene algo pendiente o es de una versión que solo Windows termina (`ntfs_log`), si hay instantáneas
(`snapshots`) o si no es NTFS 3.x (`unsupported`). `copy` no admite NTFS (`ntfs_copy`), porque crear un archivo obliga a
cambiar varios índices en un solo paso.
Consequences: `rust/eq` no lo cubre, porque la v1.3.0 no lo tiene. Lo cubren las pruebas de `ntfs.rs` y
`.github/workflows/ntfs.yml`, donde Windows crea los volúmenes, y `chkdsk` y los SHA-256 deciden si siguen bien. `Vol::owner`
pasa a bloques de 1024 clústeres (`util::Owners`), porque un volumen NTFS tiene más clústeres que uno exFAT del mismo
tamaño. No están probados los archivos comprimidos por el sistema (*CompactOS*) ni los volúmenes con deduplicación. Sus
datos están en flujos normales, que se mueven sin interpretarlos. Como en exFAT, un corte en las primeras o en las últimas
escrituras, con el diario del ordenador perdido, deja la unidad sucia y sin diario, con los archivos intactos. Si el corte
cae entre las dos copias de la marca de sucio, `check` lo avisa como una ejecución interrumpida y `recover` las iguala,
porque ntfs-3g no monta un volumen cuyo `$MFTMirr` es distinto. La unidad sigue sucia.

## ADR-033: `format` también crea NTFS, con código propio
Status: accepted (2026-12-28)
Context: Dioni pidió formatear en NTFS igual que en exFAT (ADR-017). `mkntfs` es GPL, y macOS no incluye ninguna
herramienta que lo haga.
Decision: `format_ntfs.rs` escribe los 27 registros de un volumen vacío (versión 3.1) y las tablas a las que apuntan, según
la documentación pública y lo que deja Windows Server 2025 al formatear. `$UpCase` se obtiene de la tabla de exFAT con 27
diferencias, y una prueba comprueba su suma. El clúster por defecto es de 4 KB, como en Windows, o el menor por encima que
quepa. No se ofrecen los de más de 64 KB, que solo lee Windows. La carpeta raíz da permiso total a todos, porque la
unidad se usará en varios equipos. La zona de arranque se escribe al final, como en los demás, y su copia va en el último
sector. `$MFT` empieza con 256 registros y tiene detrás el espacio libre donde crecer. Si la unidad ya era NTFS, antes de
nada se borra el primer registro de su `$MFT` y el de su copia: esa tabla puede estar lejos de lo que se escribe, y un
corte dejaría a la vista los archivos antiguos con parte de sus datos sobrescrita. El arranque antiguo pasa a apuntar a
una tabla sin archivos, en una zona que el formato no escribe, para que el sistema siga viendo un NTFS y la unidad no
desaparezca de la lista tras un corte.
Consequences: `chkdsk` revisa en la CI un volumen de cada tamaño de clúster, recién formateado y con archivos.

## ADR-034: Windows, con el volumen bloqueado y un solo `.exe`
Status: accepted (2026-12-28)
Context: Dioni pidió que la app funcione también en Windows, en un único archivo portable que lo contenga todo. Windows no
desmonta una unidad como Linux o macOS, y escribir en un volumen exige permiso de administrador y tenerlo bloqueado
(https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-writefile).
Decision: `plat/windows.rs` abre el volumen (`\\.\E:` o `\\?\Volume{guid}`) y lo bloquea con `FSCTL_LOCK_VOLUME`, que falla si
hay archivos abiertos
(https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-fsctl_lock_volume). Se intenta durante 5 segundos y
nunca se fuerza, porque desmontar una unidad en uso puede hacer perder datos a otros programas. El volumen se desmonta al
final, con `FSCTL_DISMOUNT_VOLUME`, y no antes: en un volumen FAT o exFAT ya desmontado, `FlushFileBuffers` falla con el error
21 (comprobado en la CI), y sin esa barrera no hay *commit* seguro. Al soltarlo, Windows lo vuelve a leer. La lectura y la
escritura son sin caché y alineadas al sector. Las imágenes se abren con caché, y solo la comprobación de lo copiado las lee
sin ella (`plat_open_media`), para que lea del disco. No se admiten los volúmenes de BitLocker (`encrypted`), y la unidad de Windows
no sale en la lista.
La app se ejecuta sin permiso de administrador. Para abrir una unidad, se lanza a sí misma con `runas` y el argumento
`--open-volume`. Esa copia solo abre y bloquea el volumen, y entrega el identificador a la primera con `DuplicateHandle`. A
partir de ahí, todo es como en Linux y en macOS (`--fd`). Se descartó ejecutar la app entera como administrador, porque
bastaría un fallo en cualquier parte de la ventana para tener ese permiso, y un servicio, porque habría que instalarlo. La
app no abre la unidad desde la que se ejecuta (`app_on_drive`), que estaría siempre en uso. Las bibliotecas de Windows se
cargan solo de `System32` (`_load_config_used`), porque el `.exe` se ejecuta desde Descargas, donde otra persona podría haber
dejado una con el mismo nombre. Al cerrar la sesión (`WM_ENDSESSION`), se detiene el trabajo y se suelta la unidad, como en
macOS. Un volumen que Windows no reconoce sale en la lista como «RAW» si su partición es de las que Windows formatea, para
poder repetir un formateo interrumpido.
El `.exe` se compila con MinGW-w64 (`x86_64-pc-windows-gnu`), que es libre y enlaza dentro su biblioteca de C, de modo que no
hay que instalar nada antes. Se descartó el compilador de Microsoft, porque la suya no es software libre y la lista de
archivos que permite redistribuir no nombra la versión que se enlaza (Dioni, 2026-12-29). La ventana se dibuja por software, como en Linux (ADR-027).
Consequences: Windows monta un volumen en cuanto alguien lo usa, por lo que una unidad que se tiene que reparar no se puede
dejar sin montar, a diferencia de los otros sistemas. Tras un corte Windows puede escribir en ella antes de repararla, y
`recover` ya tiene en cuenta ese caso. El `.exe` no está firmado y SmartScreen muestra un aviso. Solo hay versión
para x86_64. Lo cubren `tests/windows.py`, con volúmenes montados de los tres sistemas de archivos y `chkdsk`, y
`gui/tests/window.ps1`, que maneja la app real. En la CI el usuario ya es administrador, de modo que la ventana de permiso no
se prueba allí. Tampoco están probadas las unidades físicas ni los discos con sectores de 4 KB.
