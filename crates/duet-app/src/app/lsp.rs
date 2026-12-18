//! Language servers in the app (copane's `lsp/` UI side): keeps the servers in step with the
//! open buffers, shows problems (squiggles, the message after the line, the Problems list),
//! completion, hover, signature help, go to definition, references, rename, code actions,
//! formatting (also on save) and symbols. The client itself is `duet-lsp`.

use super::{CopaneApp, Focus, Modal, NoticeKind};
use crate::editor_view::{Decorations, Diag, DiagSet, severity_color};
use crate::style::{self, c, icon};
use duet_core::buffers::{Buffer, BufferId};
use duet_core::fuzzy::fuzzy_filter;
use duet_core::text::{EditKind, TextBuffer};
use duet_core::theme::ui as col;
use duet_lsp::positions::{char_to_utf16, utf16_to_char, word_before};
use duet_lsp::{
    CodeAction, CompletionItem, Diagnostic, FileEdits, LspEvent, LspManager, LspResponse, Position, Range, RequestId, Severity, SignatureInfo, SymbolEntry, TextEdit, apply_text_edits,
    sort_code_actions, strip_code_fences,
};
use egui::{Align2, Event, FontId, Frame, Key, Margin, Modifiers, Pos2, Rect, RichText, Sense, Stroke, vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};


pub(super) enum Pending {
    Completion { buf: BufferId },
    Hover { buf: BufferId, pos: usize, anchor: Pos2, mouse: bool },
    Signature { buf: BufferId },
    Definition,
    References { word: String },
    Rename,
    Actions { path: PathBuf, organize: bool },
    Resolve { path: PathBuf },
    /// A step of the format chain (`fmt_job`).
    Format,
    Symbols,
    WsSymbols,
    Exec,
    /// The file's symbols for the breadcrumbs' symbol path.
    Crumbs { path: PathBuf, version: u64 },
}

pub struct Completion {
    buf: BufferId,
    /// Where the word being completed starts (char position).
    start: usize,
    items: Vec<CompletionItem>,
    shown: Vec<usize>,
    selected: usize,
    incomplete: bool,
}

pub struct Popup {
    buf: BufferId,
    pos: usize,
    anchor: Pos2,
    diags: Vec<(u8, String)>,
    text: Option<String>,
    mouse: bool,
    rect: Option<Rect>,
    /// The buffer's version when it opened: an edit closes it.
    version: u64,
}

/// A row of the problems / references / symbols dialogs.
#[derive(Clone)]
pub struct LocRow {
    pub label: String,
    pub hint: String,
    /// The severity colour (problems), or 0.
    pub sev: u8,
    pub glyph: &'static str,
    pub path: PathBuf,
    pub at: Position,
}

pub struct LspState {
    pub mgr: LspManager,
    synced: HashMap<BufferId, (PathBuf, u64)>,
    pub(super) pending: HashMap<RequestId, Pending>,
    pub completion: Option<Completion>,
    pub popup: Option<Popup>,
    pub signature: Option<(BufferId, SignatureInfo)>,
    dwell: Option<(BufferId, usize, Instant, bool)>,
    diag_gen: u64,
    diag_cache: HashMap<BufferId, (u64, u64, Option<DiagSet>)>,
    /// The active file's symbols, for the breadcrumbs (path, text version, symbols).
    pub crumbs: Option<(PathBuf, u64, Vec<SymbolEntry>)>,
    /// Asked (or waiting to ask) for the breadcrumbs' symbols: path, version, since, sent.
    crumbs_wanted: Option<(PathBuf, u64, Instant, bool)>,
}

impl LspState {
    /// `on`: false for a project whose files aren't on this machine (servers run here).
    /// Language servers run where the files are: here, or on the server over ssh.
    pub fn new(fs: &duet_core::pfs::Fs, root: &Path, config: &duet_core::config::Config, ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        let wake = move || ctx.request_repaint();
        Self {
            mgr: if fs.is_local() { LspManager::new(root, config.lsp.clone(), wake) } else { LspManager::new_remote(fs.clone(), root, config.lsp.clone(), wake) },
            synced: HashMap::new(),
            pending: HashMap::new(),
            completion: None,
            popup: None,
            signature: None,
            dwell: None,
            diag_gen: 0,
            diag_cache: HashMap::new(),
            crumbs: None,
            crumbs_wanted: None,
        }
    }
}

// ---- positions and edits ----

pub fn to_lsp(t: &TextBuffer, pos: usize) -> Position {
    let (l, c) = t.pos_to_line_col(pos);
    Position::new(l as u32, char_to_utf16(&t.line(l), c))
}

pub fn from_lsp(t: &TextBuffer, p: Position) -> usize {
    let l = (p.line as usize).min(t.len_lines().saturating_sub(1));
    t.line_col_to_pos(l, utf16_to_char(&t.line(l), p.character).min(t.line_len(l)))
}

/// Apply LSP edits as one undo step, keeping the caret on its line (shifted by lines added or
/// removed above it).
fn apply_to_buffer(b: &mut Buffer, edits: &[TextEdit]) -> bool {
    let text = b.text.text();
    let new = apply_text_edits(&text, edits);
    if new == text {
        return false;
    }
    let (cl, cc) = b.text.pos_to_line_col(b.text.primary().head);
    let mut shift: isize = 0;
    for e in edits.iter().filter(|e| (e.range.end.line as usize) < cl) {
        shift += e.new_text.matches('\n').count() as isize - (e.range.end.line - e.range.start.line) as isize;
    }
    b.text.set_text(&new);
    let line = ((cl as isize + shift).max(0) as usize).min(b.text.len_lines().saturating_sub(1));
    let pos = b.text.line_col_to_pos(line, cc.min(b.text.line_len(line)));
    b.text.set_caret(pos);
    true
}

/// Hover markdown as plain text: no heading marks, rules or backticks.
fn plain_markdown(md: &str) -> String {
    let mut out: Vec<String> = vec![];
    for line in md.lines() {
        let t = line.trim_end();
        if t.chars().all(|c| c == '-' || c == '*' || c == '_') && t.len() >= 3 {
            if out.last().is_some_and(|l| !l.is_empty()) {
                out.push(String::new());
            }
            continue;
        }
        let t = t.trim_start_matches('#').trim_start_matches(' ');
        let t = if line.starts_with('#') { t } else { line.trim_end() };
        out.push(t.replace('`', ""));
    }
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out.join("\n")
}

fn sev_num(s: Severity) -> u8 {
    match s {
        Severity::Error => 1,
        Severity::Warning => 2,
        _ => 3,
    }
}

