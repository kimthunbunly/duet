//! The rendered Markdown preview (copane's `preview/MarkdownView.tsx` and `MarkdownPreview.tsx`):
//! draws `duet_core::markdown`'s model the way GitHub shows a README. Headings with rules, lists
//! with bullets and checkboxes, quotes and alerts, highlighted code blocks, aligned tables, local
//! images (GIFs play), footnotes. Links report clicks; the app opens them.
// Wired into the app by a later change.

use crate::image_view::Picture;
use crate::style::c;
use duet_core::markdown::{self, AlertKind, Align, Block, Document, ImageRef, Item, Marker, Span};
use duet_core::theme::{Rgba, claude, syntax_style, ui};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Color32, FontFamily, FontId, Galley, Key, Modifiers, Pos2, Rect, Sense, Stroke, Vec2, pos2,
    vec2,
};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

// copane's `md*` colours.
const MD_HEADING: Rgba = claude::CLAY;
const MD_SUBHEADING: Rgba = claude::PERIWINKLE;
const MD_LINK: Rgba = claude::PERIWINKLE;
const MD_CODE: Rgba = Rgba::hex(0x8cc79a);
const MD_CODE_BG: Rgba = Rgba::hex(0x1d1d1d);
const MD_RULE: Rgba = Rgba::hex(0x3a3a3a);

fn alert_color(k: AlertKind) -> Rgba {
    match k {
        AlertKind::Note => Rgba::hex(0x6aa5d6),
        AlertKind::Tip => claude::GREEN,
        AlertKind::Important => claude::PURPLE,
        AlertKind::Warning => claude::AMBER,
        AlertKind::Caution => claude::ROSE,
    }
}

const BODY: f32 = 14.0;
const CODE_SIZE: f32 = 13.0;
const GAP: f32 = 10.0;
const TIGHT_GAP: f32 = 2.0;
/// Inline images are no taller than this (copane: 20 rows).
const MAX_IMAGE_H: f32 = 360.0;
const LINE_STEP: f32 = 40.0;

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 24.0,
        2 => 20.0,
        3 => 17.0,
        4 => 15.0,
        _ => BODY,
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MarkdownOutput {
    /// A clicked link: an http(s) URL, or a path relative to the Markdown file.
    pub open_link: Option<String>,
}

struct PicEntry {
    stamp: Option<(u64, std::time::SystemTime)>,
    checked: f64,
    pic: Result<Picture, String>,
}

pub struct MarkdownView {
    doc: Document,
    version: Option<u64>,
    offset: f32,
    viewport_h: f32,
    content_h: f32,
    highlights: HashMap<u64, Option<Arc<duet_syntax::Lines>>>,
    pics: HashMap<PathBuf, PicEntry>,
    /// Where the document's local images are read from.
    fs: duet_core::pfs::Fs,
}

impl Default for MarkdownView {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkdownView {
    /// A view whose local images are read from `fs` (a remote project's server).
    pub fn with_fs(fs: duet_core::pfs::Fs) -> Self {
        Self { fs, ..Self::new() }
    }

    pub fn new() -> Self {
        MarkdownView {
            doc: Document::default(),
            version: None,
            offset: 0.0,
            viewport_h: 0.0,
            content_h: 0.0,
            highlights: HashMap::new(),
            pics: HashMap::new(),
            fs: duet_core::pfs::local(),
        }
    }

    /// Draw `source` (re-parsed only when `version` changes). Arrows, PgUp/PgDn, Space and
    /// Home/End scroll while `focused`.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        source: &str,
        base_dir: &Path,
        version: u64,
        focused: bool,
    ) -> MarkdownOutput {
        if self.version != Some(version) {
            self.doc = markdown::parse(source);
            self.version = Some(version);
            // Keep the highlights still in use.
            let mut keep = HashMap::new();
            collect_code(&self.doc.blocks, &mut |lang, text| {
                let k = code_key(lang, text);
                if let Some(v) = self.highlights.remove(&k) {
                    keep.insert(k, v);
                }
            });
            self.highlights = keep;
        }

        let mut scroll_to = None;
        if focused {
            let page = (self.viewport_h - LINE_STEP).max(LINE_STEP);
            let max = (self.content_h - self.viewport_h).max(0.0);
            ui.input_mut(|i| {
                let mut by = 0.0;
                if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    by += LINE_STEP;
                }
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    by -= LINE_STEP;
                }
                if i.consume_key(Modifiers::NONE, Key::PageDown)
                    || i.consume_key(Modifiers::NONE, Key::Space)
                {
                    by += page;
                }
                if i.consume_key(Modifiers::NONE, Key::PageUp)
                    || i.consume_key(Modifiers::SHIFT, Key::Space)
                {
                    by -= page;
                }
                if by != 0.0 {
                    scroll_to = Some((self.offset + by).clamp(0.0, max));
                }
                if i.consume_key(Modifiers::NONE, Key::Home) {
                    scroll_to = Some(0.0);
                }
                if i.consume_key(Modifiers::NONE, Key::End) {
                    scroll_to = Some(max);
                }
            });
        }

        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, c(ui::BG));
        let mut area = egui::ScrollArea::vertical()
            .id_salt("md-preview")
            .auto_shrink([false, false]);
        if let Some(y) = scroll_to {
            area = area.vertical_scroll_offset(y);
        }
        let mut out = MarkdownOutput::default();
        let doc = &self.doc;
        let mut r = Renderer {
            fs: self.fs.as_ref(),
            base_dir,
            pics: &mut self.pics,
            highlights: &mut self.highlights,
            link: &mut out.open_link,
            counter: 0,
        };
        let res = area.show(ui, |ui| {
            egui::Frame::new()
                .inner_margin(egui::Margin {
                    left: 24,
                    right: 24,
                    top: 14,
                    bottom: 32,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    r.blocks(
                        ui,
                        &doc.blocks,
                        Ctx {
                            depth_gap: GAP,
                            color: ui::TEXT,
                        },
                    );
                    r.footnotes(ui, doc);
                });
        });
        self.offset = res.state.clamped_offset().y;
        self.viewport_h = res.inner_rect.height();
        self.content_h = res.content_size.y;
        out
    }
}

fn code_key(lang: &str, text: &str) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (lang, text).hash(&mut h);
    h.finish()
}

fn collect_code(blocks: &[Block], f: &mut impl FnMut(&str, &str)) {
    for b in blocks {
        match b {
            Block::Code { lang, text } => f(lang, text),
            Block::Quote { blocks, .. } | Block::Details { blocks, .. } | Block::Center(blocks) => {
                collect_code(blocks, f)
            }
            Block::List { items, .. } => items.iter().for_each(|i| collect_code(&i.blocks, f)),
            _ => {}
        }
    }
}

#[derive(Clone, Copy)]
struct Ctx {
    /// Space between blocks (less in tight list items).
    depth_gap: f32,
    /// Text colour (dim in plain quotes).
    color: Rgba,
}

/// How a run of inline text is drawn.
#[derive(Clone, Copy)]
struct Base {
    color: Rgba,
    size: f32,
    bold: bool,
}

fn mono(size: f32, bold: bool) -> FontId {
    if bold {
        FontId::new(size, FontFamily::Name("mono-bold".into()))
    } else {
        FontId::monospace(size)
    }
}

/// The text of some spans as a layout job, with the char ranges of its links.
fn build_job(spans: &[Span], base: Base, wrap: f32) -> (LayoutJob, Vec<(Range<usize>, String)>) {
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap;
    let mut links = vec![];
    let mut chars = 0usize;
    for s in spans {
        let st = s.style;
        let size = if st.sup || st.sub || st.small {
            base.size * 0.8
        } else {
            base.size
        };
        let color = if s.link.is_some() || st.pic {
            MD_LINK
        } else if st.code {
            MD_CODE
        } else if st.mark {
            ui::BG
        } else if st.sup {
            ui::ACCENT
        } else if st.sub || st.small {
            ui::DIM
        } else {
            base.color
        };
        let background = if st.code {
            c(MD_CODE_BG)
        } else if st.kbd {
            c(ui::SEGMENT_BG)
        } else if st.mark {
            c(claude::AMBER)
        } else {
            Color32::TRANSPARENT
        };
        let line = |on: bool| {
            if on {
                Stroke::new(1.0, c(color))
            } else {
                Stroke::NONE
            }
        };
        let bold = base.bold || st.bold;
        let fmt = |bold: bool| TextFormat {
            font_id: mono(size, bold),
            color: c(color),
            background,
            italics: st.italic,
            underline: line(st.underline),
            strikethrough: line(st.strike),
            valign: if st.sup {
                egui::Align::TOP
            } else if st.sub {
                egui::Align::BOTTOM
            } else {
                egui::Align::Center
            },
            ..Default::default()
        };
        // The bold font has no emoji or symbols: those use the regular one.
        if bold {
            let mut run = String::new();
            let mut run_bold = true;
            for ch in s.text.chars() {
                let b = (ch as u32) < 0x2000;
                if b != run_bold && !run.is_empty() {
                    job.append(&run, 0.0, fmt(run_bold));
                    run.clear();
                }
                run_bold = b;
                run.push(ch);
            }
            if !run.is_empty() {
                job.append(&run, 0.0, fmt(run_bold));
            }
        } else {
            job.append(&s.text, 0.0, fmt(false));
        }
        let n = s.text.chars().count();
        if let Some(l) = &s.link {
            links.push((chars..chars + n, l.clone()));
        }
        chars += n;
    }
    (job, links)
}

