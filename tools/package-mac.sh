#!/bin/zsh
# Builds the Mac app and packages it as dist/uulan.app (signed), plus the bare binary
# dist/uulan for running from Terminal.
#   tools/package-mac.sh              build (release), package, sign
#   tools/package-mac.sh --no-build   package what target/release already has
#
# Signing: $UULAN_SIGN_ID (identity name or SHA-1) if set, else the first "Apple Development"
# or "Developer ID Application" identity in the keychain, else ad-hoc. macOS keeps the Screen
# Recording / Accessibility grants across updates only for a real identity: an ad-hoc signature
# changes with every build, and the app has to be allowed again after each one.
set -eu
ROOT=${0:A:h:h}
DIST=$ROOT/dist
BIN=$ROOT/target/release/uulan
APP=$DIST/uulan.app
cd $ROOT

if [[ ${1:-} != --no-build ]]; then
  cargo build --release -p uulan
fi
[[ -x $BIN ]] || { echo "no $BIN: build first"; exit 1; }

version=$(sed -n 's/^version = "\(.*\)"/\1/p' client/Cargo.toml | head -1)
build=$(date +%Y%m%d%H%M)

tmp=$DIST/.uulan.app.tmp
rm -rf $tmp
mkdir -p $tmp/Contents/MacOS $tmp/Contents/Resources
cp $BIN $tmp/Contents/MacOS/uulan
cp client/macos/AppIcon.icns $tmp/Contents/Resources/
sed -e "s/@VERSION@/$version/" -e "s/@BUILD@/$build/" client/macos/Info.plist > $tmp/Contents/Info.plist
printf 'APPL????' > $tmp/Contents/PkgInfo

id=${UULAN_SIGN_ID:-}
if [[ -z $id ]]; then
  id=$(security find-identity -v -p codesigning | awk '/"(Apple Development|Developer ID Application):/ {print $2; exit}')
fi
if [[ -n $id ]]; then
  codesign --force --sign "$id" --timestamp=none $tmp
  how="signed ($(codesign -dvv $tmp 2>&1 | sed -n 's/^Authority=\([^:]*\):.*/\1/p' | head -1))"
else
  codesign --force --sign - $tmp
  how="ad-hoc signed: Screen Recording / Accessibility must be allowed again after each update"
fi
codesign --verify --strict $tmp

# Swap in; a running copy keeps its (moved) files until it exits.
rm -rf $APP.old
[[ -e $APP ]] && mv $APP $APP.old
mv $tmp $APP
rm -rf $APP.old
cp $BIN $DIST/.uulan.tmp && mv -f $DIST/.uulan.tmp $DIST/uulan
echo "dist/uulan.app $version ($build), $how"
