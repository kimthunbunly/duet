//! A server project's connection: noticing it's lost, connecting again in the background (ssh
//! asks nothing then: keys from the agent, or no passphrase), and picking up after a reconnect.
//! When ssh needs a passphrase, Reconnect (the status bar, or the palette) opens the connect
//! dialog, which can ask. Open tabs and unsaved edits stay throughout; saving fails with a clear
//! message until the connection is back.

use super::{CopaneApp, NoticeKind, ProjectReq};
use duet_core::pfs::ProjectFs;
use duet_core::remote::{self, RemoteFs};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// The connection is lost: when to try again, and a try under way.
pub(super) struct Lost {
    tries: u32,
    next: Instant,
    job: Option<Receiver<Result<RemoteFs, String>>>,
    pub(super) last_error: Option<String>,
}

/// Waits between tries: 3 s, doubling, at most a minute.
fn backoff(tries: u32) -> Duration {
    Duration::from_secs((3u64 << tries.min(5)).min(60))
}

impl CopaneApp {
    /// Every frame: notice a lost connection, and try to get it back.
    pub(super) fn link_tick(&mut self, ctx: &egui::Context) {
        let Some(fs) = self.remote.clone() else { return };
        let host = fs.host().unwrap_or_default().to_string();
        if self.lost.is_none() {
            if fs.connected() {
                return;
            }
            self.notify(
                format!("Lost the connection to {host}. Reconnecting… Your tabs and unsaved edits stay; save once it's back."),
                NoticeKind::Error,
            );
            self.lost = Some(Lost { tries: 0, next: Instant::now() + Duration::from_secs(1), job: None, last_error: None });
        }
        let lost = self.lost.as_mut().expect("set above");
        if let Some(rx) = &lost.job {
            match rx.try_recv() {
                Ok(Ok(fresh)) => return self.reconnected(&fresh, ctx),
                Ok(Err(e)) => {
                    lost.job = None;
                    lost.tries += 1;
                    lost.next = Instant::now() + backoff(lost.tries);
                    lost.last_error = Some(e);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => lost.job = None,
            }
        }
        let now = Instant::now();
        if now < lost.next {
            ctx.request_repaint_after(lost.next - now);
            return;
        }
        // No questions here: ssh in batch mode fails fast when it would need a passphrase.
        let (tx, rx) = channel();
        let ctx2 = ctx.clone();
        std::thread::spawn(move || {
            let r = remote::connect(&host, &|_| {}, None).map_err(|e| e.to_string());
            let _ = tx.send(r);
            ctx2.request_repaint();
        });
        lost.job = Some(rx);
    }

    /// Connected again (in the background, or through the dialog): the project takes the new
    /// connection, and what ran over the old one starts again.
    pub fn reconnected(&mut self, fresh: &RemoteFs, ctx: &egui::Context) {
        let Some(fs) = self.remote.clone() else { return };
        fs.adopt(fresh);
        self.lost = None;
        let root = self.root.clone();
        self.watcher = crate::watcher::FileWatcher::start(&self.fs, &root, ctx.clone()).ok();
        self.lsp.mgr.shutdown();
        self.lsp = super::lsp::LspState::new(&self.fs, &root, &self.config, ctx);
        // The repository is found again, off the UI thread (the git panel's rescan does it).
        self.git = super::git::GitState::new(&self.fs, &root, None, ctx, self.config.git.scan_depth, self.config.git.detect_submodules);
        self.tree.refresh_all();
        self.forget_file_list();
        let host = fs.host().unwrap_or_default().to_string();
        self.notify(format!("Reconnected to {host}. Terminals that were running there ended: open them again from +."), NoticeKind::Info);
    }

    /// Reconnect now, through the dialog (it can ask for a passphrase).
    pub(super) fn reconnect_command(&mut self) {
        match self.remote.as_ref().and_then(|fs| fs.host().map(str::to_string)) {
            Some(host) => self.project_req = Some(ProjectReq::Reconnect(host)),
            None => self.notify("This project's files are on this machine", NoticeKind::Info),
        }
    }

    /// For the status bar: the host whose connection is lost, and why the last try failed.
    pub(super) fn lost_link(&self) -> Option<(String, Option<String>)> {
        let lost = self.lost.as_ref()?;
        let host = self.remote.as_ref().and_then(|fs| fs.host().map(str::to_string))?;
        Some((host, lost.last_error.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::backoff;
    use std::time::Duration;

    #[test]
    fn tries_slow_down_to_a_minute() {
        assert_eq!(backoff(0), Duration::from_secs(3));
        assert_eq!(backoff(1), Duration::from_secs(6));
        assert_eq!(backoff(4), Duration::from_secs(48));
        assert_eq!(backoff(5), Duration::from_secs(60));
        assert_eq!(backoff(30), Duration::from_secs(60));
    }
}
