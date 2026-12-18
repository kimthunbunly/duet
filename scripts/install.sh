#!/bin/sh
# Build Duet from source and install it for the current user. Safe to run again (updates in place).
#   macOS: Duet.app -> $APPS_DIR (default ~/Applications), `duet` command -> $PREFIX/bin
#   Linux: the binary -> $PREFIX/bin/duet, a menu entry -> ~/.local/share/applications/duet.desktop
# PREFIX defaults to ~/.local.
set -eu
cd "$(dirname "$0")/.."
ROOT=$(pwd -P)
PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"

fail() { echo "duet install: $*" >&2; exit 1; }
command -v cargo >/dev/null 2>&1 || fail "cargo not found; install Rust from https://rustup.rs"
mkdir -p "$BIN_DIR"

# Link $BIN_DIR/duet to $1, unless something that isn't a link is already there.
link_cli() {
  target="$BIN_DIR/duet"
  if [ -e "$target" ] && [ ! -L "$target" ]; then
    echo "Skipped: $target exists and is not a link (remove it and run again)."
  else
    ln -sfn "$1" "$target"
    echo "Linked $target -> $1"
  fi
}

# The helper Open Remote copies to Linux x64 servers (a static Linux binary: built with Docker,
# cargo-zigbuild or musl-gcc). Without it Duet works, but can't open folders on servers.
HELPER=""
if sh scripts/build-remote.sh >/dev/null 2>&1; then
  HELPER="$ROOT/target/x86_64-unknown-linux-musl/release/duet-remote"
  echo "Built the server helper (Open Remote)"
else
  echo "Note: couldn't build the server helper, so Open Remote won't connect. It needs Docker"
  echo "  (running), cargo-zigbuild, or musl-gcc on Linux x64; then run this script again."
fi

case "$(uname -s)" in
  Darwin)
    APPS_DIR="${APPS_DIR:-$HOME/Applications}"
    sh scripts/bundle-macos.sh
    mkdir -p "$APPS_DIR"
    # Copy beside the old app, then swap: a running Duet keeps its files until it quits.
    rm -rf "$APPS_DIR/Duet.app.new"
    ditto target/release/Duet.app "$APPS_DIR/Duet.app.new"
    rm -rf "$APPS_DIR/Duet.app"
    mv "$APPS_DIR/Duet.app.new" "$APPS_DIR/Duet.app"
    echo "Installed $APPS_DIR/Duet.app"
    # Refresh Launch Services so Finder and Spotlight pick up the new icon and version.
    lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
    [ -x "$lsregister" ] && "$lsregister" -f "$APPS_DIR/Duet.app" >/dev/null 2>&1 || true
    # The CLI runs the real binary directly: from a terminal the PATH is already right.
    link_cli "$APPS_DIR/Duet.app/Contents/MacOS/duet-bin"
    ;;
  Linux)
    cargo build --release -p duet-app
    # Replace by rename: a running Duet keeps its old file.
    install -m 755 target/release/duet "$BIN_DIR/duet.new"
    mv -f "$BIN_DIR/duet.new" "$BIN_DIR/duet"
    echo "Installed $BIN_DIR/duet"
    if [ -n "$HELPER" ]; then
      install -m 755 "$HELPER" "$BIN_DIR/duet-remote-linux-x64.new"
      mv -f "$BIN_DIR/duet-remote-linux-x64.new" "$BIN_DIR/duet-remote-linux-x64"
    fi

    DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
    ICON="$DATA/icons/hicolor/1024x1024/apps/duet.png"
    mkdir -p "$(dirname "$ICON")" "$DATA/applications"
    install -m 644 packaging/icon.png "$ICON"
    # Absolute Exec and Icon: menu launchers may not have $BIN_DIR on PATH, and not every icon
    # theme lists a 1024px size.
    sed -e "s|^Exec=duet |Exec=$BIN_DIR/duet |" -e "s|^Icon=duet$|Icon=$ICON|" \
      packaging/linux/duet.desktop > "$DATA/applications/duet.desktop"
    echo "Installed $DATA/applications/duet.desktop"
    command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$DATA/applications" 2>/dev/null || true
    ;;
  *) fail "unsupported OS $(uname -s); on Windows run: cargo build --release -p duet-app" ;;
esac

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    echo "Note: $BIN_DIR is not on your PATH. Add this line to ~/.zshrc or ~/.bashrc, then open a new shell:"
    echo "  export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac
