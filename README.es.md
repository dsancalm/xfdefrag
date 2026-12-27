<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.png"><img src=".github/assets/banner.png" width="1280" alt="Logo de XFDefrag. Desfragmenta pendrives, tarjetas SD y discos externos en Linux y macOS"></picture>
</p>

<h1 align="center">XFDefrag</h1>

<p align="center"><a href="README.md">English</a> · <b>Español</b></p>

<p align="center">XFDefrag es una aplicación para desfragmentar unidades <b>exFAT</b> y <b>FAT32</b> en <b>macOS</b> y <b>Linux</b>.</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/ci.yml?branch=main&amp;label=CI" alt="Estado de CI"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/gui.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/gui.yml?branch=main&amp;label=GUI" alt="Estado de GUI"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/release.yml?branch=main&amp;label=Release" alt="Estado de Release"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/pages.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/pages.yml?branch=main&amp;label=Pages" alt="Estado de Pages"></a>
</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/releases/latest"><img src="https://img.shields.io/github/v/release/dsancalm/xfdefrag?label=versi%C3%B3n" alt="Última versión"></a>
  <a href="https://github.com/dsancalm/xfdefrag/releases"><img src="https://img.shields.io/github/downloads/dsancalm/xfdefrag/total?label=descargas" alt="Descargas de todas las versiones"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/dsancalm/xfdefrag?label=licencia" alt="Licencia MIT"></a>
</p>

<p align="center"><a href="https://dsancalm.github.io/xfdefrag/"><b>dsancalm.github.io/xfdefrag</b></a></p>

## Características

XFDefrag deja en una sola pieza los archivos de pendrives, tarjetas SD, discos externos e imágenes
de disco. Resulta útil sobre todo cuando un archivo grande, como una imagen `.img` o `.iso` o un
disco virtual, tiene que quedar en una sola pieza.

