<p align="center">
  <picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark-en.png"><img src=".github/assets/banner-en.png" width="1280" alt="XFDefrag logo. It defragments USB sticks, SD cards and external disks on Windows, macOS and Linux"></picture>
</p>

<h1 align="center">XFDefrag</h1>

<p align="center"><b>English</b> · <a href="README.es.md">Español</a></p>

<p align="center">XFDefrag is an app that defragments <b>exFAT</b>, <b>FAT32</b> and <b>NTFS</b> drives on <b>Windows</b>, <b>macOS</b> and <b>Linux</b>.</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/ci.yml?branch=main&amp;label=CI" alt="CI status"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/gui.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/gui.yml?branch=main&amp;label=GUI" alt="GUI status"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/release.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/release.yml?branch=main&amp;label=Release" alt="Release status"></a>
  <a href="https://github.com/dsancalm/xfdefrag/actions/workflows/pages.yml"><img src="https://img.shields.io/github/actions/workflow/status/dsancalm/xfdefrag/pages.yml?branch=main&amp;label=Pages" alt="Pages status"></a>
</p>

<p align="center">
  <a href="https://github.com/dsancalm/xfdefrag/releases/latest"><img src="https://img.shields.io/github/v/release/dsancalm/xfdefrag?label=version" alt="Latest version"></a>
  <a href="https://github.com/dsancalm/xfdefrag/releases"><img src="https://img.shields.io/github/downloads/dsancalm/xfdefrag/total?label=downloads" alt="Downloads of all versions"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/dsancalm/xfdefrag?label=license" alt="MIT License"></a>
</p>

<p align="center"><a href="https://xfdefrag.app/en/"><b>xfdefrag.app/en</b></a></p>

## Features

XFDefrag puts the files on USB sticks, SD cards, external disks and disk images into one piece each. It
is most useful when a large file, such as an `.img` or `.iso` image or a virtual disk, has to be in a
single piece.

