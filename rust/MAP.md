# Mapa del paso a Rust (v1.4)

El objetivo es pasar el motor de XFDefrag (`src/`, C) a Rust (`rust/engine`), incluido en la app y sin CLI
publicado, con el mismo resultado que la v1.3.0 según `rust/eq` (ADR-004). La información se reparte en los
siguientes documentos:

- `DECISIONS.md`: decisiones (ADR).
- `GLOSSARY.md`: términos.
- `RULES.md`: reglas.
- `HANDOFF.md`: estado actual para una sesión nueva.

## Unidades

Cada sesión reserva una unidad (`claimed by <quién> <fecha hora>`) antes de empezar y, al acabar, la marca `done`
con su resultado de gate y de `rust/eq`. Las rutas se separan por unidad para que las sesiones no coincidan en los
mismos archivos.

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
| 4 | U8 App: motor dentro de Tauri, sin sidecar ni pkexec | — | `gui/src-tauri/` (desde la v1.7, `gui/src/`: ADR-027) | done (v1.4.0-rc.1) |
| 4 | U9 CI, release y pruebas de extremo a extremo | — | `.github/workflows/`, `tests/` | done (v1.4.0-rc.1) |
| 4 | U10 Corte: quitar C, documentación | — | `src/`, `Makefile`, `README.md`, `CONTRIBUTING.md`, `docs/` | done (v1.4.0-rc.1) |
| — | U11 Web: CLI obsoleto con enlaces a v1.3.0 | — | `web/`, `.github/pages/` | done (v1.4.0-rc.1) |

## Pruebas de cada unidad

Las pruebas marcadas con `#[ignore]` indican en el motivo qué necesitan (`cargo test -p xfdefrag-engine NOMBRE --
--ignored`).

- **U2**: `vol::image_tests` usa las imágenes de `mkimg.py` (FAT32 y exFAT desde la v1.5; clústeres de 512 B a 32
  KiB, casi llenas, nombres largos y con acentos, FAT32 con una sola FAT activa). Se obtiene el mismo árbol que con
  `tests/fsinspect.py`, el mismo modelo que con el C de la v1.3 (con un arnés) y la misma imagen byte a byte tras
  marcarla sucia, mover un archivo y marcarla limpia. Con daños (cadena a un clúster libre, sucia sin `--force`,
  suma del arranque y de la tabla up-case) los mensajes son los mismos que en C.
- **U3**: `journal` decide como `check` y `recover` de la v1.3 en sus 278 casos de corte y reescribe sus 280 diarios
  byte a byte (`XFD_U3_CASES`).
- **U4**: `commands` prueba `check --map` y `defrag -n -c` con los valores del C.
- **U5**: `engine/testdata/defrag_plan.c` obtiene del C de la v1.3.0 los valores esperados (`defrag_plan.txt`) para
  3000 volúmenes aleatorios en memoria. Los usan `planning_functions_choose_as_the_c` y
  `dry_runs_leave_every_file_where_the_c_does`.
- **U6**: las entradas FAT/exFAT, los alias 8.3, `dos_stamp` y la elección de clústeres (`best_fit`,
  `journal_space`, `free_near`) se comparan byte a byte con el C de la v1.3.0 (un programa C que incluye `copy.c`).
  `dos_stamp` usa `libc::localtime_r` con `unsafe` en `copy.rs` y no en `plat` (ver ADR-011).

## Resultado de U7

Se comparó `rust/eq/eq_more.py` (nuevo; ver `rust/eq/README.md`) con el C de la v1.3.0 (240a191, `ref.sh`), usando
`xfdefrag-json` de depuración. Todos los casos dieron el mismo código, los mismos eventos y la misma imagen tras cada
paso: jnl 2043, copy 657, damage 571, hooks 254, part 216, opts 205, rand 139 (`--random 1`), stop 80, dirty 39, fd 26
y list 3. En total son 4233 casos, en ~11,5 min con 4 núcleos y las imágenes ya generadas (generarlas necesita ~10 min
más y ~5 GB). `eq.py` completo dio 299/299 en 5,5 min.

Ninguna diferencia fue del motor. Las tres que aparecieron eran del banco y están corregidas o excluidas (README):

- Al parar con la entrada cerrada se compite con el hilo que la lee, también en C.
- Leer la salida mientras se llena cambia el punto de parada.
- `list` ve los loop de otros casos en paralelo.

Se quitó `#[ignore]` en `dry_runs_leave_every_file_where_the_c_does` (defrag) y
`growing_an_exfat_folder_rewrites_only_its_size_and_clusters` (copy). Las pruebas de `commands` (python3, mkfs.vfat,
mtools) y `vol` (git, cc…; el C se obtiene ahora con `git archive` de la v1.3.0) siguen ignoradas, con el motivo
actualizado, y pasan. `journal` necesita `XFD_U3_CASES` y `util`, un archivo del C.

No se cubren los siguientes casos:

- un volumen montado (el contenedor no tiene `vfat`),
- «stop» a mitad de una desfragmentación (sin punto determinista con el reloj parado),
- `defrag`/`copy` con la entrada cerrada desde el principio (no determinista en la v1.3),
- macOS y dispositivos USB reales,
- una carpeta exFAT llena (256 MiB),
- las carpetas exFAT que se mueven o enlazan al crecer (`case_copy_dir_crash` de `tests/run_tests.py`; solo se cubre
  crecer en su sitio).

## Fuera de alcance

Quedan fuera la salida de texto, el mapa de terminal, el modo interactivo, pkexec y desmontar o montar desde el motor
(ADR-003). También FAT12/16, que desde la v1.5 se rechazan (ADR-016).

## Preguntas abiertas

No hay ninguna. Dioni delegó las decisiones el 18 dic 2026.
