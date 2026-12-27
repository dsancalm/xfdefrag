# Linux: llamadas al sistema para `plat` y `disk`

En este documento se recoge la investigación del 18 dic 2026 para la unidad U1 (`MAP.md`). Abarca las
funciones de `src/platform_linux.c` que se portan según ADR-003 (no
`plat_authorize`, `plat_run_as_root`, `plat_set_kept_env`, `plat_unmount`,
`plat_remount` ni sus ayudantes `note_mounted`, `mounted_at`,
`keep_unmounted`, `remount_opts`, `mkdirs_for_mount`, `find_tool`), y las
llamadas al sistema de `src/disk.c` (comunes a Linux y macOS; lo que cambia en
macOS está en `macos-ffi.md`).

Se usan las siguientes fuentes y abreviaturas:

- **[libc]** crate `libc` 0.2.191 (la de `gui/src-tauri/Cargo.lock:1752`),
  `src/unix/linux_like/…` (= docs.rs/libc/0.2.191).
- **[std]** biblioteca estándar de Rust 1.97.0 (`rust-src`),
  `library/std/src/…`.
- **[kernel]** https://github.com/torvalds/linux (rama `master`, leída el
  18 dic 2026).
- **[glibc]** https://sourceware.org/git/?p=glibc.git (HEAD), `misc/…`.
- **[man]** https://man7.org/linux/man-pages/ (`open.2`, `access.2`, `posix_fadvise.2`,
  `getmntent.3`, `proc_pid_mountinfo.5`).

Se ha comprobado que las declaraciones siguientes (constante `BLKGETSIZE64` propia con
`const` assert, `libc::BLKSSZGET`, `posix_fadvise`, `statfs`,
`major`/`minor`) pasan `cargo check` en `x86_64-unknown-linux-gnu` y
`aarch64-unknown-linux-gnu` (Rust 1.97.0).

## Dependencias recomendadas

Solo es necesaria `libc = "0.2"` (ya en ADR-011). El resto se resuelve con `std` o leyendo archivos de `/proc`,
`/sys`, `/run/udev` y `/dev/disk`, por lo que no se necesitan `nix` ni `rustix`.

## Tabla: `platform_linux.c`

`L` = línea de `src/platform_linux.c`.

