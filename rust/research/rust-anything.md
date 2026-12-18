# rust-anything en este repositorio

Fuente: skill instalada con `rust-anything setup --agent claude` (CLI 6.1.0, npm
`rust-anything`), archivos `~/.claude/skills/rust-anything/SKILL.md` y
`whole-app.md`.

- `rust-anything analyze . --whole-app` (sin `--lang`) detecta el repositorio
  como TypeScript y solo planifica `gui/src` y `web/js`: no ve el C.
- `rust-anything analyze . --lang c --whole-app` ve el C: forma «cli», entrada
  `src/main.c:1148`, 15 unidades (12 «caution», 3 «keep»: `xfdefrag.h`,
  `util.c`, `platform_linux.c`), todas en la ola 1 y ninguna lista para empezar
  («All candidate units are deferred»): las exportaciones con punteros no pasan
  el puente C ABI (p. ej. 42 de 46 en `vol.c`, 16 de 24 en
  `platform_macos.c`).
- `whole-app.md` paso 3-6 (`app record`, `front-door`, `wire`, `lift`) da por
  hecho que el resultado es un CLI que sustituye al original. Aquí el producto
  final es una biblioteca dentro de una app Tauri y el resultado que importa
  es la imagen de disco: de ahí ADR-005.
- Lo que sí se aplica tal cual: preguntas por rondas con respuesta recomendada
  (hecho el 18 dic 2026), `DECISIONS.md`, `GLOSSARY.md`, `MAP.md` con reservas,
  `HANDOFF.md`, `RULES.md`, `research/`, olas de unidades en paralelo con un
  subagente por unidad, revisión de cada unidad por un agente nuevo, traducción
  fiel primero, y el gate (fmt, clippy `-D warnings`, tests, sin
  `unwrap`/`panic!` en caminos de error, `// SAFETY:` en `unsafe`).
