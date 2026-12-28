$L = "$PWD\lab-ntfs"; $w = "D:\ntfs"; New-Item -Force -ItemType Directory $w | Out-Null
$env:PYTHONIOENCODING = "utf-8"
function dp($t) { $t | Set-Content -Encoding ascii "$w\dp.txt"; diskpart /s "$w\dp.txt" | Out-Host; if ($LASTEXITCODE) { throw "diskpart" } }
function attach($f) { dp "select vdisk file=$f`nattach vdisk"; Start-Sleep 3
  if (-not (Test-Path V:\)) { $n = (Get-DiskImage $f).Number; Set-Partition -DiskNumber $n -PartitionNumber 1 -NewDriveLetter V; Start-Sleep 2 } }
function detach($f) { dp "select vdisk file=$f`ndetach vdisk" }
function check($t) { Write-Host "=== chkdsk /f: $t"; chkdsk V: /f /x | Where-Object { $_ -notmatch 'percent|Progress|^\s*$' } | Out-Host; Write-Host "=== chkdsk code $LASTEXITCODE ($t)" }
function same($t) { python "$L\mk.py" sums V:\ > "$w\now.txt"; $d = Compare-Object (Get-Content "$w\want.txt") (Get-Content "$w\now.txt"); if ($d) { Write-Host "=== HASHES DIFFER ($t)"; $d | Select-Object -First 8 | Out-Host } else { Write-Host "=== hashes equal ($t)" } }

dp "create vdisk file=$w\a.vhd maximum=600 type=fixed`nselect vdisk file=$w\a.vhd`nattach vdisk`nconvert mbr`ncreate partition primary`nformat fs=ntfs quick label=LAB`nassign letter=V"
fsutil usn createjournal m=8388608 a=1048576 V:
python "$L\mk.py" fill V:\ ; python "$L\extra.py" V:\
if ($LASTEXITCODE) { throw "extra" }
python "$L\mk.py" sums V:\ > "$w\want.txt"; (Get-Content "$w\want.txt").Count
fsutil fsinfo ntfsinfo V:
defrag V: /A /V
check "Windows volume, before"
detach "$w\a.vhd"; Copy-Item "$w\a.vhd" "$w\orig.vhd"

Write-Host "##### default: LogFile emptied"
python "$L\ntfslab.py" defrag "$w\a.vhd" --trace "$w\t.pkl"; if ($LASTEXITCODE) { throw "lab" }
attach "$w\a.vhd"; check "moved"; same "moved"; defrag V: /A /V
"escribir despues" | Set-Content V:\nuevo.txt; check "after writing"; detach "$w\a.vhd"

Write-Host "##### LogFile kept, everything shuffled"
Copy-Item "$w\orig.vhd" "$w\b.vhd"
python "$L\ntfslab.py" defrag "$w\b.vhd" --keep-log --shuffle
attach "$w\b.vhd"; check "kept log"; same "kept log"; detach "$w\b.vhd"

foreach ($m in "free", "torn") {
  Write-Host "##### power cut, no journal: $m"
  Copy-Item "$w\orig.vhd" "$w\c.vhd" -Force; python "$L\cut.py" "$w\c.vhd" "$w\t.pkl" $m
  attach "$w\c.vhd"; check "cut $m"; same "cut $m"; detach "$w\c.vhd"
}

foreach ($u in "512", "16K", "64K") {
  Write-Host "##### cluster $u"
  dp "create vdisk file=$w\u$u.vhd maximum=500 type=fixed`nselect vdisk file=$w\u$u.vhd`nattach vdisk`nconvert mbr`ncreate partition primary`nformat fs=ntfs quick unit=$u`nassign letter=V"
  python "$L\mk.py" fill V:\ 600 8; python "$L\mk.py" sums V:\ > "$w\want$u.txt"; detach "$w\u$u.vhd"
  python "$L\ntfslab.py" defrag "$w\u$u.vhd" --shuffle; attach "$w\u$u.vhd"; check "cluster $u"
  Copy-Item "$w\want.txt" "$w\want-main.txt"; Copy-Item "$w\want$u.txt" "$w\want.txt"; same "cluster $u"; Copy-Item "$w\want-main.txt" "$w\want.txt"; detach "$w\u$u.vhd"
}
exit 0