/// Codicon for an LSP CompletionItemKind / SymbolKind.
fn kind_glyph(kind: u32, symbol: bool) -> &'static str {
    let k = if symbol {
        // SymbolKind → the nearest CompletionItemKind.
        match kind {
            1 => 17,
            2..=4 => 9,
            5 => 7,
            6 => 2,
            7 => 10,
            8 => 5,
            9 => 4,
            10 => 13,
            11 => 8,
            12 => 3,
            13 => 6,
            14 => 21,
            22 => 20,
            23 => 22,
            24 => 23,
            25 => 24,
            26 => 25,
            _ => 1,
        }
    } else {
        kind
    };
    match k {
        2..=4 => "\u{ea8c}",
        5 => "\u{eb5f}",
        6 => "\u{ea88}",
        7 => "\u{eb5b}",
        8 => "\u{eb61}",
        9 => "\u{ea8b}",
        10 => "\u{eb65}",
        13 => "\u{ea95}",
        14 => "\u{eb62}",
        15 => "\u{eb66}",
        17 => "\u{eb60}",
        20 => "\u{eb5e}",
        21 => "\u{eb5d}",
        22 => "\u{ea91}",
        23 => "\u{ea86}",
        24 => "\u{eb64}",
        25 => "\u{ea92}",
        _ => "\u{eb63}",
    }
}

fn kind_color(kind: u32) -> egui::Color32 {
    match kind {
        2..=4 => c(col::ICON_PURPLE),
        5 | 10 => c(col::ICON_BLUE),
        7 | 8 | 22 | 13 => c(col::ICON_YELLOW),
        14 => c(col::DIM),
        _ => c(col::ICON_CYAN),
    }
}

impl CopaneApp {
    // ---- per frame ----

    /// Send open / changed / closed buffers to the servers.
    pub(super) fn lsp_sync(&mut self) {
        let l = &mut self.lsp;
        for b in self.buffers.list().iter().filter(|b| b.kind == duet_core::buffers::BufKind::Text) {
            match l.synced.get(&b.id) {
                None => {
                    l.mgr.open(&b.path, None, &b.text.text());
                    l.synced.insert(b.id, (b.path.clone(), b.text.version));
                }
                Some((_, v)) if *v != b.text.version => {
                    l.mgr.change(&b.path, &b.text.text());
                    l.synced.insert(b.id, (b.path.clone(), b.text.version));
                }
                _ => {}
            }
        }
        let buffers = &self.buffers;
        let mgr = &mut l.mgr;
        l.synced.retain(|id, (p, _)| {
            let keep = buffers.by_id(*id).is_some();
            if !keep {
                mgr.close(p);
            }
            keep
        });
    }

    pub(super) fn lsp_tick(&mut self) {
        self.lsp_sync();
        for ev in self.lsp.mgr.poll() {
            self.lsp_event(ev);
        }
        self.refilter_completion();
        // Signature help and the hover popup belong to the buffer they were asked in.
        let active = self.buffers.active_id();
        if self.lsp.signature.as_ref().is_some_and(|(b, _)| Some(*b) != active) {
            self.lsp.signature = None;
        }
        if self.lsp.popup.as_ref().is_some_and(|p| Some(p.buf) != active || self.buf_version(p.buf) != p.version) {
            self.lsp.popup = None;
        }
        self.crumbs_tick();
    }

    /// Ask for the active file's symbols when its text settles (not on every edit: each ask
    /// makes the server send the whole file's symbols).
    fn crumbs_tick(&mut self) {
        let Some(b) = self.buffers.active() else { return };
        let (path, version) = (b.path.clone(), b.text.version);
        if self.lsp.crumbs.as_ref().is_some_and(|(p, v, _)| *p == path && *v == version) {
            return;
        }
        match &self.lsp.crumbs_wanted {
            Some((p, v, _, true)) if *p == path && *v == version => {}
            Some((p, v, at, false)) if *p == path && *v == version => {
                let wait = Duration::from_millis(600);
                if at.elapsed() < wait {
                    self.ctx.request_repaint_after(wait - at.elapsed());
                    return;
                }
                match self.lsp.mgr.document_symbols(&path) {
                    Some(rid) => {
                        self.lsp.pending.insert(rid, Pending::Crumbs { path: path.clone(), version });
                        self.lsp.crumbs_wanted = Some((path, version, Instant::now(), true));
                    }
                    // No language server: no symbol path (as copane).
                    None => {
                        self.lsp.crumbs = Some((path, version, vec![]));
                        self.lsp.crumbs_wanted = None;
                    }
                }
            }
            _ => {
                self.lsp.crumbs_wanted = Some((path, version, Instant::now(), false));
                self.ctx.request_repaint_after(Duration::from_millis(620));
            }
        }
    }

    /// Names of the symbols around the caret, outermost first (empty: none known).
    pub(super) fn symbol_path(&self) -> Vec<String> {
        let Some(b) = self.buffers.active() else { return vec![] };
        let Some((p, _, syms)) = &self.lsp.crumbs else { return vec![] };
        if *p != b.path || syms.is_empty() {
            return vec![];
        }
        duet_lsp::symbol_path_at(syms, to_lsp(&b.text, b.text.primary().head))
    }

    fn lsp_event(&mut self, ev: LspEvent) {
        match ev {
            LspEvent::Diagnostics { .. } => self.lsp.diag_gen += 1,
            LspEvent::Response { id, result, .. } => {
                let Some(p) = self.lsp.pending.remove(&id) else { return };
                self.lsp_response(p, result);
            }
            LspEvent::ApplyEdit { label, edits } => {
                let n = self.apply_workspace_edit(edits);
                if n > 0 {
                    self.notify(format!("{}: changed {n} file{}", label.unwrap_or_else(|| "Language server".into()), if n == 1 { "" } else { "s" }), NoticeKind::Info);
                }
            }
            LspEvent::Missing { filetype, hint } => self.notify(format!("No {filetype} language server. {hint}"), NoticeKind::Info),
            LspEvent::ServerFailed { message, .. } => self.notify(message, NoticeKind::Warn),
            LspEvent::ServerExited { message, restarting: false, .. } => self.notify(message, NoticeKind::Warn),
            _ => {}
        }
    }

