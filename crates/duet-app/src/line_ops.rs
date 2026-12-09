//! Line commands (copane's `editor/lineCommands.ts` / `lineOps.ts`): indent, outdent, move,
//! duplicate, delete, comment, trim. Each works on the lines touched by any selection and is one
//! undo step.

use duet_core::text::{EditKind, Selection, TextBuffer};


/// Line ranges (first, last) covered by the selections, merged.
fn line_blocks(t: &TextBuffer) -> Vec<(usize, usize)> {
    let mut v: Vec<(usize, usize)> = t
        .selections
        .iter()
        .map(|s| {
            let a = t.pos_to_line_col(s.start()).0;
            let (mut b, bcol) = t.pos_to_line_col(s.end());
            // A selection ending at column 0 of a line doesn't include that line.
            if b > a && bcol == 0 {
                b -= 1;
            }
            (a, b)
        })
        .collect();
    v.sort();
    let mut out: Vec<(usize, usize)> = vec![];
    for (a, b) in v {
        if let Some(last) = out.last_mut()
            && a <= last.1 + 1
        {
            last.1 = last.1.max(b);
            continue;
        }
        out.push((a, b));
    }
    out
}

/// Rewrites lines `first..=last` (text without trailing newline) through `f`, keeping carets on
/// the same (line, col), moved by `caret_line_shift` lines when inside the block.
fn rewrite_lines(t: &mut TextBuffer, first: usize, last: usize, f: impl Fn(&[String]) -> Vec<String>, caret_line_shift: isize) {
    let start = t.rope().line_to_char(first);
    let end = t.line_col_to_pos(last, usize::MAX);
    let old: Vec<String> = (first..=last).map(|l| t.line(l)).collect();
    let new = f(&old);
    let sels: Vec<(usize, usize, usize, usize)> = t
        .selections
        .iter()
        .map(|s| {
            let (al, ac) = t.pos_to_line_col(s.anchor);
            let (hl, hc) = t.pos_to_line_col(s.head);
            (al, ac, hl, hc)
        })
        .collect();
    t.selections = vec![Selection { anchor: start, head: end }];
    t.edit_selections(EditKind::Other, |_, _| new.join("\n"));
    let shift = |l: usize| -> usize { if l >= first && l <= last { (l as isize + caret_line_shift).max(0) as usize } else { l } };
    t.selections = sels
        .into_iter()
        .map(|(al, ac, hl, hc)| Selection { anchor: t.line_col_to_pos(shift(al), ac), head: t.line_col_to_pos(shift(hl), hc) })
        .collect();
}

fn indent_lines(t: &mut TextBuffer, outdent: bool) {
    let unit = t.indent.text();
    let width = t.indent.width;
    for (a, b) in line_blocks(t).into_iter().rev() {
        let sels: Vec<((usize, usize), (usize, usize))> = t.selections.iter().map(|s| (t.pos_to_line_col(s.anchor), t.pos_to_line_col(s.head))).collect();
        let deltas: Vec<isize> = (a..=b)
            .map(|l| {
                let line = t.line(l);
                if outdent {
                    let n = line.chars().take(width).take_while(|c| *c == ' ').count();
                    if n == 0 && line.starts_with('\t') { -1 } else { -(n as isize) }
                } else if line.is_empty() {
                    0
                } else {
                    unit.chars().count() as isize
                }
            })
            .collect();
        let start = t.rope().line_to_char(a);
        let end = t.line_col_to_pos(b, usize::MAX);
        let new: Vec<String> = (a..=b)
            .zip(&deltas)
            .map(|(l, d)| {
                let line = t.line(l);
                if *d > 0 {
                    format!("{unit}{line}")
                } else {
                    line.chars().skip((-d) as usize).collect()
                }
            })
            .collect();
        t.selections = vec![Selection { anchor: start, head: end }];
        t.edit_selections(EditKind::Other, |_, _| new.join("\n"));
        let fix = |(l, c): (usize, usize)| -> usize {
            if l >= a && l <= b {
                let d = deltas[l - a];
                let c = if c == 0 && d > 0 { 0 } else { (c as isize + d).max(0) as usize };
                t.line_col_to_pos(l, c)
            } else {
                t.line_col_to_pos(l, c)
            }
        };
        t.selections = sels.into_iter().map(|(an, hd)| Selection { anchor: fix(an), head: fix(hd) }).collect();
    }
}

