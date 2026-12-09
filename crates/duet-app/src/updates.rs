//! Auto-update (copane's `app/autoUpdate.ts`): checks the GitHub releases a day after the last
//! check (and every 6 hours while running), installs in place in `auto` mode, and shows
//! "⟳ Update installed: restart" or "⬆ <tag>: install" in the status bar. One per process: every
//! project tab shows the same state.

use duet_core::config::UpdateMode;
use duet_core::update::{self, AutoUpdate, UpdateOutcome, Updater};
use std::sync::Mutex;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The latest outcome worth showing, and a message for "Install the latest Duet release".
static STATE: Mutex<(Option<UpdateOutcome>, Option<String>)> = Mutex::new((None, None));

/// Start the background checks; keep the handle alive for as long as the app runs.
pub fn start(mode: UpdateMode, ctx: &egui::Context) -> AutoUpdate {
    let updater = Updater::new(VERSION);
    if let Some(t) = &updater.target {
        // An old copy left by an earlier install.
        update::cleanup_leftovers(t);
    }
    let ctx = ctx.clone();
    updater.start(mode, move |outcome| {
        STATE.lock().unwrap().0 = Some(outcome);
        ctx.request_repaint();
    })
}

/// `app.installUpdate`: check now (no daily limit) and install a newer release.
pub fn check_now(ctx: &egui::Context) {
    let ctx = ctx.clone();
    Updater::new(VERSION).spawn_check_now(move |outcome| {
        let mut s = STATE.lock().unwrap();
        s.1 = Some(outcome.message(VERSION));
        s.0 = outcome.status_text().is_some().then_some(outcome);
        ctx.request_repaint();
    });
}

/// The status bar item: its text, and whether a click restarts (else it installs).
pub fn status() -> Option<(String, bool)> {
    let s = STATE.lock().unwrap();
    let o = s.0.as_ref()?;
    Some((o.status_text()?, matches!(o, UpdateOutcome::Installed(_))))
}

/// A finished "Install the latest Duet release", to show once.
pub fn take_message() -> Option<String> {
    STATE.lock().unwrap().1.take()
}