| Función C | Llamada en C | En Rust | Fuente |
|---|---|---|---|
| `plat_resolve` | nada (L30-33) | nada | — |
| `plat_mountpoint` → `mountpoint_of` | `realpath(spec)` y `stat(real)` L64 | `std::fs::canonicalize` (es `realpath(path, NULL)`) y `std::fs::metadata`; `FileTypeExt::is_block_device`, `MetadataExt::rdev` | [std] `fs.rs:2954`, `sys/fs/unix.rs:2200-2201` |
| 〃 | `setmntent("/proc/self/mounts")`, `getmntent` L66-71, `endmntent` L86 | leer `/proc/self/mounts` en Rust replicando `get_mnt_entry` y `decode_name` de glibc (punto 3); alternativa exacta: `libc::setmntent` + `libc::getmntent_r` con búfer de 4096 | [glibc] `misc/mntent_r.c:73-114, 116-179, 195-196`; [libc] `linux_like/linux_l4re_shared.rs:1832-1835`, `linux/gnu/mod.rs:1198-1203` |
| 〃 | `realpath(me->mnt_fsname)` L74, `stat(r2)` L76 | `canonicalize`, `metadata` | [std] |
| 〃 | `partition_name_of` | puro | — |
| `dev_or_holder_mounted` | `opendir`/`readdir` `/sys/block/<n>/holders` L98-105 | `std::fs::read_dir` (salta `.` y `..`; el C además salta todo lo que empieza por `.`) | [std] `sys/fs/unix.rs:912` |
| `image_mountpoint` | `stat(path)` L117; `getmntent` L122; `stat(me->mnt_fsname)` L123 (`S_ISREG`, `st_dev`, `st_ino`) | `metadata`, `MetadataExt::{dev, ino}`, `is_file()` | [std] |
| 〃 | `opendir("/sys/block")` L131; `fopen`+`fgets` `/sys/block/loopN/loop/backing_file` L139-147 | `read_dir`; `fs::read` y primera línea (`fgets` con `PATH_MAX`: trunca a 4095 bytes) | — |
| `plat_open` | `stat` + `S_ISBLK` L516; `open(path, O_RDWR\|O_RDONLY \| O_CLOEXEC [\| O_EXCL])` L514-518 | `OpenOptions::new().read(true).write(rw).custom_flags(if blk_rw { libc::O_EXCL } else { 0 }).open(path)` | [std] `sys/fs/unix.rs:1359-1363` (añade `O_CLOEXEC`, de `custom_flags` solo quita `O_ACCMODE`); [man] `open.2` («O_EXCL can be used without O_CREAT if path refers to a block device… EBUSY») |
| `plat_geometry` | `ioctl(fd, BLKSSZGET, &int)` L530 | `libc::ioctl(fd, libc::BLKSSZGET as _, &mut bs as *mut c_int)`; vale 0x1268 | [libc] `linux_like/linux/arch/generic/mod.rs:97` (x86_64 y aarch64 usan `generic`: `arch/mod.rs`); [kernel] `include/uapi/linux/fs.h:280`, `block/ioctl.c:681-682` (`put_int`) |
| 〃 | `ioctl(fd, BLKGETSIZE64, &uint64_t)` L532 | constante propia `const BLKGETSIZE64: c_ulong = 0x8008_1272`; `libc::ioctl(fd, BLKGETSIZE64 as _, &mut sz as *mut u64)` | no está en [libc] (punto 1); [kernel] `include/uapi/linux/fs.h:294`, `include/uapi/asm-generic/ioctl.h:23-86`, `block/ioctl.c:778-779` (`put_u64`) |
| `plat_sync` | `fsync(fd)` L539 | `libc::fsync(fd)` (o `File::sync_all`, que en Linux es `fsync`) | [libc] `unix/mod.rs:1343`; [std] `sys/fs/unix.rs:1399-1401` |
| `plat_drop_cache` | `posix_fadvise(fd, base+off, len, POSIX_FADV_DONTNEED)` L544, resultado ignorado | `libc::posix_fadvise(fd, (base + off) as off_t, len as off_t, libc::POSIX_FADV_DONTNEED)`; `POSIX_FADV_DONTNEED` = 4 | [libc] `linux_like/mod.rs:1950`, `linux/gnu/b64/x86_64/mod.rs:282`, `linux/gnu/b64/aarch64/mod.rs:302`; punto 6 |
| `plat_fsync_file` | `fsync(fd)` L549 | `libc::fsync` | ídem |
| `plat_old_state_dir` | `getenv("XDG_STATE_HOME")`, `getenv("HOME")` L556 | `std::env::var_os` (vacío = ausente) | — |
| `mount_of` (de `plat_device_of`, `plat_volume_of`, `plat_fstype_of`) | `stat(path)` + `realpath(path)` L597 | `metadata`, `canonicalize` | [std] |
| 〃 | `fopen("/proc/self/mountinfo")` + `getline` L599-605 | `fs::read` y partir por `\n` como bytes (punto 2) | [man] `proc_pid_mountinfo.5` |
| 〃 | `strtok_r(…, " \n")` L609-616: 6 campos, opcionales hasta `-`, tipo, origen | `split(\|&b\| b == b' ' \|\| b == b'\n').filter(\|f\| !f.is_empty())` (strtok junta separadores seguidos) | — |
| 〃 | `sscanf("%u:%u")` y `major(st.st_dev)`, `minor(st.st_dev)` L618 | `libc::major(dev)`, `libc::minor(dev)` (funciones `const`, sin `unsafe`) sobre `MetadataExt::dev()` | [libc] `linux_like/linux_l4re_shared.rs:1572-1584` |
| 〃 | `unescape_octal` L566-579 (cualquier `\[0-3][0-7][0-7]`) | puro; no es el mismo decodificador que `getmntent` (punto 3) | [kernel] `fs/proc_namespace.c:87-90` |
| `udev_prop` | `fopen("/run/udev/data/b<maj:min>")`, `fgets(line, 256)` L645-651 | `fs::read` y líneas; ver punto 8 sobre las líneas de más de 255 bytes | — |
| `probe_fs` | `open(dev, O_RDONLY \| O_CLOEXEC)` L672; `pread(fd, b, 4096, 0)` L676, exige `r == 4096` | `File::open`; **una** llamada a `FileExt::read_at(&mut buf, 0)` y comparar con 4096 (no `read_exact_at`) | [std] `os/unix/fs.rs` |
| `plat_partition_of` | `realpath` ×2 L728 | `canonicalize` ×2 + `partition_name_of` | [std] |
| `plat_fstype_of` | `statfs(path, &sf)` L745; `(uint32_t)sf.f_type != BTRFS_SUPER_MAGIC` | `libc::statfs(cpath, &mut sf)`; `sf.f_type as u32 == 0x9123_683E` | [libc] `linux_like/mod.rs:1945`; `f_type: __fsword_t` = `i64` en x86_64 y aarch64 (`linux/gnu/b64/mod.rs:25`); [kernel] `include/uapi/linux/magic.h:29`; punto 5 |
| `plat_names_equal` | `utf8_decode` + `fold_upper` L793-803 | puro: portar `utf8_decode` (`src/util.c:261-283`) y `fold_upper` (L753-791) tal cual; **no** `char::to_uppercase` ni `str::from_utf8` | punto 9 |
| `plat_list_hint`, `plat_utf8_default`, `plat_access_hint` | constantes L805-813, L521-524 | constantes | — |
| `plat_list_denied` | `static bool list_denied` L908-913 | campo del contexto por ejecución (ADR-006), no un `static` | ADR-006 |
| `plat_media` | `fstat(d->fd)` L839 (`S_ISBLK`, `st_rdev`) | `File::metadata()` sobre el descriptor ya abierto (o `libc::fstat`) | [std] |
| 〃 | `realpath("/sys/dev/block/M:m")` L842 | `canonicalize` | — |
| 〃 | `access("<sys>/partition", F_OK)` L845 | `libc::access(cpath, libc::F_OK) == 0` (o `Path::exists`, ver punto 10) | [libc] `unix/mod.rs:1135` |
| 〃 | `read_line("<sys>/queue/rotational")` L853 (`fgets` de 8 bytes) | `fs::read` y primera línea | — |
| `list_volumes` | `opendir("/sys/class/block")` + `readdir` L921-925 | `read_dir`, en el orden en que llega (punto 11) | [std] `fs.rs:3201-3208` |
| 〃 | `read_line(…/size)` L939, `…/removable` L944, `…/../removable` L946 | `fs::read`; `size` × 512 | — |
| 〃 | `realpath("/sys/class/block/<n>")` + `strstr("/usb")` L953 | `canonicalize` + búsqueda de bytes | — |
| 〃 | `probe_fs(vi.dev)` L956 | ver arriba | — |
| 〃 | `access(vi.dev, R_OK)` y `errno` L957-958 | `libc::access(c, libc::R_OK)` y, si falla, `io::Error::last_os_error().raw_os_error()` justo después | [libc] `unix/mod.rs:1135` |
| `is_esp` | `read_line("/sys/class/block/<n>/dev")` + `udev_prop("ID_PART_ENTRY_TYPE")` L865-868 | ídem; `strncasecmp` → `eq_ignore_ascii_case` en los 36 primeros bytes | — |
| `label_for` | `opendir("/dev/disk/by-label")` L874, `readlink` L883, `\xNN` con `isxdigit`+`sscanf("%2x")` L890-900 | `read_dir`, `std::fs::read_link` (bytes con `OsStrExt`), decodificador propio | [std] |
| 〃 | `mountpoint_of(vi.dev, vi.mount, 512)` L964 | ver arriba | — |

