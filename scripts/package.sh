#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Linux ]]; then
    echo 'This packaging script requires Linux.' >&2
    exit 1
fi
if [[ $# -gt 1 || (${1:-} != "" && $1 != --all) ]]; then
    echo 'Usage: scripts/package.sh [--all]' >&2
    exit 2
fi
if ! command -v cargo >/dev/null && [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
    export PATH="${HOME}/.cargo/bin:$PATH"
fi
command -v jq >/dev/null || { echo 'Install jq to generate third-party notices.' >&2; exit 2; }
if [[ -z ${OXIDE_BIN:-} ]]; then
    scripts/build.sh
fi
binary=${OXIDE_BIN:-"${CARGO_TARGET_DIR:-target}/release/oxide"}
version=$("$binary" --version | cut -d' ' -f2)
[[ $version =~ ^[0-9][0-9A-Za-z.+-]*$ ]] || { echo 'Invalid Oxide version.' >&2; exit 2; }
release="oxide-$version-linux-$(uname -m)"
out=${OXIDE_PACKAGE_DIR:-dist}
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/$release/docs" "$stage/packages"
install -m755 "$binary" "$stage/$release/oxide"
install -m644 LICENSE README.md config.example.toml "$stage/$release/"
install -m644 docs/*.md "$stage/$release/docs/"
host=$(rustc -vV | awk '/^host:/{print $2}')
mkdir -p "$stage/$release/third-party"
cargo metadata --locked --format-version=1 --filter-platform "$host" > "$stage/metadata.json"
jq -r '.packages[] | select(.source != null) |
    [.name, .version, (.license // "See source"), .manifest_path] | @tsv' "$stage/metadata.json" |
while IFS=$'\t' read -r name dependency_version license manifest; do
    printf '%s %s · %s\n' "$name" "$dependency_version" "$license"
    shopt -s nullglob
    for notice in "${manifest%/*}"/LICENSE* "${manifest%/*}"/LICENCE* "${manifest%/*}"/COPYING* "${manifest%/*}"/NOTICE*; do
        [[ -f "$notice" ]] || continue
        install -Dm644 "$notice" "$stage/$release/third-party/$name-$dependency_version/${notice##*/}"
    done
done > "$stage/$release/third-party/licenses.txt"
tar -C "$stage" -czf "$stage/packages/$release.tar.gz" "$release"

if [[ ${1:-} == --all ]]; then
    scripts/package-linux-desktop.sh "$stage/$release" "$stage/packages" "$version"
fi

mkdir -p "$out"
for package in "$stage/packages/"*; do
    name=${package##*/}
    cp -p "$package" "$out/$name"
    (cd "$out" && sha256sum "$name" > "$name.sha256")
    printf '%s/%s\n' "$out" "$name"
done
