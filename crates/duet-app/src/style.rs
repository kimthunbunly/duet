//! egui look: Claude-dark colours from `duet_core::theme`, the bundled Caskaydia Nerd Font.

use duet_core::theme::{Rgba, ui};
use egui::{Color32, FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

pub fn c(v: Rgba) -> Color32 {
    Color32::from_rgba_unmultiplied(v.0, v.1, v.2, v.3)
}

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "caskaydia".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/CaskaydiaMonoNerdFont-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "caskaydia-bold".into(),
        Arc::new(FontData::from_static(include_bytes!("../assets/fonts/CaskaydiaMonoNerdFont-Bold.ttf"))),
    );
    fonts.families.insert(FontFamily::Name("mono-bold".into()), vec!["caskaydia-bold".into(), "caskaydia".into()]);
    // Code and the terminal use Caskaydia; UI text keeps egui's proportional font, falling back
    // to Caskaydia for icon glyphs.
    fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "caskaydia".into());
    fonts.families.entry(FontFamily::Proportional).or_default().push("caskaydia".into());
    ctx.set_fonts(fonts);

    let mut v = egui::Visuals::dark();
    v.panel_fill = c(ui::PANEL_BG);
    v.window_fill = c(ui::PANEL_BG);
    v.extreme_bg_color = c(ui::BG);
    v.faint_bg_color = c(ui::CURRENT_LINE_BG);
    v.override_text_color = Some(c(ui::TEXT));
    v.selection.bg_fill = c(ui::SELECTION_BG);
    v.selection.stroke.color = c(ui::TEXT);
    v.hyperlink_color = c(duet_core::theme::claude::PERIWINKLE);
    v.window_stroke.color = c(ui::BORDER);
    v.widgets.noninteractive.bg_stroke.color = c(ui::DIVIDER);
    v.widgets.noninteractive.bg_fill = c(ui::PANEL_BG);
    v.widgets.inactive.bg_fill = c(ui::SEGMENT_BG);
    v.widgets.inactive.weak_bg_fill = c(ui::SEGMENT_BG);
    v.widgets.hovered.bg_fill = c(ui::TAB_ACTIVE_BG);
    v.widgets.hovered.weak_bg_fill = c(ui::TAB_ACTIVE_BG);
    v.widgets.active.bg_fill = c(ui::ACCENT_DIM);
    v.text_cursor.stroke.color = c(ui::CURSOR);
    // Rounded controls and popups, a soft shadow under popups (DESIGN.md tokens).
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = egui::CornerRadius::same(RADIUS_CONTROL);
    }
    v.widgets.inactive.bg_stroke = egui::Stroke::NONE;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, c(ui::BORDER));
    v.window_corner_radius = egui::CornerRadius::same(RADIUS_POPUP);
    v.menu_corner_radius = egui::CornerRadius::same(RADIUS_POPUP);
    let shadow = egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(140) };
    v.popup_shadow = shadow;
    v.window_shadow = shadow;
    v.window_fill = c(ui::RAISED_BG);
    ctx.set_visuals(v);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 24.0;
    });
}

// ---- tokens (DESIGN.md) ----

pub const RADIUS_CONTROL: u8 = 4;
pub const RADIUS_CHIP: u8 = 6;
pub const RADIUS_POPUP: u8 = 10;
pub const TITLE_H: f32 = 40.0;
pub const RAIL_W: f32 = 44.0;
pub const HEADER_H: f32 = 34.0;
pub const CRUMB_H: f32 = 26.0;
pub const ROW_H: f32 = 24.0;
pub const STATUS_H: f32 = 24.0;

/// Codicons in the bundled Nerd Font.
pub mod icon {
    pub const FILES: &str = "\u{eaf0}";
    pub const SOURCE_CONTROL: &str = "\u{ea68}";
    pub const SEARCH: &str = "\u{ea6d}";
    pub const GEAR: &str = "\u{eb51}";
    pub const SPARKLE: &str = "\u{ec10}";
    pub const SIDEBAR_LEFT: &str = "\u{ebf3}";
    pub const SIDEBAR_RIGHT: &str = "\u{ebf4}";
    pub const CHEVRON_DOWN: &str = "\u{eab4}";
    pub const CHEVRON_RIGHT: &str = "\u{eab6}";
    pub const REFRESH: &str = "\u{eb37}";
    pub const COLLAPSE_ALL: &str = "\u{eac5}";
    pub const BRANCH: &str = "\u{e725}";
    pub const CHECK: &str = "\u{eab2}";
    pub const ADD: &str = "\u{ea60}";
    pub const REMOVE: &str = "\u{eb3b}";
    pub const DISCARD: &str = "\u{eae2}";
    pub const PUSH: &str = "\u{eb41}";
    pub const PULL: &str = "\u{eb40}";
    pub const HISTORY: &str = "\u{ea82}";
    pub const QUESTION: &str = "\u{eb32}";
    pub const WORD_WRAP: &str = "\u{eb80}";
    pub const BLAME: &str = "\u{ea67}";
    pub const MAXIMIZE: &str = "\u{eb4c}";
    pub const RESTORE: &str = "\u{eb4d}";
    pub const NEW_FILE: &str = "\u{ea7f}";
    pub const NEW_FOLDER: &str = "\u{ea80}";
    pub const CLOSE: &str = "\u{ea76}";
    pub const INFO: &str = "\u{ea74}";
    pub const WARNING: &str = "\u{ea6c}";
    pub const ERROR: &str = "\u{ea87}";
    pub const FOLDER: &str = "\u{ea83}";
    pub const REPO: &str = "\u{ea62}";
    /// CPU and memory, as SF Symbols' `cpu` and `memorychip` (Doctor Mac State's menu bar).
    pub const CPU: &str = "\u{f4bc}";
    pub const MEMORY: &str = "\u{efc5}";
    pub const TERMINAL: &str = "\u{ea85}";
    pub const PLAY: &str = "\u{eb2c}";
    pub const ROBOT: &str = "\u{eb99}";
    pub const PREVIEW: &str = "\u{eb2f}";
    pub const SPLIT: &str = "\u{eb56}";
    pub const CODE: &str = "\u{eac4}";
}

