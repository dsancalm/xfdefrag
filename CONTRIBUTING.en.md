# Contributing Guide

**English** · [Español](CONTRIBUTING.md)

Thanks for helping improve `xfdefrag`! Because `xfdefrag` writes directly to disks, the top
priority is **never losing data**: any change to cluster movement, FAT updates, or journaling
must come with tests.

## Building & Testing

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
make
make test-unit   # fast non-root C unit tests, CLI/JSON & corrupt-corpus tests
```

The `Makefile` compiles with `-std=c11 -Wall -Wextra -Wshadow`. **Code must compile with zero
warnings** on both `gcc` and `clang`. To test with sanitizers:

```sh
make clean && make test-unit CFLAGS="-O1 -g -fsanitize=address,undefined -fno-sanitize-recover=all -Werror" LDFLAGS="-fsanitize=address,undefined"
```

To run the full kernel-driver end-to-end tests (`tests/run_tests.py`):

- **Linux**: requires root (`losetup`, `mount`) plus `exfatprogs` and `dosfstools`:
  `sudo python3 tests/run_tests.py --quick`
- **macOS**: runs as a regular user (`hdiutil` and `diskutil`):
  `python3 tests/run_tests.py --quick`

## Code Style

- C11, no external dependencies outside libc (and system frameworks on macOS).
- **Tabs** for indentation; keep lines within ~100 characters (`.clang-format` and `.editorconfig`
  are provided).
- Function braces on their own line; block braces on the same line (kernel style).
- `snake_case` identifiers, `_t` suffix on types, module prefixes (`disk_`, `vol_`, `journal_`,
  `plat_`).
- Functions that can fail return `0` on success and `-1` on error after calling `errmsg()`.
- Use `xmalloc`/`xcalloc`/`xrealloc`/`xstrdup` from `util.c`.
- Read/write on-disk little-endian values with `rd16`/`rd32`/`rd64` and `wr16`/`wr32`/`wr64`.
- Keep OS-specific code in `platform_linux.c` / `platform_macos.c` behind `plat_*` declarations in
  `xfdefrag.h` (no `#ifdef __APPLE__` elsewhere).
- Every source file starts with `SPDX-License-Identifier: MIT`.

## Data-Safety Rules

Any code writing to a volume must follow the crash-safe protocol in `defrag.c` and `journal.c`:

1. Log intent in the journal **before** modifying the disk (`journal_log`).
2. Copy data to free clusters without touching the original copy.
3. Flush device write caches (`disk_sync`) before committing.
4. Perform the commit as **one single write** (directory entry or FAT entry).
5. Flush again (`disk_sync`), then release old clusters.

Also respect `--dry-run` (no writes performed).

## Pull Requests

1. Keep PRs focused and separate refactoring from behavior changes.
2. Verify `make` and `make test-unit` (plus `tests/run_tests.py --quick` when possible) pass with
   zero warnings.
3. Update CLI help (`cli_usage()` in `src/cli.c`), `docs/xfdefrag.1`, and the README if options or
   user-visible behavior change.

## License

MIT License (see [LICENSE](LICENSE)).
