#!/usr/bin/env bash
# Builds an Arch Linux .pkg.tar.zst package from the current checkout using makepkg.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
WORK="$DIST/arch-build"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/client/Cargo.toml" | head -1)"
rm -rf "$WORK"
mkdir -p "$WORK" "$DIST"

sed "s/^pkgver=.*/pkgver=${version}/" "$ROOT/packaging/arch/PKGBUILD" > "$WORK/PKGBUILD"

cd "$WORK"
UULAN_SRC_DIR="$ROOT" PKGDEST="$DIST" makepkg --clean --force --nodeps
echo "Packaged Arch Linux package(s) in $DIST:"
ls -lh "$DIST"/uulan-*.pkg.tar.zst
