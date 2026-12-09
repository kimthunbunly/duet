//! Key bindings per focus layer (copane's `keymap/bindings.ts` and `keymap/keys.ts`).
//! Keys are strings "ctrl+alt+shift+cmd+name"; a chord is two keys separated by a space.
//! In a window every key combination arrives as pressed, so the terminal workarounds of copane
//! (Ctrl+_ for Ctrl+/, ESC sequences) are not needed, but their bindings are kept harmlessly.

use crate::commands;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Layer {
    Global,
    Editor,
    Tree,
    Ai,
}

impl Layer {
    pub const ALL: [Layer; 4] = [Layer::Global, Layer::Editor, Layer::Tree, Layer::Ai];
    pub fn parse(s: &str) -> Option<Layer> {
        Some(match s {
            "global" => Layer::Global,
            "editor" => Layer::Editor,
            "tree" => Layer::Tree,
            "ai" => Layer::Ai,
            _ => return None,
        })
    }
}

const GLOBAL: &[(&str, &str)] = &[
    ("ctrl+shift+pagedown", "project.next"),
    ("ctrl+shift+pageup", "project.prev"),
    ("ctrl+shift+]", "project.next"),
    ("ctrl+shift+[", "project.prev"),
    ("ctrl+shift+}", "project.next"),
    ("ctrl+shift+{", "project.prev"),
    ("ctrl+alt+shift+o", "project.open"),
    ("ctrl+q", "app.quit"),
    ("ctrl+s", "file.save"),
    ("ctrl+p", "file.picker"),
    ("ctrl+b", "view.toggleSidebar"),
    ("alt+e", "focus.tree"),
    ("ctrl+shift+e", "focus.tree"),
    ("ctrl+e", "focus.editor"),
    ("ctrl+j", "focus.ai"),
    ("ctrl+w", "buffer.close"),
    ("ctrl+pagedown", "buffer.next"),
    ("ctrl+pageup", "buffer.prev"),
    ("ctrl+tab", "buffer.next"),
    ("ctrl+shift+tab", "buffer.prev"),
    ("f1", "app.palette"),
    ("ctrl+shift+p", "app.palette"),
    ("ctrl+alt+p", "app.palette"),
    ("ctrl+alt+k", "app.help"),
    ("ctrl+l", "ai.sendContext"),
    ("ctrl+alt+r", "app.restart"),
    ("ctrl+alt+o", "file.openRecent"),
    ("ctrl+alt+j", "view.toggleAi"),
    ("ctrl+alt+m", "view.maximizeEditor"),
    ("ctrl+alt+x", "view.maximizeAi"),
    ("ctrl+f", "find.open"),
    ("ctrl+h", "find.replace"),
    ("ctrl+shift+h", "find.replace"),
    ("ctrl+g", "edit.gotoLine"),
    ("ctrl+alt+f", "search.files"),
    ("ctrl+shift+f", "search.files"),
    ("ctrl+alt+d", "git.changes"),
    ("ctrl+shift+g", "git.changes"),
    ("ctrl+alt+z", "ai.turns"),
    ("alt+n", "ai.nextChange"),
    ("alt+p", "ai.prevChange"),
    ("ctrl+alt+v", "ai.nextChange"),
    ("ctrl+alt+n", "ai.newAgent"),
    ("ctrl+alt+pagedown", "ai.nextAgent"),
    ("ctrl+alt+pageup", "ai.prevAgent"),
    ("ctrl+alt+g", "git.fileHistory"),
    ("ctrl+alt+b", "git.branches"),
    ("ctrl+alt+t", "buffer.reopenClosed"),
    ("ctrl+shift+t", "buffer.reopenClosed"),
    ("ctrl+t", "file.symbolInProject"),
    ("ctrl+shift+o", "file.symbolInFile"),
    ("ctrl+o", "file.symbolInFile"),
    ("alt+1", "buffer.goto1"),
    ("alt+2", "buffer.goto2"),
    ("alt+3", "buffer.goto3"),
    ("alt+4", "buffer.goto4"),
    ("alt+5", "buffer.goto5"),
    ("alt+6", "buffer.goto6"),
    ("alt+7", "buffer.goto7"),
    ("alt+8", "buffer.goto8"),
    ("alt+9", "buffer.goto9"),
    ("ctrl+k ctrl+s", "app.help"),
    ("ctrl+k z", "view.maximizeEditor"),
    ("ctrl+k s", "file.saveAll"),
    ("ctrl+k v", "markdown.togglePreviewSide"),
    ("ctrl+k f", "ai.fixProblems"),
    ("ctrl+k e", "ai.fixTerminalError"),
    ("ctrl+k d", "ai.reviewChanges"),
    ("alt+`", "ai.newTerminal"),
    ("ctrl+`", "ai.newTerminal"),
    ("alt+shift+v", "markdown.openPreview"),
    ("ctrl+shift+v", "markdown.openPreview"),
    ("alt+left", "nav.back"),
    ("alt+right", "nav.forward"),
    ("ctrl+alt+left", "nav.back"),
    ("ctrl+alt+right", "nav.forward"),
    ("ctrl+alt+e", "lsp.problems"),
    ("ctrl+shift+m", "lsp.problems"),
    ("f8", "lsp.nextProblem"),
    ("f12", "lsp.definition"),
];

