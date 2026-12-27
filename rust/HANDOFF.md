# Estado del paso a Rust (para una sesión nueva)

El estado de cada unidad está en `MAP.md` y los nombres, en `GLOSSARY.md`. Las decisiones están en
`DECISIONS.md` y tienen prioridad sobre los demás documentos.

## Estado

- `rust/` es un workspace con dos crates: `engine` (`xfdefrag-engine`, lib `xfdefrag_engine`, con la versión de
  la app) y `xfdefrag-json` (binario de pruebas, ADR-007). Las dependencias del motor son `libc`, `serde_json`
  con `preserve_order` y, en macOS, `core-foundation-sys`.
- El motor está completo (sin `todo!`) y da el mismo resultado que la v1.3.0 en `rust/eq/eq.py` (299 casos) y
  `rust/eq/eq_more.py` (U7, ~4200 casos). Un pánico dentro de `run` acaba con código 1 y sin `done`, igual que
  un CLI que muere.

## Compilar y probar

El motor se comprueba mediante los siguientes comandos:

```sh
cd rust
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --all-targets --target aarch64-apple-darwin
cargo check --all-targets --target x86_64-apple-darwin
```

El uso del banco se explica en `rust/eq/README.md` (`REF=$(rust/eq/ref.sh)`, después
`rust/eq/eq.py "$REF" rust/target/debug/xfdefrag-json [--quick] [--only X]`, y `rust/eq/eq_more.py` igual, con
`--family`). Al acabar se debe borrar `$EQ_DIR/work` y, si ya no es necesaria, `cache/` (~280 MB con `eq.py`,
~5 GB con `eq_more.py`).

## Cómo está organizado

- `run` ejecuta el motor en un hilo propio (pila de 16 MiB), con su `out::Run` en un `thread_local`. Cada evento y
  cada línea de log se envían por un canal al hilo que llamó, que llama a `sink`/`log` y devuelve un acuse. Así, la
  entrega es síncrona como el `fflush` de C, y un `_exit(99)` del corte simulado no pierde nada. Fuera del hilo del
  motor no hay `Run`, por lo que no se debe llamar a `out::*` desde otro hilo (las pruebas usan `Run::default()` +
  `out::install`).
- `--json` está siempre activo (ADR-003). La opción se acepta y no tiene efecto. `usage()` (`-h`) sale con 0 y sin
  eventos salvo `done`, como C con `--json`.
- `getopt_long` imita a glibc. Permuta con `-` inicial (RETURN_IN_ORDER), `--` termina las opciones y lo que sigue
  se ignora, se admiten los prefijos únicos y uno ambiguo es un error. Las `--pkexec-*` siguen en la tabla, para que
  los prefijos se resuelvan igual, pero devuelven «invalid option» porque pkexec no se porta.
- Los mensajes se escriben con `msg!`/`vmsg!`/`warnmsg!`/`errmsg!` y `format!`. El texto debe ser el de C, con sus
  `\n` finales. `errcode("x")` se llama antes del error, como en C.
- Los eventos se crean con `out::Event::new("nombre").str(..).u64(..).emit()`, con las claves en el orden de C.
  `num` redondea a 3 decimales como `%.3f`.

## Aspectos a tener en cuenta

- `Disk::fd` es `Option<File>`. Un volumen montado que se abre para escribir da siempre `errcode "mounted"` (el
  motor nunca desmonta, ADR-003). Para E/S directa se debe usar `util::AlignedBuf`, no `Vec<u8>`.
- `util::strerror` es el texto de `std::io::Error` sin « (os error N)». Coincide con el de `strerror` de glibc (std
  usa `__xpg_strerror_r`).
- `util::utf16_to_utf8` conserva los NUL como el C con su tamaño. Para usarlo como cadena C se dispone de
  `util::until_nul`. Los nombres FAT cortos pasan por esta función, así que `Node::name` siempre es UTF-8 válido.
- `out::json_text` cambia cada byte inválido por U+FFFD (como json.c), no cada secuencia como `from_utf8_lossy`.
- Los ganchos de prueba (`XFDEFRAG_CRASH_AFTER`, `_FAIL_READ_AT`…, ADR-008) se leen en `disk_open` (`test_hooks`). Las
  pruebas no cambian el entorno del proceso, porque otras abren discos a la vez, sino que pasan el suyo a
  `test_hooks`.
- La prueba `a_panic_is_a_dead_cli_without_done` de `lib.rs` provoca el pánico con `args::PANIC_FOR_TEST` (solo en
  pruebas, en `resolve_targets`).
- `walk_chain` recibe el índice del nodo, no `&mut Node`, y `dir_patch` recibe un cierre `FnMut(&Vol, &mut [u8])`. Las
  funciones `journal_*` reciben `&mut Vol` (el diario vive en `Vol::j`, sin punteros a `Vol`/`Disk`) y
  `journal_start` crea `Vol::j`. `defrag_run` deja sus totales en `Vol::stats` (quien llama pone
  `Some(DfStats::default())` y lo recoge).
- `plat/macos.rs` se ejecuta en la integración continua de macOS (`cargo test` y `run_tests.py --short`). Las
  constantes DKIOC* no se comprueban en ningún sitio, ya que un error de ioctl se ignora.
- Los mensajes en inglés del motor, que la app muestra en Detalles, indican qué hacer en la app ('Repair now', 'Also
  gather the free space'…) y no en el CLI de la v1.3 (v1.6.1). El banco convierte los textos antiguos de la referencia
  con `NO_CLI_TEXTS` (`rust/eq/eq.py`). Si cambia un texto, también se debe añadir ahí. Los de uso de argumentos
  (`--yes`, `--fd`…) siguen nombrando los del motor.
- `rust/eq` fija `/dev/urandom` con `unshare -m` (root). Si la integración continua no tiene ese permiso, los casos con
  imagen distinta se comparan con `fsinspect` (`ok~`).
- `format` (v1.6, ADR-017) no existe en la v1.3.0, por lo que `rust/eq` no lo compara. Lo prueban `format.rs` (el propio
  motor lee lo que escribió) y `case_format*` de `tests/run_tests.py` (fsck y montaje del sistema). Sus sectores 0 a 11
  se escriben los últimos, tras una barrera, y ninguna otra escritura los modifica. Si se escribiera antes uno de ellos,
  la suma de control de un exFAT anterior cortado a mitad dejaría de coincidir y la unidad desaparecería de la lista
  (blkid no la ve).
- El banco ignora el campo `version` del evento `version`, porque el motor indica la suya y la referencia, 1.3.0.
