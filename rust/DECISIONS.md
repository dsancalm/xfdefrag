# Decisiones del paso a Rust (v1.4)

Registro de decisiones (ADR) del paso de XFDefrag de C a Rust, con el método de
la skill [rust-anything](https://github.com/erkamyaman/rust-anything) en su modo
«app completa». Numeradas en orden; una decisión que cambia se sustituye con
otra nueva, nunca se renumera. Las tomó Dioni o, por delegación suya
(18 dic 2026: «toma tú todas las decisiones que sigan las buenas prácticas»),
Claude.

## ADR-001: El motor pasa a Rust y la interfaz se queda
Status: accepted (2026-12-18)
Context: La v1.3 es un CLI en C (`src/`, ~11.500 líneas) más una app Tauri 2 +
Svelte que lanza ese CLI con `--json`. Dioni pide «la app entera en Rust» y
quitar el CLI. La parte Tauri ya es Rust; la interfaz Svelte está probada y
sale en la web.
Decision: Todo `src/` pasa a un crate de biblioteca, `rust/engine`
(`xfdefrag-engine`), que la app enlaza directamente. La interfaz (Svelte) no
cambia.
Consequences: Ya no hay programa aparte ni sidecar. Un fallo del motor está en
el mismo proceso que la ventana (ver ADR-006).

## ADR-002: El motor conserva el contrato `--json`
Status: accepted (2026-12-18)
Context: La app habla con el CLI con argumentos y eventos JSON Lines
(`docs/json.md` de la v1.3). La interfaz ya entiende esos eventos.
Decision: La entrada del motor es
`xfdefrag_engine::run(args: &[String], opts: RunOpts, sink: &mut dyn FnMut(serde_json::Value)) -> i32`:
los mismos argumentos que el CLI con `--json` (sin el nombre del programa), los
mismos eventos (mismos campos y valores) y el mismo código de salida, que
también va en el último evento `done`. La app sigue construyendo los mismos
argumentos y reenvía los eventos a la ventana tal cual.
Consequences: `gui/src` no cambia. El contrato queda escrito en la
documentación del crate (`rust/engine/src/lib.rs`) en lugar de `docs/json.md`.

## ADR-003: Solo se porta el modo `--json`
Status: accepted (2026-12-18)
Context: Sin CLI, nadie usa la salida de texto, el mapa en vivo del terminal,
los colores, el modo interactivo, la ayuda, ni el relanzado con pkexec. La app
ya desmonta y monta (udisks2 en Linux, diskutil en macOS) y abre la unidad
(udisks2 / authopen) antes de llamar al motor con `--fd`.
Decision: Se portan todos los comandos y opciones válidos con `--json`
(`list`, `check`/`analyze`/`status`, `map`, `defrag`/`run`, `copy`, `recover`,
`-n -y -c -f --force --keep-chains --no-verify --overwrite --partition --fd
--version`). No se portan: la salida de texto y el mapa de terminal
(`report.c` salvo los eventos), el modo interactivo y `ask_yes_no`, `usage()`,
`plat_authorize`/`plat_run_as_root`/pkexec y `--pkexec-*`, desmontar y volver a
montar (`plat_unmount`, `plat_remount`, `disk_remount`, `run_cmd`). Con una
unidad montada el motor responde lo mismo que el CLI con `--fd`: error
`mounted`. Los textos para personas que el CLI escribía en la salida de error
con `--json` van a `RunOpts::log` (opcional); no forman parte del contrato.
Consequences: Menos código que mantener. Las pruebas que miraban frases del
texto pasan a mirar eventos y códigos.

## ADR-004: Qué cuenta como igual (equivalencia 1:1)
Status: accepted (2026-12-18)
Context: La v1.3.0 es la referencia. Su salida tiene partes que cambian de una
ejecución a otra: tiempos (`elapsed`, velocidades), cuántos eventos `progress`
salen (dependen del reloj) y el id aleatorio del diario en la unidad.
Decision: Para cada escenario, Rust y C deben dar: el mismo código de salida;
la misma lista de eventos, comparados como objetos JSON, sin los eventos
`progress` y sin los campos de tiempo (`elapsed` y los que el banco declare);
el mismo mensaje (`message`) y código (`code`) en `error` y `warning`; y la
misma imagen byte a byte. Donde el diario en la unidad hace que dos ejecuciones
del mismo binario ya difieran, se compara la disposición y el contenido de los
archivos (`tests/fsinspect.py`) y `fsck`. La salida de error no se compara.
Consequences: Una diferencia es un fallo del port, nunca del caso
(regla de rust-anything). Cambiar un caso necesita a Dioni y un ADR.

## ADR-005: El banco 1:1 es `rust/eq`, no `app record`
Status: accepted (2026-12-18)
Context: Las herramientas `app record`/`front-door`/`wire`/`lift` de
rust-anything dan por hecho que el resultado es un CLI que sustituye al
original. Aquí el producto es una biblioteca dentro de una app gráfica, el
estado que importa es una imagen de disco y `analyze --whole-app` no entra en
el C (ver `research/rust-anything.md`).
Decision: Se sigue el método de la skill (preguntas y ADR, glosario, mapa con
reservas, unidades por olas, traducción fiel primero, revisión por un agente
distinto, `gate`) y el banco de pruebas es `rust/eq/eq.py`: ejecuta el CLI de
C de la v1.3.0 (compilado desde la etiqueta `v1.3.0`) y `xfdefrag-json` (un
binario de pruebas, ver ADR-007) sobre las mismas imágenes y escenarios, y
compara según ADR-004. CI lo ejecuta en Linux.
Consequences: El «gate» de cada unidad es: `cargo fmt --check`,
`cargo clippy -D warnings`, `cargo test`, ningún `todo!`/`unimplemented!`,
ningún `unwrap`/`expect`/`panic!` donde el C devuelve error (si el C lo da por
imposible: `// INFALLIBLE: <por qué>`), cada `unsafe` con `// SAFETY:`, y los
escenarios de `rust/eq` que la tocan, iguales.

## ADR-006: Estado global por ejecución
Status: accepted (2026-12-18)
Context: El C usa globales: `g_stop`, `g_signalled`, `g_writing`,
`g_changed`, `g_abort_msg`, `g_verbose`, `g_quiet`, `g_json`, `g_fd`, el
código de error siguiente y el de ámbito (`errcode`, `errcode_scope`), el
estado del mapa en vivo.
Decision: Pasan a un contexto por ejecución (`out::Run`) guardado en un
`thread_local!` que `run()` pone al empezar y quita al acabar (una ejecución
por hilo). `g_stop` es un `Arc<AtomicBool>` que llega en `RunOpts::stop`: la
app lo activa con «Parar»; `xfdefrag-json` lo activa al leer `stop` o el fin
de la entrada estándar (como `json.c`), y también si no puede escribir un
evento (como `stdout_retry`); la app no cierra la ventana hasta que el motor
acaba. Un pánico dentro de `run()` termina solo el hilo del motor y cuenta
como un CLI que murió: sin `done`, código 1, y la app deja la unidad
desmontada (política de `keep_after` en `gui/src-tauri/src/engine.rs`).
Consequences: Las funciones portadas llaman a `out::msg`, `out::errmsg`,
`out::errcode`… igual que en C, sin pasar un contexto por todas partes.

## ADR-007: Binario de pruebas `xfdefrag-json`, que no se publica
Status: accepted (2026-12-18)
Context: Las pruebas 1:1 y las de extremo a extremo (`tests/run_tests.py`, con
los controladores del sistema en Linux y macOS) necesitan lanzar el motor
desde fuera.
Decision: `rust/xfdefrag-json` es un binario mínimo: lee los argumentos,
llama a `run()` con `--json` implícito, escribe cada evento como una línea en
la salida estándar, los textos en la salida de error, y vigila la entrada
estándar para `stop`. Solo se compila en CI y en local. No va en ningún
paquete.
Consequences: No es un CLI para usuarios: no tiene ayuda ni modo texto.

## ADR-008: Ganchos de prueba por variables de entorno, como en C
Status: accepted (2026-12-18)
Decision: `XFDEFRAG_CRASH_AFTER`, `XFDEFRAG_CRASH_TORN`,
`XFDEFRAG_FAIL_READ_AT`, `XFDEFRAG_FAIL_WRITE_AT`,
`XFDEFRAG_CORRUPT_READBACK`, `XFDEFRAG_MEDIA` y `XFDEFRAG_STATE_DIR` se leen
del entorno igual que en C. El corte simulado termina el proceso con 99
(`std::process::exit`), como `_exit(99)`.
Consequences: Mismo comportamiento que la v1.3 y mismas pruebas. La app nunca
tiene esas variables.

## ADR-009: Formatos en disco y del diario sin cambios
Status: accepted (2026-12-18)
Decision: El diario en el ordenador (ubicación, nombre y formato, incluidas las
carpetas de versiones anteriores) y `XFDEFRAG.JNL` en la unidad son idénticos
a los de la v1.3.0. La v1.4 recupera un corte de la v1.3 y al revés.
Consequences: `journal.rs` es una traducción literal de `journal.c`.

## ADR-010: FAT12 y FAT16 se portan tal cual
Status: accepted (2026-12-18); en la v1.5 la sustituye ADR-016
Context: La v1.5 los quitará (Dioni lo eligió en el hilo de la v1.5).
Decision: Se portan para poder comparar 1:1 con la v1.3, con lo propio de
FAT12/16 (raíz fija, entradas de 12/16 bits, bit de limpio de FAT16) en ramas
`match` o funciones aparte, sin mezclarlo con lo de FAT32/exFAT.
Consequences: La v1.5 podrá quitarlo borrando ramas.

## ADR-011: Plataformas, crates y `unsafe`
Status: accepted (2026-12-18)
Decision: Linux x86_64 y arm64, macOS universal (arm64 + x86_64). Rust estable
(el que use la app). Dependencias: `libc`, `serde`, `serde_json`; en macOS las
de FFI que diga `research/macos-ffi.md`. `unsafe` solo para llamadas al sistema
y FFI, en funciones pequeñas de `plat`/`disk`, cada una con `// SAFETY:`.
Consequences: El código de macOS se comprueba en local con
`cargo check --target aarch64-apple-darwin` y se prueba de verdad en CI.

## ADR-012: Entrega
Status: accepted (2026-12-18)
Decision: Solo se publican `xfdefrag-gui-linux-x86_64.AppImage`,
`xfdefrag-gui-linux-arm64.AppImage` y `xfdefrag-gui-macos-universal.dmg` (los
mismos nombres que ya enlaza la web). Primero `1.4.0-rc.1` como pre-release y,
tras probarla, `1.4.0`. Los binarios del CLI dejan de publicarse; la v1.3.0
queda como la última con CLI.
Consequences: La web enlaza el CLI a la v1.3.0 con enlaces fijos y lo marca
como obsoleto; el README lo dice en un aviso. `docs/json.md` se quita.

## ADR-013: Corte
Status: accepted (2026-12-18)
Decision: El C (`src/`, `Makefile`, `tests/unit`) se quita en el mismo cambio
que mete el motor en la app, cuando `rust/eq` da igual en todo. La etiqueta
`v1.3.0` lo conserva. `tests/run_tests.py` pasa a lanzar `xfdefrag-json` y,
como la app, abre la unidad y le da el descriptor con `--fd`.
Consequences: Un solo PR de corte para la v1.4.0-rc.1.

## ADR-014: El corte simulado sale con `_exit(99)`
Status: accepted (2026-12-18); sustituye la última frase de ADR-008
Context: `std::process::exit` vacía la salida estándar y ejecuta los `atexit`;
el C usa `_exit(99)`, que no hace nada de eso (`research/linux-sys.md`).
Decision: El corte simulado llama a `libc::_exit(99)`.
Consequences: Igual que el C: lo que no se haya escrito ya no sale.

## ADR-015: `plat_open` de macOS sin authopen
Status: accepted (2026-12-18)
Context: En C, `plat_open` de macOS recurre a authopen (`authopen_fd`) si no
puede abrir. La app ya abre la unidad con authopen y pasa `--fd`
(`gui/src-tauri/src/macos.rs`).
Decision: En el motor, `plat_open` de macOS solo hace `open()`; si falla, el
error de permiso de siempre.
Consequences: Sin ventanas de permiso dentro del motor; las da la app.

## ADR-016: Sin FAT12 ni FAT16 desde la v1.5
Status: accepted (2026-12-19); sustituye a ADR-010
Context: Dioni pidió quitarlos en la v1.5 y dejar solo FAT32 y exFAT.
Decision: Un volumen FAT12 o FAT16 se rechaza con el código `old_fat` antes de
leer nada más de él y sin escribir: en `open_volume` (tras elegir partición) y
en `vol_load`. El mensaje dice que la v1.4 todavía los admite. `vol_probe` los
sigue reconociendo y la elección de partición los sigue contando, para no
cambiar qué partición se usa; para eso `Disk` guarda el tipo que encontró
(`fs`), que el C no tenía. Un volumen con forma de FAT32 pero con menos de
65525 clústeres es FAT16 por la regla de Microsoft, pero no es un FAT antiguo:
se rechaza como en la v1.3 (`unsupported`, con su mensaje). Se borra todo lo
demás que solo usaban FAT12/16 (raíz fija, entradas de 12/16 bits, bit de
limpio de FAT16). En Linux la app las muestra en la lista de unidades,
con el aviso de que solo se pueden formatear (udisks2 da el tipo; hasta la v1.6 salían
desactivadas); en macOS DiskArbitration
solo dice «msdos», así que el motivo sale al elegirla (`err.old_fat`).
Consequences: Con FAT32 y exFAT, `rust/eq` debe dar igual que la v1.3.0; con
FAT12/16 cada paso debe ser ese rechazo, sin tocar la imagen. Recuperar un
corte de una v1.4 en FAT12/16 pide la v1.4.

## ADR-017: `format`, un formateador propio (v1.6)
Status: accepted (2026-12-19)
Context: Dioni pidió poder formatear en exFAT y FAT32 eligiendo el clúster de
1 KB a 1024 KB, 64 KB por defecto. FAT32 llega solo a 64 KB (128 sectores) y
necesita al menos 65525 clústeres; exFAT llega a 32 MB.
Decision: El motor tiene un comando nuevo, `format` (`rust/engine/src/format.rs`),
sin mkfs ni newfs: igual en Linux y en macOS y sin paquetes del sistema. Formatea el
volumen que elige `disk_select_partition` (también un FAT12/16: no lo rechaza con
`old_fat`) y no toca la tabla de particiones (tampoco el tipo de la partición MBR).
`format -n` dice en un evento `format_sizes` por sistema qué tamaños caben y cuál
usar por defecto (64 KB o el mayor por debajo que quepa); `format -y --type
exfat|fat32 [--unit BYTES] [--label TEXT]` lo hace. Las opciones nuevas no
vuelven ambiguo ningún prefijo de las de la v1.3. Escribe primero todo lo demás
y, tras una barrera, los sectores 0 a 11 (la región de arranque de exFAT, con su
suma de control; en FAT32, el arranque, FSInfo y su copia): un corte deja la
región de arranque vieja entera, el sistema sigue viendo el volumen viejo, la
unidad sigue en la lista y se puede formatear otra vez (si las tablas nuevas
cuadran con la geometría vieja, `check` la lee como el volumen viejo, vacío y con
su número de serie). Solo un corte dentro de esa última escritura (12 sectores en
una sola petición) puede dejar un exFAT que el sistema no ve; su región de copia
ya es la nueva y `fsck.exfat` la restaura. Es un formateo rápido:
los datos viejos de los clústeres no se borran. El número de serie nuevo nunca es
el viejo (los diarios del ordenador se llaman por él). La tabla up-case es la
recomendada por Microsoft, sacada de un volumen de mkfs.exfat.
Consequences: Es lo único del motor sin equivalente en la v1.3.0, así que
`rust/eq` no lo cubre; lo cubren las pruebas de `format.rs` y `case_format` /
`case_format_cut` de `tests/run_tests.py` (fsck y montaje del sistema, en Linux y
macOS). La palabra `format` como primer argumento ya no es un archivo a
desfragmentar.

## ADR-018: el que llama elige el hueco de una copia (v1.6.3)
Status: accepted (2026-12-21)
Context: Dioni pidió elegir con el ratón a qué hueco va un archivo al copiarlo en una
pieza y, si no se elige, que vaya al más pequeño donde quepa y más cerca del principio.
El motor ya hacía lo segundo, pero la app marcaba en el mapa el hueco más grande.
Decision: Dos opciones nuevas. `check --gaps` manda un evento `gaps` con todos los
huecos, y `copy --start CLUSTER` pone el archivo a partir de ese clúster, o falla con
`gap_taken` sin escribir nada. Son opciones y no un cambio de `check` ni de `copy` para
que la equivalencia con la v1.3.0 (ADR-004) no cambie. Mientras el diario y la carpeta de
destino buscan su sitio, el del archivo cuenta como ocupado solo en `Vol::busy` (memoria),
así que ningún camino de asignación necesita saber de él. La app pasa siempre `--start`:
lo que enseña el mapa es lo que se hace, también cuando el diario parte un hueco y el
motor habría elegido otro. El archivo empieza donde empieza el hueco, para no partir en
dos el espacio que sobra.
Consequences: `rust/eq` no cubre `--start`; lo cubre `case_copy_start` de
`tests/run_tests.py`, con un corte en cada escritura.

## ADR-019: La cola de copia vive en la app (v1.6.4)
Status: accepted (2026-12-21)
Context: Dioni pidió copiar varios archivos de una vez, cada uno en una pieza,
como una cola. El motor copia uno por ejecución: abre la unidad, escribe el
diario, copia, confirma y vuelve a leer el volumen.
Decision: La app lanza una ejecución de `copy` por archivo, una detrás de otra
(`copy` en `gui/src/lib/app.svelte.ts`), y el motor no cambia. Ordena la cola de
mayor a menor (`gui/src/lib/queue.ts`): cada archivo va al hueco más pequeño
donde cabe, y en ese orden los pequeños no gastan los huecos que necesitan los
grandes. Antes de empezar calcula con el evento `gaps` dónde iría cada uno; si
alguno no cabe, es demasiado grande para FAT32 o se llama igual que otro, no deja
empezar. Cada copia lleva el `--start` previsto (ADR-018): sin él, el diario parte
un hueco antes de que el motor elija y el último de una cola justa puede no caber.
Si una carpeta que creció ocupó ese sitio (`gap_taken`, sin escribir nada), repite
ese archivo sin `--start`. Un error que solo es de un archivo (ya existe, no se
puede leer…) salta ese y sigue; uno de la unidad para la cola. Lo no copiado se
queda en ella.
Consequences: Un corte o una parada afecta como mucho al archivo en curso, con
las mismas garantías y pruebas que una copia suelta, y `rust/eq` no cambia. A
cambio, la unidad se lee dos veces por archivo: con muchos archivos pequeños en una
unidad grande se nota. El cálculo previo no cuenta el clúster que puede tomar una
carpeta al crecer: si por eso un archivo ya no cabe, falla con `no_space` y la
cola sigue.

## ADR-020: El mapa de la app se anima, y el movimiento explica algo (v1.6.5)
Status: accepted (2026-12-21)
Context: Dioni pidió una interfaz más premium, con más movimiento y más actual. La
ventana puede pasar horas abierta junto al motor, y WebKitGTK dibuja sin tarjeta
gráfica en muchos equipos: una animación continua le quita procesador al trabajo.
Decision: Cada animación enseña un cambio: las celdas pasan de una clase a otra, el
mapa de una pantalla empieza donde acabó el de la anterior, las cifras del resultado
van de antes a ahora. `MapView` (`gui/src/lib/map.ts`) dibuja solo las celdas que se
mueven, a unos 16 cuadros por segundo mientras cambian pocas, y no pide ninguno en
reposo. Las curvas y duraciones del CSS están en `gui/src/app.css`; las del lienzo y las
transiciones de Svelte, en `map.ts` y `motion.ts`. Sin bibliotecas nuevas. Con
«reducir movimiento» en el sistema, todo aparece de golpe.
Consequences: Medido al desfragmentar, a doble resolución y sin tarjeta gráfica, el
proceso web usa el 33 % de un núcleo; antes, el 14 %. `gui/src/lib/map.test.ts` falla
si el mapa en reposo pide cuadros o si dibuja celdas que no cambian.

## ADR-021: El mapa en vivo enseña cada clúster según el trabajo en curso (v1.6.6)
Status: accepted (2026-12-22)
Context: Al desfragmentar, el mapa no seguía al trabajo. Lo ya escrito en su sitio
volvía a «en piezas» hasta acabar el archivo, y entonces todo pasaba a «en uso» de
golpe, también donde no se estaba escribiendo. Los destinos reservados y sin escribir
salían como «del sistema», y lo leído y lo escrito quedaba marcado hasta el final del
paso.
Decision: En los eventos `progress`, un clúster del archivo en curso que ya está en su
sitio cuenta como «en uso» aunque el archivo siga en piezas; el destino de un paso es
«libre» hasta que se escribe; y solo se marca lo leído y escrito desde el evento
anterior. La relectura de comprobación también se marca como lectura (si coincide con
una escritura en el mismo evento, gana la escritura). El motor sabe el sitio por
`Live::target` y `Live::step` (`rust/engine/src/report.rs`), que solo usa el mapa: no
cambian el planificador, el diario ni lo que se escribe. En la app, mientras se trabaja
las celdas cambian a la vez, sin el barrido del ADR-020. El mapa se dibuja entre copia y
copia, así que mira cada pieza de una vez y no clúster a clúster: con un archivo de 1 TB,
de lo contrario, dibujar tardaba más que copiar.
Consequences: Una pieza que se queda donde está pasa a «en uso» al empezar su archivo,
sin que se escriba en ella. Si se para a medias, el mapa final vuelve a enseñar en
piezas el archivo sin acabar; igual si el motor lo deja por falta de sitio. `check --map` y el evento `map` no cambian, y `rust/eq`
tampoco (no compara `progress`).

## ADR-022: La copia también dibuja el mapa, y las leyes del mapa se prueban (v1.6.7)
Status: accepted (2026-12-22)
Context: Una auditoría encontró que al copiar el mapa no se movía, y que durante la
relectura de la copia el motor no decía nada: con un archivo grande, la app parecía
parada. El fallo del ADR-021 había pasado todas las pruebas porque ninguna miraba `cells`.
Decision: `copy` manda los mismos `progress` con `cells` que `defrag`, y la fase `verify`
mientras relee lo escrito. Dibujar en una unidad enorme cuesta (57 ms con 32 millones de
clústeres), así que el intervalo de 250 ms crece para que no pase de la décima parte del
tiempo. `XFDEFRAG_ALL_PROGRESS=1` quita el intervalo, solo para las pruebas: con él,
`live_map_errors` (`tests/run_tests.py`) comprueba en cada evento que solo cambian las
celdas donde se trabaja, y `gui/src/lib/app.test.ts` pasa el motor de verdad por el estado
de la ventana.
Consequences: Los eventos nuevos son solo de `progress`, que `rust/eq` no compara. Los
archivos que se copian no cambian.

## ADR-023: Un solo trabajo a la vez por unidad o imagen (v1.6.7)
Status: accepted (2026-12-22)
Context: Dos ventanas sobre la misma imagen corrompían archivos: cada una deshacía los
movimientos de la otra. En Linux, `O_EXCL` ya protegía los dispositivos. En macOS nada
impedía que otro programa montara la unidad mientras el motor escribía.
Decision: El motor bloquea la imagen con `flock` (exclusivo si va a escribir, compartido si
solo lee) y responde `busy` si está cogida. En macOS la app abre el dispositivo con
`O_EXLOCK`, también a través de `authopen`; `dkopen` (`IOMediaBSDClient.cpp` de Apple)
rechaza entonces cualquier otra apertura, y con ella el montaje. `gui.yml` lo prueba en un
Mac. Al volver a la lista o cerrar, la app no monta nada mientras haya un trabajo: lo para
y espera. Cmd-Q pregunta como el botón de cerrar; el Dock y el cierre de sesión no se
pueden negar, así que ahí para el trabajo y monta la unidad antes de salir.
Consequences: Un sistema de archivos sin `flock` deja la imagen sin bloquear, como antes.

## ADR-024: Lo escrito sale de la caché de Linux trozo a trozo (v1.6.7)
Status: accepted (2026-12-22)
Context: Linux acepta las escrituras en memoria y las manda a la unidad en el `fsync` del
final del paso. En una memoria USB lenta la app llegaba enseguida al 99 % con una velocidad
que no era la de la unidad, y se quedaba parada; «Detener» esperaba lo mismo.
Decision: Una escritura de 1 MB o más espera con `sync_file_range` a salir de la caché
(`disk.rs`, `WRITE_OUT`). No es una barrera: el orden del diario lo siguen dando los mismos
`fsync`. En macOS el dispositivo en crudo no tiene caché y no hace falta.
Consequences: El porcentaje y la velocidad son los de la unidad. Los bytes escritos y su
orden no cambian, así que `rust/eq` sigue igual.

## ADR-025: El tiempo restante se calcula en la app, contando también los pasos (v1.6.8)
Status: accepted (2026-12-22)
Context: Dioni pidió ver el tiempo restante junto al transcurrido. Dividir los bytes que faltan
entre la velocidad falla mucho: cada paso (un movimiento, un archivo que se marca o se abre)
cuesta lo suyo en escrituras del diario y barreras aunque mueva un solo clúster, el motor deja
los archivos pequeños para el final, y al copiar falta además releer lo escrito.
Decision: `Remaining` (`gui/src/lib/remaining.ts`) lleva el trabajo hecho y el que falta en tres
cuentas, bytes escritos, bytes releídos y pasos, y mide cuánto tarda últimamente cada una. El
motor no sabe el total (lo da el ensayo del plan o la cola entera, ADR-019), así que el cálculo
es de la app; el motor solo añade `bytes_verified` a los `progress`. Mientras una cuenta no se
ha medido se supone por las otras: releer, la mitad que escribir; un paso, como 2 MiB. Lo dicho
baja solo como una cuenta atrás y se corrige si se aparta más de un 10 %, para que no suba y
baje sin parar. Un trozo cuenta como mucho el triple de lo que debía tardar: si no, una pausa de
la unidad de un minuto lo subía a horas. Se enseña redondeado. Sale un guion los tres primeros
segundos, al detener y en la comprobación final, cuya duración no se conoce.
Consequences: Con los eventos de tres desfragmentaciones y cinco copias del motor y tiempos
simulados de disco duro, memoria USB y SSD, el error medio es de un 8 % de la duración total (un
11 % si los tiempos varían mucho). Solo por bytes sería de un 29 %, y de más del 80 % con miles de
archivos pequeños. El peor caso, de un tercio, es una cola que empieza por archivos grandes y
sigue con muchos pequeños en un disco que tarda en abrir cada uno. Al copiar un solo archivo se
pasa hasta que empieza a releerlo si la unidad lee mucho más deprisa de lo que escribe, y si
antes tarda en vaciar su caché se dispara unos segundos. El porcentaje sigue siendo de bytes,
como el texto que lleva al lado. `rust/eq` no compara `progress`.

## ADR-026: La lista de unidades se lee sola cada 3 segundos (v1.6.9)
Status: accepted (2026-12-22)
Context: Al conectar una unidad había que pulsar «Actualizar» para verla, y una ya
desconectada seguía en la lista.
Decision: Mientras la lista está en pantalla, la app la lee al entrar y luego 3 segundos
después de acabar cada lectura, así que una lectura lenta no se junta con la siguiente.
`App.watchDrives` es el único sitio que la pone en marcha, y la pantalla la para al irse:
con una unidad elegida no empieza ninguna lectura. Una lectura no toca lo que se ve hasta tener
respuesta. El aviso de que una unidad no se pudo volver a montar se quita cuando ya está
montada o desconectada, no en la lectura siguiente. Los lectores de pantalla oyen la lista
cada vez que cambia. El botón desaparece; en su sitio, el
icono gira con «Escaneando…» (quieto si el sistema pide menos movimiento), a 8 pasos por
segundo: con un giro continuo la ventana gastaba un 14 % de un núcleo y así un 4 % (medido
con `/proc` bajo Xvfb, sin GPU; leer la lista no llega al 0,5 %). Se descartó escuchar las
señales de udisks2 y de DiskArbitration: serían dos mecanismos, uno por sistema, para ganar menos
de 3 segundos, y leer la lista no toca las unidades.
Consequences: Una unidad tarda hasta 3 segundos en aparecer o en irse. Si udisks2 deja de
responder y vuelve, la lista se recupera sola.

## ADR-027: La ventana pasa de Tauri y Svelte a Rust y Slint (v1.7.0)
Status: accepted (2026-12-23)
Context: La ventana era una página web dentro de WebKit. Desfragmentando en Linux sin tarjeta gráfica
gastaba un 59 % de un núcleo (el motor solo, un 5 %) y 302 MB de memoria, la AppImage ocupaba 82 MB
con WebKitGTK y GTK dentro, y en macOS dependía de la versión de Safari. Para gastar menos, el
ADR-020 y el ADR-026 habían recortado animaciones. Un prototipo en Slint con las mismas pantallas,
en el mismo equipo, gastó un 19 % y 33 MB, y abrió en 0,1 s en vez de 1,1 s.
Decision: La app es un solo crate de Rust, `gui/`, con la ventana en Slint 1.19 (`gui/ui/`) y los
componentes de shadcn-slint. Hace y dice lo mismo que la v1.6.9: `flow.rs` es la traducción de
`app.svelte.ts` y sus pruebas, también las que usan el motor de verdad. `ui/state.slint` es lo único
que comparten las pantallas y Rust. Sin Node, Svelte, Tauri ni WebKit, ni al compilar ni en los
paquetes. Los hace cargo-packager. Los avisos de licencia salen de `gui/third_party.rs`: los de la app,
al compilar, y `THIRD-PARTY-NOTICES.md`, que un test compara; `gui/deny.toml` dice qué licencias valen.
Slint va con su licencia Royalty-free 2.0 (el código de XFDefrag sigue siendo MIT): pide enseñar la
insignia #MadeWithSlint en una página pública o una pantalla «Acerca de» con su logo; va en el README y en
la web, junto a las descargas, y la ventana queda como estaba. Se descartó la GPL-3.0, que obligaría
a repartir la app entera con ella.
Linux dibuja con el procesador (`renderer-software`): con OpenGL, sin tarjeta gráfica, la misma
ventana gastaba 151 MB y dos núcleos y medio. macOS dibuja con Metal, por Skia: allí el pintor por
software repinta la ventana entera en cada cuadro, porque softbuffer dice siempre que el búfer es nuevo
(softbuffer 0.4.8, `src/backends/cg.rs`, `age()` devuelve 0).
Medidas en el mismo Linux sin tarjeta gráfica y sin nada más en marcha, a escala 2 (CPU, en % de un
núcleo; memoria, PSS de todos los procesos), la v1.6.9 y la v1.7.0 gastan: en la lista, 4,8 % y 249 MB
frente a 3,1 % y 28 MB; con el análisis en pantalla y nada en marcha, 2,4 % y 263 MB frente a 0,0 % y
34 MB; desfragmentando con el mismo plan y hasta el mismo punto, 51 % y 279 MB a unos 29 cuadros por
segundo frente a 24 % y 36 MB a unos 62. La ventana tarda en salir 1,3-1,5 s frente a 0,25-0,39 s. Lo
medido entonces en un Mac no vale: tenía «Reducir movimiento» puesto y el mapa no se movía. Medido otra
vez con la v1.7.1 en un Mac de GitHub (Apple Silicon, escala 1, máquina virtual; memoria,
`phys_footprint`), la v1.6.9 y la v1.7.1 gastan: en la lista, 6 % y 90 MB frente a 6-12 % y 54-70 MB;
con el análisis en pantalla y nada en marcha, 0 % y 111 MB frente a 0 % y 83-93 MB; desfragmentando,
24 % y 152 MB frente a 28-35 % y 132-151 MB, con el mapa a la frecuencia de la pantalla.
Consequences: Sustituye la forma de empaquetar del ADR-012 (se mantienen los tres ficheros, sus
nombres y el identificador de la app) y los recortes del ADR-020 (mapa a 16 cuadros por segundo) y
del ADR-026 (icono a 8 pasos por segundo): el mapa va a la frecuencia de la pantalla mientras algo se
mueve y el icono gira seguido. Sigue igual que en reposo no se pide ningún cuadro, que con «reducir
movimiento» todo aparece de golpe y, del ADR-021, que mientras se trabaja cada celda cambia cuando
cambia de verdad. La AppImage baja de 82 a unos 12 MB: solo lleva ocho bibliotecas del sistema, las de
X11 y el teclado que winit abre al arrancar. Deja de hacer falta Safari 16.4 en macOS. En Linux, las
ventanas para elegir archivos ya no las pone GTK desde dentro de la app: las abre
`xdg-desktop-portal` o, si no está, `zenity`. Las pruebas de extremo a extremo manejan la app por
AT-SPI, como un lector de pantalla.

## ADR-028: Parar corta también la primera lectura, si quien llama lo pide (v1.7.1)
Status: accepted (2026-12-25)
Context: El motor solo miraba la parada entre pasos. Al cerrar la app mientras leía la unidad había
que esperar a que la leyera entera: 14,5 s medidos con un disco frenado, minutos con uno grande y
lento. La v1.3.0 hace lo mismo, y `rust/eq` lo compara (`stop`, con la entrada cerrada desde el
principio, y el `plan` que manda `defrag` aunque se pare enseguida).
Decision: `RunOpts::stop_reading`. Con él, la primera lectura del volumen (`open_first` en
`commands.rs`) va en trozos de 1 MiB y mira la parada antes de cada uno; si llega, la ejecución acaba
con 3, sin `info`, sin errores ni avisos y sin mirar el diario, que a medio leer podría parecer roto.
Solo vale mientras no se ha escrito nada: tras un `recover` que cambió algo, en el diario, en la
verificación y en la comprobación final se lee como siempre. Es un campo de `RunOpts` y no un cambio
del motor para que `xfdefrag-json`, que no lo pone, siga igual que la v1.3.0 (ADR-004). La app lo pone
siempre. Una ejecución que acaba con 3 sin `info` no dice nada del volumen, así que la app no cambia
lo que sabía de si se puede montar (`gui/src/engine.rs`).
Consequences: La espera pasa a ser la del trozo en curso y, en FAT32, la de contar los clústeres ya
leídos. Lo prueban `a_stop_ends_the_first_reading_at_once…` y `a_stop_at_any_read_of_a_defragmentation…`
(`vol.rs`), que paran en cada una de las lecturas.

## ADR-029: La app comprueba que la unidad es la que se eligió antes de tocarla (v1.7.1)
Status: accepted (2026-12-25)
Context: El sistema da los nombres de dispositivo (`/dev/sdb1`, `disk4s1`) por orden de conexión: si se
desconecta una unidad y se conecta otra, la segunda puede quedarse con el nombre de la primera. La app
abría lo que hubiera con ese nombre: con el laboratorio, una unidad recién conectada se podía formatear
tras una pregunta que nombraba a la anterior.
Decision: `Identity` (`gui/src/flow.rs`): el tamaño y el número de serie del volumen, que pone quien lo
formatea; sin FAT ni exFAT, el primer sector entero. Se lee del mismo descriptor con el que va a
trabajar el motor (`identity` en `gui/src/system.rs`) cada vez que se abre la unidad. Si no coincide,
la app la suelta sin escribir y lo dice. Tras un formateo que termina bien solo cuenta el tamaño, porque
el número es nuevo. La cola de copia guarda de qué unidad era y se vacía si se abre otra.
Consequences: Una unidad formateada fuera de la app, o cuyo formateo se cortó, tampoco se reconoce si
se vuelve a conectar: hay que volver a la lista y elegirla. Dos copias exactas (clonadas) no se
distinguen. Un formateo ya confirmado no se repite solo si la unidad se
desconecta: hay que volver a confirmarlo.

## ADR-030: «Detener» espera al archivo que se está moviendo (v1.7.2)
Status: accepted (2026-12-26)
Context: Un archivo en una pieza se mueve entero, en un solo paso, para no fragmentarlo nunca, y parar
deshacía el paso en curso. Al agrupar el espacio libre se empieza por los archivos más grandes: Dioni
paró al 4 %, el primero no había terminado y el disco quedó como al principio.
Decision: `RunOpts::stop_after_file`. Con él, `defrag` termina el archivo en curso, no empieza otro y
acaba con 3. Los `progress` llevan desde entonces `stop_bytes` y `stop_steps`, lo que falta hasta ese
momento, y con eso la app calcula el tiempo con el ritmo que ya había medido (ADR-025). Lo enseña en un
aviso rojo, en una cuenta atrás que va con el reloj de la ventana, porque el motor puede callar varios
segundos mientras la unidad escribe. El primer «Detener» es ese; el botón pasa a «Detener ya», que es la
parada de siempre (`stop`). Cerrar la app, marcar archivos y copiar a la unidad siguen parando enseguida.
Lo que falta no se estima: `rehearse` (`defrag.rs`) ejecuta el mismo `place` en una copia del modelo, sin
disco, y cuenta. Contarlo con reglas aparte fallaba con archivos en piezas (decía 115 s y eran 14). Se
descartó dejar el archivo partido donde se parara: un disco sin nada fragmentado acabaría con un archivo
en dos piezas.
Consequences: Detener puede tardar minutos si el archivo es enorme, y se ve cuántos. Un archivo en una
pieza no necesita ensayo: es el paso en curso. En los demás, la copia del modelo ocupa unos 4 bytes por
clúster mientras dura. El ensayo para a los 2.000 pasos o al segundo, porque entretanto no se copia nada:
el resto se calcula en proporción y se repite de vez en cuando, como mucho una décima parte del tiempo.
Es un campo de `RunOpts`, así que `xfdefrag-json` y `rust/eq` siguen igual que la v1.3.0 (ADR-004). Lo
prueba `a_stop_after_the_file_under_way_loses_nothing…` (`vol.rs`), que para en cada una de las lecturas
en exFAT y en FAT32.
