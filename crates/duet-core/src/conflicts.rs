//! Merge-conflict blocks in a file (copane's `editor/conflicts.ts`):
//! `<<<<<<< current [||||||| base] ======= incoming >>>>>>>`.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conflict {
    /// Line of `<<<<<<<`.
    pub start: usize,
    /// Line of `|||||||` (diff3 style).
    pub base: Option<usize>,
    /// Line of `=======`.
    pub mid: usize,
    /// Line of `>>>>>>>`.
    pub end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Current,
    Incoming,
    Both,
}

pub fn find_conflicts(text: &str) -> Vec<Conflict> {
    if !text.contains("<<<<<<<") {
        return vec![];
    }
    let mut out = vec![];
    let mut open: Option<(usize, Option<usize>, Option<usize>)> = None;
    for (i, l) in text.split('\n').enumerate() {
        if l.starts_with("<<<<<<<") {
            open = Some((i, None, None));
        } else if let Some((s, base, mid)) = &mut open {
            if l.starts_with("|||||||") && mid.is_none() {
                *base = Some(i);
            } else if l.starts_with("=======") && mid.is_none() {
                *mid = Some(i);
            } else if l.starts_with(">>>>>>>")
                && let Some(m) = *mid
            {
                out.push(Conflict { start: *s, base: *base, mid: m, end: i });
                open = None;
            }
        }
    }
    out
}

/// The text with one conflict replaced by the chosen side(s).
pub fn resolve(text: &str, c: &Conflict, side: Side) -> String {
    let mut lines: Vec<&str> = text.split('\n').collect();
    let current: Vec<&str> = lines[c.start + 1..c.base.unwrap_or(c.mid)].to_vec();
    let incoming: Vec<&str> = lines[c.mid + 1..c.end].to_vec();
    let keep = match side {
        Side::Current => current,
        Side::Incoming => incoming,
        Side::Both => [current, incoming].concat(),
    };
    lines.splice(c.start..=c.end, keep);
    lines.join("\n")
}

/// The conflict containing `line`, or the next one after it.
pub fn conflict_at(list: &[Conflict], line: usize) -> Option<&Conflict> {
    list.iter().find(|c| line >= c.start && line <= c.end).or_else(|| list.iter().find(|c| c.start > line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts() {
        let t = "a\n<<<<<<< HEAD\nmine\n=======\ntheirs\n>>>>>>> b\nz";
        let cs = find_conflicts(t);
        assert_eq!(cs, vec![Conflict { start: 1, base: None, mid: 3, end: 5 }]);
        assert_eq!(resolve(t, &cs[0], Side::Current), "a\nmine\nz");
        assert_eq!(resolve(t, &cs[0], Side::Incoming), "a\ntheirs\nz");
        assert_eq!(resolve(t, &cs[0], Side::Both), "a\nmine\ntheirs\nz");
        assert_eq!(conflict_at(&cs, 0), Some(&cs[0]));
        let d3 = "<<<<<<< a\nx\n||||||| base\no\n=======\ny\n>>>>>>> b";
        assert_eq!(resolve(d3, &find_conflicts(d3)[0], Side::Current), "x");
    }
}