const EDITOR: &[(&str, &str)] = &[
    ("ctrl+c", "edit.copy"),
    ("ctrl+x", "edit.cut"),
    ("ctrl+v", "edit.paste"),
    ("ctrl+a", "edit.selectAll"),
    ("ctrl+r", "buffer.reloadFromDisk"),
    ("ctrl+z", "edit.undo"),
    ("ctrl+y", "edit.redo"),
    ("ctrl+shift+z", "edit.redo"),
    ("ctrl+space", "lsp.complete"),
    ("ctrl+alt+i", "lsp.hover"),
    ("alt+z", "view.wordWrap"),
    ("ctrl+d", "edit.addOccurrence"),
    ("alt+h", "git.peekHunk"),
    ("alt+b", "git.toggleFileBlame"),
    ("alt+f5", "git.nextChange"),
    ("alt+shift+f5", "git.prevChange"),
    ("ctrl+alt+a", "edit.allOccurrences"),
    ("ctrl+shift+l", "edit.allOccurrences"),
    ("f2", "lsp.rename"),
    ("ctrl+.", "lsp.quickFix"),
    ("alt+.", "lsp.quickFix"),
    ("alt+shift+o", "lsp.organizeImports"),
    ("shift+f12", "lsp.references"),
    ("ctrl+alt+l", "lsp.format"),
    ("alt+shift+f", "lsp.format"),
    ("ctrl+/", "edit.toggleComment"),
    ("ctrl+_", "edit.toggleComment"),
    ("alt+up", "edit.moveLineUp"),
    ("alt+down", "edit.moveLineDown"),
    ("alt+shift+up", "edit.duplicateLineUp"),
    ("alt+shift+down", "edit.duplicateLineDown"),
    ("ctrl+alt+up", "edit.duplicateLineUp"),
    ("ctrl+alt+down", "edit.duplicateLineDown"),
    ("alt+shift+k", "edit.deleteLine"),
    ("ctrl+shift+k", "edit.deleteLine"),
    ("alt+shift+r", "file.revealInOS"),
    ("tab", "edit.indent"),
    ("shift+tab", "edit.outdent"),
    ("ctrl+]", "edit.indentLine"),
    ("ctrl+[", "edit.outdent"),
    ("ctrl+k ctrl+c", "edit.addComment"),
    ("ctrl+k ctrl+u", "edit.removeComment"),
    ("ctrl+k ctrl+x", "edit.trimWhitespace"),
    ("ctrl+k ctrl+i", "lsp.hover"),
    ("ctrl+k ctrl+f", "lsp.format"),
];

