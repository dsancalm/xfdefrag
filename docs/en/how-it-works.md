# How XFDefrag works

[Español](../como-funciona.md) · **English**

XFDefrag reads the file system directly from the device. The app unmounts the drive before writing and
mounts it again when it is done with it, if it is healthy. On Windows it locks the drive, so that no other
program can use it, and Windows reads it again when the app is done with it. The location of the data is only changed by an
atomic operation, the *move*, which has the following steps:

1. The intention is recorded in the journal, on the computer and on the volume.
2. The data is copied to free clusters, the new FAT chain is written and those clusters are marked as in
   use.
3. The device cache is flushed (barrier) and, optionally, the copy is read back and compared.
4. The *commit* is made: a single directory or FAT entry changes to point to the copy.
5. The device cache is flushed again.
6. The old clusters are freed.

Until step 4, the file points to its original data, which is still intact. After that it points to the
copy, which is already completely written. For this reason, an interruption at any moment leaves every
file intact.

The planner places each fragmented file in the cheapest gap that contains only free clusters or clusters
of the file itself. If there is none, the clusters of other files are moved out of the cheapest area. The
pieces of fragmented files are moved one by one, while contiguous files are always moved whole and are
never fragmented. If gathering the free space was requested, the contiguous files are moved towards the
start of the drive at the end, to gather it into larger gaps (consolidation).

[Recovery after an interruption](recovery.md) has its own document.

## NTFS

On NTFS the steps are the same, and what changes in the *commit* is the file's record in the master file
table (`$MFT`), which holds the list of pieces of the file. Each record that has to change is changed in a
move of its own, because only one can be written without the risk of leaving it half done. Compressed,
sparse and encrypted files and alternate data streams are moved without opening them, so their content
does not change. The system's own files, such as `$MFT`, stay where they are.

Windows writes what it is about to change in a log (`$LogFile`). The app does not touch a volume whose log
has something pending. If it has nothing, it is emptied before starting, because it would describe files
that are no longer in the same place. When Windows opens the drive, it starts the log again.

## Formatting

A format writes the tables of an empty file system and leaves the boot area for the end. The old data is
not erased, although it can no longer be reached from the system. The NTFS tables are written by
XFDefrag's own code, made from the public documentation of the format.

## Tests

The tests format images with the system's `mkfs` and fragment them by writing through the operating
system's driver. After each run of the engine they check that `fsck` finds no errors, that the SHA-256 of
every file matches and that an independent reader (`fsinspect.py`) finds no fragmentation. They also
simulate power cuts in the middle of a write. For NTFS, Windows creates the volumes and, once the app has
worked on them, checks them with `chkdsk` and compares every file. On Windows, these tests are also repeated on mounted volumes
with the three file systems. The
[contributing guide](../../.github/CONTRIBUTING.md#ejecutar-las-pruebas) (in Spanish) explains how to run them.
