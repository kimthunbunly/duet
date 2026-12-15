//! The code editor widget: draws a buffer (gutter, highlighted text, selections, carets, find
//! matches, word occurrences, bracket match, conflict blocks) and edits it from keyboard and
//! mouse input. Port of the drawing / input parts of copane's `editor/CodeEditorRenderable.ts`.
//!
//! Text is laid out in rows: one per line, or several when word wrap is on. The row layout is
//! cached per buffer in [`ViewState`] with the last syntax highlights.

use crate::style::c;
use duet_core::buffers::Buffer;
use duet_core::config::{CursorStyle, EditorConfig};
use duet_core::conflicts::Conflict;
use duet_core::search::Match;
use duet_core::text::{EditKind, Selection, TextBuffer};
use duet_core::theme::{Rgba, syntax_style, ui as col};
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, Event, FontFamily, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, pos2, vec2};
use duet_core::git::LineChange;
use std::collections::HashMap;
use std::sync::Arc;

pub const TAB: usize = 4;

/// What the editor asks of the app after a frame.
#[derive(Default)]
pub struct EditorOutput {
    pub copy: Option<String>,
    pub clicked: bool,
    /// The primary caret on screen (for popups: completion, hover, signature help).
    pub caret: Option<Rect>,
    /// The char position under the mouse, and where the mouse is.
    pub hover: Option<(usize, Pos2)>,
    /// Cmd / Ctrl-click: go to the definition at this position.
    pub definition: Option<usize>,
    /// Right-click: open the editor's menu here.
    pub context_menu: Option<Pos2>,
    /// A click on a change marker in the gutter: (line, an AI change rather than a git one).
    pub gutter_peek: Option<(usize, bool)>,
}

/// Problems in a file, and per line the worst one's (severity, message).
pub type DiagSet = Arc<(Vec<Diag>, HashMap<usize, (u8, String)>)>;

/// A language server problem, in char columns.
#[derive(Clone, Copy)]
pub struct Diag {
    pub start: (usize, usize),
    pub end: (usize, usize),
    /// 1 error, 2 warning, 3 info.
    pub severity: u8,
}

/// This frame's wheel movement, unsmoothed, in points.
fn raw_wheel(ui: &egui::Ui, line_h: f32, page_h: f32) -> egui::Vec2 {
    ui.input(|i| {
        i.raw.events.iter().fold(egui::Vec2::ZERO, |acc, e| match e {
            egui::Event::MouseWheel { unit, delta, modifiers, .. } => {
                let d = match unit {
                    egui::MouseWheelUnit::Point => *delta,
                    egui::MouseWheelUnit::Line => *delta * line_h * 3.0,
                    egui::MouseWheelUnit::Page => *delta * page_h,
                };
                // Shift+wheel scrolls sideways.
                acc + if modifiers.shift && d.x == 0.0 { egui::vec2(d.y, 0.0) } else { d }
            }
            _ => acc,
        })
    })
}

/// Whole lines `a` to `b` (either order) selected, the caret at the `b` end, as VS Code's gutter.
fn select_lines(t: &mut duet_core::text::TextBuffer, a: usize, b: usize) {
    let last = t.len_lines().saturating_sub(1);
    let (a, b) = (a.min(last), b.min(last));
    let start_of = |t: &duet_core::text::TextBuffer, l: usize| t.line_col_to_pos(l, 0);
    let after = |t: &duet_core::text::TextBuffer, l: usize| if l < last { t.line_col_to_pos(l + 1, 0) } else { t.len_chars() };
    let (anchor, head) = if b >= a { (start_of(t, a), after(t, b)) } else { (after(t, a), start_of(t, b)) };
    t.selections = vec![Selection { anchor, head }];
    t.goal_col = None;
}

pub fn severity_color(sev: u8) -> Color32 {
    match sev {
        1 => c(col::ERROR),
        2 => c(col::WARN),
        _ => c(col::ICON_BLUE),
    }
}

/// A wavy underline from x0 to x1.
fn squiggle(p: &egui::Painter, x0: f32, x1: f32, y: f32, color: Color32) {
    let mut pts = vec![];
    let mut x = x0;
    let mut up = true;
    while x < x1 {
        pts.push(pos2(x, if up { y - 1.2 } else { y + 1.2 }));
        x += 2.5;
        up = !up;
    }
    pts.push(pos2(x1, y));
    p.add(egui::Shape::line(pts, Stroke::new(1.0, color)));
}

/// Visual column of a char column (tabs expand to the next multiple of TAB).
pub fn visual_col(line: &str, col: usize) -> usize {
    let mut v = 0;
    for ch in line.chars().take(col) {
        v = if ch == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
    }
    v
}

/// Char column nearest a visual column.
pub fn char_col(line: &str, vcol: usize) -> usize {
    let mut v = 0;
    for (i, ch) in line.chars().enumerate() {
        let next = if ch == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
        if vcol < next {
            // Closer to the start or end of this char?
            return if vcol - v <= (next - v) / 2 { i } else { i + 1 };
        }
        v = next;
    }
    line.chars().count()
}

fn expand_tabs(line: &str) -> String {
    let mut s = String::with_capacity(line.len());
    let mut v = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let n = (v / TAB + 1) * TAB - v;
            s.extend(std::iter::repeat_n(' ', n));
            v += n;
        } else {
            s.push(ch);
            v += 1;
        }
    }
    s
}

pub struct Metrics {
    pub font: FontId,
    pub bold: FontId,
    pub char_w: f32,
    pub line_h: f32,
}

impl Metrics {
    pub fn new(ui: &egui::Ui, size: f32) -> Self {
        let font = FontId::monospace(size);
        let bold = FontId::new(size, FontFamily::Name("mono-bold".into()));
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, 'M'));
        let line_h = (size * 1.45).round();
        Self { font, bold, char_w, line_h }
    }
}

const CLOSERS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\''), ('`', '`')];
/// Width of the blame column, in characters.
pub const BLAME_COLS: usize = 26;
const BRACKETS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}')];

/// Background of a conflict's current side, its incoming side, and its marker lines.
const CONFLICT_CURRENT_BG: Rgba = Rgba::hex(0x1e3322);
const CONFLICT_INCOMING_BG: Rgba = Rgba::hex(0x1c2a3c);
const CONFLICT_MARKER_BG: Rgba = Rgba::hex(0x2e2e2e);

/// What is drawn over the text besides the buffer.
#[derive(Default)]
pub struct Decorations {
    /// Unreviewed AI changes: (first line, line count); 0 lines marks a deletion.
    pub ai: Vec<(usize, usize)>,
    /// Lines just reloaded from disk, and how strongly to show them (1 → 0 as it fades).
    pub flash: Vec<(usize, usize)>,
    pub flash_alpha: f32,
    /// Under line `after`: the lines an AI change replaced, with a hint.
    pub peek: Option<Peek>,
    /// Find bar matches (sorted), and the current one.
    pub find: Option<Arc<Vec<Match>>>,
    pub find_current: Option<usize>,
    /// Merge-conflict blocks in the file.
    pub conflicts: Vec<Conflict>,
    /// Lines changed against the git index.
    pub git: Option<Arc<HashMap<usize, LineChange>>>,
    /// Who last changed the caret line, drawn after its end.
    pub inline_blame: Option<(usize, String)>,
    /// The blame column (Alt+B): a label per line.
    pub blame_column: Option<Arc<Vec<String>>>,
    /// Language server problems, and per line the worst one's message (drawn after the line).
    pub diags: Option<DiagSet>,
}

