//! Format Document and format on save (copane's `formatDocument`): a chain of formatters
//! (`duet_core::format::choose`): the project's Prettier, bun fmt, the language server. A step
//! that can't handle the file passes to the next; an error stops with a notice. Prettier and bun
//! fmt run on a thread (they can take seconds); the language server answers through `lsp_tick`.

use super::{CopaneApp, NoticeKind};
use duet_core::buffers::{BufKind, BufferId};
use duet_core::format::{self, FormatError, Formatter};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

pub struct FormatJob {
    buf: BufferId,
    path: PathBuf,
    /// The text and its version when formatting began: results for older text are dropped.
    before: String,
    version: u64,
    steps: VecDeque<Formatter>,
    current: Option<Formatter>,
    /// Save once formatting is done (format on save).
    save: bool,
    /// Format on save: only errors are shown.
    quiet: bool,
    rx: Option<Receiver<Result<String, FormatError>>>,
}

impl CopaneApp {
    /// Format the active file. Returns true when a job started (with `save`, the save follows it).
    pub(super) fn start_format(&mut self, save: bool, quiet: bool) -> bool {
        if self.fmt_job.is_some() {
            return false;
        }
        // Formatters run on this machine; a server's files are saved as they are.
        if !self.fs.is_local() {
            if !quiet {
                self.notify("Formatting files on a server isn't supported yet", NoticeKind::Info);
            }
            return false;
        }
        let Some(b) = self.buffers.active().filter(|b| b.kind == BufKind::Text) else {
            if !quiet {
                self.notify(format::NO_FILE_OPEN, NoticeKind::Warn);
            }
            return false;
        };
        let (buf, path, before, version) = (b.id, b.path.clone(), b.text.text(), b.text.version);
        let lsp = self.lsp.mgr.has_server(&path);
        let steps = format::choose(&path, &self.root, self.config.editor.formatter, lsp).into();
        self.fmt_job = Some(FormatJob { buf, path, before, version, steps, current: None, save, quiet, rx: None });
        self.format_next();
        true
    }

    /// Run the chain's next step, or end with "No formatter for this file".
    fn format_next(&mut self) {
        let Some(mut job) = self.fmt_job.take() else { return };
        let Some(step) = job.steps.pop_front() else {
            let msg = format::no_formatter_notice(self.config.editor.formatter);
            return self.format_done(job, Some((msg.to_string(), NoticeKind::Warn)));
        };
        match &step {
            Formatter::Lsp => {
                self.lsp_sync();
                let indent = self.buffers.by_id(job.buf).map(|b| b.text.indent).unwrap_or_default();
                match self.lsp.mgr.formatting(&job.path, indent.width as u32, !indent.tabs) {
                    Some(rid) => {
                        self.lsp.pending.insert(rid, super::lsp::Pending::Format);
                        job.current = Some(step);
                        self.fmt_job = Some(job);
                    }
                    None => {
                        self.fmt_job = Some(job);
                        self.format_next();
                    }
                }
            }
            Formatter::Prettier(_) | Formatter::BunFmt => {
                let (tx, rx) = std::sync::mpsc::channel();
                let (f, path, text, root, ctx) = (step.clone(), job.path.clone(), job.before.clone(), self.root.clone(), self.ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(format::run(&f, &path, &text, &root));
                    ctx.request_repaint();
                });
                job.rx = Some(rx);
                job.current = Some(step);
                self.fmt_job = Some(job);
            }
        }
    }

    /// Every frame: a Prettier or bun fmt result.
    pub(super) fn format_tick(&mut self) {
        let Some(rx) = self.fmt_job.as_ref().and_then(|j| j.rx.as_ref()) else { return };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(FormatError::Failed("the formatter stopped".into())),
        };
        if let Some(j) = &mut self.fmt_job {
            j.rx = None;
        }
        self.format_result(result);
    }

    /// The language server's answer (`None`: it can't format this file).
    pub(super) fn format_lsp_result(&mut self, edits: Option<Vec<duet_lsp::TextEdit>>) {
        let Some(job) = &self.fmt_job else { return };
        let result = match edits {
            Some(e) => Ok(duet_lsp::apply_text_edits(&job.before, &e)),
            None => Err(FormatError::NoParser),
        };
        self.format_result(result);
    }

    fn format_result(&mut self, result: Result<String, FormatError>) {
        let Some(job) = self.fmt_job.take() else { return };
        let step = job.current.clone().unwrap_or(Formatter::Lsp);
        match result {
            Err(FormatError::NoParser) => {
                self.fmt_job = Some(job);
                self.format_next();
            }
            Err(FormatError::Failed(m)) => self.format_done(job, Some((format::error_notice(&step, &m), NoticeKind::Error))),
            Ok(out) => {
                // The text changed while the formatter ran: don't overwrite those edits.
                let Some(b) = self.buffers.by_id_mut(job.buf).filter(|b| b.text.version == job.version) else {
                    return self.format_done(job, None);
                };
                let notice = match format::formatted_text(&job.before, &out) {
                    None => (format::ALREADY_FORMATTED.to_string(), NoticeKind::Info),
                    Some(after) => {
                        b.text.set_text(&after);
                        let undo = self.keymap.shortcut_for("edit.undo").unwrap_or_else(|| "Ctrl+Z".into());
                        (format::formatted_notice(&step).replace("Ctrl+Z", &undo), NoticeKind::Info)
                    }
                };
                self.format_done(job, Some(notice));
            }
        }
    }

    fn format_done(&mut self, job: FormatJob, notice: Option<(String, NoticeKind)>) {
        if let Some((msg, kind)) = notice
            && (!job.quiet || kind == NoticeKind::Error)
        {
            self.notify(msg, kind);
        }
        if job.save {
            self.save_asking(job.buf);
        }
    }
}
