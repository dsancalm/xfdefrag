# Changelog

All notable changes to `xfdefrag` will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Non-root C unit tests (`tests/unit_test.c`) and pure-Python CLI, `--json`, crash-recovery, and corrupt-image/journal corpus tests (`tests/test_cli.py`), available via `make test-unit`.
- libFuzzer target (`tests/fuzz_probe.c` and `make fuzz`) for boot-sector, checksum, and UTF-16 helpers.
- ASan + UBSan job in CI (`.github/workflows/ci.yml`).
- GUI unit tests (`gui/tests/unit.test.ts`, Rust `#[cfg(test)]` tests in `gui/src-tauri/src/cli.rs`) integrated into `.github/workflows/gui.yml`.
- Manual page (`docs/xfdefrag.1`) and shell completions (`completions/` for bash, zsh, and fish), installed by `make install`.
- `.editorconfig` and `.clang-format` matching project style conventions.
- English documentation (`README.en.md` and `CONTRIBUTING.en.md`).

### Changed
- Extracted CLI parsing and mounted-volume path resolution from `src/main.c` into `src/cli.c`.
- Removed the fixed 64-path cap on `-f` / mounted file arguments by growing option arrays dynamically.

### Fixed
- Memory leak of `o.files` on exit from `main_cmd()`.
- Silent acceptance of invalid `--partition` values (`atoi()` replaced by strict `strtol()` validation).
- Missing error checks on `fcntl(g_fd, F_GETFL)` and `fcntl(g_fd, F_SETFD, FD_CLOEXEC)` in `adopt_fd()`.

## [1.1.0] - 2026-04-01

### Added
- Desktop GUI (`gui/`) built with Tauri 2, Svelte 5, and Tailwind CSS 4.
- `--json` JSON Lines output contract (`docs/json.md`), `--fd N` descriptor adoption, and `stop` stdin handling.
- On-volume hidden recovery journal (`XFDEFRAG.JNL`) complementing `~/.xfdefrag` for cross-machine crash recovery.
- Contiguous file copy command (`xfdefrag copy`).
- Support for exFAT, FAT32, FAT16, and FAT12 volumes on macOS and Linux.
