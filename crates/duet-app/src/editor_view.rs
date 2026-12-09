//! The code editor widget: draws a buffer (gutter, text, selections, carets) and edits it from
//! keyboard and mouse input. Port of the drawing / input parts of copane's
//! `editor/CodeEditorRenderable.ts`; highlighting and decorations come in phase 3.

use crate::style::c;
use duet_core::buffers::Buffer;
use duet_core::config::{CursorStyle, EditorConfig};
use duet_core::text::{EditKind, Selection, TextBuffer};
use duet_core::theme::ui as col;
use egui::{Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, pos2, vec2};

pub const TAB: usize = 4;

/// What the editor asks of the app after a frame.
#[derive(Default)]
pub struct EditorOutput {
    pub copy: Option<String>,
    pub clicked: bool,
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
    pub char_w: f32,
    pub line_h: f32,
}

impl Metrics {
    pub fn new(ui: &egui::Ui, size: f32) -> Self {
        let font = FontId::monospace(size);
        let char_w = ui.fonts_mut(|f| f.glyph_width(&font, 'M'));
        let line_h = (size * 1.45).round();
        Self { font, char_w, line_h }
    }
}

const CLOSERS: &[(char, char)] = &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\''), ('`', '`')];

/// What is drawn over the text besides the buffer: AI change marks, the reload flash, the peek.
#[derive(Default)]
pub struct Decorations {
    /// Unreviewed AI changes: (first line, line count); 0 lines marks a deletion.
    pub ai: Vec<(usize, usize)>,
    /// Lines just reloaded from disk, and how strongly to show them (1 → 0 as it fades).
    pub flash: Vec<(usize, usize)>,
    pub flash_alpha: f32,
    /// Under line `after`: the lines an AI change replaced, with a hint.
    pub peek: Option<Peek>,
}

pub struct Peek {
    pub after: usize,
    pub removed: Vec<String>,
    pub title: String,
}

pub struct EditorView<'a> {
    pub cfg: &'a EditorConfig,
    pub focused: bool,
    pub decor: &'a Decorations,
    /// The caret was moved by a command: scroll it to the middle of the view.
    pub reveal: bool,
}

