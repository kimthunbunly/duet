//! Back / forward through the places jumps took you (copane's `app/navHistory.ts`): go to
//! definition, references, problems, go to line, terminal links, the AI-turns list. Alt+← / Alt+→
//! (Ctrl+- / Ctrl+Shift+- as VS Code).

use super::{CopaneApp, Focus, NoticeKind};
use duet_core::buffers::BufKind;
use duet_core::nav::{self, Location};

impl CopaneApp {
    /// Where the caret is now, in a text tab.
    fn here(&self) -> Option<Location> {
        let b = self.buffers.active().filter(|b| b.kind == BufKind::Text)?;
        let (line, col) = b.text.pos_to_line_col(b.text.primary().head);
        Some(Location::new(b.path.clone(), line, col))
    }

    /// Call before jumping somewhere: remembers the current spot.
    pub(super) fn record_jump(&mut self) {
        if let Some(h) = self.here() {
            self.nav.record(h);
        }
    }

    pub(super) fn nav_back(&mut self) {
        let here = self.here();
        match self.nav.back(here) {
            Some(to) => self.go_to_spot(&to),
            None => self.notify(nav::NOTHING_BACK, NoticeKind::Info),
        }
    }

    pub(super) fn nav_forward(&mut self) {
        let here = self.here();
        match self.nav.forward(here) {
            Some(to) => self.go_to_spot(&to),
            None => self.notify(nav::NOTHING_FORWARD, NoticeKind::Info),
        }
    }

    /// Open a remembered spot (not itself a jump to remember).
    fn go_to_spot(&mut self, to: &Location) {
        if !self.fs.is_file(&to.path) {
            let rel = to.path.strip_prefix(&self.root).unwrap_or(&to.path).display().to_string();
            return self.notify(format!("{rel} is no longer there"), NoticeKind::Warn);
        }
        if self.buffers.active().is_none_or(|b| b.path != to.path) {
            self.open_file(&to.path);
        }
        if let Some(b) = self.buffers.active_mut()
            && b.path == to.path
        {
            let pos = b.text.line_col_to_pos(to.line, to.col);
            b.text.set_caret(pos);
            self.rv.reveal = true;
            self.focus = Focus::Editor;
        }
    }
}
