# Duet: layout and interface design

Duet is an editor built around one loop: **ask the AI → watch it work → review what it changed →
commit**. The layout should make that loop visible at a glance and reachable by mouse as well as by
keyboard. The first port copied copane's terminal layout, where every feature hid behind a key.

## What was wrong (audit, Dec 2026)

| Area | Problem | Why it matters |
|---|---|---|
| Whole window | No toolbar, rail or menu: every feature hides behind a key | You cannot discover features; a new user sees three dark boxes |
| Title bar | System title repeats the full path; ~28 px of chrome that does nothing | Wasted space, no place for global actions |
| Sidebar | "Files / Changes" is underlined text; the folder name is a bare caption | Weak affordance; there is no room for more views (search, AI review) |
| AI pane | Labelled "ZSH" in caps, with no sign that it is the AI or whether it is working | The product's core feature has the least identity |
| Status bar | Notices, blame and the chord hint take turns overwriting the left side | Branch and review state disappear while a message shows |
| Command palette | Opens with **Quit** selected, no grouping, plain-text shortcuts | Pressing Enter by reflex quits the app; long list is hard to scan |
| Source control | Five equal-weight buttons; Commit is not the obvious primary action | The main action does not stand out |
| Focus | Only a 2 px tab underline shows which pane takes keys | Typing into the wrong pane |

## Layout

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ ● ● ●  [▣ rv ×] ▣ api  +   [ ⌕ Search files and commands      ⌘P ]       ◧ ◨ │  title bar 40
├──┬───────────────┬──────────────────────────────────┬───────────────────────┤
│▣ │ EXPLORER   + ⟳│ main.rs ×  lib.rs ●              │ ★ AI  claude ●  zsh  +│  headers 34
│⎇²│ ▾ src         │ rv › src › main.rs               │                       │  breadcrumb 24
│★³│   main.rs   M │  1 fn main() {                   │  agent terminal       │
│  │   lib.rs      │  2     let a = 10;               │                       │
│  │               │                                  │                       │
│⌘ │               │                                  ├───────────────────────┤
│⚙ │               │                                  │ ★ 3 files to review  ›│  review strip
├──┴───────────────┴──────────────────────────────────┴───────────────────────┤
│ ⎇ master ↑1  2 changed  ★ 3 to review      Ln 2, Col 1  UTF-8  LF  Rust │  status 24
└──────────────────────────────────────────────────────────────────────────────┘
                                                               ┌──────────────┐
                                                               │ ▌Committed a8│  toasts
                                                               └──────────────┘
```

1. **Title bar (40 px)**, drawn by Duet in the window's top strip (macOS: full-size content view,
   traffic lights kept). From left to right:
   - the **project tabs**: one folder per tab, each a whole workspace (tree, tabs, agents,
     servers, git), as copane in several terminal tabs. With one project it is a single
     switcher (`rv ▾` → recent folders); `+` opens a folder in a new tab. A background tab
     shows a dot when its agent finished (green) or waits for you (amber), and `●` before the
     name when it has unsaved files. Click switches, middle-click or × closes (asking about
     unsaved work), Ctrl+Shift+PgUp/PgDn (⌘⇧[ / ⌘⇧]) cycles.
   - The branch is shown once, in the status bar.
   - the **search pill**, centred: one obvious entry point; a click opens Go to file, typing `>`
     there gives commands
   - layout toggles for the sidebar and the AI pane, which show whether each is open
   - Dragging empty space moves the window; a double-click zooms it.
2. **Activity rail (44 px)**, left edge:
   - Explorer, Source control (badge: changed files), AI review (badge: files to review)
   - at the bottom: Command palette and Settings
   - Clicking the active view hides the sidebar, as in VS Code and Zed.
3. **Sidebar**:
   - a header row with the view's name in small caps and its actions as icon buttons on the right
   - the folder name moves to the title bar's project switcher
4. **Editor**:
   - tabs with file-type icons
   - a **breadcrumb** row (folder › folder › file), which shows where you are without the window title
   - an empty state that teaches the four keys that matter
5. **AI pane**:
   - a header that says **AI** with an activity dot (idle / working / waiting for you)
   - session tabs as pills in normal case, "+" for new agent / terminal / server
   - When the AI has changed files, a **review strip** at the bottom of the pane shows the count with
     Review and Accept all. The review loop then lives next to the agent that caused it.
6. **Status bar (24 px)**, in fixed slots that never overwrite each other:
   - left: branch + sync (→ branch picker), changed files, AI review count, chord hint
   - right: blame of the caret line, Ln/Col, selection and cursor count, EOL, encoding, language
7. **Toasts**:
   - Notices float above the status bar at the bottom right, with a coloured edge (info / warning / error).
   - Info toasts fade after 4 s; warnings and errors stay 10 s and can be clicked away.
   - The status bar stays stable.

## Command palette

- **Recent first**: with an empty query, the commands you ran most recently come first, then the rest
  grouped by area. Quit is never the default row.
- Each row shows its **category** as a dim prefix (File, Edit, Go, View, Git, AI, Terminal, Language,
  Merge), its title with the matched letters in accent, and its shortcut as **key caps**.

## Tokens

| Token | Value |
|---|---|
| Spacing | 4 · 8 · 12 · 16 |
| Radius | 4 (controls) · 6 (tabs, chips) · 10 (popups) |
| Type | 11 caption · 12 label · 13 body UI · 14 title · code at the editor's font size |
| Heights | title 40 · header 34 · breadcrumb 24 · row 24 · status 24 · rail item 40 |
| Surfaces | `BG` #121212 editor and terminal · `PANEL_BG` #171717 side panels · `CHROME_BG` #0f0f0f title, rail and status · `RAISED` #1f1f1f popups |
| Accent | Clay #d77757: focus, primary buttons, the active tab. AI is purple (#af87ff) everywhere: AI marks, the review strip, the AI badge |
| Focus | the focused pane's header gets a 1 px clay line along its bottom edge, and its title brightens |

## Interaction rules

- Every keyboard feature also has a visible place to click. Every clickable control shows its shortcut
  in a tooltip.
- Row actions in lists (stage, discard) appear on hover and on the selected row, so lists stay calm.
- Destructive actions (discard, delete branch) ask twice or confirm; they are never the default.
