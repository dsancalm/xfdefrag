#!/bin/sh
# SPDX-License-Identifier: MIT
# Builds the xfdefrag CLI from the repository root and puts it where Tauri
# looks for the program it ships inside the app:
# src-tauri/binaries/xfdefrag-<target triple>.
#
# Tauri runs this before "tauri dev" and "tauri build" and passes the target
# in TAURI_ENV_TARGET_TRIPLE; by hand it builds for this machine.
# "tauri build --target universal-apple-darwin" gets an arm64 + x86_64 CLI.
#
# With XFDEFRAG_CLI set to the path of a CLI already built (the release
# workflow uses the static Linux one), it copies that one instead.
set -eu
gui=$(cd "$(dirname "$0")/.." && pwd)
root=$(cd "$gui/.." && pwd)
host=$(rustc -vV | sed -n 's/^host: //p')
triple=${TAURI_ENV_TARGET_TRIPLE:-$host}
cli=$root/xfdefrag

if [ -n "${XFDEFRAG_CLI:-}" ]; then
	cli=$XFDEFRAG_CLI
elif [ "$triple" = universal-apple-darwin ]; then
	make -C "$root" universal
elif [ "$triple" = "$host" ]; then
	make -C "$root"
else
	echo "cli.sh: can only build the CLI for $host or universal-apple-darwin, not $triple" >&2
	exit 1
fi
mkdir -p "$gui/src-tauri/binaries"
cp "$cli" "$gui/src-tauri/binaries/xfdefrag-$triple"
if [ "$triple" = universal-apple-darwin ]; then
	# Tauri builds each architecture on its own first, and each build wants
	# its own name; the universal CLI serves both.
	for arch in aarch64 x86_64; do
		cp "$cli" "$gui/src-tauri/binaries/xfdefrag-$arch-apple-darwin"
	done
fi
