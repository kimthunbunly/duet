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
    ctx.set_visuals(v);
}