    fn lsp_response(&mut self, p: Pending, result: Result<LspResponse, String>) {
        let r = match result {
            Ok(r) => r,
            Err(e) => {
                match p {
                    Pending::Completion { .. } | Pending::Hover { .. } | Pending::Signature { .. } | Pending::WsSymbols => {}
                    // A server that can't format: the chain goes on.
                    Pending::Format => self.format_lsp_result(None),
                    _ => self.notify(e, NoticeKind::Warn),
                }
                return;
            }
        };
        match (p, r) {
            (Pending::Completion { buf }, LspResponse::Completion(list)) => {
                let Some(b) = self.buffers.active().filter(|b| b.id == buf) else { return };
                let head = b.text.primary().head;
                let (line, col) = b.text.pos_to_line_col(head);
                let (start_col, _) = word_before(&b.text.line(line), col);
                let start = b.text.line_col_to_pos(line, start_col);
                let mut items = list.items;
                items.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
                self.lsp.completion = Some(Completion { buf, start, items, shown: vec![], selected: 0, incomplete: list.is_incomplete });
                self.refilter_completion();
            }
            (Pending::Hover { buf, pos, anchor, mouse }, LspResponse::Hover(md)) => {
                let diags = self.diags_at(buf, pos);
                let text = md.map(|m| plain_markdown(&strip_code_fences(&m))).filter(|t| !t.trim().is_empty());
                if text.is_none() && diags.is_empty() {
                    if !mouse {
                        self.notify("No information here", NoticeKind::Info);
                    }
                    return;
                }
                self.lsp.popup = Some(Popup { buf, pos, anchor, diags, text, mouse, rect: None, version: self.buf_version(buf) });
            }
            (Pending::Signature { buf }, LspResponse::SignatureHelp(sig)) => self.lsp.signature = sig.map(|s| (buf, s)),
            (Pending::Definition, LspResponse::Definition(loc)) => match loc {
                Some(l) => self.jump_to(&l.path, l.range.start),
                None => self.notify("No definition found", NoticeKind::Info),
            },
            (Pending::References { word }, LspResponse::References(locs)) => match locs.len() {
                0 => self.notify("No references found", NoticeKind::Info),
                1 => self.jump_to(&locs[0].path, locs[0].range.start),
                n => {
                    let rows = locs
                        .iter()
                        .map(|l| {
                            let rel = l.path.strip_prefix(&self.root).unwrap_or(&l.path).to_string_lossy().into_owned();
                            LocRow { label: format!("{rel}:{}", l.range.start.line + 1), hint: String::new(), sev: 0, glyph: icon::FILES, path: l.path.clone(), at: l.range.start }
                        })
                        .collect();
                    self.modal = Some(Modal::Locations { title: format!("{n} references to {word}"), query: String::new(), selected: 0, rows });
                }
            },
            (Pending::Rename, LspResponse::Rename(r)) => match r {
                Ok(edits) => {
                    let n = self.apply_workspace_edit(edits);
                    let keys = self.keymap.shortcut_for("file.saveAll").map(|k| format!(" ({k})")).unwrap_or_default();
                    self.notify(format!("Renamed in {n} file{}: save all{keys} to keep it", if n == 1 { "" } else { "s" }), NoticeKind::Info);
                }
                Err(e) => self.notify(e, NoticeKind::Info),
            },
            (Pending::Actions { path, organize }, LspResponse::CodeActions(mut actions)) => {
                sort_code_actions(&mut actions);
                if organize {
                    match actions.into_iter().next() {
                        Some(a) => self.run_code_action(&path, a),
                        None => self.notify("Nothing to organize", NoticeKind::Info),
                    }
                } else {
                    // A problem on the caret's line can also go to the AI, even with no fix for it.
                    let line = self.buffers.active().filter(|b| b.path == path).map(|b| b.text.pos_to_line_col(b.text.primary().head).0 as u32);
                    let ask_ai = line.filter(|l| {
                        self.ai.has_agent()
                            && self.lsp.mgr.diagnostics_at_line(&path, *l).iter().any(|d| matches!(d.severity, duet_lsp::Severity::Error | duet_lsp::Severity::Warning))
                    });
                    if actions.is_empty() && ask_ai.is_none() {
                        self.notify("No quick fixes here", NoticeKind::Info);
                    } else {
                        self.modal = Some(Modal::Actions { path, actions, selected: 0, ask_ai });
                    }
                }
            }
            (Pending::Resolve { path }, LspResponse::ResolvedCodeAction(a)) => self.perform_code_action(&path, a),
            (Pending::Format, LspResponse::Formatting(edits)) => self.format_lsp_result(Some(edits)),
            (Pending::Symbols, LspResponse::DocumentSymbols(list)) => {
                if list.is_empty() {
                    return self.scanned_symbols();
                }
                let rows = list.iter().map(|s| self.symbol_row(s, false)).collect();
                self.modal = Some(Modal::Locations { title: "Go to symbol in file".into(), query: String::new(), selected: 0, rows });
            }
            (Pending::Crumbs { path, version }, LspResponse::DocumentSymbols(list)) => {
                if self.lsp.crumbs_wanted.as_ref().is_some_and(|(p, v, _, _)| *p == path && *v == version) {
                    self.lsp.crumbs_wanted = None;
                }
                self.lsp.crumbs = Some((path, version, list));
            }
            (Pending::WsSymbols, LspResponse::WorkspaceSymbols(list)) => {
                let new_rows: Vec<LocRow> = list.iter().map(|s| self.symbol_row(s, true)).collect();
                if let Some(Modal::WsSymbols { rows, selected, .. }) = &mut self.modal {
                    *rows = new_rows;
                    *selected = 0;
                }
            }
            _ => {}
        }
    }

    fn buf_version(&self, buf: BufferId) -> u64 {
        self.buffers.by_id(buf).map_or(0, |b| b.text.version)
    }

    fn symbol_row(&self, s: &SymbolEntry, with_file: bool) -> LocRow {
        let mut hint = s.container.clone();
        if with_file {
            let rel = s.path.strip_prefix(&self.root).unwrap_or(&s.path).to_string_lossy().into_owned();
            hint = if hint.is_empty() { rel } else { format!("{hint} · {rel}") };
        }
        LocRow { label: s.name.clone(), hint, sev: 0, glyph: kind_glyph(s.kind, true), path: s.path.clone(), at: s.at }
    }

    /// Edits for several files: open ones change in place, others open first. Returns how many
    /// files changed. Nothing is saved.
    fn apply_workspace_edit(&mut self, edits: FileEdits) -> usize {
        let active = self.buffers.active_id();
        let mut n = 0;
        for (path, list) in edits {
            let id = match self.buffers.by_path(&path) {
                Some(b) => b.id,
                None => match self.buffers.open(&path) {
                    Ok(id) => id,
                    Err(e) => {
                        self.notify(format!("{}: {e}", path.display()), NoticeKind::Error);
                        continue;
                    }
                },
            };
            if let Some(b) = self.buffers.by_id_mut(id)
                && apply_to_buffer(b, &list)
            {
                n += 1;
            }
        }
        if let Some(a) = active {
            self.buffers.activate(a);
        }
        n
    }

    fn run_code_action(&mut self, path: &Path, a: CodeAction) {
        if a.edit.is_none() && a.command.is_none() {
            if let Some(id) = self.lsp.mgr.resolve_code_action(path, &a) {
                self.lsp.pending.insert(id, Pending::Resolve { path: path.to_path_buf() });
            }
        } else {
            self.perform_code_action(path, a);
        }
    }