/// The link under `p` (relative to the galley), if any.
fn link_at<'a>(
    galley: &Galley,
    links: &'a [(Range<usize>, String)],
    p: Vec2,
) -> Option<&'a String> {
    if links.is_empty() || !galley.rect.expand(2.0).contains(p.to_pos2()) {
        return None;
    }
    let cur = galley.cursor_from_pos(p);
    let i = cur.index.0;
    let hit = |i: usize| {
        let a = galley.pos_from_cursor(egui::text::CCursor::new(i));
        let b = galley.pos_from_cursor(egui::text::CCursor::new(i + 1));
        a.min.y == b.min.y && a.min.x <= p.x && p.x < b.min.x && a.min.y <= p.y && p.y <= a.max.y
    };
    let ch = [i, i.saturating_sub(1)].into_iter().find(|&i| hit(i))?;
    links.iter().find(|(r, _)| r.contains(&ch)).map(|(_, l)| l)
}

struct Renderer<'a> {
    fs: &'a dyn duet_core::pfs::ProjectFs,
    base_dir: &'a Path,
    pics: &'a mut HashMap<PathBuf, PicEntry>,
    highlights: &'a mut HashMap<u64, Option<Arc<duet_syntax::Lines>>>,
    link: &'a mut Option<String>,
    /// For unique ids (code blocks' and tables' scroll areas).
    counter: usize,
}

