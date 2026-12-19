# Mapa del paso a Rust (v1.4)

Objetivo: el motor de XFDefrag (`src/`, C) en Rust (`rust/engine`), dentro de
la app, sin CLI publicado, igual que la v1.3.0 según `rust/eq` (ADR-004).
Decisiones: `DECISIONS.md` (ADR-001…015). Términos: `GLOSSARY.md`. Reglas:
`RULES.md`. Estado al día para una sesión nueva: `HANDOFF.md`.

## Unidades

Una sesión reserva una unidad (`claimed by <quién> <fecha hora>`) antes de
empezar y la marca `done` con su resultado de gate y de `rust/eq`. Rutas por
unidad para no pisarse.

| Ola | Unidad | C | Rust | Estado |
| ---: | --- | --- | --- | --- |
| 0 | U0 Cimientos: espacio de trabajo, `util`, `out` (mensajes y eventos), todos los tipos y firmas públicas, E/S de imágenes en `disk`, `xfdefrag-json`, banco `rust/eq` | util.c, json.c, xfdefrag.h, disk.c (E/S) | `rust/Cargo.toml`, `rust/engine/src/{lib,util,out,disk}.rs`, firmas en el resto, `rust/xfdefrag-json/`, `rust/eq/` | done 2026-12-18 (ver «Resultado de U0») |
| 1 | U1 Plataformas, particiones, medio, `list`, argumentos | platform_linux.c, platform_macos.c, disk.c (particiones, medio), args.c | `rust/engine/src/{plat/,args.rs}`, partes marcadas de `disk.rs` | done 2026-12-18: gate en verde (fmt, clippy Linux y los dos macOS, check macOS, test); `resolve_targets` igual al C en 44 casos reales (Linux) |
| 1 | U2 Volumen: árbol, FAT, exFAT | vol.c, fat.c, exfat.c | `rust/engine/src/{vol,fat,exfat}.rs` | done 2026-12-18: gate en verde (fmt, clippy `-D warnings`, `cargo test`, check de los dos macOS); 12 imágenes de mkimg.py iguales a fsinspect y al C (ver «Resultado de U0») |
| 1 | U3 Diario | journal.c | `rust/engine/src/journal.rs` | done 2026-12-18: gate en verde (fmt, clippy -D warnings, check macOS arm64/x86_64, test); 278 casos de corte de la v1.3: decide como su `check` y `recover`, y reescribe sus 280 diarios byte a byte |
| 1 | U4 Comandos y eventos de informe | main.c (modo `--json`), report.c (eventos) | `rust/engine/src/{commands,report}.rs` | done 2026-12-18: gate en verde (fmt, clippy `-D warnings`, test, check macOS ×2); `rust/eq` pendiente de U7 |
| 2 | U5 Desfragmentar | defrag.c | `rust/engine/src/defrag.rs` | done 2026-12-18: gate en verde (fmt, clippy, check macOS ×2, test); planificador igual al C en 3000 volúmenes (ver nota U5) |
| 2 | U6 Copiar | copy.c | `rust/engine/src/copy.rs` | done 2026-12-18: fmt, clippy `-D warnings`, `cargo test` (13 pruebas de copy, 1 `#[ignore]` hasta U2) y `cargo check` macOS arm64/x86_64 en verde; `rust/eq` pendiente de U7 |
| 3 | U7 Integración y `rust/eq` al 100 % | — | todo `rust/` | done 2026-12-19: gate en verde (fmt, clippy 1.100 `-D warnings`, check macOS ×2, test); `eq.py` 299/299 y `eq_more.py` 4233/4233 iguales, sin ningún cambio en el motor (ver «Resultado de U7») |
| 4 | U8 App: motor dentro de Tauri, sin sidecar ni pkexec | — | `gui/src-tauri/` | open |
| 4 | U9 CI, release y pruebas de extremo a extremo | — | `.github/workflows/`, `tests/` | open |
| 4 | U10 Corte: quitar C, documentación | — | `src/`, `Makefile`, `README.md`, `CONTRIBUTING.md`, `docs/` | open |
| — | U11 Web: CLI obsoleto con enlaces a v1.3.0 | — | `web/`, `.github/pages/` | open |

