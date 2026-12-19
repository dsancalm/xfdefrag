# Mapa del paso a Rust (v1.4)

Objetivo: el motor de XFDefrag (`src/`, C) en Rust (`rust/engine`), dentro de
la app, sin CLI publicado, igual que la v1.3.0 según `rust/eq` (ADR-004).
Decisiones: `DECISIONS.md` (ADR-001…017). Términos: `GLOSSARY.md`. Reglas:
`RULES.md`. Estado al día para una sesión nueva: `HANDOFF.md`.

## Unidades

Una sesión reserva una unidad (`claimed by <quién> <fecha hora>`) antes de
empezar y la marca `done` con su resultado de gate y de `rust/eq`. Rutas por
unidad para no pisarse.

| Ola | Unidad | C | Rust | Estado |
| ---: | --- | --- | --- | --- |
| 0 | U0 Cimientos: espacio de trabajo, `util`, `out` (mensajes y eventos), todos los tipos y firmas públicas, E/S de imágenes en `disk`, `xfdefrag-json`, banco `rust/eq` | util.c, json.c, xfdefrag.h, disk.c (E/S) | `rust/Cargo.toml`, `rust/engine/src/{lib,util,out,disk}.rs`, firmas en el resto, `rust/xfdefrag-json/`, `rust/eq/` | done 2026-12-18 |
| 1 | U1 Plataformas, particiones, medio, `list`, argumentos | platform_linux.c, platform_macos.c, disk.c (particiones, medio), args.c | `rust/engine/src/{plat/,args.rs}`, partes marcadas de `disk.rs` | done 2026-12-18: gate en verde (fmt, clippy Linux y los dos macOS, check macOS, test); `resolve_targets` igual al C en 44 casos reales (Linux) |
| 1 | U2 Volumen: árbol, FAT, exFAT | vol.c, fat.c, exfat.c | `rust/engine/src/{vol,fat,exfat}.rs` | done 2026-12-18: gate en verde (fmt, clippy `-D warnings`, `cargo test`, check de los dos macOS); 12 imágenes de mkimg.py iguales a fsinspect y al C (ver «Pruebas de cada unidad») |
| 1 | U3 Diario | journal.c | `rust/engine/src/journal.rs` | done 2026-12-18: gate en verde (fmt, clippy -D warnings, check macOS arm64/x86_64, test); 278 casos de corte de la v1.3: decide como su `check` y `recover`, y reescribe sus 280 diarios byte a byte |
| 1 | U4 Comandos y eventos de informe | main.c (modo `--json`), report.c (eventos) | `rust/engine/src/{commands,report}.rs` | done 2026-12-18: gate en verde (fmt, clippy `-D warnings`, test, check macOS ×2); `rust/eq` pendiente de U7 |
| 2 | U5 Desfragmentar | defrag.c | `rust/engine/src/defrag.rs` | done 2026-12-18: gate en verde (fmt, clippy, check macOS ×2, test); planificador igual al C en 3000 volúmenes (ver «Pruebas de cada unidad») |
| 2 | U6 Copiar | copy.c | `rust/engine/src/copy.rs` | done 2026-12-18: fmt, clippy `-D warnings`, `cargo test` (13 pruebas de copy, 1 `#[ignore]` hasta U2) y `cargo check` macOS arm64/x86_64 en verde; `rust/eq` pendiente de U7 |
| 3 | U7 Integración y `rust/eq` al 100 % | — | todo `rust/` | done 2026-12-19: gate en verde (fmt, clippy 1.100 `-D warnings`, check macOS ×2, test); `eq.py` 299/299 y `eq_more.py` 4233/4233 iguales, sin ningún cambio en el motor (ver «Resultado de U7») |
| 4 | U8 App: motor dentro de Tauri, sin sidecar ni pkexec | — | `gui/src-tauri/` | done (v1.4.0-rc.1) |
| 4 | U9 CI, release y pruebas de extremo a extremo | — | `.github/workflows/`, `tests/` | done (v1.4.0-rc.1) |
| 4 | U10 Corte: quitar C, documentación | — | `src/`, `Makefile`, `README.md`, `CONTRIBUTING.md`, `docs/` | done (v1.4.0-rc.1) |
| — | U11 Web: CLI obsoleto con enlaces a v1.3.0 | — | `web/`, `.github/pages/` | done (v1.4.0-rc.1) |

