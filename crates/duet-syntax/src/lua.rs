//! Lua patterns (as in `#lua-match?`) translated to regexes, cached.

use regex::Regex;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

fn class(c: char) -> Option<&'static str> {
    Some(match c {
        'a' => "[A-Za-z]",
        'A' => "[^A-Za-z]",
        'd' => "[0-9]",
        'D' => "[^0-9]",
        'l' => "[a-z]",
        'L' => "[^a-z]",
        'u' => "[A-Z]",
        'U' => "[^A-Z]",
        's' => r"\s",
        'S' => r"\S",
        'w' => "[A-Za-z0-9]",
        'W' => "[^A-Za-z0-9]",
        'x' => "[0-9A-Fa-f]",
        'X' => "[^0-9A-Fa-f]",
        'p' => r"[!-/:-@\[-`{-~]",
        'P' => r"[^!-/:-@\[-`{-~]",
        'c' => r"[\x00-\x1f]",
        _ => return None,
    })
}

/// Inside `[...]`, a class like `%d` is its body without the brackets.
fn in_set(c: char) -> Option<String> {
    let cls = class(c)?;
    if cls.starts_with("[^") {
        return None;
    }
    Some(cls.trim_start_matches('[').trim_end_matches(']').to_string())
}

pub fn translate(pat: &str) -> String {
    let mut out = String::new();
    let mut chars = pat.chars().peekable();
    let mut in_bracket = false;
    while let Some(c) = chars.next() {
        match c {
            '%' => {
                let Some(n) = chars.next() else { break };
                if in_bracket {
                    match in_set(n) {
                        Some(s) => out.push_str(&s),
                        None => out.push_str(&regex::escape(&n.to_string())),
                    }
                } else {
                    match class(n) {
                        Some(s) => out.push_str(s),
                        None => out.push_str(&regex::escape(&n.to_string())),
                    }
                }
            }
            '[' if !in_bracket => {
                in_bracket = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    out.push('^');
                    chars.next();
                }
            }
            ']' if in_bracket => {
                in_bracket = false;
                out.push(']');
            }
            '-' if !in_bracket => out.push_str("*?"),
            '\\' | '{' | '}' | '|' => {
                out.push('\\');
                out.push(c);
            }
            '[' | '&' | '~' if in_bracket => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

pub fn regex(pat: &str) -> Option<Regex> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<Regex>>>> = OnceLock::new();
    let mut m = CACHE.get_or_init(Default::default).lock().unwrap();
    m.entry(pat.to_string()).or_insert_with(|| Regex::new(&translate(pat)).ok()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        assert!(regex("^[A-Z]").unwrap().is_match("Foo"));
        let constant = regex("^_*[A-Z][A-Z%d_]*$").unwrap();
        assert!(constant.is_match("X_MAX2") && !constant.is_match("Xy"));
        assert!(regex("^%s*$").unwrap().is_match("  "));
        assert_eq!(translate("a.-b"), "a.*?b");
    }
}