## Resultado de U0

Gate: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test` (Linux) y `cargo check --all-targets` para
`aarch64-apple-darwin` y `x86_64-apple-darwin`, en verde. `rust/eq` C contra C:
299/299 iguales, bit a bit (10 imágenes, `/dev/urandom` fijado). C contra `xfdefrag-json`: 10/299: los 10 casos de uso (`once_version`, `help`, `badopt`, `ambiguous`, `nocmd`, `badfd`, `badpart`, `needyes`, `nocmdword`, `recoverdry`); el resto llega a un `todo!` (lo primero, `resolve_targets` de U1).

Hecho en U0 además de lo previsto (no lo rehagáis): `commands::main_cmd`
entero (getopt_long de glibc, errores de uso, `--version`, `--json needs
--yes`, despacho; de U4), `disk.rs` completo con particiones MBR/GPT y medio
(de U1), en `plat/linux.rs` todo lo que usa `disk` (`plat_resolve`,
`plat_mountpoint`, `plat_open`, `plat_geometry`, `plat_sync`,
`plat_drop_cache`, `plat_fsync_file`, `plat_media`) y lo mismo en
`plat/macos.rs` salvo lo marcado abajo; `vol_probe`, `vol_probe_bytes`,
`vol_close` y `defrag::io_chunk`.

Lo que queda: cada función con `todo!("Un")` en su cuerpo; la firma, los
tipos y las constantes ya están y no se cambian sin avisar en `HANDOFF.md`.

- U1: `args.rs` `resolve_targets`. `plat/linux.rs` y `plat/macos.rs`:
  `plat_old_state_dir`, `plat_volume_of`, `plat_device_of`,
  `plat_partition_of`, `plat_fstype_of`, `plat_names_equal`,
  `plat_list_hint`, `plat_list_denied`, `list_volumes`. Solo macOS:
  `image_mountpoint` (hdiutil info -plist) y `plat_media` (IOKit). Desde el
  PR #35 corre en el CI de macOS (`cargo test` y `run_tests.py --short`);
  los valores DKIOC* salen de `research/macos-ffi.md` y un error de ioctl se
  ignora, así que el CI no los comprueba.
- U2: `vol.rs` `boot_parse`, `fat1_dirty`, `fat_get`, `fat_set`,
  `fat_entry_clean`, `fat_is_eoc`, `fat_eoc`, `fat_bad`, `fat_flush`,
  `fat_flush_mirrors_first`, `fat_read_copy`, `vol_alloc`, `vol_release`,
  `fat_link_run`, `vol_free_extents`, `vol_flush`, `vol_set_dirty`,
  `vol_dirty_mark_written`, `vol_mark_clean`, `vol_free_count`, `node_new`,
  `is_journal_file`, `is_journal_attr`, `node_append`, `node_cluster_at`,
  `node_find_extent`, `node_replace`, `node_path`, `node_dir_disk_off`,
  `node_read_data`, `vol_find_path`, `vol_child_named`, `walk_chain`,
  `vol_claim`, `vol_claim_dir`, `vol_open`, `commit_add_span`, `dir_patch`,
  `commit_free`, `step_commit`, `dirent_prepare`, `fatlink_prepare`.
  `fat.rs` `sfn_checksum`, `fat_load`, `fat_patch_first`, `fat_set_dirty`,
  `fat_update_fsinfo`. `exfat.rs` `exfat_load`, `exfat_set_checksum`,
  `exfat_patch_first`, `exfat_set_dirty`, `exfat_load_upcase`,
  `exfat_name_hash`.
  Hecho (U2): todas. Prueba fuerte `vol::image_tests` (`#[ignore]`, necesita
  python3, dosfstools, mtools, exfatprogs y cc; `cargo test -p
  xfdefrag-engine image_tests -- --ignored`): 12 imágenes de `mkimg.py`
  (FAT12/16/32 y exFAT; desde la v1.5 son 8, sin las FAT12/16; clústeres de 512 B a 32 KiB, casi llenas, nombres
  largos y con acentos, FAT32 con una sola FAT activa) dan el mismo árbol
  que `tests/fsinspect.py`, el mismo modelo que el C v1.3 (compilado de
  `src/` con un arnés) y la misma imagen byte a byte tras marcar sucia,
  mover un archivo (dirent/fatlink/step_commit) y marcar limpia; con daños
  (cadena a un clúster libre, sucia sin `--force`, suma del arranque y de la
  tabla up-case) dicen lo mismo que el C. Diferencia conocida: el aviso de
  FSInfo dice siempre «Input/output error» (`disk_read_quiet` no devuelve
  `errno`).
