#!/bin/sh
# Build target/release/Duet.app from the release binary.
#   scripts/bundle-macos.sh             cargo build --release -p duet-app, then bundle
#   scripts/bundle-macos.sh --no-build  bundle an existing binary
# DUET_BIN   the binary to bundle (default target/release/duet; e.g. a universal one from lipo)
# OUT_DIR    where Duet.app goes (default target/release)
# SIGN=0     skip the ad-hoc code signature
# HELPER     the Linux server helper to include (default target/x86_64-unknown-linux-musl/release/
#            duet-remote, from scripts/build-remote.sh); without one, Open Remote can't connect
#
# Layout: Contents/MacOS/Duet is a small shell launcher (packaging/macos/launcher.sh) that picks up
# the user's shell PATH when started from Finder, then execs Contents/MacOS/duet-bin.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)
BIN="${DUET_BIN:-$ROOT/target/release/duet}"
OUT_DIR="${OUT_DIR:-$ROOT/target/release}"
APP="$OUT_DIR/Duet.app"
ICON_PNG="$ROOT/packaging/icon.png"

[ "$(uname -s)" = Darwin ] || { echo "bundle-macos: needs macOS (sips, iconutil)" >&2; exit 1; }
if [ "${1:-}" != --no-build ] && [ -z "${DUET_BIN:-}" ]; then
  echo "==> cargo build --release -p duet-app"
  cargo build --release -p duet-app
fi
[ -x "$BIN" ] || { echo "bundle-macos: no binary at $BIN" >&2; exit 1; }

VERSION=$(sed -n 's/^version *= *"\(.*\)"/\1/p' crates/duet-app/Cargo.toml | head -n 1)
[ -n "$VERSION" ] || { echo "bundle-macos: no version in crates/duet-app/Cargo.toml" >&2; exit 1; }

echo "==> $APP ($VERSION)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
install -m 755 "$BIN" "$APP/Contents/MacOS/duet-bin"
install -m 755 packaging/macos/launcher.sh "$APP/Contents/MacOS/Duet"
# The helper Open Remote copies to Linux servers (it never runs here).
HELPER="${HELPER:-$ROOT/target/x86_64-unknown-linux-musl/release/duet-remote}"
if [ -f "$HELPER" ]; then
  install -m 755 "$HELPER" "$APP/Contents/Resources/duet-remote-linux-x64"
else
  echo "bundle-macos: no server helper at $HELPER (scripts/build-remote.sh builds it): Open Remote won't connect" >&2
fi
printf 'APPL????' > "$APP/Contents/PkgInfo"

# Icon: packaging/icon.png (drawn by scripts/make-icon.py) -> Duet.icns.
[ -f "$ICON_PNG" ] || python3 scripts/make-icon.py "$ICON_PNG"
ICONSET=$(mktemp -d)/Duet.iconset
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$ICON_PNG" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$ICON_PNG" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Duet.icns"
rm -rf "$(dirname "$ICONSET")"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>Duet</string>
  <key>CFBundleExecutable</key><string>Duet</string>
  <key>CFBundleIconFile</key><string>Duet</string>
  <key>CFBundleIdentifier</key><string>dev.duet.app</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Duet</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSHumanReadableCopyright</key><string>Duet</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Folder</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key><array><string>public.folder</string></array>
    </dict>
    <dict>
      <key>CFBundleTypeName</key><string>Text</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.text</string>
        <string>public.plain-text</string>
        <string>public.source-code</string>
        <string>public.script</string>
        <string>public.json</string>
        <string>public.xml</string>
        <string>public.yaml</string>
        <string>net.daringfireball.markdown</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
PLIST
plutil -lint "$APP/Contents/Info.plist" >/dev/null

if [ "${SIGN:-1}" != 0 ] && command -v codesign >/dev/null 2>&1; then
  # Ad-hoc: no identity, but a valid signature (Apple Silicon refuses unsigned arm64 code).
  codesign --force --deep --sign - "$APP" >/dev/null 2>&1 && echo "==> ad-hoc signed" \
    || echo "bundle-macos: codesign failed; the bundle is unsigned" >&2
fi
echo "Built $APP"
