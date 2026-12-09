//! Plain-text search inside a buffer (copane's `editor/search.ts`) and the occurrence search
//! behind Ctrl+D. Smart case: case-sensitive only when the query has capitals. Columns are char
//! indexes within the line.

use crate::text::{Selection, TextBuffer, is_word};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

pub fn is_case_sensitive(query: &str) -> bool {
    query.chars().any(char::is_uppercase)
}

fn fold(c: char, sensitive: bool) -> char {
    if sensitive { c } else { c.to_lowercase().next().unwrap_or(c) }
}

/// Every match of `query` (no overlaps), up to `limit`. `whole_word`: not inside a longer word.
pub fn find_all(text: &str, query: &str, whole_word: bool, limit: usize) -> Vec<Match> {
    let mut out = vec![];
    if query.is_empty() || query.contains('\n') {
        return out;
    }
    let sensitive = is_case_sensitive(query);
    let needle: Vec<char> = query.chars().map(|c| fold(c, sensitive)).collect();
    for (line, raw) in text.split('\n').enumerate() {
        let hay: Vec<char> = raw.chars().collect();
        if hay.len() < needle.len() {
            continue;
        }
        // Quick reject on the first char.
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if fold(hay[i], sensitive) == needle[0] && hay[i..i + needle.len()].iter().zip(&needle).all(|(h, n)| fold(*h, sensitive) == *n) {
                let end = i + needle.len();
                let bounded = !whole_word || ((i == 0 || !is_word(hay[i - 1])) && (end == hay.len() || !is_word(hay[end])));
                if bounded {
                    out.push(Match { line, start: i, end });
                    if out.len() >= limit {
                        return out;
                    }
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

/// Index of the first match at or after (line, col), wrapping to the start.
pub fn nearest_match(matches: &[Match], line: usize, col: usize) -> Option<usize> {
    if matches.is_empty() {
        return None;
    }
    Some(matches.iter().position(|m| m.line > line || (m.line == line && m.start >= col)).unwrap_or(0))
}

/// The text with matches replaced (all, or one by index).
pub fn replace_matches(text: &str, matches: &[Match], replacement: &str, only: Option<usize>) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let chosen: Vec<Match> = match only {
        Some(i) => matches.get(i).copied().into_iter().collect(),
        None => matches.to_vec(),
    };
    // Right to left so earlier columns stay valid.
    for m in chosen.iter().rev() {
        let Some(l) = lines.get_mut(m.line) else { continue };
        let chars: Vec<char> = l.chars().collect();
        let mut s: String = chars[..m.start.min(chars.len())].iter().collect();
        s.push_str(replacement);
        s.extend(&chars[m.end.min(chars.len())..]);
        *l = s;
    }
    lines.join("\n")
}

/// The text Ctrl+D looks for: the primary selection, or the word at the caret (whole words).
fn occurrence_needle(t: &TextBuffer) -> Option<(String, bool)> {
    let p = t.primary();
    if p.is_empty() {
        let (s, e) = t.word_at(p.head);
        (e > s).then(|| (t.slice(s, e), true))
    } else {
        let text = t.slice(p.start(), p.end());
        (!text.contains('\n')).then_some((text, false))
    }
}

/// Ctrl+D: with a caret, select the word under it; with a selection, also select its next
/// occurrence (wrapping). Returns whether something was added.
pub fn add_next_occurrence(t: &mut TextBuffer) -> bool {
    let Some((needle, whole)) = occurrence_needle(t) else { return false };
    if t.primary().is_empty() {
        let (s, e) = t.word_at(t.primary().head);
        let last = t.selections.len() - 1;
        t.selections[last] = Selection { anchor: s, head: e };
        return true;
    }
    // Whole-word mode stays on once started from a word: every selection is a whole word.
    let whole = whole || t.selections.iter().all(|s| {
        let (ws, we) = t.word_at(s.start());
        ws == s.start() && we == s.end()
    });
    let matches = find_exact(&t.text(), &needle, whole);
    let after = t.selections.last().map_or(0, |s| s.end());
    let taken: Vec<usize> = t.selections.iter().map(|s| s.start()).collect();
    let pos = |m: &Match| t.line_col_to_pos(m.line, m.start);
    let next = matches.iter().map(pos).filter(|p| !taken.contains(p)).find(|p| *p >= after).or_else(|| matches.iter().map(pos).find(|p| !taken.contains(p)));
    match next {
        Some(start) => {
            let len = needle.chars().count();
            t.selections.push(Selection { anchor: start, head: start + len });
            true
        }
        None => false,
    }
}

/// Select every occurrence of the selection (or the word at the caret).
pub fn select_all_occurrences(t: &mut TextBuffer) -> usize {
    let Some((needle, whole)) = occurrence_needle(t) else { return 0 };
    let len = needle.chars().count();
    let matches = find_exact(&t.text(), &needle, whole);
    if matches.is_empty() {
        return 0;
    }
    t.selections = matches
        .iter()
        .map(|m| {
            let a = t.line_col_to_pos(m.line, m.start);
            Selection { anchor: a, head: a + len }
        })
        .collect();
    matches.len()
}

/// Case-sensitive search (occurrences match exactly, unlike the find bar's smart case).
fn find_exact(text: &str, needle: &str, whole: bool) -> Vec<Match> {
    let mut out = vec![];
    let n: Vec<char> = needle.chars().collect();
    for (line, raw) in text.split('\n').enumerate() {
        if !raw.contains(needle) {
            continue;
        }
        let hay: Vec<char> = raw.chars().collect();
        let mut i = 0;
        while i + n.len() <= hay.len() {
            if hay[i..i + n.len()] == n[..] {
                let end = i + n.len();
                if !whole || ((i == 0 || !is_word(hay[i - 1])) && (end == hay.len() || !is_word(hay[end]))) {
                    out.push(Match { line, start: i, end });
                    i = end;
                    continue;
                }
            }
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_and_replace() {
        let t = "foo Foo food\nbar foo";
        assert_eq!(find_all(t, "foo", false, 100).len(), 4);
        assert_eq!(find_all(t, "Foo", false, 100), vec![Match { line: 0, start: 4, end: 7 }]);
        assert_eq!(find_all(t, "foo", true, 100).len(), 3);
        let m = find_all(t, "foo", true, 100);
        assert_eq!(nearest_match(&m, 0, 5), Some(2));
        assert_eq!(nearest_match(&m, 1, 9), Some(0));
        assert_eq!(replace_matches(t, &m, "x", None), "x x food\nbar x");
        assert_eq!(replace_matches(t, &m, "x", Some(2)), "foo Foo food\nbar x");
        assert_eq!(find_all("héllo héllo", "É", false, 10).len(), 0); // capital: case-sensitive
        assert_eq!(find_all("héllo héllo", "é", false, 10).len(), 2);
    }

    #[test]
    fn occurrences() {
        let mut t = TextBuffer::new("let ab = ab + abc;\nab");
        t.set_caret(5);
        assert!(add_next_occurrence(&mut t)); // selects the word
        assert_eq!(t.selected_text(), "ab");
        assert!(add_next_occurrence(&mut t)); // next whole word, skipping "abc"
        assert!(add_next_occurrence(&mut t));
        assert_eq!(t.selections.iter().map(|s| s.start()).collect::<Vec<_>>(), vec![4, 9, 19]);
        assert!(!add_next_occurrence(&mut t)); // all taken
        t.set_caret(4);
        assert_eq!(select_all_occurrences(&mut t), 3);
    }
}