/// While the AI terminal has focus only these reach the app; everything else goes to the CLI.
const AI: &[(&str, &str)] = &[
    ("ctrl+shift+pagedown", "project.next"),
    ("ctrl+shift+pageup", "project.prev"),
    ("ctrl+shift+]", "project.next"),
    ("ctrl+shift+[", "project.prev"),
    ("ctrl+shift+}", "project.next"),
    ("ctrl+shift+{", "project.prev"),
    ("ctrl+alt+shift+o", "project.open"),
    ("ctrl+q", "app.quit"),
    ("ctrl+e", "focus.editor"),
    ("ctrl+p", "file.picker"),
    ("f1", "app.palette"),
    ("ctrl+alt+r", "app.restart"),
    ("ctrl+alt+j", "view.toggleAi"),
    ("ctrl+alt+x", "view.maximizeAi"),
    ("ctrl+alt+d", "git.changes"),
    ("ctrl+alt+z", "ai.turns"),
    ("ctrl+alt+w", "ai.closeAgent"),
    ("ctrl+alt+v", "ai.nextChange"),
    ("ctrl+alt+n", "ai.newAgent"),
    ("alt+`", "ai.newTerminal"),
    ("ctrl+alt+pagedown", "ai.nextAgent"),
    ("ctrl+alt+pageup", "ai.prevAgent"),
];

/// What changes on a Mac. Every Ctrl key also works with Cmd (`cmd_as_ctrl`). `None` removes one.
const MAC: &[(Layer, &str, Option<&str>)] = &[
    (Layer::Global, "alt+left", None),
    (Layer::Global, "alt+right", None),
    (Layer::Global, "ctrl+-", Some("nav.back")),
    (Layer::Global, "ctrl+shift+-", Some("nav.forward")),
    (Layer::Global, "cmd+shift+[", Some("buffer.prev")),
    (Layer::Global, "cmd+shift+]", Some("buffer.next")),
    (Layer::Global, "cmd+alt+left", Some("buffer.prev")),
    (Layer::Global, "cmd+alt+right", Some("buffer.next")),
    // Ctrl+1..9 are not bound, so Cmd+1..9 need their own bindings.
    (Layer::Global, "cmd+1", Some("buffer.goto1")),
    (Layer::Global, "cmd+2", Some("buffer.goto2")),
    (Layer::Global, "cmd+3", Some("buffer.goto3")),
    (Layer::Global, "cmd+4", Some("buffer.goto4")),
    (Layer::Global, "cmd+5", Some("buffer.goto5")),
    (Layer::Global, "cmd+6", Some("buffer.goto6")),
    (Layer::Global, "cmd+7", Some("buffer.goto7")),
    (Layer::Global, "cmd+8", Some("buffer.goto8")),
    (Layer::Global, "cmd+9", Some("buffer.goto9")),
    (Layer::Editor, "alt+b", None),
    (Layer::Editor, "alt+shift+b", Some("git.toggleFileBlame")),
    (Layer::Ai, "cmd+c", Some("ai.copySelection")),
];

const MOD_ORDER: [&str; 4] = ["ctrl", "alt", "shift", "cmd"];

/// "Ctrl+Shift+A" → "ctrl+shift+a"; aliases (meta, option, command, super, control) folded.
pub fn normalize_binding(binding: &str) -> String {
    binding.split_whitespace().map(normalize_key).collect::<Vec<_>>().join(" ")
}

fn normalize_key(k: &str) -> String {
    let lower = k.to_lowercase();
    // "ctrl++" style: a trailing plus is the key itself.
    let (mods_part, name) = match lower.strip_suffix("++") {
        Some(m) => (format!("{m}+"), "+".to_string()),
        None => match lower.rsplit_once('+') {
            Some((m, n)) if !n.is_empty() => (format!("{m}+"), n.to_string()),
            _ => (String::new(), lower.clone()),
        },
    };
    let mods: Vec<&str> = mods_part
        .split('+')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| match m {
            "meta" | "option" | "opt" => "alt",
            "control" => "ctrl",
            "command" | "super" | "win" => "cmd",
            other => other,
        })
        .collect();
    let mut out: Vec<String> = MOD_ORDER.iter().filter(|m| mods.contains(m)).map(|m| m.to_string()).collect();
    out.push(match name.trim() {
        "esc" => "escape".into(),
        "return" => "enter".into(),
        "del" => "delete".into(),
        "pgup" => "pageup".into(),
        "pgdn" => "pagedown".into(),
        n => n.into(),
    });
    out.join("+")
}

