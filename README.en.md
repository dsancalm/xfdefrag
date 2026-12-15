# xfdefrag

[![CI](https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml/badge.svg)](https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml)

**English** · [Español](README.md)

Defragmenter for **exFAT** and **FAT12/16/32** volumes on **macOS** and **Linux**.

It works directly on partitions, whole disks (with a single FAT/exFAT partition), or disk images.
Designed for USB flash drives, SD cards, and external drives — especially when a large file
(`.img`/`.iso` image, virtual disk) must be stored in a single contiguous piece.

```
$ xfdefrag
xfdefrag 1.1.0 - defragment FAT and exFAT drives

  1) disk4s1        exFAT  64.0 GB    PENDRIVE

Which one? [1-1, q to quit]
```

> **Make a backup first.** `xfdefrag` never leaves a file half-moved, but drives fail.

## Features

- **exFAT, FAT12, FAT16, and FAT32** on macOS and Linux.
- **Power-loss safe**: every move is recorded first in a journal on the host and in a hidden file
  on the volume itself. If interrupted, every file remains intact and `xfdefrag recover` cleans up
  the volume, even on another computer.
- **Verification**: copied data is read back and compared, and the entire volume is re-checked for
  consistency upon completion.
- **Selective defragmentation**: target only the files or folders you specify (`-f`).
- **Optional free-space consolidation** (`-c`).
- **exFAT**: marks contiguous files with the *NoFatChain* flag.
- **Contiguous copy** (`copy`): copies a file onto the volume in a single contiguous piece.
- **Live cluster map** while defragmenting, and interactive mode when run without arguments.
- **Dry-run mode** (`-n`) showing what would be done without touching the volume.
- Written in C11 with no external dependencies.

## Installation

