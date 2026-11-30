#!/usr/bin/env bash
set -euo pipefail

here="$(cd -- "$(dirname -- "$0")" && pwd)"
repo="$(cd -- "$here/../.." && pwd)"
version="${1:-v0.9.5}"
case "$version" in
    v0.8.2|v0.9.5) ;;
    *) echo "Supported Herdr versions are v0.8.2 and v0.9.5." >&2; exit 2 ;;
esac
checkout="${2:-$repo/ref/herdr}"
output="$repo/target/herdr-clipboard/$version"
source_dir="$(mktemp -d "${TMPDIR:-/tmp}/feedr-herdr.XXXXXXXX")"
trap 'rm -rf -- "$source_dir"' EXIT

git -C "$checkout" archive "$version" | tar -x -C "$source_dir"
(
    cd -- "$source_dir"
    git apply "$here/clipboard-$version.patch"
    cp "$here/clipboard_bridge.rs" src/feedr_clipboard.rs
    cargo build --locked --bin herdr --target-dir "$output/build"
)
install -m 755 "$output/build/debug/herdr" "$output/herdr"
printf '%s\n' "$output/herdr"
