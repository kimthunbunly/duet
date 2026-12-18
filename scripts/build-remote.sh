#!/bin/sh
# Build duet-remote, the helper Duet copies to Linux x64 servers, as one static (musl) binary.
# Output: target/x86_64-unknown-linux-musl/release/duet-remote, where a development build of
# Duet finds it. Uses cargo-zigbuild when installed, else Docker.
set -eu
cd "$(dirname "$0")/.."
TARGET=x86_64-unknown-linux-musl
OUT="target/$TARGET/release/duet-remote"

if [ "$(uname -s)" = Linux ] && [ "$(uname -m)" = x86_64 ] && command -v musl-gcc >/dev/null 2>&1; then
    rustup target add "$TARGET" >/dev/null
    cargo build --release -p duet-remote --target "$TARGET"
elif command -v cargo-zigbuild >/dev/null 2>&1; then
    rustup target add "$TARGET" >/dev/null
    cargo zigbuild --release -p duet-remote --target "$TARGET"
elif command -v docker >/dev/null 2>&1; then
    # Alpine's Rust links musl statically by default. Its own target folder, so the host's
    # build files aren't mixed with Linux ones.
    docker run --rm --platform linux/amd64 \
        -v "$PWD":/src -w /src \
        -v duet-remote-cargo:/usr/local/cargo/registry \
        -e CARGO_TARGET_DIR=/src/target/docker-musl \
        rust:alpine sh -c "apk add --no-cache musl-dev >/dev/null && cargo build --release -p duet-remote --target $TARGET"
    mkdir -p "$(dirname "$OUT")"
    cp "target/docker-musl/$TARGET/release/duet-remote" "$OUT"
else
    echo "Need one of: Linux x64 with musl-gcc, cargo-zigbuild (with zig), or Docker." >&2
    exit 1
fi
ls -l "$OUT"