- **exFAT y FAT32**: se admiten los dos sistemas de archivos, en macOS y en Linux. Desde la v1.5 no
  se desfragmentan las unidades FAT12 ni FAT16. La aplicación indica el motivo y permite
  formatearlas. La [v1.4.0](https://github.com/dsancalm/xfdefrag/releases/tag/v1.4.0) todavía las
  admite.
- **Protección ante cortes**: cada movimiento se anota en un diario (*journal*) antes de hacerlo. El
  diario se guarda en el ordenador y en un archivo oculto de la propia unidad. Si se interrumpe el
  trabajo, los archivos quedan intactos y **Reparar ahora** deja la unidad limpia, también en otro
  ordenador. Además, se recuperan los trabajos interrumpidos con la v1.3.
- **Comprobación de las copias**: cada copia se vuelve a leer y se compara con el original. Al
  terminar, se revisa la estructura de la unidad.
- **Plan previo**: el trabajo se calcula sin escribir en la unidad y se muestra para su revisión
  antes de empezar.
- **Agrupación del espacio libre**: de forma opcional, el espacio libre se reúne en menos huecos y
  más grandes.
- **Copia en una pieza**: se pueden copiar a la unidad uno o varios archivos, cada uno en un solo
  bloque. El archivo se coloca en el hueco más pequeño donde cabe y, si hay varios iguales, en el más
  cercano al principio de la unidad. Cuando se copia un solo archivo también se puede elegir el hueco
  en el mapa. Desde la v1.6.4, varios archivos forman una cola que se copia de mayor a menor, y antes
  de empezar se indica cuáles no caben en una pieza.
- **Formateo**: desde la v1.6 se puede crear en la unidad un sistema exFAT o FAT32 nuevo y vacío, con
  clústeres de 1 KB a 1 MB (64 KB por defecto). FAT32 llega a 64 KB y necesita al menos 65.525
  clústeres, por lo que solo se ofrecen los tamaños que caben. También sirve para pasar a FAT32 o
  exFAT una unidad FAT12 o FAT16. Se formatea el volumen sin modificar la tabla de particiones y la
  zona de arranque se escribe al final. Si el formateo se interrumpe, la unidad sigue apareciendo en
  la lista y se puede volver a formatear.
- **Suspensión del equipo**: mientras se trabaja, se evita que el equipo se suspenda por inactividad.
  La pantalla puede apagarse (en Xfce permanece encendida) y cerrar la tapa sigue suspendiendo el
  equipo. En algunos escritorios de Linux, la opción Suspender pide confirmación o no actúa hasta que
  termina el trabajo.
- **Carpetas**: las de exFAT también se desfragmentan. Las de FAT32 se dejan en su sitio, porque
  moverlas obligaría a reescribir las entradas `..` de sus subcarpetas.
- **Indicador *NoFatChain***: en exFAT, los archivos contiguos se marcan con este indicador.
- **Aviso en SSD y tarjetas**: cuando se sabe con seguridad que la unidad no tiene piezas móviles
  (SSD, NVMe o tarjeta SD en un lector interno), se avisa de que la fragmentación no la hace más
  lenta y de que desfragmentarla solo sirve si se necesitan archivos en una pieza. En Linux, casi
  ninguna unidad USB se puede distinguir de un disco duro, por lo que en ellas no se muestra el aviso.
- **Idioma y tema**: la aplicación se muestra en castellano o en inglés, con tema claro u oscuro,
  según la configuración del sistema.

## Instalación

Cada versión publicada en [Releases](https://github.com/dsancalm/xfdefrag/releases) incluye la
aplicación lista para usar. A continuación se indica el archivo que corresponde a cada sistema.

| Sistema                                      | Archivo                              |
|----------------------------------------------|--------------------------------------|
| Linux x86_64                                 | `xfdefrag-gui-linux-x86_64.AppImage` |
| Linux ARM de 64 bits (aarch64)               | `xfdefrag-gui-linux-arm64.AppImage`  |
| macOS 11 o posterior (Apple Silicon e Intel) | `xfdefrag-gui-macos-universal.dmg`   |

<a href="https://slint.dev"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/made-with-slint-dark.svg"><img src=".github/assets/made-with-slint-light.svg" alt="#MadeWithSlint" height="64"></picture></a>

### macOS

Se debe abrir el `.dmg` y arrastrar XFDefrag a Aplicaciones. La aplicación no está firmada con un
certificado de Apple, por lo que macOS no permite abrirla la primera vez. Para autorizarla hay que
cerrar el aviso, ir a **Ajustes del Sistema › Privacidad y seguridad**, bajar hasta el mensaje sobre
XFDefrag y pulsar **Abrir igualmente**. Desde macOS 15 (Sequoia) ya no basta con Control-clic › Abrir.
También se puede quitar la marca de cuarentena mediante el siguiente comando:

```sh
xattr -dr com.apple.quarantine /Applications/XFDefrag.app
```

### Linux

Es necesaria una distribución con glibc 2.35 o posterior (Ubuntu 22.04, Debian 12, Fedora 36 o más
nuevas), udisks2 y un agente de polkit, que es el componente del escritorio que pide la contraseña.
Casi todos los escritorios incluyen los dos últimos. La aplicación se ejecuta mediante los siguientes
comandos:

```sh
chmod +x xfdefrag-gui-linux-x86_64.AppImage
./xfdefrag-gui-linux-x86_64.AppImage
```

La AppImage necesita FUSE, en concreto el programa `fusermount3` o `fusermount`, que se incluye en
casi todos los escritorios. No es necesario `libfuse2`. Si al abrirla se muestra el mensaje `No
suitable fusermount binary found`, se debe instalar el paquete `fuse3` (`sudo apt install fuse3` o
`sudo dnf install fuse3`). También se puede ejecutar sin FUSE mediante
`./xfdefrag-gui-linux-x86_64.AppImage --appimage-extract-and-run`.

Sin udisks2 o sin un agente de polkit no se pueden abrir las unidades, pero sí las imágenes de disco.
Las ventanas para elegir archivos son las del escritorio y se abren con `xdg-desktop-portal`, que se
incluye en casi todos, o con el programa `zenity` si no está disponible.

### Comprobación de las descargas

Cada versión incluye también el archivo `SHA256SUMS`, con el que se pueden comprobar las descargas:

```sh
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS         # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS     # macOS
```

### Programa de terminal (obsoleto)

La v1.3.0 es la última versión que incluye el programa de terminal (CLI). Sigue disponible en la
[release v1.3.0](https://github.com/dsancalm/xfdefrag/releases/tag/v1.3.0), con su documentación en el
[README de la v1.3.0](https://github.com/dsancalm/xfdefrag/blob/v1.3.0/README.md), pero ya no se
actualiza. Desde la v1.4 solo se publica la aplicación.

## Uso

> **Se debe hacer una copia de seguridad antes de usar la aplicación.** XFDefrag nunca deja un archivo
> a medio mover, pero los discos fallan.

Para desfragmentar una unidad se siguen estos pasos:

1. Conectar la unidad y elegirla en la lista. El sistema pide permiso una vez para usarla. También se
   puede abrir una imagen de disco con **Abrir una imagen de disco…**.
2. Revisar el análisis, que se hace sin escribir nada y muestra el mapa y los archivos en piezas.
3. Pulsar **Desfragmentar…**, revisar el plan y pulsar **Desfragmentar ahora**. Para reunir también
   los huecos, se marca antes **Agrupar también el espacio libre**.
4. Consultar el resultado, que compara el antes y el después.

El trabajo se puede detener en cualquier momento y continuar más adelante. Con **Detener** se termina
antes el archivo que se esté moviendo, para no perder lo hecho, y se indica cuánto falta. Con
**Detener ya** no se espera y el archivo se queda donde estaba.

Desde el análisis también se pueden copiar archivos a la unidad (**Copiar archivos en una pieza…**) o
borrarla y dejarla vacía (**Formatear…**).

## Cómo funciona

XFDefrag lee el sistema de archivos directamente del dispositivo. La aplicación desmonta la unidad
antes de escribir y la vuelve a montar al soltarla, si está sana. La ubicación de los datos solo se
cambia mediante una operación atómica, el *movimiento*, que consta de los siguientes pasos:

1. Se registra la intención en el diario, en el ordenador y en el volumen.
2. Se copian los datos a clústeres libres, se escribe la nueva cadena FAT y se marcan esos clústeres
   como ocupados.
3. Se vacía la caché del dispositivo (barrera) y, de forma opcional, se vuelve a leer la copia y se
   compara.
4. Se hace el *commit*: una sola entrada de directorio o de FAT pasa a apuntar a la copia.
5. Se vacía de nuevo la caché del dispositivo.
6. Se liberan los clústeres antiguos.

Hasta el paso 4, el archivo apunta a sus datos originales, que siguen intactos. Después apunta a la
copia, que ya está escrita entera. Por este motivo, un corte en cualquier momento deja enteros todos
los archivos.

El planificador coloca cada archivo fragmentado en el hueco menos costoso que contenga solo clústeres
libres o del propio archivo. Si no existe ninguno, se sacan de la zona menos costosa los clústeres de
otros archivos. Los trozos de archivos fragmentados se mueven uno a uno, mientras que los archivos
contiguos se mueven siempre enteros y nunca se fragmentan. Si se ha pedido agrupar el espacio libre, al
final se trasladan los archivos contiguos hacia el principio de la unidad para reunirlo en huecos más
grandes (consolidación).

### Recuperación tras una interrupción

La unidad se marca como *sucia* durante todo el trabajo. Si este se interrumpe porque se va la luz, se
desconecta la unidad o se cierra la aplicación a la fuerza, al volver a abrir la unidad se ofrece
**Reparar ahora**, que realiza los siguientes pasos:

1. Se deshace el último *commit* si quedó a medio escribir.
2. Se liberan los clústeres del diario que ya no son de ningún archivo.
3. Se vuelven a sincronizar las copias de la FAT y se marca la unidad como limpia.

El diario se aplica aunque el sistema haya marcado la unidad como limpia después del corte. Esto ocurre
en macOS, que la monta al volver a conectarla. En ese caso, el último paso solo se deshace si sigue tal
como lo dejó el trabajo. Si el sistema ya lo ha cambiado, se deja como está y se comprueba la unidad
entera. Durante la reparación la unidad vuelve a estar marcada como sucia, por si se produce otro corte.

Al pulsar **Detener**, se termina de colocar el archivo que se esté moviendo y no se empieza otro. Al
pulsar **Detener ya**, o al cerrar la aplicación, se abandona el movimiento en curso y el archivo se
queda donde estaba, salvo que ya se estuviera escribiendo el cambio, que entonces se termina. En los
dos casos nada queda a medias.

El diario se guarda en dos sitios, con el mismo formato que en la v1.3:

- **En el ordenador**: en `~/.xfdefrag`, tanto en Linux como en macOS. Las versiones anteriores a la
  1.2 lo guardaban en `~/.local/state/xfdefrag` (o `$XDG_STATE_HOME/xfdefrag`) en Linux y en
  `~/Library/Application Support/xfdefrag` en macOS. Si una de esas versiones dejó allí un diario tras
  un corte, **Reparar ahora** también lo encuentra y lo borra al terminar.
- **En la unidad**: en `XFDEFRAG.JNL`, un archivo oculto de sistema en la carpeta raíz. Ocupa al menos
  256 KiB y hasta 4 MiB según el tamaño del volumen, o un clúster entero, de 16 MiB como máximo, en
  volúmenes con clústeres grandes. Se crea al empezar, en el hueco libre más cercano al final del
  volumen, que es la zona que la desfragmentación usa en último lugar, y se borra al terminar.

Si la unidad se desconecta durante el trabajo y se conecta a otro ordenador, **Reparar ahora** usa la
copia de la unidad. Esta copia no se crea si no hay espacio libre suficiente ni si en la raíz ya existe
un archivo del usuario con ese nombre, que no se modifica. En esos casos solo queda el diario del
ordenador.

Puede ocurrir que un trabajo con esta copia se recupere en otro ordenador y que la unidad se interrumpa
de nuevo después. Entonces, el diario que quedó en el primer ordenador es antiguo. **Reparar ahora** no
lo aplica y pide reparar la unidad, o recuperarla en el ordenador del último trabajo.

### Pruebas

Las pruebas formatean imágenes con el `mkfs` del sistema y las fragmentan escribiendo a través del
controlador del sistema operativo. Después de cada pasada del motor se comprueba que `fsck` termina sin
errores, que coincide el SHA-256 de todos los archivos y que un lector independiente (`fsinspect.py`)
no encuentra fragmentación. También se simulan cortes de corriente en mitad de una escritura. El modo
de ejecutarlas se explica en la [guía de contribución](CONTRIBUTING.md#ejecutar-las-pruebas).

## Documentación

- [gui/README.md](gui/README.md): compilación y funcionamiento interno de la aplicación.
- [CONTRIBUTING.md](CONTRIBUTING.md): entorno de desarrollo, estructura del proyecto, pruebas y
  publicación de versiones.
- [rust/DECISIONS.md](rust/DECISIONS.md): decisiones de diseño (ADR).
- [CHANGELOG.md](CHANGELOG.md): cambios de cada versión.

## Ayuda

Las dudas más habituales se responden en las
[preguntas frecuentes](https://dsancalm.github.io/xfdefrag/#preguntas) de la web. Para cualquier otra
duda, o para informar de un error, se puede abrir un
[*issue*](https://github.com/dsancalm/xfdefrag/issues).

## Contribuir

Se aceptan contribuciones de otras personas. Antes de abrir un *issue* o un *pull request* se debe leer
la [guía de contribución](CONTRIBUTING.md).

## Licencia

XFDefrag se distribuye con licencia MIT. El texto completo está en [LICENSE](LICENSE) y se aplica a
todo el código de XFDefrag.

Los iconos de la aplicación y de la web son de [Lucide](https://lucide.dev), con licencia ISC. Algunos
proceden de Feather, con licencia MIT, y su texto está en
[web/img/LICENSE-lucide.txt](web/img/LICENSE-lucide.txt). El logo de GitHub es de Octicons, también con
licencia MIT.

La ventana está hecha con [Slint](https://slint.dev), que se incluye en las descargas con su licencia
*Royalty-free Desktop, Mobile, and Web Applications 2.0*. No es una licencia libre. Permite repartir
Slint dentro de una aplicación de escritorio como esta, pero no por separado ni en sistemas embebidos.
Slint también se ofrece con la GPL-3.0 y con una licencia comercial. Lo que exige su licencia, y dónde
se cumple, se explica en [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md#slint-qué-licencia-se-usa).

En la pantalla inicial de la aplicación, el botón **Licencias** muestra los avisos de copyright y las
licencias de los iconos, las fuentes y las bibliotecas de Rust que se incluyen. En la AppImage se
muestran además los de las pocas bibliotecas del sistema que la acompañan (las de X11 y del teclado, de
Ubuntu), con la dirección del código fuente de cada una. En macOS se muestran los de Skia, que dibuja la
ventana. La lista completa, con las de Linux y las de macOS, está en
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