pub fn run(t: &mut TextBuffer, id: &str, comment: &str) {
    t.break_undo_group();
    match id {
        "edit.indent" => {
            // Tab with a plain caret inserts spaces to the next stop; with a selection, indents lines.
            if t.selections.iter().all(|s| s.is_empty()) && t.indent.tabs {
                t.edit_selections(EditKind::Other, |_, _| "\t".to_string());
            } else if t.selections.iter().all(|s| s.is_empty()) {
                let w = t.indent.width;
                let pads: Vec<usize> = t
                    .selections
                    .iter()
                    .map(|s| {
                        let (l, c) = t.pos_to_line_col(s.head);
                        let v = crate::editor_view::visual_col(&t.line(l), c);
                        w - v % w
                    })
                    .collect();
                t.edit_selections(EditKind::Other, |i, _| " ".repeat(pads[i]));
            } else {
                indent_lines(t, false);
            }
        }
        "edit.indentLine" => indent_lines(t, false),
        "edit.outdent" => indent_lines(t, true),
        "edit.deleteLine" => {
            for (a, b) in line_blocks(t).into_iter().rev() {
                let start = t.rope().line_to_char(a);
                let end = if b + 1 < t.len_lines() { t.rope().line_to_char(b + 1) } else { t.len_chars() };
                // Last line: take the line break before it instead.
                let start = if end == t.len_chars() && start > 0 && b + 1 >= t.len_lines() { start - 1 } else { start };
                let col = t.pos_to_line_col(t.primary().head).1;
                t.replace_range(start, end, "", EditKind::Other);
                let line = t.pos_to_line_col(start.min(t.len_chars())).0;
                t.set_caret(t.line_col_to_pos(line, col));
            }
        }
        "edit.moveLineUp" | "edit.moveLineDown" => {
            let up = id.ends_with("Up");
            let blocks = line_blocks(t);
            let n = t.len_lines();
            // Don't move past the ends; ignore a trailing empty line created by a final newline.
            let last_line = if t.text().ends_with('\n') { n.saturating_sub(2) } else { n - 1 };
            if (up && blocks.first().is_some_and(|b| b.0 == 0)) || (!up && blocks.last().is_some_and(|b| b.1 >= last_line)) {
                return;
            }
            let ordered: Vec<(usize, usize)> = if up { blocks } else { blocks.into_iter().rev().collect() };
            for (a, b) in ordered {
                if up {
                    rewrite_lines(t, a - 1, b, |ls| {
                        let mut v = ls[1..].to_vec();
                        v.push(ls[0].clone());
                        v
                    }, 0);
                    // Carets in the block moved up one line.
                    shift_carets(t, a, b, -1);
                } else {
                    rewrite_lines(t, a, b + 1, |ls| {
                        let mut v = vec![ls[ls.len() - 1].clone()];
                        v.extend_from_slice(&ls[..ls.len() - 1]);
                        v
                    }, 0);
                    shift_carets(t, a, b, 1);
                }
            }
        }
        "edit.duplicateLineUp" | "edit.duplicateLineDown" => {
            let down = id.ends_with("Down");
            for (a, b) in line_blocks(t).into_iter().rev() {
                rewrite_lines(t, a, b, |ls| [ls, ls].concat(), 0);
                if down {
                    shift_carets(t, a, b, (b - a + 1) as isize);
                }
            }
        }
        "edit.toggleComment" | "edit.addComment" | "edit.removeComment" => {
            let prefix = format!("{comment} ");
            for (a, b) in line_blocks(t).into_iter().rev() {
                let lines: Vec<String> = (a..=b).map(|l| t.line(l)).collect();
                let all_commented = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with(comment));
                let remove = match id {
                    "edit.addComment" => false,
                    "edit.removeComment" => true,
                    _ => all_commented,
                };
                let min_indent = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
                let sels: Vec<((usize, usize), (usize, usize))> = t.selections.iter().map(|s| (t.pos_to_line_col(s.anchor), t.pos_to_line_col(s.head))).collect();
                let mut deltas = vec![0isize; lines.len()];
                let new: Vec<String> = lines
                    .iter()
                    .enumerate()
                    .map(|(i, l)| {
                        if l.trim().is_empty() {
                            return l.clone();
                        }
                        if remove {
                            let lead = l.len() - l.trim_start().len();
                            let rest = &l[lead..];
                            if let Some(r) = rest.strip_prefix(&prefix) {
                                deltas[i] = -(prefix.len() as isize);
                                format!("{}{}", &l[..lead], r)
                            } else if let Some(r) = rest.strip_prefix(comment) {
                                deltas[i] = -(comment.len() as isize);
                                format!("{}{}", &l[..lead], r)
                            } else {
                                l.clone()
                            }
                        } else {
                            deltas[i] = prefix.len() as isize;
                            format!("{}{}{}", &l[..min_indent], prefix, &l[min_indent..])
                        }
                    })
                    .collect();
                let start = t.rope().line_to_char(a);
                let end = t.line_col_to_pos(b, usize::MAX);
                t.selections = vec![Selection { anchor: start, head: end }];
                t.edit_selections(EditKind::Other, |_, _| new.join("\n"));
                let fix = |(l, c): (usize, usize)| -> usize {
                    if l >= a && l <= b {
                        let d = deltas[l - a];
                        let c = if (c as isize) < min_indent as isize { c } else { (c as isize + d).max(min_indent as isize) as usize };
                        t.line_col_to_pos(l, c)
                    } else {
                        t.line_col_to_pos(l, c)
                    }
                };
                t.selections = sels.into_iter().map(|(an, hd)| Selection { anchor: fix(an), head: fix(hd) }).collect();
            }
        }
        "edit.trimWhitespace" => {
            let text = t.text();
            let trimmed: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches([' ', '\t'])).collect();
            let new = trimmed.join("\n");
            if new != text {
                t.set_text(&new);
            }
        }
        _ => {}
    }
    t.break_undo_group();
}

