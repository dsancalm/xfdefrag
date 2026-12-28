# SPDX-License-Identifier: MIT
# The parts of tests/ntfs.py that need Windows:
#   ntfs.ps1 make DIR    makes the volumes (virtual disks) the engine works on
#   ntfs.ps1 check DIR   says whether they are still right
param([string]$what, [string]$dir)
$ErrorActionPreference = "Stop"
$py = "$PSScriptRoot\ntfs.py"
$dir = (New-Item -Force -ItemType Directory $dir).FullName
$failed = @()

function Files { python $py @args; if ($LASTEXITCODE) { throw "ntfs.py $args" } }
function Disk($text) {
  $text | Set-Content -Encoding ascii "$env:TEMP\diskpart.txt"
  diskpart /s "$env:TEMP\diskpart.txt" | Out-Null
  if ($LASTEXITCODE) { throw "diskpart: $text" }
}
function Make($name, $mb, $format) {
  Disk "create vdisk file=$dir\$name.vhd maximum=$mb type=fixed`nselect vdisk file=$dir\$name.vhd`nattach vdisk`nconvert mbr`ncreate partition primary`nformat $format quick label=LAB`nassign letter=V"
}
function Attach($name) {
  Disk "select vdisk file=$dir\$name.vhd`nattach vdisk"
  Start-Sleep 2
  if (-not (Test-Path V:\)) {
    $n = (Get-DiskImage "$dir\$name.vhd").Number
    Set-Partition -DiskNumber $n -PartitionNumber 1 -NewDriveLetter V
    Start-Sleep 2
  }
}
function Detach($name) { Disk "select vdisk file=$dir\$name.vhd`ndetach vdisk" }

# chkdsk ends with 0 only if it finds nothing to correct
function Check($name, $when) {
  $out = chkdsk V: /f /x
  $code = $LASTEXITCODE
  Write-Host "$name, ${when}: chkdsk $code"
  if ($code) { $out | Where-Object { $_ -notmatch 'Progress|^\s*$' } | Out-Host }
  $code
}
function Fail($text) { Write-Host "::error::$text"; $script:failed += $text }

if ($what -eq "make") {
  Make "4K" 600 "fs=ntfs"
  fsutil usn createjournal m=8388608 a=1048576 V:
  Files fill V:\
  Files hard V:\
  Files sums V:\ "$dir\4K.json"
  if (Check "4K" "as Windows made it") { throw "the volume to start from is not right" }
  Detach "4K"
  foreach ($u in "512", "64K") {
    Make $u 300 "fs=ntfs unit=$u"
    Files fill V:\
    Files sums V:\ "$dir\$u.json"
    Detach $u
  }
  Make "empty" 100 "fs=exfat"
  Detach "empty"
  exit 0
}

foreach ($name in "4K", "512", "64K", "recovered", "cut") {
  $want = if (Test-Path "$dir\$name.json") { $name } else { "4K" }
  Attach $name
  python $py compare V:\ "$dir\$want.json"
  if ($LASTEXITCODE) { Fail "${name}: the files are not as they were" }
  $code = Check $name "after the engine"
  # the one that was cut and nobody recovered may have clusters marked as used
  # that no file has, and Windows frees them
  if ($name -eq "cut") { $code = Check $name "again" }
  if ($code) { Fail "${name}: chkdsk found errors" }
  python $py compare V:\ "$dir\$want.json"
  if ($LASTEXITCODE) { Fail "${name}: the files are not as they were after chkdsk" }
  Detach $name
}
foreach ($file in Get-ChildItem "$dir\format-*.vhd") {
  $name = $file.BaseName
  Attach $name
  if (Check $name "formatted") { Fail "${name}: chkdsk found errors" }
  $label = (Get-Volume -DriveLetter V).FileSystemLabel
  if ($label -ne "Año $($name -replace 'format-')") { Fail "${name}: its name is $label" }
  Files fill V:\
  Files sums V:\ "$dir\now.json"
  Detach $name
  Attach $name
  Files compare V:\ "$dir\now.json"
  if (Check $name "with files") { Fail "${name}: chkdsk found errors with files" }
  Detach $name
}
if ($failed) { exit 1 }
exit 0