- U3: `journal.rs` `journal_log`, `journal_attach_disk`,
  `journal_detach_disk`, `journal_note_disk`, `journal_header_at`,
  `journal_end`, `journal_recover`, `journal_decide`, `journal_status`,
  `journal_start`, `journal_finish`, `journal_abort`, `journal_fail`,
  `journal_maybe_checkpoint`.
  Hecho (U3). `journal_recover`/`journal_status` no se han podido ejecutar
  enteros: usan `boot_parse`, `fat1_dirty`, `vol_open`… (U2) y
  `journal_file_remove`/`_invalidate` (U6); quedan para `rust/eq` (U7).
- U4: `commands.rs` `cmd_check`, `cmd_defrag`, `cmd_recover`, `cmd_copy`,
  `cmd_list`. `report.rs` `report_volume`, `report_fragmentation`,
  `map_print`, `json_file`, `ui_live_begin`, `ui_live_end`, `ui_cells`,
  `ui_status`, `ui_live_active`, `ui_phase`.
  Hecho: en cada comando el disco vive en `Vol::d` de principio a fin
  (`Session` ya no lo lleva); `cmd_defrag` pone `v.stats = Some(..)` antes
  de `ui_live_begin` y lo recoge tras `ui_live_end`. Dos pruebas de extremo a
  extremo (`check --map`, `defrag -n -c` en FAT12; en FAT32 desde la v1.5) con los valores del C,
  `#[ignore]` hasta juntar U1-U3/U5.
- U5: `defrag.rs` `verify_chunks`, `vchunk_add`, `move_range`,
  `defrag_run`, `node_needs_flag`, `free_runs`.
  Nota U5 (hecho): `engine/testdata/defrag_plan.c` saca del C de la v1.3.0
  los valores esperados (`defrag_plan.txt`) para 3000 volúmenes aleatorios
  en memoria. `planning_functions_choose_as_the_c` ya pasa; la prueba
  `dry_runs_leave_every_file_where_the_c_does` (`defrag_run` en seco: totales,
  extents y FAT finales) está en `#[ignore]` hasta que U2/U3/U4 rellenen
  sus `todo!`; con sustitutos mínimos de esas funciones pasó igual que el C.
  Quitad el `#[ignore]` en U7.
- U6: `copy.rs` `journal_file_setup`, `journal_file_invalidate`,
  `journal_file_remove`, `copy_into`.
  Hecho (U6): todo `copy.c`. Entradas FAT/exFAT, alias 8.3, `dos_stamp` y
  la elección de clústeres (`best_fit`, `journal_space`, `free_near`)
  comparados byte a byte con el C de la v1.3.0 (programa C que incluye
  `copy.c`). `dos_stamp` usa `libc::localtime_r`/`libc::time` con
  `unsafe` en `copy.rs` (no en `plat`): ver ADR-011.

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
