//! Tab strips short of room: tabs shrink to their icon so the active one keeps its title.

/// Which tabs show only their icon, given each tab's full and icon-only width (gaps included).
/// The tabs farthest from the active one shrink first; the active one never does.
pub fn compact_tabs(full: &[f32], compact: &[f32], active: Option<usize>, room: f32) -> Vec<bool> {
    let mut out = vec![false; full.len()];
    let mut total: f32 = full.iter().sum();
    let mut order: Vec<usize> = (0..full.len()).filter(|i| Some(*i) != active).collect();
    order.sort_by_key(|i| std::cmp::Reverse(i.abs_diff(active.unwrap_or(0))));
    for i in order {
        if total <= room {
            break;
        }
        if compact[i] < full[i] {
            total -= full[i] - compact[i];
            out[i] = true;
        }
    }
    out
}

/// How far to shift a strip whose tabs still don't fit: the active tab sits mid-strip, so its
/// neighbours on both sides stay in reach.
pub fn strip_offset(widths: &[f32], active: usize, room: f32) -> f32 {
    let total: f32 = widths.iter().sum();
    let before: f32 = widths.iter().take(active).sum();
    let center = before + widths.get(active).copied().unwrap_or(0.0) / 2.0;
    (center - room / 2.0).clamp(0.0, (total - room).max(0.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_stay_while_there_is_room() {
        assert_eq!(compact_tabs(&[100.0; 3], &[30.0; 3], Some(1), 300.0), [false; 3]);
    }

    #[test]
    fn the_farthest_tabs_shrink_first() {
        assert_eq!(compact_tabs(&[100.0; 4], &[30.0; 4], Some(3), 300.0), [true, true, false, false]);
        assert_eq!(compact_tabs(&[100.0; 4], &[30.0; 4], Some(0), 340.0), [false, false, false, true]);
    }

    #[test]
    fn the_active_tab_never_shrinks() {
        assert_eq!(compact_tabs(&[100.0; 3], &[30.0; 3], Some(1), 10.0), [true, false, true]);
        assert_eq!(compact_tabs(&[], &[], None, 10.0), Vec::<bool>::new());
    }

    #[test]
    fn an_overfull_strip_shows_the_active_tab() {
        let w = [30.0, 30.0, 30.0, 100.0, 30.0];
        assert_eq!(strip_offset(&w, 0, 120.0), 0.0);
        assert_eq!(strip_offset(&w, 3, 120.0), 80.0);
        assert_eq!(strip_offset(&w, 4, 120.0), 100.0);
        assert_eq!(strip_offset(&w, 4, 500.0), 0.0);
    }
}
