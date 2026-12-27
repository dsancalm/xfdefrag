# rust-anything en este repositorio

En este documento se resume qué partes de la skill se pueden aplicar a XFDefrag. La fuente es la skill instalada con
`rust-anything setup --agent claude` (CLI 6.1.0, npm `rust-anything`), en concreto los archivos
`~/.claude/skills/rust-anything/SKILL.md` y `whole-app.md`.

- `rust-anything analyze . --whole-app` (sin `--lang`) detecta el repositorio
  como TypeScript y solo planifica `gui/src` y `web/js`, sin incluir el C.
- `rust-anything analyze . --lang c --whole-app` sí incluye el C. Detecta la forma «cli», la entrada
  `src/main.c:1148` y 15 unidades (12 «caution», 3 «keep»: `xfdefrag.h`, `util.c`, `platform_linux.c`). Todas están en
  la ola 1 y ninguna está lista para empezar («All candidate units are deferred»), porque las exportaciones con
  punteros no pasan el puente C ABI (p. ej. 42 de 46 en `vol.c`, 16 de 24 en `platform_macos.c`).
- Los pasos 3-6 de `whole-app.md` (`app record`, `front-door`, `wire`, `lift`) suponen que el resultado es un CLI que
  sustituye al original. En este caso el producto final es una biblioteca dentro de una app Tauri y el resultado que
  importa es la imagen de disco. Por este motivo se tomó la decisión ADR-005.
- Se aplica sin cambios lo siguiente: preguntas por rondas con respuesta recomendada
  (hecho el 18 dic 2026), `DECISIONS.md`, `GLOSSARY.md`, `MAP.md` con reservas,
  `HANDOFF.md`, `RULES.md`, `research/`, olas de unidades en paralelo con un
  subagente por unidad, revisión de cada unidad por un agente nuevo, traducción
  fiel primero, y el gate (fmt, clippy `-D warnings`, tests, sin
  `unwrap`/`panic!` en caminos de error, `// SAFETY:` en `unsafe`).
