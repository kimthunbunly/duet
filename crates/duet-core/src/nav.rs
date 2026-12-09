//! Back / forward history of jumps (go to definition, search results, go to line, opening a
//! file), so Ctrl+Alt+← / → step back and forth like a browser. Ported from copane
//! `app/navHistory.ts`, minus the opening of files (the app's part).

use std::path::PathBuf;

/// The most spots kept to go back to; the oldest goes first.
pub const LIMIT: usize = 100;
/// Jumps from within this many rows of the last recorded spot (same file) aren't recorded.
pub const NEAR_ROWS: usize = 3;

pub const NOTHING_BACK: &str = "Nothing to go back to";
pub const NOTHING_FORWARD: &str = "Nothing to go forward to";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    /// 0-based.
    pub line: usize,
    /// 0-based, in chars.
    pub col: usize,
}

impl Location {
    pub fn new(path: impl Into<PathBuf>, line: usize, col: usize) -> Self {
        Self { path: path.into(), line, col }
    }
}

fn same(a: Option<&Location>, b: &Location) -> bool {
    a.is_some_and(|a| a.path == b.path && a.line.abs_diff(b.line) < NEAR_ROWS)
}

#[derive(Debug, Default, Clone)]
pub struct NavHistory {
    back: Vec<Location>,
    forward: Vec<Location>,
}

impl NavHistory {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call before jumping somewhere, with where the cursor is now. Not recorded when it is
    /// within 3 rows of the last spot in the same file; otherwise forward history is cleared.
    pub fn record(&mut self, from: Location) {
        if same(self.back.last(), &from) {
            return;
        }
        self.back.push(from);
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    /// The spot to go back to (None: show [`NOTHING_BACK`]). `current` (None when no file is
    /// open) goes on the forward stack, unfiltered.
    pub fn back(&mut self, current: Option<Location>) -> Option<Location> {
        let target = self.back.pop()?;
        if let Some(spot) = current {
            self.forward.push(spot);
        }
        Some(target)
    }

    /// The spot to go forward to (None: show [`NOTHING_FORWARD`]). `current` goes on the back
    /// stack, unfiltered and without the limit, as in copane.
    pub fn forward(&mut self, current: Option<Location>) -> Option<Location> {
        let target = self.forward.pop()?;
        if let Some(spot) = current {
            self.back.push(spot);
        }
        Some(target)
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    pub fn clear(&mut self) {
        self.back.clear();
        self.forward.clear();
    }

    /// Duet addition (copane keeps stale entries): a renamed file or folder moves its spots.
    pub fn rename_path(&mut self, from: &std::path::Path, to: &std::path::Path) {
        for spot in self.back.iter_mut().chain(self.forward.iter_mut()) {
            if let Ok(rest) = spot.path.strip_prefix(from) {
                spot.path = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            }
        }
    }

    /// Duet addition: drop spots in a deleted file or folder.
    pub fn remove_path(&mut self, path: &std::path::Path) {
        self.back.retain(|s| !s.path.starts_with(path));
        self.forward.retain(|s| !s.path.starts_with(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str, line: usize) -> Location {
        Location::new(path, line, 0)
    }

    #[test]
    fn back_then_forward_like_a_browser() {
        // copane's navigation test: at line 41, jump to gamma (line 8), back, forward.
        let mut h = NavHistory::new();
        h.record(at("/a.ts", 40));
        assert_eq!(h.back(Some(at("/a.ts", 7))), Some(at("/a.ts", 40)));
        assert_eq!(h.forward(Some(at("/a.ts", 40))), Some(at("/a.ts", 7)));
        assert_eq!(h.back(Some(at("/a.ts", 7))), Some(at("/a.ts", 40)));
        assert_eq!(h.back(Some(at("/a.ts", 40))), None);
        // A failed back pushes nothing; forward goes on to gamma, then runs out.
        assert_eq!(h.forward(None), Some(at("/a.ts", 7)));
        assert_eq!(h.forward(None), None);
    }

    #[test]
    fn nearby_jumps_are_not_recorded_and_a_new_jump_clears_forward() {
        let mut h = NavHistory::new();
        h.record(at("/a", 10));
        h.record(at("/a", 12)); // within 3 rows: skipped
        h.record(at("/b", 12)); // other file: recorded
        h.record(at("/b", 15)); // 3 rows away: recorded
        assert_eq!(h.back(None), Some(at("/b", 15)));
        assert!(h.can_go_back());
        assert!(!h.can_go_forward());
        assert_eq!(h.back(Some(at("/c", 0))), Some(at("/b", 12)));
        assert!(h.can_go_forward());
        h.record(at("/a", 11)); // near the top of back (/a:10): skipped, forward kept
        assert!(h.can_go_forward());
        h.record(at("/d", 1));
        assert!(!h.can_go_forward());
    }

    #[test]
    fn keeps_the_last_100() {
        let mut h = NavHistory::new();
        for i in 0..150 {
            h.record(at("/a", i * 10));
        }
        let mut n = 0;
        let mut last = None;
        while let Some(s) = h.back(None) {
            n += 1;
            last = Some(s);
        }
        assert_eq!(n, LIMIT);
        assert_eq!(last, Some(at("/a", 500)));
    }

    #[test]
    fn rename_and_delete_fix_up_paths() {
        let mut h = NavHistory::new();
        h.record(at("/p/src/a.rs", 1));
        h.record(at("/p/src/b.rs", 1));
        h.record(at("/p/other.rs", 1));
        h.rename_path(std::path::Path::new("/p/src"), std::path::Path::new("/p/lib"));
        h.remove_path(std::path::Path::new("/p/other.rs"));
        assert_eq!(h.back(None), Some(at("/p/lib/b.rs", 1)));
        assert_eq!(h.back(None), Some(at("/p/lib/a.rs", 1)));
        assert_eq!(h.back(None), None);
    }
}
