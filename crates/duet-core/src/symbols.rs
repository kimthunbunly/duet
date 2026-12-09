//! Document symbols found by pattern when no language server is available (any language, test
//! blocks too). Ported from copane `files/symbols.ts` (`scanSymbols`, `KIND_TAG`).

use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// LSP SymbolKind numbers used here.
pub mod kind {
    pub const MODULE: u32 = 2;
    pub const CLASS: u32 = 5;
    pub const METHOD: u32 = 6;
    pub const PROPERTY: u32 = 7;
    pub const FIELD: u32 = 8;
    pub const CONSTRUCTOR: u32 = 9;
    pub const ENUM: u32 = 10;
    pub const INTERFACE: u32 = 11;
    pub const FUNCTION: u32 = 12;
    pub const VARIABLE: u32 = 13;
    pub const CONSTANT: u32 = 14;
    pub const ENUM_MEMBER: u32 = 22;
    pub const STRUCT: u32 = 23;
    pub const TYPE_PARAMETER: u32 = 26;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    /// LSP SymbolKind.
    pub kind: u32,
    pub path: PathBuf,
    /// 0-based.
    pub line: usize,
    /// 0-based, in chars.
    pub column: usize,
    /// The enclosing symbol; the pattern scan never knows one (copane gives "").
    pub container: Option<String>,
}

/// LSP SymbolKind → short tag for lists (copane `KIND_TAG`).
pub fn kind_tag(kind: u32) -> Option<&'static str> {
    Some(match kind {
        2 => "mod",
        5 => "class",
        6 => "method",
        7 => "prop",
        8 => "field",
        9 => "ctor",
        10 => "enum",
        11 => "iface",
        12 => "fn",
        13 => "var",
        14 => "const",
        22 => "member",
        23 => "struct",
        26 => "type",
        _ => return None,
    })
}

// JS `\w` is ASCII-only, so identifiers use explicit classes.
static DECL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(?:export\s+)?(?:default\s+)?(?:declare\s+)?(?:abstract\s+)?(?:async\s+)?(function\*?|class|interface|type|enum|const|let|var|def|fn|func|struct|impl|trait|pub\s+fn|pub\s+struct)\s+([A-Za-z_$][A-Za-z0-9_$]*)",
    )
    .unwrap()
});
static METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s+(?:public\s+|private\s+|protected\s+|static\s+|async\s+|override\s+|get\s+|set\s+)*([A-Za-z_$][A-Za-z0-9_$]*)\s*\([^;]*\)\s*(?::[^=;{]+)?\{\s*$",
    )
    .unwrap()
});
// copane: /^\s*(describe|it|test)(?:\.\w+)?\(\s*(['"`])(.+?)\2/ — no backreferences here, so one
// branch per quote; `.` in JS stops at line terminators.
static TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        "^\\s*(describe|it|test)(?:\\.[A-Za-z0-9_]+)?\\(\\s*(?:'([^\\r\\n\\u{2028}\\u{2029}]+?)'|\"([^\\r\\n\\u{2028}\\u{2029}]+?)\"|`([^\\r\\n\\u{2028}\\u{2029}]+?)`)",
    )
    .unwrap()
});
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

const NOT_METHODS: [&str; 7] = ["if", "for", "while", "switch", "catch", "function", "return"];

fn decl_kind(keyword: &str) -> u32 {
    match SPACES.replace_all(keyword, " ").as_ref() {
        "function" | "function*" | "def" | "fn" | "pub fn" | "func" => kind::FUNCTION,
        "class" | "impl" => kind::CLASS,
        "interface" | "trait" => kind::INTERFACE,
        "type" => kind::TYPE_PARAMETER,
        "enum" => kind::ENUM,
        "const" => kind::CONSTANT,
        "let" | "var" => kind::VARIABLE,
        "struct" | "pub struct" => kind::STRUCT,
        _ => kind::FUNCTION,
    }
}

/// Char column of the first occurrence of `needle` in `line` (copane uses `line.indexOf(name)`,
/// which may be earlier than the match itself).
fn column_of(line: &str, needle: &str) -> usize {
    line.find(needle).map_or(0, |b| line[..b].chars().count())
}

/// Symbols found by pattern: declarations, then test blocks, then methods, one per line at most.
pub fn scan_symbols(path: &Path, text: &str) -> Vec<Symbol> {
    let mut out = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let sym = |name: String, kind: u32, column: usize| Symbol {
            name,
            kind,
            path: path.to_path_buf(),
            line: i,
            column,
            container: None,
        };
        if let Some(d) = DECL.captures(line) {
            let name = &d[2];
            out.push(sym(name.to_string(), decl_kind(&d[1]), column_of(line, name)));
            continue;
        }
        if let Some(t) = TEST.captures(line) {
            let word = &t[1];
            let title = t.get(2).or(t.get(3)).or(t.get(4)).map_or("", |m| m.as_str());
            out.push(sym(format!("{word} {title}"), kind::FUNCTION, column_of(line, word)));
            continue;
        }
        if let Some(m) = METHOD.captures(line) {
            let name = &m[1];
            if !NOT_METHODS.contains(&name) {
                out.push(sym(name.to_string(), kind::METHOD, column_of(line, name)));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_declarations_methods_and_test_blocks() {
        let text = [
            "export async function load(a) {",
            "class Cart {",
            "  total(items: Item[]): number {",
            "    if (x) {",
            "  }",
            "}",
            "export const API = 1",
            "describe('ReactDOM', () => {",
            "  it(\"renders\", () => {})",
            "def py_func(x):",
            "pub fn rust_fn() {",
        ]
        .join("\n");
        let got: Vec<String> =
            scan_symbols(Path::new("/f"), &text).iter().map(|s| format!("{}:{}", s.line, s.name)).collect();
        assert_eq!(
            got,
            ["0:load", "1:Cart", "2:total", "6:API", "7:describe ReactDOM", "8:it renders", "9:py_func", "10:rust_fn"]
        );
    }

    #[test]
    fn kinds_columns_and_quotes() {
        let text = "pub   struct Point {\n  static async get(): T {\n  test.only(`a \"b\"`, x)\nconst c = 1\ntrait T\n  it('', x)";
        let s = scan_symbols(Path::new("/f.rs"), text);
        let got: Vec<(&str, u32, usize, usize)> =
            s.iter().map(|s| (s.name.as_str(), s.kind, s.line, s.column)).collect();
        assert_eq!(
            got,
            [
                ("Point", kind::STRUCT, 0, 13),
                ("get", kind::METHOD, 1, 15),
                ("test a \"b\"", kind::FUNCTION, 2, 2),
                // indexOf finds the "c" of "const" first, as in copane.
                ("c", kind::CONSTANT, 3, 0),
                ("T", kind::INTERFACE, 4, 6),
            ]
        );
        assert!(s.iter().all(|s| s.container.is_none() && s.path == Path::new("/f.rs")));
        assert_eq!(kind_tag(kind::STRUCT), Some("struct"));
        assert_eq!(kind_tag(1), None);
    }
}
