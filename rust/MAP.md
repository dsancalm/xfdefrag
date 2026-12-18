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
| 1 | U1 Plataformas, particiones, medio, `list`, argumentos | platform_linux.c, platform_macos.c, disk.c (particiones, medio), args.c | `rust/engine/src/{plat/,args.rs}`, partes marcadas de `disk.rs` | open |
| 1 | U2 Volumen: árbol, FAT, exFAT | vol.c, fat.c, exfat.c | `rust/engine/src/{vol,fat,exfat}.rs` | done 2026-12-18: gate en verde (fmt, clippy `-D warnings`, `cargo test`, check de los dos macOS); 12 imágenes de mkimg.py iguales a fsinspect y al C (ver «Resultado de U0») |
| 1 | U3 Diario | journal.c | `rust/engine/src/journal.rs` | open |
| 1 | U4 Comandos y eventos de informe | main.c (modo `--json`), report.c (eventos) | `rust/engine/src/{commands,report}.rs` | open |
| 2 | U5 Desfragmentar | defrag.c | `rust/engine/src/defrag.rs` | open |
| 2 | U6 Copiar | copy.c | `rust/engine/src/copy.rs` | open |
| 3 | U7 Integración y `rust/eq` al 100 % | — | todo `rust/` | open |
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
  `image_mountpoint` (hdiutil info -plist) y `plat_media` (IOKit). Comprobar
  en un Mac los valores DKIOC* de `plat/macos.rs` (vienen de
  `research/macos-ffi.md`, no se han podido ejecutar aquí).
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
  (FAT12/16/32 y exFAT, clústeres de 512 B a 32 KiB, casi llenas, nombres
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
- U4: `commands.rs` `cmd_check`, `cmd_defrag`, `cmd_recover`, `cmd_copy`,
  `cmd_list`. `report.rs` `report_volume`, `report_fragmentation`,
  `map_print`, `json_file`, `ui_live_begin`, `ui_live_end`, `ui_cells`,
  `ui_status`, `ui_live_active`, `ui_phase`.
- U5: `defrag.rs` `verify_chunks`, `vchunk_add`, `move_range`,
  `defrag_run`, `node_needs_flag`, `free_runs`.
- U6: `copy.rs` `journal_file_setup`, `journal_file_invalidate`,
  `journal_file_remove`, `copy_into`.

## Fuera de alcance

Salida de texto, mapa de terminal, modo interactivo, pkexec, desmontar/montar
desde el motor (ADR-003). Quitar FAT12/16 (v1.5).

## Preguntas abiertas

Ninguna (Dioni delegó las decisiones el 18 dic 2026).