impl EditorView<'_> {
    pub fn show(&self, ui: &mut egui::Ui, buf: &mut Buffer, events: &[Event]) -> EditorOutput {
        let mut out = EditorOutput::default();
        let m = Metrics::new(ui, self.cfg.font_size);
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let lines = buf.text.len_lines();
        let digits = lines.to_string().len().max(3);
        let gutter_w = (digits as f32 + 3.0) * m.char_w;
        let text_left = rect.left() + gutter_w;
        let text_rect = Rect::from_min_max(pos2(text_left, rect.top()), rect.max);
        let rows_visible = (rect.height() / m.line_h).floor().max(1.0) as usize;

        // ---- input ----
        let mut moved = false;
        if self.focused {
            for ev in events {
                moved |= self.handle_event(buf, ev, rows_visible, &mut out);
            }
        }

        // Mouse: click places the caret, drag selects, double-click selects a word,
        // Shift extends, Alt / Cmd-click adds a caret.
        let pos_at = |buf: &Buffer, p: Pos2| -> usize {
            let line = (((p.y - rect.top() + buf.scroll.1) / m.line_h).floor().max(0.0) as usize).min(lines.saturating_sub(1));
            let vcol = ((p.x - text_left + buf.scroll.0) / m.char_w).round().max(0.0) as usize;
            let text = buf.text.line(line);
            buf.text.line_col_to_pos(line, char_col(&text, vcol))
        };
        let mods = ui.input(|i| i.modifiers);
        if resp.double_clicked()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let pos = pos_at(buf, p);
            let (s, e) = buf.text.word_at(pos);
            buf.text.selections = vec![Selection { anchor: s, head: e }];
            out.clicked = true;
        } else if resp.drag_started() || resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let pos = pos_at(buf, p);
                if mods.shift {
                    let anchor = buf.text.primary().anchor;
                    buf.text.selections = vec![Selection { anchor, head: pos }];
                } else if mods.alt || (cfg!(target_os = "macos") && mods.mac_cmd) {
                    buf.text.selections.push(Selection::caret(pos));
                } else {
                    buf.text.set_caret(pos);
                }
                buf.text.goal_col = None;
                buf.text.break_undo_group();
            }
            out.clicked = true;
        } else if resp.dragged()
            && let Some(p) = ui.input(|i| i.pointer.interact_pos())
        {
            let pos = pos_at(buf, p);
            let last = buf.text.selections.len() - 1;
            buf.text.selections[last].head = pos;
            // Auto-scroll when dragging past the edges.
            if p.y > rect.bottom() {
                buf.scroll.1 += m.line_h;
            } else if p.y < rect.top() {
                buf.scroll.1 -= m.line_h;
            }
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(if ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| p.x >= text_left) {
                egui::CursorIcon::Text
            } else {
                egui::CursorIcon::Default
            });
            let d = ui.input(|i| i.smooth_scroll_delta);
            buf.scroll.1 -= d.y;
            buf.scroll.0 -= d.x;
        }

        // ---- scroll bounds and caret visibility ----
        let max_y = ((lines as f32) * m.line_h - m.line_h).max(0.0);
        if self.reveal {
            let (line, _) = buf.text.pos_to_line_col(buf.text.primary().head);
            let y = line as f32 * m.line_h;
            if y < buf.scroll.1 || y + m.line_h * 3.0 > buf.scroll.1 + rect.height() {
                buf.scroll.1 = y - rect.height() / 3.0;
            }
        }
        if moved {
            let (line, col) = buf.text.pos_to_line_col(buf.text.primary().head);
            let y = line as f32 * m.line_h;
            if y < buf.scroll.1 {
                buf.scroll.1 = y;
            } else if y + m.line_h > buf.scroll.1 + rect.height() {
                buf.scroll.1 = y + m.line_h - rect.height();
            }
            let x = visual_col(&buf.text.line(line), col) as f32 * m.char_w;
            let w = text_rect.width() - m.char_w * 2.0;
            if x < buf.scroll.0 {
                buf.scroll.0 = (x - m.char_w * 4.0).max(0.0);
            } else if x > buf.scroll.0 + w {
                buf.scroll.0 = x - w;
            }
        }
        buf.scroll.1 = buf.scroll.1.clamp(0.0, max_y);
        buf.scroll.0 = buf.scroll.0.max(0.0);

        // ---- paint ----
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, c(col::BG));
        painter.rect_filled(Rect::from_min_max(rect.min, pos2(text_left, rect.bottom())), 0.0, c(col::GUTTER_BG));
        let first = (buf.scroll.1 / m.line_h).floor() as usize;
        let y0 = rect.top() - (buf.scroll.1 - first as f32 * m.line_h);
        let caret_lines: Vec<usize> = buf.text.selections.iter().map(|s| buf.text.pos_to_line_col(s.head).0).collect();
        let text_painter = painter.with_clip_rect(text_rect);
        for row in 0..=rows_visible + 1 {
            let line = first + row;
            if line >= lines {
                break;
            }
            let y = y0 + row as f32 * m.line_h;
            let text = buf.text.line(line);
            let is_caret_line = caret_lines.contains(&line);
            if is_caret_line && self.cfg.highlight_cursor && buf.text.primary().is_empty() {
                text_painter.rect_filled(Rect::from_min_size(pos2(text_left, y), vec2(text_rect.width(), m.line_h)), 0.0, c(col::CURRENT_LINE_BG));
            }
            // Selections on this line.
            let line_start = buf.text.rope().line_to_char(line);
            let line_end = line_start + buf.text.line_len(line);
            for s in &buf.text.selections {
                if s.is_empty() || s.end() < line_start || s.start() > line_end + 1 {
                    continue;
                }
                let a = s.start().max(line_start) - line_start;
                let b = s.end().min(line_end) - line_start;
                let xa = text_left - buf.scroll.0 + visual_col(&text, a) as f32 * m.char_w;
                let mut xb = text_left - buf.scroll.0 + visual_col(&text, b) as f32 * m.char_w;
                if s.end() > line_end {
                    xb += m.char_w * 0.6; // the line break is selected
                }
                if s.end() == line_start && s.start() < line_start {
                    continue;
                }
                text_painter.rect_filled(Rect::from_min_max(pos2(xa, y), pos2(xb, y + m.line_h)), 0.0, c(col::SELECTION_BG));
            }
            // Indent guides.
            if self.cfg.indent_guides {
                let indent = visual_col(&text, buf.text.first_non_blank(line));
                let mut g = TAB;
                while g < indent {
                    let x = text_left - buf.scroll.0 + g as f32 * m.char_w + 0.5;
                    text_painter.vline(x, y..=y + m.line_h, Stroke::new(1.0, c(col::INDENT_GUIDE)));
                    g += TAB;
                }
            }
            // Reload flash, and the AI change marker in the gutter.
            if self.decor.flash_alpha > 0.0 && self.decor.flash.iter().any(|&(a, n)| line >= a && line < a + n) {
                let fl = c(col::RELOAD_BG).gamma_multiply(self.decor.flash_alpha);
                text_painter.rect_filled(Rect::from_min_size(pos2(text_left, y), vec2(text_rect.width(), m.line_h)), 0.0, fl);
            }
            for &(a, n) in &self.decor.ai {
                if n == 0 && line == a {
                    painter.rect_filled(Rect::from_min_size(pos2(rect.left() + 1.0, y - 1.0), vec2(6.0, 2.0)), 0.0, c(col::AI_EDIT));
                } else if line >= a && line < a + n {
                    painter.rect_filled(Rect::from_min_size(pos2(rect.left() + 2.0, y), vec2(3.0, m.line_h)), 0.0, c(col::AI_EDIT));
                }
            }
            // Text.
            let ty = y + (m.line_h - m.font.size) / 2.0 - 1.0;
            text_painter.text(pos2(text_left - buf.scroll.0, ty), egui::Align2::LEFT_TOP, expand_tabs(&text), m.font.clone(), c(col::TEXT));
            // Line number.
            let num_color = if is_caret_line { c(col::TEXT) } else { c(col::GUTTER_FG) };
            painter.text(pos2(text_left - m.char_w * 1.5, ty), egui::Align2::RIGHT_TOP, (line + 1).to_string(), m.font.clone(), num_color);
        }
        // Carets (blink only while focused).
        if self.focused {
            let blink_on = (ui.input(|i| i.time) * 1.0).fract() < 0.6;
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
            if blink_on || moved {
                for s in &buf.text.selections {
                    let (line, colx) = buf.text.pos_to_line_col(s.head);
                    if line < first || line > first + rows_visible + 1 {
                        continue;
                    }
                    let text = buf.text.line(line);
                    let x = text_left - buf.scroll.0 + visual_col(&text, colx) as f32 * m.char_w;
                    let y = y0 + (line - first) as f32 * m.line_h;
                    let r = match self.cfg.cursor_style {
                        CursorStyle::Line => Rect::from_min_size(pos2(x - 1.0, y + 1.0), vec2(2.0, m.line_h - 2.0)),
                        CursorStyle::Block => Rect::from_min_size(pos2(x, y + 1.0), vec2(m.char_w, m.line_h - 2.0)),
                        CursorStyle::Underline => Rect::from_min_size(pos2(x, y + m.line_h - 3.0), vec2(m.char_w, 2.0)),
                    };
                    let color = if self.cfg.cursor_style == CursorStyle::Block { c(col::CURSOR).gamma_multiply(0.6) } else { c(col::CURSOR) };
                    text_painter.rect_filled(r, 0.0, color);
                }
            }
            // IME candidate window placement.
            let (line, colx) = buf.text.pos_to_line_col(buf.text.primary().head);
            if line >= first {
                let x = text_left - buf.scroll.0 + visual_col(&buf.text.line(line), colx) as f32 * m.char_w;
                let y = y0 + (line - first) as f32 * m.line_h;
                let cursor_rect = Rect::from_min_size(pos2(x, y), vec2(2.0, m.line_h));
                ui.output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput { purpose: Default::default(), rect, cursor_rect, should_interrupt_composition: false });
                });
            }
        }
        // The peek: what an AI change replaced, under its last line.
        if let Some(pk) = &self.decor.peek
            && pk.after + 1 >= first
        {
            let y = y0 + (pk.after + 1 - first) as f32 * m.line_h;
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
        // Vertical scrollbar thumb.
        if lines as f32 * m.line_h > rect.height() {
            let total = lines as f32 * m.line_h + rect.height() - m.line_h;
            let h = (rect.height() / total * rect.height()).max(20.0);
            let t = buf.scroll.1 / (total - rect.height()).max(1.0);
            let y = rect.top() + t * (rect.height() - h);
            painter.rect_filled(Rect::from_min_size(pos2(rect.right() - 8.0, y), vec2(6.0, h)), 3.0, c(col::SCROLL_THUMB));
        }
        out
    }

    /// Handles one input event; returns whether the caret moved or the text changed (scroll to it).
    fn handle_event(&self, buf: &mut Buffer, ev: &Event, page: usize, out: &mut EditorOutput) -> bool {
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
            Event::Key { key, pressed: true, modifiers, .. } => self.handle_key(t, *key, *modifiers, page),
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

    fn handle_key(&self, t: &mut TextBuffer, key: Key, m: Modifiers, page: usize) -> bool {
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
            Key::ArrowUp => vertical(t, -1, shift),
            Key::ArrowDown => vertical(t, 1, shift),
            Key::PageUp => vertical(t, -(page as isize), shift),
            Key::PageDown => vertical(t, page as isize, shift),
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
                                let rem = (col - 1) % TAB + 1;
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
                        if opens { format!("{lead}{}", if lead.contains('\t') { "\t".to_string() } else { " ".repeat(TAB) }) } else { lead }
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
                        let outer = indents[i].strip_suffix(&" ".repeat(TAB)).or(indents[i].strip_suffix('\t')).unwrap_or("");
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

fn vertical(t: &mut TextBuffer, delta: isize, extend: bool) {
    let goal = t.goal_col.unwrap_or_else(|| {
        let (line, col) = t.pos_to_line_col(t.primary().head);
        visual_col(&t.line(line), col)
    });
    let lines = t.len_lines() as isize;
    t.move_carets(extend, |t, s| {
        let (line, _) = t.pos_to_line_col(s.head);
        let target = line as isize + delta;
        if target < 0 {
            return 0;
        }
        if target >= lines {
            return t.len_chars();
        }
        let text = t.line(target as usize);
        t.line_col_to_pos(target as usize, char_col(&text, goal))
    });
    t.goal_col = Some(goal);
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
