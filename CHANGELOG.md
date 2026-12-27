# Cambios

Lo que cambia en cada versión para quien usa la app. Lo escribe el workflow de publicar con los títulos de
los PR, y es también el texto de cada *release*: no lo cambies a mano. Las anteriores a la 1.7.0 están en
[Releases](https://github.com/dsancalm/xfdefrag/releases).

## 1.7.3

### Arreglos

- Textos más claros en la app, en español y en inglés ([#73](https://github.com/dsancalm/xfdefrag/pull/73))

## 1.7.2

### Arreglos

- «Detener» termina el archivo que se está moviendo y dice cuánto falta ([#70](https://github.com/dsancalm/xfdefrag/pull/70))

## 1.7.1

### Arreglos

- El mapa vuelve a verse y a moverse en macOS, y los huecos al copiar se leen ([#67](https://github.com/dsancalm/xfdefrag/pull/67))

## 1.7.0

La ventana está hecha de nuevo con [Slint](https://slint.dev), en vez de con una página web por dentro.
Hace lo mismo que la 1.6.9, con las mismas pantallas y el mismo motor.

- **Descarga más pequeña en Linux**: la AppImage pasa de 82 a unos 12 MB.
- **Menos memoria**: en Linux, unos 35 MB en vez de unos 280 mientras desfragmenta, y abre en menos de
  medio segundo.
- **macOS**: ya no hace falta Safari 16.4; basta con macOS 11 o posterior.
- **Linux**: las ventanas para elegir archivos las abre el escritorio, con `xdg-desktop-portal`. Si no lo
  tienes, instala `zenity`.
- **Animaciones** a la frecuencia de la pantalla, y ninguna si el sistema pide menos movimiento.
- En **Licencias** está todo lo que lleva dentro la app, y en el repositorio,
  [THIRD-PARTY-NOTICES.md](https://github.com/dsancalm/xfdefrag/blob/main/THIRD-PARTY-NOTICES.md).

Si quedó un trabajo a medias con una versión anterior, la 1.7.0 puede recuperarlo.
