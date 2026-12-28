#!/usr/bin/env bash
# Clippy et tests sous Linux. Lancé dans WSL par check.ps1, ou directement sous Linux.
#
# Les sources sont copiées hors de /mnt/c : la compilation y est bien plus rapide, et les
# dossiers `target` de Windows et de Linux ne se mélangent pas.
set -euo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="${XDG_CACHE_HOME:-$HOME/.cache}/rust-dj-check"

for tool in cargo cc pkg-config rsync; do
  command -v "$tool" >/dev/null || { echo "Outil manquant : $tool" >&2; exit 1; }
done
pkg-config --exists alsa || { echo "Manque libasound2-dev" >&2; exit 1; }

mkdir -p "$work/src"
rsync -a --delete --exclude=/target --exclude=/.git --exclude=/graphify-out "$root/" "$work/src/"
cd "$work/src"
export CARGO_TARGET_DIR="$work/target"
jobs=$(( ($(nproc) + 1) / 2 )) # l'autre moitié pour Windows, en parallèle
cargo clippy --workspace --all-targets --locked -j "$jobs" -- -D warnings
cargo test --workspace --locked -j "$jobs"
