#!/usr/bin/env bash
set -euo pipefail

payload=$1
out=$2
version=$3
if [[ $(uname -m) != x86_64 ]]; then
    echo 'Oxide desktop packages currently target x86-64.' >&2
    exit 2
fi
for tool in curl dpkg-deb dpkg-shlibdeps desktop-file-validate file; do
    command -v "$tool" >/dev/null || { echo "Missing packaging tool: $tool" >&2; exit 2; }
done

stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
id=io.github.strangequark.oxide
desktop="packaging/linux/$id.desktop"
icon="packaging/linux/$id.svg"
desktop-file-validate "$desktop"

appdir="$stage/debian/oxide"
doc="$appdir/usr/share/doc/oxide"
install -Dm755 "$payload/oxide" "$appdir/usr/bin/oxide"
install -Dm644 "$desktop" "$appdir/usr/share/applications/$id.desktop"
install -Dm644 "$icon" "$appdir/usr/share/icons/hicolor/scalable/apps/$id.svg"
mkdir -p "$doc"
cp -r "$payload/"{README.md,config.example.toml,docs,third-party} "$doc/"
install -m644 "$payload/LICENSE" "$doc/copyright"

mkdir -p "$stage/debian" "$appdir/DEBIAN"
printf 'Source: oxide\n\nPackage: oxide\nArchitecture: any\nDescription: Native IDE for local coding agents\n' > "$stage/debian/control"
shlibs=$(cd "$stage" && dpkg-shlibdeps -O -e debian/oxide/usr/bin/oxide)
deb_version=${version/-/~}
cat > "$appdir/DEBIAN/control" <<CONTROL
Package: oxide
Version: $deb_version
Architecture: amd64
Section: editors
Priority: optional
Maintainer: Oxide contributors <StrangeQuark@users.noreply.github.com>
Homepage: https://github.com/StrangeQuark/oxide
Depends: ${shlibs#shlibs:Depends=}, git, ripgrep, libegl1, libgl1, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libwayland-client0, libxkbcommon0, libxkbcommon-x11-0, xdg-utils, ca-certificates, curl
Recommends: pkexec, xdg-desktop-portal, xz-utils, zstd
Description: Native IDE for local coding agents
 Oxide combines a text editor, terminal, Git tools, and agent conversations.
CONTROL
dpkg-deb --root-owner-group --build "$appdir" "$out/oxide_${deb_version}_amd64.deb"

# Reuse the installed app layout for the portable package.
rm "$appdir/DEBIAN/control"
rmdir "$appdir/DEBIAN"
ln -s usr/bin/oxide "$appdir/AppRun"
ln -s "usr/share/applications/$id.desktop" "$appdir/$id.desktop"
ln -s "usr/share/icons/hicolor/scalable/apps/$id.svg" "$appdir/$id.svg"

download() {
    local url=$1 file=$2 digest=$3
    curl --fail --silent --show-error --location --retry 3 --output "$file" "$url"
    printf '%s  %s\n' "$digest" "$file" | sha256sum --check -
}
download https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage \
    "$stage/appimagetool" ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
download https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    "$stage/runtime-x86_64" 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
download https://raw.githubusercontent.com/AppImage/type2-runtime/20251108/LICENSE \
    "$doc/third-party/appimage-runtime-LICENSE" aa154fc9070614bbe7921f89db11efd1dba7a1f3a41685958110e2230f9c0ca1
chmod +x "$stage/appimagetool"
ARCH=x86_64 VERSION="$version" "$stage/appimagetool" --appimage-extract-and-run \
    --runtime-file "$stage/runtime-x86_64" "$appdir" "$out/oxide-$version-linux-x86_64.AppImage"