pub struct Peek {
    pub after: usize,
    pub removed: Vec<String>,
    pub title: String,
}

/// Rows of a buffer: (line, first char column). Without wrap there's one row per line and the
/// lists stay empty.
#[derive(Default)]
struct Layout {
    version: u64,
    cols: usize,
    rows: Vec<(u32, u32)>,
    /// Index into `rows` of each line's first row.
    first_row: Vec<u32>,
}

impl Layout {
    fn build(t: &TextBuffer, cols: usize) -> Self {
        let mut l = Layout { version: t.version, cols, ..Default::default() };
        if cols == 0 {
            return l;
        }
        let n = t.len_lines();
        l.first_row.reserve(n);
        for line in 0..n {
            l.first_row.push(l.rows.len() as u32);
            l.rows.push((line as u32, 0));
            let text = t.line(line);
            if text.len() <= cols {
                continue; // fits, even with every byte one column wide
            }
            let chars: Vec<char> = text.chars().collect();
            let mut row_start = 0usize;
            let mut v = 0usize; // visual column within the row
            let mut last_space: Option<usize> = None;
            let mut i = 0usize;
            while i < chars.len() {
                let ch = chars[i];
                let w = if ch == '\t' { TAB - v % TAB } else { 1 };
                if v + w > cols && i > row_start {
                    // Break after the last space when it's in the second half of the row.
                    let at = match last_space {
                        Some(s) if s + 1 > row_start + cols / 2 => s + 1,
                        _ => i,
                    };
                    l.rows.push((line as u32, at as u32));
                    row_start = at;
                    last_space = None;
                    i = at;
                    v = 0;
                    continue;
                }
                if ch == ' ' {
                    last_space = Some(i);
                }
                v += w;
                i += 1;
            }
        }
        l
    }

    fn row_count(&self, lines: usize) -> usize {
        if self.cols == 0 { lines } else { self.rows.len() }
    }

    /// (line, start column, end column) of a row.
    fn row(&self, t: &TextBuffer, r: usize) -> (usize, usize, usize) {
        if self.cols == 0 {
            return (r, 0, t.line_len(r));
        }
        let (line, start) = self.rows[r];
        let end = match self.rows.get(r + 1) {
            Some(&(l2, s2)) if l2 == line => s2 as usize,
            _ => t.line_len(line as usize),
        };
        (line as usize, start as usize, end)
    }

    fn row_of(&self, line: usize, col: usize) -> usize {
        if self.cols == 0 {
            return line;
        }
        let first = self.first_row.get(line).copied().unwrap_or(0) as usize;
        let mut r = first;
        while r + 1 < self.rows.len() && self.rows[r + 1].0 as usize == line && self.rows[r + 1].1 as usize <= col {
            r += 1;
        }
        r
    }
}

/// Per-buffer view state the app keeps between frames.
#[derive(Default)]
pub struct ViewState {
    layout: Layout,
    /// Syntax highlights of `hl_version` of the text (drawn even when a little stale).
    pub highlights: Option<Arc<duet_syntax::Lines>>,
    pub hl_version: u64,
    pub hl_requested: Option<u64>,
    /// A press in the gutter is in progress (its release must not move the caret).
    gutter_press: bool,
    /// Dragging in the gutter selects whole lines from this one.
    gutter_anchor: Option<usize>,
    /// (text version, visual columns of its widest line): how far the view scrolls sideways.
    widest: Option<(u64, usize)>,
}

impl ViewState {
    fn widest(&mut self, t: &TextBuffer) -> usize {
        if let Some((v, w)) = self.widest
            && v == t.version
        {
            return w;
        }
        let mut best = 0;
        for line in t.rope().lines() {
            // A line can't be wider than TAB columns per char: skip those that can't win.
            if line.len_chars() * TAB <= best {
                continue;
            }
            let mut v = 0;
            for ch in line.chars() {
                match ch {
                    '\t' => v = (v / TAB + 1) * TAB,
                    '\n' | '\r' => {}
                    _ => v += 1,
                }
            }
            best = best.max(v);
        }
        self.widest = Some((t.version, best));
        best
    }

    fn layout(&mut self, t: &TextBuffer, cols: usize) -> &Layout {
        if self.layout.version != t.version || self.layout.cols != cols || (cols == 0 && !self.layout.rows.is_empty()) {
            self.layout = Layout::build(t, cols);
        }
        &self.layout
    }
}

pub struct EditorView<'a> {
    pub cfg: &'a EditorConfig,
    pub focused: bool,
    pub decor: &'a Decorations,
    /// The caret was moved by a command: scroll it to the middle of the view.
    pub reveal: bool,
    pub wrap: bool,
    /// Cmd / Ctrl-click goes to a definition (a language server serves this file).
    pub def_click: bool,
}

fn color(r: Rgba) -> Color32 {
    c(r)
}

