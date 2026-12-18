# Glosario: términos del C y su nombre en Rust

Cada término del dominio, qué es y cómo se llama en `rust/engine`. Las funciones
conservan su nombre de C (ya están en snake_case) dentro del módulo que
corresponde a su archivo `.c`.

| C | Qué es | Rust |
| --- | --- | --- |
| `disk_t` (disk.c) | Dispositivo o imagen abiertos; offsets relativos al sistema de archivos (`base`) | `disk::Disk` |
| `DISK_RO` / `DISK_RW` | Modo de apertura | `disk::DISK_RO` / `disk::DISK_RW` (`i32`) |
| `volinfo_t` | Una unidad de `list` | `plat::VolInfo` |
| `vol_t` (vol.c) | Modelo en memoria del volumen (FAT o exFAT), dueño de su `Disk` y de su diario | `vol::Vol` |
| `boot_t` / `boot_parse` | Lo que dice el sector de arranque | `vol::Boot` / `vol::boot_parse` |
| `node_t` | Archivo, carpeta, raíz o archivo de sistema del árbol | `vol::Node` |
| `extent_t` | Trozo contiguo de un archivo (lógico → físico) | `vol::Extent` |
| `span_t` / `commit_t` | Bytes de metadatos antes/después que un paso escribe de una vez | `vol::Span` / `vol::Commit` |
| `struct first_fix` | Cambio del primer clúster de una entrada | `vol::FirstFix` |
| `journal_t` (journal.c) | Diario de recuperación (en el ordenador y copia en la unidad) | `journal::Journal` (vive en `Vol::j`) |
| `jfacts_t` / `jstatus_t` | Hechos y decisión de recuperación | `journal::JFacts` / `journal::JStatus` |
| `JD_*`, `JR_*`, `JH_FLAG_*` | Decisiones, resultados y marcas del diario | constantes con el mismo nombre en `journal` |
| `dfopts_t` / `dfstats_t` | Opciones y totales de defrag | `defrag::DfOpts` / `defrag::DfStats` |
| `run_t` | Hueco libre (inicio, largo) | `defrag::FreeRun` |
| `vchunk_t` | Trozo copiado y su hash, para releerlo | `defrag::VChunk` |
| `MV_*` | Resultado de un paso del motor | constantes `i32` con el mismo nombre en `defrag` |
| `targets_t` | Qué nombran los argumentos | `args::Targets` |
| `sortkey_t` | Clave de orden | `util::SortKey` |
| `EXIT_*` | Códigos de salida | constantes `i32` en `out` |
| `g_stop`, `g_writing`, `g_changed`… | Estado global de la ejecución | campos de `out::Run` (ADR-006) |
| `errcode` / `errcode_scope` | Código del siguiente error/aviso con `--json` | `out::errcode` / `out::errcode_scope` |
| `msg`/`vmsg`/`warnmsg`/`errmsg` | Mensajes | `out::msg!`… (macros con formato) |
| `json_begin`…`json_end` | Un evento | `out::Event` (constructor) y `out::emit` |
| `FS_FAT12`…`FS_EXFAT` | Tipo de sistema de archivos | constantes `i32` en `vol` |
| `N_ROOT`…`N_SYS`, `NF_*` | Tipo y marcas de nodo | constantes en `vol` |
| `OWNER_NONE` | Clúster sin dueño | `vol::OWNER_NONE` |
