//! Syntax highlighting with Tree-sitter, using copane's queries (nvim-treesitter style).
//!
//! The queries follow nvim's rules, not `tree-sitter-highlight`'s: a later pattern overrides an
//! earlier one, a narrower node draws over a wider one, `#set! priority` orders the rest, and
//! `#lua-match?` filters by a Lua pattern. So highlighting paints captures onto the text in that
//! order. Injections (a fenced code block, `<script>` in HTML, inline Markdown) are highlighted
//! with their own language, one level deep.
//!
//! [`Service`] runs it on a worker thread: the editor asks with the latest text and draws the
//! last result it has, so typing never waits on a parse.

mod lua;

use std::collections::HashMap;
use std::ops::Range;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use tree_sitter::{Language, Node, Parser, Query, QueryCursor, QueryPredicateArg, StreamingIterator, Tree};

/// A highlighted run of a line: byte offsets in the line, and the capture's name ("keyword"...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub capture: &'static str,
}

/// Per line, the runs that have a capture (gaps are default text).
pub type Lines = Vec<Vec<Span>>;

/// Files above this many bytes are not highlighted.
pub const MAX_BYTES: usize = 2_000_000;

struct Lang {
    first_wins: bool,
    language: Language,
    highlights: Query,
    injections: Option<Query>,
    /// Per pattern: its `#set! priority` (default 100).
    priority: Vec<u32>,
    /// Capture names, interned for the spans.
    names: Vec<&'static str>,
}

fn q(name: &str) -> (&'static str, Option<&'static str>) {
    macro_rules! hl {
        ($l:literal) => {
            include_str!(concat!("../queries/", $l, "/highlights.scm"))
        };
    }
    match name {
        "rust" => (hl!("rust"), None),
        "python" => (hl!("python"), None),
        "javascript" => (hl!("javascript"), None),
        "typescript" => (hl!("typescript"), None),
        "tsx" => (hl!("typescriptreact"), None),
        "go" => (hl!("go"), None),
        "c" => (hl!("c"), None),
        "cpp" => (concat!(include_str!("../queries/c/highlights.scm"), "\n", include_str!("../queries/cpp/highlights.scm")), None),
        "json" => (hl!("json"), None),
        "css" => (hl!("css"), None),
        "html" => (hl!("html"), Some(include_str!("../queries/html/injections.scm"))),
        "bash" => (hl!("bash"), None),
        "toml" => (hl!("toml"), None),
        "yaml" => (hl!("yaml"), None),
        "markdown" => (hl!("markdown"), Some(include_str!("../queries/markdown/injections.scm"))),
        "markdown_inline" => (hl!("markdown_inline"), None),
        // From the grammars' own repositories (copane gets these from nvim-treesitter).
        // The SCSS grammar extends CSS's; its query only adds SCSS's own (as nvim's `inherits: css`).
        "scss" => (concat!(include_str!("../queries/css/highlights.scm"), "\n", include_str!("../queries/scss/highlights.scm")), None),
        "zig" => (hl!("zig"), None),
        "sql" => (hl!("sql"), None),
        "dockerfile" => (hl!("dockerfile"), None),
        "nginx" => (hl!("nginx"), None),
        "vue" => (hl!("vue"), Some(include_str!("../queries/vue/injections.scm"))),
        "svelte" => (concat!(include_str!("../queries/html/highlights.scm"), "\n", include_str!("../queries/svelte/highlights.scm")), Some(include_str!("../queries/svelte/injections.scm"))),
        "astro" => (hl!("astro"), Some(include_str!("../queries/astro/injections.scm"))),
        _ => ("", None),
    }
}

