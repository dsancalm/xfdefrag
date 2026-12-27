# macOS: llamadas al sistema y FFI para `plat` y `disk`

En este documento se recoge la investigación del 18 dic 2026 para la unidad U1 (`MAP.md`). Abarca las
funciones de `src/platform_macos.c` que se portan según ADR-003 (no
`plat_authorize`, `plat_run_as_root`, `plat_unmount`, `plat_remount`,
`note_mounted`, `is_mounted_bsd`, `run_cmd`). Lo común a los dos sistemas de
`src/disk.c` está en `linux-sys.md` § «disk.c», y aquí se incluye solo lo que cambia en
macOS.

Se usan las siguientes fuentes y abreviaturas:

- **[libc]** crate `libc` 0.2.191 (la del `gui/src-tauri/Cargo.lock:1752`),
  código en `~/.cargo/registry/src/*/libc-0.2.191/src/…` (= docs.rs/libc/0.2.191).
- **[cfs]** crate `core-foundation-sys` 0.8.7 (la del
  `gui/src-tauri/Cargo.lock:472`), `src/…`.
- **[iks]** crate `io-kit-sys` 0.5.0, `src/…`.
- **[std]** biblioteca estándar de Rust 1.97.0 (`rustup component add
  rust-src`), `library/std/src/…`.
- **[xnu]** https://github.com/apple-oss-distributions/xnu (rama `main`).
- **[IOKitUser]** https://github.com/apple-oss-distributions/IOKitUser/blob/main/IOKitLib.h
- **[IOStorage]** https://github.com/apple-oss-distributions/IOStorageFamily (rama `main`).
- **[DA]** https://github.com/apple-oss-distributions/DiskArbitration/tree/main/DiskArbitration
- **[Libc]** https://github.com/apple-oss-distributions/Libc/blob/main/gen/FreeBSD/
- **[CFdoc]** documentación de Apple, https://developer.apple.com/documentation/corefoundation/…
- **[CFoss]** https://github.com/swiftlang/swift-corelibs-foundation/blob/main/Sources/CoreFoundation/CFString.c
  (CF de código abierto; derivado del de Apple, no es el binario de macOS).

Se ha comprobado que un crate de prueba con todas las declaraciones siguientes (libc +
core-foundation-sys + `extern` a mano para IOKit y DiskArbitration, con
`const` asserts de los valores de ioctl) pasa `cargo check` en
`aarch64-apple-darwin` y `x86_64-apple-darwin` (Rust 1.97.0). No se ha
enlazado ni ejecutado en un Mac.

## Dependencias recomendadas

Se recomiendan las siguientes:

- `libc = "0.2"` (ya en ADR-011).
- `core-foundation-sys = "0.8"` solo con `cfg(target_os = "macos")`. Está ya
  en el árbol de la app (0.8.7, `gui/src-tauri/Cargo.lock:472`), no tiene
  dependencias ([cfs] `Cargo.toml`: `[dependencies]` vacío) y enlaza
  CoreFoundation ([cfs] `src/lib.rs:35`).
- IOKit (8 funciones) y DiskArbitration (3 funciones, 8 constantes):
  `extern "C"` a mano con `#[link(name = "IOKit", kind = "framework")]` y
  `#[link(name = "DiskArbitration", kind = "framework")]`, como ya hace la app
  con Security (`gui/src-tauri/src/macos.rs:120`).

Se descartaron las siguientes:

- `io-kit-sys` 0.5: tiene las 8 funciones de IOKit ([iks] `src/lib.rs:102,
  127, 136, 141, 470, 477, 536, 540`), pero no `kIOBSDNameKey` ni
  `kIOMediaClass` (búsqueda en `src/`), no tiene DiskArbitration y añade
  `mach2` ([iks] `Cargo.toml:47-50`), por lo que ahorra poco.
- `core-foundation` 0.10 (envoltorio seguro; 0.10.1 ya en el lock): es válido,
  pero añade una capa que el código no necesita. Con `-sys` basta un `Drop`
  de 5 líneas que llame a `CFRelease`.
