//! Colours: Claude Code's dark palette on near-black greys (copane's `config/theme.ts`).
//! Plain RGBA so the core stays UI-free; the app converts to its own colour type.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const fn hex(v: u32) -> Self {
        Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    }
    pub const fn with_alpha(self, a: u8) -> Self {
        Rgba(self.0, self.1, self.2, a)
    }
}

pub mod claude {
    use super::Rgba;
    pub const CLAY: Rgba = Rgba::hex(0xd77757);
    pub const PERIWINKLE: Rgba = Rgba::hex(0xb1b9f9);
    pub const GREEN: Rgba = Rgba::hex(0x4eba65);
    pub const ROSE: Rgba = Rgba::hex(0xff6b80);
    pub const AMBER: Rgba = Rgba::hex(0xffc107);
    pub const PURPLE: Rgba = Rgba::hex(0xaf87ff);
    pub const TEXT: Rgba = Rgba::hex(0xe8e6e3);
    pub const MUTED: Rgba = Rgba::hex(0x999999);
    pub const TEAL: Rgba = Rgba::hex(0x7fcfc4);
}

/// UI colours, by role.
pub mod ui {
    use super::{Rgba, claude};
    pub const BG: Rgba = Rgba::hex(0x121212);
    pub const PANEL_BG: Rgba = Rgba::hex(0x171717);
    pub const AI_FG: Rgba = claude::TEXT;
    pub const AI_BG: Rgba = Rgba::hex(0x121212);
    pub const BORDER: Rgba = Rgba::hex(0x333333);
    pub const BORDER_FOCUSED: Rgba = claude::CLAY;
    pub const TEXT: Rgba = claude::TEXT;
    pub const DIM: Rgba = Rgba::hex(0x8a8a8a);
    pub const IGNORED_FG: Rgba = Rgba::hex(0x5f5f5f);
    pub const ACCENT: Rgba = claude::CLAY;
    pub const WARN: Rgba = claude::AMBER;
    pub const ERROR: Rgba = claude::ROSE;
    pub const OK: Rgba = claude::GREEN;
    pub const SELECTION_BG: Rgba = Rgba::hex(0x2f3548);
    pub const CURSOR: Rgba = claude::CLAY;
    pub const GUTTER_FG: Rgba = Rgba::hex(0x555555);
    pub const GUTTER_BG: Rgba = Rgba::hex(0x171717);
    pub const STATUS_BG: Rgba = Rgba::hex(0x0d0d0d);
    pub const TAB_ACTIVE_BG: Rgba = Rgba::hex(0x242424);
    pub const TAB_INACTIVE_BG: Rgba = Rgba::hex(0x171717);
    pub const HEADER_BG: Rgba = Rgba::hex(0x171717);
    pub const HEADER_FG: Rgba = claude::MUTED;
    pub const DIVIDER: Rgba = Rgba::hex(0x262626);
    pub const SCROLL_THUMB: Rgba = Rgba::hex(0x3f3f3f);
    pub const SEGMENT_BG: Rgba = Rgba::hex(0x262626);
    pub const ACCENT_DIM: Rgba = Rgba::hex(0x5a3a2e);
    pub const CURRENT_LINE_BG: Rgba = Rgba::hex(0x1b1b1b);
    pub const BRACKET_MATCH_BG: Rgba = Rgba::hex(0x3d3d3d);
    pub const WORD_OCCURRENCE_BG: Rgba = Rgba::hex(0x2c2c2c);
    pub const INDENT_GUIDE: Rgba = Rgba::hex(0x262626);
    pub const GIT_ADD: Rgba = claude::GREEN;
    pub const GIT_MOD: Rgba = claude::AMBER;
    pub const GIT_DEL: Rgba = claude::ROSE;
    pub const RELOAD_BG: Rgba = Rgba::hex(0x1e3322);
    pub const DIFF_ADDED_BG: Rgba = Rgba::hex(0x1e3322);
    pub const DIFF_REMOVED_BG: Rgba = Rgba::hex(0x3a1e22);
    pub const INLINE_BLAME: Rgba = Rgba::hex(0x5f5f5f);
    pub const AI_EDIT: Rgba = claude::PURPLE;
    pub const WARN_BAR_BG: Rgba = Rgba::hex(0x3b3415);
    pub const MERGE_BAR_BG: Rgba = Rgba::hex(0x2a2716);
    pub const AI_REVIEW_BG: Rgba = Rgba::hex(0x2a2340);
    pub const FIND_MATCH_BG: Rgba = Rgba::hex(0x4a3a1a);
    pub const FIND_CURRENT_BG: Rgba = Rgba::hex(0x7a5a12);
    pub const ICON_BLUE: Rgba = Rgba::hex(0x6aa5d6);
    pub const ICON_CYAN: Rgba = Rgba::hex(0x6cc4c4);
    pub const ICON_YELLOW: Rgba = Rgba::hex(0xe8c07d);
    pub const ICON_ORANGE: Rgba = claude::CLAY;
    pub const ICON_RED: Rgba = claude::ROSE;
    pub const ICON_GREEN: Rgba = Rgba::hex(0x8cc79a);
    pub const ICON_PURPLE: Rgba = claude::PURPLE;
    pub const ICON_FOLDER: Rgba = Rgba::hex(0xd4a27f);
    pub const MODAL_BACKDROP: Rgba = Rgba(0, 0, 0, 0xa0);
    /// Window chrome: the title bar, the activity rail and the status bar.
    pub const CHROME_BG: Rgba = Rgba::hex(0x0e0e0e);
    /// Popups, toasts and dialogs: one step above the panels.
    pub const RAISED_BG: Rgba = Rgba::hex(0x1f1f1f);
    /// A hovered control in the chrome.
    pub const HOVER_BG: Rgba = Rgba::hex(0x232323);
    /// The search pill and inputs in the chrome.
    pub const FIELD_BG: Rgba = Rgba::hex(0x1a1a1a);
    /// Text on an accent-filled button.
    pub const ON_ACCENT: Rgba = Rgba::hex(0x1a0f0a);
    /// A key cap's fill.
    pub const KEYCAP_BG: Rgba = Rgba::hex(0x2a2a2a);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxStyle {
    pub fg: Rgba,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

const fn s(fg: Rgba) -> SyntaxStyle {
    SyntaxStyle { fg, bold: false, italic: false, underline: false }
}
const fn it(fg: Rgba) -> SyntaxStyle {
    SyntaxStyle { fg, bold: false, italic: true, underline: false }
}

/// Tree-sitter capture name → style. Dotted names fall back to their prefix (see `syntax_style`).
pub const SYNTAX: &[(&str, SyntaxStyle)] = {
    use claude::*;
    &[
        ("default", s(TEXT)),
        ("keyword", s(PURPLE)),
        ("keyword.return", it(PURPLE)),
        ("operator", s(Rgba::hex(0xa3a3a3))),
        ("string", s(Rgba::hex(0x8cc79a))),
        ("string.escape", s(TEAL)),
        ("string.special", s(TEAL)),
        ("character", s(Rgba::hex(0x8cc79a))),
        ("number", s(TEAL)),
        ("boolean", s(TEAL)),
        ("constant", s(TEAL)),
        ("constant.builtin", s(TEAL)),
        ("comment", it(Rgba::hex(0x6e6e6e))),
        ("function", s(PERIWINKLE)),
        ("function.method", s(PERIWINKLE)),
        ("function.builtin", s(Rgba::hex(0x9fb0f5))),
        ("constructor", s(Rgba::hex(0xe8c07d))),
        ("type", s(Rgba::hex(0xe8c07d))),
        ("type.builtin", s(Rgba::hex(0xe8c07d))),
        ("variable", s(TEXT)),
        ("variable.builtin", it(PURPLE)),
        ("variable.parameter", it(Rgba::hex(0xd4d4d4))),
        ("variable.member", s(Rgba::hex(0xc3cbe0))),
        ("property", s(Rgba::hex(0xc3cbe0))),
        ("attribute", s(Rgba::hex(0xe8c07d))),
        ("tag", s(ROSE)),
        ("punctuation", s(Rgba::hex(0xa3a3a3))),
        ("label", s(PERIWINKLE)),
        ("module", s(Rgba::hex(0xe8c07d))),
        ("markup.heading", SyntaxStyle { fg: CLAY, bold: true, italic: false, underline: false }),
        ("markup.strong", SyntaxStyle { fg: TEXT, bold: true, italic: false, underline: false }),
        ("markup.italic", it(TEXT)),
        ("markup.link", SyntaxStyle { fg: PERIWINKLE, bold: false, italic: false, underline: true }),
        ("markup.raw", s(Rgba::hex(0x8cc79a))),
        ("markup.list", s(TEAL)),
        ("markup.quote", it(Rgba::hex(0x6e6e6e))),
    ]
};

/// The style for a capture name, falling back along its dotted prefixes, then to "default".
pub fn syntax_style(capture: &str) -> SyntaxStyle {
    let mut name = capture;
    loop {
        if let Some((_, st)) = SYNTAX.iter().find(|(n, _)| *n == name) {
            return *st;
        }
        match name.rfind('.') {
            Some(i) => name = &name[..i],
            None => return SYNTAX[0].1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn falls_back_to_prefix() {
        assert_eq!(syntax_style("function.method.call"), syntax_style("function.method"));
        assert_eq!(syntax_style("string.special.url").fg, claude::TEAL);
        assert_eq!(syntax_style("nope"), SYNTAX[0].1);
    }
}