impl EditorView<'_> {
    pub fn show(&self, ui: &mut egui::Ui, buf: &mut Buffer, view: &mut ViewState, events: &[Event]) -> EditorOutput {
        let mut out = EditorOutput::default();
        let m = Metrics::new(ui, self.cfg.font_size);
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let digits = buf.text.len_lines().to_string().len().max(3);
        let blame_w = if self.decor.blame_column.is_some() { BLAME_COLS as f32 * m.char_w } else { 0.0 };
        let gutter_w = (digits as f32 + 3.0) * m.char_w + blame_w;
        let text_left = rect.left() + gutter_w;
        let text_rect = Rect::from_min_max(pos2(text_left, rect.top()), rect.max);
        let rows_visible = (rect.height() / m.line_h).floor().max(1.0) as usize;
        let cols = if self.wrap { (((text_rect.width() - m.char_w * 2.0) / m.char_w).floor() as usize).max(20) } else { 0 };
        if self.wrap {
            buf.scroll.0 = 0.0;
        }

        // ---- input ----
        let mut moved = false;
        if self.focused {
            for ev in events {
                moved |= self.handle_event(buf, view, cols, ev, rows_visible, &mut out);
            }
        }

        // Mouse: click places the caret, drag selects, double-click selects a word,
        // Shift extends, Alt / Cmd-click adds a caret.
        // Horizontal scrollbar along the bottom, when lines are wider than the view (no wrap).
        let content_w = if self.wrap { 0.0 } else { view.widest(&buf.text) as f32 * m.char_w + m.char_w * 2.0 };
        let max_x = (content_w - text_rect.width()).max(0.0);
        let hbar = (max_x > 0.0).then(|| {
            let track = Rect::from_min_max(pos2(text_left, rect.bottom() - 10.0), pos2(rect.right() - 10.0, rect.bottom()));
            let thumb_w = (track.width() * text_rect.width() / content_w).max(20.0).min(track.width());
            let travel = (track.width() - thumb_w).max(1.0);
            let r = ui.interact(track, resp.id.with("hbar"), Sense::click_and_drag());
            let thumb_x = track.left() + buf.scroll.0.clamp(0.0, max_x) / max_x * travel;
            if (r.clicked() || r.drag_started())
                && let Some(p) = r.interact_pointer_pos()
                && !(thumb_x..=thumb_x + thumb_w).contains(&p.x)
            {
                // A press beside the thumb jumps there.
                buf.scroll.0 = ((p.x - track.left() - thumb_w / 2.0) / travel).clamp(0.0, 1.0) * max_x;
            } else if r.dragged() {
                buf.scroll.0 += r.drag_delta().x * max_x / travel;
            }
            if r.hovered() || r.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
            }
            (track, thumb_w, travel, r.hovered() || r.dragged())
        });
        let hl = view.highlights.clone();
        let (mut g_press, mut g_anchor) = (view.gutter_press, view.gutter_anchor);
        let layout = view.layout(&buf.text, cols);
        let n_rows = layout.row_count(buf.text.len_lines());
        let pos_at = |buf: &Buffer, layout: &Layout, p: Pos2| -> usize {
            let r = (((p.y - rect.top() + buf.scroll.1) / m.line_h).floor().max(0.0) as usize).min(n_rows.saturating_sub(1));
            let (line, start, end) = layout.row(&buf.text, r);
            let text = buf.text.line(line);
            let base = visual_col(&text, start);
            let vcol = ((p.x - text_left + buf.scroll.0) / m.char_w).round().max(0.0) as usize + base;
            buf.text.line_col_to_pos(line, char_col(&text, vcol).clamp(start, end))
        };
        let mods = ui.input(|i| i.modifiers);
        // The gutter (copane): a click on a change marker opens that change; other clicks select
        // whole lines, and dragging extends the range.
        let (press, down, ptr) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos()));
        if press
            && resp.hovered()
            && let Some(p) = ptr
            && p.x < text_left
        {
            g_press = true;
            let line = buf.text.pos_to_line_col(pos_at(buf, layout, pos2(text_left, p.y))).0;
            let ai = self.decor.ai.iter().any(|&(a, n)| if n == 0 { line == a } else { line >= a && line < a + n });
            let git = self.decor.git.as_ref().is_some_and(|g| g.contains_key(&line));
            out.clicked = true;
            if ai && p.x < rect.left() + 10.0 {
                out.gutter_peek = Some((line, true));
            } else if git && p.x >= text_left - 10.0 {
                out.gutter_peek = Some((line, false));
            } else {
                g_anchor = Some(line);
                select_lines(&mut buf.text, line, line);
            }
        } else if down
            && let (Some(anchor), Some(p)) = (g_anchor, ptr)
        {
            let line = buf.text.pos_to_line_col(pos_at(buf, layout, pos2(text_left, p.y))).0;
            select_lines(&mut buf.text, anchor, line);
            if p.y > rect.bottom() {
                buf.scroll.1 += m.line_h;
            } else if p.y < rect.top() {
                buf.scroll.1 -= m.line_h;
            }
        }
        // editor.copyOnSelect: a mouse selection is copied when the button comes up.
        if self.cfg.copy_on_select && (resp.drag_stopped() || resp.double_clicked() || (g_press && !down)) && buf.text.selections.iter().any(|s| !s.is_empty()) {
            out.copy = Some(copy_text(&buf.text));
        }
        let gutter_gesture = g_press;
        if !down {
            g_press = false;
            g_anchor = None;
        }
        let secondary = ui.input(|i| i.pointer.button_down(egui::PointerButton::Secondary) || i.pointer.button_released(egui::PointerButton::Secondary));
        if resp.secondary_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            // As VS Code: a right-click outside the selection moves the caret there first.
            let pos = pos_at(buf, layout, p);
            let inside = buf.text.selections.iter().any(|s| !s.is_empty() && pos >= s.start() && pos <= s.end());
            if !inside {
                buf.text.set_caret(pos);
                buf.text.goal_col = None;
            }
            out.clicked = true;
            out.context_menu = Some(p);
        } else if secondary || gutter_gesture {
            // A right-button drag selects nothing; the gutter handled its own press above.
        } else if resp.double_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let pos = pos_at(buf, layout, p);
            let (s, e) = buf.text.word_at(pos);
            buf.text.selections = vec![Selection { anchor: s, head: e }];
            out.clicked = true;
        } else if resp.drag_started() || resp.clicked() {
            // A drag is only recognized once the pointer has moved a few points, so anchor it
            // where the button went down, not where the pointer is now.
            let at = if resp.drag_started() { ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos()) } else { resp.interact_pointer_pos() };
            if let Some(p) = at {
                let pos = pos_at(buf, layout, p);
                if mods.shift {
                    let anchor = buf.text.primary().anchor;
                    buf.text.selections = vec![Selection { anchor, head: pos }];
                } else if self.def_click && mods.command && resp.clicked() {
                    buf.text.set_caret(pos);
                    out.definition = Some(pos);
                } else if mods.alt || (cfg!(target_os = "macos") && mods.mac_cmd) {
                    buf.text.selections.push(Selection::caret(pos));
                } else {
                    buf.text.set_caret(pos);
                }
                buf.text.goal_col = None;
                buf.text.break_undo_group();
            }
            out.clicked = true;
        } else if (resp.dragged() || resp.drag_stopped())
            && let Some(p) = ui.input(|i| i.pointer.interact_pos())
        {
            // The release frame counts too: the pointer can move and come up in the same frame,
            // and skipping it would leave the selection short of where the button was released.
            let pos = pos_at(buf, layout, p);
            let last = buf.text.selections.len() - 1;
            buf.text.selections[last].head = pos;
            // Auto-scroll when dragging past the edges (not once the button is up).
            if !resp.dragged() {
            } else if p.y > rect.bottom() {
                buf.scroll.1 += m.line_h;
            } else if p.y < rect.top() {
                buf.scroll.1 -= m.line_h;
            }
            if resp.dragged() && !self.wrap {
                if p.x > text_rect.right() - m.char_w {
                    buf.scroll.0 += m.char_w * 2.0;
                } else if p.x < text_left + m.char_w {
                    buf.scroll.0 -= m.char_w * 2.0;
                }
            }
        }
        if resp.hovered() {
            let hp = ui.input(|i| i.pointer.hover_pos());
            if let Some(p) = hp
                && p.x >= text_left
            {
                out.hover = Some((pos_at(buf, layout, p - vec2(m.char_w / 2.0, 0.0)), p));
            }
            let link = self.def_click && mods.command;
            ui.ctx().set_cursor_icon(if hp.is_some_and(|p| p.x >= text_left) {
                if link { egui::CursorIcon::PointingHand } else { egui::CursorIcon::Text }
            } else {
                egui::CursorIcon::Default
            });
            // editor.smoothScrolling off: the wheel moves whole steps at once.
            let d = if self.cfg.smooth_scrolling { ui.input(|i| i.smooth_scroll_delta) } else { raw_wheel(ui, m.line_h, rect.height()) };
            buf.scroll.1 -= d.y;
            if !self.wrap {
                buf.scroll.0 -= d.x;
            }
        }

        // ---- scroll bounds and caret visibility ----
        let t = &buf.text;
        let max_y = ((n_rows as f32) * m.line_h - m.line_h).max(0.0);
        let (cline, ccol) = t.pos_to_line_col(t.primary().head);
        let crow = layout.row_of(cline, ccol);
        if self.reveal {
            let y = crow as f32 * m.line_h;
            if y < buf.scroll.1 || y + m.line_h * 3.0 > buf.scroll.1 + rect.height() {
                buf.scroll.1 = y - rect.height() / 3.0;
            }
        }
        if moved {
            let y = crow as f32 * m.line_h;
            if y < buf.scroll.1 {
                buf.scroll.1 = y;
            } else if y + m.line_h > buf.scroll.1 + rect.height() {
                buf.scroll.1 = y + m.line_h - rect.height();
            }
            if !self.wrap {
                let x = visual_col(&t.line(cline), ccol) as f32 * m.char_w;
                let w = text_rect.width() - m.char_w * 2.0;
                if x < buf.scroll.0 {
                    buf.scroll.0 = (x - m.char_w * 4.0).max(0.0);
                } else if x > buf.scroll.0 + w {
                    buf.scroll.0 = x - w;
                }
            }
        }
        buf.scroll.1 = buf.scroll.1.clamp(0.0, max_y);
        buf.scroll.0 = buf.scroll.0.clamp(0.0, max_x);

        // ---- paint ----
        let t = &buf.text;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, c(col::BG));
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(text_left, rect.bottom())), 0.0, c(col::GUTTER_BG));
        let first = (buf.scroll.1 / m.line_h).floor() as usize;
        let y0 = rect.top() - (buf.scroll.1 - first as f32 * m.line_h);
        let caret_lines: Vec<usize> = t.selections.iter().map(|s| t.pos_to_line_col(s.head).0).collect();
        let text_painter = painter.with_clip_rect(text_rect);
        let last_row = (first + rows_visible + 1).min(n_rows.saturating_sub(1));
        let (first_line, last_line) = (layout.row(t, first.min(n_rows.saturating_sub(1))).0, layout.row(t, last_row).0);
        let occurrences = occurrences(t, first_line, last_line);
        let brackets = if self.focused { bracket_pair(t) } else { None };
        let find = self.decor.find.clone();
        let x_of = |text: &str, start: usize, col: usize| text_left - buf.scroll.0 + (visual_col(text, col) - visual_col(text, start)) as f32 * m.char_w;
        let mut line_cache: Option<(usize, String)> = None;
        for r in first..=last_row {
            if r >= n_rows {
                break;
            }
            let (line, start, end) = layout.row(t, r);
            let text = match &line_cache {
                Some((l, s)) if *l == line => s.clone(),
                _ => {
                    let s = t.line(line);
                    line_cache = Some((line, s.clone()));
                    s
                }
            };
            let y = y0 + (r - first) as f32 * m.line_h;
            let full = Rect::from_min_size(pos2(text_left, y), vec2(text_rect.width(), m.line_h));
            let is_caret_line = caret_lines.contains(&line);
            if is_caret_line && self.cfg.highlight_cursor && t.primary().is_empty() {
                text_painter.rect_filled(full, 0.0, c(col::CURRENT_LINE_BG));
            }
            // Conflict blocks.
            if let Some(cf) = self.decor.conflicts.iter().find(|cf| line >= cf.start && line <= cf.end) {
                let bg = if line == cf.start || line == cf.mid || line == cf.end || Some(line) == cf.base {
                    CONFLICT_MARKER_BG
                } else if line < cf.base.unwrap_or(cf.mid) {
                    CONFLICT_CURRENT_BG
                } else if line > cf.mid {
                    CONFLICT_INCOMING_BG
                } else {
                    CONFLICT_MARKER_BG
                };
                text_painter.rect_filled(full, 0.0, color(bg));
            }
            // Reload flash.
            if self.decor.flash_alpha > 0.0 && self.decor.flash.iter().any(|&(a, n)| line >= a && line < a + n) {
                text_painter.rect_filled(full, 0.0, c(col::RELOAD_BG).gamma_multiply(self.decor.flash_alpha));
            }
            let span_rect = |a: usize, b: usize| {
                let (a, b) = (a.clamp(start, end), b.clamp(start, end));
                Rect::from_min_max(pos2(x_of(&text, start, a), y), pos2(x_of(&text, start, b), y + m.line_h))
            };
            // Word occurrences, find matches, bracket pair.
            for &(l, a, b) in &occurrences {
                if l == line && b > start && a < end.max(start + 1) {
                    text_painter.rect_filled(span_rect(a, b), 2.0, c(col::WORD_OCCURRENCE_BG));
                }
            }
            if let Some(f) = &find {
                let from = f.partition_point(|mm| mm.line < line);
                for (i, mm) in f[from..].iter().enumerate().take_while(|(_, mm)| mm.line == line) {
                    if mm.end > start && mm.start < end.max(start + 1) {
                        let current = self.decor.find_current == Some(from + i);
                        text_painter.rect_filled(span_rect(mm.start, mm.end), 2.0, c(if current { col::FIND_CURRENT_BG } else { col::FIND_MATCH_BG }));
                    }
                }
            }
            if let Some((p1, p2)) = brackets {
                for p in [p1, p2] {
                    let (bl, bc) = t.pos_to_line_col(p);
                    if bl == line && bc >= start && (bc < end || (bc == end && end == t.line_len(line))) {
                        let r = span_rect(bc, bc + 1);
                        text_painter.rect_filled(r, 2.0, c(col::BRACKET_MATCH_BG));
                        text_painter.rect_stroke(r, 2.0, Stroke::new(1.0, c(col::DIM)), egui::StrokeKind::Inside);
                    }
                }
            }
            // Selections on this row.
            let line_start = t.rope().line_to_char(line);
            let line_len = t.line_len(line);
            for s in &t.selections {
                if s.is_empty() || s.end() < line_start + start || s.start() > line_start + end + 1 {
                    continue;
                }
                if s.end() == line_start + start && s.start() < line_start + start {
                    continue;
                }
                let a = s.start().max(line_start + start) - line_start;
                let b = s.end().min(line_start + end) - line_start;
                let mut xb = x_of(&text, start, b);
                if s.end() > line_start + line_len && end == line_len {
                    xb += m.char_w * 0.6; // the line break is selected
                }
                text_painter.rect_filled(Rect::from_min_max(pos2(x_of(&text, start, a), y), pos2(xb, y + m.line_h)), 0.0, c(col::SELECTION_BG));
            }
            // Indent guides (first row of a line only).
            if self.cfg.indent_guides && start == 0 {
                let indent = visual_col(&text, t.first_non_blank(line));
                let mut g = TAB;
                while g < indent {
                    let x = text_left - buf.scroll.0 + g as f32 * m.char_w + 0.5;
                    text_painter.vline(x, y..=y + m.line_h, Stroke::new(1.0, c(col::INDENT_GUIDE)));
                    g += TAB;
                }
            }
            // AI change marker in the gutter.
            for &(a, n) in &self.decor.ai {
                if n == 0 && line == a && start == 0 {
                    painter.rect_filled(Rect::from_min_size(pos2(rect.left() + 1.0, y - 1.0), vec2(6.0, 2.0)), 0.0, c(col::AI_EDIT));
                } else if line >= a && line < a + n {
                    painter.rect_filled(Rect::from_min_size(pos2(rect.left() + 2.0, y), vec2(3.0, m.line_h)), 0.0, c(col::AI_EDIT));
                }
            }
            // Git change marker, at the gutter's right edge.
            if let Some(g) = &self.decor.git
                && let Some(ch) = g.get(&line)
            {
                let x = text_left - 5.0;
                match ch {
                    LineChange::Add => {
                        painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(3.0, m.line_h)), 0.0, c(col::GIT_ADD));
                    }
                    LineChange::Mod => {
                        painter.rect_filled(Rect::from_min_size(pos2(x, y), vec2(3.0, m.line_h)), 0.0, c(col::GIT_MOD));
                    }
                    LineChange::Del if start == 0 => {
                        let pts = vec![pos2(x - 2.0, y - 3.0), pos2(x + 4.0, y), pos2(x - 2.0, y + 3.0)];
                        painter.add(egui::Shape::convex_polygon(pts, c(col::GIT_DEL), Stroke::NONE));
                    }
                    LineChange::Del => {}
                }
            }
            // Text.
            let ty = y + (m.line_h - m.font.size) / 2.0 - 1.0;
            let spans = hl.as_ref().and_then(|h| h.get(line)).map(Vec::as_slice).unwrap_or(&[]);
            let job = row_job(&text, start, end, spans, &m);
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            text_painter.galley(pos2(text_left - buf.scroll.0, ty), galley, c(col::TEXT));
            let mut lens_here = false;
            if let Some(dg) = &self.decor.diags {
                for d in dg.0.iter().filter(|d| d.start.0 <= line && d.end.0 >= line) {
                    let a = if d.start.0 == line { d.start.1 } else { 0 };
                    let z = if d.end.0 == line { d.end.1 } else { text.chars().count() };
                    let (a, mut z) = (a.max(start), z.min(end));
                    if a > z || (a == z && !(a == d.start.1 && d.start.0 == line)) {
                        continue;
                    }
                    if z == a {
                        z = a + 1;
                    }
                    let (x0, x1) = (x_of(&text, start, a), x_of(&text, start, a) + (visual_col(&text, z) as f32 - visual_col(&text, a) as f32).max(1.0) * m.char_w);
                    squiggle(&text_painter, x0, x1, y + m.line_h - 2.5, severity_color(d.severity));
                }
                if let Some((sev, msg)) = dg.1.get(&line)
                    && end == t.line_len(line)
                {
                    lens_here = true;
                    let x = x_of(&text, start, end) + m.char_w * 3.0;
                    let first: String = msg.lines().next().unwrap_or("").chars().take(160).collect();
                    text_painter.text(pos2(x, ty), egui::Align2::LEFT_TOP, first, FontId::proportional(m.font.size * 0.9), severity_color(*sev).gamma_multiply(0.75));
                }
            }
            if let Some(bc) = &self.decor.blame_column
                && start == 0
                && let Some(label) = bc.get(line)
            {
                let small = FontId::monospace(m.font.size * 0.85);
                painter.with_clip_rect(Rect::from_min_size(pos2(rect.left(), y), vec2(blame_w - m.char_w, m.line_h))).text(
                    pos2(rect.left() + m.char_w * 0.5, y + m.line_h / 2.0),
                    egui::Align2::LEFT_CENTER,
                    label,
                    small,
                    c(col::INLINE_BLAME),
                );
            }
            if let Some((bl, text_b)) = &self.decor.inline_blame
                && !lens_here
                && *bl == line
                && end == t.line_len(line)
            {
                let x = x_of(&text, start, end) + m.char_w * 3.0;
                text_painter.text(pos2(x, ty), egui::Align2::LEFT_TOP, text_b, FontId::proportional(m.font.size * 0.9), c(col::INLINE_BLAME));
            }
            if start > 0 {
                // A wrapped row: a faint mark in the gutter.
                painter.text(pos2(text_left - m.char_w * 1.5, ty), egui::Align2::RIGHT_TOP, "↪", m.font.clone(), c(col::INDENT_GUIDE));
            } else {
                let num_color = if is_caret_line { c(col::TEXT) } else { c(col::GUTTER_FG) };
                painter.text(pos2(text_left - m.char_w * 1.5, ty), egui::Align2::RIGHT_TOP, (line + 1).to_string(), m.font.clone(), num_color);
            }
        }
        {
            let (line, colx) = t.pos_to_line_col(t.primary().head);
            let r = layout.row_of(line, colx);
            if r >= first && r <= first + rows_visible {
                let (_, start, _) = layout.row(t, r);
                let x = x_of(&t.line(line), start, colx);
                let y = y0 + (r - first) as f32 * m.line_h;
                out.caret = Some(Rect::from_min_size(pos2(x, y), vec2(2.0, m.line_h)));
            }
        }
        // Carets (blink only while focused).
        if self.focused {
            let blink_on = (ui.input(|i| i.time) * 1.0).fract() < 0.6;
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            for (i, s) in t.selections.iter().enumerate() {
                let (line, colx) = t.pos_to_line_col(s.head);
                let r = layout.row_of(line, colx);
                if r < first || r > first + rows_visible + 1 {
                    continue;
                }
                let (_, start, _) = layout.row(t, r);
                let text = t.line(line);
                let x = x_of(&text, start, colx);
                let y = y0 + (r - first) as f32 * m.line_h;
                if blink_on || moved {
                    let cr = match self.cfg.cursor_style {
                        CursorStyle::Line => Rect::from_min_size(pos2(x - 1.0, y + 1.0), vec2(2.0, m.line_h - 2.0)),
                        CursorStyle::Block => Rect::from_min_size(pos2(x, y + 1.0), vec2(m.char_w, m.line_h - 2.0)),
                        CursorStyle::Underline => Rect::from_min_size(pos2(x, y + m.line_h - 3.0), vec2(m.char_w, 2.0)),
                    };
                    let color = if self.cfg.cursor_style == CursorStyle::Block { c(col::CURSOR).gamma_multiply(0.6) } else { c(col::CURSOR) };
                    text_painter.rect_filled(cr, 0.0, color);
                }
                // IME candidate window placement, at the primary caret.
                if i == t.selections.len() - 1 {
                    let cursor_rect = Rect::from_min_size(pos2(x, y), vec2(2.0, m.line_h));
                    ui.output_mut(|o| {
                        o.ime = Some(egui::output::IMEOutput { purpose: Default::default(), rect, cursor_rect, should_interrupt_composition: false });
                    });
                }
            }
        }
        // The peek: what an AI change replaced, under its last line.
        if let Some(pk) = &self.decor.peek {
            let after_row = layout.row_of(pk.after, usize::MAX);
            if after_row + 1 >= first {
                let y = y0 + (after_row + 1 - first) as f32 * m.line_h;
                let shown = pk.removed.len().min(12);
                let h = (shown as f32 + 1.6) * m.line_h + if shown == 0 { m.line_h * 0.2 } else { 0.0 };
                let r = Rect::from_min_size(pos2(text_left + 4.0, y + 2.0), vec2(text_rect.width() - 16.0, h));
                painter.rect_filled(r, 4.0, c(col::PANEL_BG));
                painter.rect_stroke(r, 4.0, Stroke::new(1.0, c(col::AI_EDIT)), egui::StrokeKind::Inside);
                painter.text(pos2(r.left() + 10.0, r.top() + 4.0), egui::Align2::LEFT_TOP, &pk.title, FontId::proportional(12.0), c(col::AI_EDIT));
                let body = painter.with_clip_rect(r.shrink(2.0));
                for (i, l) in pk.removed.iter().take(shown).enumerate() {
                    let ly = r.top() + (i as f32 + 1.2) * m.line_h;
                    body.rect_filled(Rect::from_min_size(pos2(r.left() + 2.0, ly), vec2(r.width() - 4.0, m.line_h)), 0.0, c(col::DIFF_REMOVED_BG));
                    body.text(pos2(r.left() + 10.0, ly + (m.line_h - m.font.size) / 2.0 - 1.0), egui::Align2::LEFT_TOP, format!("- {}", expand_tabs(l)), m.font.clone(), c(col::TEXT));
                }
                if pk.removed.len() > shown {
                    body.text(pos2(r.right() - 10.0, r.bottom() - 4.0), egui::Align2::RIGHT_BOTTOM, format!("…{} more", pk.removed.len() - shown), FontId::proportional(11.0), c(col::DIM));
                }
            }
        }
        // Vertical scrollbar thumb, with find matches marked along it.
        if n_rows as f32 * m.line_h > rect.height() {
            let total = n_rows as f32 * m.line_h + rect.height() - m.line_h;
            let h = (rect.height() / total * rect.height()).max(20.0);
            let tt = buf.scroll.1 / (total - rect.height()).max(1.0);
            let y = rect.top() + tt * (rect.height() - h);
            painter.rect_filled(Rect::from_min_size(pos2(rect.right() - 8.0, y), vec2(6.0, h)), 3.0, c(col::SCROLL_THUMB));
        }
        if let Some((track, thumb_w, travel, hot)) = hbar {
            let x = track.left() + buf.scroll.0 / max_x * travel;
            let h = if hot { 8.0 } else { 6.0 };
            painter.rect_filled(Rect::from_min_size(pos2(x, track.bottom() - h - 2.0), vec2(thumb_w, h)), 3.0, c(col::SCROLL_THUMB));
        }
        if let Some(f) = &find {
            let n = t.len_lines().max(1) as f32;
            let mut last_y = f32::MIN;
            for mm in f.iter() {
                let y = rect.top() + mm.line as f32 / n * rect.height();
                if y - last_y >= 2.0 {
                    painter.rect_filled(Rect::from_min_size(pos2(rect.right() - 4.0, y), vec2(4.0, 2.0)), 0.0, c(col::FIND_CURRENT_BG));
                    last_y = y;
                }
            }
        }
        view.gutter_press = g_press;
        view.gutter_anchor = g_anchor;
        out
    }

    /// Handles one input event; returns whether the caret moved or the text changed (scroll to it).
    fn handle_event(&self, buf: &mut Buffer, view: &mut ViewState, cols: usize, ev: &Event, page: usize, out: &mut EditorOutput) -> bool {
        let t = &mut buf.text;
        match ev {
            Event::Text(s) | Event::Ime(egui::ImeEvent::Commit(s)) => {
                if s.is_empty() {
                    return false;
                }
                self.type_text(t, s);
                true
            }
            Event::Paste(s) => {
                paste(t, s);
                true
            }
            Event::Copy => {
                out.copy = Some(copy_text(t));
                false
            }
            Event::Cut => {
                out.copy = Some(copy_text(t));
                cut(t);
                true
            }
            Event::Key { key, pressed: true, modifiers, .. } => self.handle_key(t, view, cols, *key, *modifiers, page),
            _ => false,
        }
    }

    fn type_text(&self, t: &mut TextBuffer, s: &str) {
        let mut chars = s.chars();
        let ch = chars.next().unwrap();
        let single = chars.next().is_none();
        if single && self.cfg.auto_closing_brackets {
            // Typing a closer that is already next: step over it.
            if CLOSERS.iter().any(|(_, cl)| *cl == ch) && t.selections.iter().all(|sel| sel.is_empty() && t.char_at(sel.head) == Some(ch)) {
                t.move_carets(false, |_, s| s.head + 1);
                return;
            }
            if let Some(&(open, close)) = CLOSERS.iter().find(|(o, _)| *o == ch) {
                let quote = open == close;
                let wraps = t.selections.iter().all(|s| !s.is_empty());
                let can_pair = t.selections.iter().all(|s| {
                    let next = t.char_at(s.end());
                    let prev = s.start().checked_sub(1).and_then(|p| t.char_at(p));
                    next.is_none_or(|c| c.is_whitespace() || ")]}>,;".contains(c))
                        && !(quote && prev.is_some_and(duet_core::text::is_word))
                });
                if wraps {
                    let before: Vec<Selection> = t.selections.clone();
                    t.edit_selections(EditKind::Other, |_, sel| format!("{open}{sel}{close}"));
                    // Keep the wrapped text selected.
                    let mut shift = 0;
                    let mut order: Vec<usize> = (0..before.len()).collect();
                    order.sort_by_key(|&i| before[i].start());
                    for i in order {
                        let s = before[i];
                        let start = s.start() + shift + 1;
                        t.selections[i] = Selection { anchor: start, head: start + (s.end() - s.start()) };
                        shift += 2;
                    }
                    return;
                }
                if can_pair {
                    t.edit_selections(EditKind::Insert, |_, _| format!("{open}{close}"));
                    t.move_carets(false, |_, s| s.head - 1);
                    return;
                }
            }
        }
        t.edit_selections(EditKind::Insert, |_, _| s.to_string());
    }

    fn handle_key(&self, t: &mut TextBuffer, view: &mut ViewState, cols: usize, key: Key, m: Modifiers, page: usize) -> bool {
        let mac = cfg!(target_os = "macos");
        let shift = m.shift;
        let word = crate::keys::word_mod(m);
        // Mac: Cmd+←/→ line ends, Cmd+↑/↓ file ends. Elsewhere Ctrl+Home/End.
        let line_mod = mac && m.mac_cmd;
        match key {
            Key::ArrowLeft => {
                if !shift && !word && !line_mod && t.selections.iter().any(|s| !s.is_empty()) {
                    t.move_carets(false, |_, s| s.start());
                } else if line_mod {
                    t.move_carets(shift, |t, s| home(t, s.head));
                } else if word {
                    t.move_carets(shift, |t, s| t.word_left(s.head));
                } else {
                    t.move_carets(shift, |_, s| s.head.saturating_sub(1));
                }
                t.goal_col = None;
            }
            Key::ArrowRight => {
                if !shift && !word && !line_mod && t.selections.iter().any(|s| !s.is_empty()) {
                    t.move_carets(false, |_, s| s.end());
                } else if line_mod {
                    t.move_carets(shift, |t, s| line_end(t, s.head));
                } else if word {
                    t.move_carets(shift, |t, s| t.word_right(s.head));
                } else {
                    let n = t.len_chars();
                    t.move_carets(shift, |_, s| (s.head + 1).min(n));
                }
                t.goal_col = None;
            }
            Key::ArrowUp | Key::ArrowDown if line_mod => {
                let n = t.len_chars();
                t.move_carets(shift, |_, _| if key == Key::ArrowUp { 0 } else { n });
            }
            Key::ArrowUp => vertical(t, view, cols, -1, shift),
            Key::ArrowDown => vertical(t, view, cols, 1, shift),
            Key::PageUp => vertical(t, view, cols, -(page as isize), shift),
            Key::PageDown => vertical(t, view, cols, page as isize, shift),
            Key::Home if m.command => t.move_carets(shift, |_, _| 0),
            Key::End if m.command => {
                let n = t.len_chars();
                t.move_carets(shift, |_, _| n)
            }
            Key::Home => t.move_carets(shift, |t, s| home(t, s.head)),
            Key::End => t.move_carets(shift, |t, s| line_end(t, s.head)),
            Key::Backspace => {
                if t.selections.iter().all(|s| s.is_empty()) {
                    if line_mod {
                        t.move_carets(true, |t, s| t.rope().line_to_char(t.pos_to_line_col(s.head).0));
                    } else if word {
                        t.move_carets(true, |t, s| t.word_left(s.head));
                    } else {
                        // Delete a pair of brackets typed together, else one char (a whole indent
                        // level when in leading spaces).
                        let pairs: Vec<bool> = t
                            .selections
                            .iter()
                            .map(|s| {
                                s.head > 0
                                    && CLOSERS.iter().any(|(o, cl)| t.char_at(s.head - 1) == Some(*o) && t.char_at(s.head) == Some(*cl))
                            })
                            .collect();
                        t.move_carets(true, |t, s| {
                            let (line, col) = t.pos_to_line_col(s.head);
                            let lead = t.first_non_blank(line);
                            let text = t.line(line);
                            if col > 0 && col <= lead && text.chars().take(col).all(|c| c == ' ') {
                                let rem = (col - 1) % t.indent.width.max(1) + 1;
                                s.head - rem
                            } else {
                                s.head.saturating_sub(1)
                            }
                        });
                        if pairs.iter().any(|p| *p) {
                            let n = t.len_chars();
                            for s in t.selections.iter_mut() {
                                s.anchor = (s.anchor + 1).min(n);
                            }
                        }
                    }
                }
                t.edit_selections(EditKind::Delete, |_, _| String::new());
            }
            Key::Delete => {
                if t.selections.iter().all(|s| s.is_empty()) {
                    let n = t.len_chars();
                    if word {
                        t.move_carets(true, |t, s| t.word_right(s.head));
                    } else {
                        t.move_carets(true, |_, s| (s.head + 1).min(n));
                    }
                }
                t.edit_selections(EditKind::Delete, |_, _| String::new());
            }
            Key::Enter => {
                let unit = t.indent.text();
                let indents: Vec<String> = t
                    .selections
                    .iter()
                    .map(|s| {
                        if !self.cfg.auto_indent {
                            return String::new();
                        }
                        let (line, col) = t.pos_to_line_col(s.start());
                        let text = t.line(line);
                        let lead: String = text.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
                        let before = text.chars().take(col).collect::<String>();
                        let opens = before.trim_end().ends_with(['{', '[', '(', ':']);
                        if opens { format!("{lead}{unit}") } else { lead }
                    })
                    .collect();
                // Between brackets: put the closer on its own line.
                let splits: Vec<bool> = t
                    .selections
                    .iter()
                    .map(|s| {
                        s.start() > 0
                            && matches!((t.char_at(s.start() - 1), t.char_at(s.end())), (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')')))
                    })
                    .collect();
                t.break_undo_group();
                t.edit_selections(EditKind::Other, |i, _| {
                    if splits[i] && self.cfg.auto_indent {
                        let outer = indents[i].strip_suffix(unit.as_str()).unwrap_or("");
                        format!("\n{}\n{}", indents[i], outer)
                    } else {
                        format!("\n{}", indents[i])
                    }
                });
                // Back up from the closer's line to the indented one.
                let mut i = 0;
                t.move_carets(false, |t, s| {
                    let split = splits.get(i).copied().unwrap_or(false);
                    i += 1;
                    if split {
                        let (line, _) = t.pos_to_line_col(s.head);
                        t.line_col_to_pos(line - 1, usize::MAX)
                    } else {
                        s.head
                    }
                });
            }
            Key::Escape => {
                if t.selections.len() > 1 {
                    let p = t.primary();
                    t.selections = vec![Selection::caret(p.head)];
                } else {
                    let h = t.primary().head;
                    t.set_caret(h);
                }
            }
            _ => return false,
        }
        true
    }
}

/// Up / Down by rows (visual rows when wrapping), keeping the column the move started from.
fn vertical(t: &mut TextBuffer, view: &mut ViewState, cols: usize, delta: isize, extend: bool) {
    let layout = view.layout(t, cols);
    let n_rows = layout.row_count(t.len_lines()) as isize;
    let goal = t.goal_col.unwrap_or_else(|| {
        let (line, col) = t.pos_to_line_col(t.primary().head);
        let (_, start, _) = layout.row(t, layout.row_of(line, col));
        let text = t.line(line);
        visual_col(&text, col) - visual_col(&text, start)
    });
    let targets: Vec<usize> = t
        .selections
        .iter()
        .map(|s| {
            let (line, col) = t.pos_to_line_col(s.head);
            let target = layout.row_of(line, col) as isize + delta;
            if target < 0 {
                return 0;
            }
            if target >= n_rows {
                return t.len_chars();
            }
            let (tl, start, end) = layout.row(t, target as usize);
            let text = t.line(tl);
            let mut c = char_col(&text, visual_col(&text, start) + goal).clamp(start, end);
            // Past the end of a wrapped row: stay on it, not at the next row's start.
            if c == end && end < t.line_len(tl) && end > start {
                c = end - 1;
            }
            t.line_col_to_pos(tl, c)
        })
        .collect();
    let mut i = 0;
    t.move_carets(extend, |_, _| {
        i += 1;
        targets[i - 1]
    });
    t.goal_col = Some(goal);
}

/// One row of text as styled runs: syntax colours from `spans` (byte offsets in the line).
fn row_job(text: &str, start: usize, end: usize, spans: &[duet_syntax::Span], m: &Metrics) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut run = String::new();
    let mut run_cap: Option<&'static str> = None;
    let flush = |job: &mut LayoutJob, run: &mut String, cap: Option<&'static str>| {
        if run.is_empty() {
            return;
        }
        let st = syntax_style(cap.unwrap_or("default"));
        let fmt = TextFormat {
            font_id: if st.bold { m.bold.clone() } else { m.font.clone() },
            color: c(st.fg),
            italics: st.italic,
            underline: if st.underline { Stroke::new(1.0, c(st.fg)) } else { Stroke::NONE },
            ..Default::default()
        };
        job.append(run, 0.0, fmt);
        run.clear();
    };
    let mut v = 0usize;
    let mut si = 0usize;
    for (ci, (bi, ch)) in text.char_indices().enumerate() {
        let w = if ch == '\t' { TAB - v % TAB } else { 1 };
        if ci >= end {
            break;
        }
        if ci < start {
            v += w;
            continue;
        }
        while si < spans.len() && (spans[si].end as usize) <= bi {
            si += 1;
        }
        let cap = spans.get(si).filter(|s| (s.start as usize) <= bi).map(|s| s.capture);
        if cap != run_cap {
            flush(&mut job, &mut run, run_cap);
            run_cap = cap;
        }
        if ch == '\t' {
            run.extend(std::iter::repeat_n(' ', w));
        } else {
            run.push(ch);
        }
        v += w;
    }
    flush(&mut job, &mut run, run_cap);
    job
}

/// Other places of the word at the caret (or of the selected text) on lines first..=last:
/// (line, start, end) char columns.
fn occurrences(t: &TextBuffer, first: usize, last: usize) -> Vec<(usize, usize, usize)> {
    if t.selections.len() > 1 {
        return vec![];
    }
    let p = t.primary();
    let (needle, whole, own) = if p.is_empty() {
        let (s, e) = t.word_at(p.head);
        if e <= s || !t.char_at(s).is_some_and(duet_core::text::is_word) {
            return vec![];
        }
        (t.slice(s, e), true, s)
    } else {
        let s = t.slice(p.start(), p.end());
        if s.contains('\n') || s.trim().is_empty() || s.chars().count() > 200 {
            return vec![];
        }
        (s, false, p.start())
    };
    let n: Vec<char> = needle.chars().collect();
    let mut out = vec![];
    for line in first..=last.min(t.len_lines().saturating_sub(1)) {
        let text = t.line(line);
        if !text.contains(&needle) {
            continue;
        }
        let hay: Vec<char> = text.chars().collect();
        let base = t.rope().line_to_char(line);
        let mut i = 0;
        while i + n.len() <= hay.len() {
            if hay[i..i + n.len()] == n[..] {
                let e = i + n.len();
                let bounded = !whole || ((i == 0 || !duet_core::text::is_word(hay[i - 1])) && (e == hay.len() || !duet_core::text::is_word(hay[e])));
                if bounded && base + i != own {
                    out.push((line, i, e));
                }
                if bounded {
                    i = e;
                    continue;
                }
            }
            i += 1;
        }
    }
    // A word seen only at the caret isn't worth marking.
    out
}

/// The bracket at (or just before) the caret and its partner.
fn bracket_pair(t: &TextBuffer) -> Option<(usize, usize)> {
    let p = t.primary();
    if !p.is_empty() {
        return None;
    }
    let at = |pos: usize| t.char_at(pos).and_then(|c| BRACKETS.iter().find(|(o, cl)| *o == c || *cl == c).map(|b| (pos, c, *b)));
    let (pos, ch, (open, close)) = at(p.head).or_else(|| p.head.checked_sub(1).and_then(at))?;
    const LIMIT: usize = 50_000;
    let rope = t.rope();
    let mut depth = 0i32;
    if ch == open {
        for (i, c) in rope.chars_at(pos).enumerate().take(LIMIT) {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
                if depth == 0 {
                    return Some((pos, pos + i));
                }
            }
        }
    } else {
        let mut it = rope.chars_at(pos + 1);
        let mut i = pos + 1;
        while let Some(c) = it.prev() {
            i -= 1;
            if pos - i > LIMIT {
                break;
            }
            if c == close {
                depth += 1;
            } else if c == open {
                depth -= 1;
                if depth == 0 {
                    return Some((i, pos));
                }
            }
        }
    }
    None
}

/// Home: the first non-blank column, or column 0 when already there.
fn home(t: &TextBuffer, pos: usize) -> usize {
    let (line, col) = t.pos_to_line_col(pos);
    let first = t.first_non_blank(line);
    let start = t.rope().line_to_char(line);
    if col == first { start } else { start + first }
}