- `objc2-core-foundation` / `objc2-io-kit` / `objc2-disk-arbitration` 0.3.2:
  lo cubren todo, pero son 3 crates generados más (los dos últimos no están en el
  lock de la app) y su API cambia entre versiones 0.x.

## Tabla

`L` = línea de `src/platform_macos.c`.

| Función C | Llamada en C | En Rust | Fuente |
|---|---|---|---|
| `plat_resolve` | `stat(d->spec)` L67 | `std::fs::metadata(spec).is_err()`; `bsd_name` es puro | [std] usa `stat`/`stat$INODE64` por su cuenta; sin FFI |
| `plat_mountpoint` | `getmntinfo(&fs, MNT_NOWAIT)` L153; campos `f_mntfromname`, `f_mntonname` L156, L162 | `libc::getfsstat(ptr, bytes, libc::MNT_NOWAIT)` sobre un `Vec<libc::statfs>` propio (mismo algoritmo que `getmntinfo`); `libc::MNT_NOWAIT` = 2 | [libc] `unix/bsd/apple/mod.rs:5183-5187` (`link_name = "getfsstat$INODE64"` en x86_64), `:4170`; algoritmo: [Libc] `getmntinfo.c:51-79`; por qué no `getmntinfo`: punto 4 |
| `image_mountpoint` (de `plat_mountpoint`) | `stat(path)` L95 | `std::fs::metadata` + `MetadataExt::{dev, ino}` | [std] |
| 〃 | `popen("/usr/bin/hdiutil info -plist 2>/dev/null")` L97, `fread` L103, `pclose` L106 | `Command::new("/usr/bin/hdiutil").args(["info", "-plist"]).stderr(Stdio::null()).output()`; `ok = status.success()` | [std] `process.rs:1090-1091` (con `output()` la entrada es nula) |
| 〃 | `CFDataCreateMutable` + `CFDataAppendBytes` L100-104 | `CFDataCreate(kCFAllocatorDefault, buf.as_ptr(), len as CFIndex)` (los bytes ya están en un `Vec`) | [cfs] `src/data.rs:31` |
| 〃 | `CFPropertyListCreateWithData(NULL, data, kCFPropertyListImmutable, NULL, NULL)` L108 | igual; `kCFPropertyListImmutable` = 0 | [cfs] `src/propertylist.rs:24, 40` |
| 〃 | `CFGetTypeID`, `CF{Dictionary,Array,String}GetTypeID` L112-134 | iguales | [cfs] `src/base.rs:188`, `src/dictionary.rs:104`, `src/array.rs:97`, `src/string.rs:445` |
| 〃 | `CFDictionaryGetValue(…, CFSTR("images"))` L118, `"image-path"` L124, `"system-entities"` L126, `"mount-point"` L132 | `CFDictionaryGetValue` con claves creadas con `CFStringCreateWithBytes` (no hay `CFSTR` en Rust; punto 7) | [cfs] `src/dictionary.rs:89`, `src/string.rs:235` |
| 〃 | `CFArrayGetCount` L120, `CFArrayGetValueAtIndex` L122 | iguales | [cfs] `src/array.rs:69, 86` |
| 〃 | `CFStringGetCString(mp, mnt, n, kCFStringEncodingUTF8)` L135 | igual, con un búfer del mismo tamaño que en C (punto 11); `kCFStringEncodingUTF8` = 0x08000100 | [cfs] `src/string.rs:381, 43` |
| `same_file` | `CFStringGetFileSystemRepresentation(path, p, PATH_MAX)` L79; `stat(p)` L80 | igual con `[c_char; libc::PATH_MAX]`; luego `std::fs::metadata(OsStr::from_bytes(…))` | [cfs] `src/string.rs:452`; [CFdoc] `cfstringgetfilesystemrepresentation(_:_:_:)` («false if the conversion fails, or the results don't fit into the buffer») |
| `plat_open` | `open(d->path, O_RDWR\|O_RDONLY \| O_CLOEXEC)` L419 | `OpenOptions::new().read(true).write(rw).open(path)` (std añade `O_CLOEXEC`) o `libc::open` | [std] `sys/fs/unix.rs:1359-1363` |
| 〃 | `authopen_fd(…)` L424 si `EACCES`/`EPERM` | ver punto 15 (decisión pendiente) | ADR-003 |
| 〃 | `fcntl(fd, F_NOCACHE, 1)` L427 (solo imágenes) | `libc::fcntl(fd, libc::F_NOCACHE, 1)`; vale 48 | [libc] `unix/bsd/apple/mod.rs:2649`; [xnu] `bsd/sys/fcntl.h:301` |
| `plat_geometry` | `ioctl(fd, DKIOCGETBLOCKSIZE, &uint32_t)` L440 | `libc::ioctl(fd, DKIOCGETBLOCKSIZE, &mut bs as *mut u32)`, constante propia `0x4004_6418` | `libc::ioctl(c_int, c_ulong, ...)` [libc] `unix/bsd/mod.rs:611`; valor: [xnu] `bsd/sys/disk.h:185` + `bsd/sys/ioccom.h:74-95`; no está en [libc] (punto 1) |
| 〃 | `ioctl(fd, DKIOCGETBLOCKCOUNT, &uint64_t)` L442 | `libc::ioctl(fd, DKIOCGETBLOCKCOUNT, &mut n as *mut u64)`, `0x4008_6419` | [xnu] `bsd/sys/disk.h:186` |
| `plat_sync` | `fsync(fd)` L450, tolera `ENOTSUP`/`EINVAL`/`ENOTTY` | `libc::fsync(fd)` + `io::Error::last_os_error().raw_os_error()`. **No** `File::sync_all` (punto 5) | [libc] `unix/mod.rs:1343`; [std] `sys/fs/unix.rs:1390-1397` |
| 〃 | `ioctl(fd, DKIOCSYNCHRONIZE, &dk_synchronize_t /* a cero */)` L452-454 | `#[repr(C)] struct DkSynchronize { offset: u64, length: u64, options: u32, reserved0160: [u8; 4] }` a cero; constante `0x8018_6416` | [xnu] `bsd/sys/disk.h:116-123, 180`; punto 2 |
| `plat_drop_cache` | nada | nada | L460-468 |
| `plat_fsync_file` | `fcntl(fd, F_FULLFSYNC)` L472, si falla `fsync(fd)` L474 | `libc::fcntl(fd, libc::F_FULLFSYNC)` (51) y si no es 0, `libc::fsync(fd)` | [libc] `unix/bsd/apple/mod.rs:2652`; [xnu] `bsd/sys/fcntl.h:304` |
| `plat_old_state_dir` | `getenv("HOME")` L481 | `std::env::var_os("HOME")` (vacío = ausente) | sin FFI |
| `plat_device_of` | `statfs(path, &sf)` L491; `f_mntfromname` | `libc::statfs(cpath, &mut sf)`; `sf.f_mntfromname: [c_char; 1024]` | [libc] `unix/bsd/apple/mod.rs:4895-4899` (`link_name = "statfs$INODE64"` en x86_64), struct `:1511-1532`; punto 3 |
| `plat_volume_of` | `statfs` L501; `f_fstypename` (`"exfat"`/`"msdos"`), `f_mntfromname`, `f_mntonname` | igual; `f_fstypename: [c_char; 16]` | [libc] `:1525-1529`; [xnu] `bsd/sys/mount.h:99, 110-128` |
| `plat_partition_of` | solo cadenas (`bsd_name`) | puro | — |
| `plat_fstype_of` | `statfs` L525 | igual | ídem |
| `plat_names_equal` | `CFStringCreateWithBytes(…, a, alen, UTF8, false)` L533 | igual, con los bytes de `a` tal cual | [cfs] `src/string.rs:235`; punto 10 |
| 〃 | `CFStringCreateWithCString(…, b, UTF8)` L535 | `CFStringCreateWithBytes` con los bytes de `b` hasta el primer NUL | [cfs] `src/string.rs:261` |
| 〃 | `CFStringCompare(x, y, kCFCompareCaseInsensitive \| kCFCompareNonliteral) == kCFCompareEqualTo` L537 | `CFStringCompare(x, y, 1 \| 16)` y `matches!(r, CFComparisonResult::EqualTo)` | [cfs] `src/string.rs:22, 25, 340`, `src/base.rs:40` |
| `plat_list_hint`, `plat_utf8_default`, `plat_list_denied`, `plat_access_hint` | constantes L546-554, L280-283, L431-434 | constantes | — |
| `plat_media` | `IOBSDNameMatching(MACH_PORT_NULL, 0, d->bsd)` L594 | `extern fn IOBSDNameMatching(main_port: u32, options: u32, bsd_name: *const c_char) -> CFMutableDictionaryRef` | [IOKitUser] `IOKitLib.h:1350-1354` |
| 〃 | `IOServiceGetMatchingService(MACH_PORT_NULL, dict)` L593 | `extern fn IOServiceGetMatchingService(main_port: u32, matching: CFDictionaryRef) -> u32` (consume `matching`) | [IOKitUser] `IOKitLib.h:425-433` |
| `characteristic` | `IORegistryEntrySearchCFProperty(media, kIOServicePlane, dict, kCFAllocatorDefault, kIORegistryIterateRecursively \| kIORegistryIterateParents)` L577-579 | `extern fn IORegistryEntrySearchCFProperty(entry: u32, plane: *const c_char, key: CFStringRef, allocator: CFAllocatorRef, options: u32) -> CFTypeRef`; `plane = c"IOService"`, `options = 1 \| 2` | [IOKitUser] `IOKitLib.h:1013-1014, 1205-1210`; [xnu] `iokit/IOKit/IOKitKeys.h:49` |
| 〃 | claves `"Protocol Characteristics"`, `"Physical Interconnect"`, `"Physical Interconnect Location"`, `"Device Characteristics"`, `"Medium Type"`; valores `"Virtual Interface"`, `"File"`, `"Secure Digital"`, `"Solid State"`, `"Rotational"` L598-609 | las mismas cadenas | [IOStorage] `IOStorageProtocolCharacteristics.h:62, 197, 222, 624, 354, 551`; `IOStorageDeviceCharacteristics.h:65, 606, 662, 634` |
| 〃 | `IOObjectRelease(media)` L604 | `extern fn IOObjectRelease(object: u32) -> c_int` | [IOKitUser] `IOKitLib.h:266-268` |
| `list_volumes` | `DASessionCreate(kCFAllocatorDefault)` L617 | `extern fn DASessionCreate(allocator: CFAllocatorRef) -> DASessionRef` (`*const` opaco); liberar con `CFRelease` | [DA] `DASession.h:43, 61` |
| 〃 | `IOServiceGetMatchingServices(MACH_PORT_NULL, IOServiceMatching(kIOMediaClass), &it)` L621 | `extern fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef`; `extern fn IOServiceGetMatchingServices(main_port: u32, matching: CFDictionaryRef, existing: *mut u32) -> c_int`; `kIOMediaClass` = `c"IOMedia"` | [IOKitUser] `IOKitLib.h:438-445, 1328-1330`; [IOStorage] `IOMedia.h:41` |
| 〃 | `IOIteratorNext(it)` L627 | `extern fn IOIteratorNext(iterator: u32) -> u32` | [IOKitUser] `IOKitLib.h:391-393` |
| 〃 | `IORegistryEntryCreateCFProperty(o, CFSTR(kIOBSDNameKey), kCFAllocatorDefault, 0)` L628 | `extern fn IORegistryEntryCreateCFProperty(entry: u32, key: CFStringRef, allocator: CFAllocatorRef, options: u32) -> CFTypeRef`; `kIOBSDNameKey` = `"BSD Name"` | [IOKitUser] `IOKitLib.h:1186-1191`; [xnu] `iokit/IOKit/IOBSD.h:36` |
| 〃 | `DADiskCreateFromBSDName(kCFAllocatorDefault, s, name)` L632 | `extern fn DADiskCreateFromBSDName(allocator: CFAllocatorRef, session: DASessionRef, name: *const c_char) -> DADiskRef` | [DA] `DADisk.h:91, 113` |
| 〃 | `DADiskCopyDescription(dk)` L633 | `extern fn DADiskCopyDescription(disk: DADiskRef) -> CFDictionaryRef` | [DA] `DADisk.h:185` |
| 〃 | `kDADiskDescriptionVolumeKindKey` L636, `…MediaContentKey` L640, `…VolumeNameKey` L650, `…MediaSizeKey` L652, `…VolumePathKey` L658, `…DeviceInternalKey` L662, `…MediaRemovableKey` L664, `…MediaEjectableKey` L665 | `extern { static kDADiskDescription…Key: CFStringRef; }` (8 estáticos) | [DA] `DADisk.h:39, 41, 43, 51, 52, 58, 59, 68` (con el tipo del valor en comentario) |
| 〃 | `CFNumberGetValue(sz, kCFNumberLongLongType, &long long)` L655 | igual con `&mut i64`; `kCFNumberLongLongType` = 11 | [cfs] `src/number.rs:32, 66` |
| 〃 | `CFURLGetFileSystemRepresentation(url, true, vi.mount, sizeof vi.mount)` L660 | igual con `[u8; 512]` (`volinfo_t.mount`, `src/xfdefrag.h:248`) | [cfs] `src/url.rs:389`, `CFURLGetTypeID` `:407` |
| `cfbool` | `CFBooleanGetValue` L569 | igual (declarado `-> bool` en [cfs]) | [cfs] `src/number.rs:83-84` |
| `cfstr` | `CFStringGetCString(s, out, n, UTF8)` L564 | igual; tamaños de C: nombre 64, `kind` 32, `content` 64, `label` 128 | `src/xfdefrag.h:247`; punto 11 |
| 〃 | `IOObjectRelease` L680, L682; `CFRelease` L675-683 | iguales | [cfs] `src/base.rs:191` |

El siguiente `extern` completo compila y es la base de la prueba con `cargo check`:

```rust
pub type MachPort = u32; // io_object_t = mach_port_t: IOTypes.h:207
#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOBSDNameMatching(main_port: MachPort, options: u32, bsd_name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingService(main_port: MachPort, matching: CFDictionaryRef) -> MachPort;
    fn IOServiceGetMatchingServices(main_port: MachPort, matching: CFDictionaryRef, existing: *mut MachPort) -> c_int;
    fn IOIteratorNext(iterator: MachPort) -> MachPort;
    fn IOObjectRelease(object: MachPort) -> c_int;
    fn IORegistryEntryCreateCFProperty(entry: MachPort, key: CFStringRef, allocator: CFAllocatorRef, options: u32) -> CFTypeRef;
    fn IORegistryEntrySearchCFProperty(entry: MachPort, plane: *const c_char, key: CFStringRef, allocator: CFAllocatorRef, options: u32) -> CFTypeRef;
}
#[repr(C)] pub struct __DASession(c_void);
#[repr(C)] pub struct __DADisk(c_void);
#[link(name = "DiskArbitration", kind = "framework")]
extern "C" {
    fn DASessionCreate(allocator: CFAllocatorRef) -> *const __DASession;
    fn DADiskCreateFromBSDName(allocator: CFAllocatorRef, session: *const __DASession, name: *const c_char) -> *const __DADisk;
    fn DADiskCopyDescription(disk: *const __DADisk) -> CFDictionaryRef;
    static kDADiskDescriptionVolumeKindKey: CFStringRef; // y los otros 7
}
```

## Aspectos a tener en cuenta

1. **Las constantes `DKIOC*` no están en `libc`.** `grep DKIOC` en
   [libc] `src/unix/bsd/apple/` no da nada. Se calculan con la fórmula de
   [xnu] `bsd/sys/ioccom.h:91-95`: `_IOC(inout, g, n, len) = inout |
   ((len & 0x1fff) << 16) | (g << 8) | n`, `IOC_OUT` = 0x40000000,
   `IOC_IN` = 0x80000000 (`:83, :85`). El resultado es:
   `DKIOCGETBLOCKSIZE = _IOR('d', 24, uint32_t) = 0x40046418`,
   `DKIOCGETBLOCKCOUNT = _IOR('d', 25, uint64_t) = 0x40086419`,
   `DKIOCSYNCHRONIZE = _IOW('d', 22, dk_synchronize_t) = 0x80186416`
   ([xnu] `bsd/sys/disk.h:180, 185, 186`). Se deben escribir con una `const fn`
   que aplique la fórmula y fijar con `const _: () = assert!(…)`, como en
   la prueba. Son iguales en arm64 y x86_64, porque la fórmula no depende de la
   arquitectura y los tamaños son fijos. No se debe confundir con
   `DKIOCSYNCHRONIZECACHE = _IO('d', 22)` (`disk.h:219`), que comparte el número 22
   pero es otra petición.
2. **`dk_synchronize_t` mide 24 bytes y la parte reservada debe ir a cero.**
   [xnu] `bsd/sys/disk.h:116-123`: `u64 offset, u64 length, u32 options,
   u8 reserved0160[4]`, sin `#ifdef __LP64__` (al contrario que otras
   estructuras del mismo archivo, p. ej. `:109-113`). El controlador
   devuelve `EINVAL` si algún byte reservado no es cero
   ([IOStorage] `IOMediaBSDClient.cpp:1860` con la máscara `0xF00000`, que
   según `DKIOC_IS_RESERVED` `:736-748` son los bytes 20-23). El C hace
   `memset` a cero (L452-453). En Rust se usa `#[derive(Default)]` o
   `mem::zeroed()`, y `const _: () = assert!(size_of::<DkSynchronize>() == 24)`.
3. **`struct statfs` tiene dos formas en macOS.** Con inodos de 64 bits
   (`__DARWIN_64_BIT_INO_T`), `f_mntonname`/`f_mntfromname` son de
   `MAXPATHLEN` (1024) bytes y `f_fstypename` de 16; con la forma antigua,
   `MNAMELEN` es 90 y la estructura es otra ([xnu] `bsd/sys/mount.h:101-105,
   110-128, 145-165`). En arm64 solo existe la nueva; en x86_64 los
   símbolos de la nueva llevan el sufijo `$INODE64` (`mount.h:1531, 1536,
   1540, 1549`: `__DARWIN_INODE64(…)`). [libc] define solo la forma nueva
   (`apple/mod.rs:1511-1532`) y enlaza `statfs$INODE64`,
   `fstatfs$INODE64`, `getmntinfo$INODE64` y `getfsstat$INODE64` en x86_64
   (`:4895-4904, 5178-5187`). Por este motivo se deben usar siempre las de `libc`. Un
   `extern fn statfs` escrito a mano sin `link_name` en x86_64 recibiría la
   forma de 90 bytes y escribiría fuera de la estructura. Para `stat`/`fstat`
   se usa `std::fs` (Rust ya elige el símbolo).
4. **`getmntinfo` no es seguro entre hilos.** Escribe en un búfer estático
   que libera o reutiliza en la llamada siguiente ([Libc]
   `getmntinfo.3:79-83`, `getmntinfo.c:83-88`). Ahora el motor se ejecuta en el
   mismo proceso que la app (ADR-001), y la app ya llama a `getmntinfo`
   (`gui/src-tauri/src/macos.rs:51`). Se debe usar `libc::getfsstat` con un búfer
   propio, igual que hace `getmntinfo` por dentro (`getmntinfo.c:51-79`:
   primero cuenta con `getfsstat(NULL, 0, MNT_NOWAIT)` y repite mientras el
   búfer se quede corto). `getmntinfo_r_np` existe desde macOS 10.13
   (`getmntinfo.3:159`, `mount.h:1541-1542`), pero no está en [libc] 0.2.191
   (búsqueda sin resultados) y habría que declararla a mano con su
   `link_name` `$INODE64`, lo que no compensa.
5. **`File::sync_all` en macOS no es `fsync`.** [std]
   `sys/fs/unix.rs:1390-1397`: en Apple, `sync_all` llama a
   `fcntl(F_FULLFSYNC)` y no vuelve a `fsync` si falla; `sync_data` también
   (`:1405-1412`). El C usa `fsync` + `DKIOCSYNCHRONIZE` en dispositivos
   (L450-456) y `F_FULLFSYNC`, y si falla `fsync`, en archivos (L472-474).
   En los dos casos se deben usar directamente `libc::fsync` y `libc::fcntl`.
6. **El tipo del número de `ioctl` depende del sistema.** En Apple es `c_ulong` ([libc]
   `unix/bsd/mod.rs:611`), con argumento variádico. Se debe pasar un puntero
   `*mut u32`/`*mut u64`/`*mut DkSynchronize` del tamaño exacto que indica la
   constante.
7. **`CFSTR` no existe en Rust.** Cada clave (`"images"`, `"BSD Name"`,
   `"Medium Type"`…) se crea con `CFStringCreateWithBytes(…, UTF8, 0)` y se
   libera con `CFRelease` (o se crea una vez por llamada a
   `list_volumes`/`plat_media`). Las claves de DiskArbitration son
   `extern static` y se leen dentro de `unsafe` (lectura de un estático
   externo).
8. **Cada objeto se libera según su origen.** La regla Create/Copy obliga a llamar a `CFRelease` con todo lo
   que viene de `…Create…`/`…Copy…` (`DASessionCreate`,
   `DADiskCreateFromBSDName`, `DADiskCopyDescription`,
   `IORegistryEntryCreateCFProperty`, `IORegistryEntrySearchCFProperty` —
   `IOKitLib.h:1184, 1202` «The caller should release with CFRelease» —,
   `CFPropertyListCreateWithData`, `CFStringCreate…`, `CFDataCreate`).
   **Excepción**: `IOServiceGetMatchingService(s)` consumen una referencia
   del diccionario de búsqueda ([IOKitUser] `IOKitLib.h:425, 438`,
   `CF_RELEASES_ARGUMENT` en `:432, 445`), por lo que no se debe liberar después. Los
   `io_object_t` se liberan con `IOObjectRelease`. Si no hay coincidencias,
   `IOServiceGetMatchingServices` puede devolver éxito con iterador 0
   (`IOKitLib.h:439`). En ese caso no se debe llamar a
   `IOIteratorNext`/`IOObjectRelease` con 0. El C lo hace, pero en Rust se comprueba. Un `struct CfOwned(CFTypeRef)` con
   `Drop` y otro `IoObject(u32)` con `Drop` cubren todo.
9. **Como puerto principal se pasa 0.** `kIOMasterPortDefault` está obsoleto desde
   macOS 12 y `kIOMainPortDefault` solo existe desde macOS 12
   ([IOKitUser] `IOKitLib.h:107-112, 129-135`); el propio encabezado dice que
   NULL significa «el de por defecto» (`:109`). El C pasa `MACH_PORT_NULL`
   y Rust, `0u32`. (`io-kit-sys` usa el estático obsoleto,
   [iks] `src/lib.rs:73-74`.)
10. **`plat_names_equal` debe llamar a CoreFoundation, no imitarla.**
    `kCFCompareNonliteral` hace equivalentes la forma compuesta y la
    descompuesta («ö» = «o» + diéresis) y no es lo mismo que ignorar
    diacríticos ([CFdoc] `cfstringcompareflags/comparenonliteral`);
    `kCFCompareCaseInsensitive` ignora mayúsculas ([CFdoc]
    `cfstringcompareflags/comparecaseinsensitive`). En la CF de código
    abierto esto es descomposición canónica y plegado de mayúsculas con las
    tablas propias de CF ([CFoss] `CFString.c:2438-2475`); si el binario de
    macOS hace exactamente lo mismo no está verificado. Reproducirlo en Rust
    puro (`unicode-normalization` + plegado) añadiría 1-2 crates y podría
    diferir en la versión de Unicode o en casos como «ß», por lo que se descarta.
    Para igualar el C se deben tener en cuenta los siguientes detalles:
    - `a` (bytes del disco, quizá no UTF-8): los bytes se pasan tal cual a
      `CFStringCreateWithBytes`, sin `str::from_utf8` delante. Si no son UTF-8
      válido, CF devuelve NULL («NULL if there was a problem creating the
      object», [CFdoc] `cfstringcreatewithbytes(_:_:_:_:_:)`) y el resultado
      es `false`. Que CF rechace exactamente lo mismo que `from_utf8` (p. ej.
      formas sobrelargas o sustitutos) no está verificado.
    - `isExternalRepresentation = 0`: un BOM se queda como carácter U+FEFF
      (mismo documento).
    - `b` es una cadena C y se corta en el primer NUL antes de pasarla.
    - Este plegado de CF no es el de la tabla de mayúsculas de exFAT ni el
      `fold_upper` de Linux. Es el que usa la v1.3 y el que se compara.
11. **Los búferes tienen un tamaño fijo y truncan.** `CFStringGetCString` y
    `CFURLGetFileSystemRepresentation` fallan si el resultado no cabe
    ([CFdoc] lo dice para `CFStringGetFileSystemRepresentation`; para las
    otras dos no lo he comprobado), y el C ignora ese fallo
    (`cfstr`, L564; L660). Para que el resultado sea idéntico, se llama con
    los mismos tamaños que el C (`name` 64, `kind` 32, `content` 64,
    `label` 128, `mount` 512, `link`/`where`/`type` 64, `mnt` el `n` del
    llamante) y se lee hasta el primer NUL. Lo mismo ocurre con los `snprintf` a
    `vi.dev` (128), `d->bsd` (64) y `d->path` (1024), ya que un `String` de Rust
    no trunca.
12. **Los búferes se alinean a 4096.** El C pide todos los búferes de E/S alineados
    a 4096 (`src/util.c:177-183`, `posix_memalign`); `Vec<u8>` no lo
    garantiza. Si `/dev/rdiskN` exige búferes alineados no está verificado
    (sí exige desplazamientos y longitudes múltiplos del bloque, que ya
    resuelve el búfer intermedio de `disk.c`). Se conserva 4096 con
    `std::alloc::Layout::from_size_align(n.max(1), 4096)`, como ya hace la
    app (`gui/src-tauri/src/macos.rs:247-252`).
13. **El texto de los errores debe ser el del C.** `io::Error` se muestra como
    `"{texto} (os error {n})"` ([std] `io/error.rs:728`), el C escribe
    `strerror(e)` y ADR-004 compara `message`. El texto se obtiene con
    `libc::strerror_r` ([libc] `unix/bsd/mod.rs:593`, firma POSIX que
    devuelve `c_int`), igual que en Linux (ver `linux-sys.md`).
14. **`hdiutil` se ejecuta sin intérprete.** `popen` pasa por `/bin/sh -c` y hereda la
    entrada estándar. `Command::output()` lanza `hdiutil` directamente, con
    la entrada nula y las salidas capturadas ([std] `process.rs:1090-1091`).
    Es mejor para `xfdefrag-json`, cuya entrada lleva `stop` (ADR-006/007).
    `pclose(f) != 0` equivale a `!output.status.success()` (salida distinta
    de 0 o muerte por señal).
15. **`authopen` dentro de `plat_open` (decisión pendiente).** ADR-003
    excluye `plat_authorize` pero no nombra `authopen_fd` (L332-414), que
    `plat_open` llama cuando `open` falla con `EACCES`/`EPERM` (L420-425).
    Sin `plat_authorize` no hay `g_auth`, así que `authopen` mostraría su
    propia ventana. La app ya abre la unidad con `authopen` y pasa `--fd`
    (`gui/src-tauri/src/macos.rs:184-238`), así que lo coherente con ADR-003
    es que el `plat_open` de Rust sea solo `open()`. Si se decide portarlo, se usarían
    `socketpair` (std `UnixStream::pair()`), `fork`+`execl` →
    `Command::new("/usr/libexec/authopen").args(["-stdoutpipe", "-o", fl,
    path]).stdout(Stdio::from(OwnedFd))`, y `recvmsg` con
    `libc::CMSG_FIRSTHDR`/`CMSG_DATA`/`CMSG_SPACE` ([libc]
    `unix/bsd/mod.rs:521`, `apple/mod.rs:4603-4611`), como en
    `gui/src-tauri/src/macos.rs:216-238`. Conviene registrarlo en un ADR.
16. **`F_NOCACHE` solo para imágenes**, después de abrir (L426-427). Si
    también descarta páginas que ya estaban en la caché antes de abrir no está verificado
    (lo dice el propio C, L462-464).
17. **El binario universal no requiere cambios.** Todo lo anterior compila igual en
    `aarch64-apple-darwin` y `x86_64-apple-darwin` (comprobado con
    `cargo check`). La única diferencia real entre las dos son los símbolos
    `$INODE64` del punto 3, que `libc` resuelve.