    fn perform_code_action(&mut self, path: &Path, a: CodeAction) {
        if let Some(edits) = a.edit {
            self.apply_workspace_edit(edits);
        }
        if let Some(cmd) = a.command
            && let Some(id) = self.lsp.mgr.execute_command(path, &cmd)
        {
            self.lsp.pending.insert(id, Pending::Exec);
        }
    }

    pub(super) fn jump_to(&mut self, path: &Path, at: Position) {
        // A jump: remember where we were so Back comes here.
        self.record_jump();
        if self.buffers.by_path(path).is_none_or(|b| self.buffers.active_id() != Some(b.id)) {
            self.open_file(path);
        }
        if let Some(b) = self.buffers.active_mut()
            && b.path == path
        {
            let pos = from_lsp(&b.text, at);
            b.text.set_caret(pos);
            self.rv.reveal = true;
            self.focus = Focus::Editor;
        }
    }

    // ---- requests ----

    /// The active file, if a language server serves it, with the caret's LSP position.
    fn lsp_target(&mut self, quiet: bool) -> Option<(BufferId, PathBuf, Position, usize)> {
        self.lsp_sync();
        let b = self.buffers.active()?;
        let (id, path, head) = (b.id, b.path.clone(), b.text.primary().head);
        let pos = to_lsp(&b.text, head);
        if !self.lsp.mgr.has_server(&path) {
            if !quiet {
                self.notify("No language server for this file", NoticeKind::Info);
            }
            return None;
        }
        Some((id, path, pos, head))
    }

    fn request_completion(&mut self, quiet: bool) {
        let Some((buf, path, pos, _)) = self.lsp_target(quiet) else { return };
        if let Some(id) = self.lsp.mgr.completion(&path, pos) {
            self.lsp.pending.retain(|_, p| !matches!(p, Pending::Completion { .. }));
            self.lsp.pending.insert(id, Pending::Completion { buf });
        }
    }

    fn request_signature(&mut self) {
        let Some((buf, path, pos, _)) = self.lsp_target(true) else { return };
        if let Some(id) = self.lsp.mgr.signature_help(&path, pos) {
            self.lsp.pending.insert(id, Pending::Signature { buf });
        }
    }

    fn request_hover(&mut self, pos_char: Option<usize>, anchor: Pos2, mouse: bool) {
        let Some((buf, path, caret_lsp, head)) = self.lsp_target(mouse) else {
            // No server: problems still show.
            if let Some(b) = self.buffers.active() {
                let (buf, pos) = (b.id, pos_char.unwrap_or(b.text.primary().head));
                let diags = self.diags_at(buf, pos);
                if !diags.is_empty() {
                    self.lsp.popup = Some(Popup { buf, pos, anchor, diags, text: None, mouse, rect: None, version: self.buf_version(buf) });
                }
            }
            return;
        };
        let (pos, at) = match pos_char {
            Some(p) => (p, self.buffers.active().map(|b| to_lsp(&b.text, p)).unwrap_or(caret_lsp)),
            None => (head, caret_lsp),
        };
        if let Some(id) = self.lsp.mgr.hover(&path, at) {
            self.lsp.pending.insert(id, Pending::Hover { buf, pos, anchor, mouse });
        }
    }

    /// The problems covering a char position.
    fn diags_at(&self, buf: BufferId, pos: usize) -> Vec<(u8, String)> {
        let Some(b) = self.buffers.by_id(buf) else { return vec![] };
        let at = to_lsp(&b.text, pos);
        let mut v: Vec<(u8, String)> = self
            .lsp
            .mgr
            .diagnostics(&b.path)
            .iter()
            .filter(|d| d.range.contains(at) || (d.range.start == d.range.end && d.range.start.line == at.line))
            .map(|d| (sev_num(d.severity), d.describe()))
            .collect();
        v.sort_by_key(|(s, _)| *s);
        v
    }

    pub(super) fn lsp_command(&mut self, id: &str, caret: Option<Rect>) -> bool {
        let anchor = caret.map(|r| r.left_top()).unwrap_or(Pos2::ZERO);
        match id {
            "lsp.complete" => self.request_completion(false),
            "lsp.hover" => self.request_hover(None, anchor, false),
            "lsp.definition" => {
                if let Some((_, path, pos, _)) = self.lsp_target(false)
                    && let Some(rid) = self.lsp.mgr.definition(&path, pos)
                {
                    self.lsp.pending.insert(rid, Pending::Definition);
                }
            }
            "lsp.references" => {
                if let Some((_, path, pos, head)) = self.lsp_target(false)
                    && let Some(rid) = self.lsp.mgr.references(&path, pos)
                {
                    let word = self.buffers.active().map(|b| {
                        let (s, e) = b.text.word_at(head);
                        b.text.slice(s, e)
                    });
                    self.lsp.pending.insert(rid, Pending::References { word: word.unwrap_or_default() });
                }
            }
            "lsp.rename" => {
                if let Some((_, path, at, head)) = self.lsp_target(false) {
                    let word = self.buffers.active().map(|b| {
                        let (s, e) = b.text.word_at(head);
                        b.text.slice(s, e)
                    });
                    self.modal = Some(Modal::Rename { text: word.unwrap_or_default(), path, at });
                }
            }
            "lsp.quickFix" | "lsp.organizeImports" => {
                let organize = id == "lsp.organizeImports";
                if let Some((_, path, _, _)) = self.lsp_target(false) {
                    let b = self.buffers.active().unwrap();
                    let sel = b.text.primary();
                    let range = if organize { Range::point(Position::new(0, 0)) } else { Range::new(to_lsp(&b.text, sel.start()), to_lsp(&b.text, sel.end())) };
                    let only: Option<&[&str]> = if organize { Some(&["source.organizeImports"]) } else { None };
                    if let Some(rid) = self.lsp.mgr.code_actions(&path, range, only) {
                        self.lsp.pending.insert(rid, Pending::Actions { path, organize });
                    }
                }
            }
            "lsp.format" => {
                self.start_format(false, false);
            }
            "lsp.problems" => self.open_problems(),
            "lsp.nextProblem" => self.next_problem(),
            "file.symbolInFile" => {
                // The language server's symbols, else a pattern scan (as copane).
                let served = self.buffers.active().is_some_and(|b| self.lsp.mgr.has_server(&b.path));
                if served
                    && let Some((_, path, _, _)) = self.lsp_target(true)
                    && let Some(rid) = self.lsp.mgr.document_symbols(&path)
                {
                    self.lsp.pending.insert(rid, Pending::Symbols);
                } else {
                    self.scanned_symbols();
                }
            }
            "file.symbolInProject" => {
                if self.lsp_target(false).is_some() {
                    self.modal = Some(Modal::WsSymbols { query: String::new(), sent: None, selected: 0, rows: vec![] });
                }
            }
            "ai.fixProblems" => self.fix_problems_with_ai(None),
            _ => return false,
        }
        true
    }