## Tabla: `disk.c` (común a Linux y macOS)

`L` = línea de `src/disk.c`.

| Función C | Llamada en C | En Rust | Fuente |
|---|---|---|---|
| `adopt_fd` | `fstat(g_fd)` L24 | `libc::fstat` (el descriptor es prestado; no envolverlo en un `File` que lo cerraría) | [libc] |
| 〃 | `fcntl(g_fd, F_GETFL) & O_ACCMODE` L38 | `libc::fcntl(fd, libc::F_GETFL) & libc::O_ACCMODE` | [libc] |
| 〃 | `fcntl(g_fd, F_SETFD, FD_CLOEXEC)` L45 | `libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC)` | [libc] |
| 〃 | `fcntl(g_fd, F_DUPFD_CLOEXEC, 3)` L46 | `BorrowedFd::borrow_raw(fd).try_clone_to_owned()`, que hace exactamente `fcntl(fd, F_DUPFD_CLOEXEC, 3)` | [std] `os/fd/owned.rs:113-129`; [libc] `linux_like/mod.rs:416` (1030), `unix/bsd/apple/mod.rs:2641` (67) |
| `disk_open` | `getenv("XFDEFRAG_*")` L64-85, L191 | `std::env::var_os` | ADR-008 |
| 〃 | `stat(d->path)` L94; `S_ISBLK`/`S_ISCHR`/`S_ISREG`; `errno` → `not_found`/`permission`/`io` | `fs::metadata`; `FileTypeExt::{is_block_device, is_char_device}`, `is_file()`; `err.raw_os_error()` comparado con `libc::ENOENT`… | [std] |
| 〃 | `lseek(fd, 0, SEEK_END)` L157 | `(&file).seek(SeekFrom::End(0))` | [std] |
| `disk_close` | `close(fd)` L172 | soltar el `File`/`OwnedFd` | — |
| `full_pread` / `full_pwrite` | `pread`/`pwrite` en bucle; reintenta `EINTR`; `r == 0` → `errno = EIO` L201-241 | `FileExt::read_at`/`write_at` en un bucle propio que reintenta `Interrupted` y convierte `Ok(0)` en `io::Error::from_raw_os_error(libc::EIO)` | punto 12 |
| `bounce`, `probe_at`, `collect_partitions` | `xmalloc_aligned(n)` = `posix_memalign(4096)` (`src/util.c:177-183`) | `std::alloc::alloc(Layout::from_size_align(n.max(1), 4096))` en un tipo con `Drop`, o `Vec<Block>` con `#[repr(C, align(4096))] struct Block([u8; 4096])` | punto 13 |
| `write_quiet` (corte simulado) | `fsync(d->fd)` L325; `_exit(99)` L327 | `libc::fsync`; ver punto 14 sobre `process::exit` | ADR-008 |
| mensajes | `strerror(e)` L97, L145, L299, L369, L382, L655 | `libc::strerror_r` (punto 12) | — |