impl Renderer<'_> {
    fn next_id(&mut self) -> usize {
        self.counter += 1;
        self.counter
    }

    /// Hover and click handling for links in a galley drawn at `origin`.
    fn links(
        &mut self,
        ui: &egui::Ui,
        resp: &egui::Response,
        galley: &Galley,
        links: &[(Range<usize>, String)],
        origin: Pos2,
    ) {
        let Some(p) = resp.hover_pos() else { return };
        if let Some(l) = link_at(galley, links, p - origin) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            if resp.clicked() {
                *self.link = Some(l.clone());
            }
        }
    }

    fn inline(&mut self, ui: &mut egui::Ui, spans: &[Span], base: Base) {
        if spans.is_empty() {
            return;
        }
        let (job, links) = build_job(spans, base, ui.available_width().max(20.0));
        let galley = ui.painter().layout_job(job);
        let sense = if links.is_empty() {
            Sense::hover()
        } else {
            Sense::click()
        };
        let (rect, resp) = ui.allocate_exact_size(galley.size(), sense);
        self.links(ui, &resp, &galley, &links, rect.min);
        if let Some(p) = resp.hover_pos()
            && let Some(l) = link_at(&galley, &links, p - rect.min)
        {
            resp.clone().on_hover_text_at_pointer(l.as_str());
        }
        ui.painter().galley(rect.min, galley, c(base.color));
    }

    fn blocks(&mut self, ui: &mut egui::Ui, blocks: &[Block], cx: Ctx) {
        for (i, b) in blocks.iter().enumerate() {
            if i > 0 {
                ui.add_space(cx.depth_gap);
            }
            self.block(ui, b, cx);
        }
    }

    fn block(&mut self, ui: &mut egui::Ui, b: &Block, cx: Ctx) {
        match b {
            Block::Heading { level, text } => self.heading(ui, *level, text),
            Block::Paragraph(spans) => self.inline(
                ui,
                spans,
                Base {
                    color: cx.color,
                    size: BODY,
                    bold: false,
                },
            ),
            Block::Images(imgs) => self.images(ui, imgs, cx),
            Block::List { items, loose } => self.list(ui, items, *loose, cx),
            Block::Quote { alert, blocks } => self.quote(ui, *alert, blocks, cx),
            Block::Code { lang, text } => self.code(ui, lang, text),
            Block::Table {
                align,
                header,
                rows,
            } => self.table(ui, align, header, rows),
            Block::Rule => {
                let (rect, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
                ui.painter().hline(
                    rect.x_range(),
                    rect.center().y,
                    Stroke::new(1.0, c(MD_RULE)),
                );
            }
            Block::Details { summary, blocks } => {
                self.inline(
                    ui,
                    summary,
                    Base {
                        color: cx.color,
                        size: BODY,
                        bold: true,
                    },
                );
                if !blocks.is_empty() {
                    ui.add_space(TIGHT_GAP + 2.0);
                    self.blocks(ui, blocks, cx);
                }
            }
            Block::Center(blocks) => {
                ui.vertical_centered(|ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    self.blocks(ui, blocks, cx);
                });
            }
        }
    }

    fn heading(&mut self, ui: &mut egui::Ui, level: u8, text: &[Span]) {
        let color = match level {
            1 | 2 => MD_HEADING,
            3 => MD_SUBHEADING,
            4 => ui::TEXT,
            _ => ui::DIM,
        };
        if level <= 2 {
            ui.add_space(4.0);
        }
        self.inline(
            ui,
            text,
            Base {
                color,
                size: heading_size(level),
                bold: true,
            },
        );
        // h1 and h2 get a rule underneath, as on GitHub.
        if level <= 2 {
            ui.add_space(4.0);
            let w = if level == 1 { 2.0 } else { 1.0 };
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), w), Sense::hover());
            ui.painter().rect_filled(rect, 0.0, c(MD_RULE));
        }
    }

    fn list(&mut self, ui: &mut egui::Ui, items: &[Item], loose: bool, cx: Ctx) {
        let font = mono(BODY, false);
        let markers: Vec<String> = items.iter().map(|i| i.marker.text()).collect();
        let marker_w = markers
            .iter()
            .map(|m| {
                ui.painter()
                    .layout_no_wrap(m.clone(), font.clone(), Color32::WHITE)
                    .size()
                    .x
            })
            .fold(0.0f32, f32::max)
            + ui.painter()
                .layout_no_wrap(" ".into(), font.clone(), Color32::WHITE)
                .size()
                .x;
        let gap = if loose { GAP } else { TIGHT_GAP };
        for (i, (item, m)) in items.iter().zip(&markers).enumerate() {
            if i > 0 {
                ui.add_space(gap);
            }
            let color = match item.marker {
                Marker::Task(true) => ui::OK,
                Marker::Task(false) => ui::DIM,
                _ => MD_SUBHEADING,
            };
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let (rect, _) = ui.allocate_exact_size(vec2(marker_w, BODY + 2.0), Sense::hover());
                ui.painter()
                    .text(rect.min, egui::Align2::LEFT_TOP, m, font.clone(), c(color));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                    self.blocks(
                        ui,
                        &item.blocks,
                        Ctx {
                            depth_gap: gap,
                            ..cx
                        },
                    );
                });
            });
        }
    }

    fn quote(&mut self, ui: &mut egui::Ui, alert: Option<AlertKind>, blocks: &[Block], cx: Ctx) {
        let bar = alert.map(alert_color).unwrap_or(MD_RULE);
        let resp = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if let Some(k) = alert {
                    let mut job = LayoutJob::default();
                    let col = c(alert_color(k));
                    job.append(
                        k.icon(),
                        0.0,
                        TextFormat {
                            font_id: mono(BODY, false),
                            color: col,
                            ..Default::default()
                        },
                    );
                    job.append(
                        &format!(" {}", k.label()),
                        0.0,
                        TextFormat {
                            font_id: mono(BODY, true),
                            color: col,
                            ..Default::default()
                        },
                    );
                    ui.label(job);
                    ui.add_space(TIGHT_GAP + 2.0);
                }
                let color = if alert.is_some() { ui::TEXT } else { ui::DIM };
                self.blocks(ui, blocks, Ctx { color, ..cx });
            });
        });
        let r = resp.response.rect;
        ui.painter().rect_filled(
            Rect::from_min_size(r.min + vec2(2.0, 0.0), vec2(3.0, r.height())),
            1.0,
            c(bar),
        );
    }

    fn code(&mut self, ui: &mut egui::Ui, lang: &str, text: &str) {
        let key = code_key(lang, text);
        let lines = self
            .highlights
            .entry(key)
            .or_insert_with(|| {
                if lang.is_empty() {
                    None
                } else {
                    duet_syntax::highlight(lang, text).map(Arc::new)
                }
            })
            .clone();
        let id = self.next_id();
        egui::Frame::new()
            .fill(c(MD_CODE_BG))
            .inner_margin(10)
            .corner_radius(4)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                if !lang.is_empty() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        ui.label(
                            egui::RichText::new(lang)
                                .font(mono(11.0, false))
                                .color(c(ui::DIM)),
                        );
                    });
                }
                let job = code_job(text, lines.as_deref());
                egui::ScrollArea::horizontal()
                    .id_salt(("md-code", id))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.label(job);
                    });
            });
    }

    fn table(
        &mut self,
        ui: &mut egui::Ui,
        align: &[Align],
        header: &[Vec<Span>],
        rows: &[Vec<Vec<Span>>],
    ) {
        let n = header
            .len()
            .max(rows.iter().map(|r| r.len()).max().unwrap_or(0));
        if n == 0 {
            return;
        }
        let pad = vec2(8.0, 4.0);
        let head_base = Base {
            color: MD_HEADING,
            size: BODY,
            bold: true,
        };
        let body_base = Base {
            color: ui::TEXT,
            size: BODY,
            bold: false,
        };
        fn pick<'a>(
            header: &'a [Vec<Span>],
            r: Option<&'a Vec<Vec<Span>>>,
            h: bool,
            i: usize,
        ) -> &'a [Span] {
            let found = if h {
                header.get(i)
            } else {
                r.and_then(|r| r.get(i))
            };
            found.map(|v| v.as_slice()).unwrap_or(&[])
        }
        let cell = |r, h, i| pick(header, r, h, i);
        let all_rows: Vec<(bool, Option<&Vec<Vec<Span>>>)> = std::iter::once((true, None))
            .chain(rows.iter().map(|r| (false, Some(r))))
            .collect();
        // Natural widths, then shrink the widest columns until the table fits.
        let min_col = 3.0
            * ui.painter()
                .layout_no_wrap("M".into(), mono(BODY, false), Color32::WHITE)
                .size()
                .x;
        let mut widths: Vec<f32> = (0..n)
            .map(|i| {
                all_rows
                    .iter()
                    .map(|(h, r)| {
                        let (job, _) = build_job(
                            cell(*r, *h, i),
                            if *h { head_base } else { body_base },
                            f32::INFINITY,
                        );
                        ui.painter().layout_job(job).size().x
                    })
                    .fold(min_col, f32::max)
                    + 2.0 * pad.x
            })
            .collect();
        let room = ui.available_width() - (n as f32 + 1.0);
        let floor = min_col + 2.0 * pad.x + 30.0;
        loop {
            let total: f32 = widths.iter().sum();
            if total <= room {
                break;
            }
            let (i, &widest) = widths
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .expect("columns");
            if widest <= floor {
                break;
            }
            let second = widths
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, w)| *w)
                .fold(floor, f32::max);
            widths[i] = (widest - (total - room))
                .max(second.min(widest - 1.0))
                .max(floor);
        }
        // Lay out every cell at its column width.
        type Laid = (Arc<Galley>, Vec<(Range<usize>, String)>);
        let laid: Vec<Vec<Laid>> = all_rows
            .iter()
            .map(|(h, r)| {
                (0..n)
                    .map(|i| {
                        let (job, links) = build_job(
                            cell(*r, *h, i),
                            if *h { head_base } else { body_base },
                            widths[i] - 2.0 * pad.x,
                        );
                        (ui.painter().layout_job(job), links)
                    })
                    .collect()
            })
            .collect();
        let heights: Vec<f32> = laid
            .iter()
            .map(|r| r.iter().map(|(g, _)| g.size().y).fold(BODY, f32::max) + 2.0 * pad.y)
            .collect();
        let total = vec2(
            widths.iter().sum::<f32>() + n as f32 + 1.0,
            heights.iter().sum::<f32>() + laid.len() as f32 + 1.0,
        );
        let id = self.next_id();
        egui::ScrollArea::horizontal()
            .id_salt(("md-table", id))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let (rect, resp) = ui.allocate_exact_size(total, Sense::click());
                let p = ui.painter();
                let stroke = Stroke::new(1.0, c(MD_RULE));
                p.rect_filled(
                    Rect::from_min_size(rect.min, vec2(total.x, heights[0] + 1.0)),
                    0.0,
                    c(ui::HEADER_BG),
                );
                let mut y = rect.top();
                for (ri, row) in laid.iter().enumerate() {
                    p.hline(rect.x_range(), y + 0.5, stroke);
                    let mut x = rect.left();
                    for (ci, (galley, links)) in row.iter().enumerate() {
                        p.vline(x + 0.5, y..=y + heights[ri] + 1.0, stroke);
                        let inner = widths[ci] - 2.0 * pad.x;
                        let dx = match align.get(ci).copied().unwrap_or(Align::Left) {
                            Align::Left => 0.0,
                            Align::Center => (inner - galley.size().x) / 2.0,
                            Align::Right => inner - galley.size().x,
                        };
                        let at = pos2(x + 1.0 + pad.x + dx.max(0.0), y + 1.0 + pad.y);
                        self.links(ui, &resp, galley, links, at);
                        p.galley(at, galley.clone(), c(ui::TEXT));
                        x += widths[ci] + 1.0;
                    }
                    p.vline(x + 0.5, y..=y + heights[ri] + 1.0, stroke);
                    y += heights[ri] + 1.0;
                }
                p.hline(rect.x_range(), y + 0.5, stroke);
            });
    }

    /// A local image, (re)loaded when the file changes; checked at most every 2 s.
    fn picture(&mut self, ui: &egui::Ui, path: &Path) -> Option<&mut Picture> {
        let now = ui.input(|i| i.time);
        let stale = self.pics.get(path).is_none_or(|e| now - e.checked > 2.0);
        if stale {
            let stamp = self.fs.stat(path).ok().and_then(|m| Some((m.len, m.mtime?)));
            let entry = self.pics.get_mut(path);
            match entry {
                Some(e) if e.stamp == stamp => e.checked = now,
                _ => {
                    let pic = if stamp.is_some() {
                        Picture::load(self.fs, path)
                    } else {
                        Err("missing".into())
                    };
                    self.pics.insert(
                        path.to_path_buf(),
                        PicEntry {
                            stamp,
                            checked: now,
                            pic,
                        },
                    );
                }
            }
        }
        self.pics.get_mut(path).and_then(|e| e.pic.as_mut().ok())
    }

    fn images(&mut self, ui: &mut egui::Ui, imgs: &[ImageRef], cx: Ctx) {
        let avail = ui.available_width();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
            for img in imgs {
                let path = markdown::local_image_path(&img.src, self.base_dir);
                let link = img.link.clone();
                let drawn = path.as_deref().and_then(|p| {
                    let pic = self.picture(ui, p)?;
                    let mut size = pic.size();
                    if size.x > avail {
                        size *= avail / size.x;
                    }
                    if size.y > MAX_IMAGE_H {
                        size *= MAX_IMAGE_H / size.y;
                    }
                    let sense = if link.is_some() {
                        Sense::click()
                    } else {
                        Sense::hover()
                    };
                    let (rect, resp) = ui.allocate_exact_size(size.max(vec2(1.0, 1.0)), sense);
                    if ui.is_rect_visible(rect) {
                        pic.paint(ui, rect, true);
                    }
                    Some(resp)
                });
                match drawn {
                    Some(resp) => {
                        if let Some(l) = link {
                            if resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if resp.clicked() {
                                *self.link = Some(l);
                            }
                        }
                    }
                    None => {
                        // Missing or unreadable: the alt text, as copane shows non-local images.
                        let alt = if img.alt.trim().is_empty() {
                            "image"
                        } else {
                            img.alt.trim()
                        };
                        let span = Span {
                            text: format!("🖼 {alt}"),
                            style: markdown::Style {
                                pic: true,
                                ..Default::default()
                            },
                            link: link.or(Some(img.src.clone())),
                        };
                        self.inline(
                            ui,
                            &[span],
                            Base {
                                color: cx.color,
                                size: BODY,
                                bold: false,
                            },
                        );
                    }
                }
            }
        });
    }

    fn footnotes(&mut self, ui: &mut egui::Ui, doc: &Document) {
        if doc.notes.is_empty() {
            return;
        }
        ui.add_space(GAP * 2.0);
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(rect, 0.0, c(MD_RULE));
        ui.add_space(GAP / 2.0);
        let font = mono(BODY, false);
        let w = ui
            .painter()
            .layout_no_wrap(
                format!("[{}] ", doc.notes.len()),
                font.clone(),
                Color32::WHITE,
            )
            .size()
            .x;
        for note in &doc.notes {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
                let (r, _) = ui.allocate_exact_size(vec2(w, BODY + 2.0), Sense::hover());
                ui.painter().text(
                    r.min,
                    egui::Align2::LEFT_TOP,
                    format!("[{}]", note.n),
                    font.clone(),
                    c(ui::ACCENT),
                );
                ui.vertical(|ui| {
                    self.inline(
                        ui,
                        &note.text,
                        Base {
                            color: ui::DIM,
                            size: BODY,
                            bold: false,
                        },
                    )
                });
            });
            ui.add_space(TIGHT_GAP);
        }
    }
}