fn line_end(t: &TextBuffer, pos: usize) -> usize {
    let (line, _) = t.pos_to_line_col(pos);
    t.line_col_to_pos(line, usize::MAX)
}

/// Copy: the selection, or the whole line when nothing is selected (VS Code).
pub fn copy_text(t: &TextBuffer) -> String {
    if t.selections.iter().all(|s| s.is_empty()) {
        let (line, _) = t.pos_to_line_col(t.primary().head);
        return format!("{}\n", t.line(line));
    }
    t.selected_text()
}

pub fn cut(t: &mut TextBuffer) {
    if t.selections.iter().all(|s| s.is_empty()) {
        // Cut the caret's whole line.
        let (line, _) = t.pos_to_line_col(t.primary().head);
        let start = t.rope().line_to_char(line);
        let end = if line + 1 < t.len_lines() { t.rope().line_to_char(line + 1) } else { t.len_chars() };
        t.replace_range(start, end, "", EditKind::Other);
        return;
    }
    t.edit_selections(EditKind::Other, |_, _| String::new());
}

/// Paste: one line per caret when the clipboard has as many lines as there are carets.
pub fn paste(t: &mut TextBuffer, s: &str) {
    let s = s.replace("\r\n", "\n");
    let parts: Vec<&str> = s.split('\n').collect();
    let n = t.selections.len();
    t.break_undo_group();
    if n > 1 && parts.len() == n {
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| t.selections[i].start());
        let mut rank = vec![0; n];
        for (r, i) in order.into_iter().enumerate() {
            rank[i] = r;
        }
        t.edit_selections(EditKind::Other, |i, _| parts[rank[i]].to_string());
    } else {
        t.edit_selections(EditKind::Other, |_, _| s.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tab_columns() {
        assert_eq!(visual_col("\tab", 1), 4);
        assert_eq!(visual_col("a\tb", 2), 4);
        assert_eq!(char_col("\tab", 4), 1);
        assert_eq!(char_col("\tab", 1), 0);
        assert_eq!(char_col("\tab", 3), 1);
        assert_eq!(expand_tabs("a\tb"), "a   b");
    }

    #[test]
    fn wrap_layout() {
        let t = TextBuffer::new("short\naaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk\nx");
        let l = Layout::build(&t, 20);
        // The long line breaks after spaces: "aaaa bbbb cccc dddd " / "eeee ffff gggg hhhh " / ...
        assert_eq!(l.row_count(3), 5);
        assert_eq!(l.row(&t, 1), (1, 0, 20));
        assert_eq!(l.row(&t, 2), (1, 20, 40));
        assert_eq!(l.row(&t, 3), (1, 40, 54));
        assert_eq!(l.row(&t, 4), (2, 0, 1));
        assert_eq!(l.row_of(1, 25), 2);
        assert_eq!(l.row_of(2, 0), 4);
        let none = Layout::build(&t, 0);
        assert_eq!(none.row_count(3), 3);
        assert_eq!(none.row(&t, 1), (1, 0, 54));
        // Down moves by visual rows.
        let mut t = t;
        let mut v = ViewState::default();
        t.set_caret(t.line_col_to_pos(1, 3));
        vertical(&mut t, &mut v, 20, 1, false);
        assert_eq!(t.pos_to_line_col(t.primary().head), (1, 23));
    }

    #[test]
    fn brackets() {
        let mut t = TextBuffer::new("f(a[1], {b})");
        t.set_caret(1);
        assert_eq!(bracket_pair(&t), Some((1, 11)));
        t.set_caret(12); // just after the last ')'
        assert_eq!(bracket_pair(&t), Some((1, 11)));
        t.set_caret(8);
        assert_eq!(bracket_pair(&t), Some((8, 10)));
    }

    #[test]
    fn copy_cut_paste() {
        let mut t = TextBuffer::new("one\ntwo\n");
        assert_eq!(copy_text(&t), "one\n");
        cut(&mut t);
        assert_eq!(t.text(), "two\n");
        t.selections = vec![Selection::caret(0), Selection::caret(4)];
        paste(&mut t, "A\nB");
        assert_eq!(t.text(), "Atwo\nB");
    }
}
