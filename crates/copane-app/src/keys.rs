//! egui key events → copane key strings ("ctrl+shift+p", "cmd+k", "alt+`").

use egui::{Key, Modifiers};

pub fn key_name(key: Key) -> String {
    let n = key.name();
    match n {
        "Slash" => "/".into(),
        "Backslash" => "\\".into(),
        "Minus" => "-".into(),
        "Plus" => "+".into(),
        "Equals" => "=".into(),
        "Period" => ".".into(),
        "Comma" => ",".into(),
        "Semicolon" => ";".into(),
        "Colon" => ":".into(),
        "Quote" => "'".into(),
        "OpenBracket" => "[".into(),
        "CloseBracket" => "]".into(),
        "Backtick" => "`".into(),
        "Pipe" => "|".into(),
        "Questionmark" => "?".into(),
        "Exclamationmark" => "!".into(),
        "OpenCurlyBracket" => "{".into(),
        "CloseCurlyBracket" => "}".into(),
        _ => n.to_lowercase(),
    }
}

/// "ctrl+alt+shift+cmd+name", the order `normalize_binding` writes.
pub fn key_string(key: Key, m: Modifiers) -> String {
    let mut s = String::new();
    if m.ctrl {
        s.push_str("ctrl+");
    }
    if m.alt {
        s.push_str("alt+");
    }
    if m.shift {
        s.push_str("shift+");
    }
    if m.mac_cmd {
        s.push_str("cmd+");
    }
    s.push_str(&key_name(key));
    s
}

/// Mac: Cmd; elsewhere: Ctrl (egui's `command`).
pub fn word_mod(m: Modifiers) -> bool {
    if cfg!(target_os = "macos") { m.alt } else { m.ctrl }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strings() {
        assert_eq!(key_string(Key::P, Modifiers { ctrl: true, shift: true, ..Default::default() }), "ctrl+shift+p");
        assert_eq!(key_string(Key::Backtick, Modifiers { alt: true, ..Default::default() }), "alt+`");
        assert_eq!(key_string(Key::ArrowLeft, Modifiers { mac_cmd: true, ..Default::default() }), "cmd+left");
        assert_eq!(key_string(Key::PageDown, Modifiers::NONE), "pagedown");
        assert_eq!(key_string(Key::F12, Modifiers::NONE), "f12");
    }
}
