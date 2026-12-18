<p align="center">
  <img src="packaging/icon.png" width="128" alt="Duet icon">
</p>

<h1 align="center">Duet</h1>

<p align="center">
  A fast, native code editor with an AI coding agent beside it, and every change the AI makes waiting for your review.
</p>

---

Duet puts three things in one window: a file tree, a code editor, and a terminal pane where
an AI coding CLI ([Claude Code](https://claude.com/claude-code) by default, or any other) runs
on your project. When the agent edits files, Duet marks each change in the editor so you can
step through, accept or undo it, one change or one whole turn at a time.

It is written in Rust with [egui](https://github.com/emilk/egui): no Electron, no web view, no
VS Code underneath. It starts in a moment and stays fast on big files (a 100,000-line file opens
in a few milliseconds).

### Ported from copane

Duet is a port of [**copane**](https://github.com/sevheng/copane), a terminal code editor with
an AI pane, written in TypeScript on Bun and OpenTUI. Duet keeps copane's behaviour, keys and
config keys, so it should feel familiar if you have used copane.

Why a port? In daily use copane still has bugs and does not feel stable enough to rely on.
Duet rebuilds the same idea as a native Rust desktop app, aiming for something steadier and
faster. Credit
for the original design goes to copane and its authors; see [PLAN.md](PLAN.md) for how each
part maps across.

> **Status: early.** Duet is usable day to day but still being ported; see [PLAN.md](PLAN.md)
> for what is done and what is next. Expect rough edges, and please report them.

## Features

- **AI pane.** Your AI CLI in a real terminal (`claude` by default), plus extra agent tabs,
  shell tabs and your project's dev servers (`npm run dev` and friends) from the **+** menu.
  Tabs show when an agent is working, has finished, or is waiting for your answer.
- **Review the AI's changes.** Every edit the agent makes is marked in the editor and the file
  tree. Step through them, accept or undo single changes, whole files, or whole turns.
- **Editor.** Syntax highlighting (tree-sitter), multiple cursors, find and replace, go to line,
  line commands, auto-indent that follows each file's own indentation, word wrap, and safe
  saving that never overwrites a file the AI changed under you without asking.
- **Language servers.** Go to definition, references, hover, completion, rename, code actions,
  diagnostics and format on save, using the servers you already have installed.
- **Git.** Changes view, staging, commit, push and pull, inline blame, diffs, history, and merge
  conflict resolution.
- **File tree.** New file and folder, rename, delete, drag and drop to move, reveal in Finder,
  copy path, and send a file to the AI as `@path`.
- **Project tabs.** Open several folders in one window, like terminal tabs, and switch between
  them without juggling windows.
- **Folders on a server.** Open a folder on a Linux server over SSH: the window stays here, while
  the files, the AI, terminals, git, search and language servers run on the server.
- **Markdown preview and images.** Rendered Markdown (alerts, tables, code, images, GIFs) in a
  tab or beside the source, and images open as pictures.
- **Keyboard first.** Command palette (`F1`), quick open (`⌘P` / `Ctrl+P`), and a help sheet of
  every shortcut (`⌘⌥K` / `Ctrl+Alt+K`).

## Install

Duet runs on **macOS** and **Linux**. Ready-made downloads are for Apple silicon Macs and x64
Linux; on other machines (Intel Macs, ARM Linux), build from source.

You also want an AI coding CLI on your `PATH`, such as
[Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`claude`). Without one, the AI
pane says how to set a different command. `git` and any language servers you use (for example
`rust-analyzer`, `typescript-language-server`, `pyright`, `clangd`) are picked up from your
`PATH` too.

### Download a release

Prebuilt builds are attached to each [GitHub release](https://github.com/kimthunbunly/duet/releases):

| Platform | File |
| --- | --- |
| macOS, Apple silicon | `duet-darwin-arm64-app.zip`: unzip and move **Duet.app** to `~/Applications` |
| Linux x64 | `duet-linux-x64.tar.gz`: unpack and put `duet` on your `PATH` |

#### macOS: if Duet won't open

The macOS app is not signed with an Apple Developer ID or notarized yet, so macOS quarantines the
download. Allowing it in **System Settings → Privacy & Security → Open Anyway** is not enough:
macOS starts Duet, then holds it on a security check that never finishes, and no window appears.
Remove the quarantine instead, once after each download:

```sh
xattr -dr com.apple.quarantine ~/Applications/Duet.app
```

Keep Duet in `~/Applications` (the Applications folder in your home folder), not the system
`/Applications`: a copy in `/Applications` can stay stuck on that check even with the quarantine
removed. Apps in `~/Applications` still show up in Spotlight, Launchpad and the Dock.

If Duet still doesn't appear, open **Activity Monitor**, quit any `Duet` or `duet-bin` process
left over from the failed launch, and open the app again.

#### macOS: keep one copy

Every copy of Duet.app has the same app ID (`dev.duet.app`). With more than one on your Mac
(for example an old one in `/Applications`, the one in `~/Applications`, and a build in
`target/release`), Finder, Spotlight and the Dock may open an
older copy, and a copy that's already running gets focused in place of the one you clicked.
To check which copies you have:

```sh
mdfind 'kMDItemCFBundleIdentifier == "dev.duet.app"'
```

Quit Duet, then delete every copy except `~/Applications/Duet.app`. `scripts/install.sh` links
the `duet` command there; for a downloaded copy, link it yourself:

```sh
ln -sfn ~/Applications/Duet.app/Contents/MacOS/duet-bin ~/.local/bin/duet
```

### Build from source

You need [Rust](https://rustup.rs) (stable, 2024 edition) and a C compiler.

```sh
git clone https://github.com/kimthunbunly/duet.git
cd duet
scripts/install.sh
```

- **macOS:** builds `Duet.app`, installs it to `~/Applications`, and links the `duet` command
  into `~/.local/bin`.
- **Linux:** installs `duet` to `~/.local/bin` and adds a menu entry with the icon.
- Run `scripts/install.sh` again to update. `PREFIX=/some/dir` changes `~/.local`.

On Debian or Ubuntu, install the build libraries first:

```sh
sudo apt install build-essential libxkbcommon-dev libwayland-dev libgl1-mesa-dev \
  libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libx11-dev
```

To just run it from the checkout:

```sh
cargo run --release -p duet-app -- [folder | file]
```

More details (the app bundle, signing, CI) are in [docs/PACKAGING.md](docs/PACKAGING.md).

## Usage

```sh
duet                 # the welcome page: pick a recent folder or browse for one
duet .               # open the current folder
duet ~/code/app      # open a folder
duet src/main.rs     # open a file (its folder becomes the project)
```

From Finder or your app menu, Duet starts on the welcome page.

A few keys to start with (on Linux use `Ctrl` where macOS shows `⌘`):

| Key | Does |
| --- | --- |
| `⌘J` | Jump to the AI pane, and back |
| `⌘P` | Go to a file |
| `F1` | Command palette |
| `⌘S` | Save |
| `⌥N` / `⌥P` | Next / previous AI change |
| `⌘⌥K` | Every shortcut |
| `⌘⌥⇧O` | Open another folder in a new project tab |

### Folders on a server (SSH)

**Open remote…** (on the welcome page, or `F1` → *Open a folder on a server over SSH*) lists the
hosts in your `~/.ssh/config`. Pick one, or type `user@host`, then pick a folder on the server.
Duet uses your system's `ssh`, so everything in your config works: `User`, `Port`,
`IdentityFile`, `ProxyJump` and your ssh agent. If ssh asks for a key passphrase, a password, or
whether to trust a new host, Duet shows the question. It passes your answer to ssh and doesn't
store it.

On the server, Duet runs a small helper that it copies to `~/.duet/bin` the first time. The helper
serves files and runs git, search, formatters and language servers there. The AI pane's tabs
(your AI CLI, terminals, dev servers) run on the server too, in its terminal. The server needs:

- Linux on x86-64. Other systems are not supported yet.
- Your tools installed there: `git`, your AI CLI (`claude`) and any language servers. Duet looks
  for them on the PATH your login shell sets, so tools installed with npm or nvm are found.

What to expect:

- **Dev servers.** Clicking a `localhost` link from a dev server on the server (such as
  `http://localhost:5173/`) forwards that port over SSH and opens it in your browser here. The
  server's sshd must allow TCP forwarding (`AllowTcpForwarding`, which is on by default on most
  distributions).
- **A lost connection.** Your tabs and unsaved edits stay. Duet reconnects on its own when ssh
  needs no passphrase. Otherwise, click *disconnected · Reconnect* in the status bar. Terminals
  that were running on the server end; open them again from **+**.
- **Recent folders.** Server folders appear in the recent list as `host:/path`.

## Configuration

Settings live in `~/.config/duet/config.json` (or `$XDG_CONFIG_HOME/duet/config.json`). Open it
from the command palette with **Open settings (JSON)**. Every key is optional. For example:

```json
{
  "ai": {
    "command": "claude",
    "args": [],
    "agents": [{ "name": "Codex", "command": "codex" }]
  },
  "editor": { "fontSize": 14, "wordWrap": false, "formatOnSave": true },
  "startup": { "welcome": true },
  "update": "notify"
}
```

- `ai.command` / `ai.args`: the CLI the AI pane starts.
- `ai.agents`: more CLIs offered in the **+** menu.
- `startup.welcome`: `false` opens the current folder instead of the welcome page.
- `update`: `auto` installs new releases, `notify` only tells you, `off` never checks.

Duet keeps small state files (recent folders, panel sizes, unsaved-work recovery) in
`~/.local/state/duet`.

## Development

```sh
cargo test --workspace                                         # unit tests
cargo clippy --workspace --all-targets                         # lints
cargo test --release --workspace -- --ignored perf --nocapture # speed checks
```

The code is a Cargo workspace:

| Crate | What it holds |
| --- | --- |
| `duet-core` | Everything without UI: buffers, files, git, search, review, config, keymap |
| `duet-term` | The terminal emulator used by the AI pane |
| `duet-syntax` | tree-sitter highlighting |
| `duet-lsp` | The language server client |
| `duet-remote` | The helper Duet runs on a server for its folders (`scripts/build-remote.sh` builds it) |
| `duet-app` | The egui app (binary `duet`) |

[DESIGN.md](DESIGN.md) describes the look, and [PLAN.md](PLAN.md) the porting plan.

## Contributing

Issues and pull requests are welcome. Please run the tests and clippy before sending a change,
and describe how to see it working.

## License

[MIT](LICENSE)