/// Cmd with these is text navigation, never a Ctrl command.
const CMD_NATIVE: &[&str] = &["left", "right", "up", "down", "home", "end", "backspace", "delete"];

/// The Ctrl binding a Cmd key stands for ("cmd+shift+p" → "ctrl+shift+p"), or `None`.
pub fn cmd_as_ctrl(keys: &str) -> Option<String> {
    let mut any = false;
    let mut out = vec![];
    for k in keys.split(' ') {
        let mut parts: Vec<&str> = k.split('+').collect();
        let name = parts.pop().unwrap_or("");
        if !parts.contains(&"cmd") {
            out.push(k.to_string());
            continue;
        }
        if parts.contains(&"ctrl") || CMD_NATIVE.contains(&name) {
            return None;
        }
        any = true;
        let mut v = vec!["ctrl"];
        v.extend(parts.iter().filter(|p| **p != "cmd"));
        v.push(name);
        out.push(v.join("+"));
    }
    any.then(|| out.join(" "))
}

/// "ctrl+k ctrl+c" → "Ctrl+K Ctrl+C", or on a Mac "⌘K ⌘C" (Ctrl shown as ⌘, which reaches it).
pub fn pretty_keys(keys: &str, mac: bool) -> String {
    keys.split(' ')
        .map(|k| {
            let mut parts: Vec<&str> = k.split('+').collect();
            let name = parts.pop().unwrap_or("");
            if mac {
                let has = |m: &str| parts.contains(&m);
                // On a Mac, Ctrl bindings are pressed with Cmd.
                let (ctrl, cmd) = (false, has("cmd") || has("ctrl"));
                let mut s = String::new();
                if ctrl {
                    s.push('⌃');
                }
                if has("alt") {
                    s.push('⌥');
                }
                if has("shift") {
                    s.push('⇧');
                }
                if cmd {
                    s.push('⌘');
                }
                s + &mac_name(name)
            } else {
                parts.iter().map(|p| cap(p)).chain(std::iter::once(cap(name))).collect::<Vec<_>>().join("+")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn cap(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn mac_name(n: &str) -> String {
    match n {
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        "backspace" => "⌫".into(),
        "delete" => "⌦".into(),
        "enter" => "⏎".into(),
        "escape" => "⎋".into(),
        "tab" => "⇥".into(),
        "pageup" => "PgUp".into(),
        "pagedown" => "PgDn".into(),
        _ => cap(n),
    }
}

/// Resolved bindings for every layer.
#[derive(Debug, Clone)]
pub struct Keymap {
    pub layers: HashMap<Layer, BTreeMap<String, String>>,
    pub mac: bool,
}

impl Keymap {
    /// Defaults, then Mac changes, then the user's `keys` from config. Unknown command ids are
    /// returned, not applied.
    pub fn build(user: &BTreeMap<String, BTreeMap<String, Option<String>>>, mac: bool) -> (Keymap, Vec<String>) {
        let mut layers: HashMap<Layer, BTreeMap<String, String>> = HashMap::new();
        for (layer, defs) in [(Layer::Global, GLOBAL), (Layer::Editor, EDITOR), (Layer::Tree, &[][..]), (Layer::Ai, AI)] {
            layers.insert(layer, defs.iter().map(|(k, v)| (normalize_binding(k), v.to_string())).collect());
        }
        if mac {
            for (layer, k, v) in MAC {
                let m = layers.get_mut(layer).unwrap();
                match v {
                    Some(id) => m.insert(normalize_binding(k), id.to_string()),
                    None => m.remove(&normalize_binding(k)),
                };
            }
        }
        let mut unknown = vec![];
        for (layer_name, map) in user {
            let Some(layer) = Layer::parse(layer_name) else { continue };
            let m = layers.get_mut(&layer).unwrap();
            for (k, v) in map {
                match v {
                    None => {
                        m.remove(&normalize_binding(k));
                    }
                    Some(id) if commands::exists(id) => {
                        m.insert(normalize_binding(k), id.clone());
                    }
                    Some(id) => unknown.push(id.clone()),
                }
            }
        }
        (Keymap { layers, mac }, unknown)
    }

    /// The command a key runs in one layer: its own binding, else (Cmd held) the Ctrl one.
    pub fn lookup(&self, layer: Layer, keys: &str) -> Option<&str> {
        let m = &self.layers[&layer];
        if let Some(id) = m.get(keys) {
            return Some(id);
        }
        cmd_as_ctrl(keys).and_then(|k| m.get(&k)).map(String::as_str)
    }

    /// Whether a key starts a chord in a layer ("ctrl+k", or Cmd+K standing for it).
    pub fn starts_chord(&self, layer: Layer, key: &str) -> bool {
        let ctrl = cmd_as_ctrl(key);
        self.layers[&layer]
            .keys()
            .any(|b| b.starts_with(&format!("{key} ")) || ctrl.as_ref().is_some_and(|c| b.starts_with(&format!("{c} "))))
    }

    /// Resolve a key for the focused layer: the focused layer first, then global (except in the
    /// AI pane, which only has its own list).
    pub fn resolve(&self, focused: Layer, keys: &str) -> Option<&str> {
        self.lookup(focused, keys).or_else(|| if focused == Layer::Ai { None } else { self.lookup(Layer::Global, keys) })
    }

    pub fn resolve_starts_chord(&self, focused: Layer, key: &str) -> bool {
        self.starts_chord(focused, key) || (focused != Layer::Ai && self.starts_chord(Layer::Global, key))
    }

    /// A command's first shortcut, for the palette.
    pub fn shortcut_for(&self, id: &str) -> Option<String> {
        for layer in Layer::ALL {
            // Prefer the shortest, most direct binding.
            let mut keys: Vec<&String> = self.layers[&layer].iter().filter(|(_, v)| *v == id).map(|(k, _)| k).collect();
            keys.sort_by_key(|k| (k.contains(' '), k.contains("alt") && !self.mac, k.len()));
            if let Some(k) = keys.first() {
                return Some(pretty_keys(k, self.mac));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!(normalize_binding("Shift+Ctrl+A"), "ctrl+shift+a");
        assert_eq!(normalize_binding("ctrl+k  Ctrl+C"), "ctrl+k ctrl+c");
        assert_eq!(normalize_binding("Option+Command+Left"), "alt+cmd+left");
        assert_eq!(normalize_binding("ctrl++"), "ctrl++");
    }

    #[test]
    fn cmd_stands_for_ctrl() {
        assert_eq!(cmd_as_ctrl("cmd+shift+p").as_deref(), Some("ctrl+shift+p"));
        assert_eq!(cmd_as_ctrl("cmd+left"), None);
        assert_eq!(cmd_as_ctrl("cmd+k cmd+s").as_deref(), Some("ctrl+k ctrl+s"));
        assert_eq!(cmd_as_ctrl("ctrl+p"), None);
    }

    #[test]
    fn layers_overrides_and_chords() {
        let mut user = BTreeMap::new();
        user.insert(
            "global".to_string(),
            BTreeMap::from([("ctrl+o".to_string(), Some("file.picker".to_string())), ("ctrl+w".to_string(), None), ("ctrl+u".to_string(), Some("no.such".to_string()))]),
        );
        let (km, unknown) = Keymap::build(&user, true);
        assert_eq!(unknown, vec!["no.such"]);
        assert_eq!(km.resolve(Layer::Editor, "ctrl+o"), Some("file.picker"));
        assert_eq!(km.resolve(Layer::Editor, "ctrl+w"), None);
        assert_eq!(km.resolve(Layer::Editor, "cmd+s"), Some("file.save"));
        assert_eq!(km.resolve(Layer::Editor, "ctrl+z"), Some("edit.undo"));
        assert_eq!(km.resolve(Layer::Ai, "ctrl+s"), None, "the CLI gets it");
        assert!(km.resolve_starts_chord(Layer::Editor, "cmd+k"));
        assert_eq!(km.resolve(Layer::Editor, "cmd+k cmd+c"), Some("edit.addComment"));
        assert_eq!(km.resolve(Layer::Global, "alt+left"), None, "Option+← moves by word on a Mac");
        assert_eq!(pretty_keys("ctrl+shift+p", true), "⇧⌘P");
        assert_eq!(pretty_keys("ctrl+k s", false), "Ctrl+K S");
    }
}