## Pruebas de cada unidad

Las que llevan `#[ignore]` dicen en el motivo qué necesitan
(`cargo test -p xfdefrag-engine NOMBRE -- --ignored`).

- U2: `vol::image_tests`: las imágenes de `mkimg.py` (FAT32 y exFAT desde la
  v1.5; clústeres de 512 B a 32 KiB, casi llenas, nombres largos y con
  acentos, FAT32 con una sola FAT activa) dan el mismo árbol que
  `tests/fsinspect.py`, el mismo modelo que el C de la v1.3 (con un arnés) y
  la misma imagen byte a byte tras marcar sucia, mover un archivo y marcar
  limpia; con daños (cadena a un clúster libre, sucia sin `--force`, suma
  del arranque y de la tabla up-case) dicen lo mismo que el C. Diferencia
  conocida: el aviso de FSInfo dice siempre «Input/output error»
  (`disk_read_quiet` no devuelve `errno`).
- U3: `journal` decide como `check` y `recover` de la v1.3 en sus 278 casos
  de corte y reescribe sus 280 diarios byte a byte (`XFD_U3_CASES`).
- U4: `commands`: `check --map` y `defrag -n -c` con los valores del C.
- U5: `engine/testdata/defrag_plan.c` saca del C de la v1.3.0 los valores
  esperados (`defrag_plan.txt`) para 3000 volúmenes aleatorios en memoria:
  `planning_functions_choose_as_the_c` y
  `dry_runs_leave_every_file_where_the_c_does`.
- U6: entradas FAT/exFAT, alias 8.3, `dos_stamp` y la elección de clústeres
  (`best_fit`, `journal_space`, `free_near`), comparados byte a byte con el C
  de la v1.3.0 (un programa C que incluye `copy.c`). `dos_stamp` usa
  `libc::localtime_r`/`libc::time` con `unsafe` en `copy.rs` (no en `plat`):
  ver ADR-011.

## Resultado de U7

`rust/eq/eq_more.py` (nuevo; ver `rust/eq/README.md`) contra el C de la
v1.3.0 (240a191, `ref.sh`), con `xfdefrag-json` de depuración, todos iguales
(código, eventos e imagen tras cada paso): jnl 2043, copy 657, damage 571,
hooks 254, part 216, opts 205, rand 139 (`--random 1`), stop 80, dirty 39,
fd 26, list 3; en total 4233, en ~11,5 min con 4 núcleos y las imágenes ya
hechas (generarlas: ~10 min más, ~5 GB). `eq.py` completo: 299/299 en 5,5
min. Ninguna diferencia fue del motor; las tres que salieron eran del banco
(parar con la entrada cerrada compite con el hilo que la lee, también en C;
leer la salida mientras se llena mueve el punto de parada; `list` ve los
loop de otros casos en paralelo) y están corregidas o fuera (README).
Pruebas `#[ignore]`: quitado en `dry_runs_leave_every_file_where_the_c_does`
(defrag) y `growing_an_exfat_folder_rewrites_only_its_size_and_clusters`
(copy); las de `commands` (python3, mkfs.vfat, mtools) y `vol` (git, cc…: el
C sale ahora de `git archive` de la v1.3.0) siguen ignoradas con el motivo al
día y pasan; `journal` necesita `XFD_U3_CASES` y `util` un archivo del C.

No cubierto: un volumen montado (el contenedor no tiene `vfat`), «stop» a
mitad de una desfragmentación (sin punto determinista con el reloj parado),
`defrag`/`copy` con la entrada cerrada desde el principio (no determinista
en la v1.3), macOS, dispositivos USB reales, una carpeta exFAT llena (256
MiB), y las carpetas exFAT que se mueven o enlazan al crecer
(`case_copy_dir_crash` de `tests/run_tests.py`; solo crecer en su sitio).

## Fuera de alcance

Salida de texto, mapa de terminal, modo interactivo, pkexec, desmontar/montar
desde el motor (ADR-003). FAT12/16, que desde la v1.5 se rechazan (ADR-016).

## Preguntas abiertas

Ninguna (Dioni delegó las decisiones el 18 dic 2026).