## Aspectos a tener en cuenta

1. **`BLKGETSIZE64` no está en `libc`** (búsqueda en [libc] `src/`: solo
   aparecen `BLKSSZGET` y `BLKPBSZGET`, `linux/arch/generic/mod.rs:97-98`).
   Su valor es `_IOR(0x12, 114, size_t)` ([kernel] `include/uapi/linux/fs.h:294`)
   con la codificación de `include/uapi/asm-generic/ioctl.h`: número en bits
   0-7, tipo en 8-15, tamaño en 16-29 (`_IOC_SIZEBITS` 14, `:32`), dirección
   en 30-31, `_IOC_READ` = 2 (`:66`). Con `size_t` de 8 bytes:
   `(2 << 30) | (8 << 16) | (0x12 << 8) | 114 = 0x80081272`. x86_64 y arm64
   usan la codificación genérica (no tienen `asm/ioctl.h` propio:
   `arch/x86/include/uapi/asm/ioctl.h` da 404 y `ioctl.h` es
   `mandatory-y` en `include/uapi/asm-generic/Kbuild:12`); PowerPC, MIPS y
   SPARC no, pero no son destino (ADR-011). Se debe fijar con
   `const _: () = assert!(BLKGETSIZE64 == 0x8008_1272)`. El tipo del número
   de `ioctl` es `c_ulong` en glibc y `c_int` en musl ([libc]
   `linux/gnu/mod.rs:18`, `linux/musl/mod.rs:56`), así que en la llamada se
   escribe `as _`. `BLKSSZGET` escribe un `int` y `BLKGETSIZE64` un `u64`
   ([kernel] `block/ioctl.c:681-682, 778-779`), y el puntero debe ser de ese
   tamaño.
