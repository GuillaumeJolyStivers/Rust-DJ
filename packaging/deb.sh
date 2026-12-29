#!/usr/bin/env bash
# Paquet Debian/Ubuntu, à partir de l'archive Linux déjà faite. À lancer sous Linux ou dans WSL :
#   bash packaging/deb.sh target/paquet/rust-dj-0.1.1-linux-x64.tar.gz
set -euo pipefail
archive=$(realpath "$1")
here=$(cd "$(dirname "$0")" && pwd)
version=$(basename "$archive" | sed 's/^rust-dj-\(.*\)-linux-x64.tar.gz$/\1/')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tar -xzf "$archive" -C "$work"
src=$work/rust-dj-$version-linux-x64
root=$work/paquet
doc=$root/usr/share/doc/rust-dj
glibc=$(awk '$1 == "GLIBC" { print $2 }' "$src/PREREQUIS.txt")

install -Dm755 "$src/rust-dj" "$root/usr/bin/rust-dj"
install -Dm644 "$here/rust-dj.desktop" "$root/usr/share/applications/rust-dj.desktop"
install -Dm644 "$here/rust-dj.png" "$root/usr/share/icons/hicolor/256x256/apps/rust-dj.png"
mkdir -p "$doc"
cp -R "$src"/{README.md,LICENSE-MIT,LICENSE-APACHE,LICENCES-TIERCES.txt,docs,mappings} "$doc"
find "$root/usr/share" -type f -exec chmod 644 {} +
find "$root" -type d -exec chmod 755 {} +
mkdir "$root/DEBIAN"
cat >"$root/DEBIAN/control" <<CONTROL
Package: rust-dj
Version: $version
Architecture: amd64
Maintainer: Rust-DJ <104217700+GuillaumeJolyStivers@users.noreply.github.com>
Homepage: https://github.com/GuillaumeJolyStivers/Rust-DJ
Section: sound
Priority: optional
Installed-Size: $(du -sk "$root/usr" | cut -f1)
Depends: libc6 (>= $glibc), libgcc-s1, libasound2t64 | libasound2, libxkbcommon0, libxkbcommon-x11-0, libegl1
Recommends: mesa-vulkan-drivers | vulkan-icd
Description: Logiciel de DJ à deux decks
 Mixage à faible latence, analyse du tempo, contrôleurs MIDI et visuels
 synchronisés sur la musique.
CONTROL
out=$(dirname "$archive")
file=rust-dj-$version-linux-x64.deb
dpkg-deb --root-owner-group --build "$root" "$out/$file"
(cd "$out" && sha256sum "$file" | tee "$file.sha256")