/// The grammar's own query, when copane's doesn't fit this grammar version.
fn bundled(name: &str) -> &'static str {
    match name {
        "rust" => tree_sitter_rust::HIGHLIGHTS_QUERY,
        "python" => tree_sitter_python::HIGHLIGHTS_QUERY,
        "javascript" => tree_sitter_javascript::HIGHLIGHT_QUERY,
        "typescript" | "tsx" => tree_sitter_typescript::HIGHLIGHTS_QUERY,
        "go" => tree_sitter_go::HIGHLIGHTS_QUERY,
        "c" => tree_sitter_c::HIGHLIGHT_QUERY,
        "cpp" => tree_sitter_cpp::HIGHLIGHT_QUERY,
        "json" => tree_sitter_json::HIGHLIGHTS_QUERY,
        "css" => tree_sitter_css::HIGHLIGHTS_QUERY,
        "html" => tree_sitter_html::HIGHLIGHTS_QUERY,
        "bash" => tree_sitter_bash::HIGHLIGHT_QUERY,
        "toml" => tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
        "yaml" => tree_sitter_yaml::HIGHLIGHTS_QUERY,
        "markdown" => tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        "markdown_inline" => tree_sitter_md::HIGHLIGHT_QUERY_INLINE,
        "scss" => tree_sitter_scss::HIGHLIGHTS_QUERY,
        "zig" => tree_sitter_zig::HIGHLIGHTS_QUERY,
        "sql" => tree_sitter_sequel::HIGHLIGHTS_QUERY,
        "vue" => tree_sitter_vue_updated::HIGHLIGHTS_QUERY,
        "svelte" => tree_sitter_svelte_ng::HIGHLIGHTS_QUERY,
        "astro" => tree_sitter_astro_next::HIGHLIGHTS_QUERY,
        _ => "",
    }
}

fn language(name: &str) -> Option<Language> {
    Some(match name {
        "rust" => tree_sitter_rust::LANGUAGE.into(),
        "python" => tree_sitter_python::LANGUAGE.into(),
        "javascript" => tree_sitter_javascript::LANGUAGE.into(),
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "c" => tree_sitter_c::LANGUAGE.into(),
        "cpp" => tree_sitter_cpp::LANGUAGE.into(),
        "json" => tree_sitter_json::LANGUAGE.into(),
        "css" => tree_sitter_css::LANGUAGE.into(),
        "html" => tree_sitter_html::LANGUAGE.into(),
        "bash" => tree_sitter_bash::LANGUAGE.into(),
        "toml" => tree_sitter_toml_ng::LANGUAGE.into(),
        "yaml" => tree_sitter_yaml::LANGUAGE.into(),
        "markdown" => tree_sitter_md::LANGUAGE.into(),
        "markdown_inline" => tree_sitter_md::INLINE_LANGUAGE.into(),
        "scss" => tree_sitter_scss::language(),
        "zig" => tree_sitter_zig::LANGUAGE.into(),
        "sql" => tree_sitter_sequel::LANGUAGE.into(),
        "dockerfile" => tree_sitter_dockerfile_updated::language(),
        "nginx" => tree_sitter_nginx::LANGUAGE.into(),
        "vue" => tree_sitter_vue_updated::language(),
        "svelte" => tree_sitter_svelte_ng::LANGUAGE.into(),
        "astro" => tree_sitter_astro_next::LANGUAGE.into(),
        _ => return None,
    })
}

/// The language for a file name, by extension (or a few well-known names).
pub fn language_for(file_name: &str) -> Option<&'static str> {
    let lower = file_name.to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    Some(match ext {
        "rs" => "rust",
        "py" | "pyi" | "pyw" => "python",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "go" => "go",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "ino" => "cpp",
        "json" | "jsonc" | "json5" => "json",
        "css" => "css",
        "html" | "htm" | "xhtml" => "html",
        "sh" | "bash" | "zsh" => "bash",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" | "mdx" => "markdown",
        "scss" | "sass" => "scss",
        "zig" | "zon" => "zig",
        "sql" => "sql",
        "dockerfile" | "containerfile" => "dockerfile",
        "nginx" => "nginx",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        _ if lower.starts_with("dockerfile") || lower.starts_with("containerfile") => "dockerfile",
        _ => match lower.as_str() {
            ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" | ".zprofile" | ".envrc" => "bash",
            "nginx.conf" => "nginx",
            "cargo.lock" => "toml",
            _ => return None,
        },
    })
}

