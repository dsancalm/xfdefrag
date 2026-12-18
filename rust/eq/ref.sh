#!/bin/sh
# Build the C reference (the v1.3.0 CLI) for rust/eq, in a temporary git
# worktree outside the repository, and print the binary's path.
#
#   rust/eq/ref.sh [REV]     REV: tag or commit (default v1.3.0, or 240a191,
#                            which is 1.3.0, while that tag does not exist)
# The binary goes to $EQ_DIR/bin/xfdefrag-REV (EQ_DIR as in eq.py).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
rev=${1:-}
if [ -z "$rev" ]; then
	if git -C "$repo" rev-parse -q --verify "refs/tags/v1.3.0" >/dev/null; then
		rev=v1.3.0
	else
		rev=240a191
	fi
fi
git -C "$repo" rev-parse -q --verify "$rev^{commit}" >/dev/null || {
	echo "ref.sh: no such revision: $rev" >&2
	exit 1
}
eq_dir=${EQ_DIR:-/tmp/claude-0/-home-user/f2ca5e42-a51b-5602-84f6-708cc7a25a8d/scratchpad/eq}
out="$eq_dir/bin/xfdefrag-$rev"
mkdir -p "$eq_dir/bin"
wt=$(mktemp -d "${TMPDIR:-/tmp}/xfdefrag-ref.XXXXXX")
cleanup() { git -C "$repo" worktree remove --force "$wt" >/dev/null 2>&1 || rm -rf "$wt"; }
trap cleanup EXIT
git -C "$repo" worktree add --detach "$wt" "$rev" >/dev/null 2>&1
make -C "$wt" xfdefrag >/dev/null
cp "$wt/xfdefrag" "$out.tmp"
mv "$out.tmp" "$out"
echo "$out"
