//! Fuzzy file matching, scoring as copane's `files/fuzzy.ts`.

#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyMatch {
    pub index: usize,
    pub score: f64,
    /// Char indices into the item that matched, for highlighting.
    pub positions: Vec<usize>,
}

fn is_boundary(s: &[char], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = s[i - 1];
    "/\\_-. ".contains(prev) || (s[i].is_ascii_uppercase() && prev.is_ascii_lowercase())
}

/// Subsequence match with bonuses for word/path boundaries, consecutive runs and matches in the
/// file name. `None` when the query is not a subsequence.
#[allow(clippy::needless_range_loop)]
pub fn fuzzy_score(query: &str, item: &str) -> Option<(f64, Vec<usize>)> {
    if query.is_empty() {
        return Some((0.0, vec![]));
    }
    let q: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    let orig: Vec<char> = item.chars().collect();
    let s: Vec<char> = orig.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let name_start = orig.iter().rposition(|&c| c == '/' || c == '\\').map_or(0, |i| i + 1);
    let mut positions = Vec::with_capacity(q.len());
    let mut score = 0.0;
    let mut si = 0usize;
    let mut prev: isize = -2;
    for &ch in &q {
        let mut found: Option<usize> = None;
        for j in si..s.len() {
            if s[j] != ch {
                continue;
            }
            if found.is_none() {
                found = Some(j);
            }
            if j as isize == prev + 1 || is_boundary(&orig, j) {
                found = Some(j);
                break;
            }
        }
        let found = found?;
        let mut bonus = 1.0;
        if found as isize == prev + 1 {
            bonus += 5.0;
        }
        if is_boundary(&orig, found) {
            bonus += 8.0;
        }
        if found >= name_start {
            bonus += 3.0;
        }
        bonus -= f64::min(3.0, (found - si) as f64 * 0.1);
        score += bonus;
        positions.push(found);
        prev = found as isize;
        si = found + 1;
    }
    score -= orig.len() as f64 * 0.05;
    let name: String = s[name_start..].iter().collect();
    let qs: String = q.iter().collect();
    if name.starts_with(&qs) {
        score += 15.0;
    }
    Some((score, positions))
}

/// The best `limit` matches, best first (ties: alphabetical).
pub fn fuzzy_filter<S: AsRef<str>>(query: &str, items: &[S], limit: usize) -> Vec<FuzzyMatch> {
    let mut out: Vec<FuzzyMatch> = items
        .iter()
        .enumerate()
        .filter_map(|(index, it)| fuzzy_score(query, it.as_ref()).map(|(score, positions)| FuzzyMatch { index, score, positions }))
        .collect();
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| items[a.index].as_ref().cmp(items[b.index].as_ref()))
    });
    out.truncate(limit);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsequence_required() {
        assert!(fuzzy_score("xyz", "src/main.ts").is_none());
        assert!(fuzzy_score("smt", "src/main.ts").is_some());
    }

    #[test]
    fn file_name_prefix_wins() {
        let items = ["src/app/StatusBar.tsx", "src/editor/BufferStore.ts", "test/buffer.test.ts"];
        let r = fuzzy_filter("buffer", &items, 10);
        // Both file names start with the query; the shorter path wins (as in copane).
        assert_eq!(items[r[0].index], "test/buffer.test.ts");
        assert_eq!(items[r[1].index], "src/editor/BufferStore.ts");
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn boundaries_and_positions() {
        let (_, pos) = fuzzy_score("sb", "src/app/StatusBar.tsx").unwrap();
        assert_eq!(pos, vec![0, 14]);
        let (_, pos) = fuzzy_score("sbar", "src/app/StatusBar.tsx").unwrap();
        // "s" at src, "b" at Bar (camel boundary), then the run "ar".
        assert_eq!(pos, vec![0, 14, 15, 16]);
    }
}
