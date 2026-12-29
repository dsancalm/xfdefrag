# Recovery after an interruption

[Español](../recuperacion.md) · **English**

The drive is marked as *dirty* for the whole job. If the job is interrupted because the power goes out,
the drive is unplugged or the app is force-closed, **Repair now** is offered when the drive is opened
again. It does the following:

1. It undoes the last *commit* if it was only partly written.
2. It frees the clusters in the journal that no longer belong to any file.
3. It synchronizes the copies of the FAT again and marks the drive as clean.

The journal is applied even if the system marked the drive as clean after the interruption. This happens
on macOS and Windows, which mount the drive when it is plugged in again. In that case, the last step is only undone
if it is still as the job left it. If the system has already changed it, it is left as it is and the whole
drive is checked. During the repair the drive is marked as dirty again, in case there is another
interruption.

## Stopping the job

**Stop** finishes placing the file being moved and does not start another one. **Stop now**, or closing
the app, abandons the move in progress and the file stays where it was, unless the change was already being
written, in which case it is completed. Either way, nothing is left unfinished.

## Where the journal is kept

The journal is kept in two places, in the same format as in v1.3:

- **On the computer**: in `~/.xfdefrag` on both Linux and macOS, and in `%USERPROFILE%\.xfdefrag`
  on Windows. Versions before 1.2 kept it in
  `~/.local/state/xfdefrag` (or `$XDG_STATE_HOME/xfdefrag`) on Linux and in
  `~/Library/Application Support/xfdefrag` on macOS. If one of those versions left a journal there after an
  interruption, **Repair now** finds it too and deletes it when it finishes.
- **On the drive**: in `XFDEFRAG.JNL`, a hidden system file in the root folder. It takes at least 256 KiB
  and up to 4 MiB depending on the size of the volume, or one whole cluster, of 16 MiB at most, on volumes
  with large clusters. It is created at the start, in the free gap closest to the end of the volume, which
  is the area that defragmenting uses last, and deleted at the end. On NTFS no file is created. The journal
  takes the same space inside the log of Windows (`$LogFile`), which is empty during the job.

If the drive is unplugged during the job and connected to another computer, **Repair now** uses the copy on
the drive. This copy is no longer valid if Windows opens the NTFS drive first, because it starts the log again.
It is not created if there is not enough free space, or if the root folder already has a
file of the user's with that name, which is not touched. In those cases there is only the journal on the
computer.

A job with this copy may be recovered on another computer and the drive interrupted again afterwards. The
journal left on the first computer is then out of date. **Repair now** does not apply it and asks for the
drive to be repaired, or recovered on the computer that ran the last job.

On an NTFS drive marked as dirty, that situation cannot be told from another system having opened the drive.
**Repair now** then uses the journal on the computer, only if the last change is as the journal says, and leaves
the drive marked as dirty. Afterwards, it has to be checked with `chkdsk`.

## Drives that the app cannot repair

If the drive is marked as dirty and there is no journal, the system has to repair it: with `fsck` on Linux,
with First Aid on macOS or with `chkdsk` on Windows. The first two cannot fully repair NTFS, so an NTFS drive has to be plugged into a
Windows computer and checked with `chkdsk`.
