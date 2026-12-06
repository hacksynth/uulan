#!/usr/bin/env bash
# Builds uulan for Linux and packages a portable AppImage: dist/uulan-linux-x86_64.AppImage
#   tools/package-appimage.sh              build (release) + package
#   tools/package-appimage.sh --no-build   package what target/release already has
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
BIN="$ROOT/target/release/uulan"
APPDIR="$DIST/uulan.AppDir"
ARCH="${ARCH:-x86_64}"
OUT="$DIST/uulan-linux-${ARCH}.AppImage"

cd "$ROOT"

if [[ "${1:-}" != "--no-build" ]]; then
  cargo build --release -p uulan
fi
[[ -x "$BIN" ]] || { echo "missing $BIN: build first" >&2; exit 1; }

ICONS="$DIST/.icons"
rm -rf "$ICONS" "$APPDIR"
cargo run --release -p uulan-ui --features icon-export --bin app-icon -- "$ICONS"

mkdir -p "$APPDIR/usr/bin" \
         "$APPDIR/usr/share/applications" \
         "$APPDIR/usr/share/icons/hicolor/128x128/apps" \
         "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
         "$APPDIR/usr/share/icons/hicolor/512x512/apps"

cp "$BIN" "$APPDIR/usr/bin/uulan"
chmod +x "$APPDIR/usr/bin/uulan"
cp "$ROOT/packaging/linux/uulan.desktop" "$APPDIR/uulan.desktop"
cp "$ROOT/packaging/linux/uulan.desktop" "$APPDIR/usr/share/applications/uulan.desktop"
cp "$ICONS/icon_128x128.png" "$APPDIR/usr/share/icons/hicolor/128x128/apps/uulan.png"
cp "$ICONS/icon_256x256.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/uulan.png"
cp "$ICONS/icon_512x512.png" "$APPDIR/usr/share/icons/hicolor/512x512/apps/uulan.png"
cp "$ICONS/icon_256x256.png" "$APPDIR/uulan.png"
cp "$ICONS/icon_256x256.png" "$APPDIR/.DirIcon"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env sh
HERE="$(dirname "$(readlink -f "$0")")"
exec "$HERE/usr/bin/uulan" "$@"
EOF
chmod +x "$APPDIR/AppRun"

APPIMAGETOOL="${APPIMAGETOOL:-}"
if [[ -z "$APPIMAGETOOL" ]]; then
  if command -v appimagetool >/dev/null 2>&1; then
    APPIMAGETOOL="$(command -v appimagetool)"
  else
    APPIMAGETOOL="$DIST/appimagetool-${ARCH}.AppImage"
    if [[ ! -x "$APPIMAGETOOL" ]]; then
      curl -fsSL "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${ARCH}.AppImage" -o "$APPIMAGETOOL"
      chmod +x "$APPIMAGETOOL"
    fi
  fi
fi

mkdir -p "$DIST"
ARCH="$ARCH" "$APPIMAGETOOL" --appimage-extract-and-run "$APPDIR" "$OUT"
chmod +x "$OUT"
echo "Packaged $OUT"
