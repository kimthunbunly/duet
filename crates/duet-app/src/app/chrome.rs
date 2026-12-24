//! The window's chrome, laid out as DESIGN.md describes: the title bar (project, branch,
//! search pill, layout toggles), the activity rail, sidebar headers, the AI review view, the
//! status bar, toasts, editor tabs with breadcrumbs, and the empty editor.

use super::git::Sidebar;
use super::{CopaneApp, Focus, NoticeKind};
use crate::style::{self, CRUMB_H, HEADER_H, RADIUS_CHIP, RAIL_W, c, icon};
use duet_core::buffers::BufKind;
use duet_core::icons::icon_for;
use duet_core::theme::ui as col;
use egui::{Align, Align2, Color32, FontId, Frame, Layout, Margin, Rect, RichText, Sense, Stroke, UiBuilder, pos2, vec2};
use std::path::PathBuf;
use std::time::Duration;

/// The palette's category for a command, and its title without a repeated prefix.
pub fn command_label(id: &str, title: &'static str) -> (&'static str, &'static str) {
    for (prefix, cat) in [
        ("AI edits: ", "AI"),
        ("AI pane: ", "AI"),
        ("AI turns: ", "AI"),
        ("AI: ", "AI"),
        ("Terminal: ", "Terminal"),
        ("Merge conflict: ", "Merge"),
        ("Markdown: ", "Markdown"),
        ("Source control: ", "Git"),
    ] {
        if let Some(rest) = title.strip_prefix(prefix) {
            return (cat, rest);
        }
    }
    let cat = match id.split('.').next().unwrap_or("") {
        "app" => "Duet",
        "file" => "File",
        "focus" | "view" => "View",
        "find" | "edit" => "Edit",
        "lsp" => "Code",
        "git" => "Git",
        "conflict" => "Merge",
        "nav" => "Go",
        "search" => "Search",
        "markdown" => "Markdown",
        "buffer" => "Tabs",
        "ai" => "AI",
        _ => "",
    };
    (cat, title)
}

/// Commands that lose work or end the session: listed last in the palette.
pub fn is_destructive(id: &str) -> bool {
    matches!(id, "app.quit" | "app.restart" | "git.deleteBranch" | "ai.undoFile" | "ai.acceptAll" | "edit.deleteLine" | "buffer.close" | "ai.closeAgent")
}

/// Order of the categories when the palette opens with no query: the AI loop first, Duet's own
/// commands (quit, restart) last, so Enter by reflex never quits.
pub fn category_rank(cat: &str) -> usize {
    ["AI", "File", "Edit", "Go", "Git", "View", "Code", "Search", "Tabs", "Merge", "Terminal", "Markdown", "Duet"].iter().position(|c| *c == cat).unwrap_or(99)
}

impl CopaneApp {
    // ---- title bar ----

    pub(super) fn title_bar(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        let ctx = ui.ctx().clone();
        // Empty space drags the window; a double-click zooms it. Added first, so the controls
        // drawn on top take the clicks.
        let bg = ui.interact(rect, ui.scope_id().with("titlebar"), Sense::click_and_drag());
        if bg.drag_started() {
            ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if bg.double_clicked() {
            let max = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }
        ui.painter().rect_filled(rect, 0.0, c(col::CHROME_BG));
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, c(col::DIVIDER)));
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let inset = if cfg!(target_os = "macos") && !fullscreen { 78.0 } else { 10.0 };
        let mut cmd: Option<&'static str> = None;