    /// Format the active file; with `save`, save once the edits are in (or right away when no
    /// server formats this file). Returns whether a request went out.
    /// Go to symbol without a language server (or when it found none): copane's pattern scan of
    /// declarations, methods and test blocks.
    fn scanned_symbols(&mut self) {
        let Some(b) = self.buffers.active().filter(|b| b.kind == duet_core::buffers::BufKind::Text) else { return };
        let syms = duet_core::symbols::scan_symbols(&b.path, &b.text.text());
        if syms.is_empty() {
            return self.notify("No symbols in this file", NoticeKind::Info);
        }
        let rows = syms
            .into_iter()
            .map(|s| {
                // LSP positions count UTF-16 units.
                let character = b.text.line(s.line).chars().take(s.column).map(char::len_utf16).sum::<usize>() as u32;
                let hint = duet_core::symbols::kind_tag(s.kind).unwrap_or("").to_string();
                LocRow { label: s.name, hint, sev: 0, glyph: kind_glyph(s.kind, true), path: s.path, at: Position { line: s.line as u32, character } }
            })
            .collect();
        self.modal = Some(Modal::Locations { title: "Go to symbol in file".into(), query: String::new(), selected: 0, rows });
    }

    fn problem_rows(&self) -> Vec<LocRow> {
        let mut all: Vec<(PathBuf, Diagnostic)> = self.lsp.mgr.all_diagnostics();
        all.sort_by(|a, b| sev_num(a.1.severity).cmp(&sev_num(b.1.severity)).then(a.0.cmp(&b.0)).then(a.1.range.start.cmp(&b.1.range.start)));
        all.into_iter()
            .map(|(p, d)| {
                let rel = p.strip_prefix(&self.root).unwrap_or(&p).to_string_lossy().into_owned();
                let glyph = match d.severity {
                    Severity::Error => icon::ERROR,
                    Severity::Warning => icon::WARNING,
                    _ => icon::INFO,
                };
                LocRow { label: d.message.lines().next().unwrap_or("").to_string(), hint: format!("{rel}:{}", d.range.start.line + 1), sev: sev_num(d.severity), glyph, path: p, at: d.range.start }
            })
            .collect()
    }

    fn open_problems(&mut self) {
        let rows = self.problem_rows();
        if rows.is_empty() {
            self.notify("No problems in the open files", NoticeKind::Info);
            return;
        }
        let (e, w) = self.lsp.mgr.counts();
        self.modal = Some(Modal::Locations { title: format!("Problems · {e} errors · {w} warnings"), query: String::new(), selected: 0, rows });
    }

    fn next_problem(&mut self) {
        let Some(b) = self.buffers.active() else { return };
        let at = to_lsp(&b.text, b.text.primary().head);
        let mut starts: Vec<Position> = self.lsp.mgr.diagnostics(&b.path).iter().map(|d| d.range.start).collect();
        starts.sort();
        let path = b.path.clone();
        match starts.iter().find(|p| **p > at).or(starts.first()).copied() {
            Some(p) => {
                self.jump_to(&path, p);
                let anchor = Pos2::ZERO;
                let pos = self.buffers.active().map(|b| b.text.primary().head).unwrap_or(0);
                if let Some(id) = self.buffers.active_id() {
                    let diags = self.diags_at(id, pos);
                    self.lsp.popup = Some(Popup { buf: id, pos, anchor, diags, text: None, mouse: false, rect: None, version: self.buf_version(id) });
                }
            }
            None => self.notify("No problems in this file", NoticeKind::Info),
        }
    }

    /// Ctrl+K F (copane's `sendProblems`): the errors and warnings on `at` (a file and 0-based
    /// line), else the active file's, else every open file's, typed into the AI's prompt with
    /// "fix these" and left for you to submit.
    pub(super) fn fix_problems_with_ai(&mut self, at: Option<(PathBuf, u32)>) {
        use duet_core::ai::{Problem, fix_problems_prompt, format_problems_for_agent};
        let serious = |d: &duet_lsp::Diagnostic| matches!(d.severity, duet_lsp::Severity::Error | duet_lsp::Severity::Warning);
        let root = self.root.clone();
        let to_problem = |path: &Path, d: &duet_lsp::Diagnostic| Problem {
            rel_path: path.strip_prefix(&root).unwrap_or(path).to_string_lossy().replace('\\', "/"),
            line: d.range.start.line as usize + 1,
            severity: if d.severity == duet_lsp::Severity::Error { 1 } else { 2 },
            message: d.message.clone(),
            source: d.source.clone(),
            code: d.code.clone(),
        };
        let mut problems: Vec<Problem> = match &at {
            Some((path, line)) => self.lsp.mgr.diagnostics_at_line(path, *line).into_iter().filter(|d| serious(d)).map(|d| to_problem(path, d)).collect(),
            None => match self.buffers.active().map(|b| b.path.clone()) {
                Some(p) => self.lsp.mgr.diagnostics(&p).iter().filter(|d| serious(d)).map(|d| to_problem(&p, d)).collect(),
                None => vec![],
            },
        };
        if problems.is_empty() && at.is_none() {
            problems = self.lsp.mgr.all_diagnostics().iter().filter(|(_, d)| serious(d)).map(|(p, d)| to_problem(p, d)).collect();
        }
        if problems.is_empty() {
            let msg = if at.is_some() { "No error or warning on this line" } else { "No errors or warnings in open files" };
            self.notify(msg, NoticeKind::Info);
            return;
        }
        let list = format_problems_for_agent(&mut problems, 40);
        self.ask_ai(fix_problems_prompt(problems.len()), &list);
    }

    // ---- typing: completion, signature help ----    // ---- typing: completion, signature help ----

    /// After the editor handled this frame's keys: what was typed may open completion or
    /// signature help.
    pub(super) fn lsp_typed(&mut self, typed: &str) {
        let Some(ch) = typed.chars().last() else { return };
        let prev = self.buffers.active().and_then(|b| {
            let h = b.text.primary().head;
            (h >= 2).then(|| b.text.char_at(h - 2)).flatten()
        });
        match ch {
            '(' | ',' if self.config.editor.parameter_hints => self.request_signature(),
            ')' => self.lsp.signature = None,
            _ => {}
        }
        // editor.autocomplete off: the list opens only on Ctrl+Space.
        if !self.config.editor.autocomplete {
            if !(ch.is_alphanumeric() || ch == '_') {
                self.lsp.completion = None;
            }
            return;
        }
        let word = ch.is_alphanumeric() || ch == '_';
        let trigger = ch == '.' || (ch == ':' && prev == Some(':')) || (ch == '>' && prev == Some('-'));
        match &self.lsp.completion {
            Some(cm) if word && !cm.incomplete => {}
            _ if word || trigger => self.request_completion(true),
            _ => self.lsp.completion = None,
        }
    }

