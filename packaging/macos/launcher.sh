#!/bin/sh
# Duet.app's bundle executable (Contents/MacOS/Duet), written by scripts/bundle-macos.sh.
#
# Apps started from Finder, the Dock or Spotlight get launchd's bare environment:
# PATH=/usr/bin:/bin:/usr/sbin:/sbin, no LANG, and the working folder `/`. Duet runs `claude`,
# `git` and language servers from PATH, so this wrapper first asks the user's shell for its
# PATH (with a time limit, so a slow or broken shell rc can't stop the app from opening), then
# execs the real binary (same process, so macOS still sees it as Duet.app).
#   DUET_SHELL_ENV=0   skip the shell lookup (use the inherited PATH plus common tool folders)
here=$(cd "$(dirname "$0")" && pwd -P)
bin="$here/duet-bin"

# Old macOS versions pass a process serial number argument; it's not a path to open.
first=1
for a in "$@"; do
  [ "$first" = 1 ] && { set --; first=0; }
  case "$a" in -psn_*) ;; *) set -- "$@" "$a" ;; esac
done

shell_path() {
  sh_=${SHELL:-}
  [ -x "$sh_" ] || sh_=$(dscl . -read "/Users/$(id -un)" UserShell 2>/dev/null | awk '{print $2}')
  [ -x "$sh_" ] || sh_=/bin/zsh
  tmp=$(mktemp -t duet-env) || return
  # Interactive login shell: reads ~/.zprofile and ~/.zshrc (or bash/fish equivalents), where PATH
  # is usually set. The marker line skips anything the rc files print.
  "$sh_" -ilc 'printf "\n_DUET_PATH_=%s\n" "$PATH"' </dev/null >"$tmp" 2>/dev/null &
  pid=$!
  i=0
  while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
  kill "$pid" 2>/dev/null
  sed -n 's/^_DUET_PATH_=//p' "$tmp" | tail -n 1
  rm -f "$tmp"
}

# Run from a terminal (stdin is a tty): the PATH is already the user's.
if [ "${DUET_SHELL_ENV:-1}" != 0 ] && [ ! -t 0 ]; then
  p=$(shell_path)
  [ -n "$p" ] && PATH=$p
fi
# Safety net when the shell lookup failed or timed out: the usual tool folders, if present.
for d in /opt/homebrew/bin /opt/homebrew/sbin /usr/local/bin "$HOME/.local/bin" "$HOME/.cargo/bin" "$HOME/.bun/bin"; do
  case ":$PATH:" in *":$d:"*) ;; *) [ -d "$d" ] && PATH="$PATH:$d" ;; esac
done
export PATH
# Terminals and CLIs want a UTF-8 locale; launchd sets none.
[ -n "${LANG:-}" ] || export LANG=en_US.UTF-8
# Duet opens the current folder when given none; from Finder that is `/`, so use home instead.
[ "$(pwd -P)" = / ] && cd "$HOME"

exec "$bin" "$@"
