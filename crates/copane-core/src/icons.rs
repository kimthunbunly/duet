//! File-tree icons (copane's `files/icons.ts`). "nerd" glyphs come from the bundled Caskaydia
//! Nerd Font, so in the desktop app they always work.

use crate::config::IconStyle;
use crate::theme::{Rgba, ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Icon {
    pub glyph: char,
    pub color: Rgba,
}

#[derive(Clone, Copy)]
struct Kind {
    nerd: char,
    simple: Option<char>,
    color: Rgba,
}

const fn k(nerd: u32, simple: Option<char>, color: Rgba) -> Kind {
    Kind { nerd: match char::from_u32(nerd) { Some(c) => c, None => '?' }, simple, color }
}

const TS: Kind = k(0xE628, Some('◆'), ui::ICON_BLUE);
const REACT: Kind = k(0xE7BA, Some('◆'), ui::ICON_CYAN);
const JS: Kind = k(0xE74E, Some('◆'), ui::ICON_YELLOW);
const JSON: Kind = k(0xE60B, Some('{'), ui::ICON_YELLOW);
const MD: Kind = k(0xE73E, Some('¶'), ui::ICON_BLUE);
const GIT: Kind = k(0xE702, Some('±'), ui::ICON_ORANGE);
const NPM: Kind = k(0xE71E, Some('■'), ui::ICON_RED);
const LOCK: Kind = k(0xF023, Some('·'), ui::DIM);
const SHELL: Kind = k(0xE795, Some('$'), ui::ICON_GREEN);
const CONFIG: Kind = k(0xE615, Some('≡'), ui::DIM);
const IMAGE: Kind = k(0xF1C5, Some('▣'), ui::ICON_PURPLE);
const CSS: Kind = k(0xE749, Some('#'), ui::ICON_BLUE);
const HTML: Kind = k(0xE736, Some('<'), ui::ICON_ORANGE);
const PYTHON: Kind = k(0xE73C, Some('◆'), ui::ICON_YELLOW);
const RUST: Kind = k(0xE7A8, Some('◆'), ui::ICON_ORANGE);
const GO: Kind = k(0xE627, Some('◆'), ui::ICON_CYAN);
const ZIG: Kind = k(0xE6A9, Some('◆'), ui::ICON_ORANGE);
const TEXT: Kind = k(0xF0F6, Some('·'), ui::TEXT);
const LICENSE: Kind = k(0xE60A, Some('©'), ui::ICON_YELLOW);
const DOCKER: Kind = k(0xE7B0, Some('◆'), ui::ICON_BLUE);
const ENV: Kind = k(0xF084, Some('·'), ui::ICON_YELLOW);
const FILE: Kind = k(0xF016, Some('·'), ui::DIM);
const FOLDER: Kind = k(0xF07B, None, ui::ICON_FOLDER);
const FOLDER_OPEN: Kind = k(0xF07C, None, ui::ICON_FOLDER);
const FOLDER_GIT: Kind = k(0xE5FB, None, ui::ICON_ORANGE);
const FOLDER_NPM: Kind = k(0xE5FA, None, ui::ICON_RED);
const FOLDER_GITHUB: Kind = k(0xE5FD, None, ui::TEXT);
const FOLDER_CONFIG: Kind = k(0xE5FC, None, ui::ICON_FOLDER);

fn by_name(lower: &str) -> Option<Kind> {
    Some(match lower {
        "package.json" => NPM,
        "package-lock.json" | "bun.lock" | "bun.lockb" | "yarn.lock" | "pnpm-lock.yaml" | "cargo.lock" => LOCK,
        ".gitignore" | ".gitattributes" | ".gitmodules" => GIT,
        "tsconfig.json" | "bunfig.toml" | "cargo.toml" => CONFIG,
        "license" | "license.md" | "license.txt" => LICENSE,
        "dockerfile" => DOCKER,
        _ => return None,
    })
}

fn by_ext(ext: &str) -> Kind {
    match ext {
        "ts" | "mts" | "cts" => TS,
        "tsx" | "jsx" => REACT,
        "js" | "mjs" | "cjs" => JS,
        "json" | "jsonc" => JSON,
        "md" | "mdx" => MD,
        "css" | "scss" => CSS,
        "html" | "htm" => HTML,
        "py" => PYTHON,
        "rs" => RUST,
        "go" => GO,
        "zig" => ZIG,
        "sh" | "bash" | "zsh" | "fish" => SHELL,
        "yml" | "yaml" | "toml" | "ini" => CONFIG,
        "txt" | "log" => TEXT,
        "lock" => LOCK,
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "ico" => IMAGE,
        _ => FILE,
    }
}

fn kind_for(name: &str, is_dir: bool, expanded: bool) -> Kind {
    let lower = name.to_lowercase();
    if is_dir {
        let special = match lower.as_str() {
            ".git" => Some(FOLDER_GIT),
            "node_modules" => Some(FOLDER_NPM),
            ".github" => Some(FOLDER_GITHUB),
            ".vscode" | ".claude" | ".config" => Some(FOLDER_CONFIG),
            _ => None,
        };
        return match (special, expanded) {
            (Some(s), true) => Kind { color: s.color, ..FOLDER_OPEN },
            (Some(s), false) => s,
            (None, true) => FOLDER_OPEN,
            (None, false) => FOLDER,
        };
    }
    if let Some(k) = by_name(&lower) {
        return k;
    }
    if lower == ".env" || lower.starts_with(".env.") {
        return ENV;
    }
    by_ext(lower.rsplit_once('.').map_or("", |(_, e)| e))
}

pub fn icon_for(name: &str, is_dir: bool, expanded: bool, style: IconStyle) -> Option<Icon> {
    let kind = kind_for(name, is_dir, expanded);
    let glyph = match style {
        IconStyle::None => return None,
        IconStyle::Nerd => kind.nerd,
        IconStyle::Simple => kind.simple?,
    };
    Some(Icon { glyph, color: kind.color })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icons() {
        assert_eq!(icon_for("main.rs", false, false, IconStyle::Nerd).unwrap().glyph, '\u{E7A8}');
        assert_eq!(icon_for(".env.local", false, false, IconStyle::Simple).unwrap().color, ui::ICON_YELLOW);
        assert_eq!(icon_for(".github", true, true, IconStyle::Nerd).unwrap().glyph, '\u{F07C}');
        assert!(icon_for("src", true, false, IconStyle::Simple).is_none());
    }
}
