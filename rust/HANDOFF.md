# Estado del paso a Rust (para una sesión nueva)

Al día tras U0 (2026-12-18). Qué falta por unidad: `MAP.md`, «Resultado de U0».
Decisiones: `DECISIONS.md` (mandan). Nombres: `GLOSSARY.md`.

## Estado

- `rust/` es un workspace: `engine` (crate `xfdefrag-engine`, lib
  `xfdefrag_engine`, 1.4.0-rc.1) y `xfdefrag-json` (binario de pruebas,
  ADR-007). Dependencias: `libc`, `serde_json` con `preserve_order`.
- Hecho y probado: `util`, `out`, `disk`, la parte de `plat` que usa `disk`,
  `vol_probe*`/`vol_close`, `commands::main_cmd`, `lib::run`,
  `xfdefrag-json`, el banco `rust/eq`.
- El resto: firmas definitivas con `todo!("Un")`. Cualquier orden que llegue
  a un `todo!` acaba en pánico → código 1 sin `done` (un CLI muerto).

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
`rust/eq/eq.py "$REF" rust/target/debug/xfdefrag-json [--quick] [--only X]`).
Borra `$EQ_DIR/work` y, si sobra, `cache/` (~280 MB) al acabar.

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
  `check` (llega a `resolve_targets`, `todo!("U1")`): cuando U1 lo
  implemente, que la prueba use otra orden aún sin portar o un gancho.
- `walk_chain` recibe el índice del nodo, no `&mut Node`; `dir_patch` recibe
  un cierre `FnMut(&Vol, &mut [u8])`. `journal_*` reciben `&mut Vol` (el
  diario vive en `Vol::j`, sin punteros a `Vol`/`Disk`); `journal_start`
  crea `Vol::j`. `defrag_run` deja sus totales en `Vol::stats` (quien llama
  pone `Some(DfStats::default())` y lo recoge).
- `plat/macos.rs` compila pero no se ha ejecutado en un Mac. Pendiente de
  U1: `image_mountpoint` (hdiutil) y `plat_media` (IOKit), y comprobar las
  constantes DKIOC*.
- `rust/eq` fija `/dev/urandom` con `unshare -m` (root). En una CI sin ese
  permiso los casos con imagen distinta se comparan con `fsinspect` (`ok~`).
- El campo `version` del evento `version` se ignora en el banco: el motor
  dice 1.4.0-rc.1 y la referencia 1.3.0.
