# NTFS: desfragmentar desde Linux y macOS

En este documento se recoge la investigación del 28 dic 2026 sobre la posibilidad de añadir NTFS a XFDefrag.
Incluye una prueba con código desechable (unas 430 líneas de Python, sin bibliotecas) que mueve archivos en volúmenes
NTFS creados por Windows. Ningún archivo del motor ni de la app ha cambiado.

## Respuesta

Es viable, y con el mismo método que ya se usa en FAT32 y exFAT. Se desmonta la unidad, se abre el dispositivo en
crudo y se editan las estructuras de NTFS con código propio.

- El controlador del sistema no sirve. Ni los de Linux ni el de macOS ofrecen una operación para mover clústeres.
- Tampoco hace falta un controlador de terceros ni una biblioteca.
- En macOS falta la prueba. Se espera que funcione, porque la app ya abre así las unidades exFAT y el programa no usa
  nada propio de Linux.
- Windows aceptó el resultado. Tras mover los archivos, `chkdsk /f` terminó con código 0 y sin problemas, y
  coincidió el SHA-256 de los 3322 archivos.

Se recomienda hacerlo en Rust dentro del motor, y con un alcance inicial que solo incluya analizar y desfragmentar
(ver «Propuesta»).

## Qué permite cada controlador

| Controlador | Escritura | Mover clústeres |
| --- | --- | --- |
| `ntfs3` (kernel de Linux) | Sí | No. Su `ioctl` solo atiende TRIM, etiqueta y apagado ([file.c, v7.4](https://raw.githubusercontent.com/torvalds/linux/v7.4/fs/ntfs3/file.c)) |
| `ntfs` nuevo (kernel de Linux, desde la [7.1](https://raw.githubusercontent.com/torvalds/linux/v7.1/fs/ntfs/Kconfig)) | Sí | No. Añade flujos alternativos ([file.c, v7.4](https://raw.githubusercontent.com/torvalds/linux/v7.4/fs/ntfs/file.c)) |
| `ntfs-3g` (FUSE, Linux y macOS) | Sí | No. TRIM, atributos y etiqueta ([ioctl.c](https://github.com/tuxera/ntfs-3g/blob/02314e9497e4144da4b6625046f04d37e8f9f8ee/libntfs-3g/ioctl.c)) |
| NTFS de macOS | No, solo lectura ([Apple DTS](https://developer.apple.com/forums/thread/788609)) | No |

Como contraste, ext4 dispone de `EXT4_IOC_MOVE_EXT`
([ext4.h](https://raw.githubusercontent.com/torvalds/linux/v7.4/include/uapi/linux/ext4.h)). En NTFS, la única
operación equivalente es `FSCTL_MOVE_FILE`, que solo existe en Windows
([Microsoft](https://learn.microsoft.com/en-us/windows/win32/fileio/defragmenting-files)).

## Prueba realizada

En una máquina Windows de GitHub se creó un volumen de 600 MB y se fragmentó a través del propio Windows. Contiene
un archivo repartido por miles de huecos, archivos comprimidos, dispersos, cifrados con EFS y con flujos
alternativos, enlaces duros y el diario USN activo. El programa trabajó después sobre la imagen sin montar.

| Comprobación | Resultado |
| --- | --- |
| Archivos fragmentados | De 19, en 2155 trozos, a 0 |
| Informe de `defrag /A` de Windows | Del 80 % de espacio fragmentado al 1 % |
| `chkdsk /f` tras el cambio | Código 0, sin problemas |
| `chkdsk /f` tras escribir después desde Windows | Código 0, sin problemas |
| `chkdsk /f` tras mover los 3324 flujos de usuario, sin tocar `$LogFile` | Código 0, sin problemas |
| SHA-256 leído desde Windows | Los 3322 archivos iguales |
| Clústeres de 512 bytes, 16 KB y 64 KB, moviendo todo | `chkdsk` con código 0 y archivos iguales en los tres |
| SHA-256 leído con `ntfs3` (Linux 7.0) | Iguales los 3321 que puede leer. No admite el archivo cifrado con EFS |

Antes de mover nada, el programa vacía `$LogFile` rellenándolo con `0xFF`, como hace `ntfs-3g`. Windows aceptó el
volumen tanto con el registro vacío como sin tocarlo.

El 1 % restante es un archivo en 5 trozos que el programa no cuenta como fragmentado. No se ha identificado; lo más
probable es que sea un archivo del sistema, que la prueba no mueve.

### Cortes de corriente

Se repitieron las escrituras en una imagen de `mkntfs`, con una parada después de cada una, y se leyeron todos los
archivos con `ntfs-3g`. Esta parte se hizo en local y no está en la ejecución de GitHub Actions. En 755 de los 757
cortes entre dos escrituras no se perdió nada. Los otros dos corresponden a la marca de «sucio». Aparte, se probaron
13 cortes en mitad de la escritura de un registro. Ambos problemas los resuelve el diario del motor, que guarda los
bytes de antes y de después de cada paso:

- **Registro a medias**: el registro de un archivo ocupa dos sectores de 512 bytes. Si solo se escribe el primero,
  `ntfs-3g` no puede leer ese archivo, y en 1 de los 13 casos no pudo montar el volumen. Al restaurar los bytes
  anteriores se recuperó en los 13.
- **Marca de «sucio»**: se guarda en `$MFT` y se repite en `$MFTMirr`. Si el corte ocurre entre ambas escrituras,
  `ntfs-3g` no monta el volumen. Las dos deben ir en un mismo paso del diario.

En Windows, tras un corte sin diario, `chkdsk` solo tuvo que liberar los clústeres reservados y no se perdió ningún
archivo.

## Cómo encaja en el motor

El movimiento actual (`move_range` en `defrag.rs`) sirve sin cambiar el orden: reservar, copiar, comprobar, hacer el
*commit* y liberar. Cambian los siguientes puntos:

- **Commit**: en lugar de una entrada de directorio o de FAT, se reescribe el registro del archivo en `$MFT`, que
  contiene la lista de sus trozos. Ocupa normalmente 1 KB, y `Commit` y `Span` ya admiten ese cambio.
- **`$MFTMirr`**: repite los primeros registros de `$MFT`, cuatro o los que quepan en un clúster. Con clústeres de
  16 KB incluye la carpeta raíz. Si se mueve y no se actualiza la copia, `ntfs-3g` no monta el volumen, como ocurrió
  en la primera versión de la prueba. Ambos cambios van en el mismo commit.
- **Clústeres libres**: `$Bitmap` usa un bit por clúster, como el mapa de exFAT.
- **Archivos muy fragmentados**: su lista se reparte entre varios registros. En la prueba se movió la parte de cada
  registro a un tramo consecutivo, sin modificar la lista de atributos. Cada parte es un commit independiente.
- **Archivos comprimidos y dispersos**: se deben mover enteros y conservando los huecos. Windows solo los mueve en
  múltiplos de 16 clústeres
  ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-fsctl_move_file)).
- **Archivos del sistema**: no se mueven. Microsoft tampoco admite mover `$MFTMirr`, `$LogFile`, `$Bitmap`, `$Boot`,
  `$BadClus` ni `$Volume`
  ([lista](https://learn.microsoft.com/en-us/windows/win32/fileio/defragmenting-files)).

La parte con más trabajo es la lectura del volumen (`vol.rs`), que hoy da por hecho que existe una FAT.

El otro punto pendiente es la copia del diario dentro de la unidad. En FAT32 y exFAT es un archivo,
`XFDEFRAG.JNL`. Crear un archivo en NTFS exige modificar los índices de la carpeta raíz, bastante más complejo que
mover clústeres. En una primera versión, el diario estaría solo en el ordenador. Si se pierde, `chkdsk` puede
reparar la unidad, pero **Reparar ahora** no funcionaría desde otro equipo.

## Unidades que se deben rechazar

- **Marcadas como sucias, o con operaciones pendientes en `$LogFile`**: primero las debe reparar Windows. La marca y
  el registro se comprueban por separado.
- **Con Windows hibernado o con el inicio rápido activo**: al arrancar, Windows recupera el estado que
  tenía en memoria y puede escribir sobre los cambios. `ntfs-3g` también rechaza la escritura en este caso
  ([volume.c](https://github.com/tuxera/ntfs-3g/blob/02314e9497e4144da4b6625046f04d37e8f9f8ee/libntfs-3g/volume.c)).
- **Extraídas de Windows sin expulsar**: dejan pendiente `$LogFile`. Es probable que sea el rechazo más habitual,
  por lo que la app debe explicar que basta con conectar la unidad a Windows y expulsarla.
- **Cifradas con BitLocker**: lo que se lee en crudo no es NTFS.

Una unidad bien expulsada no se rechaza. Con el volumen montado, Windows indicaba la versión 2.0 de `$LogFile`, y al
expulsarlo quedó en la 1.1 y cerrado. Se debe aceptar solo ese estado, o un `$LogFile` vacío.

## Bibliotecas

| Biblioteca | Licencia | Valoración |
| --- | --- | --- |
| [libntfs-3g](https://github.com/tuxera/ntfs-3g/blob/02314e9497e4144da4b6625046f04d37e8f9f8ee/README) | GPL-2.0-or-later | Descartada. Al enlazarla, la app distribuida tendría que ser GPL y no MIT |
| [rust-fs-ntfs](https://crates.io/crates/rust-fs-ntfs) 0.13.0 | MIT OR Apache-2.0 | Lee y escribe, pero no desfragmenta. Publicada con este nombre desde octubre de 2026 |
| [radix-ntfs](https://github.com/openlinuxsystems/orthros) | Apache-2.0 OR MIT | Reduce volúmenes con el mismo orden de escrituras. Solo está en Git. Útil como referencia |
| [ntfs](https://github.com/ColinFinck/ntfs) (Colin Finck) | MIT OR Apache-2.0 | Solo lectura |

No se recomienda ninguna. Lo que necesita el motor son unos pocos formatos, y con una biblioteca las escrituras
quedarían fuera del diario. No se encontró en crates.io ninguna que desfragmente NTFS en el sitio (se revisaron 200
de los 488 resultados de «ntfs» y varias búsquedas más concretas).

Existen precedentes con licencia GPL, de los que no se puede copiar código:
[UltraDefrag para Linux](https://gitea.osmocom.org/laforge/ultradefrag/src/branch/master/src/README.linux) (2011,
solo para pruebas), [Defragmenter](https://github.com/Infiltrator-Projects/Defragmenter) y `ntfsresize`, que solo
mueve lo que queda fuera al reducir un volumen.

## Propuesta

1. **Analizar NTFS**, sin escribir. Comprende la lectura del volumen, el mapa y la lista de archivos fragmentados.
2. **Desfragmentar NTFS**, con el diario en el ordenador y los rechazos anteriores.
3. **Agrupar el espacio libre** y guardar también el diario en la unidad, si el uso lo justifica.

Cada fase es un PR. La segunda no se debe publicar sin una prueba en CI que ejecute `chkdsk` en Windows y simule
cortes, como la de esta investigación. Formatear en NTFS y copiar archivos quedan fuera. Ambas funciones exigen
crear índices, permisos y archivos del sistema.

Cuando no encuentra unidades, la v1.7.3 explica que NTFS no se admite, así que ese texto también cambiaría.

## Sin comprobar

- macOS. La prueba estaba preparada para macOS 15 y 26, pero GitHub canceló los cuatro intentos por falta de máquinas.
- Una unidad física. Todo se ha probado con imágenes de disco.
- `authopen` en macOS con NTFS. El permiso depende de la ruta del dispositivo y no del formato
  ([authopen](https://keith.github.io/xcode-man-pages/authopen.1.html)), por lo que se espera que funcione igual.
- Archivos comprimidos con `compact /exe` (los que usa Windows para sus programas), porque el volumen de prueba no
  lo admitió, y volúmenes con deduplicación. Conviene no moverlos en la primera versión.
- Instantáneas de Windows (VSS). Los discos de sectores de 4 KB solo se han probado en Linux, con `mkntfs`.
- Volúmenes con `$MFT` tan fragmentado que necesite una lista de atributos. La prueba los rechaza.
- Cómo reparó Windows el registro a medias, que `ntfs-3g` no pudo leer.
- Patentes de NTFS. No se encontró una especificación oficial completa. Microsoft solo documenta
  [parte de las estructuras](https://learn.microsoft.com/en-us/windows/win32/devnotes/master-file-table), y el resto
  procede de la [documentación de Linux-NTFS](https://flatcap.github.io/linux-ntfs/ntfs/).

## Repetir la prueba

El programa y el workflow están en el commit `afacdcd` de este PR (`lab-ntfs/` y `.github/workflows/lab-ntfs.yml`), y
sus resultados, en la
[ejecución de GitHub Actions](https://github.com/dsancalm/xfdefrag/actions/runs/52330059733). Se retiraron después
porque es código desechable. El programa que repite todos los cortes en Linux no está publicado.
