# Packaging

## Install from source

```sh
scripts/install.sh
```

- **macOS**: builds `target/release/Duet.app` (via `scripts/bundle-macos.sh`), copies it to
  `~/Applications/Duet.app` (`APPS_DIR=` to change) and links `~/.local/bin/duet` to the binary
  inside it, so `duet [folder | file]` works from a terminal.
- **Linux**: installs the binary to `~/.local/bin/duet`, the icon to
  `~/.local/share/icons/hicolor/1024x1024/apps/duet.png` and a menu entry to
  `~/.local/share/applications/duet.desktop`.
- `PREFIX=` changes `~/.local`. Running it again updates in place; a running Duet keeps its old
  files until it quits.
- **Windows**: `cargo build --release -p duet-app`, then run `target\release\duet.exe`.

Linux build needs: `libxkbcommon-dev libwayland-dev libgl1-mesa-dev libxcb-render0-dev
libxcb-shape0-dev libxcb-xfixes0-dev libx11-dev` (Debian/Ubuntu names), plus a C compiler for
tree-sitter.

## The macOS app bundle

```sh
scripts/bundle-macos.sh             # cargo build --release, then target/release/Duet.app
scripts/bundle-macos.sh --no-build  # bundle the binary that is already built
DUET_BIN=path/to/duet OUT_DIR=dir scripts/bundle-macos.sh   # bundle another binary (CI: universal)
```

```
Duet.app/Contents/
  Info.plist          dev.duet.app, version from crates/duet-app/Cargo.toml, folder + text document types
  MacOS/Duet          launcher script (packaging/macos/launcher.sh)
  MacOS/duet-bin      the real binary
  Resources/Duet.icns from packaging/icon.png
```

The bundle is signed ad hoc (`codesign -s -`; `SIGN=0` skips), not with a Developer ID and not
notarized.

**Why a launcher script.** An app started from Finder, the Dock or Spotlight gets launchd's bare
environment: `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, no `LANG`, working folder `/`. Duet runs
`claude`, `git` and language servers from `PATH`, so it would not find them. The launcher:

1. runs the user's shell as an interactive login shell (`$SHELL -ilc`, which reads `.zprofile`
   and `.zshrc`) only to print its `PATH`, giving up after 5 seconds;
2. adds `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin`, `~/.cargo/bin` and `~/.bun/bin` if
   they exist and are missing (covers a timed-out or broken shell rc);
3. sets `LANG=en_US.UTF-8` if unset and changes to `~` if the working folder is `/`;
4. `exec`s `duet-bin`, so it is the same process and macOS still sees it as Duet.app.

This is better than running the app *inside* a login shell (`exec "$SHELL" -lc 'exec "$0"' …`):
a non-interactive login shell skips `.zshrc`, where many people set PATH, and an rc file that
hangs or fails would stop the app from opening. The cost is the shell's startup time (usually under
a second) on each Finder launch. Started from a terminal (stdin is a tty), the lookup is skipped.
`DUET_SHELL_ENV=0` turns it off.

## The icon

`packaging/icon.png` (1024 px) is drawn by `scripts/make-icon.py` (needs Pillow): a dark
rounded square with a clay `<` and a purple `>` and a light text cursor between them (code, by
you and the AI). The app also uses it as its window icon. Re-run the script after changing it;
`bundle-macos.sh` makes the `.icns` with `sips` and `iconutil`.

## CI

`.github/workflows/ci.yml` runs on pushes to `main` and on pull requests, on macOS (arm64),
Ubuntu and Windows: `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test
--workspace`, `cargo build --release -p duet-app`, and the ignored perf tests
(`cargo test --release --workspace -- --ignored perf --nocapture`). `cargo fmt` is not checked.

## Releases

1. Set `version` in `crates/duet-app/Cargo.toml` (e.g. `0.2.0`).
2. Push a matching tag: `git tag v0.2.0 && git push origin v0.2.0`.

`.github/workflows/release.yml` checks the tag against the version, builds, and creates the GitHub
release (with `GITHUB_TOKEN` only) with these assets:

| Asset | Contents |
| --- | --- |
| `duet-darwin-universal-app.zip` | `Duet.app` (arm64 + x86_64) |
| `duet-darwin-universal.tar.gz` | `duet/duet`, the bare universal binary |
| `duet-linux-x64.tar.gz` | `duet/duet`, `duet/duet.desktop`, `duet/duet.png` (built on Ubuntu 22.04 for older glibc) |
| `duet-windows-x64.zip` | `duet/duet.exe` |
| `SHA256SUMS` | checksums of the above |

Downloaded macOS builds are not notarized, so Gatekeeper blocks the first launch. Either
right-click > Open, or `xattr -dr com.apple.quarantine Duet.app`.