/// A fenced block's info string or an injection's language name → a language we have.
fn language_alias(name: &str) -> Option<&'static str> {
    let n = name.trim().to_ascii_lowercase();
    let n = n.split([' ', '{', ',']).next().unwrap_or("");
    Some(match n {
        "rust" | "rs" => "rust",
        "python" | "py" => "python",
        "javascript" | "js" | "jsx" | "mjs" => "javascript",
        "typescript" | "ts" => "typescript",
        "tsx" => "tsx",
        "go" | "golang" => "go",
        "c" | "h" => "c",
        "cpp" | "c++" | "cc" | "hpp" => "cpp",
        "json" | "jsonc" | "json5" => "json",
        "css" => "css",
        "html" => "html",
        "bash" | "sh" | "shell" | "zsh" | "console" => "bash",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "markdown" | "md" => "markdown",
        "markdown_inline" => "markdown_inline",
        "scss" | "sass" | "postcss" | "less" => "scss",
        "zig" => "zig",
        "sql" | "postgresql" | "mysql" | "sqlite" => "sql",
        "dockerfile" | "docker" => "dockerfile",
        "nginx" => "nginx",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        _ => return None,
    })
}

/// Queries from the grammar repos written for `tree-sitter-highlight` (the first matching pattern
/// wins); copane's other queries come from nvim-treesitter, where the last one does.
fn first_wins(name: &str) -> bool {
    if let Ok(v) = std::env::var("DUET_FIRST_WINS") {
        return v.split(',').any(|x| x == name);
    }
    FIRST_WINS.contains(&name)
}
const FIRST_WINS: &[&str] = &["go", "rust"];

fn intern(name: &str) -> &'static str {
    static NAMES: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut m = NAMES.get_or_init(Default::default).lock().unwrap();
    if let Some(s) = m.get(name) {
        return s;
    }
    let s: &'static str = Box::leak(name.to_string().into_boxed_str());
    m.insert(name.to_string(), s);
    s
}

fn load(name: &'static str) -> Option<Lang> {
    let language = language(name)?;
    let (hl, inj) = q(name);
    let highlights = match Query::new(&language, hl) {
        Ok(qy) => qy,
        Err(_) => Query::new(&language, bundled(name)).ok()?,
    };
    let injections = inj.and_then(|t| Query::new(&language, t).ok());
    let priority = (0..highlights.pattern_count())
        .map(|i| {
            highlights
                .property_settings(i)
                .iter()
                .find(|p| &*p.key == "priority")
                .and_then(|p| p.value.as_deref()?.parse().ok())
                .unwrap_or(100)
        })
        .collect();
    let names = highlights.capture_names().iter().map(|n| intern(n)).collect();
    Some(Lang { first_wins: first_wins(name), language, highlights, injections, priority, names })
}

