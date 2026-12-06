#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
target=${CARGO_TARGET_DIR:-target}
if [[ "$target" != /* ]]; then target="$root/$target"; fi
binary=${OXIDE_BIN:-"$target/release/oxide"}
if [[ ! -x "$binary" ]]; then
    "$root/scripts/build.sh"
fi
exec "$binary" "$@"
