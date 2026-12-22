//! egui key events → key strings ("ctrl+shift+p", "cmd+k", "alt+`").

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

/// Take egui's keyboard focus off buttons, tabs and the like (text fields keep it). The panes
/// route their own keys, but egui sees them too: Tab or an arrow typed in the terminal would move
/// its focus to a project tab, and the next Enter or Space would click it.
/// Call it before the frame's widgets are drawn.
pub fn drop_widget_focus(ctx: &egui::Context) {
    if ctx.text_edit_focused() {
        return;
    }
    ctx.memory_mut(|m| {
        m.stop_text_input();
        m.move_focus(egui::FocusDirection::None);
    });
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

    /// Type `keys`, one a frame (or all in one), over two click targets and a text field.
    /// Returns whether a target was clicked, and whether the field still has focus.
    fn type_over_tabs(keys: &[Key], together: bool, guard: bool, in_field: bool) -> (bool, bool) {
        let ctx = egui::Context::default();
        let (mut clicked, mut field) = (false, false);
        let mut text = String::new();
        let mut frames: Vec<Vec<Key>> = vec![vec![], vec![]];
        if together {
            frames.push(keys.to_vec());
        } else {
            frames.extend(keys.iter().map(|k| vec![*k]));
        }
        for (n, keys) in frames.into_iter().enumerate() {
            let events = keys.into_iter().map(|key| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }).collect();
            let mut full = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
                if guard {
                    drop_widget_focus(ui.ctx());
                }
                for i in 0..2 {
                    let r = egui::Rect::from_min_size(egui::pos2(i as f32 * 50.0, 0.0), egui::vec2(40.0, 20.0));
                    clicked |= ui.interact(r, egui::Id::unique(("tab", i)), egui::Sense::click()).clicked();
                }
                let r = ui.add(egui::TextEdit::singleline(&mut text));
                if in_field && n == 0 {
                    r.request_focus();
                }
                field = r.has_focus();
            });
            full.textures_delta.clear();
        }
        (clicked, field)
    }

    #[test]
    fn enter_in_a_pane_never_clicks_a_tab() {
        // What egui does by itself: Tab focuses a target, Enter clicks it.
        assert!(type_over_tabs(&[Key::Tab, Key::Enter], false, false, false).0);
        for keys in [&[Key::Tab, Key::Enter][..], &[Key::Tab, Key::Tab, Key::Space], &[Key::Tab, Key::ArrowRight, Key::Enter]] {
            for together in [false, true] {
                assert!(!type_over_tabs(keys, together, true, false).0, "{keys:?} together: {together}");
            }
        }
    }

    #[test]
    fn a_text_field_keeps_its_focus() {
        assert_eq!(type_over_tabs(&[Key::A, Key::ArrowLeft], false, true, true), (false, true));
    }
}
