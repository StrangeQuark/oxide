#!/usr/bin/env bash
set -euo pipefail

out=$(realpath "$1")
version=$2
release="oxide-$version-linux-x86_64"
deb_version=${version/-/~}
deb="$out/oxide_${deb_version}_amd64.deb"
appimage="$out/$release.AppImage"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT

for package in "$out/$release.tar.gz" "$deb" "$appimage"; do
    (cd "$out" && sha256sum --check "${package##*/}.sha256")
done

tar -xzf "$out/$release.tar.gz" -C "$scratch"
binary="$scratch/$release/oxide"
[[ $("$binary" --version) == "Oxide $version" ]]

[[ $(dpkg-deb -f "$deb" Package) == oxide ]]
[[ $(dpkg-deb -f "$deb" Architecture) == amd64 ]]
[[ $(dpkg-deb -f "$deb" Version) == "$deb_version" ]]
dpkg-deb -x "$deb" "$scratch/deb"
cmp "$binary" "$scratch/deb/usr/bin/oxide"
[[ $("$scratch/deb/usr/bin/oxide" --version) == "Oxide $version" ]]

# Use extraction so the package can be tested on runners without a FUSE mount.
[[ $("$appimage" --appimage-extract-and-run --version) == "Oxide $version" ]]
(cd "$scratch" && "$appimage" --appimage-extract > /dev/null)
cmp "$binary" "$scratch/squashfs-root/usr/bin/oxide"

id=io.github.strangequark.oxide
for root in "$scratch/deb" "$scratch/squashfs-root"; do
    desktop-file-validate "$root/usr/share/applications/$id.desktop"
    [[ -s "$root/usr/share/icons/hicolor/scalable/apps/$id.svg" ]]
    [[ -s "$root/usr/share/doc/oxide/third-party/licenses.txt" ]]
done
