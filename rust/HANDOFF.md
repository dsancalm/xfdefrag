# Estado del paso a Rust (para una sesión nueva)

Al día tras U7 (2026-12-19). Estado por unidad: `MAP.md`.
Decisiones: `DECISIONS.md` (mandan). Nombres: `GLOSSARY.md`.

## Estado

- `rust/` es un workspace: `engine` (crate `xfdefrag-engine`, lib
  `xfdefrag_engine`, con la versión de la app) y `xfdefrag-json` (binario de
  pruebas, ADR-007). Dependencias: `libc`, `serde_json` con `preserve_order`.
- El motor está entero (sin `todo!`): igual que la v1.3.0 en `rust/eq/eq.py`
  (299 casos) y `rust/eq/eq_more.py` (U7, ~4200 casos). Un pánico dentro de
  `run` acaba en código 1 sin `done` (un CLI muerto).

## Compilar y probar

```sh
cd rust
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo check --all-targets --target aarch64-apple-darwin
cargo check --all-targets --target x86_64-apple-darwin
```

Banco: `rust/eq/README.md` (`REF=$(rust/eq/ref.sh)`, luego
`rust/eq/eq.py "$REF" rust/target/debug/xfdefrag-json [--quick] [--only X]`, y
`rust/eq/eq_more.py` igual, con `--family`). Borra `$EQ_DIR/work` y, si
sobra, `cache/` (~280 MB con `eq.py`, ~5 GB con `eq_more.py`) al acabar.

## Cómo está montado

- `run` lanza el motor en un hilo propio (pila de 16 MiB) con su `out::Run`
  en un `thread_local`; cada evento y cada línea de log viajan por un canal
  al hilo que llamó, que llama a `sink`/`log` y devuelve un acuse. Así la
  entrega es síncrona como el `fflush` de C y un `_exit(99)` del corte
  simulado no pierde nada. Fuera del hilo del motor no hay `Run`: no llaméis
  a `out::*` desde otro hilo (las pruebas usan `Run::new` + `out::install`).
- `--json` está siempre activo (ADR-003); la opción se acepta y no hace nada.
  `usage()` (`-h`) sale 0 sin eventos salvo `done`, como C con `--json`.
- `getopt_long` imita a glibc: permuta con `-` inicial (RETURN_IN_ORDER),
  `--` corta y lo de detrás se ignora, prefijos únicos, ambiguo = error. Las
  `--pkexec-*` siguen en la tabla (para que los prefijos resuelvan igual) pero
  dan «invalid option», porque pkexec no se porta.
- Mensajes: `msg!`/`vmsg!`/`warnmsg!`/`errmsg!` con `format!`; el texto debe
  ser el de C con sus `\n` finales. `errcode("x")` antes del error, como en C.
- Eventos: `out::Event::new("nombre").str(..).u64(..).emit()`, claves en el
  orden de C; `num` redondea a 3 decimales como `%.3f`.

## Trampas

- Disco: `Disk::fd` es `Option<File>`. Sin `allow_unmount`: un volumen
  montado abierto para escribir da siempre `errcode "mounted"` (el motor
  nunca desmonta, ADR-003). No existen `was_mounted`, `mnt_info` ni
  `we_unmounted`. Para E/S directa usad `util::AlignedBuf`, no `Vec<u8>`.
- `util::strerror` es el texto de `std::io::Error` sin « (os error N)»: es
  el mismo de `strerror` de glibc (std usa `__xpg_strerror_r`).
- `util::utf16_to_utf8` conserva los NUL como el C con su tamaño; para
  usarlo como cadena C, `util::until_nul`. Los nombres FAT cortos pasan por
  ahí, así que `Node::name` siempre es UTF-8 válido.
- `out::json_text` cambia cada byte inválido por U+FFFD (como json.c), no
  cada secuencia como `from_utf8_lossy`.
- Ganchos de prueba (`XFDEFRAG_CRASH_AFTER`, `_FAIL_READ_AT`…, ADR-008) se
  leen en `disk_open`. En pruebas, cambiad variables de entorno solo dentro
  del `Mutex` de pruebas de `disk.rs` (o uno propio si no se cruzan).
- `lib.rs` `a_panic_is_a_dead_cli_without_done` provoca el pánico con
  `args::PANIC_FOR_TEST` (solo en pruebas, en `resolve_targets`).
- `walk_chain` recibe el índice del nodo, no `&mut Node`; `dir_patch` recibe
  un cierre `FnMut(&Vol, &mut [u8])`. `journal_*` reciben `&mut Vol` (el
  diario vive en `Vol::j`, sin punteros a `Vol`/`Disk`); `journal_start`
  crea `Vol::j`. `defrag_run` deja sus totales en `Vol::stats` (quien llama
  pone `Some(DfStats::default())` y lo recoge).
- `plat/macos.rs` corre en el CI de macOS desde el PR #35 (`cargo test` y
  `run_tests.py --short`, 39/39 en la primera pasada). Las constantes DKIOC*
  no las comprueba nadie: un error de ioctl se ignora.
- Los mensajes en inglés del motor (que la app enseña en Detalles) dicen qué
  hacer en la app ('Repair now', 'Also gather the free space'…), no en el CLI
  de la v1.3 (v1.6.1). El banco traduce los textos viejos de la referencia con
  `NO_CLI_TEXTS` (`rust/eq/eq.py`): un texto nuevo que cambie va también ahí.
  Los de uso de argumentos (`--yes`, `--fd`…) siguen nombrando los del motor.
- `rust/eq` fija `/dev/urandom` con `unshare -m` (root). En una CI sin ese
  permiso los casos con imagen distinta se comparan con `fsinspect` (`ok~`).
- `format` (v1.6, ADR-017) no existe en la v1.3.0: `rust/eq` no lo compara.
  Lo prueban `format.rs` (el propio motor lee lo que escribió) y `case_format*`
  de `tests/run_tests.py` (fsck y montaje del sistema). Sus sectores 0 a 11
  se escriben los últimos, tras una barrera, y nada más los toca: si se
  escribiera antes uno de ellos, un exFAT viejo cortado a mitad dejaría de
  cuadrar su suma de control y desaparecería de la lista (blkid no lo ve).
- El campo `version` del evento `version` se ignora en el banco: el motor
  dice la suya y la referencia 1.3.0.