2. **Se deben usar bytes, no `String`.** Las rutas, los puntos de montaje, las
   etiquetas y las líneas de `/proc` pueden no ser UTF-8, y en ese caso
   `fs::read_to_string` falla. En su lugar se usan `fs::read`,
   `OsStr::from_bytes`/`as_bytes` y `Path`. El C trabaja siempre con bytes.
3. **Hay dos decodificadores distintos para `/proc`.**
   - `/proc/self/mounts` se lee con `getmntent`, que solo entiende `\040`
     (espacio), `\011` (tab), `\012` (salto), `\134` y `\\` (barra)
     ([glibc] `misc/mntent_r.c:73-114`). El núcleo actual escapa además
     `#` como `\043` en el nombre del dispositivo y el tipo
     ([kernel] `fs/proc_namespace.c:87-90`, `mangle` con `" \t\n\\#"`), y
     `getmntent` lo deja sin decodificar. Un `mnt_fsname` con `#` llega como
     `\043`, `realpath` falla y la entrada se salta. Un port fiel no debe
     decodificar `\043`.
   - También se deben copiar otras reglas de `get_mnt_entry`: quitar espacios y
     tabs al final, saltar líneas vacías y las que empiezan por `#`, campos
     separados por uno o más espacios/tabs, campos que faltan = `""`
     ([glibc] `misc/mntent_r.c:116-179`), y descartar las entradas `autofs`
     con la opción `ignore` (`:195-196`). `getmntent` usa un búfer de 4096
     bytes ([glibc] `misc/mntent.c:27`); una línea más larga se corta a 4095
     y el resto se descarta (`mntent_r.c:126, 140-145`).
   - `/proc/self/mountinfo` se lee con `getline` sin límite y
     `unescape_octal` (L566-579) decodifica cualquier `\[0-3][0-7][0-7]`.
   - La alternativa exacta para `mounts` es `libc::setmntent` +
     `libc::getmntent_r` con un búfer propio de 4096 ([libc]
     `linux/gnu/mod.rs:1198-1203`; solo glibc). `getmntent` sin `_r` usa un
     búfer compartido y no es seguro entre hilos ([man] `getmntent.3`,
     ATTRIBUTES: «MT-Unsafe race:mntentbuf»), y el motor ahora comparte
     proceso con la app (ADR-001). Se recomienda el analizador en Rust, con
     una prueba por cada regla anterior.
4. **`O_EXCL` sin `O_CREAT`.** Solo está definido para dispositivos de
   bloque, donde falla con `EBUSY` si el sistema lo usa (montado) ([man]
   `open.2`). `OpenOptions::custom_flags(libc::O_EXCL)` lo pasa tal cual
   (std solo quita `O_ACCMODE` y no añade `O_CREAT` sin `create`), [std]
   `sys/fs/unix.rs:1359-1363`. `File::open` reintenta `EINTR`
   (`cvt_r`, `:1368`) y el C no, pero esto no tiene efecto práctico.
5. **`statfs.f_type` es con signo y de 64 bits** (`__fsword_t` = `i64`,
   [libc] `linux/gnu/b64/mod.rs:25`). `libc::BTRFS_SUPER_MAGIC` es `c_long`
   (`linux_like/mod.rs:1531`, `u32_cast_long`). El C compara
   `(uint32_t)sf.f_type`; en Rust, `sf.f_type as u32 == 0x9123_683E`, que no
   depende de cómo el núcleo extienda el signo.
6. **`posix_fadvise` no usa `errno`:** devuelve 0 o el número de error
   ([man] `posix_fadvise.2`, RETURN VALUE). El C lo ignora y no se debe convertir
   con `last_os_error`. Con `len == 0` el consejo llega hasta el final del
   archivo (mismo man, DESCRIPTION).
7. **`BLKFLSBUF` no se usa.** El C nunca lo llama, ya que `plat_drop_cache` usa
   `posix_fadvise` (L544). `BLKFLSBUF` = `_IO(0x12, 97)` = `0x1261`
   ([kernel] `fs.h:273`) pide `CAP_SYS_ADMIN` y sincroniza todo el
   dispositivo ([kernel] `block/ioctl.c:510-522`), por lo que no se debe introducir.
