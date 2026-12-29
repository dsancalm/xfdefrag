# Cómo funciona XFDefrag

**Español** · [English](en/how-it-works.md)

XFDefrag lee el sistema de archivos directamente del dispositivo. La aplicación desmonta la unidad
antes de escribir y la vuelve a montar al soltarla, si está sana. En Windows la bloquea, de modo que
ningún otro programa puede usarla, y al soltarla Windows vuelve a leerla. La ubicación de los datos solo se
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

La [recuperación tras una interrupción](recuperacion.md) se explica en un documento aparte.

## NTFS

En NTFS los pasos son los mismos, y lo que cambia en el *commit* es el registro del archivo en la tabla
maestra de archivos (`$MFT`), que contiene la lista de sus trozos. Cada registro que debe cambiar se
cambia en un movimiento propio, porque solo se puede escribir uno sin riesgo de dejarlo a medias. Los
archivos comprimidos, dispersos y cifrados y los flujos de datos alternativos se mueven sin abrirlos, por
lo que su contenido no cambia. Los archivos propios del sistema, como `$MFT`, se quedan en su sitio.

Windows anota lo que va a cambiar en un registro (`$LogFile`). La aplicación no toca un volumen cuyo
registro tenga algo pendiente. Si no lo tiene, se vacía antes de empezar, porque describiría archivos que
ya no están en el mismo lugar. Cuando Windows abre la unidad, vuelve a iniciar el registro.

## Formateo

Al formatear se escriben las tablas de un sistema de archivos vacío y se deja para el final la zona de
arranque. Los datos anteriores no se borran, aunque el sistema ya no puede llegar a ellos. Las tablas de
NTFS las escribe código propio de XFDefrag, hecho a partir de la documentación pública del formato.

## Pruebas

Las pruebas formatean imágenes con el `mkfs` del sistema y las fragmentan escribiendo a través del
controlador del sistema operativo. Después de cada pasada del motor se comprueba que `fsck` termina sin
errores, que coincide el SHA-256 de todos los archivos y que un lector independiente (`fsinspect.py`)
no encuentra fragmentación. También se simulan cortes de corriente en mitad de una escritura. En NTFS, es
Windows quien crea los volúmenes y, después del trabajo de la aplicación, los revisa con `chkdsk` y
compara todos los archivos. En Windows, además, se repiten estas pruebas con los tres sistemas de archivos
en volúmenes montados. El modo de ejecutarlas se explica en la [guía de contribución](../.github/CONTRIBUTING.md#ejecutar-las-pruebas).