/// A code block's text, coloured by Tree-sitter captures when the language is known.
fn code_job(text: &str, lines: Option<&duet_syntax::Lines>) -> LayoutJob {
    let mut job = LayoutJob::default();
    let fmt = |st: duet_core::theme::SyntaxStyle| TextFormat {
        font_id: mono(CODE_SIZE, st.bold),
        color: c(st.fg),
        italics: st.italic,
        underline: if st.underline {
            Stroke::new(1.0, c(st.fg))
        } else {
            Stroke::NONE
        },
        ..Default::default()
    };
    let plain = fmt(syntax_style("default"));
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            job.append("\n", 0.0, plain.clone());
        }
        let spans = lines.and_then(|l| l.get(n));
        let mut at = 0usize;
        for s in spans.into_iter().flatten() {
            let (a, b) = (s.start as usize, s.end as usize);
            if a < at || b > line.len() {
                continue;
            }
            let (Some(gap), Some(seg)) = (line.get(at..a), line.get(a..b)) else {
                continue;
            };
            job.append(gap, 0.0, plain.clone());
            job.append(seg, 0.0, fmt(syntax_style(s.capture)));
            at = b;
        }
        job.append(line.get(at..).unwrap_or(""), 0.0, plain.clone());
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_job_colours_known_languages() {
        let text = "fn main() {}\nlet x = 1;";
        let lines = duet_syntax::highlight("rust", text);
        assert!(lines.is_some());
        let job = code_job(text, lines.as_ref());
        assert_eq!(job.text, text);
        assert!(job.sections.len() > 2);
        // Unknown language: plain text.
        assert!(duet_syntax::highlight("nolang", "x").is_none());
        assert_eq!(code_job("a\nb", None).text, "a\nb");
    }

    #[test]
    fn link_ranges_follow_chars() {
        let spans = markdown::inline_markdown("é [lnk](https://x.y) after");
        let (job, links) = build_job(
            &spans,
            Base {
                color: ui::TEXT,
                size: BODY,
                bold: false,
            },
            400.0,
        );
        assert_eq!(job.text, "é lnk after");
        assert_eq!(links, vec![(2..5, "https://x.y".to_string())]);
    }

    #[test]
    fn renders_a_readme_headlessly() {
        let dir = std::env::temp_dir().join(format!("duet-md-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        image::RgbaImage::new(40, 20)
            .save(dir.join("pic.png"))
            .expect("png");
        let src = "<div align=\"center\">\n\n# Title :rocket:\n\n![pic](pic.png) ![gone](missing.png)\n\n</div>\n\n## Sub\n\n**bold ✅** *it* `code` [link](https://x.y)[^1]\n\n- [ ] task\n- [x] done\n  1. one\n\n> [!TIP]\n> Tip text\n\n> quote\n\n```rust\nfn main() {}\n```\n\n| a | b |\n|:-:|--:|\n| 1 | 2 |\n\n---\n\n<details><summary>More</summary>Inside</details>\n\n[^1]: note\n";
        let ctx = egui::Context::default();
        crate::style::install(&ctx);
        let mut view = MarkdownView::new();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
                time: Some(frame as f64 * 0.1),
                ..Default::default()
            };
            let mut full = ctx.run_ui(input, |ui| {
                let out = view.show(ui, src, &dir, 1, true);
                assert_eq!(out.open_link, None);
            });
            full.textures_delta.clear();
        }
        assert!(view.content_h > 300.0, "content height {}", view.content_h);
        assert!(view.pics.values().any(|e| e.pic.is_ok()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
