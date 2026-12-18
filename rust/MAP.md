# Mapa del paso a Rust (v1.4)

Objetivo: el motor de XFDefrag (`src/`, C) en Rust (`rust/engine`), dentro de
la app, sin CLI publicado, igual que la v1.3.0 según `rust/eq` (ADR-004).
Decisiones: `DECISIONS.md` (ADR-001…013). Términos: `GLOSSARY.md`. Reglas:
`RULES.md`. Estado al día para una sesión nueva: `HANDOFF.md`.

## Unidades

Una sesión reserva una unidad (`claimed by <quién> <fecha hora>`) antes de
empezar y la marca `done` con su resultado de gate y de `rust/eq`. Rutas por
unidad para no pisarse.

| Ola | Unidad | C | Rust | Estado |
| ---: | --- | --- | --- | --- |
| 0 | U0 Cimientos: espacio de trabajo, `util`, `out` (mensajes y eventos), todos los tipos y firmas públicas, E/S de imágenes en `disk`, `xfdefrag-json`, banco `rust/eq` | util.c, json.c, xfdefrag.h, disk.c (E/S) | `rust/Cargo.toml`, `rust/engine/src/{lib,util,out,disk}.rs`, firmas en el resto, `rust/xfdefrag-json/`, `rust/eq/` | open |
| 1 | U1 Plataformas, particiones, medio, `list`, argumentos | platform_linux.c, platform_macos.c, disk.c (particiones, medio), args.c | `rust/engine/src/{plat/,args.rs}`, partes marcadas de `disk.rs` | open |
| 1 | U2 Volumen: árbol, FAT, exFAT | vol.c, fat.c, exfat.c | `rust/engine/src/{vol,fat,exfat}.rs` | open |
| 1 | U3 Diario | journal.c | `rust/engine/src/journal.rs` | open |
| 1 | U4 Comandos y eventos de informe | main.c (modo `--json`), report.c (eventos) | `rust/engine/src/{commands,report}.rs` | open |
| 2 | U5 Desfragmentar | defrag.c | `rust/engine/src/defrag.rs` | open |
| 2 | U6 Copiar | copy.c | `rust/engine/src/copy.rs` | open |
| 3 | U7 Integración y `rust/eq` al 100 % | — | todo `rust/` | open |
| 4 | U8 App: motor dentro de Tauri, sin sidecar ni pkexec | — | `gui/src-tauri/` | open |
| 4 | U9 CI, release y pruebas de extremo a extremo | — | `.github/workflows/`, `tests/` | open |
| 4 | U10 Corte: quitar C, documentación | — | `src/`, `Makefile`, `README.md`, `CONTRIBUTING.md`, `docs/` | open |
| — | U11 Web: CLI obsoleto con enlaces a v1.3.0 | — | `web/`, `.github/pages/` | open |

## Fuera de alcance

Salida de texto, mapa de terminal, modo interactivo, pkexec, desmontar/montar
desde el motor (ADR-003). Quitar FAT12/16 (v1.5).

## Preguntas abiertas

Ninguna (Dioni delegó las decisiones el 18 dic 2026).