// ---- shared widgets ----

/// A square, frameless icon button; `on` draws it as a pressed toggle.
pub fn icon_button(ui: &mut egui::Ui, glyph: &str, tip: &str, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 24.0), egui::Sense::click());
    let resp = resp.on_hover_text(tip);
    if resp.hovered() || on {
        ui.painter().rect_filled(rect, RADIUS_CONTROL, c(if on { ui::SEGMENT_BG } else { ui::HOVER_BG }));
    }
    let color = if resp.hovered() || on { c(ui::TEXT) } else { c(ui::DIM) };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, glyph, egui::FontId::monospace(15.0), color);
    resp
}

/// A small text toggle ("Aa", ".*"), as `icon_button`.
pub fn icon_button_text(ui: &mut egui::Ui, label: &str, tip: &str, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(26.0, 22.0), egui::Sense::click());
    let resp = resp.on_hover_text(tip);
    if resp.hovered() || on {
        ui.painter().rect_filled(rect, RADIUS_CONTROL, c(if on { ui::ACCENT_DIM } else { ui::HOVER_BG }));
    }
    let color = if resp.hovered() || on { c(ui::TEXT) } else { c(ui::DIM) };
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::monospace(12.5), color);
    resp
}

/// Draws a shortcut ("⌘K S", "Ctrl+Shift+P") as key caps ending at `right`; returns their width.
pub fn keycaps(painter: &egui::Painter, right: f32, cy: f32, keys: &str) -> f32 {
    let mut x = right;
    for part in keys.split(' ').filter(|p| !p.is_empty()).rev() {
        let g = painter.layout_no_wrap(part.to_string(), egui::FontId::proportional(11.5), c(ui::TEXT));
        let w = g.size().x + 10.0;
        let r = egui::Rect::from_min_size(egui::pos2(x - w, cy - 9.0), egui::vec2(w, 18.0));
        painter.rect(r, RADIUS_CONTROL, c(ui::KEYCAP_BG), egui::Stroke::new(1.0, c(ui::BORDER)), egui::StrokeKind::Inside);
        painter.galley(egui::pos2(r.left() + 5.0, cy - g.size().y / 2.0), g, c(ui::TEXT));
        x -= w + 4.0;
    }
    right - x
}

/// A count pill (badge) centred at `at`.
pub fn badge(painter: &egui::Painter, at: egui::Pos2, n: usize, fill: Color32) {
    let text = if n > 99 { "99+".to_string() } else { n.to_string() };
    let g = painter.layout_no_wrap(text, egui::FontId::proportional(9.5), c(ui::ON_ACCENT));
    let w = (g.size().x + 8.0).max(15.0);
    let r = egui::Rect::from_center_size(at, egui::vec2(w, 15.0));
    painter.rect_filled(r, 7.5, fill);
    painter.galley(r.center() - g.size() / 2.0, g, c(ui::ON_ACCENT));
}

/// A small-caps section title ("EXPLORER").
pub fn caps(text: &str, color: Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &text.to_uppercase(),
        0.0,
        egui::TextFormat { font_id: egui::FontId::proportional(11.0), color, extra_letter_spacing: 0.8, ..Default::default() },
    );
    job
}

/// A filled accent button that takes the full width: the one primary action of a panel.
pub fn primary_button(ui: &mut egui::Ui, label: &str, width: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, 28.0), egui::Sense::click());
    let fill = if resp.hovered() { c(duet_core::theme::claude::CLAY).gamma_multiply(1.15) } else { c(ui::ACCENT) };
    ui.painter().rect_filled(rect, RADIUS_CONTROL, fill);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(13.0), c(ui::ON_ACCENT));
    resp
}
