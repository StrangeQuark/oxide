#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Linux ]]; then
    echo 'This packaging script requires Linux.' >&2
    exit 1
fi
if ! command -v cargo >/dev/null && [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
    export PATH="${HOME}/.cargo/bin:$PATH"
fi
command -v jq >/dev/null || { echo 'Install jq to generate third-party notices.' >&2; exit 2; }
scripts/build.sh
binary=${OXIDE_BIN:-"${CARGO_TARGET_DIR:-target}/release/oxide"}
version=$("$binary" --version | cut -d' ' -f2)
release="oxide-$version-linux-$(uname -m)"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/$release/docs" "dist"
install -m755 "$binary" "$stage/$release/oxide"
install -m644 LICENSE README.md config.example.toml "$stage/$release/"
install -m644 docs/*.md "$stage/$release/docs/"
host=$(rustc -vV | awk '/^host:/{print $2}')
mkdir -p "$stage/$release/third-party"
cargo metadata --locked --format-version=1 --filter-platform "$host" > "$stage/metadata.json"
jq -r '.packages[] | select(.source != null) |
    [.name, .version, (.license // "See source"), .manifest_path] | @tsv' "$stage/metadata.json" |
while IFS=$'\t' read -r name version license manifest; do
    printf '%s %s · %s\n' "$name" "$version" "$license"
    shopt -s nullglob
    for notice in "${manifest%/*}"/LICENSE* "${manifest%/*}"/LICENCE* "${manifest%/*}"/COPYING* "${manifest%/*}"/NOTICE*; do
        [[ -f "$notice" ]] || continue
        install -Dm644 "$notice" "$stage/$release/third-party/$name-$version/${notice##*/}"
    done
done > "$stage/$release/third-party/licenses.txt"
tar -C "$stage" -czf "dist/$release.tar.gz" "$release"
(cd dist && sha256sum "$release.tar.gz" > "$release.tar.gz.sha256")
printf 'dist/%s.tar.gz\n' "$release"
