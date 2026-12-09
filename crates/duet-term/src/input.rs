//! Keys → the bytes an xterm sends, so CLIs (Claude Code, shells, vim) read them as usual.

use alacritty_terminal::term::TermMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKey {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    /// xterm's modifier parameter: 1 + shift + 2·alt + 4·ctrl.
    fn param(self) -> u8 {
        1 + self.shift as u8 + 2 * self.alt as u8 + 4 * self.ctrl as u8
    }
    fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }
}

/// The bytes for a key, or `None` when it is a plain character better sent as typed text.
pub fn encode(key: TermKey, m: Mods, mode: TermMode) -> Option<Vec<u8>> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    let esc = |s: &str| -> Vec<u8> {
        let mut v = Vec::with_capacity(s.len() + 1);
        if m.alt {
            v.push(0x1b);
        }
        v.extend_from_slice(s.as_bytes());
        v
    };
    // CSI with a modifier: "\x1b[1;5A"; without: "\x1b[A" (or SS3 "\x1bOA" in app-cursor mode).
    let cursor = |c: char| -> Vec<u8> {
        if m.any() {
            format!("\x1b[1;{}{c}", m.param()).into_bytes()
        } else if app_cursor {
            format!("\x1bO{c}").into_bytes()
        } else {
            format!("\x1b[{c}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if m.any() { format!("\x1b[{n};{}~", m.param()).into_bytes() } else { format!("\x1b[{n}~").into_bytes() }
    };
    Some(match key {
        TermKey::Enter => {
            // Shift+Enter: a new line in Claude Code and similar CLIs (as Option+Enter).
            if m.shift { b"\x1b\r".to_vec() } else { esc("\r") }
        }
        TermKey::Backspace => {
            if m.ctrl {
                esc("\x08")
            } else {
                esc("\x7f")
            }
        }
        TermKey::Tab => {
            if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                esc("\t")
            }
        }
        TermKey::Escape => esc("\x1b"),
        TermKey::Up => cursor('A'),
        TermKey::Down => cursor('B'),
        TermKey::Right => cursor('C'),
        TermKey::Left => cursor('D'),
        TermKey::Home => cursor('H'),
        TermKey::End => cursor('F'),
        TermKey::Insert => tilde(2),
        TermKey::Delete => tilde(3),
        TermKey::PageUp => tilde(5),
        TermKey::PageDown => tilde(6),
        TermKey::F(n) => match n {
            1..=4 => {
                let c = b"PQRS"[n as usize - 1] as char;
                if m.any() { format!("\x1b[1;{}{c}", m.param()).into_bytes() } else { format!("\x1bO{c}").into_bytes() }
            }
            5 => tilde(15),
            6 => tilde(17),
            7 => tilde(18),
            8 => tilde(19),
            9 => tilde(20),
            10 => tilde(21),
            11 => tilde(23),
            12 => tilde(24),
            _ => return None,
        },
        TermKey::Char(c) => {
            if m.ctrl {
                let b = match c.to_ascii_lowercase() {
                    c @ 'a'..='z' => c as u8 - b'a' + 1,
                    '@' | ' ' | '2' => 0,
                    '[' | '3' => 0x1b,
                    '\\' | '4' => 0x1c,
                    ']' | '5' => 0x1d,
                    '^' | '6' => 0x1e,
                    '_' | '/' | '-' | '7' => 0x1f,
                    '8' | '?' => 0x7f,
                    _ => return None,
                };
                let mut v = vec![];
                if m.alt {
                    v.push(0x1b);
                }
                v.push(b);
                v
            } else if m.alt {
                // Option / Alt as Meta: ESC + the key.
                let mut v = vec![0x1b];
                let c = if m.shift { c.to_ascii_uppercase() } else { c };
                let mut buf = [0u8; 4];
                v.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                v
            } else {
                return None;
            }
        }
    })
}

/// Mouse wheel in a full-screen program without mouse reporting: arrow keys (xterm's alternate
/// scroll), three per notch.
pub fn wheel_as_arrows(lines: i32, mode: TermMode) -> Vec<u8> {
    let key = if lines < 0 { TermKey::Down } else { TermKey::Up };
    let one = encode(key, Mods::default(), mode).unwrap_or_default();
    one.repeat(lines.unsigned_abs() as usize)
}

/// SGR mouse report for a wheel notch at a cell (when the program enabled mouse reporting).
pub fn sgr_wheel(up: bool, col: usize, row: usize) -> Vec<u8> {
    format!("\x1b[<{};{};{}M", if up { 64 } else { 65 }, col + 1, row + 1).into_bytes()
}

/// SGR mouse report of a left click (press, then release) at a cell.
pub fn sgr_click(col: usize, row: usize) -> Vec<u8> {
    format!("\x1b[<0;{c};{r}M\x1b[<0;{c};{r}m", c = col + 1, r = row + 1).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    const N: TermMode = TermMode::empty();

    #[test]
    fn click_report() {
        assert_eq!(sgr_click(0, 4), b"\x1b[<0;1;5M\x1b[<0;1;5m");
    }

    #[test]
    fn keys() {
        assert_eq!(encode(TermKey::Up, Mods::default(), N).unwrap(), b"\x1b[A");
        assert_eq!(encode(TermKey::Up, Mods::default(), TermMode::APP_CURSOR).unwrap(), b"\x1bOA");
        assert_eq!(encode(TermKey::Left, Mods { ctrl: true, ..Default::default() }, N).unwrap(), b"\x1b[1;5D");
        assert_eq!(encode(TermKey::Char('c'), Mods { ctrl: true, ..Default::default() }, N).unwrap(), b"\x03");
        assert_eq!(encode(TermKey::Char('p'), Mods { alt: true, ..Default::default() }, N).unwrap(), b"\x1bp");
        assert_eq!(encode(TermKey::Char('a'), Mods::default(), N), None);
        assert_eq!(encode(TermKey::Enter, Mods { shift: true, ..Default::default() }, N).unwrap(), b"\x1b\r");
        assert_eq!(encode(TermKey::Tab, Mods { shift: true, ..Default::default() }, N).unwrap(), b"\x1b[Z");
        assert_eq!(encode(TermKey::Delete, Mods::default(), N).unwrap(), b"\x1b[3~");
        assert_eq!(encode(TermKey::F(5), Mods::default(), N).unwrap(), b"\x1b[15~");
    }
}
