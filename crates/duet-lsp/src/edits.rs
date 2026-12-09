//! Applying LSP text edits to a document, and flattening a WorkspaceEdit (copane's `edits.ts`).

use crate::positions::utf16_to_byte;
use crate::types::Range;
use crate::uri::uri_to_path;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub range: Range,
    #[serde(rename = "newText")]
    pub new_text: String,
}

/// Text edits per file.
pub type FileEdits = BTreeMap<PathBuf, Vec<TextEdit>>;

/// Byte offset of an LSP position: the column is clamped to its line, a line past the end is
/// the end of the text.
fn offset_of(text: &str, line_starts: &[usize], line: u32, character: u32) -> usize {
    let line = line as usize;
    let Some(&start) = line_starts.get(line) else {
        return text.len();
    };
    let end = line_starts.get(line + 1).map_or(text.len(), |n| n - 1);
    start + utf16_to_byte(&text[start..end], character)
}

/// Apply LSP text edits (non-overlapping, any order) to a document. Edits at the same spot
/// keep their order (LSP: inserts at one position appear in array order); an edit overlapping
/// an earlier one is cut to start after it.
pub fn apply_text_edits(text: &str, edits: &[TextEdit]) -> String {
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
    let mut spans: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| {
            let from = offset_of(text, &starts, e.range.start.line, e.range.start.character);
            let to = offset_of(text, &starts, e.range.end.line, e.range.end.character);
            (from, to.max(from), e.new_text.as_str())
        })
        .collect();
    spans.sort_by_key(|&(from, to, _)| (from, to));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (from, to, new) in spans {
        let from = from.max(at);
        out.push_str(&text[at..from]);
        out.push_str(new);
        at = to.max(from);
    }
    out.push_str(&text[at..]);
    out
}

/// Flatten a WorkspaceEdit (`changes` or `documentChanges`) into edits per file path.
/// Create / rename / delete file operations are not supported (skipped), as in copane.
pub fn workspace_edit_files(edit: &Value) -> FileEdits {
    let mut out = FileEdits::new();
    if let Some(changes) = edit.get("changes").and_then(Value::as_object) {
        for (uri, edits) in changes {
            out.entry(uri_to_path(uri))
                .or_default()
                .extend(parse(edits));
        }
    }
    if let Some(dcs) = edit.get("documentChanges").and_then(Value::as_array) {
        for dc in dcs {
            let (Some(uri), Some(edits)) = (
                dc.get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Value::as_str),
                dc.get("edits"),
            ) else {
                continue;
            };
            out.entry(uri_to_path(uri))
                .or_default()
                .extend(parse(edits));
        }
    }
    out
}

/// TextEdits, including AnnotatedTextEdits (extra fields are ignored); bad entries are skipped.
fn parse(v: &Value) -> Vec<TextEdit> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|e| serde_json::from_value(e.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Position;
    use serde_json::json;

    fn edit(sl: u32, sc: u32, el: u32, ec: u32, t: &str) -> TextEdit {
        TextEdit {
            range: Range::new(Position::new(sl, sc), Position::new(el, ec)),
            new_text: t.into(),
        }
    }

    #[test]
    fn applies_in_any_order() {
        let text = "const a = 1\nconst b = 2\n";
        let out = apply_text_edits(
            text,
            &[
                edit(0, 6, 0, 7, "x"),
                edit(1, 6, 1, 7, "y"),
                edit(0, 10, 0, 11, "10"),
            ],
        );
        assert_eq!(out, "const x = 10\nconst y = 2\n");
        let out = apply_text_edits(text, &[edit(1, 6, 1, 7, "y"), edit(0, 6, 0, 7, "x")]);
        assert_eq!(out, "const x = 1\nconst y = 2\n");
    }

    #[test]
    fn multi_line_and_whole_document() {
        let text = "a\nb\nc";
        assert_eq!(apply_text_edits(text, &[edit(0, 1, 2, 0, "-")]), "a-c");
        assert_eq!(apply_text_edits(text, &[edit(0, 0, 99, 0, "new")]), "new");
        assert_eq!(apply_text_edits(text, &[edit(5, 0, 5, 0, "!")]), "a\nb\nc!");
    }

    #[test]
    fn columns_are_utf16_and_clamped() {
        let text = "😀é x\nnext";
        assert_eq!(
            apply_text_edits(text, &[edit(0, 2, 0, 3, "E")]),
            "😀E x\nnext"
        );
        // A column past the line's end stops at the end of the line, not in the next one.
        assert_eq!(
            apply_text_edits(text, &[edit(0, 50, 0, 60, "!")]),
            "😀é x!\nnext"
        );
    }

    #[test]
    fn inserts_at_one_spot_keep_their_order() {
        assert_eq!(
            apply_text_edits("ab", &[edit(0, 1, 0, 1, "1"), edit(0, 1, 0, 1, "2")]),
            "a12b"
        );
        // An insert before a replacement starting at the same spot.
        assert_eq!(
            apply_text_edits("abc", &[edit(0, 1, 0, 2, "X"), edit(0, 1, 0, 1, "+")]),
            "a+Xc"
        );
    }

    #[test]
    fn overlapping_edits_do_not_panic() {
        assert_eq!(
            apply_text_edits("abcdef", &[edit(0, 0, 0, 4, "X"), edit(0, 2, 0, 5, "Y")]),
            "XYf"
        );
        assert_eq!(apply_text_edits("", &[]), "");
    }

    #[test]
    fn crlf_lines_keep_the_cr() {
        assert_eq!(
            apply_text_edits("ab\r\ncd", &[edit(1, 0, 1, 1, "C")]),
            "ab\r\nCd"
        );
    }

    #[test]
    fn workspace_edits_flatten() {
        let r = json!({"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}});
        let files = workspace_edit_files(&json!({
            "changes": {"file:///a.ts": [{"range": r, "newText": "1"}]},
            "documentChanges": [
                {"textDocument": {"uri": "file:///a.ts", "version": 3}, "edits": [{"range": r, "newText": "2", "annotationId": "x"}]},
                {"textDocument": {"uri": "file:///b%20c.ts", "version": null}, "edits": [{"range": r, "newText": "3"}]},
                {"kind": "create", "uri": "file:///new.ts"}
            ]
        }));
        assert_eq!(files.len(), 2);
        assert_eq!(files[&PathBuf::from("/a.ts")].len(), 2);
        assert_eq!(files[&PathBuf::from("/b c.ts")][0].new_text, "3");
    }
}
