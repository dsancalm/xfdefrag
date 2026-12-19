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
| `planner_t` / `mvrun_t` (defrag.c) | Estado del planificador / trozo lógico a mover | `defrag::Planner` / `defrag::MvRun` (privados; el `Vol` va aparte) |
| `v->iobuf` + `iobuf_sz` (`xmalloc_aligned`) | Búfer de copia de datos alineado a 4096 | `Vol::iobuf: Vec<u8>` con 4095 bytes de holgura; `defrag::chunk_buf` da el rango alineado |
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
| `node_t.type` | Tipo de nodo (`type` es palabra reservada) | `vol::Node::ntype` (`u8`) |
| `v->nnodes`, `v->nodes` | Nodos del árbol | `Vol::nodes: Vec<Node>`, `Vol::nnodes()` |
| `vol_t` recién puesto a cero | Volumen sin abrir con su disco | `Vol::new(disk)` |
| `xmalloc_aligned` | Búfer alineado a 4096 para E/S directa | `util::AlignedBuf` |
| `utf16_to_utf8` + fin en NUL | Conserva los NUL; córtalo tú | `util::utf16_to_utf8` + `util::until_nul` |
| `NEEDS_RECOVER(dev)`, `NOTHING_MORE_CHANGED(verb)` | Textos con parámetro (el primero, desde la v1.6.1, sin el dispositivo) | `vol::NEEDS_RECOVER`, `vol::nothing_more_changed` |
| `REPAIR_HINT`, `DIRTY_KEPT`, `DIRTY_REFUSED` | Textos fijos | `vol::REPAIR_HINT` (y macro `repair_hint!` para `concat!`), `vol::DIRTY_KEPT`, `vol::DIRTY_REFUSED` |
| `json_message` | `message` de un evento: ≤ 2047 bytes, sin `\n` final | `out::json_message` |
| `put_string` (json.c) sobre bytes no UTF-8 | U+FFFD por cada byte inválido | `out::json_text` |
| salida JSON Lines de json.c | Formato de bytes exacto de una línea | `xfdefrag-json` (`CFormatter`) |
| estado global + `stdout` del CLI | Contexto de una ejecución; eventos al llamante por canal con acuse | `out::Run` (hilo del motor), `out::Out` |
| `main()` del CLI | Una ejecución | `xfdefrag_engine::run(args, RunOpts, sink)` |
| `g_stop` | Parar | `RunOpts::stop: Arc<AtomicBool>` |
| stderr del CLI | Texto para personas | `RunOpts::log: Option<LogFn>` |
| `main()` tras `parse_args` | Opciones y despacho | `commands::main_cmd`, `commands::Opts` |
| `L` (estado `static` de report.c) | Estado del progreso; sin punteros a `vol_t`/`dfstats_t`: las funciones `ui_*` reciben `&Vol` y leen `Vol::stats` | `report::Live` en `out::Run::live` |
| `disk_t.fd` | Descriptor abierto | `Disk::fd: Option<File>` |
| `vol->j` / `vol->stats` | Diario y totales del motor | `Vol::j: Option<Journal>`, `Vol::stats: Option<DfStats>` |
| `session_t` (main.c) | Cómo acaba un comando que puede escribir (`rc`, `recover`, `bad`) | `commands::Session`, sin el disco: es el `Vol::d` del comando |
| `newent_t` / `repl_t` (copy.c) | Entradas nuevas de un archivo / cambios al sobrescribir una entrada | `Vec<u8>` / `copy::Repl` (privados) |
| `dos_stamp` (copy.c) | Fecha y hora DOS en hora local, con 10 ms y desfase UTC | `copy::dos_stamp` → `copy::DosTime` (privados) |
| `static bool list_denied` (platform_linux.c) | `list` se saltó unidades que este usuario no puede leer | `thread_local` `LIST_DENIED` en `plat/linux.rs` (un hilo por ejecución, ADR-006) |
| `geteuid() == 0` | Se ejecuta como root | `plat::plat_is_root` |
| `minfo_t` (platform_linux.c) | Un montaje de /proc/self/mountinfo | `MInfo` (privado de `plat/linux.rs`) |
| `fake_plat.c` (tests/unit) | Plataforma falsa de las pruebas de `args` | módulo `args::fake` (solo en pruebas) |
| `ident_t`, `rec_t` (journal.c) | Volumen que dice la cabecera del diario; un registro leído | privados: `journal::Ident`, `journal::Rec` (sus tramos `RSpan` apuntan a los bytes del diario) |