Each release on [Releases](https://github.com/dsancalm/xfdefrag/releases) ships both the desktop
app and the terminal CLI ready to run.

### Desktop app

| System                                      | File                                 |
|---------------------------------------------|--------------------------------------|
| Linux x86_64                                | `xfdefrag-gui-linux-x86_64.AppImage` |
| Linux ARM64 (aarch64)                       | `xfdefrag-gui-linux-arm64.AppImage`  |
| macOS 11 or later (Apple Silicon and Intel) | `xfdefrag-gui-macos-universal.dmg`   |

The desktop app bundles the CLI internally. See [gui/README.md](gui/README.md) for details.

**macOS.** Open the `.dmg` and drag `xfdefrag` to Applications. Since the app is not notarized with
an Apple Developer certificate, on first launch open **System Settings › Privacy & Security** and
click **Open Anyway**, or remove the quarantine attribute:

```sh
xattr -dr com.apple.quarantine /Applications/xfdefrag.app
```

**Linux.** Requires glibc 2.35 or newer, `udisks2`, and a polkit authentication agent. Make the
AppImage executable and run it (requires `fuse3` or `--appimage-extract-and-run`):

```sh
chmod +x xfdefrag-gui-linux-x86_64.AppImage
./xfdefrag-gui-linux-x86_64.AppImage
```

### Terminal CLI

| System                                          | File                              |
|-------------------------------------------------|-----------------------------------|
| Linux x86_64                                    | `xfdefrag-linux-x86_64.tar.gz`    |
| Linux ARM64 (aarch64)                           | `xfdefrag-linux-arm64.tar.gz`     |
| macOS 10.13 or later (Apple Silicon and Intel)  | `xfdefrag-macos-universal.tar.gz` |

Linux binaries are statically linked (musl) and run on any distribution.

```sh
# Linux (use arm64 on ARM64)
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/xfdefrag-linux-x86_64.tar.gz
tar xzf xfdefrag-linux-x86_64.tar.gz
sudo install -m 755 xfdefrag-linux-x86_64/xfdefrag /usr/local/bin/

# macOS
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/xfdefrag-macos-universal.tar.gz
tar xzf xfdefrag-macos-universal.tar.gz
sudo mkdir -p /usr/local/bin
sudo install -m 755 xfdefrag-macos-universal/xfdefrag /usr/local/bin/
```

Verify checksums with `SHA256SUMS` from the release page.

## Building from source

### Linux & macOS

```sh
git clone https://github.com/dsancalm/xfdefrag.git
cd xfdefrag
make                    # builds ./xfdefrag
sudo make install       # installs binary, man page and shell completions
```

| Target             | Description                                                    |
|--------------------|----------------------------------------------------------------|
| `make`             | Build `./xfdefrag` for this machine                            |
| `make universal`   | macOS: build universal binary (`arm64` + `x86_64`)             |
| `make test`        | Run full end-to-end test suite (needs root on Linux)           |
| `make test-unit`   | Run non-root C unit tests, CLI, `--json` and corrupt tests     |
| `make install`     | Install binary, man page and completions under `$(PREFIX)`     |
| `make clean`       | Remove binaries and object files                               |

## Usage

```
xfdefrag                           interactive: pick a drive and defragment
xfdefrag list                      list FAT/exFAT volumes
xfdefrag check   DEVICE [-f PATH]  report fragmentation (read-only)
xfdefrag map     DEVICE            show a map of the volume
xfdefrag defrag  DEVICE [-f PATH]  defragment (everything, or only PATH)
xfdefrag copy    FILE DEST         copy a file onto the volume in one piece
xfdefrag recover DEVICE            repair after an interrupted run
xfdefrag FILE... or DEVICE         same as 'xfdefrag defrag ...'
```

`check` also accepts `analyze` and `status`; `defrag` also accepts `run`.

### Options

| Option                | Description                                                          |
|-----------------------|----------------------------------------------------------------------|
| `-f`, `--file PATH`   | Only this file or folder (repeatable)                                |
| `-n`, `--dry-run`     | Show what would be done; change nothing                              |
| `-y`, `--yes`         | Do not ask for confirmation                                          |
| `-c`, `--consolidate` | Pack files together so free space is in one piece                    |
| `-v`, `--verbose`     | More detail (`-vv` for even more)                                    |
| `-q`, `--quiet`       | Only errors                                                          |
| `--map`               | With `check`: also draw the cluster map                              |
| `--no-map`            | No live map while defragmenting                                      |
| `--keep-chains`       | exFAT: do not set the contiguous flag (*NoFatChain*)                 |
| `--no-verify`         | Do not read copied data back to verify it                            |
| `--no-remount`        | Leave the volume unmounted afterwards                                |
| `--partition N`       | Use partition `N` of a partitioned disk or image                     |
| `--force`             | Work on a volume marked dirty (stays dirty; repair afterwards)       |
| `--overwrite`         | `copy`: replace an existing file                                     |
| `--journal-dir D`     | Directory for the crash-recovery journal (`~/.xfdefrag`)             |
| `--all`               | `list`: also include non-removable volumes                           |
| `--json`              | JSON Lines output on stdout (see [docs/json.md](docs/json.md))       |
| `--fd N`              | Use open file descriptor `N` for `DEVICE`                            |
| `-h`, `--help`        | Show help                                                            |
| `-V`, `--version`     | Show version                                                         |

### Exit codes

| Code | Meaning                                                          |
|------|------------------------------------------------------------------|
| `0`  | Success                                                          |
| `1`  | Error                                                            |
| `2`  | Invalid usage / arguments                                        |
| `3`  | Stopped cleanly before completion (all files intact)             |
| `4`  | Interrupted write; run `xfdefrag recover`                        |

## Project layout

```
src/
  main.c              entry point, interactive mode and commands
  cli.c               CLI option parsing, usage and path resolution
  xfdefrag.h          shared definitions
  disk.c              device/image I/O and partition table probing
  vol.c               in-memory volume model (tree, extents, cluster map)
  fat.c, exfat.c      FAT12/16/32 and exFAT readers/writers
  defrag.c            defragmentation engine and planner
  copy.c              contiguous copy command
  journal.c           crash-recovery journal
  report.c            reports, map and live display
  util.c              helpers (messages, allocation, UTF-16, CRC...)
  json.c              --json output and stdin stop handling
  platform_linux.c    Linux integration (mounts, volume listing)
  platform_macos.c    macOS integration (DiskArbitration, IOKit)
tests/
  run_tests.py        end-to-end tests with real OS drivers
  test_cli.py         non-root CLI, JSON, recovery and corrupt-corpus tests
  unit_test.c         C unit tests
  fuzz_probe.c        libFuzzer harness for boot, CRC and UTF-16
  stress_full.py      near-full volume stress test
  fsinspect.py        independent FAT/exFAT reader used by tests
docs/
  json.md             --json output contract
  xfdefrag.1          man page
completions/          bash, zsh and fish shell completions
```

## Contributing & License

Contributions are welcome! See [CONTRIBUTING.en.md](CONTRIBUTING.en.md) (or
[CONTRIBUTING.md](CONTRIBUTING.md)).

Licensed under the MIT License; see [LICENSE](LICENSE).
