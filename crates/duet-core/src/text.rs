//! The editable text of a buffer: a rope, selections, and undo / redo grouped into steps.
//! Positions are char indices into the rope; (line, col) are 0-based with col in chars.

use ropey::Rope;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Selection {
    /// Where the selection started (stays put while extending).
    pub anchor: usize,
    /// Where the caret is.
    pub head: usize,
}

impl Selection {
    pub fn caret(pos: usize) -> Self {
        Self { anchor: pos, head: pos }
    }
    pub fn start(&self) -> usize {
        self.anchor.min(self.head)
    }
    pub fn end(&self) -> usize {
        self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// One replacement: `removed` at `pos` became `inserted`.
#[derive(Debug, Clone)]
struct Change {
    pos: usize,
    removed: String,
    inserted: String,
}

#[derive(Debug, Clone)]
struct UndoStep {
    changes: Vec<Change>,
    before: Vec<Selection>,
    after: Vec<Selection>,
    /// What kind of edit, to merge runs of typing into one step.
    kind: EditKind,
    at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditKind {
    Insert,
    Delete,
    /// Never merged: paste, reload, line operations…
    Other,
}

pub struct TextBuffer {
    rope: Rope,
    /// Several carets / selections (multi-cursor); the last one is the primary.
    pub selections: Vec<Selection>,
    undo: Vec<UndoStep>,
    redo: Vec<UndoStep>,
    /// Column the caret wants when moving up / down through shorter lines.
    pub goal_col: Option<usize>,
    /// Bumped on every content change.
    pub version: u64,
    /// One level of indentation, detected from the text it was opened with.
    pub indent: crate::indent::IndentUnit,
}

impl TextBuffer {
    pub fn new(text: &str) -> Self {
        Self { rope: Rope::from_str(text), selections: vec![Selection::caret(0)], undo: vec![], redo: vec![], goal_col: None, version: 0, indent: crate::indent::IndentUnit::detect(text) }
    }

    pub fn rope(&self) -> &Rope {
        &self.rope
    }
    pub fn text(&self) -> String {
        self.rope.to_string()
    }
    pub fn len_chars(&self) -> usize {
        self.rope.len_chars()
    }
    pub fn len_lines(&self) -> usize {
        self.rope.len_lines()
    }
    pub fn primary(&self) -> Selection {
        *self.selections.last().unwrap()
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// A line's text without its line break.
    pub fn line(&self, line: usize) -> String {
        if line >= self.rope.len_lines() {
            return String::new();
        }
        let mut s = self.rope.line(line).to_string();
        if s.ends_with('\n') {
            s.pop();
        }
        s
    }

    /// Chars in a line, without its line break.
    pub fn line_len(&self, line: usize) -> usize {
        if line >= self.rope.len_lines() {
            return 0;
        }
        let l = self.rope.line(line);
        let n = l.len_chars();
        if n > 0 && l.char(n - 1) == '\n' { n - 1 } else { n }
    }

    pub fn pos_to_line_col(&self, pos: usize) -> (usize, usize) {
        let pos = pos.min(self.rope.len_chars());
        let line = self.rope.char_to_line(pos);
        (line, pos - self.rope.line_to_char(line))
    }

    pub fn line_col_to_pos(&self, line: usize, col: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.rope.line_to_char(line) + col.min(self.line_len(line))
    }

    pub fn slice(&self, start: usize, end: usize) -> String {
        self.rope.slice(start.min(end)..end.max(start).min(self.rope.len_chars())).to_string()
    }

    pub fn selected_text(&self) -> String {
        self.selections.iter().filter(|s| !s.is_empty()).map(|s| self.slice(s.start(), s.end())).collect::<Vec<_>>().join("\n")
    }

    pub fn set_caret(&mut self, pos: usize) {
        self.selections = vec![Selection::caret(pos.min(self.len_chars()))];
    }

    // ---- editing ----

    /// Replaces each selection with the text from `f(index, selected_text)`, as one undo step.
    pub fn edit_selections(&mut self, kind: EditKind, mut f: impl FnMut(usize, &str) -> String) {
        let before = self.selections.clone();
        // Apply from the last selection in the text to the first so earlier positions stay valid.
        let mut order: Vec<usize> = (0..self.selections.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(self.selections[i].start()));
        let mut changes = Vec::new();
        let mut new_heads = vec![0usize; self.selections.len()];
        let mut inserted_lens = vec![(0usize, 0usize); self.selections.len()];
        for &i in &order {
            let s = self.selections[i];
            let old = self.slice(s.start(), s.end());
            let new = f(i, &old);
            self.rope.remove(s.start()..s.end());
            self.rope.insert(s.start(), &new);
            inserted_lens[i] = (old.chars().count(), new.chars().count());
            changes.push(Change { pos: s.start(), removed: old, inserted: new });
        }
        // Each caret goes after its insertion, shifted by the size change of edits before it.
        let mut by_start: Vec<usize> = (0..self.selections.len()).collect();
        by_start.sort_by_key(|&i| self.selections[i].start());
        let mut shift: isize = 0;
        for &i in &by_start {
            let (removed, inserted) = inserted_lens[i];
            let start = self.selections[i].start() as isize + shift;
            new_heads[i] = (start + inserted as isize) as usize;
            shift += inserted as isize - removed as isize;
        }
        self.selections = new_heads.into_iter().map(Selection::caret).collect();
        self.record(changes, before, kind);
    }

    /// Low-level replace of a char range, as one undo step; the caret goes after the new text.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str, kind: EditKind) {
        let before = self.selections.clone();
        let removed = self.slice(start, end);
        self.rope.remove(start..end);
        self.rope.insert(start, text);
        self.selections = vec![Selection::caret(start + text.chars().count())];
        self.record(vec![Change { pos: start, removed, inserted: text.to_string() }], before, kind);
    }

    /// Replace the whole text (a reload from disk), undoable, keeping the caret's line.
    pub fn set_text(&mut self, text: &str) {
        let (line, col) = self.pos_to_line_col(self.primary().head);
        let old = self.text();
        if old == text {
            return;
        }
        // Store only the differing middle, so undo steps of big files stay small.
        let prefix = common_prefix_chars(&old, text);
        let suffix = common_suffix_chars(&old[byte_at(&old, prefix)..], &text[byte_at(text, prefix)..]);
        let old_chars = old.chars().count();
        let new_chars = text.chars().count();
        let before = self.selections.clone();
        let removed = self.slice(prefix, old_chars - suffix);
        let inserted: String = text.chars().skip(prefix).take(new_chars - suffix - prefix).collect();
        self.rope.remove(prefix..old_chars - suffix);
        self.rope.insert(prefix, &inserted);
        let pos = self.line_col_to_pos(line, col);
        self.selections = vec![Selection::caret(pos)];
        self.record(vec![Change { pos: prefix, removed, inserted }], before, EditKind::Other);
    }

    fn record(&mut self, changes: Vec<Change>, before: Vec<Selection>, kind: EditKind) {
        self.version += 1;
        self.redo.clear();
        self.goal_col = None;
        let now = Instant::now();
        if let Some(last) = self.undo.last_mut()
            && kind != EditKind::Other
            && last.kind == kind
            && now.duration_since(last.at) < Duration::from_millis(1000)
            && changes.len() == 1
            && !changes[0].inserted.contains('\n')
        {
            last.changes.extend(changes);
            last.after = self.selections.clone();
            last.at = now;
            return;
        }
        self.undo.push(UndoStep { changes, before, after: self.selections.clone(), kind, at: now });
        if self.undo.len() > 2000 {
            self.undo.remove(0);
        }
    }

    /// Ends the current typing run: the next edit starts a new undo step.
    pub fn break_undo_group(&mut self) {
        if let Some(last) = self.undo.last_mut() {
            last.kind = EditKind::Other;
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(step) = self.undo.pop() else { return false };
        for c in step.changes.iter().rev() {
            let n = c.inserted.chars().count();
            self.rope.remove(c.pos..c.pos + n);
            self.rope.insert(c.pos, &c.removed);
        }
        self.selections = step.before.clone();
        self.version += 1;
        self.redo.push(step);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(step) = self.redo.pop() else { return false };
        for c in &step.changes {
            let n = c.removed.chars().count();
            self.rope.remove(c.pos..c.pos + n);
            self.rope.insert(c.pos, &c.inserted);
        }
        self.selections = step.after.clone();
        self.version += 1;
        self.undo.push(step);
        true
    }

    // ---- caret movement ----

    /// Moves every caret with `f(pos) -> new pos`; `extend` keeps anchors (Shift held).
    pub fn move_carets(&mut self, extend: bool, mut f: impl FnMut(&Self, Selection) -> usize) {
        let new: Vec<Selection> = self
            .selections
            .iter()
            .map(|&s| {
                let head = f(self, s);
                if extend { Selection { anchor: s.anchor, head } } else { Selection::caret(head) }
            })
            .collect();
        self.selections = new;
        self.merge_overlapping();
    }

    fn merge_overlapping(&mut self) {
        let primary = self.primary();
        let mut v = self.selections.clone();
        v.sort_by_key(|s| s.start());
        let mut out: Vec<Selection> = Vec::with_capacity(v.len());
        for s in v {
            if let Some(last) = out.last_mut()
                && (s.start() < last.end() || s.start() == last.start())
            {
                let start = last.start().min(s.start());
                let end = last.end().max(s.end());
                *last = if last.head < last.anchor { Selection { anchor: end, head: start } } else { Selection { anchor: start, head: end } };
                continue;
            }
            out.push(s);
        }
        // Keep the primary last.
        if let Some(i) = out.iter().position(|s| s.start() <= primary.head && primary.head <= s.end()) {
            let p = out.remove(i);
            out.push(p);
        }
        self.selections = out;
    }

    pub fn char_at(&self, pos: usize) -> Option<char> {
        (pos < self.rope.len_chars()).then(|| self.rope.char(pos))
    }

    /// Start of the word left of `pos` (VS Code's Ctrl+←).
    pub fn word_left(&self, pos: usize) -> usize {
        let mut p = pos;
        while p > 0 && self.char_at(p - 1).is_some_and(|c| c.is_whitespace()) {
            p -= 1;
        }
        let word = p > 0 && self.char_at(p - 1).is_some_and(is_word);
        while p > 0 && self.char_at(p - 1).is_some_and(|c| !c.is_whitespace() && is_word(c) == word) {
            p -= 1;
        }
        p
    }

    /// End of the word right of `pos` (VS Code's Ctrl+→).
    pub fn word_right(&self, pos: usize) -> usize {
        let n = self.len_chars();
        let mut p = pos;
        while p < n && self.char_at(p).is_some_and(|c| c.is_whitespace()) {
            p += 1;
        }
        let word = self.char_at(p).is_some_and(is_word);
        while p < n && self.char_at(p).is_some_and(|c| !c.is_whitespace() && is_word(c) == word) {
            p += 1;
        }
        p
    }

    /// The word around `pos` (a double click).
    pub fn word_at(&self, pos: usize) -> (usize, usize) {
        let mut s = pos;
        let mut e = pos;
        while s > 0 && self.char_at(s - 1).is_some_and(is_word) {
            s -= 1;
        }
        while self.char_at(e).is_some_and(is_word) {
            e += 1;
        }
        (s, e)
    }

    /// First non-blank column of a line (Home toggles between it and column 0).
    pub fn first_non_blank(&self, line: usize) -> usize {
        self.line(line).chars().take_while(|c| *c == ' ' || *c == '\t').count()
    }
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}
fn common_suffix_chars(a: &str, b: &str) -> usize {
    a.chars().rev().zip(b.chars().rev()).take_while(|(x, y)| x == y).count()
}
fn byte_at(s: &str, chars: usize) -> usize {
    s.char_indices().nth(chars).map_or(s.len(), |(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_merges_into_one_undo_step() {
        let mut b = TextBuffer::new("");
        for c in ["a", "b", "c"] {
            b.edit_selections(EditKind::Insert, |_, _| c.to_string());
        }
        assert_eq!(b.text(), "abc");
        b.undo();
        assert_eq!(b.text(), "");
        b.redo();
        assert_eq!(b.text(), "abc");
        assert_eq!(b.primary().head, 3);
    }

    #[test]
    fn multi_cursor_insert() {
        let mut b = TextBuffer::new("ab\ncd\n");
        b.selections = vec![Selection::caret(0), Selection::caret(3)];
        b.edit_selections(EditKind::Insert, |_, _| "X".into());
        assert_eq!(b.text(), "Xab\nXcd\n");
        assert_eq!(b.selections.iter().map(|s| s.head).collect::<Vec<_>>(), vec![1, 5]);
        b.undo();
        assert_eq!(b.text(), "ab\ncd\n");
    }

    #[test]
    fn set_text_is_undoable_and_keeps_line() {
        let mut b = TextBuffer::new("one\ntwo\nthree\n");
        b.set_caret(b.line_col_to_pos(2, 2));
        b.set_text("one\nTWO\nthree\n");
        assert_eq!(b.pos_to_line_col(b.primary().head), (2, 2));
        b.undo();
        assert_eq!(b.text(), "one\ntwo\nthree\n");
    }

    #[test]
    fn words() {
        let b = TextBuffer::new("foo.bar  baz");
        assert_eq!(b.word_right(0), 3);
        assert_eq!(b.word_right(3), 4);
        assert_eq!(b.word_left(9), 4);
        assert_eq!(b.word_at(5), (4, 7));
    }
}
