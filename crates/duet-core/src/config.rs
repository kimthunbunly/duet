//! User configuration: `~/.config/duet/config.json` (JSON with comments and trailing commas),
//! the same keys as copane's `config/schema.ts` (copane's file is read while Duet has none).
//! Missing keys take their defaults; a file that fails to parse is ignored with a warning.

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    pub ai: AiConfig,
    pub editor: EditorConfig,
    /// Language servers per filetype, or `false` to turn one off.
    pub lsp: BTreeMap<String, LspEntry>,
    pub git: GitConfig,
    pub startup: StartupConfig,
    pub tree: TreeConfig,
    pub status_bar: StatusBarConfig,
    pub update: UpdateMode,
    pub key_style: KeyStyle,
    /// Extra key bindings per layer; `null` removes one.
    pub keys: BTreeMap<String, BTreeMap<String, Option<String>>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ai: AiConfig::default(),
            editor: EditorConfig::default(),
            lsp: BTreeMap::new(),
            git: GitConfig::default(),
            startup: StartupConfig::default(),
            tree: TreeConfig::default(),
            status_bar: StatusBarConfig::default(),
            update: UpdateMode::Auto,
            key_style: KeyStyle::Auto,
            keys: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq)]
#[serde(untagged)]
pub enum LspEntry {
    Off(bool),
    Server { command: Vec<String> },
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct AiConfig {
    /// Program to run in the AI pane: "claude", "codex", "opencode", "gemini", "/bin/zsh", ...
    pub command: String,
    pub args: Vec<String>,
    pub start_hidden: bool,
    pub max_scrollback_bytes: u64,
    pub notify: NotifyMode,
    pub agents: Vec<AgentEntry>,
    pub services: Vec<ServiceEntry>,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            command: "claude".into(),
            args: vec![],
            start_hidden: false,
            max_scrollback_bytes: 2_000_000,
            notify: NotifyMode::Bell,
            agents: vec![],
            services: vec![],
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct AgentEntry {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ServiceEntry {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum NotifyMode {
    Bell,
    Desktop,
    Off,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct EditorConfig {
    pub highlight_max_bytes: usize,
    pub parameter_hints: bool,
    pub highlight_cursor: bool,
    pub indent_guides: bool,
    pub cursor_style: CursorStyle,
    pub word_wrap: bool,
    pub start_hidden: bool,
    pub autocomplete: bool,
    pub save_before_ai: bool,
    pub auto_indent: bool,
    pub auto_closing_brackets: bool,
    pub formatter: Formatter,
    pub format_on_save: bool,
    pub smooth_scrolling: bool,
    pub copy_on_select: bool,
    /// New in Duet: the editor font size in points.
    pub font_size: f32,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            highlight_max_bytes: 1_000_000,
            parameter_hints: true,
            highlight_cursor: true,
            indent_guides: true,
            cursor_style: CursorStyle::Line,
            word_wrap: false,
            start_hidden: true,
            autocomplete: true,
            save_before_ai: true,
            auto_indent: true,
            auto_closing_brackets: true,
            formatter: Formatter::Auto,
            format_on_save: false,
            smooth_scrolling: true,
            copy_on_select: false,
            font_size: 13.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CursorStyle {
    Line,
    Block,
    Underline,
}

#[derive(Debug, Clone, Copy, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Formatter {
    Auto,
    Bun,
    Prettier,
    Lsp,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GitConfig {
    pub blame: bool,
    pub inline_blame: bool,
    pub ai_commit_message: bool,
    pub scan_depth: u8,
    pub detect_submodules: bool,
}

impl Default for GitConfig {
    fn default() -> Self {
        Self { blame: true, inline_blame: true, ai_commit_message: true, scan_depth: 1, detect_submodules: true }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct StartupConfig {
    pub welcome: bool,
}

impl Default for StartupConfig {
    fn default() -> Self {
        Self { welcome: true }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TreeConfig {
    pub icons: IconStyle,
    pub show_ignored: bool,
}

impl Default for TreeConfig {
    fn default() -> Self {
        // copane defaults to "simple" (a terminal may lack a Nerd Font); the app bundles one.
        Self { icons: IconStyle::Nerd, show_ignored: true }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    Nerd,
    Simple,
    None,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(default)]
pub struct StatusBarConfig {
    pub resources: bool,
}

impl Default for StatusBarConfig {
    fn default() -> Self {
        Self { resources: true }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    Auto,
    Notify,
    Off,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum KeyStyle {
    Auto,
    Mac,
    Pc,
}

impl KeyStyle {
    /// Mac keys in effect: "auto" means on macOS.
    pub fn is_mac(self) -> bool {
        match self {
            KeyStyle::Mac => true,
            KeyStyle::Pc => false,
            KeyStyle::Auto => cfg!(target_os = "macos"),
        }
    }
}

fn config_base() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Duet's own config: `$XDG_CONFIG_HOME/duet/config.json`, else `~/.config/duet/config.json`.
pub fn config_path() -> PathBuf {
    config_base().join("duet").join("config.json")
}

/// The config to read: Duet's, or copane's (same keys) while Duet has none yet.
pub fn config_read_path() -> PathBuf {
    let own = config_path();
    let copane = config_base().join("copane").join("config.json");
    if !own.exists() && copane.exists() { copane } else { own }
}

/// The path with the home folder shown as `~`.
pub fn short_path(path: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = path.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

/// Parses config text. Errors are a message for the status bar.
pub fn parse_config(text: &str) -> Result<Config, String> {
    if text.trim().is_empty() {
        return Ok(Config::default());
    }
    json5::from_str::<Config>(text).map_err(|e| e.to_string())
}

/// Loads the user config. Problems are returned as a warning and defaults are used.
pub fn load_config(path: &Path) -> (Config, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(_) => return (Config::default(), None),
    };
    match parse_config(&text) {
        Ok(c) => match validate(&c) {
            Ok(()) => (c, None),
            Err(e) => (Config::default(), Some(format!("Config ignored: {e} ({})", short_path(path)))),
        },
        Err(e) => (Config::default(), Some(format!("Config ignored: {e} ({})", short_path(path)))),
    }
}

/// Range checks serde can't express (zod's `.min()` / `.max()`).
fn validate(c: &Config) -> Result<(), String> {
    if c.ai.command.is_empty() {
        return Err("ai.command: must not be empty".into());
    }
    if c.ai.max_scrollback_bytes > 50_000_000 {
        return Err("ai.maxScrollbackBytes: at most 50000000".into());
    }
    if c.git.scan_depth > 5 {
        return Err("git.scanDepth: at most 5".into());
    }
    if c.editor.highlight_max_bytes == 0 {
        return Err("editor.highlightMaxBytes: must be positive".into());
    }
    for layer in c.keys.keys() {
        if !matches!(layer.as_str(), "global" | "editor" | "tree" | "ai") {
            return Err(format!("keys.{layer}: unknown layer"));
        }
    }
    if let Some((name, _)) = c.lsp.iter().find(|(_, v)| matches!(v, LspEntry::Off(true))) {
        return Err(format!("lsp.{name}: expected an object or false"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_for_empty() {
        assert_eq!(parse_config("").unwrap(), Config::default());
        assert_eq!(parse_config("{}").unwrap().ai.command, "claude");
    }

    #[test]
    fn jsonc_with_comments_and_trailing_commas() {
        let c = parse_config(
            r#"{
              // the AI
              "ai": { "command": "codex", "args": ["--x"], },
              "editor": { "wordWrap": true, "cursorStyle": "block" },
              "lsp": { "python": { "command": ["pylsp"] }, "go": false },
              "keys": { "global": { "ctrl+o": "file.picker", "ctrl+w": null } },
              "keyStyle": "pc",
            }"#,
        )
        .unwrap();
        assert_eq!(c.ai.command, "codex");
        assert_eq!(c.ai.args, vec!["--x"]);
        assert!(c.editor.word_wrap);
        assert_eq!(c.editor.cursor_style, CursorStyle::Block);
        assert!(c.editor.save_before_ai, "unset keys keep defaults");
        assert_eq!(c.lsp["go"], LspEntry::Off(false));
        assert_eq!(c.keys["global"]["ctrl+w"], None);
        assert!(!c.key_style.is_mac());
    }

    #[test]
    fn invalid_values_are_errors() {
        assert!(parse_config(r#"{ "update": "sometimes" }"#).is_err());
        let c = parse_config(r#"{ "git": { "scanDepth": 9 } }"#).unwrap();
        assert!(validate(&c).is_err());
    }
}