    fn refilter_completion(&mut self) {
        let Some(cm) = &mut self.lsp.completion else { return };
        let Some(b) = self.buffers.active().filter(|b| b.id == cm.buf) else {
            self.lsp.completion = None;
            return;
        };
        let head = b.text.primary().head;
        if head < cm.start || b.text.pos_to_line_col(head).0 != b.text.pos_to_line_col(cm.start).0 || b.text.selections.len() > 1 {
            self.lsp.completion = None;
            return;
        }
        let word = b.text.slice(cm.start, head);
        if word.chars().any(|c| !(c.is_alphanumeric() || c == '_' || c == '$')) {
            self.lsp.completion = None;
            return;
        }
        let shown: Vec<usize> = if word.is_empty() {
            (0..cm.items.len()).take(200).collect()
        } else {
            let keys: Vec<&str> = cm.items.iter().map(|i| i.filter()).collect();
            fuzzy_filter(&word, &keys, 200).into_iter().map(|m| m.index).collect()
        };
        if shown.is_empty() || (shown.len() == 1 && cm.items[shown[0]].text() == word) {
            self.lsp.completion = None;
            return;
        }
        if shown != cm.shown {
            cm.selected = 0;
        }
        cm.shown = shown;
    }

    fn accept_completion(&mut self) {
        let Some(cm) = self.lsp.completion.take() else { return };
        let Some(&i) = cm.shown.get(cm.selected) else { return };
        let item = cm.items[i].clone();
        let Some(b) = self.buffers.active_mut().filter(|b| b.id == cm.buf) else { return };
        let head = b.text.primary().head;
        let (start, text) = match &item.text_edit {
            Some(e) => (from_lsp(&b.text, e.insert.start).min(head), e.new_text.clone()),
            None => (cm.start, item.text().to_string()),
        };
        b.text.replace_range(start, head, &text, EditKind::Other);
        if !item.additional_edits.is_empty() {
            // Edits elsewhere (an import): applied to the text as it is now. They are above or
            // below the completed word, which keeps its line.
            let edits = item.additional_edits.clone();
            apply_to_buffer(b, &edits);
        }
        if text.ends_with('(') || text.ends_with("()") {
            self.request_signature();
        }
    }

    /// Keys while a popup shows: ↑ ↓ choose, Enter accepts, Esc closes. Others pass through.
    pub(super) fn lsp_keys(&mut self, events: Vec<Event>) -> Vec<Event> {
        if self.lsp.completion.is_none() && self.lsp.popup.is_none() && self.lsp.signature.is_none() {
            return events;
        }
        let mut rest = vec![];
        for ev in events {
            if let Event::Key { key, pressed: true, modifiers, .. } = &ev
                && *modifiers == Modifiers::NONE
            {
                if let Some(cm) = &mut self.lsp.completion {
                    let n = cm.shown.len().max(1);
                    match key {
                        Key::ArrowDown => {
                            cm.selected = (cm.selected + 1) % n;
                            continue;
                        }
                        Key::ArrowUp => {
                            cm.selected = (cm.selected + n - 1) % n;
                            continue;
                        }
                        Key::Enter => {
                            self.accept_completion();
                            continue;
                        }
                        Key::Escape => {
                            self.lsp.completion = None;
                            continue;
                        }
                        _ => {}
                    }
                } else if *key == Key::Escape && (self.lsp.popup.is_some() || self.lsp.signature.is_some()) {
                    self.lsp.popup = None;
                    self.lsp.signature = None;
                    continue;
                }
                if matches!(key, Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown) {
                    self.lsp.popup = None;
                }
            }
            rest.push(ev);
        }
        rest
    }

    /// Tab is bound to indent: with completion open it accepts instead.
    pub(super) fn lsp_intercept(&mut self, id: &str) -> bool {
        if id == "edit.indent" && self.lsp.completion.is_some() && self.focus == Focus::Editor {
            self.accept_completion();
            return true;
        }
        false
    }

    // ---- the editor's mouse and decorations ----

