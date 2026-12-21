#!/usr/bin/env bash
# SPDX-License-Identifier: MIT
# The licences of the system libraries that the AppImage carries (WebKitGTK,
# GTK...). linuxdeploy puts most of them in usr/share/doc/<package>/copyright;
# this adds what it leaves out. The app shows them (src-tauri/src/notices.rs).
#
#   appimage-licenses.sh collect        before bundling (beforeBundleCommand):
#                                       writes src-tauri/target/appimage-share,
#                                       which tauri.conf.json puts in usr/share
#   appimage-licenses.sh check APPDIR   fails if a library of an extracted
#                                       AppImage has no licence in it
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# libraries of /lib, which linuxdeploy does not find in dpkg
MISSED=(libbz2-1.0 libcap2 libdbus-1-3 libkeyutils1 liblzma5 libpcre3 libselinux1)

# the binary packages that own the files given (diversions left out)
owners() { dpkg-query -S "$@" 2>/dev/null | grep -v '^diversion ' | sed 's/: .*//' | tr ',' '\n' | sed 's/^ *//; s/:.*//' | sort -u; }

collect() {
	[ "$(uname)" = Linux ] || return 0
	cd "$(dirname "${BASH_SOURCE[0]}")"
	local out=src-tauri/target/appimage-share f p
	rm -rf "$out"
	mkdir -p "$out/doc"
	# the parts of the AppImage itself: its runtime (static, with libfuse,
	# squashfuse, musl, mimalloc, zlib and zstd), AppRun and the GTK hook
	for f in licenses/appimage/*.txt; do
		install -Dm644 "$f" "$out/doc/$(basename "$f" .txt)/copyright"
	done
	cp licenses/appimage/sources "$out/doc/sources.txt"
	if ! command -v dpkg-query >/dev/null; then
		echo "appimage-licenses: not Debian or Ubuntu, the AppImage will lack licences: do not publish it" >&2
		return 0
	fi
	# whole folders that linuxdeploy-plugin-gtk copies, without their licences
	local lib
	lib=/usr/lib/$(uname -m)-linux-gnu
	for p in "${MISSED[@]}" $(owners "$lib/gio/modules/*" "$lib/gdk-pixbuf-2.0/*" "$lib/girepository-1.0/*" /usr/share/glib-2.0/schemas/'*'); do
		if [ -e "/usr/share/doc/$p/copyright" ]; then
			install -Dm644 "/usr/share/doc/$p/copyright" "$out/doc/$p/copyright"
		fi
	done
	# the full texts that those files refer to
	mkdir "$out/common-licenses"
	find /usr/share/common-licenses -type f -exec cp -t "$out/common-licenses" {} +
	# where the source code of each package is: package, source, version (address).
	# A package with another name shows up in the check.
	dpkg-query -W -f '${Package} ${source:Package} ${source:Version} (https://launchpad.net/ubuntu/+source/${source:Package}/${source:Version})\n' \
		'lib*' 'gir1.2-*' 'glib-networking*' 'gsettings-desktop-schemas*' 'dconf-gsettings-backend*' |
		sort -u >>"$out/doc/sources.txt"
}

check() {
	local share=$1/usr/share f
	for f in common-licenses/LGPL-2.1 doc/sources.txt; do
		[ -s "$share/$f" ] || { echo "the AppImage has no usr/share/$f" >&2; return 1; }
	done
	# all but what is made while bundling
	find "$1/usr/lib" "$share/glib-2.0" -type f ! -name '*.cache' ! -name gschemas.compiled -printf '%f\n' | sort -u >"$tmp/files"
	# "package: path" of every installed file with one of those names
	sed 's|^|*/|' "$tmp/files" | xargs -d '\n' dpkg-query -S 2>/dev/null | grep -v '^diversion ' >"$tmp/owners" || true
	(cd "$share/doc" && find . -name copyright -size +0 | cut -d/ -f2) >"$tmp/licensed"
	# by source package: libgtk-3-0's licence also covers libgtk-3-common
	awk '
		FILENAME ~ /sources/  { source[$1] = $2; next }
		FILENAME ~ /licensed/ { if ($1 in source) ok[source[$1]] = 1; next }
		FILENAME ~ /owners/   { pkg = $1; sub(/[:,].*/, "", pkg); name = $NF; sub(/.*\//, "", name)
		                        by[name] = pkg; if (source[pkg] in ok) good[name] = 1; next }
		!($1 in good) { print "no licence in the AppImage for " $1 " (package: " ($1 in by ? by[$1] : "unknown") ")"; bad = 1 }
		END { exit bad }
	' "$share/doc/sources.txt" "$tmp/licensed" "$tmp/owners" "$tmp/files" >&2
}

case ${1-} in
	collect) collect ;;
	check) check "$2" ;;
	*) echo "usage: $0 collect | check APPDIR" >&2; exit 2 ;;
esac