fn get_lang(name: &'static str) -> Option<&'static Lang> {
    static LANGS: OnceLock<Mutex<HashMap<&'static str, Option<&'static Lang>>>> = OnceLock::new();
    let mut m = LANGS.get_or_init(Default::default).lock().unwrap();
    *m.entry(name).or_insert_with(|| load(name).map(|l| &*Box::leak(Box::new(l))))
}

/// Whether a match passes the predicates Tree-sitter leaves to us (`#lua-match?`, `#is-not?`).
fn general_ok(query: &Query, pattern: usize, captures: &[tree_sitter::QueryCapture], src: &[u8]) -> bool {
    for p in query.general_predicates(pattern) {
        let neg = p.operator.starts_with("not-");
        let op = p.operator.trim_start_matches("not-");
        let ok = match (op, p.args.as_ref()) {
            ("lua-match?", [QueryPredicateArg::Capture(ci), QueryPredicateArg::String(pat)]) => {
                let Some(re) = lua::regex(pat) else { continue };
                captures.iter().filter(|c| c.index == *ci).all(|c| re.is_match(&String::from_utf8_lossy(&src[c.node.byte_range()])))
            }
            ("contains?", [QueryPredicateArg::Capture(ci), rest @ ..]) => captures.iter().filter(|c| c.index == *ci).all(|c| {
                let t = String::from_utf8_lossy(&src[c.node.byte_range()]);
                rest.iter().any(|a| matches!(a, QueryPredicateArg::String(s) if t.contains(&**s)))
            }),
            ("has-ancestor?" | "has-parent?", [QueryPredicateArg::Capture(ci), rest @ ..]) => captures.iter().filter(|c| c.index == *ci).all(|c| {
                let kinds: Vec<&str> = rest.iter().filter_map(|a| if let QueryPredicateArg::String(s) = a { Some(&**s) } else { None }).collect();
                let mut n = c.node.parent();
                let mut ok = false;
                while let Some(x) = n {
                    if kinds.contains(&x.kind()) {
                        ok = true;
                        break;
                    }
                    if op == "has-parent?" {
                        break;
                    }
                    n = x.parent();
                }
                ok
            }),
            _ => continue, // unknown: don't filter
        };
        if ok == neg {
            return false;
        }
    }
    // `#is-not? local`: without scope tracking, nothing is a local.
    for p in query.property_predicates(pattern) {
        if p.1 && &*p.0.key == "local" {
            return false;
        }
    }
    true
}

struct Paint {
    range: Range<usize>,
    /// The query is written for "first pattern wins" (the grammar repos' own queries).
    first_wins: bool,
    priority: u32,
    pattern: usize,
    depth: u8,
    capture: &'static str,
}

/// Captures of `lang` over `tree`, plus those of injected languages (one level when `depth` is 0).
fn collect(lang: &Lang, tree: &Tree, src: &[u8], depth: u8, out: &mut Vec<Paint>) {
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&lang.highlights, tree.root_node(), src);
    while let Some(m) = matches.next() {
        if !general_ok(&lang.highlights, m.pattern_index, m.captures(), src) {
            continue;
        }
        for c in m.captures() {
            let name = lang.names[c.index as usize];
            // `@spell`, `@none`, `@conceal`… and private captures (`_foo`) only steer other captures.
            if name.starts_with('_') || matches!(name, "spell" | "nospell" | "none" | "conceal") {
                continue;
            }
            out.push(Paint { range: c.node.byte_range(), first_wins: lang.first_wins, priority: lang.priority[m.pattern_index], pattern: m.pattern_index, depth, capture: name });
        }
    }
    if depth > 0 {
        return;
    }
    let Some(inj) = &lang.injections else { return };
    let content_ix = inj.capture_index_for_name("injection.content");
    let lang_ix = inj.capture_index_for_name("injection.language");
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(inj, tree.root_node(), src);
    let mut jobs: Vec<(&'static str, Vec<Node>)> = vec![];
    while let Some(m) = matches.next() {
        let mut name: Option<&'static str> = None;
        for p in inj.property_settings(m.pattern_index) {
            if &*p.key == "injection.language" {
                name = p.value.as_deref().and_then(language_alias);
            }
        }
        if let Some(li) = lang_ix
            && let Some(c) = m.captures().iter().find(|c| c.index == li)
        {
            name = language_alias(&String::from_utf8_lossy(&src[c.node.byte_range()]));
        }
        // A fenced block names its language in the info string.
        for p in inj.general_predicates(m.pattern_index) {
            if let ("set-lang-from-info-string!", [QueryPredicateArg::Capture(ci)]) = (&*p.operator, p.args.as_ref())
                && let Some(c) = m.captures().iter().find(|c| c.index == *ci)
            {
                name = language_alias(&String::from_utf8_lossy(&src[c.node.byte_range()]));
            }
        }
        let nodes: Vec<Node> = m.captures().iter().filter(|c| Some(c.index) == content_ix).map(|c| c.node).collect();
        if let (Some(n), false) = (name, nodes.is_empty()) {
            match jobs.iter_mut().find(|(l, _)| *l == n && n == "markdown_inline") {
                // All inline parts of a document parse as one, like nvim's `injection.combined`.
                Some((_, v)) => v.extend(nodes),
                None => jobs.push((n, nodes)),
            }
        }
    }
    for (name, nodes) in jobs {
        let Some(sub) = get_lang(name) else { continue };
        let mut parser = Parser::new();
        if parser.set_language(&sub.language).is_err() {
            continue;
        }
        let ranges: Vec<tree_sitter::Range> = nodes.iter().map(|n| n.range()).collect();
        if parser.set_included_ranges(&ranges).is_err() {
            continue;
        }
        if let Some(t) = parser.parse(src, None) {
            collect(sub, &t, src, depth + 1, out);
        }
    }
}

/// Highlight a whole text. `None` for an unknown language or a text too big.
pub fn highlight(lang_name: &str, text: &str) -> Option<Lines> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let name = language_for(&format!("x.{lang_name}")).or_else(|| language_alias(lang_name))?;
    let lang = get_lang(name)?;
    let mut parser = Parser::new();
    parser.set_language(&lang.language).ok()?;
    let tree = parser.parse(text, None)?;
    let src = text.as_bytes();
    let mut paints = vec![];
    collect(lang, &tree, src, 0, &mut paints);
    // nvim's order: priority, then wider under narrower, then injected over host, then later
    // patterns over earlier ones. Painting in that order lets the last one win.
    paints.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then(b.range.len().cmp(&a.range.len()))
            .then(a.depth.cmp(&b.depth))
            .then(if a.first_wins && b.first_wins { b.pattern.cmp(&a.pattern) } else { a.pattern.cmp(&b.pattern) })
    });
    let mut owner: Vec<Option<&'static str>> = vec![None; src.len()];
    for p in &paints {
        for o in &mut owner[p.range.start.min(src.len())..p.range.end.min(src.len())] {
            *o = Some(p.capture);
        }
    }
    let mut lines: Lines = vec![];
    let mut line_start = 0usize;
    for line in text.split('\n') {
        let end = line_start + line.len();
        let mut spans: Vec<Span> = vec![];
        let mut i = line_start;
        while i < end {
            let cap = owner[i];
            let mut j = i + 1;
            while j < end && owner[j] == cap {
                j += 1;
            }
            if let Some(c) = cap {
                spans.push(Span { start: (i - line_start) as u32, end: (j - line_start) as u32, capture: c });
            }
            i = j;
        }
        lines.push(spans);
        line_start = end + 1;
    }
    Some(lines)
}