    /// The mouse rests on the text: problems and type info after a moment.
    pub(super) fn lsp_hover_dwell(&mut self, hover: Option<(usize, Pos2)>, ctx: &egui::Context) {
        let Some(id) = self.buffers.active_id() else { return };
        let over_popup = ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| self.lsp.popup.as_ref().and_then(|pp| pp.rect).is_some_and(|r| r.expand(6.0).contains(p)));
        match hover {
            Some((pos, at)) => {
                let same = self.lsp.dwell.as_ref().is_some_and(|(b, p, _, _)| *b == id && *p == pos);
                if !same {
                    self.lsp.dwell = Some((id, pos, Instant::now(), false));
                    if self.lsp.popup.as_ref().is_some_and(|p| p.mouse && p.pos != pos) && !over_popup {
                        self.lsp.popup = None;
                    }
                    return;
                }
                let (_, _, since, asked) = self.lsp.dwell.unwrap();
                if !asked {
                    if since.elapsed() > Duration::from_millis(550) {
                        self.lsp.dwell = Some((id, pos, since, true));
                        let word_ok = self.buffers.active().and_then(|b| b.text.char_at(pos)).is_some_and(|c| !c.is_whitespace());
                        if word_ok && self.lsp.completion.is_none() {
                            self.request_hover(Some(pos), at, true);
                        }
                    } else {
                        ctx.request_repaint_after(Duration::from_millis(120));
                    }
                }
            }
            None => {
                self.lsp.dwell = None;
                if self.lsp.popup.as_ref().is_some_and(|p| p.mouse) && !over_popup {
                    self.lsp.popup = None;
                }
            }
        }
    }

    pub(super) fn lsp_decorations(&mut self, d: &mut Decorations) {
        let Some(b) = self.buffers.active() else { return };
        let (id, version, gen_) = (b.id, b.text.version, self.lsp.diag_gen);
        if let Some((v, g, set)) = self.lsp.diag_cache.get(&id)
            && *v == version
            && *g == gen_
        {
            d.diags = set.clone();
            return;
        }
        let list = self.lsp.mgr.diagnostics(&b.path);
        let set = (!list.is_empty()).then(|| {
            let t = &b.text;
            let conv = |p: Position| {
                let l = (p.line as usize).min(t.len_lines().saturating_sub(1));
                (l, utf16_to_char(&t.line(l), p.character))
            };
            let mut diags = vec![];
            let mut lens: HashMap<usize, (u8, String)> = HashMap::new();
            for dg in list {
                let sev = sev_num(dg.severity);
                let (start, end) = (conv(dg.range.start), conv(dg.range.end));
                diags.push(Diag { start, end, severity: sev });
                let e = lens.entry(start.0).or_insert((sev, dg.message.clone()));
                if sev < e.0 {
                    *e = (sev, dg.message.clone());
                }
            }
            diags.sort_by_key(|d| std::cmp::Reverse(d.severity)); // errors drawn last, on top
            Arc::new((diags, lens))
        });
        self.lsp.diag_cache.insert(id, (version, gen_, set.clone()));
        d.diags = set;
    }

    // ---- popups ----

    pub(super) fn lsp_popups(&mut self, ctx: &egui::Context, caret: Option<Rect>) {
        let mut accept: Option<usize> = None;
        if let (Some(cm), Some(cr)) = (&self.lsp.completion, caret)
            && !cm.shown.is_empty()
        {
            let row_h = 24.0;
            let visible = cm.shown.len().min(10);
            egui::Area::new(egui::Id::unique("duet-completion")).order(egui::Order::Foreground).fixed_pos(cr.left_bottom() + vec2(-28.0, 4.0)).show(ctx, |ui| {
                Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(8).inner_margin(Margin::same(4)).show(ui, |ui| {
                    ui.set_width(440.0);
                    egui::ScrollArea::vertical().max_height(row_h * visible as f32).auto_shrink([false, true]).show(ui, |ui| {
                        for (n, &i) in cm.shown.iter().enumerate() {
                            let it = &cm.items[i];
                            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                            if n == cm.selected {
                                ui.painter().rect_filled(rect, style::RADIUS_CONTROL, c(col::SELECTION_BG));
                                resp.scroll_to_me(None);
                            } else if resp.hovered() {
                                ui.painter().rect_filled(rect, style::RADIUS_CONTROL, c(col::CURRENT_LINE_BG));
                            }
                            let kind = it.kind.unwrap_or(1);
                            let p = ui.painter();
                            p.text(rect.left_center() + vec2(8.0, 0.0), Align2::LEFT_CENTER, kind_glyph(kind, false), FontId::monospace(13.0), kind_color(kind));
                            // clangd marks items that add an #include with a leading •.
                            let label = it.label.trim_start_matches([' ', '•']);
                            let lw = p.text(rect.left_center() + vec2(30.0, 0.0), Align2::LEFT_CENTER, label, FontId::monospace(13.0), c(col::TEXT)).width();
                            let detail = it.label_detail.clone().or(it.label_description.clone()).or(it.detail.clone()).unwrap_or_default();
                            let room = ((rect.width() - lw - 50.0) / 7.0).max(0.0) as usize;
                            let detail: String = detail.lines().next().unwrap_or("").chars().take(room).collect();
                            p.text(rect.right_center() - vec2(8.0, 0.0), Align2::RIGHT_CENTER, detail, FontId::proportional(11.5), c(col::DIM));
                            if resp.clicked() {
                                accept = Some(n);
                            }
                        }
                    });
                    if let Some(&i) = cm.shown.get(cm.selected) {
                        let it = &cm.items[i];
                        let doc = it.documentation.clone().map(|d| strip_code_fences(&d)).filter(|d| !d.trim().is_empty());
                        if let Some(doc) = doc {
                            ui.separator();
                            let short: String = doc.lines().take(6).collect::<Vec<_>>().join("\n");
                            ui.add(egui::Label::new(RichText::new(short).size(12.0).color(c(col::DIM))).wrap());
                        }
                    }
                });
            });
        }
        if let Some(n) = accept
            && let Some(cm) = &mut self.lsp.completion
        {
            cm.selected = n;
            self.accept_completion();
        }
        // Signature help, above the caret.
        if let (Some((_, sig)), Some(cr)) = (&self.lsp.signature, caret)
            && self.lsp.completion.is_none()
        {
            egui::Area::new(egui::Id::unique("duet-signature")).order(egui::Order::Foreground).pivot(Align2::LEFT_BOTTOM).fixed_pos(cr.left_top() - vec2(28.0, 4.0)).show(ctx, |ui| {
                Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(8).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.set_max_width(560.0);
                    let mut job = egui::text::LayoutJob::default();
                    for (i, ch) in sig.label.chars().enumerate() {
                        let on = sig.active.is_some_and(|(a, z)| i >= a && i < z);
                        let fmt = egui::TextFormat {
                            font_id: FontId::monospace(12.5),
                            color: if on { c(col::ACCENT) } else { c(col::TEXT) },
                            underline: if on { Stroke::new(1.0, c(col::ACCENT)) } else { Stroke::NONE },
                            ..Default::default()
                        };
                        job.append(&ch.to_string(), 0.0, fmt);
                    }
                    job.wrap.max_width = 560.0;
                    ui.label(job);
                    if let Some(doc) = &sig.doc {
                        let short: String = strip_code_fences(doc).lines().take(3).collect::<Vec<_>>().join("\n");
                        ui.add(egui::Label::new(RichText::new(short).size(11.5).color(c(col::DIM))).wrap());
                    }
                    if sig.count > 1 {
                        ui.label(RichText::new(format!("{} overloads", sig.count)).size(11.0).color(c(col::DIM)));
                    }
                });
            });
        }
        // Hover: problems first, then type info; above the word.
        let anchor_from_caret = caret.map(|r| r.left_top());
        if let Some(p) = &mut self.lsp.popup {
            let anchor = if p.anchor == Pos2::ZERO { anchor_from_caret.unwrap_or(Pos2::ZERO) } else { p.anchor };
            let resp = egui::Area::new(egui::Id::unique("duet-hover")).order(egui::Order::Foreground).pivot(Align2::LEFT_BOTTOM).fixed_pos(anchor - vec2(8.0, 4.0)).show(ctx, |ui| {
                Frame::popup(ui.style()).fill(c(col::RAISED_BG)).stroke(Stroke::new(1.0, c(col::BORDER))).corner_radius(8).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
                    ui.set_max_width(560.0);
                    egui::ScrollArea::vertical().max_height(300.0).auto_shrink([true, true]).show(ui, |ui| {
                        for (sev, msg) in &p.diags {
                            ui.horizontal_top(|ui| {
                                let g = match sev {
                                    1 => icon::ERROR,
                                    2 => icon::WARNING,
                                    _ => icon::INFO,
                                };
                                ui.label(RichText::new(g).monospace().color(severity_color(*sev)));
                                ui.add(egui::Label::new(RichText::new(msg).size(12.5)).wrap());
                            });
                        }
                        if let Some(t) = &p.text {
                            if !p.diags.is_empty() {
                                ui.separator();
                            }
                            ui.add(egui::Label::new(RichText::new(t).monospace().size(12.0)).wrap());
                        }
                    });
                });
            });
            p.rect = Some(resp.response.rect);
        }
    }

    // ---- dialogs ----

    /// Problems, references, symbols in a file: filter, choose, jump. Returns whether to close.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn locations_ui(&mut self, ui: &mut egui::Ui, title: &str, query: &mut String, selected: &mut usize, rows: &[LocRow], up: bool, down: bool, enter: bool) -> bool {
        self.locations_list(ui, title, query, selected, rows, (up, down, enter), true)
    }

    #[allow(clippy::too_many_arguments)]
    fn locations_list(&mut self, ui: &mut egui::Ui, title: &str, query: &mut String, selected: &mut usize, rows: &[LocRow], (up, down, enter): (bool, bool, bool), filter: bool) -> bool {
        ui.label(RichText::new(title).strong());
        let r = ui.add(egui::TextEdit::singleline(query).hint_text(if filter { "Filter" } else { "Symbol name" }).margin(Margin::symmetric(10, 6)).desired_width(f32::INFINITY));
        r.request_focus();
        let shown: Vec<usize> = if query.is_empty() || !filter {
            (0..rows.len()).collect()
        } else {
            let keys: Vec<String> = rows.iter().map(|r| format!("{} {}", r.label, r.hint)).collect();
            let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
            fuzzy_filter(query, &refs, 500).into_iter().map(|m| m.index).collect()
        };
        super::step(selected, shown.len(), up, down);
        let mut pick = enter.then_some(*selected);
        egui::ScrollArea::vertical().max_height(440.0).auto_shrink([false, true]).show(ui, |ui| {
            for (n, &i) in shown.iter().enumerate() {
                let row = &rows[i];
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
                if n == *selected {
                    ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::SELECTION_BG));
                    if up || down {
                        resp.scroll_to_me(None);
                    }
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::CURRENT_LINE_BG));
                }
                let gc = if row.sev > 0 { severity_color(row.sev) } else { c(col::ICON_PURPLE) };
                let p = ui.painter();
                p.text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, row.glyph, FontId::monospace(13.0), gc);
                let label: String = row.label.chars().take(90).collect();
                let lw = p.text(rect.left_center() + vec2(32.0, 0.0), Align2::LEFT_CENTER, label, FontId::proportional(13.0), c(col::TEXT)).width();
                let room = ((rect.width() - lw - 60.0) / 6.5).max(0.0) as usize;
                let hint: String = if row.hint.chars().count() > room { format!("…{}", row.hint.chars().rev().take(room.saturating_sub(1)).collect::<Vec<_>>().into_iter().rev().collect::<String>()) } else { row.hint.clone() };
                p.text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, hint, FontId::proportional(11.5), c(col::DIM));
                if resp.clicked() {
                    pick = Some(n);
                }
            }
        });
        if shown.is_empty() {
            ui.label(RichText::new("Nothing matches").color(c(col::DIM)));
        }
        if let Some(n) = pick
            && let Some(&i) = shown.get(n)
        {
            let row = rows[i].clone();
            self.jump_to(&row.path, row.at);
            return true;
        }
        false
    }

    /// Go to symbol in project: asks again as the query changes.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ws_symbols_ui(&mut self, ui: &mut egui::Ui, query: &mut String, sent: &mut Option<String>, selected: &mut usize, rows: &[LocRow], up: bool, down: bool, enter: bool) -> bool {
        if sent.as_deref() != Some(query.as_str())
            && let Some(path) = self.buffers.active().map(|b| b.path.clone())
            && let Some(rid) = self.lsp.mgr.workspace_symbols(query, &path)
        {
            self.lsp.pending.retain(|_, p| !matches!(p, Pending::WsSymbols));
            self.lsp.pending.insert(rid, Pending::WsSymbols);
            *sent = Some(query.clone());
        }
        // The server filters: the field is its query.
        self.locations_list(ui, "Go to symbol in project", query, selected, rows, (up, down, enter), false)
    }

    /// Code actions at the cursor. Returns whether to close.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn actions_ui(&mut self, ui: &mut egui::Ui, path: &Path, actions: &[CodeAction], ask_ai: Option<u32>, selected: &mut usize, up: bool, down: bool, enter: bool) -> bool {
        ui.horizontal(|ui| {
            ui.label(RichText::new("\u{ea61}").monospace().color(c(col::WARN)));
            ui.label(RichText::new("Quick fix").strong());
        });
        let n = actions.len() + usize::from(ask_ai.is_some());
        super::step(selected, n, up, down);
        let mut pick = enter.then_some(*selected);
        let ai_row = ask_ai.map(|_| (actions.len(), "Ask AI to fix", "AI"));
        let rows = actions.iter().enumerate().map(|(i, a)| (i, a.title.as_str(), a.hint())).chain(ai_row);
        for (i, title, hint) in rows {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::click());
            if i == *selected {
                ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::SELECTION_BG));
            } else if resp.hovered() {
                ui.painter().rect_filled(rect, style::RADIUS_CHIP, c(col::CURRENT_LINE_BG));
            }
            ui.painter().text(rect.left_center() + vec2(10.0, 0.0), Align2::LEFT_CENTER, title, FontId::proportional(13.0), c(col::TEXT));
            ui.painter().text(rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, hint, FontId::proportional(11.5), c(col::DIM));
            if resp.clicked() {
                pick = Some(i);
            }
        }
        if let (Some(i), Some(line)) = (pick, ask_ai)
            && i == actions.len()
        {
            self.fix_problems_with_ai(Some((path.to_path_buf(), line)));
            return true;
        }
        if let Some(i) = pick
            && let Some(a) = actions.get(i).cloned()
        {
            self.run_code_action(path, a);
            return true;
        }
        false
    }

    /// Rename: the new name, Enter renames everywhere. Returns whether to close.
    pub(super) fn rename_ui(&mut self, ui: &mut egui::Ui, text: &mut String, path: &Path, at: Position, enter: bool) -> bool {
        ui.label(RichText::new("Rename symbol (all files)").strong());
        let r = ui.add(egui::TextEdit::singleline(text).font(FontId::monospace(14.0)).margin(Margin::symmetric(10, 6)).desired_width(f32::INFINITY));
        r.request_focus();
        ui.label(RichText::new("Enter renames · the changed files stay unsaved until you save them").size(11.5).color(c(col::DIM)));
        if enter && !text.trim().is_empty() {
            if let Some(rid) = self.lsp.mgr.rename(path, at, text.trim()) {
                self.lsp.pending.insert(rid, Pending::Rename);
            }
            return true;
        }
        false
    }

    /// The status bar's problem counts: (errors, warnings).
    pub(super) fn problem_counts(&self) -> (usize, usize) {
        self.lsp.mgr.counts()
    }

    pub(super) fn lsp_status(&self) -> String {
        self.lsp.mgr.status()
    }
}

#[cfg(test)]
mod tests {
    use super::plain_markdown;

    #[test]
    fn hover_markdown_is_plain() {
        let md = "### function `add`\n\n---\n→ `int`\nParameters:\n- `int a`\n\n---\nstatic int add(int a, int b)";
        assert_eq!(plain_markdown(md), "function add\n\n→ int\nParameters:\n- int a\n\nstatic int add(int a, int b)");
    }
}