        // Left: project and branch.
        let left = rect.with_min_x(rect.left() + inset);
        let used = ui
            .scope_builder(UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)), |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                self.project_strip(ui)
            })
            .inner;

        // Right: layout toggles.
        let right_w = 70.0;
        let right = rect.with_min_x(rect.right() - right_w - 8.0).with_max_x(rect.right() - 8.0);
        ui.scope_builder(UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let k = |id| self.keymap.shortcut_for(id).map(|s| format!(" ({s})")).unwrap_or_default();
            if style::icon_button(ui, icon::SIDEBAR_RIGHT, &format!("Show / hide the AI pane{}", k("view.toggleAi")), self.ai_visible).clicked() {
                cmd = Some("view.toggleAi");
            }
            if style::icon_button(ui, icon::SIDEBAR_LEFT, &format!("Show / hide the sidebar{}", k("view.toggleSidebar")), self.tree_visible).clicked() {
                cmd = Some("view.toggleSidebar");
            }
        });

        // Centre: the search pill, kept clear of both sides.
        let room = (right.left() - 16.0) - (used + 16.0);
        let w = (rect.width() * 0.36).clamp(220.0, 520.0).min(room);
        if w > 140.0 {
            let cx = rect.center().x.clamp(used + 16.0 + w / 2.0, right.left() - 16.0 - w / 2.0);
            let pill = Rect::from_center_size(pos2(cx, rect.center().y), vec2(w, 26.0));
            let r = ui.interact(pill, ui.scope_id().with("search-pill"), Sense::click()).on_hover_text("Go to file · type > for commands");
            let p = ui.painter();
            p.rect(pill, RADIUS_CHIP, c(if r.hovered() { col::HOVER_BG } else { col::FIELD_BG }), Stroke::new(1.0, c(col::BORDER)), egui::StrokeKind::Inside);
            p.text(pos2(pill.left() + 12.0, pill.center().y), Align2::LEFT_CENTER, icon::SEARCH, FontId::monospace(13.0), c(col::DIM));
            let keys = self.keymap.shortcut_for("file.picker").unwrap_or_default();
            let kw = style::keycaps(p, pill.right() - 6.0, pill.center().y, &keys);
            let label = if w - kw > 230.0 { "Search files and commands" } else { "Search" };
            p.text(pos2(pill.left() + 32.0, pill.center().y), Align2::LEFT_CENTER, label, FontId::proportional(12.5), c(col::DIM));
            if r.clicked() {
                cmd = Some("file.picker");
            }
        }
        if let Some(id) = cmd {
            self.run(id, &ctx);
        }
    }

    // ---- activity rail ----

    pub(super) fn rail(&mut self, ui: &mut egui::Ui) {
        let rect = ui.max_rect();
        ui.painter().rect_filled(rect, 0.0, c(col::CHROME_BG));
        ui.painter().vline(rect.right() - 0.5, rect.y_range(), Stroke::new(1.0, c(col::DIVIDER)));
        let k = |a: &Self, id: &str| a.keymap.shortcut_for(id).map(|s| format!(" ({s})")).unwrap_or_default();
        let mut items: Vec<(Sidebar, &str, String, usize, Color32)> = vec![
            (Sidebar::Files, icon::FILES, format!("Explorer{}", k(self, "focus.tree")), 0, c(col::ACCENT)),
            (Sidebar::Search, icon::SEARCH, format!("Search{}", k(self, "search.files")), 0, c(col::ACCENT)),
        ];
        if self.git.repo.is_some() {
            items.push((Sidebar::Changes, icon::SOURCE_CONTROL, format!("Source control{}", k(self, "git.changes")), self.git.changed_count(), c(col::ACCENT)));
        }
        let mut pick = None;
        for (i, (view, glyph, tip, count, badge_color)) in items.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.left(), rect.top() + 6.0 + i as f32 * 44.0), vec2(RAIL_W, 44.0));
            let resp = ui.interact(r, ui.scope_id().with(("rail", i)), Sense::click()).on_hover_text(tip);
            let active = self.tree_visible && self.maximized.is_none() && self.git.sidebar == view;
            if active {
                ui.painter().vline(r.left() + 1.0, r.shrink2(vec2(0.0, 8.0)).y_range(), Stroke::new(2.0, c(col::ACCENT)));
            }
            let color = if active || resp.hovered() { c(col::TEXT) } else { c(col::DIM) };
            ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, FontId::monospace(20.0), color);
            if count > 0 {
                style::badge(ui.painter(), r.center() + vec2(10.0, 9.0), count, badge_color);
            }
            if resp.clicked() {
                pick = Some((view, active));
            }
        }
        let bottom: [(&str, String, &'static str); 2] = [
            (icon::QUESTION, format!("Keyboard shortcuts{}", k(self, "app.help")), "app.help"),
            (icon::GEAR, format!("Settings{}", k(self, "app.openConfig")), "app.openConfig"),
        ];
        let mut cmd = None;
        for (i, (glyph, tip, id)) in bottom.into_iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 6.0 - (i + 1) as f32 * 40.0), vec2(RAIL_W, 40.0));
            let resp = ui.interact(r, ui.scope_id().with(("rail-b", i)), Sense::click()).on_hover_text(tip);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, glyph, FontId::monospace(18.0), if resp.hovered() { c(col::TEXT) } else { c(col::DIM) });
            if resp.clicked() {
                cmd = Some(id);
            }
        }
        if let Some((view, active)) = pick {
            if active {
                // Clicking the open view hides the sidebar, as in VS Code.
                self.tree_visible = false;
                if matches!(self.focus, Focus::Tree | Focus::Scm | Focus::Search) {
                    self.focus = Focus::Editor;
                }
            } else {
                self.tree_visible = true;
                self.maximized = None;
                self.git.sidebar = view;
                match view {
                    Sidebar::Files => self.focus = Focus::Tree,
                    Sidebar::Search => {
                        self.search.field = Some(super::search::Field::Query);
                        self.focus = Focus::Search;
                    }
                    Sidebar::Changes => {
                        self.focus = Focus::Scm;
                        self.git.refresh();
                    }
                }
            }
        }
        if let Some(id) = cmd {
            self.run(id, &ui.ctx().clone());
        }
    }

    // ---- sidebar ----

    /// A view's header: small-caps title, its actions as icon buttons. Returns the clicked action.
    fn view_header(&self, ui: &mut egui::Ui, title: &str, focused: bool, actions: &[(&str, &str)]) -> Option<usize> {
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEADER_H), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, c(col::PANEL_BG));
        let g = ui.painter().layout_job(style::caps(title, if focused { c(col::TEXT) } else { c(col::HEADER_FG) }));
        ui.painter().galley(pos2(rect.left() + 14.0, rect.center().y - g.size().y / 2.0), g, c(col::TEXT));
        let line = if focused { c(col::BORDER_FOCUSED) } else { c(col::DIVIDER) };
        ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, line));
        let mut clicked = None;
        let area = rect.shrink2(vec2(8.0, 0.0));
        ui.scope_builder(UiBuilder::new().max_rect(area).layout(Layout::right_to_left(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            for (i, (glyph, tip)) in actions.iter().enumerate().rev() {
                if style::icon_button(ui, glyph, tip, false).clicked() {
                    clicked = Some(i);
                }
            }
        });
        clicked
    }

    pub(super) fn sidebar(&mut self, ui: &mut egui::Ui) {
        if self.git.repo.is_none() && self.git.sidebar == Sidebar::Changes {
            self.git.sidebar = Sidebar::Files;
        }
        let ctx = ui.ctx().clone();
        match self.git.sidebar {
            Sidebar::Files => {
                // As copane's tree toolbar: new items go where the selection is.
                let acts = [(icon::NEW_FILE, "New File… (a)"), (icon::NEW_FOLDER, "New Folder… (Shift+A)"), (icon::REFRESH, "Refresh"), (icon::COLLAPSE_ALL, "Collapse All")];
                match self.view_header(ui, "Explorer", self.focus == Focus::Tree, &acts) {
                    Some(i @ (0 | 1)) => {
                        let row = self.tree.selected.clone();
                        self.focus = Focus::Tree;
                        self.tree_new(row, i == 1);
                    }
                    Some(2) => {
                        self.tree.refresh_all();
                        self.forget_file_list();
                    }
                    Some(3) => self.tree.collapse_all(),
                    _ => {}
                }
                self.tree_rows(ui);
            }
            Sidebar::Search => {
                let acts = [(icon::REFRESH, "Search again"), (icon::COLLAPSE_ALL, "Collapse All")];
                match self.view_header(ui, "Search", self.focus == Focus::Search, &acts) {
                    Some(0) => self.search_refresh(),
                    Some(1) => self.search_collapse_all(),
                    _ => {}
                }
                self.search_panel(ui);
            }
            Sidebar::Changes => {
                let acts = [(icon::PULL, "Pull"), (icon::PUSH, "Push"), (icon::HISTORY, "Commit history"), (icon::REFRESH, "Refresh")];
                match self.view_header(ui, "Source control", self.focus == Focus::Scm, &acts) {
                    Some(0) => self.git_pull(),
                    Some(1) => self.git_push(),
                    Some(2) => self.run("git.history", &ctx),
                    Some(3) => self.git.refresh(),
                    _ => {}
                }
                self.scm_panel(ui);
            }
        }
    }

    // ---- status bar and toasts ----

    pub(super) fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut info: Option<String> = None;
        let rect = ui.max_rect();
        ui.painter().hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, c(col::DIVIDER)));
        let mut cmd: Option<&'static str> = None;
        let item = |ui: &mut egui::Ui, text: RichText, tip: &str| -> bool { ui.add(egui::Button::new(text).frame_when_inactive(false)).on_hover_text(tip).clicked() };
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().button_padding = vec2(6.0, 1.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.add_space(6.0);
            let small = |t: String, color| RichText::new(t).size(12.0).color(c(color));
            if let Some(b) = &self.git.branch {
                // Several repositories: which one's branch.
                let repo = match (&self.git.repo, self.git.repos.len() > 1) {
                    (Some(r), true) => format!("{} ", self.git.repo_name(&r.top)),
                    _ => String::new(),
                };
                let mut label = format!("{} {repo}{}", icon::BRANCH, b.name);
                if b.ahead > 0 {
                    label.push_str(&format!(" ↑{}", b.ahead));
                }
                if b.behind > 0 {
                    label.push_str(&format!(" ↓{}", b.behind));
                }
                // As copane: the branch opens Source Control (Ctrl+Alt+B switches branches).
                if item(ui, small(label, col::DIM), "Source control: review changes") {
                    cmd = Some("git.changes");
                }
            }
            let changed = self.git.changed_count();
            if changed > 0 && item(ui, small(format!("{} {changed} changed", icon::SOURCE_CONTROL), col::DIM), "Source control") {
                cmd = Some("git.changes");
            }
            let (errors, warnings) = self.problem_counts();
            if errors + warnings > 0 {
                let mut label = String::new();
                if errors > 0 {
                    label.push_str(&format!("{} {errors}", icon::ERROR));
                }
                if warnings > 0 {
                    label.push_str(&format!("{}{} {warnings}", if errors > 0 { "  " } else { "" }, icon::WARNING));
                }
                let color = if errors > 0 { col::ERROR } else { col::WARN };
                if item(ui, small(label, color), "Problems") {
                    cmd = Some("lsp.problems");
                }
            }
            if let Some((host, why)) = self.lost_link() {
                let tip = match why {
                    Some(e) => format!("Trying again in the background. Last try: {e}\nClick to reconnect now (asks for a passphrase if ssh needs one)."),
                    None => "Trying again in the background. Click to reconnect now (asks for a passphrase if ssh needs one).".into(),
                };
                if item(ui, small(format!("{} {host}: disconnected · Reconnect", icon::WARNING), col::ERROR), &tip) {
                    cmd = Some("project.reconnect");
                }
            }
            let n = self.rv.review.len();
            if n > 0 && item(ui, small(format!("{} {n} to review", icon::SPARKLE), col::AI_EDIT), "Review the AI's changes") {
                cmd = Some("ai.nextChange");
            }
            if let Some((k, _)) = &self.pending_chord {
                ui.label(small(format!("{} …waiting for the next key", pretty_keys(k, self.keymap.mac)), col::WARN));
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.x = 12.0;
                // A new release: installed (restart to run it) or ready to install.
                if let Some((text, restart)) = crate::updates::status()
                    && item(ui, small(text, col::ACCENT), if restart { "Restart Duet to run the new version" } else { "Install the new version" })
                {
                    cmd = Some(if restart { "app.restart" } else { "app.installUpdate" });
                }
                // Duet plus the language servers, agents and terminals it started; click for each one's share.
                if let Some(u) = self.resources.as_ref().and_then(|r| r.latest())
                    && super::workspace::usage_item(ui, &u).on_hover_text("CPU (% of one core) and memory of Duet and what it started").clicked()
                {
                    info = Some(super::workspace::describe_usage(&u));
                }
                let Some(b) = self.buffers.active() else { return };
                // Pictures and previews have no caret or encoding.
                if b.kind != duet_core::buffers::BufKind::Text {
                    if let Some(i) = self.image_info() {
                        ui.label(small(i, col::DIM));
                    }
                    return;
                }
                let servers = self.lsp_status();
                if !servers.is_empty() {
                    ui.label(small(servers, col::GUTTER_FG)).on_hover_text("Language servers");
                }
                if let Some(lang) = duet_syntax::language_for(&b.name) {
                    let mut name: Vec<char> = lang.replace(['_', '-'], " ").chars().collect();
                    if let Some(f) = name.first_mut() {
                        *f = f.to_ascii_uppercase();
                    }
                    ui.label(small(name.into_iter().collect(), col::DIM));
                }
                ui.label(small(b.eol.label().to_string(), col::DIM));
                ui.label(small("UTF-8".into(), col::DIM));
                let (line, colx) = b.text.pos_to_line_col(b.text.primary().head);
                let sel: usize = b.text.selections.iter().map(|s| s.end() - s.start()).sum();
                let mut pos = format!("Ln {}, Col {}", line + 1, colx + 1);
                if sel > 0 {
                    pos.push_str(&format!(" ({sel} selected)"));
                }
                if b.text.selections.len() > 1 {
                    pos.push_str(&format!(" · {} cursors", b.text.selections.len()));
                }
                if item(ui, small(pos, col::DIM), "Go to line") {
                    cmd = Some("edit.gotoLine");
                }
                // Inline blame already shows it next to the caret.
                if !self.config.git.inline_blame
                    && let Some(bl) = self.blame_status()
                {
                    let short: String = bl.chars().take(70).collect();
                    if item(ui, small(short, col::INLINE_BLAME), &bl) {
                        cmd = Some("git.blameLine");
                    }
                }
            });
        });
        if let Some(text) = info {
            self.modal = Some(super::Modal::Info { text });
        }
        if let Some(id) = cmd {
            self.run(id, &ui.ctx().clone());
        }
    }

    /// The current notice as a toast above the status bar; a click dismisses it.
    pub(super) fn toasts(&mut self, ctx: &egui::Context) {
        let Some(n) = &self.notice else { return };
        let life = if n.kind == NoticeKind::Info { 4.0 } else { 10.0 };
        let left = life - n.at.elapsed().as_secs_f32();
        ctx.request_repaint_after(Duration::from_secs_f32(left.clamp(0.05, 0.25)));
        let (glyph, color) = match n.kind {
            NoticeKind::Info => (icon::INFO, c(col::ACCENT)),
            NoticeKind::Warn => (icon::WARNING, c(col::WARN)),
            NoticeKind::Error => (icon::ERROR, c(col::ERROR)),
        };
        let fade = (left / 0.3).clamp(0.0, 1.0);
        let text = n.text.clone();
        let resp = egui::Area::new(egui::Id::unique("duet-toast"))
            .order(egui::Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, vec2(-14.0, -(style::STATUS_H + 12.0)))
            .show(ctx, |ui| {
                ui.multiply_opacity(fade);
                let fr = Frame::new()
                    .fill(c(col::RAISED_BG))
                    .stroke(Stroke::new(1.0, c(col::BORDER)))
                    .corner_radius(8)
                    .shadow(ui.visuals().popup_shadow)
                    .inner_margin(Margin { left: 14, right: 14, top: 10, bottom: 10 })
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(glyph).monospace().size(15.0).color(color));
                            ui.add(egui::Label::new(RichText::new(text).size(13.0)).wrap());
                        });
                    });
                let r = fr.response.rect;
                ui.painter().rect_filled(Rect::from_min_max(r.left_top() + vec2(1.0, 6.0), pos2(r.left() + 3.0, r.bottom() - 6.0)), 1.5, color);
                fr.response.interact(Sense::click())
            });
        if resp.inner.clicked() {
            self.notice = None;
        }
    }

    // ---- editor: tabs, breadcrumbs, empty state ----

    pub(super) fn tabs(&mut self, ui: &mut egui::Ui) {
        let mut activate = None;
        let mut close = None;
        let focused = self.focus == Focus::Editor && self.modal.is_none();
        let strip = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), HEADER_H));
        ui.painter().rect_filled(strip, 0.0, c(col::PANEL_BG));
        ui.painter().hline(strip.x_range(), strip.bottom() - 0.5, Stroke::new(1.0, c(col::DIVIDER)));
        // The wheel over the tabs switches tabs (copane); sideways scrolling still scrolls them.
        if ui.rect_contains_pointer(strip) {
            let dy = ui.input_mut(|i| {
                let d = i.smooth_scroll_delta.y;
                i.smooth_scroll_delta.y = 0.0;
                d
            });
            self.tab_wheel += dy;
            if self.tab_wheel.abs() >= 40.0 {
                self.buffers.cycle(if self.tab_wheel > 0.0 { -1 } else { 1 });
                self.tab_wheel = 0.0;
            }
        } else {
            self.tab_wheel = 0.0;
        }
        egui::ScrollArea::horizontal().id_salt("tabs").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let active = self.buffers.active_id();
                // Short of room, the tabs farthest from the active one show only their icon.
                const COMPACT_W: f32 = 42.0;
                let mut titles = vec![];
                for b in self.buffers.list() {
                    let label = format!("{}{}", b.name, if b.conflict { " ⚠" } else { "" });
                    let text_color = if Some(b.id) == active { c(col::TEXT) } else { c(col::DIM) };
                    let galley = ui.painter().layout_no_wrap(label, FontId::proportional(13.0), text_color);
                    let ic = icon_for(&b.name, false, false, self.config.tree.icons);
                    titles.push((galley, ic, text_color));
                }
                let full: Vec<f32> = titles.iter().map(|(g, ic, _)| g.size().x + if ic.is_some() { 20.0 } else { 0.0 } + 46.0).collect();
                // Without file icons there is nothing to shrink to: the title stays.
                let small: Vec<f32> = titles.iter().zip(&full).map(|((_, ic, _), w)| if ic.is_some() { COMPACT_W } else { *w }).collect();
                let active_i = self.buffers.list().iter().position(|b| Some(b.id) == active);
                let compact = crate::tab_fit::compact_tabs(&full, &small, active_i, strip.width());
                for (i, (b, (galley, ic, text_color))) in self.buffers.list().iter().zip(titles).enumerate() {
                    let is_active = Some(b.id) == active;
                    let dirty = b.maybe_dirty() && b.dirty();
                    let icon_w = if ic.is_some() { 20.0 } else { 0.0 };
                    let w = if compact[i] { small[i] } else { full[i] };
                    let (rect, resp) = ui.allocate_exact_size(vec2(w, HEADER_H), Sense::click());
                    let p = ui.painter();
                    if is_active {
                        p.rect_filled(rect, 0.0, c(col::BG));
                        p.hline(rect.x_range(), rect.top() + 1.0, Stroke::new(2.0, if focused { c(col::ACCENT) } else { c(col::BORDER) }));
                    } else if resp.hovered() {
                        p.rect_filled(rect.shrink2(vec2(0.0, 0.5)), 0.0, c(col::CURRENT_LINE_BG));
                    }
                    p.vline(rect.right() - 0.5, rect.shrink2(vec2(0.0, 9.0)).y_range(), Stroke::new(1.0, c(col::DIVIDER)));
                    if is_active && self.tab_shown != active {
                        ui.scroll_to_rect(rect, None);
                    }
                    if compact[i] {
                        if let Some(ic) = ic {
                            p.text(rect.center(), Align2::CENTER_CENTER, ic.glyph, FontId::monospace(14.0), c(ic.color).gamma_multiply(0.7));
                        }
                        // Unsaved or in conflict: a dot at the icon's corner.
                        if dirty || b.conflict {
                            p.circle_filled(rect.center() + vec2(10.0, -8.0), 3.0, c(if b.conflict { col::WARN } else { col::DIM }));
                        }
                        // No ×: a click shows the tab in full, a middle-click closes it.
                        if resp.clicked() {
                            activate = Some(b.id);
                        }
                        if resp.middle_clicked() {
                            close = Some(b.id);
                        }
                        resp.on_hover_text(&b.rel_path);
                        continue;
                    }
                    let mut x = rect.left() + 14.0;
                    if let Some(ic) = ic {
                        let color = if is_active { c(ic.color) } else { c(ic.color).gamma_multiply(0.7) };
                        p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, ic.glyph, FontId::monospace(14.0), color);
                        x += icon_w;
                    }
                    p.galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, text_color);
                    let close_rect = Rect::from_center_size(pos2(rect.right() - 17.0, rect.center().y), vec2(18.0, 18.0));
                    let hover_close = ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| close_rect.contains(p));
                    if hover_close {
                        ui.painter().rect_filled(close_rect, style::RADIUS_CONTROL, c(col::HOVER_BG));
                    }
                    let (mark, font) = if dirty && !hover_close { ("●", FontId::proportional(11.0)) } else if resp.hovered() || is_active { (icon::CLOSE, FontId::monospace(13.0)) } else { ("", FontId::proportional(11.0)) };
                    ui.painter().text(close_rect.center(), Align2::CENTER_CENTER, mark, font, c(if hover_close { col::TEXT } else { col::DIM }));
                    if resp.clicked() {
                        if hover_close {
                            close = Some(b.id);
                        } else {
                            activate = Some(b.id);
                        }
                    }
                    if resp.middle_clicked() {
                        close = Some(b.id);
                    }
                    resp.on_hover_text(&b.rel_path);
                }
                self.tab_shown = active;
            });
        });
        if let Some(id) = activate {
            self.buffers.activate(id);
            self.focus = Focus::Editor;
        }
        if let Some(id) = close {
            self.close_buffer(id);
        }
    }

    /// Where the file lives (folder › folder › file) and the editor's view toggles.
    pub(super) fn breadcrumbs(&mut self, ui: &mut egui::Ui) {
        let Some(b) = self.buffers.active() else { return };
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), CRUMB_H), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, c(col::BG));
        let rel = b.path.strip_prefix(&self.root).unwrap_or(&b.path).to_path_buf();
        let parts: Vec<String> = rel.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let mut x = rect.left() + 16.0;
        let cy = rect.center().y;
        let mut reveal: Option<PathBuf> = None;
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            if last && let Some(ic) = icon_for(part, false, false, self.config.tree.icons) {
                ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, ic.glyph, FontId::monospace(13.0), c(ic.color));
                x += 18.0;
            }
            let color = if last { c(col::TEXT) } else { c(col::DIM) };
            let g = ui.painter().layout_no_wrap(part.clone(), FontId::proportional(12.5), color);
            let r = Rect::from_min_size(pos2(x, cy - 10.0), vec2(g.size().x, 20.0));
            if !last {
                let resp = ui.interact(r, ui.scope_id().with(("crumb", i)), Sense::click()).on_hover_text("Show in the explorer");
                if resp.hovered() {
                    ui.painter().hline(r.x_range(), r.bottom() - 2.0, Stroke::new(1.0, c(col::DIM)));
                }
                if resp.clicked() {
                    reveal = Some(self.root.join(parts[..=i].iter().collect::<PathBuf>()));
                }
            }
            ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, color);
            x = r.right() + 6.0;
            if !last {
                ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, icon::CHEVRON_RIGHT, FontId::monospace(11.0), c(col::GUTTER_FG));
                x += 16.0;
            }
        }
        // The symbols around the caret (with a language server), the innermost highlighted.
        let syms = self.symbol_path();
        for (i, name) in syms.iter().enumerate() {
            ui.painter().text(pos2(x, cy), Align2::LEFT_CENTER, icon::CHEVRON_RIGHT, FontId::monospace(11.0), c(col::GUTTER_FG));
            x += 16.0;
            let color = if i + 1 == syms.len() { c(col::ACCENT) } else { c(col::DIM) };
            let g = ui.painter().layout_no_wrap(name.clone(), FontId::proportional(12.5), color);
            let w = g.size().x;
            ui.painter().galley(pos2(x, cy - g.size().y / 2.0), g, color);
            x += w + 6.0;
        }
        // View toggles on the right.
        let mut cmd = None;
        let area = rect.shrink2(vec2(10.0, 0.0));
        let k = |a: &Self, id: &str| a.keymap.shortcut_for(id).map(|s| format!(" ({s})")).unwrap_or_default();
        let (wrap, blame, max, has_git) = (self.ed.wrap, self.git.file_blame, self.maximized == Some(Focus::Editor), self.git.repo.is_some());
        let (md_source, md_preview, md_side) = (b.kind == BufKind::Text && super::preview::is_markdown(&b.path), matches!(b.kind, BufKind::Preview { .. }), self.pv.md_side);
        ui.scope_builder(UiBuilder::new().max_rect(area).layout(Layout::right_to_left(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if style::icon_button(ui, if max { icon::RESTORE } else { icon::MAXIMIZE }, &format!("Maximize the editor{}", k(self, "view.maximizeEditor")), max).clicked() {
                cmd = Some("view.maximizeEditor");
            }
            if md_source {
                if style::icon_button(ui, icon::SPLIT, &format!("Preview to the side{}", k(self, "markdown.togglePreviewSide")), md_side).clicked() {
                    cmd = Some("markdown.togglePreviewSide");
                }
                if style::icon_button(ui, icon::PREVIEW, &format!("Open preview{}", k(self, "markdown.openPreview")), false).clicked() {
                    cmd = Some("markdown.openPreview");
                }
            } else if md_preview && style::icon_button(ui, icon::CODE, &format!("Show the source{}", k(self, "markdown.openPreview")), false).clicked() {
                cmd = Some("markdown.openPreview");
            }
            if has_git && style::icon_button(ui, icon::BLAME, &format!("Blame: who changed each line{}", k(self, "git.toggleFileBlame")), blame).clicked() {
                cmd = Some("git.toggleFileBlame");
            }
            if style::icon_button(ui, icon::WORD_WRAP, &format!("Word wrap{}", k(self, "view.wordWrap")), wrap).clicked() {
                cmd = Some("view.wordWrap");
            }
        });
        if let Some(p) = reveal {
            self.tree_visible = true;
            self.git.sidebar = Sidebar::Files;
            self.tree.reveal(&p);
            self.tree.select(Some(p));
        }
        if let Some(id) = cmd {
            self.run(id, &ui.ctx().clone());
        }
    }

    /// No file open: what Duet is and the few keys that matter.
    pub(super) fn welcome(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, c(col::BG));
        let rows: [(&str, &str, &'static str); 5] = [
            (icon::SPARKLE, "Ask the AI", "focus.ai"),
            (icon::FILES, "Go to file", "file.picker"),
            (icon::SEARCH, "Command palette", "app.palette"),
            (icon::FOLDER, "Open folder…", "file.openRecent"),
            (icon::SOURCE_CONTROL, "Source control", "git.changes"),
        ];
        let w = 340.0f32.min(rect.width() - 40.0);
        let top = rect.center().y - 150.0;
        let p = ui.painter().clone();
        p.text(pos2(rect.center().x, top), Align2::CENTER_TOP, "Duet", FontId::proportional(30.0), c(col::TEXT));
        p.text(pos2(rect.center().x, top + 44.0), Align2::CENTER_TOP, "Code with an AI beside you, and review every change it makes", FontId::proportional(13.0), c(col::DIM));
        let mut cmd = None;
        for (i, (glyph, label, id)) in rows.iter().enumerate() {
            let r = Rect::from_min_size(pos2(rect.center().x - w / 2.0, top + 90.0 + i as f32 * 34.0), vec2(w, 30.0));
            let resp = ui.interact(r, ui.scope_id().with(("welcome", i)), Sense::click());
            if resp.hovered() {
                p.rect_filled(r, RADIUS_CHIP, c(col::HOVER_BG));
            }
            let gc = if i == 0 { c(col::AI_EDIT) } else { c(col::DIM) };
            p.text(pos2(r.left() + 12.0, r.center().y), Align2::LEFT_CENTER, *glyph, FontId::monospace(15.0), gc);
            p.text(pos2(r.left() + 38.0, r.center().y), Align2::LEFT_CENTER, *label, FontId::proportional(13.5), c(col::TEXT));
            if let Some(keys) = self.keymap.shortcut_for(id) {
                style::keycaps(&p, r.right() - 10.0, r.center().y, &keys);
            }
            if resp.clicked() {
                cmd = Some(*id);
            }
        }
        if let Some(id) = cmd {
            self.run(id, &ui.ctx().clone());
        }
    }

    // ---- AI pane: the review strip ----

    /// Under the agent: how many files it changed, with Review and Accept all.
    pub(super) fn review_strip(&mut self, ui: &mut egui::Ui) {
        let n = self.rv.review.len();
        if n == 0 {
            return;
        }
        let mut cmd = None;
        egui::Panel::bottom("ai-review-strip")
            .exact_size(40.0)
            .frame(Frame::new().fill(c(col::AI_REVIEW_BG)).inner_margin(Margin::symmetric(12, 0)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(icon::SPARKLE).monospace().size(14.0).color(c(col::AI_EDIT)));
                    ui.label(RichText::new(format!("{n} file{} changed by the AI", if n == 1 { "" } else { "s" })).size(13.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let review = egui::Button::new(RichText::new("Review").size(12.5).color(c(col::ON_ACCENT))).fill(c(col::AI_EDIT));
                        let keys = self.keymap.shortcut_for("ai.nextChange").map(|s| format!(" ({s})")).unwrap_or_default();
                        if ui.add(review).on_hover_text(format!("Step through the changes{keys}")).clicked() {
                            cmd = Some("ai.nextChange");
                        }
                        if ui.button(RichText::new("Accept all").size(12.5)).clicked() {
                            cmd = Some("ai.acceptAll");
                        }
                    });
                });
            });
        if let Some(id) = cmd {
            self.run(id, &ui.ctx().clone());
        }
    }
}

use duet_core::keymap::pretty_keys;