fn shift_carets(t: &mut TextBuffer, a: usize, b: usize, delta: isize) {
    let sels: Vec<Selection> = t.selections.clone();
    t.selections = sels
        .into_iter()
        .map(|s| {
            let mv = |p: usize| {
                let (l, c) = t.pos_to_line_col(p);
                if l >= a && l <= b { t.line_col_to_pos((l as isize + delta) as usize, c) } else { p }
            };
            Selection { anchor: mv(s.anchor), head: mv(s.head) }
        })
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(text: &str, line: usize) -> TextBuffer {
        let mut t = TextBuffer::new(text);
        t.set_caret(t.line_col_to_pos(line, 0));
        t
    }

    #[test]
    fn move_and_duplicate() {
        let mut t = buf("a\nb\nc\n", 1);
        run(&mut t, "edit.moveLineUp", "//");
        assert_eq!(t.text(), "b\na\nc\n");
        assert_eq!(t.pos_to_line_col(t.primary().head).0, 0);
        run(&mut t, "edit.moveLineDown", "//");
        run(&mut t, "edit.moveLineDown", "//");
        assert_eq!(t.text(), "a\nc\nb\n");
        run(&mut t, "edit.moveLineDown", "//");
        assert_eq!(t.text(), "a\nc\nb\n", "last line stays");
        run(&mut t, "edit.duplicateLineDown", "//");
        assert_eq!(t.text(), "a\nc\nb\nb\n");
        assert_eq!(t.pos_to_line_col(t.primary().head).0, 3);
        t.undo();
        assert_eq!(t.text(), "a\nc\nb\n");
    }

    #[test]
    fn comment_indent_delete() {
        let mut t = buf("  x\n  y\n", 0);
        t.selections = vec![Selection { anchor: 0, head: t.line_col_to_pos(1, 1) }];
        run(&mut t, "edit.toggleComment", "//");
        assert_eq!(t.text(), "  // x\n  // y\n");
        run(&mut t, "edit.toggleComment", "//");
        assert_eq!(t.text(), "  x\n  y\n");
        run(&mut t, "edit.indentLine", "//");
        assert_eq!(t.text(), "    x\n    y\n"); // the file indents by 2
        run(&mut t, "edit.outdent", "//");
        assert_eq!(t.text(), "  x\n  y\n");
        let mut t = buf("a\nb\nc", 1);
        run(&mut t, "edit.deleteLine", "//");
        assert_eq!(t.text(), "a\nc");
        let mut t = buf("a\nb", 1);
        run(&mut t, "edit.deleteLine", "//");
        assert_eq!(t.text(), "a");
    }
}