/// The highlights of one text version.
pub struct Result {
    pub key: u64,
    pub version: u64,
    pub lines: Arc<Lines>,
}

/// Highlighting on a worker thread. `request` with the latest text; `take` the results.
pub struct Service {
    tx: Sender<(u64, u64, &'static str, String)>,
    rx: Receiver<Result>,
}

impl Service {
    /// `on_done` runs on the worker after each result (to wake the UI).
    pub fn new(on_done: impl Fn() + Send + 'static) -> Self {
        let (tx, req_rx) = channel::<(u64, u64, &'static str, String)>();
        let (res_tx, rx) = channel();
        std::thread::Builder::new()
            .name("duet-syntax".into())
            .spawn(move || {
                while let Ok(first) = req_rx.recv() {
                    // Only the newest request per buffer matters.
                    let mut latest: Vec<(u64, u64, &'static str, String)> = vec![first];
                    while let Ok(r) = req_rx.try_recv() {
                        latest.retain(|x| x.0 != r.0);
                        latest.push(r);
                    }
                    for (key, version, lang, text) in latest {
                        let lines = highlight(lang, &text).unwrap_or_default();
                        if res_tx.send(Result { key, version, lines: Arc::new(lines) }).is_err() {
                            return;
                        }
                        on_done();
                    }
                }
            })
            .expect("spawn the syntax thread");
        Self { tx, rx }
    }

    pub fn request(&self, key: u64, version: u64, lang: &'static str, text: String) {
        let _ = self.tx.send((key, version, lang, text));
    }

    pub fn take(&self) -> Vec<Result> {
        self.rx.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: &[&str] = &["rust", "python", "javascript", "typescript", "tsx", "go", "c", "cpp", "json", "css", "html", "bash", "toml", "yaml", "markdown", "markdown_inline", "scss", "zig", "sql", "dockerfile", "nginx", "vue", "svelte", "astro"];

    #[test]
    fn copane_queries_compile() {
        let mut fallbacks = vec![];
        for name in ALL {
            let language = language(name).unwrap();
            if let Err(e) = Query::new(&language, q(name).0) {
                fallbacks.push(format!("{name}: {e}"));
            }
            assert!(get_lang(name).is_some(), "{name} has no working query");
        }
        // Report which ones use the grammar's own query instead.
        eprintln!("fallbacks: {fallbacks:#?}");
    }

    fn cap_at(lines: &Lines, line: usize, text: &str, needle: &str) -> Option<&'static str> {
        let col = text.split('\n').nth(line).unwrap().find(needle).unwrap() as u32;
        lines[line].iter().find(|s| s.start <= col && col < s.end).map(|s| s.capture)
    }

    #[test]
    fn rust_and_typescript() {
        let src = "fn main() {\n    let s = \"hi\"; // note\n    Foo::new(42)\n}";
        let l = highlight("rs", src).unwrap();
        assert!(cap_at(&l, 0, src, "fn").unwrap().starts_with("keyword"));
        assert_eq!(cap_at(&l, 0, src, "main"), Some("function"));
        assert_eq!(cap_at(&l, 1, src, "\"hi\""), Some("string"));
        assert_eq!(cap_at(&l, 1, src, "// note"), Some("comment"));
        assert_eq!(cap_at(&l, 2, src, "42"), Some("constant.builtin"));
        let src = "const X_MAX = 1\nexport function f(a: number): string { return `${a}` }";
        let l = highlight("ts", src).unwrap();
        assert_eq!(cap_at(&l, 0, src, "X_MAX"), Some("constant"));
        assert_eq!(cap_at(&l, 1, src, "number"), Some("type.builtin"));
        assert_eq!(cap_at(&l, 1, src, "return"), Some("keyword.return"));
    }

    /// `DUET_FIRST_WINS=go cargo test -p duet-syntax probe -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe() {
        let samples = [
            ("go", "package main\nimport \"fmt\"\ntype T struct{ X int }\nfunc (t *T) M(a int) error { fmt.Println(t.X, a); return nil }"),
            ("python", "import os\nclass Foo(Base):\n    def bar(self, x: int) -> str:\n        MAX = 3\n        return os.path.join(self.y, Foo(x))"),
            ("c", "#include <stdio.h>\ntypedef struct { int x; } P;\nint main(void) { P p; p.x = MAX; printf(\"%d\", p.x); return 0; }"),
            ("cpp", "class A : public B { public: void f() const { std::cout << this->x; } };"),
            ("rust", "use std::fmt;\nstruct S { f: u8 }\nimpl S { fn m(&self) -> Option<u8> { let v = Some(self.f); println!(\"{}\", MAX); v } }"),
            ("bash", "#!/bin/sh\nfor f in *.txt; do echo \"$f\" | grep -q x && export A=1; done"),
            ("toml", "[package]\nname = \"x\"\nversion = 1\n[dependencies.a]\nfeatures = [\"b\"]"),
            ("yaml", "on:\n  push:\n    branches: [main]\nenv:\n  A: true # c"),
            ("css", ".a > #b:hover { color: #fff; margin: 0 4px; }"),
            ("html", "<div class=\"a\"><script>let x = 1</script></div>"),
            ("json", "{ \"a\": [1, true, null, \"s\"] }"),
        ];
        for (lang, src) in samples {
            let l = highlight(lang, src).unwrap();
            println!("== {lang}");
            for (i, line) in src.split('\n').enumerate() {
                let parts: Vec<String> = l[i].iter().map(|s| format!("{}={}", &line[s.start as usize..s.end as usize], s.capture)).collect();
                println!("  {}", parts.join("  "));
            }
        }
    }

    #[test]
    fn extra_grammars() {
        for (file, src, needle) in [
            ("a.scss", "$c: red;\n.a { color: $c; }", "color"),
            ("a.zig", "const std = @import(\"std\");\npub fn main() void {}", "fn"),
            ("a.sql", "SELECT id FROM users WHERE id = 1;", "SELECT"),
            ("Dockerfile", "FROM rust:1\nRUN cargo build", "FROM"),
            ("nginx.conf", "server {\n  listen 80;\n}", "listen"),
            ("a.vue", "<template><div/></template>\n<script>let x = 1</script>", "let"),
            ("a.svelte", "<script>let x = 1</script>\n<p>{x}</p>", "let"),
            ("a.astro", "---\nconst x = 1\n---\n<p>{x}</p>", "p"),
        ] {
            let lang = language_for(file).unwrap_or_else(|| panic!("{file}: no language"));
            let l = highlight(lang, src).unwrap_or_else(|| panic!("{file}: no highlight"));
            let line = src.split('\n').position(|t| t.contains(needle)).unwrap();
            assert!(cap_at(&l, line, src, needle).is_some(), "{file}: {needle} not highlighted: {:?}", l[line]);
        }
    }

    #[test]
    fn markdown_injections() {
        let src = "# Title\n\nSome *em* text\n\n```rust\nlet x = 1;\n```\n";
        let l = highlight("md", src).unwrap();
        assert!(cap_at(&l, 0, src, "Title").unwrap().starts_with("markup.heading"));
        assert_eq!(cap_at(&l, 5, src, "let"), Some("keyword"));
        assert!(cap_at(&l, 2, src, "em").is_some_and(|c| c.starts_with("markup.italic")));
    }
}