8. **`fgets` con un búfer pequeño divide las líneas.** `udev_prop` lee con 256
   bytes (L644, L651), así que una línea de más de 255 bytes llega en trozos y cada
   trozo se mira como si fuera una línea. `read_line` lee solo la primera
   línea hasta `n-1` bytes (8, 32, 64 según el llamante). Para ser 1:1 se
   deben dividir igual. En la práctica, `ID_FS_TYPE` e `ID_PART_ENTRY_TYPE`
   son cortos (no verificado que ningún udev escriba líneas `E:` tan largas
   antes de ellas).
9. **`plat_names_equal` de Linux es código propio.** `fold_upper` es una
   tabla limitada (Latín-1, Latín extendido A, griego, cirílico) y
   `utf8_decode` devuelve cada byte inválido con el bit `UTF8_INVALID`
   (`src/xfdefrag.h:130`, `src/util.c:261-283`), que así solo es igual a sí
   mismo. `char::to_uppercase` (Unicode completo, «ß» → «SS») o
   `String::from_utf8_lossy` (U+FFFD para todo byte inválido) darían otros
   resultados. Por este motivo se portan las dos funciones tal cual.
10. **`access` no tiene equivalente en `std`.** `Path::exists` devuelve
    `false` también con un error de permisos ([std] `path.rs:3521`), como
    `access(F_OK)`. Para `R_OK` (L957) es necesario `libc::access`, que consulta
    los permisos con el uid real ([man] `access.2`: «real UID and GID»). `errno`
    se lee con `io::Error::last_os_error()` inmediatamente después, sin otra
    llamada en medio.
11. **Orden de `list`.** `read_dir` usa `readdir` y devuelve las entradas en
    el orden del sistema de archivos ([std] `fs.rs:3201-3208`,
    `sys/fs/unix.rs:912`), igual que el C. No se deben ordenar, porque cambiaría el orden de
    los eventos frente a la v1.3 (ADR-004).
12. **Los errores de E/S deben tener el mismo `errno` y el mismo texto.**
    - `read_exact_at`/`write_all_at` devuelven `UnexpectedEof`/`WriteZero`
      («failed to fill whole buffer»), sin `raw_os_error`, cuando `pread` da 0
      ([std] `os/unix/fs.rs:118-131`); el C pone `EIO` (L211-213, L232-234).
      Por este motivo, el bucle se escribe a mano.
    - `io::Error` se muestra como `"{texto} (os error {n})"` ([std]
      `io/error.rs:728`) y ADR-004 compara `message`. Se debe usar
      `libc::strerror_r`, que en glibc el crate enlaza a `__xpg_strerror_r`
      (versión POSIX, devuelve `c_int`) ([libc]
      `linux_like/linux_l4re_shared.rs:1686-1688`).
13. **Los búferes se alinean a 4096.** Ni Linux ni macOS lo necesitan sin
    `O_DIRECT` (el C no usa `O_DIRECT`, según una búsqueda en `src/`), pero el C
    los alinea siempre (`src/util.c:177-183`). Conservarlo cuesta poco y evita
    problemas con `/dev/rdisk` (ver `macos-ffi.md`, punto 12).
14. **`std::process::exit` no es `_exit`.** ADR-008 dice «`std::process::exit`
    como `_exit(99)`», pero `process::exit` vacía la salida estándar de Rust
    y ejecuta los `atexit` de C antes de salir ([std] `process.rs:2537-2540`,
    `rt.rs:139-147`); `_exit` no hace ninguna de las dos cosas. Si
    `xfdefrag-json` guarda eventos en un búfer, se escribirían en Rust y no en C.
    `libc::_exit(99)` es el equivalente exacto. Conviene revisar ADR-008.
15. **Los descriptores son prestados.** `--fd` (L21-52) lo entrega la app, y el
    motor lo duplica y nunca cierra el original. En Rust se usa
    `BorrowedFd::borrow_raw` + `try_clone_to_owned()` y no
    `File::from_raw_fd(g_fd)`, que lo cerraría al soltarlo.