- **exFAT, FAT32 and NTFS**: the three file systems are supported, on Windows, macOS and Linux, without
  installing any other driver. NTFS is supported since v1.8, except for copying files. Since v1.5, FAT12 and
  FAT16 drives are no longer defragmented. The app says why and can format them.
  [v1.4.0](https://github.com/dsancalm/xfdefrag/releases/tag/v1.4.0) still supports them.
- **Protection against interruptions**: every move is written to a journal before it is made. The
  journal is kept on the computer and on the drive itself, in a hidden file or, on NTFS, inside the log of
  Windows. If the job is interrupted, the files stay intact and **Repair now** leaves the drive clean,
  also on another computer. Jobs interrupted with v1.3 can be recovered too.
- **Checked copies**: every copy is read back and compared with the original. At the end, the
  structure of the drive is checked.
- **A plan first**: the work is calculated without writing to the drive and shown for review before
  it starts.
- **Gathered free space**: optionally, the free space is gathered into fewer, larger gaps.
- **Copying in one piece**: one or more files can be copied to the drive, each in a single block. A
  file goes in the smallest gap that holds it and, if several are the same size, in the one closest to
  the start of the drive. When only one file is copied, the gap can also be chosen on the map. Since
  v1.6.4, several files form a queue that is copied from largest to smallest, and the app says before
  starting which ones do not fit in one piece.
- **Formatting**: the app can create a new, empty exFAT, FAT32 or, since v1.8, NTFS file system on the
  drive, with clusters from 1 KB to 1 MB. FAT32 and NTFS go up to 64 KB, and FAT32 needs at least 65,525
  clusters, so only the sizes that fit are offered. The default is 64 KB, and 4 KB on NTFS. This also
  converts a drive from one file system to another, including FAT12 and FAT16 ones. The volume is formatted without changing the partition table, and the boot area is written
  last. If formatting is interrupted, the drive still appears in the list and can be formatted again.
- **No sleep while working**: the app keeps the computer from going to sleep because of inactivity
  while it works. The screen can turn off (on Xfce it stays on), and closing the lid still suspends the
  computer. On some Linux desktops, the Suspend option asks for confirmation or does nothing until the
  job ends.
- **Care with drives from Windows**: an NTFS drive is analyzed but not changed if Windows is hibernated on it, was
  shut down with fast startup, or left changes unfinished or restore points on it. The app explains what
  to do in each case. Drives encrypted with BitLocker and the
  dynamic disks of Windows are not supported.
- **Folders**: exFAT and NTFS folders are defragmented too. FAT32 folders are left where they are, because
  moving them would mean rewriting the `..` entries of their subfolders.
- ***NoFatChain* flag**: on exFAT, contiguous files are marked with this flag.
- **Notice for SSDs and cards**: when it is certain that the drive has no moving parts (an SSD, an NVMe
  drive or an SD card in a built-in reader), the app points out that fragmentation does not slow it down
  and that defragmenting it only helps if files are needed in one piece. On Linux, almost no USB drive
  can be told apart from a hard disk, so the notice is not shown for them.
- **Language and theme**: the app is shown in English or Spanish, with a light or dark theme, following
  the system settings.

## Installation

Every version published in [Releases](https://github.com/dsancalm/xfdefrag/releases) includes the app
ready to use. The following table shows the file for each system.

| System                                    | File                                 |
|-------------------------------------------|--------------------------------------|
| Windows 10 or 11, 64-bit, since v1.9.0    | `xfdefrag-gui-windows-x86_64.exe`    |
| Linux x86_64                              | `xfdefrag-gui-linux-x86_64.AppImage` |
| Linux 64-bit ARM (aarch64)                | `xfdefrag-gui-linux-arm64.AppImage`  |
| macOS 11 or later (Apple Silicon, Intel)  | `xfdefrag-gui-macos-universal.dmg`   |

<a href="https://slint.dev"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/made-with-slint-dark.svg"><img src=".github/assets/made-with-slint-light.svg" alt="#MadeWithSlint" height="64"></picture></a>

### Windows

The app is a single portable `.exe` file. It is not installed, it needs no other program and it can be
kept in any folder. It is not signed with a certificate, so the first time Windows may show the message
"Windows protected your PC". To open it, click **More info** and then **Run anyway**.

When you choose a drive, Windows asks for administrator permission to open it. The rest of the app runs
without that permission. While the drive is open no other program can use it, so first close the files and
windows you have open on it. The app cannot work on the drive where Windows is installed, which is not in
the list, or on the drive the app itself is running from.

### macOS

Open the `.dmg` and drag XFDefrag to Applications. The app is not signed with an Apple certificate, so
macOS does not let you open it the first time. To allow it, close the warning, go to **System Settings ›
Privacy & Security**, scroll down to the message about XFDefrag and click **Open Anyway**. Since macOS 15
(Sequoia), Control-click › Open is no longer enough. You can also remove the quarantine flag with the
following command:

```sh
xattr -dr com.apple.quarantine /Applications/XFDefrag.app
```

### Linux

You need a distribution with glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36 or newer), udisks2
and a polkit agent, which is the part of the desktop that asks for the password. Almost all desktops
include the last two. Run the app with the following commands:

```sh
chmod +x xfdefrag-gui-linux-x86_64.AppImage
./xfdefrag-gui-linux-x86_64.AppImage
```

The AppImage needs FUSE, specifically the `fusermount3` or `fusermount` program, which almost all
desktops include. `libfuse2` is not needed. If the message `No suitable fusermount binary found` appears
when you open it, install the `fuse3` package (`sudo apt install fuse3` or `sudo dnf install fuse3`). You
can also run it without FUSE with `./xfdefrag-gui-linux-x86_64.AppImage --appimage-extract-and-run`.

Without udisks2 or a polkit agent the app cannot open drives, but it can open disk images. The windows
for choosing files are those of the desktop. They are opened with `xdg-desktop-portal`, which almost all
desktops include, or with the `zenity` program if it is not available.

### Checking the downloads

Every version also includes a `SHA256SUMS` file to check the downloads with:

```sh
curl -LO https://github.com/dsancalm/xfdefrag/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS         # Linux
shasum -a 256 -c --ignore-missing SHA256SUMS     # macOS
```

On Windows, the following PowerShell command shows the checksum, to compare with the one in the
`SHA256SUMS` file of the same version:

```powershell
Get-FileHash xfdefrag-gui-windows-x86_64.exe
```

### Terminal program (deprecated)

v1.3.0 is the last version that includes the terminal program (CLI). It is still available in the
[v1.3.0 release](https://github.com/dsancalm/xfdefrag/releases/tag/v1.3.0), with its documentation (in
Spanish) in the [v1.3.0 README](https://github.com/dsancalm/xfdefrag/blob/v1.3.0/README.md), but it is no
longer updated. Since v1.4, only the app is published.

## Usage

> **Make a backup before using the app.** XFDefrag never leaves a file partly moved, but drives do fail.

To defragment a drive, follow these steps:

1. Connect the drive and choose it in the list. The system asks once for permission to use it. You can
   also open a disk image with **Open a disk image…**.
2. Review the analysis, which is done without writing anything and shows the map and the files in pieces.
3. Click **Defragment…**, review the plan and click **Defragment now**. To gather the gaps as well, first
   tick **Also gather the free space**.
4. See the result, which compares before and after.

You can stop the job at any time and carry on later. **Stop** first finishes the file being moved, so
that no work is lost, and shows how long is left. **Stop now** does not wait and leaves the file where it
was.

From the analysis you can also copy files to the drive (**Copy files in one piece…**) or erase it and
leave it empty (**Format…**). On an NTFS drive, files are copied with the system and the drive is
defragmented afterwards. macOS can only read NTFS drives, but the app defragments and formats them there
too.

## Documentation

- [How it works](docs/en/how-it-works.md): how files are moved without losing data, and how this is
  tested.
- [Recovery after an interruption](docs/en/recovery.md): what **Repair now** does and where the journal is
  kept.
- [Releases](https://github.com/dsancalm/xfdefrag/releases): changes in each version (in Spanish).
- [Documentation index](docs/README.md) (in Spanish): the other documents, for those who want to change
  the code.

## Help

The [FAQ](https://xfdefrag.app/en/#preguntas) on the website answers the most common
questions. For anything else, or to report a bug, open an
[issue](https://github.com/dsancalm/xfdefrag/issues).

## Contributing

Contributions from other people are welcome. Read the [contributing guide](.github/CONTRIBUTING.md) (in
Spanish) before opening an issue or a pull request. Everyone who takes part in the project must follow the
[code of conduct](.github/CODE_OF_CONDUCT.md) (in Spanish).

## License

XFDefrag is distributed under the MIT License. The full text is in [LICENSE](LICENSE) and covers all of
XFDefrag's code.

The icons of the app and the website are from [Lucide](https://lucide.dev), under the ISC License. Some
come from Feather, under the MIT License, and their text is in
[web/img/LICENSE-lucide.txt](web/img/LICENSE-lucide.txt). The GitHub logo is from Octicons, also under the
MIT License.

The window is made with [Slint](https://slint.dev), which is included in the downloads under its
*Royalty-free Desktop, Mobile, and Web Applications 2.0* license. It is not a free software license. It
allows Slint to be distributed inside a desktop app such as this one, but not on its own or in embedded
systems. Slint is also available under the GPL-3.0 and under a commercial license. What its license
requires, and where that is met, is explained in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md#slint-qué-licencia-se-usa) (in Spanish).

On the first screen of the app, the **Licenses** button shows the copyright notices and licenses of the
icons, fonts and Rust libraries that are included. The AppImage also shows those of the few system
libraries that ship with it (the X11 and keyboard ones, from Ubuntu), with the address of the source code
of each one. On macOS it shows those of Skia, which draws the window. The full list, with the ones for
Linux and for macOS, is in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
