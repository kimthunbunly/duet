//! What the manager hands to the UI: LSP answers parsed into plain Rust structs.

use crate::edits::{FileEdits, TextEdit, workspace_edit_files};
use crate::uri::uri_to_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// A position in a document: line and UTF-16 column (see [`crate::positions`]).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

impl Position {
    pub fn new(line: u32, character: u32) -> Self {
        Self { line, character }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

impl Range {
    pub fn new(start: Position, end: Position) -> Self {
        Self { start, end }
    }
    pub fn point(p: Position) -> Self {
        Self { start: p, end: p }
    }
    /// `p` is inside, edges included.
    pub fn contains(&self, p: Position) -> bool {
        self.start <= p && p <= self.end
    }
    /// The ranges touch (a cursor at the edge of a diagnostic counts).
    pub fn touches(&self, other: &Range) -> bool {
        self.start <= other.end && other.start <= self.end
    }
}

/// Identifies one request; the answer comes back in [`crate::LspEvent::Response`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error = 1,
    Warning = 2,
    Information = 3,
    Hint = 4,
}

impl Severity {
    /// LSP's number; a missing or unknown one is an error (as in copane).
    pub fn from_lsp(n: Option<u64>) -> Self {
        match n {
            Some(2) => Self::Warning,
            Some(3) => Self::Information,
            Some(4) => Self::Hint,
            _ => Self::Error,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Information => "info",
            Self::Hint => "hint",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub range: Range,
    pub severity: Severity,
    pub message: String,
    pub source: Option<String>,
    pub code: Option<String>,
    /// The diagnostic as the server sent it (sent back with code action requests).
    pub raw: Value,
}

impl Diagnostic {
    /// `error: message (source code)`, as copane's `describeDiagnostic`.
    pub fn describe(&self) -> String {
        let mut s = format!("{}: {}", self.severity.name(), self.message);
        if let Some(code) = &self.code {
            match &self.source {
                Some(src) if !src.is_empty() => s.push_str(&format!(" ({src} {code})")),
                _ => s.push_str(&format!(" ({code})")),
            }
        }
        s
    }
}

/// A completion item; snippets are not asked for, so the texts are plain.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompletionItem {
    pub label: String,
    /// LSP CompletionItemKind.
    pub kind: Option<u32>,
    pub detail: Option<String>,
    /// `labelDetails.detail` (e.g. a signature) and `.description` (e.g. the module).
    pub label_detail: Option<String>,
    pub label_description: Option<String>,
    pub documentation: Option<String>,
    pub sort_text: Option<String>,
    pub filter_text: Option<String>,
    pub insert_text: Option<String>,
    pub text_edit: Option<CompletionEdit>,
    pub additional_edits: Vec<TextEdit>,
}

impl CompletionItem {
    /// The text the item inserts.
    pub fn text(&self) -> &str {
        self.text_edit
            .as_ref()
            .map(|e| e.new_text.as_str())
            .or(self.insert_text.as_deref())
            .unwrap_or(&self.label)
    }
    /// The text completion filters on.
    pub fn filter(&self) -> &str {
        self.filter_text.as_deref().unwrap_or(&self.label)
    }
    pub fn sort_key(&self) -> &str {
        self.sort_text.as_deref().unwrap_or(&self.label)
    }
}

/// A completion's own edit: `insert` replaces up to the cursor, `replace` the whole word
/// (the same range when the server sent a plain TextEdit).
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionEdit {
    pub insert: Range,
    pub replace: Range,
    pub new_text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CompletionList {
    /// More typing should ask again rather than filter this list.
    pub is_incomplete: bool,
    pub items: Vec<CompletionItem>,
}

/// The call signature around the cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct SignatureInfo {
    pub label: String,
    /// The active parameter within `label`, in chars (start, end).
    pub active: Option<(usize, usize)>,
    pub doc: Option<String>,
    /// How many signatures (overloads) there are.
    pub count: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub path: PathBuf,
    pub range: Range,
}

/// A server command (run with [`crate::LspManager::execute_command`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LspCommand {
    pub title: String,
    pub command: String,
    pub arguments: Option<Value>,
}

/// A code action (or a bare Command, which then has `command` and no `edit`).
#[derive(Debug, Clone, PartialEq)]
pub struct CodeAction {
    pub title: String,
    pub kind: Option<String>,
    pub is_preferred: bool,
    pub edit: Option<FileEdits>,
    pub command: Option<LspCommand>,
    /// As the server sent it (for `codeAction/resolve`).
    pub raw: Value,
}

impl CodeAction {
    /// Menu order: preferred, quick fixes, refactors, the rest (copane's `kindOrder`).
    pub fn order(&self) -> u8 {
        let kind = self.kind.as_deref().unwrap_or("");
        if self.is_preferred {
            0
        } else if kind.starts_with("quickfix") {
            1
        } else if kind.starts_with("refactor") {
            2
        } else {
            3
        }
    }
    /// The hint shown beside it in a menu: ★ or the kind's first part.
    pub fn hint(&self) -> &str {
        if self.is_preferred {
            return "★";
        }
        self.kind
            .as_deref()
            .and_then(|k| k.split('.').next())
            .unwrap_or("")
    }
}

/// Sort code actions for the menu (stable).
pub fn sort_code_actions(actions: &mut [CodeAction]) {
    actions.sort_by_key(CodeAction::order);
}

#[derive(Debug, Clone, PartialEq)]
pub struct SymbolEntry {
    pub name: String,
    /// LSP SymbolKind.
    pub kind: u32,
    pub path: PathBuf,
    /// Where the name is (the selection range's start).
    pub at: Position,
    /// The whole symbol (for breadcrumbs).
    pub range: Range,
    /// Dotted names of the symbols around it ("Cart.total").
    pub container: String,
}

/// Names of the symbols (outermost first) containing `pos`, e.g. `["Cart", "total"]`.
pub fn symbol_path_at(symbols: &[SymbolEntry], pos: Position) -> Vec<String> {
    let mut hits: Vec<&SymbolEntry> = symbols.iter().filter(|s| s.range.contains(pos)).collect();
    hits.sort_by(|a, b| {
        a.range
            .start
            .cmp(&b.range.start)
            .then(b.range.end.cmp(&a.range.end))
    });
    hits.into_iter().map(|s| s.name.clone()).collect()
}

/// A parsed answer, per request kind.
#[derive(Debug, Clone, PartialEq)]
pub enum LspResponse {
    Completion(CompletionList),
    /// Markdown; `None` when there's nothing to show.
    Hover(Option<String>),
    SignatureHelp(Option<SignatureInfo>),
    Definition(Option<Location>),
    References(Vec<Location>),
    /// Edits per file; an error message when the server can't rename here.
    Rename(Result<FileEdits, String>),
    /// Enabled actions, in the server's order (see [`sort_code_actions`]).
    CodeActions(Vec<CodeAction>),
    /// The action with its edit filled in (or as it was when the server doesn't resolve).
    ResolvedCodeAction(CodeAction),
    /// The command ran (its edits arrive as [`crate::LspEvent::ApplyEdit`]).
    ExecuteCommand,
    Formatting(Vec<TextEdit>),
    DocumentSymbols(Vec<SymbolEntry>),
    WorkspaceSymbols(Vec<SymbolEntry>),
}

// ---------------------------------------------------------------------------------------------
// Parsing

fn range_of(v: &Value) -> Option<Range> {
    serde_json::from_value(v.clone()).ok()
}

fn string(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// Text of a string / MarkupContent / MarkedString.
fn doc_text(v: &Value) -> Option<String> {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Object(o) => o
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    };
    (!s.trim().is_empty()).then_some(s)
}

pub(crate) fn parse_diagnostic(v: &Value) -> Option<Diagnostic> {
    Some(Diagnostic {
        range: range_of(v.get("range")?)?,
        severity: Severity::from_lsp(v.get("severity").and_then(Value::as_u64)),
        message: string(v.get("message")?)?,
        source: v.get("source").and_then(string),
        code: match v.get("code") {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            _ => None,
        },
        raw: v.clone(),
    })
}

pub(crate) fn parse_diagnostics(v: &Value) -> Vec<Diagnostic> {
    v.as_array()
        .map(|a| a.iter().filter_map(parse_diagnostic).collect())
        .unwrap_or_default()
}

pub(crate) fn parse_text_edits(v: &Value) -> Vec<TextEdit> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

fn parse_completion_item(v: &Value) -> Option<CompletionItem> {
    let text_edit = v.get("textEdit").and_then(|te| {
        let new_text = string(te.get("newText")?)?;
        if let Some(r) = te.get("range").and_then(range_of) {
            return Some(CompletionEdit {
                insert: r,
                replace: r,
                new_text,
            });
        }
        let insert = te.get("insert").and_then(range_of)?;
        let replace = te.get("replace").and_then(range_of).unwrap_or(insert);
        Some(CompletionEdit {
            insert,
            replace,
            new_text,
        })
    });
    let ld = v.get("labelDetails");
    Some(CompletionItem {
        label: string(v.get("label")?)?,
        kind: v.get("kind").and_then(Value::as_u64).map(|k| k as u32),
        detail: v.get("detail").and_then(string),
        label_detail: ld.and_then(|l| l.get("detail")).and_then(string),
        label_description: ld.and_then(|l| l.get("description")).and_then(string),
        documentation: v.get("documentation").and_then(doc_text),
        sort_text: v.get("sortText").and_then(string),
        filter_text: v.get("filterText").and_then(string),
        insert_text: v.get("insertText").and_then(string),
        text_edit,
        additional_edits: v
            .get("additionalTextEdits")
            .map(parse_text_edits)
            .unwrap_or_default(),
    })
}

pub(crate) fn parse_completion(v: &Value) -> CompletionList {
    let (items, is_incomplete) = match v {
        Value::Array(a) => (a.as_slice(), false),
        Value::Object(o) => (
            o.get("items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            o.get("isIncomplete")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
        _ => (&[][..], false),
    };
    CompletionList {
        is_incomplete,
        items: items.iter().filter_map(parse_completion_item).collect(),
    }
}

/// Hover contents (string, MarkupContent, MarkedString or an array of those) as markdown.
pub fn hover_markdown(contents: &Value) -> Option<String> {
    let one = |c: &Value| -> String {
        match c {
            Value::String(s) => s.clone(),
            Value::Object(o) => {
                let value = o.get("value").and_then(Value::as_str).unwrap_or("");
                match o.get("language").and_then(Value::as_str) {
                    // MarkedString { language, value } is a code block.
                    Some(lang) if !value.is_empty() => format!("```{lang}\n{value}\n```"),
                    _ => value.to_owned(),
                }
            }
            _ => String::new(),
        }
    };
    let parts: Vec<String> = match contents {
        Value::Array(a) => a.iter().map(one).collect(),
        c => vec![one(c)],
    };
    let text = parts
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Markdown with its code fences dropped, for a plain-text popup (copane's `hoverText`).
pub fn strip_code_fences(text: &str) -> String {
    text.lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("```")
                && t[3..]
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == '-'))
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

pub(crate) fn parse_signature_help(v: &Value) -> Option<SignatureInfo> {
    let sigs = v.get("signatures")?.as_array()?;
    let sig = sigs.get(
        v.get("activeSignature")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
    )?;
    let label = string(sig.get("label")?)?;
    let active = sig
        .get("activeParameter")
        .and_then(Value::as_u64)
        .or_else(|| v.get("activeParameter").and_then(Value::as_u64))
        .unwrap_or(0) as usize;
    let span = sig
        .get("parameters")
        .and_then(Value::as_array)
        .and_then(|ps| ps.get(active))
        .and_then(|p| {
            match p.get("label")? {
                // [start, end] in UTF-16 units of the label.
                Value::Array(a) => {
                    let s = a.first()?.as_u64()? as u32;
                    let e = a.get(1)?.as_u64()? as u32;
                    Some((
                        crate::positions::utf16_to_char(&label, s),
                        crate::positions::utf16_to_char(&label, e),
                    ))
                }
                Value::String(name) => {
                    let byte = label.find(name.as_str())?;
                    let start = label[..byte].chars().count();
                    Some((start, start + name.chars().count()))
                }
                _ => None,
            }
        });
    Some(SignatureInfo {
        label,
        active: span,
        doc: sig.get("documentation").and_then(doc_text),
        count: sigs.len(),
    })
}

/// A Location or LocationLink.
fn parse_location(v: &Value) -> Option<Location> {
    let uri = v.get("targetUri").or_else(|| v.get("uri"))?.as_str()?;
    let range = v
        .get("targetSelectionRange")
        .or_else(|| v.get("range"))
        .and_then(range_of)?;
    Some(Location {
        path: uri_to_path(uri),
        range,
    })
}

pub(crate) fn parse_definition(v: &Value) -> Option<Location> {
    match v {
        Value::Array(a) => a.iter().find_map(parse_location),
        v => parse_location(v),
    }
}

pub(crate) fn parse_locations(v: &Value) -> Vec<Location> {
    v.as_array()
        .map(|a| a.iter().filter_map(parse_location).collect())
        .unwrap_or_default()
}

fn parse_command(v: &Value) -> Option<LspCommand> {
    Some(LspCommand {
        title: v.get("title").and_then(string).unwrap_or_default(),
        command: string(v.get("command")?)?,
        arguments: v.get("arguments").cloned(),
    })
}

pub(crate) fn parse_code_action(v: &Value) -> Option<CodeAction> {
    let title = string(v.get("title")?)?;
    // A bare Command has its name in `command`; a CodeAction a Command object there.
    let command = match v.get("command") {
        Some(Value::String(_)) => parse_command(v),
        Some(c) => parse_command(c),
        None => None,
    };
    Some(CodeAction {
        title,
        kind: v.get("kind").and_then(string),
        is_preferred: v
            .get("isPreferred")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        edit: v.get("edit").map(workspace_edit_files),
        command,
        raw: v.clone(),
    })
}

pub(crate) fn parse_code_actions(v: &Value) -> Vec<CodeAction> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter(|x| x.get("disabled").is_none())
                .filter_map(parse_code_action)
                .collect()
        })
        .unwrap_or_default()
}

/// DocumentSymbol[] (hierarchical, flattened in file order) or SymbolInformation[].
pub(crate) fn parse_document_symbols(v: &Value, path: &Path) -> Vec<SymbolEntry> {
    let Some(list) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if list.first().is_some_and(|s| s.get("location").is_some()) {
        for s in list {
            if let Some(e) = parse_symbol_information(s, Some(path)) {
                out.push(e);
            }
        }
    } else {
        fn walk(list: &[Value], container: &str, path: &Path, out: &mut Vec<SymbolEntry>) {
            for s in list {
                let (Some(name), Some(range)) = (
                    s.get("name").and_then(string),
                    s.get("range").and_then(range_of),
                ) else {
                    continue;
                };
                let at = s
                    .get("selectionRange")
                    .and_then(range_of)
                    .unwrap_or(range)
                    .start;
                out.push(SymbolEntry {
                    name: name.clone(),
                    kind: s.get("kind").and_then(Value::as_u64).unwrap_or(0) as u32,
                    path: path.to_owned(),
                    at,
                    range,
                    container: container.to_owned(),
                });
                if let Some(children) = s.get("children").and_then(Value::as_array) {
                    let inner = if container.is_empty() {
                        name
                    } else {
                        format!("{container}.{name}")
                    };
                    walk(children, &inner, path, out);
                }
            }
        }
        walk(list, "", path, &mut out);
    }
    out.sort_by_key(|s| s.at.line);
    out
}

/// A SymbolInformation (or WorkspaceSymbol); `path` overrides its location's file.
pub(crate) fn parse_symbol_information(s: &Value, path: Option<&Path>) -> Option<SymbolEntry> {
    let loc = s.get("location")?;
    let range = loc.get("range").and_then(range_of).unwrap_or_default();
    Some(SymbolEntry {
        name: string(s.get("name")?)?,
        kind: s.get("kind").and_then(Value::as_u64).unwrap_or(0) as u32,
        path: match path {
            Some(p) => p.to_owned(),
            None => uri_to_path(loc.get("uri")?.as_str()?),
        },
        at: range.start,
        range,
        container: s.get("containerName").and_then(string).unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn r(a: u32, b: u32, c: u32, d: u32) -> Value {
        json!({"start": {"line": a, "character": b}, "end": {"line": c, "character": d}})
    }

    #[test]
    fn diagnostics_and_describe() {
        let d = parse_diagnostic(
            &json!({"range": r(1, 2, 1, 5), "message": "bad", "source": "ts", "code": 2304}),
        )
        .unwrap();
        assert_eq!(d.severity, Severity::Error);
        assert_eq!(d.describe(), "error: bad (ts 2304)");
        let d = parse_diagnostic(&json!({"range": r(0, 0, 0, 1), "message": "m", "severity": 2}))
            .unwrap();
        assert_eq!(d.describe(), "warning: m");
    }

    #[test]
    fn completion_shapes() {
        let list = parse_completion(&json!({"isIncomplete": true, "items": [
            {"label": "foo", "kind": 3, "textEdit": {"insert": r(0, 0, 0, 2), "replace": r(0, 0, 0, 4), "newText": "foo()"}},
            {"label": "bar", "insertText": "bar2", "labelDetails": {"detail": "(x)", "description": "mod"}},
            {"nolabel": 1}
        ]}));
        assert!(list.is_incomplete);
        assert_eq!(list.items.len(), 2);
        assert_eq!(list.items[0].text(), "foo()");
        assert_eq!(
            list.items[0]
                .text_edit
                .as_ref()
                .unwrap()
                .replace
                .end
                .character,
            4
        );
        assert_eq!(list.items[1].text(), "bar2");
        assert_eq!(list.items[1].label_description.as_deref(), Some("mod"));
        assert_eq!(
            parse_completion(&json!([{"label": "x"}])).items[0].text(),
            "x"
        );
    }

    #[test]
    fn hover_forms() {
        assert_eq!(hover_markdown(&json!("plain")), Some("plain".into()));
        assert_eq!(
            hover_markdown(&json!({"kind": "markdown", "value": "**b**"})),
            Some("**b**".into())
        );
        assert_eq!(
            hover_markdown(&json!([{"language": "rust", "value": "fn f()"}, "", "docs"])),
            Some("```rust\nfn f()\n```\n\ndocs".into())
        );
        assert_eq!(
            hover_markdown(&json!({"kind": "plaintext", "value": "  "})),
            None
        );
        assert_eq!(
            strip_code_fences("```ts\nconst a: number\n```\ndocs"),
            "const a: number\ndocs"
        );
    }

    #[test]
    fn signature_spans_in_chars() {
        let s = parse_signature_help(&json!({"signatures": [
            {"label": "f(é: 😀, b: number)", "parameters": [{"label": [2, 6]}, {"label": "b: number"}]}
        ], "activeParameter": 1}))
        .unwrap();
        assert_eq!(s.active, Some((8, 17)));
        let s = parse_signature_help(&json!({"signatures": [
            {"label": "f(é: 😀, b)", "parameters": [{"label": [2, 7]}], "documentation": {"kind": "markdown", "value": "Doc"}}
        ]}))
        .unwrap();
        assert_eq!(s.active, Some((2, 6)));
        assert_eq!(s.doc.as_deref(), Some("Doc"));
        assert_eq!(parse_signature_help(&json!({"signatures": []})), None);
    }

    #[test]
    fn locations_and_links() {
        let l = parse_definition(&json!([{"targetUri": "file:///a/b.rs", "targetRange": r(0, 0, 9, 0), "targetSelectionRange": r(1, 4, 1, 8)}])).unwrap();
        assert_eq!(l.path, PathBuf::from("/a/b.rs"));
        assert_eq!(l.range.start, Position::new(1, 4));
        assert!(parse_definition(&json!([])).is_none());
        assert_eq!(
            parse_locations(&json!([{"uri": "file:///x", "range": r(0, 0, 0, 1)}])).len(),
            1
        );
    }

    #[test]
    fn code_actions_and_commands() {
        let acts = parse_code_actions(&json!([
            {"title": "Fix", "kind": "quickfix", "edit": {"changes": {"file:///a": [{"range": r(0, 0, 0, 1), "newText": "x"}]}}},
            {"title": "Run", "command": "do.it", "arguments": [1]},
            {"title": "Nope", "disabled": {"reason": "no"}},
            {"title": "Pref", "kind": "refactor.extract", "isPreferred": true, "command": {"title": "t", "command": "c"}}
        ]));
        assert_eq!(acts.len(), 3);
        assert_eq!(
            acts[0].edit.as_ref().unwrap()[&PathBuf::from("/a")][0].new_text,
            "x"
        );
        assert_eq!(acts[1].command.as_ref().unwrap().command, "do.it");
        assert_eq!(
            acts[1].command.as_ref().unwrap().arguments,
            Some(json!([1]))
        );
        let mut sorted = acts.clone();
        sort_code_actions(&mut sorted);
        assert_eq!(
            sorted.iter().map(|a| a.title.as_str()).collect::<Vec<_>>(),
            ["Pref", "Fix", "Run"]
        );
        assert_eq!(sorted[0].hint(), "★");
        assert_eq!(sorted[1].hint(), "quickfix");
    }

    #[test]
    fn symbols_hierarchical_and_flat() {
        let p = Path::new("/f.ts");
        let syms = parse_document_symbols(
            &json!([{"name": "Cart", "kind": 5, "range": r(0, 0, 10, 1), "selectionRange": r(0, 6, 0, 10), "children": [
                {"name": "total", "kind": 6, "range": r(2, 2, 4, 3), "selectionRange": r(2, 2, 2, 7)}
            ]}, {"name": "x", "kind": 13, "range": r(12, 0, 12, 5)}]),
            p,
        );
        assert_eq!(
            syms.iter()
                .map(|s| (s.name.as_str(), s.container.as_str()))
                .collect::<Vec<_>>(),
            [("Cart", ""), ("total", "Cart"), ("x", "")]
        );
        assert_eq!(
            symbol_path_at(&syms, Position::new(3, 0)),
            ["Cart", "total"]
        );
        assert!(symbol_path_at(&syms, Position::new(11, 0)).is_empty());
        let flat = parse_document_symbols(
            &json!([{"name": "inner", "kind": 6, "location": {"uri": "file:///f.ts", "range": r(2, 0, 3, 0)}, "containerName": "Outer"},
                    {"name": "Outer", "kind": 5, "location": {"uri": "file:///f.ts", "range": r(1, 0, 5, 0)}}]),
            p,
        );
        assert_eq!(
            symbol_path_at(&flat, Position::new(2, 1)),
            ["Outer", "inner"]
        );
    }
}
