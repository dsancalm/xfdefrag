# Recuperación tras una interrupción

**Español** · [English](en/recovery.md)

La unidad se marca como *sucia* durante todo el trabajo. Si este se interrumpe porque se va la luz, se
desconecta la unidad o se cierra la aplicación a la fuerza, al volver a abrir la unidad se ofrece
**Reparar ahora**, que realiza los siguientes pasos:

1. Se deshace el último *commit* si quedó a medio escribir.
2. Se liberan los clústeres del diario que ya no son de ningún archivo.
3. Se vuelven a sincronizar las copias de la FAT y se marca la unidad como limpia.

El diario se aplica aunque el sistema haya marcado la unidad como limpia después del corte. Esto ocurre
en macOS y en Windows, que la montan al volver a conectarla. En ese caso, el último paso solo se deshace si sigue tal
como lo dejó el trabajo. Si el sistema ya lo ha cambiado, se deja como está y se comprueba la unidad
entera. Durante la reparación la unidad vuelve a estar marcada como sucia, por si se produce otro corte.

## Al detener el trabajo

Al pulsar **Detener**, se termina de colocar el archivo que se esté moviendo y no se empieza otro. Al
pulsar **Detener ya**, o al cerrar la aplicación, se abandona el movimiento en curso y el archivo se
queda donde estaba, salvo que ya se estuviera escribiendo el cambio, que entonces se termina. En los
dos casos nada queda a medias.

## Dónde se guarda el diario

El diario se guarda en dos sitios, con el mismo formato que en la v1.3:

- **En el ordenador**: en `~/.xfdefrag`, tanto en Linux como en macOS, y en
  `%USERPROFILE%\.xfdefrag` en Windows. Las versiones anteriores a la
  1.2 lo guardaban en `~/.local/state/xfdefrag` (o `$XDG_STATE_HOME/xfdefrag`) en Linux y en
  `~/Library/Application Support/xfdefrag` en macOS. Si una de esas versiones dejó allí un diario tras
  un corte, **Reparar ahora** también lo encuentra y lo borra al terminar.
- **En la unidad**: en `XFDEFRAG.JNL`, un archivo oculto de sistema en la carpeta raíz. Ocupa al menos
  256 KiB y hasta 4 MiB según el tamaño del volumen, o un clúster entero, de 16 MiB como máximo, en
  volúmenes con clústeres grandes. Se crea al empezar, en el hueco libre más cercano al final del
  volumen, que es la zona que la desfragmentación usa en último lugar, y se borra al terminar. En NTFS no
  se crea ningún archivo. El diario ocupa el mismo espacio dentro del registro de Windows (`$LogFile`),
  que está vacío durante el trabajo.

Si la unidad se desconecta durante el trabajo y se conecta a otro ordenador, **Reparar ahora** usa la
copia de la unidad. Esta copia deja de valer si Windows abre antes la unidad NTFS, porque
vuelve a iniciar el registro. No se crea si no hay espacio libre suficiente ni si en la raíz ya existe
un archivo del usuario con ese nombre, que no se modifica. En esos casos solo queda el diario del
ordenador.

Puede ocurrir que un trabajo con esta copia se recupere en otro ordenador y que la unidad se interrumpa
de nuevo después. Entonces, el diario que quedó en el primer ordenador es antiguo. **Reparar ahora** no
lo aplica y pide reparar la unidad, o recuperarla en el ordenador del último trabajo.

En una unidad NTFS marcada como sucia, esa situación no se distingue de que otro sistema haya abierto la
unidad. Entonces, **Reparar ahora** usa el diario del ordenador, solo si el último cambio está como dice el
diario, y deja la unidad marcada como sucia. Después se debe revisar con `chkdsk`.

## Unidades que la aplicación no puede reparar

Si la unidad está marcada como sucia y no hay ningún diario, la tiene que reparar el sistema, con `fsck` en
Linux, con Primeros auxilios en macOS o con `chkdsk` en Windows. Los dos primeros no reparan NTFS por completo, por lo que una unidad
NTFS se debe conectar a un ordenador con Windows y revisar con `chkdsk`.
