# Duet: porting copane to a native Rust desktop app

copane is a terminal code editor written in TypeScript on Bun + OpenTUI (React), about 24k
lines in `src/`. It puts an editor and an AI coding CLI (Claude Code by default) side by side and
wires them together: send context with Ctrl+L, watch edits reload live, review / accept / undo what
the AI changed, git and language servers built in.

Duet keeps that product and its behaviour (keys, config file, state folders), but runs as a
**native windowed application** instead of inside a terminal.

## Stack decisions

| Concern | copane (TS) | Duet | Why |
| --- | --- | --- | --- |
| UI | OpenTUI React in a terminal | **egui / eframe** (wgpu/glow) | Mature, cross-platform (macOS, Linux, Windows), immediate mode is easy to port component by component. The core crates know nothing of egui, so the UI can be swapped (e.g. GPUI) later. |
| Text buffer | OpenTUI textarea | **ropey** rope + own undo stack | Fast edits in large files, cheap snapshots for undo. |
| Highlighting | tree-sitter WASM grammars + `.scm` queries | **tree-sitter** native crates + `tree-sitter-highlight` | Same queries (`assets/grammars/*/highlights.scm`) can be reused. |
| AI pane | Bun PTY + xterm-like emulator | **portable-pty** + **alacritty_terminal** | A real terminal emulator grid drawn in egui; Claude Code runs unchanged. |
| File tree / ignore | `ignore` npm + own walker | **ignore** crate (ripgrep's) | Same .gitignore semantics, fast parallel walk. |
| Watcher | `fs.watch` | **notify** (debounced) | Cross-platform. |
| Git | `git` CLI | `git` CLI (same commands) | Behaviour identical to copane; `gix` can replace hot paths later. |
| LSP | own JSON-RPC client | **lsp-types** + own stdio JSON-RPC | Same server table (`lsp/servers.ts`). |
| Config | zod schema, JSONC | **serde** + **json5** (comments, trailing commas) | `~/.config/duet/config.json`, same keys; copane's file is read until Duet has one. |
| Markdown preview | `marked` + own renderer | **pulldown-cmark** → egui | |
| Clipboard | OSC 52 / pbcopy | **arboard** | |

## Workspace layout

```
duet/
  crates/
    duet-core/   UI-agnostic logic: config, theme, fuzzy, ignore, file tree, buffers, keymap, commands
    duet-term/   PTY + terminal emulator (phase 4)
    duet-git/    git commands, status, hunks, blame (phase 6)
    duet-lsp/    language-server client (phase 7)
    duet-app/    the egui application (binary: duet)
```

## Phases

Each phase ends with something runnable and `cargo test` / `cargo clippy` clean.

### Phase 0: scaffold ✅
- Cargo workspace, crates, this plan.

### Phase 1: core logic ✅ (port of `config/`, `files/fuzzy.ts`, `files/ignore.ts`, `files/walk.ts`, `files/TreeModel.ts`, `keymap/`)
- Config schema with defaults, JSONC loading with warnings (`config/schema.ts`, `config/load.ts`).
- Theme colours (`config/theme.ts`) as data.
- Fuzzy scorer, identical scoring (`files/fuzzy.ts`), with tests.
- Ignore matcher (hard excludes + .gitignore, faded "ignored" entries) and directory listing / file walk.
- Lazy file tree model: expand, collapse, reveal, move selection, fs-change refresh.
- Text buffer on ropey: open/save, EOL + BOM preserved, dirty tracking, undo/redo, cursor + selection.
- Buffer store: open tabs, active tab, close, reopen closed.
- Key bindings: layers (global / editor / tree / ai), chords (`ctrl+k s`), Cmd-as-Ctrl on macOS, config overrides.

### Phase 2: application shell ✅ (port of `app/App.tsx`, `Sidebar`, `FileTree`, `Tabs`, `StatusBar`, `FilePicker`, `CommandPalette`)
- Window with three resizable panes: file tree | editor | AI pane, Claude-dark theme.
- File tree with icons, ignored entries faded, click / keyboard navigation.
- Tabs, editor view with gutter, caret, selection, mouse + keyboard editing, scrolling, save.
- Status bar (file, cursor position, notices), Ctrl+P file picker, F1 command palette.
- `duet [path]` CLI argument, open folder dialog.

### Phase 3: editor depth (port of `editor/`) ✅
- Tree-sitter highlighting with copane's `highlights.scm` and syntax theme.
- Find / replace bar, go to line, multi-cursor (Ctrl+D), line ops (move, duplicate, delete, comment).
- Auto indent, auto closing brackets, word wrap, indent guides, bracket match, word occurrences.
- Reload from disk, conflict bar (merge both / compare / use disk / keep mine), `merge.ts` three-way merge.

Done: `duet-syntax` crate: Tree-sitter grammars (Rust, Python, JS, TS, TSX, Go, C, C++, JSON, CSS,
HTML, Bash, TOML, YAML, Markdown; SCSS, Vue, Svelte, Astro, nginx, Dockerfile, SQL, Zig with their
grammars' own queries) with copane's queries, painted with nvim precedence (Go and Rust
queries first-wins), `#lua-match?`, `#set! priority`, injections one level deep (fenced code,
`<script>`, inline Markdown), on a worker thread. Find / replace bar (smart case, live, n of m,
scrollbar marks), Ctrl+D / select all occurrences, word occurrence and bracket match highlights,
word wrap (Alt+Z, visual-row Up/Down), merge-conflict blocks with accept current / incoming / both,
merge both + compare for files changed on disk. Not yet: incremental re-parse (whole file per edit,
capped by `highlightMaxBytes`), regex / whole-word toggles in the find bar.

### Phase 4: AI pane ✅ (port of `ai/TerminalPane.tsx`, `AgentProcess.ts`, `sendToAgent.ts`, `services.ts`)
- `duet-term`: PTY spawn of `ai.command`, alacritty_terminal grid, renderer in egui, input encoding,
  resize, scrollback, selection + copy, links (`file:line`, URLs).
- Tabs: agents, shell terminals, dev servers (package.json dev scripts, compose); error detection (✗).
- Ctrl+L send context (`@file#L10-20` + snippet), save-before-AI, notify when the AI finishes.
- Claude session ids per tab (`--session-id`, `--resume` when the conversation exists).
- Done: `duet-term` on alacritty_terminal's PTY + event loop; colours, bold, wide chars, cursor
  shapes, selection (drag, double-click word, right-click copy / paste), wheel (scrollback,
  mouse reporting, alternate scroll), ⌘K clear, Option as Meta, Shift+Enter newline, `+` menu
  (agents, terminal, detected dev servers), ✗ errors + "Fix with AI", finished / waiting alerts
  (notice + system notification), ⌘/Alt-click links, exited programs restart on Enter.
- Deferred: agents in git worktrees + merge modal (→ phase 6), restoring tabs after a restart (→ phase 8).

### Phase 5: AI review loop (port of `ai/turns.ts`, `ai/review.ts`, `askAi.ts`, watcher flow) ✅
- File watcher → reload clean buffers (undoable), flash changed lines, conflict for dirty ones.
- Unreviewed AI changes: gutter marks, review bar, Alt+N / Alt+P, accept / undo per change / file / all.
- Turns (Ctrl+Alt+Z): three columns (turns, files, changes), undo a turn (u), file (x) or change (r).
- Fix problems (Ctrl+K F), review changes (Ctrl+K D), fix terminal error (Ctrl+K E).

Done: `duet-core` diff (hunks via `similar`), git (snapshot, show_at, untracked, review diff),
turns (git-stash snapshot taken before Enter reaches the agent, own-write tracking, undo
turn/file/hunk), review (bases, persisted to `~/.local/state/duet/review/`); app: review bar,
violet gutter marks, Alt+N / Ctrl+Alt+V peek with a accept / r undo / ↑↓, accept/undo file/all,
tree marks, reload flash, turns dialog, Ctrl+K D. Deferred: Ctrl+K F (needs LSP, phase 7);
undo of a single change from the turns dialog (the peek does that per file).

### Phase 6: git (port of `git/`, `files/gitStatus.ts`) ✅
- Status in tree + gutter change markers, source control panel (stage / unstage hunks, commit, push,
  AI commit message), blame (status bar, inline, column), file history, branches, conflict resolution,
  multi-repo scan.
- Done: every git command runs on a thread (`app/git.rs`); status refreshes on file changes, after
  each git command and every 4 s. Tree letters + coloured names, gutter bars against the index,
  Alt+H change peek (s stage, r revert), next/previous change joins hunks and conflicts. Sidebar
  Files | Changes tab: stage / unstage / discard per file and per hunk, commit + amend, AI message
  via `claude -p`, pull / push (offers to publish a branch without upstream). Blame in the status
  bar, inline and as a column (Alt+B); history and branch dialogs. Several repositories: those in the
  project's folders (git.scanDepth, submodules) get a tab each in Source control.

### Phase 7: language servers (port of `lsp/`) ✅
- Server per language / package, diagnostics + Problems, completion, hover, signature help,
  definition, references, rename, code actions, formatting (Prettier / bun fmt / LSP), symbols.
- Done: `crates/duet-lsp` (stdio JSON-RPC client, copane's server table, non-blocking manager with
  debounced changes, restarts and idle stop; 36 tests with a fake server) and `app/lsp.rs`:
  squiggles + the worst message after each line, problems in the status bar, Problems list,
  F8 next problem, completion as you type (↑↓ Enter / Tab, docs of the selected item), hover on
  mouse rest or Cmd+Alt+I, signature help on `(` `,`, F12 / Cmd-click definition, references,
  F2 rename across files, Cmd+. quick fixes, organize imports, format (and format on save),
  symbols in file / project, Ctrl+K F sends the problems to the AI. Checked with clangd.
  Not ported: Prettier / bun fmt as formatters (the server formats).

### Phase 8: the rest (in progress)
- Markdown preview, image tabs (GIF), welcome page + recent folders, layout / restart restore,
  project search & replace panel, help modal, resources in status bar,
  auto-update + packaging (`.app` bundle, AppImage, Windows installer), CI.
- VS Code settings import: dropped (decided 2026-12-09: Duet takes nothing from VS Code).
- Done: welcome page (startup without a folder, and Ctrl+Alt+O over the editor; recent folders
  with branch and age, home / `/` warning, Delete forgets); quit / restart / switch folder ask
  Save all / Discard / Cancel; restart brings back the folder and tabs; pane widths in
  `layout.json`; unsaved work backed up after an internal error and restored next start;
  keyboard shortcuts dialog; resource use in the status bar (click for the breakdown);
  project search & replace as the sidebar's SEARCH tab (Ctrl+Alt+F / Ctrl+Shift+F); `duet-core::state`;
  packaging scripts and CI / release workflows (`docs/PACKAGING.md`).
- Project tabs (user request, 2026-12-09): several folders in one window, each a full
  workspace that keeps running in the background (agent alerts, turn ends, file changes, git);
  restart brings every tab back; closing the window asks each project with unsaved work.
- Done since: Markdown preview, image tabs, auto-update, perf tests in CI, SEARCH tab.
- Done: AI tabs come back after a restart (agents resume their Claude conversation; worktree tabs whose folder is gone are left out).

### Phase 9: behaviour parity with copane
Every function and behaviour must match copane (user requirement, 2026-12-09); the redesign
changes looks only. An audit (2026-12-09) found these gaps, in priority order:
1. ✅ Saving: refuse to overwrite a file changed on disk (Overwrite / Compare / Cancel), control
   character prompt, save-all and save-before-AI skip conflicted buffers, "Saved" notices,
   the conflict keeps the new disk text and the merge base (as copane's markConflict).
2. ✅ File tree operations: new file / folder (`a`, `A`, `/` makes folders), rename (`r`, F2),
   delete (Del, Cmd+Backspace on a Mac, confirm), drag-move (confirm), Esc, Shift+Alt+R;
   single click keeps tree focus, double-click focuses the editor; opening jumps to the first
   AI change. Tree right-click menu as copane. Not yet checked by
   hand in the GUI.
3. ✅ Context menus: tree and editor (definition, references, quick fix,
   cut / copy / paste / select all, send to AI, explain, fix bugs, write tests, preview).
4. ✅ Formatter chain: `editor.formatter` auto | prettier | bun | lsp, with copane's notices; the
   same chain on save.
5. ✅ Indent unit detection (tabs vs spaces, width 2–8) for Tab, Enter, indent / outdent, guides.
6. ✅ Navigation history (`nav.back` / `nav.forward`), recorded on every jump.
7. ✅ Ask-AI actions type the prompt without submitting, copane's wording; quick fix offers
   "Ask AI to fix".
8. ✅ Committing accepts AI changes (review follows git).
9. ✅ Ctrl+P `@` / `#` / `:` modes, recent files first, `ctrl+o` symbols, regex symbol fallback.
10. ✅ Mouse: Ctrl/Alt-click definition, gutter click / drag selects lines, marker click peeks,
    middle-click closes tabs, wheel over tabs cycles. (Definition is Cmd/Ctrl-click; Alt-click
    keeps adding a caret: copane's Alt-click was a stand-in for terminals that keep Ctrl-click.)
11. ✅ AI pane: copy on mouse release, clicks forwarded to the CLI, the last agent can't be closed,
    trust question pulls focus, a shell exiting 0 closes its tab, dev server restart button.
12. ✅ Worktree agents and the merge dialog (`ai.mergeAgent`).
13. ✅ Source control: "stage all and commit?", discard all, row menu, keyboard navigation,
    branch delete confirm, save before switching, history with diff pane, `y` copies sha.
14. ✅ Unused config keys: autocomplete, parameterHints, editor.startHidden, copyOnSelect,
    smoothScrolling, git.scanDepth / detectSubmodules (multi-repo).
15. ✅ Smaller: tab close picks the right neighbour, reopen-closed notices, "Saved" / "Copied"
    notices, status bar branch click opens source control, breadcrumbs symbol path, extra
    grammars (SCSS, Vue, Svelte, Astro, nginx, Dockerfile, SQL, Zig), `app.reportProblem`,
    `ai.run` shows only dev servers, Turns dialog with three columns and `r`.

## Porting rules
- Behaviour, key bindings and config keys follow copane; the README of copane is the spec.
- UI-free logic goes in `duet-core` (or the phase's crate) with unit tests, mirroring `copane/test/`.
- A UI action must never take the app down (copane's `safely()`): errors become notices.
- Things that existed only because of terminal limits (Alt stand-ins for keys terminals can't send,
  Nerd Font install, image protocols, width-method hacks) are dropped; real key combos are used,
  while the copane bindings keep working.
