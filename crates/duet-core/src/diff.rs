//! Line hunks between two texts (copane's `editor/hunks.ts`). Indexes are 0-based lines.

use similar::{ChangeTag, TextDiff};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub removed: Vec<String>,
    pub added: Vec<String>,
}

impl Hunk {
    /// Lines of the new text it covers; a pure deletion counts on the line where it happened.
    pub fn covers(&self, row: usize) -> bool {
        row >= self.new_start && row < self.new_start + self.new_lines.max(1)
    }
    pub fn last_row(&self) -> usize {
        self.new_start + self.new_lines.max(1) - 1
    }
}

/// Splits like JS `split("\n")`: "a\n" is ["a", ""].
fn lines(s: &str) -> Vec<&str> {
    s.split('\n').collect()
}

pub fn hunks(base: &str, current: &str) -> Vec<Hunk> {
    if base == current {
        return vec![];
    }
    let a = lines(base);
    let b = lines(current);
    let diff = TextDiff::configure().algorithm(similar::Algorithm::Myers).diff_slices(&a, &b);
    let mut out = vec![];
    let mut cur: Option<Hunk> = None;
    let (mut oi, mut ni) = (0usize, 0usize);
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Equal => {
                if let Some(h) = cur.take() {
                    out.push(h);
                }
                oi += 1;
                ni += 1;
            }
            ChangeTag::Delete => {
                let h = cur.get_or_insert_with(|| Hunk { old_start: oi, old_lines: 0, new_start: ni, new_lines: 0, removed: vec![], added: vec![] });
                h.removed.push(change.value().to_string());
                h.old_lines += 1;
                oi += 1;
            }
            ChangeTag::Insert => {
                let h = cur.get_or_insert_with(|| Hunk { old_start: oi, old_lines: 0, new_start: ni, new_lines: 0, removed: vec![], added: vec![] });
                h.added.push(change.value().to_string());
                h.new_lines += 1;
                ni += 1;
            }
        }
    }
    if let Some(h) = cur {
        out.push(h);
    }
    out
}

pub fn hunk_at(list: &[Hunk], row: usize) -> Option<usize> {
    list.iter().position(|h| h.covers(row))
}

/// The text with one hunk put back to the base lines.
pub fn revert_hunk(current: &str, h: &Hunk) -> String {
    let mut l: Vec<&str> = lines(current);
    let end = (h.new_start + h.new_lines).min(l.len());
    l.splice(h.new_start.min(l.len())..end, h.removed.iter().map(String::as_str));
    l.join("\n")
}

/// The base with one hunk applied (accepting that change).
pub fn apply_hunk(base: &str, h: &Hunk) -> String {
    let mut l: Vec<&str> = lines(base);
    let end = (h.old_start + h.old_lines).min(l.len());
    l.splice(h.old_start.min(l.len())..end, h.added.iter().map(String::as_str));
    l.join("\n")
}

/// Added and removed line counts.
pub fn counts(list: &[Hunk]) -> (usize, usize) {
    list.iter().fold((0, 0), |(a, r), h| (a + h.new_lines, r + h.old_lines))
}

/// Three-way merge (copane's `merge.ts`): the change base→theirs applied on top of mine. `None`
/// when both sides changed the same or adjacent lines.
pub fn merge_texts(base: &str, mine: &str, theirs: &str) -> Option<String> {
    if mine == base || mine == theirs {
        return Some(theirs.to_string());
    }
    if theirs == base {
        return Some(mine.to_string());
    }
    let ours = hunks(base, mine);
    let other = hunks(base, theirs);
    // Base ranges, widened by a line of context each way like a patch with context 1.
    let touches = |a: &Hunk, b: &Hunk| {
        let (a0, a1) = (a.old_start, a.old_start + a.old_lines);
        let (b0, b1) = (b.old_start, b.old_start + b.old_lines);
        a0 <= b1 + 1 && b0 <= a1 + 1
    };
    if ours.iter().any(|a| other.iter().any(|b| touches(a, b))) {
        return None;
    }
    // Apply every hunk to the base, last first so earlier line numbers stay valid.
    let mut all: Vec<&Hunk> = ours.iter().chain(other.iter()).collect();
    all.sort_by_key(|h| std::cmp::Reverse(h.old_start));
    let mut l: Vec<&str> = lines(base);
    for h in all {
        let end = (h.old_start + h.old_lines).min(l.len());
        l.splice(h.old_start.min(l.len())..end, h.added.iter().map(String::as_str));
    }
    Some(l.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_apply_and_revert() {
        let base = "a\nb\nc\nd\n";
        let cur = "a\nB\nc\nd\ne\n";
        let hs = hunks(base, cur);
        assert_eq!(hs.len(), 2);
        assert_eq!((hs[0].old_start, hs[0].old_lines, hs[0].new_start, hs[0].new_lines), (1, 1, 1, 1));
        assert_eq!(hs[1].added, vec!["e"]);
        assert_eq!(revert_hunk(cur, &hs[0]), "a\nb\nc\nd\ne\n");
        assert_eq!(apply_hunk(base, &hs[1]), "a\nb\nc\nd\ne\n");
        assert_eq!(hunk_at(&hs, 1), Some(0));
        assert_eq!(hunk_at(&hs, 4), Some(1));
        assert_eq!(counts(&hs), (2, 1));
        // A pure deletion marks the line where it happened.
        let hs = hunks("a\nb\nc", "a\nc");
        assert_eq!((hs[0].new_start, hs[0].new_lines), (1, 0));
        assert!(hs[0].covers(1));
        assert_eq!(revert_hunk("a\nc", &hs[0]), "a\nb\nc");
    }

    #[test]
    fn three_way_merge() {
        let base = "1\n2\n3\n4\n5\n6\n7\n";
        let mine = "1\nTWO\n3\n4\n5\n6\n7\n";
        let theirs = "1\n2\n3\n4\n5\nSIX\n7\n";
        assert_eq!(merge_texts(base, mine, theirs).as_deref(), Some("1\nTWO\n3\n4\n5\nSIX\n7\n"));
        // Both changed line 2 (or next to it): no merge.
        assert_eq!(merge_texts(base, mine, "1\n2\nTHREE\n4\n5\n6\n7\n"), None);
        assert_eq!(merge_texts(base, base, theirs).as_deref(), Some(theirs));
        assert_eq!(merge_texts(base, mine, base).as_deref(), Some(mine));
    }
}
