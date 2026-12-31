#!/usr/bin/env bash
# Archives Linux et macOS d'une version, dans target/paquet. Linux : lancé dans WSL par package.ps1.
# macOS : lancé par GitHub, voir release-macos.yml.
#
#   package-unix.sh linux                                     compile, puis relève les prérequis
#   package-unix.sh macos PROGRAMME_ARM64 PROGRAMME_X86_64    application pour les deux types de Mac
#   package-unix.sh essai PROGRAMME                           démarre-t-il ?
set -euo pipefail
mode=$1
shift

if [ "$mode" = essai ]; then
    RUST_DJ_DATA=$(mktemp -d)
    export RUST_DJ_DATA
    "$1" --essai 2 &
    pid=$!
    sleep 15
    kill -0 "$pid" || { echo "Le programme s'est arrêté"; cat "$RUST_DJ_DATA"/journal.log || true; exit 1; }
    # Les visuels tournent : l'écran doit être gardé allumé.
    [ "$(uname)" != Darwin ] || pmset -g assertions | grep -i caffeinate ||
        { cat "$RUST_DJ_DATA"/*.log; exit 1; }
    kill "$pid"
    cat "$RUST_DJ_DATA/journal.log"
    ! grep PLANTAGE "$RUST_DJ_DATA/journal.log"
    exit
fi

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out=$PWD/target/paquet
mkdir -p "$out"

common() { # dossier, cibles...
    local dir=$1
    shift
    cp -R README.md LICENSE-MIT LICENSE-APACHE docs crates/dj-midi/mappings "$dir"
    python3 scripts/licences.py "$dir/LICENCES-TIERCES.txt" "$@"
}

case $mode in
linux)
    name=rust-dj-$version-linux-x64
    file=$name.tar.gz
    export PATH="$HOME/.cargo/bin:$PATH"
    # Hors de /mnt/c, comme check-linux.sh : plus rapide, et les droits des fichiers y existent.
    work="${XDG_CACHE_HOME:-$HOME/.cache}/rust-dj-paquet"
    mkdir -p "$work/src"
    rsync -a --delete --exclude=/target --exclude=/.git --exclude=/graphify-out ./ "$work/src/"
    cd "$work/src"
    # L'exécutable ne doit pas garder les chemins personnels.
    export RUSTFLAGS="--remap-path-prefix=$HOME=~" CFLAGS="-ffile-prefix-map=$HOME=~"
    CARGO_TARGET_DIR="$work/target" cargo build --release --locked -j $((($(nproc) + 1) / 2)) -p dj-ui
    rm -rf "${work:?}/$name"
    mkdir "$work/$name"
    install -m 755 "$work/target/release/rust-dj" "$work/$name/rust-dj"
    ! grep -aq "$HOME" "$work/$name/rust-dj" || { echo "Chemin personnel dans le programme" >&2; exit 1; }
    common "$work/$name" x86_64-unknown-linux-gnu
    # Versions minimales exigées par le programme lui-même.
    {
        echo "Bibliothèques liées :"
        objdump -p "$work/$name/rust-dj" | awk '$1 == "NEEDED" { print "  " $2 }'
        echo "Versions minimales :"
        objdump -T "$work/$name/rust-dj" | grep -oE '(GLIBC|GCC|ALSA)_[0-9.]+' | sort -Vu |
            awk -F_ '{ v[$1] = $2 } END { for (n in v) print "  " n " " v[n] }' | sort
        echo "Chargées au démarrage :"
        echo "  libxkbcommon, et libxkbcommon-x11 sous X11"
        echo "  un pilote Vulkan ou OpenGL (Mesa ou celui de la carte)"
    } | tee "$work/$name/PREREQUIS.txt"
    tar -C "$work" -czf "$out/$file" "$name"
    ;;
macos)
    name=rust-dj-$version-macos
    app=$out/Rust-DJ.app
    rm -rf "$app" "${out:?}/$name"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$out/$name"
    lipo -create "$1" "$2" -output "$app/Contents/MacOS/rust-dj"
    chmod 755 "$app/Contents/MacOS/rust-dj"
    lipo "$app/Contents/MacOS/rust-dj" -verify_arch arm64 x86_64
    cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>rust-dj</string>
<key>CFBundleIdentifier</key><string>io.github.guillaumejolystivers.rust-dj</string>
<key>CFBundleName</key><string>Rust-DJ</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundleVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>${MACOSX_DEPLOYMENT_TARGET:-11.0}</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSMicrophoneUsageDescription</key><string>Les visuels peuvent suivre le son d'une entrée audio.</string>
</dict></plist>
PLIST
    plutil -lint "$app/Contents/Info.plist"
    # Signature locale, sans compte Apple : exigée par les Mac Apple Silicon, mais pas reconnue par
    # Gatekeeper.
    codesign --force --sign - "$app"
    codesign --verify --strict "$app"
    cp -R "$app" "$out/$name/"
    common "$out/$name" aarch64-apple-darwin x86_64-apple-darwin
    file=$name.zip
    ditto -c -k --keepParent "$out/$name" "$out/$file"
    ;;
*)
    echo "Mode inconnu : $mode" >&2
    exit 2
    ;;
esac
if command -v sha256sum >/dev/null; then sum=(sha256sum); else sum=(shasum -a 256); fi
(cd "$out" && "${sum[@]}" "$file" >"$file.sha256" && cat "$file.sha256")
# Seules l'archive et son empreinte sont à publier.
rm -rf "${out:?}/$name"
