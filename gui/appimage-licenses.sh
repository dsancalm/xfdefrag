#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# The system libraries that the AppImage carries and their licences, which the
# app shows (src/notices.rs).
#
#   appimage-licenses.sh collect        before packaging (Cargo.toml,
#                                       before-packaging-command): writes
#                                       target/appimage/{lib,share}, which go
#                                       to usr/lib and usr/share
#   appimage-licenses.sh check APPDIR   fails if a library of an extracted
#                                       AppImage has no licence in it
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# What winit opens with dlopen on X11 and a system may lack (linuxdeploy does
# not see them, and without the first two the window does not open), and then
# what those need. Another one that linuxdeploy adds shows up in the check;
# Cargo.toml (excluded-libraries) leaves out the ones that only libraries of the
# system need (libfreetype, libxcb), which may ask for newer ones.
LIBS=(libxkbcommon.so.0 libxkbcommon-x11.so.0 libXcursor.so.1 libXi.so.6
	libxcb-xkb.so.1 libXext.so.6 libXfixes.so.3 libXrender.so.1)

collect() {
	[ "$(uname)" = Linux ] || return 0
	cd "$(dirname "${BASH_SOURCE[0]}")"
	local out=target/appimage lib=/usr/lib/$(uname -m)-linux-gnu packages f p
	rm -rf "$out"
	mkdir -p "$out/lib" "$out/share/doc"
	cp -L "${LIBS[@]/#/$lib/}" "$out/lib"
	# the parts of the AppImage itself: its runtime (static, with libfuse,
	# squashfuse, musl, mimalloc, zlib and zstd) and AppRun
	for f in licenses/appimage/*.txt; do
		install -Dm644 "$f" "$out/share/doc/$(basename "$f" .txt)/copyright"
	done
	mapfile -t packages < <(dpkg-query -S "${LIBS[@]/#/$lib/}" | sed 's/:.*//' | sort -u)
	for p in "${packages[@]}"; do
		install -Dm644 "/usr/share/doc/$p/copyright" "$out/share/doc/$p/copyright"
	done
	# where the source code of each package is: package, source, version (address)
	{
		cat licenses/appimage/sources
		dpkg-query -W -f '${Package} ${source:Package} ${source:Version} (https://launchpad.net/ubuntu/+source/${source:Package}/${source:Version})\n' "${packages[@]}"
	} >"$out/share/doc/sources.txt"
	# cargo-packager 0.11.8 downloads AppRun with mode 0764, which appimagetool
	# rejects (others could not run it); it uses the one it finds in its cache
	f=${XDG_CACHE_HOME:-$HOME/.cache}/.cargo-packager/AppImage/AppRun-$(uname -m)
	mkdir -p "${f%/*}"
	[ -e "$f" ] || curl -fsSL -o "$f" "https://github.com/tauri-apps/binary-releases/releases/download/apprun-old/${f##*/}"
	chmod 755 "$f"
}

check() {
	local doc=$1/usr/share/doc
	[ -s "$doc/sources.txt" ] || { echo "the AppImage has no usr/share/doc/sources.txt" >&2; return 1; }
	# a notice that only points to the text of its licence is not enough
	if grep -r /usr/share/common-licenses/ "$doc" --include=copyright >&2; then
		echo "these licences refer to a text that the AppImage does not carry" >&2
		return 1
	fi
	find "$1/usr/lib" -type f -printf '%f\n' | sort -u >"$tmp/files"
	# "package: path" of every installed file with one of those names
	sed 's|^|*/|' "$tmp/files" | xargs -d '\n' dpkg-query -S 2>/dev/null | grep -v '^diversion ' >"$tmp/owners" || true
	(cd "$doc" && find . -name copyright -size +0 | cut -d/ -f2) >"$tmp/licensed"
	# by source package: one licence covers all the packages of a source
	awk '
		FILENAME ~ /sources/  { source[$1] = $2; next }
		FILENAME ~ /licensed/ { if ($1 in source) ok[source[$1]] = 1; next }
		FILENAME ~ /owners/   { pkg = $1; sub(/[:,].*/, "", pkg); name = $NF; sub(/.*\//, "", name)
		                        by[name] = pkg; if (source[pkg] in ok) good[name] = 1; next }
		!($1 in good) { print "no licence in the AppImage for " $1 " (package: " ($1 in by ? by[$1] : "unknown") ")"; bad = 1 }
		END { exit bad }
	' "$doc/sources.txt" "$tmp/licensed" "$tmp/owners" "$tmp/files" >&2
}

case ${1-} in
	collect) collect ;;
	check) check "$2" ;;
	*) echo "usage: $0 collect | check APPDIR" >&2; exit 2 ;;
esac
