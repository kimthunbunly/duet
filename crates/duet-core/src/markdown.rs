//! Markdown parsed into a render model, the way copane's `preview/MarkdownView.tsx` shows a
//! README: headings, paragraphs with inline styles and links, lists with task checkboxes, quotes
//! and GitHub alerts, code blocks, aligned tables, rules, footnotes, emoji shortcodes, and the
//! common HTML in READMEs (centred blocks, `<b>`, `<br>`, `<img>`, `<details>`, HTML tables).
//!
//! Parsed with `pulldown-cmark` (GitHub-flavoured options). The model is UI-free: the app draws it.

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, Options, Parser, Tag, TagEnd,
};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Inline text attributes. Colours are the app's business; these say what the text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub underline: bool,
    /// Inline code (`` `x` `` or `<code>`).
    pub code: bool,
    /// `<kbd>`.
    pub kbd: bool,
    /// `<mark>`.
    pub mark: bool,
    /// `<sup>` (footnote references too).
    pub sup: bool,
    /// `<sub>`.
    pub sub: bool,
    /// `<small>`.
    pub small: bool,
    /// An image shown as text ("🖼 alt").
    pub pic: bool,
}

/// A run of text with one style, and the link it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
}

pub type Inlines = Vec<Span>;

/// The plain text of some inlines.
pub fn plain_text(spans: &[Span]) -> String {
    spans.iter().map(|s| s.text.as_str()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

impl AlertKind {
    pub fn icon(self) -> &'static str {
        match self {
            AlertKind::Note => "ℹ",
            AlertKind::Tip => "✦",
            AlertKind::Important => "❢",
            AlertKind::Warning => "⚠",
            AlertKind::Caution => "⛔",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            AlertKind::Note => "Note",
            AlertKind::Tip => "Tip",
            AlertKind::Important => "Important",
            AlertKind::Warning => "Warning",
            AlertKind::Caution => "Caution",
        }
    }
}

/// A list item's marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Marker {
    /// A bullet; the nesting depth picks •, ◦ or ▪.
    Bullet(usize),
    Number(u64),
    /// A task checkbox, checked or not.
    Task(bool),
}

impl Marker {
    pub fn text(&self) -> String {
        match self {
            Marker::Bullet(d) => ["•", "◦", "▪"][d % 3].to_string(),
            Marker::Number(n) => format!("{n}."),
            Marker::Task(true) => "☑".into(),
            Marker::Task(false) => "☐".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub marker: Marker,
    pub blocks: Vec<Block>,
}

/// A picture in a paragraph made only of pictures: `src` as written (see [`local_image_path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRef {
    pub src: String,
    pub alt: String,
    /// The link around it, if any.
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Heading {
        level: u8,
        text: Inlines,
    },
    Paragraph(Inlines),
    /// A paragraph of only local images (shown as pictures; text "🖼 alt" when they can't load).
    Images(Vec<ImageRef>),
    List {
        items: Vec<Item>,
        loose: bool,
    },
    Quote {
        alert: Option<AlertKind>,
        blocks: Vec<Block>,
    },
    Code {
        lang: String,
        text: String,
    },
    Table {
        align: Vec<Align>,
        header: Vec<Inlines>,
        rows: Vec<Vec<Inlines>>,
    },
    Rule,
    /// `<details>`: "▸ summary" then the content (always open, as copane).
    Details {
        summary: Inlines,
        blocks: Vec<Block>,
    },
    /// Blocks inside a centring HTML wrapper (`<div align="center">`, `<center>`...).
    Center(Vec<Block>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Footnote {
    pub n: usize,
    pub text: Inlines,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub notes: Vec<Footnote>,
}

/// Parse a Markdown text. Never fails: anything odd is shown as text.
pub fn parse(src: &str) -> Document {
    let (body, notes) = extract_footnotes(src);
    Document {
        blocks: parse_blocks(&body, 0),
        notes: notes
            .into_iter()
            .map(|(n, text)| Footnote {
                n,
                text: inline_markdown(&text),
            })
            .collect(),
    }
}

// ---- helpers shared with the app ----

/// A local image's path, or None for remote URLs (never fetched) and data URIs.
pub fn local_image_path(href: &str, base_dir: &Path) -> Option<PathBuf> {
    let scheme = re(r"^[a-zA-Z][a-zA-Z0-9+.-]*:");
    if href.is_empty() || scheme.is_match(href) || href.starts_with("//") {
        return None;
    }
    let raw = href.split(['?', '#']).next().unwrap_or("");
    if raw.is_empty() {
        return None;
    }
    Some(base_dir.join(percent_decode(raw)))
}

/// `my%20pic.png` → `my pic.png`; a stray `%` (`50%.png`) stays as written.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && b[i + 1].is_ascii_hexdigit()
            && b[i + 2].is_ascii_hexdigit()
        {
            let hex = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hex(b[i + 1]) * 16 + hex(b[i + 2]));
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

fn re(pat: &'static str) -> &'static Regex {
    static CACHE: OnceLock<std::sync::Mutex<Vec<(&'static str, &'static Regex)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut list = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, r)) = list.iter().find(|(p, _)| *p == pat) {
        return r;
    }
    let r: &'static Regex = Box::leak(Box::new(Regex::new(pat).expect("valid regex")));
    list.push((pat, r));
    r
}

const ENTITIES: &[(&str, &str)] = &[
    ("amp", "&"),
    ("lt", "<"),
    ("gt", ">"),
    ("quot", "\""),
    ("apos", "'"),
    ("nbsp", "\u{a0}"),
    ("copy", "©"),
    ("reg", "®"),
    ("mdash", "—"),
    ("ndash", "–"),
    ("hellip", "…"),
];

/// HTML entities (`&amp;`, `&#65;`, `&#x42;` and a few named ones); unknown ones stay as written.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    re(r"(?i)&(#x[0-9a-f]+|#\d+|[a-z]+);")
        .replace_all(s, |c: &regex::Captures| {
            let e = &c[1];
            let whole = c[0].to_string();
            if let Some(num) = e.strip_prefix('#') {
                let v = match num.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => num.parse().ok(),
                };
                return v
                    .and_then(char::from_u32)
                    .map(String::from)
                    .unwrap_or(whole);
            }
            let lower = e.to_ascii_lowercase();
            ENTITIES
                .iter()
                .find(|(n, _)| *n == lower)
                .map(|(_, v)| v.to_string())
                .unwrap_or(whole)
        })
        .into_owned()
}

/// Common GitHub emoji shortcodes (copane uses the full gemoji list; this is the usual subset).
const EMOJI: &[(&str, &str)] = &[
    ("+1", "👍"),
    ("-1", "👎"),
    ("thumbsup", "👍"),
    ("thumbsdown", "👎"),
    ("smile", "😄"),
    ("smiley", "😃"),
    ("grinning", "😀"),
    ("laughing", "😆"),
    ("joy", "😂"),
    ("wink", "😉"),
    ("blush", "😊"),
    ("heart_eyes", "😍"),
    ("sunglasses", "😎"),
    ("thinking", "🤔"),
    ("confused", "😕"),
    ("cry", "😢"),
    ("sob", "😭"),
    ("scream", "😱"),
    ("angry", "😠"),
    ("neutral_face", "😐"),
    ("sweat_smile", "😅"),
    ("upside_down_face", "🙃"),
    ("slightly_smiling_face", "🙂"),
    ("heart", "❤️"),
    ("broken_heart", "💔"),
    ("star", "⭐"),
    ("star2", "🌟"),
    ("sparkles", "✨"),
    ("zap", "⚡"),
    ("fire", "🔥"),
    ("boom", "💥"),
    ("tada", "🎉"),
    ("confetti_ball", "🎊"),
    ("rocket", "🚀"),
    ("bulb", "💡"),
    ("memo", "📝"),
    ("pencil", "📝"),
    ("pencil2", "✏️"),
    ("book", "📖"),
    ("books", "📚"),
    ("bookmark", "🔖"),
    ("link", "🔗"),
    ("lock", "🔒"),
    ("unlock", "🔓"),
    ("key", "🔑"),
    ("bell", "🔔"),
    ("mag", "🔍"),
    ("wrench", "🔧"),
    ("hammer", "🔨"),
    ("hammer_and_wrench", "🛠️"),
    ("gear", "⚙️"),
    ("package", "📦"),
    ("truck", "🚚"),
    ("bug", "🐛"),
    ("construction", "🚧"),
    ("warning", "⚠️"),
    ("no_entry", "⛔"),
    ("no_entry_sign", "🚫"),
    ("x", "❌"),
    ("heavy_check_mark", "✔️"),
    ("white_check_mark", "✅"),
    ("ballot_box_with_check", "☑️"),
    ("heavy_plus_sign", "➕"),
    ("heavy_minus_sign", "➖"),
    ("question", "❓"),
    ("exclamation", "❗"),
    ("information_source", "ℹ️"),
    ("arrow_right", "➡️"),
    ("arrow_left", "⬅️"),
    ("arrow_up", "⬆️"),
    ("arrow_down", "⬇️"),
    ("arrows_counterclockwise", "🔄"),
    ("recycle", "♻️"),
    ("100", "💯"),
    ("chart_with_upwards_trend", "📈"),
    ("chart_with_downwards_trend", "📉"),
    ("bar_chart", "📊"),
    ("calendar", "📆"),
    ("date", "📅"),
    ("clock", "🕐"),
    ("hourglass", "⌛"),
    ("stopwatch", "⏱️"),
    ("computer", "💻"),
    ("desktop_computer", "🖥️"),
    ("keyboard", "⌨️"),
    ("iphone", "📱"),
    ("floppy_disk", "💾"),
    ("cd", "💿"),
    ("file_folder", "📁"),
    ("open_file_folder", "📂"),
    ("page_facing_up", "📄"),
    ("clipboard", "📋"),
    ("pushpin", "📌"),
    ("paperclip", "📎"),
    ("art", "🎨"),
    ("lipstick", "💄"),
    ("globe_with_meridians", "🌐"),
    ("earth_americas", "🌎"),
    ("house", "🏠"),
    ("rainbow", "🌈"),
    ("sunny", "☀️"),
    ("cloud", "☁️"),
    ("snowflake", "❄️"),
    ("coffee", "☕"),
    ("beer", "🍺"),
    ("pizza", "🍕"),
    ("cake", "🍰"),
    ("gift", "🎁"),
    ("trophy", "🏆"),
    ("medal_sports", "🏅"),
    ("crown", "👑"),
    ("gem", "💎"),
    ("moneybag", "💰"),
    ("dollar", "💵"),
    ("eyes", "👀"),
    ("wave", "👋"),
    ("clap", "👏"),
    ("pray", "🙏"),
    ("raised_hands", "🙌"),
    ("muscle", "💪"),
    ("point_right", "👉"),
    ("point_left", "👈"),
    ("point_up", "☝️"),
    ("point_down", "👇"),
    ("ok_hand", "👌"),
    ("v", "✌️"),
    ("handshake", "🤝"),
    ("brain", "🧠"),
    ("robot", "🤖"),
    ("alien", "👽"),
    ("ghost", "👻"),
    ("skull", "💀"),
    ("poop", "💩"),
    ("hankey", "💩"),
    ("see_no_evil", "🙈"),
    ("cat", "🐱"),
    ("dog", "🐶"),
    ("snake", "🐍"),
    ("crab", "🦀"),
    ("whale", "🐳"),
    ("penguin", "🐧"),
    ("unicorn", "🦄"),
    ("seedling", "🌱"),
    ("evergreen_tree", "🌲"),
    ("cactus", "🌵"),
    ("rose", "🌹"),
    ("apple", "🍎"),
    ("lemon", "🍋"),
    ("checkered_flag", "🏁"),
    ("triangular_flag_on_post", "🚩"),
    ("dart", "🎯"),
    ("game_die", "🎲"),
    ("video_game", "🎮"),
    ("musical_note", "🎵"),
    ("headphones", "🎧"),
    ("camera", "📷"),
    ("movie_camera", "🎥"),
    ("tv", "📺"),
    ("speech_balloon", "💬"),
    ("thought_balloon", "💭"),
    ("email", "📧"),
    ("envelope", "✉️"),
    ("inbox_tray", "📥"),
    ("outbox_tray", "📤"),
    ("mailbox", "📫"),
    ("telephone", "☎️"),
    ("battery", "🔋"),
    ("electric_plug", "🔌"),
    ("satellite", "📡"),
    ("microscope", "🔬"),
    ("telescope", "🔭"),
    ("test_tube", "🧪"),
    ("dna", "🧬"),
    ("pill", "💊"),
    ("shield", "🛡️"),
    ("crossed_swords", "⚔️"),
    ("label", "🏷️"),
    ("loudspeaker", "📢"),
    ("mega", "📣"),
    ("new", "🆕"),
    ("free", "🆓"),
    ("up", "🆙"),
    ("cool", "🆒"),
    ("ok", "🆗"),
    ("sos", "🆘"),
    ("red_circle", "🔴"),
    ("large_blue_circle", "🔵"),
    ("green_circle", "🟢"),
    ("yellow_circle", "🟡"),
    ("white_circle", "⚪"),
    ("black_circle", "⚫"),
    ("arrow_forward", "▶️"),
    ("rewind", "⏪"),
    ("fast_forward", "⏩"),
    ("lady_beetle", "🐞"),
    ("beetle", "🐞"),
    ("fox_face", "🦊"),
    ("octocat", "🐙"),
    ("octopus", "🐙"),
    ("copyright", "©️"),
    ("registered", "®️"),
    ("tm", "™️"),
    ("hourglass_flowing_sand", "⏳"),
    ("lock_with_ink_pen", "🔏"),
    ("closed_lock_with_key", "🔐"),
    ("money_with_wings", "💸"),
    ("chart", "💹"),
    ("world_map", "🗺️"),
    ("compass", "🧭"),
    ("bricks", "🧱"),
    ("toolbox", "🧰"),
    ("magnet", "🧲"),
    ("broom", "🧹"),
    ("wastebasket", "🗑️"),
    ("card_index_dividers", "🗂️"),
    ("spiral_notepad", "🗒️"),
    ("pen", "🖊️"),
    ("straight_ruler", "📏"),
    ("triangular_ruler", "📐"),
    ("scissors", "✂️"),
    ("heavy_exclamation_mark", "❗"),
    ("grey_question", "❔"),
    ("bangbang", "‼️"),
    ("interrobang", "⁉️"),
    ("hugs", "🤗"),
    ("partying_face", "🥳"),
    ("nerd_face", "🤓"),
    ("star_struck", "🤩"),
    ("exploding_head", "🤯"),
    ("facepalm", "🤦"),
    ("shrug", "🤷"),
    ("zzz", "💤"),
    ("speech_left", "🗨️"),
];

/// GitHub's emoji shortcodes (`:rocket:` → 🚀); unknown ones stay as written.
pub fn replace_shortcodes(text: &str) -> String {
    if !text.contains(':') {
        return text.to_string();
    }
    re(r"(?i):([a-z0-9_+-]+):")
        .replace_all(text, |c: &regex::Captures| {
            let name = c[1].to_ascii_lowercase();
            EMOJI
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, e)| e.to_string())
                .unwrap_or_else(|| c[0].to_string())
        })
        .into_owned()
}

/// Pulls `[^id]: text` definitions out and numbers the `[^id]` references in order of use
/// (pulldown's footnotes need blank-line-separated definitions; copane's simpler rule is kept).
pub fn extract_footnotes(src: &str) -> (String, Vec<(usize, String)>) {
    if !src.contains("[^") {
        return (src.to_string(), vec![]);
    }
    let mut defs: Vec<(String, String)> = vec![];
    let body = re(r"(?m)^\[\^([^\]\s]+)\]:[ \t]*(.*)$").replace_all(src, |c: &regex::Captures| {
        defs.push((c[1].to_string(), c[2].trim_end_matches('\r').to_string()));
        String::new()
    });
    let mut order: Vec<String> = vec![];
    let mut out = String::with_capacity(body.len());
    let mut last = 0;
    for c in re(r"\[\^([^\]\s]+)\]").captures_iter(&body) {
        let m = c.get(0).expect("match");
        let id = &c[1];
        if body[m.end()..].starts_with(':') || !defs.iter().any(|(d, _)| d == id) {
            continue;
        }
        if !order.iter().any(|o| o == id) {
            order.push(id.to_string());
        }
        let n = order.iter().position(|o| o == id).unwrap_or(0) + 1;
        out.push_str(&body[last..m.start()]);
        out.push_str(&format!("<sup>[{n}]</sup>"));
        last = m.end();
    }
    out.push_str(&body[last..]);
    let notes = order
        .iter()
        .enumerate()
        .map(|(i, id)| {
            (
                i + 1,
                defs.iter()
                    .find(|(d, _)| d == id)
                    .map(|(_, t)| t.clone())
                    .unwrap_or_default(),
            )
        })
        .collect();
    (out, notes)
}

/// An attribute's value in a tag (`href`, `src`, `alt`, `align`).
fn attr_of(name: &str, tag: &str) -> Option<String> {
    let pat = format!(r#"(?i)\b{name}\s*=\s*("([^"]*)"|'([^']*)'|([^\s>]+))"#);
    let r = Regex::new(&pat).ok()?;
    let c = r.captures(tag)?;
    c.get(2)
        .or(c.get(3))
        .or(c.get(4))
        .map(|m| m.as_str().to_string())
}

fn is_remote(href: &str) -> bool {
    local_image_path(href, Path::new("")).is_none()
}

// ---- inline text ----

#[derive(Default)]
struct InlineBuf {
    spans: Vec<Span>,
    /// Markdown emphasis etc. (bold, italic, strike) as a stack of styles.
    md: Vec<Style>,
    links: Vec<String>,
    /// Open inline HTML tags with their style and link.
    tags: Vec<(String, Style, Option<String>)>,
    /// Inside `![alt](src)`: its src and the alt so far.
    image: Option<(String, String)>,
    /// Whether everything so far is images (and links, breaks, whitespace around them).
    only_images: bool,
    images: Vec<ImageRef>,
}

impl InlineBuf {
    fn new() -> Self {
        InlineBuf {
            only_images: true,
            ..Default::default()
        }
    }

    fn style(&self, extra: Style) -> (Style, Option<String>) {
        let mut s = extra;
        let mut link = self.links.last().cloned();
        for m in self.md.iter() {
            merge(&mut s, *m);
        }
        for (_, t, l) in &self.tags {
            merge(&mut s, *t);
            if l.is_some() {
                link = l.clone();
            }
        }
        if link.is_some() && !s.pic {
            s.underline = true;
        }
        (s, link)
    }

    fn push(&mut self, text: &str, extra: Style) {
        if text.is_empty() {
            return;
        }
        let (style, link) = self.style(extra);
        if let Some(last) = self.spans.last_mut()
            && last.style == style
            && last.link == link
        {
            last.text.push_str(text);
            return;
        }
        self.spans.push(Span {
            text: text.to_string(),
            style,
            link,
        });
    }

    fn not_images(&mut self) {
        self.only_images = false;
    }

    fn text(&mut self, t: &str) {
        if let Some((_, alt)) = &mut self.image {
            alt.push_str(t);
            return;
        }
        if !t.trim().is_empty() {
            self.not_images();
        }
        self.push(&replace_shortcodes(t), Style::default());
    }

    fn code(&mut self, t: &str) {
        if let Some((_, alt)) = &mut self.image {
            alt.push_str(t);
            return;
        }
        self.not_images();
        self.push(
            t,
            Style {
                code: true,
                ..Default::default()
            },
        );
    }

    fn line_break(&mut self, hard: bool) {
        if let Some((_, alt)) = &mut self.image {
            alt.push(' ');
            return;
        }
        self.push(if hard { "\n" } else { " " }, Style::default());
    }

    fn picture(&mut self, src: String, alt: String) {
        let link = self
            .links
            .last()
            .cloned()
            .or_else(|| self.tags.iter().rev().find_map(|(_, _, l)| l.clone()));
        if is_remote(&src) {
            self.not_images();
        } else {
            self.images.push(ImageRef {
                src: src.clone(),
                alt: alt.clone(),
                link: link.clone(),
            });
        }
        let label = format!(
            "🖼 {}",
            if alt.trim().is_empty() {
                "image"
            } else {
                alt.trim()
            }
        );
        let (style, l) = self.style(Style {
            pic: true,
            ..Default::default()
        });
        self.spans.push(Span {
            text: label,
            style,
            link: l.or(Some(src)),
        });
    }

    /// Inline HTML: known tags style the text, `<br>` breaks, `<img>` shows as "🖼 alt", the rest
    /// is dropped and its text kept.
    fn html(&mut self, raw: &str) {
        let tag_re = re(r"(?is)^<(/?)([a-z][a-z0-9-]*)([^>]*)>$");
        for part in split_tags(raw) {
            if part.is_empty() {
                continue;
            }
            if part.starts_with("<!--") {
                continue;
            }
            let Some(c) = tag_re.captures(part) else {
                let t = replace_shortcodes(&decode_entities(part));
                if !t.trim().is_empty() {
                    self.not_images();
                }
                self.push(&t, Style::default());
                continue;
            };
            let close = !c[1].is_empty();
            let name = c[2].to_ascii_lowercase();
            match name.as_str() {
                "br" => self.push("\n", Style::default()),
                "img" if !close => {
                    let src = attr_of("src", part).unwrap_or_default();
                    let alt = attr_of("alt", part).unwrap_or_default();
                    self.picture(src, alt);
                }
                _ if close => {
                    if let Some(i) = self.tags.iter().rposition(|(n, _, _)| *n == name) {
                        self.tags.remove(i);
                    }
                    if !matches!(name.as_str(), "a" | "p") {
                        self.not_images();
                    }
                }
                _ => {
                    if !matches!(name.as_str(), "a" | "p") {
                        self.not_images();
                    }
                    if part.ends_with("/>") {
                        continue;
                    }
                    let link = if name == "a" {
                        attr_of("href", part)
                    } else {
                        None
                    };
                    self.tags.push((name.clone(), tag_style(&name), link));
                }
            }
        }
    }

    fn finish(mut self) -> Inlines {
        // Trailing line breaks (from a `<br>` at the end) would add empty rows.
        while let Some(last) = self.spans.last_mut() {
            let trimmed = last.text.trim_end_matches('\n').len();
            if trimmed == 0 {
                self.spans.pop();
            } else {
                last.text.truncate(trimmed);
                break;
            }
        }
        while self
            .spans
            .first()
            .is_some_and(|s| s.text.trim().is_empty() && !s.style.code)
        {
            self.spans.remove(0);
        }
        self.spans
    }

    /// The paragraph as a block: images when it is only local images.
    fn into_block(self) -> Option<Block> {
        if self.only_images && !self.images.is_empty() {
            return Some(Block::Images(self.images));
        }
        let spans = self.finish();
        if spans.is_empty() {
            None
        } else {
            Some(Block::Paragraph(spans))
        }
    }
}

fn merge(s: &mut Style, t: Style) {
    s.bold |= t.bold;
    s.italic |= t.italic;
    s.strike |= t.strike;
    s.underline |= t.underline;
    s.code |= t.code;
    s.kbd |= t.kbd;
    s.mark |= t.mark;
    s.sup |= t.sup;
    s.sub |= t.sub;
    s.small |= t.small;
    s.pic |= t.pic;
}

fn tag_style(name: &str) -> Style {
    let mut s = Style::default();
    match name {
        "b" | "strong" => s.bold = true,
        "i" | "em" => s.italic = true,
        "u" | "ins" => s.underline = true,
        "s" | "del" | "strike" => s.strike = true,
        "code" | "tt" => s.code = true,
        "kbd" => s.kbd = true,
        "mark" => s.mark = true,
        "sup" => s.sup = true,
        "sub" => s.sub = true,
        "small" => s.small = true,
        _ => {}
    }
    s
}

/// Splits HTML into tags (and comments) and the text between them.
fn split_tags(raw: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut last = 0;
    for m in re(r"(?s)<!--.*?-->|<[^<>]+>").find_iter(raw) {
        if m.start() > last {
            out.push(&raw[last..m.start()]);
        }
        out.push(m.as_str());
        last = m.end();
    }
    if last < raw.len() {
        out.push(&raw[last..]);
    }
    out
}

/// HTML shown as inline text (no Markdown inside, as GitHub does for an HTML block).
fn html_inline(raw: &str) -> InlineBuf {
    let mut b = InlineBuf::new();
    b.html(raw);
    b
}

/// A line of Markdown as inlines (footnotes, table cells, summaries).
pub fn inline_markdown(text: &str) -> Inlines {
    let blocks = parse_blocks(text, 0);
    for b in blocks {
        match b {
            Block::Paragraph(s) | Block::Heading { text: s, .. } => return s,
            Block::Images(imgs) => {
                let mut buf = InlineBuf::new();
                for i in imgs {
                    buf.picture(i.src, i.alt);
                }
                return buf.finish();
            }
            Block::Center(inner) | Block::Details { blocks: inner, .. } => {
                if let Some(Block::Paragraph(s)) = inner.into_iter().next() {
                    return s;
                }
            }
            _ => {}
        }
    }
    html_inline(text).finish()
}

// ---- blocks ----

enum Node {
    Block(Block),
    Html(String),
}

enum Frame {
    Root(Vec<Node>),
    Quote(Option<AlertKind>, Vec<Node>),
    List {
        start: Option<u64>,
        depth: usize,
        items: Vec<Item>,
        loose: bool,
    },
    Item {
        task: Option<bool>,
        nodes: Vec<Node>,
    },
    Para(InlineBuf),
    /// A tight list item's text (no paragraph tag around it).
    Implicit(InlineBuf),
    Heading(u8, InlineBuf),
    Table {
        align: Vec<Align>,
        header: Vec<Inlines>,
        rows: Vec<Vec<Inlines>>,
        row: Vec<Inlines>,
    },
    Cell(InlineBuf),
    Code(String, String),
    Html(String),
    /// Something we don't draw but whose content is kept (definition lists, metadata...).
    Other,
}

const MAX_DEPTH: usize = 6;

fn parse_blocks(src: &str, depth: usize) -> Vec<Block> {
    let opts = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;
    let mut stack: Vec<Frame> = vec![Frame::Root(vec![])];
    for ev in Parser::new_ext(src, opts) {
        handle(&mut stack, ev, depth);
    }
    while stack.len() > 1 {
        close_top(&mut stack, depth);
    }
    match stack.pop() {
        Some(Frame::Root(nodes)) => finish(nodes, depth),
        _ => vec![],
    }
}

fn inline_target(stack: &mut Vec<Frame>) -> &mut InlineBuf {
    let ok = matches!(
        stack.last(),
        Some(Frame::Para(_) | Frame::Implicit(_) | Frame::Heading(..) | Frame::Cell(_))
    );
    if !ok {
        stack.push(Frame::Implicit(InlineBuf::new()));
    }
    match stack.last_mut() {
        Some(Frame::Para(b) | Frame::Implicit(b) | Frame::Heading(_, b) | Frame::Cell(b)) => b,
        _ => unreachable!("an inline frame was just pushed"),
    }
}

fn close_implicit(stack: &mut Vec<Frame>, depth: usize) {
    if matches!(stack.last(), Some(Frame::Implicit(_))) {
        close_top(stack, depth);
    }
}

fn is_inline_end(t: &TagEnd) -> bool {
    matches!(
        t,
        TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image
            | TagEnd::Superscript
            | TagEnd::Subscript
    )
}

fn handle(stack: &mut Vec<Frame>, ev: Event, depth: usize) {
    // Code blocks and HTML blocks take their text as it is.
    match (stack.last_mut(), &ev) {
        (Some(Frame::Code(_, text)), Event::Text(t)) => {
            text.push_str(t);
            return;
        }
        (Some(Frame::Html(raw)), Event::Html(t) | Event::Text(t)) => {
            raw.push_str(t);
            return;
        }
        _ => {}
    }
    match ev {
        Event::Start(tag) => start(stack, tag, depth),
        Event::End(end) => {
            if is_inline_end(&end) {
                end_inline(stack, end);
            } else if matches!(end, TagEnd::TableHead | TagEnd::TableRow) {
                close_implicit(stack, depth);
                if let Some(Frame::Table {
                    header, rows, row, ..
                }) = stack.last_mut()
                {
                    let cells = std::mem::take(row);
                    if matches!(end, TagEnd::TableHead) {
                        *header = cells
                    } else {
                        rows.push(cells)
                    }
                }
            } else {
                close_implicit(stack, depth);
                close_top(stack, depth);
            }
        }
        Event::Text(t) => inline_target(stack).text(&t),
        Event::Code(t) => inline_target(stack).code(&t),
        Event::InlineMath(t) | Event::DisplayMath(t) => inline_target(stack).code(&t),
        Event::InlineHtml(t) => inline_target(stack).html(&t),
        Event::Html(t) => {
            // An HTML block's lines arrive inside HtmlBlock; this is a stray one.
            close_implicit(stack, depth);
            push_node(stack, Node::Html(t.to_string()));
        }
        Event::SoftBreak => inline_target(stack).line_break(false),
        Event::HardBreak => inline_target(stack).line_break(true),
        Event::Rule => {
            close_implicit(stack, depth);
            push_node(stack, Node::Block(Block::Rule));
        }
        Event::TaskListMarker(checked) => {
            if let Some(Frame::Item { task, .. }) = stack
                .iter_mut()
                .rev()
                .find(|f| matches!(f, Frame::Item { .. }))
            {
                *task = Some(checked);
            }
        }
        Event::FootnoteReference(t) => inline_target(stack).text(&format!("[^{t}]")),
    }
}

fn start(stack: &mut Vec<Frame>, tag: Tag, depth: usize) {
    let inline = matches!(
        tag,
        Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Link { .. }
            | Tag::Image { .. }
            | Tag::Superscript
            | Tag::Subscript
    );
    if inline {
        let b = inline_target(stack);
        match tag {
            Tag::Emphasis => b.md.push(Style {
                italic: true,
                ..Default::default()
            }),
            Tag::Strong => b.md.push(Style {
                bold: true,
                ..Default::default()
            }),
            Tag::Strikethrough => b.md.push(Style {
                strike: true,
                ..Default::default()
            }),
            Tag::Superscript => b.md.push(Style {
                sup: true,
                ..Default::default()
            }),
            Tag::Subscript => b.md.push(Style {
                sub: true,
                ..Default::default()
            }),
            Tag::Link { dest_url, .. } => b.links.push(dest_url.to_string()),
            Tag::Image { dest_url, .. } => b.image = Some((dest_url.to_string(), String::new())),
            _ => {}
        }
        return;
    }
    close_implicit(stack, depth);
    let frame = match tag {
        Tag::Paragraph => {
            let in_item = matches!(stack.last(), Some(Frame::Item { .. }));
            if in_item && let Some(Frame::List { loose, .. }) = stack.iter_mut().rev().nth(1) {
                *loose = true;
            }
            Frame::Para(InlineBuf::new())
        }
        Tag::Heading { level, .. } => Frame::Heading(level as u8, InlineBuf::new()),
        Tag::BlockQuote(kind) => Frame::Quote(
            kind.map(|k| match k {
                BlockQuoteKind::Note => AlertKind::Note,
                BlockQuoteKind::Tip => AlertKind::Tip,
                BlockQuoteKind::Important => AlertKind::Important,
                BlockQuoteKind::Warning => AlertKind::Warning,
                BlockQuoteKind::Caution => AlertKind::Caution,
            }),
            vec![],
        ),
        Tag::CodeBlock(kind) => {
            let lang = match kind {
                CodeBlockKind::Fenced(info) => {
                    info.split_whitespace().next().unwrap_or("").to_string()
                }
                CodeBlockKind::Indented => String::new(),
            };
            Frame::Code(lang, String::new())
        }
        Tag::HtmlBlock => Frame::Html(String::new()),
        Tag::List(start) => {
            // Bullets change with nesting; a quote starts over.
            let mut d = 0;
            for f in stack.iter().rev() {
                match f {
                    Frame::List { .. } => d += 1,
                    Frame::Quote(..) => break,
                    _ => {}
                }
            }
            Frame::List {
                start,
                depth: d,
                items: vec![],
                loose: false,
            }
        }
        Tag::Item => Frame::Item {
            task: None,
            nodes: vec![],
        },
        Tag::Table(al) => Frame::Table {
            align: al
                .iter()
                .map(|a| match a {
                    Alignment::Center => Align::Center,
                    Alignment::Right => Align::Right,
                    _ => Align::Left,
                })
                .collect(),
            header: vec![],
            rows: vec![],
            row: vec![],
        },
        Tag::TableHead | Tag::TableRow => return,
        Tag::TableCell => Frame::Cell(InlineBuf::new()),
        _ => Frame::Other,
    };
    stack.push(frame);
}

fn end_inline(stack: &mut [Frame], end: TagEnd) {
    let Some(Frame::Para(b) | Frame::Implicit(b) | Frame::Heading(_, b) | Frame::Cell(b)) =
        stack.last_mut()
    else {
        return;
    };
    match end {
        TagEnd::Link => {
            b.links.pop();
        }
        TagEnd::Image => {
            if let Some((src, alt)) = b.image.take() {
                b.picture(src, alt);
            }
        }
        _ => {
            b.md.pop();
        }
    }
}

fn push_node(stack: &mut [Frame], node: Node) {
    for f in stack.iter_mut().rev() {
        match f {
            Frame::Root(nodes) | Frame::Quote(_, nodes) | Frame::Item { nodes, .. } => {
                nodes.push(node);
                return;
            }
            _ => {}
        }
    }
}

fn close_top(stack: &mut Vec<Frame>, depth: usize) {
    let Some(top) = stack.pop() else { return };
    match top {
        Frame::Root(nodes) => stack.push(Frame::Root(nodes)), // never closed early
        Frame::Para(b) | Frame::Implicit(b) => {
            if let Some(block) = b.into_block() {
                push_node(stack, Node::Block(block));
            }
        }
        Frame::Heading(level, b) => push_node(
            stack,
            Node::Block(Block::Heading {
                level,
                text: b.finish(),
            }),
        ),
        Frame::Quote(alert, nodes) => push_node(
            stack,
            Node::Block(Block::Quote {
                alert,
                blocks: finish(nodes, depth),
            }),
        ),
        Frame::Code(lang, mut text) => {
            if text.ends_with('\n') {
                text.pop();
            }
            push_node(stack, Node::Block(Block::Code { lang, text }));
        }
        Frame::Html(raw) => push_node(stack, Node::Html(raw)),
        Frame::Item { task, nodes } => {
            let blocks = finish(nodes, depth);
            if let Some(Frame::List { items, .. }) = stack.last_mut() {
                let marker = match task {
                    Some(c) => Marker::Task(c),
                    None => Marker::Bullet(0),
                };
                items.push(Item { marker, blocks });
            }
        }
        Frame::List {
            start,
            depth: d,
            mut items,
            loose,
        } => {
            for (i, item) in items.iter_mut().enumerate() {
                if !matches!(item.marker, Marker::Task(_)) {
                    item.marker = match start {
                        Some(s) => Marker::Number(s.saturating_add(i as u64)),
                        None => Marker::Bullet(d),
                    };
                }
            }
            push_node(stack, Node::Block(Block::List { items, loose }));
        }
        Frame::Cell(b) => {
            let spans = b.finish();
            if let Some(Frame::Table { row, .. }) = stack.last_mut() {
                row.push(spans);
            }
        }
        Frame::Table {
            align,
            header,
            rows,
            ..
        } => push_node(
            stack,
            Node::Block(Block::Table {
                align,
                header,
                rows,
            }),
        ),
        Frame::Other => {}
    }
}

fn center_open(raw: &str) -> bool {
    let t = raw.trim();
    re(r#"(?i)^<(div|p|center|h[1-6])\b[^>]*align\s*=\s*["']?center[^>]*>$"#).is_match(t)
        || re(r"(?i)^<center>$").is_match(t)
}

fn block_close(raw: &str) -> bool {
    re(r"(?i)^</(div|p|center|h[1-6])>$").is_match(raw.trim())
}

/// A run of nodes as blocks: HTML centring wrappers centre the blocks between their tags.
fn finish(nodes: Vec<Node>, depth: usize) -> Vec<Block> {
    let mut groups: Vec<(bool, Vec<Block>)> = vec![(false, vec![])];
    let mut centred = 0usize;
    for node in nodes {
        match node {
            Node::Html(raw) if center_open(&raw) => {
                centred += 1;
                groups.push((true, vec![]));
            }
            Node::Html(raw) if block_close(&raw) && centred > 0 => {
                centred -= 1;
                groups.push((centred > 0, vec![]));
            }
            Node::Html(raw) => {
                let blocks = html_block(&raw, depth);
                if let Some(g) = groups.last_mut() {
                    g.1.extend(blocks);
                }
            }
            Node::Block(b) => {
                if let Some(g) = groups.last_mut() {
                    g.1.push(b);
                }
            }
        }
    }
    let mut out = vec![];
    for (center, blocks) in groups {
        if blocks.is_empty() {
            continue;
        }
        if center {
            out.push(Block::Center(blocks));
        } else {
            out.extend(blocks);
        }
    }
    out
}

/// A simple HTML table (rows of `<th>`/`<td>`) as a Markdown table. The first row is the header;
/// `align=` and `text-align` set the columns.
pub fn html_table(html: &str) -> Option<Block> {
    let rows: Vec<Vec<(String, Option<Align>)>> = re(r"(?is)<tr\b[^>]*>(.*?)</tr>")
        .captures_iter(html)
        .map(|r| {
            re(r"(?is)<(th|td)\b([^>]*)>(.*?)</(?:th|td)>")
                .captures_iter(&r[1])
                .map(|c| {
                    let attrs = &c[2];
                    let align = attr_of("align", &format!("<x{attrs}>"))
                        .or_else(|| {
                            re(r"(?i)text-align\s*:\s*(left|center|right)")
                                .captures(attrs)
                                .map(|m| m[1].to_string())
                        })
                        .and_then(|a| match a.to_ascii_lowercase().as_str() {
                            "left" => Some(Align::Left),
                            "center" => Some(Align::Center),
                            "right" => Some(Align::Right),
                            _ => None,
                        });
                    let text = re(r"\s+").replace_all(&c[3], " ").trim().to_string();
                    (text, align)
                })
                .collect()
        })
        .collect();
    let width = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if rows.is_empty() || width == 0 {
        return None;
    }
    let cell =
        |c: Option<&(String, Option<Align>)>| c.map(|c| inline_markdown(&c.0)).unwrap_or_default();
    let align = (0..width)
        .map(|i| {
            rows.iter()
                .find_map(|r| r.get(i).and_then(|c| c.1))
                .unwrap_or(Align::Left)
        })
        .collect();
    let header = (0..width).map(|i| cell(rows[0].get(i))).collect();
    let body = rows[1..]
        .iter()
        .map(|r| (0..width).map(|i| cell(r.get(i))).collect())
        .collect();
    Some(Block::Table {
        align,
        header,
        rows: body,
    })
}

/// An HTML block: centring wrappers, `<details>`, images and line breaks; other tags dropped.
fn html_block(raw: &str, depth: usize) -> Vec<Block> {
    let text = re(r"(?s)<!--.*?-->").replace_all(raw, "");
    let text = text.trim();
    if text.is_empty() {
        return vec![];
    }
    let centred =
        re(r#"(?i)^<(div|p|center|h[1-6])\b[^>]*(align\s*=\s*["']?center)[^>]*>|^<center>"#)
            .is_match(text);
    let wrap = |blocks: Vec<Block>| {
        if centred && !blocks.is_empty() {
            vec![Block::Center(blocks)]
        } else {
            blocks
        }
    };
    if re(r"(?i)<table\b").is_match(text)
        && let Some(t) = html_table(text)
    {
        return wrap(vec![t]);
    }
    let inline = html_inline(text);
    if inline.only_images && !inline.images.is_empty() {
        return wrap(vec![Block::Images(inline.images)]);
    }
    let summary_re = re(r"(?is)<summary>(.*?)</summary>");
    let summary = summary_re
        .captures(text)
        .map(|c| (c[0].to_string(), c[1].trim().to_string()));
    let rest = match &summary {
        Some((whole, _)) => text.replacen(whole.as_str(), "", 1),
        None => text.to_string(),
    };
    let inner = re(r"(?i)</?(details|div|p|center|picture|source)\b[^>]*>").replace_all(&rest, "");
    let inner = inner.trim();
    let blocks = if inner.is_empty() {
        vec![]
    } else if depth >= MAX_DEPTH {
        let spans = html_inline(inner).finish();
        if spans.is_empty() {
            vec![]
        } else {
            vec![Block::Paragraph(spans)]
        }
    } else {
        // HTML that parses back into the same HTML block (an `<img>` that isn't local, say) would
        // come back here forever: show it inline instead.
        let opts = Options::ENABLE_TABLES | Options::ENABLE_GFM;
        let loops = Parser::new_ext(inner, opts).all(|e| match e {
            Event::Start(Tag::HtmlBlock) | Event::End(TagEnd::HtmlBlock) => true,
            Event::Html(h) => h.trim().is_empty() || inner.contains(h.trim()),
            _ => false,
        });
        if loops {
            let spans = html_inline(inner).finish();
            if spans.is_empty() {
                vec![]
            } else {
                vec![Block::Paragraph(spans)]
            }
        } else {
            parse_blocks(inner, depth + 1)
        }
    };
    match summary {
        Some((_, s)) => {
            let mut spans = html_inline(&format!("▸ {s}")).finish();
            for sp in &mut spans {
                sp.style.bold = true;
            }
            wrap(vec![Block::Details {
                summary: spans,
                blocks,
            }])
        }
        None => wrap(blocks),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(b: &Block) -> String {
        match b {
            Block::Paragraph(s) | Block::Heading { text: s, .. } => plain_text(s),
            _ => String::new(),
        }
    }

    #[test]
    fn headings_and_inline_styles() {
        let d = parse(
            "# Title\n\n## Sub\n\nSome *it* **bold** ~~gone~~ `code` [link](https://x.y).\nNext line.",
        );
        assert_eq!(
            d.blocks[0],
            Block::Heading {
                level: 1,
                text: vec![Span {
                    text: "Title".into(),
                    style: Style::default(),
                    link: None
                }]
            }
        );
        assert!(matches!(d.blocks[1], Block::Heading { level: 2, .. }));
        let Block::Paragraph(p) = &d.blocks[2] else {
            panic!("paragraph")
        };
        assert_eq!(plain_text(p), "Some it bold gone code link. Next line.");
        let find = |t: &str| {
            p.iter()
                .find(|s| s.text == t)
                .unwrap_or_else(|| panic!("{t}"))
        };
        assert!(find("it").style.italic);
        assert!(find("bold").style.bold);
        assert!(find("gone").style.strike);
        assert!(find("code").style.code);
        assert_eq!(find("link").link.as_deref(), Some("https://x.y"));
        assert!(find("link").style.underline);
    }

    #[test]
    fn lists_nesting_numbers_and_tasks() {
        let d = parse("- a\n  - b\n    - c\n- [ ] open\n- [x] done\n\n3. three\n4. four\n");
        let Block::List { items, loose } = &d.blocks[0] else {
            panic!("list")
        };
        assert!(!loose);
        assert_eq!(items[0].marker, Marker::Bullet(0));
        assert_eq!(text_of(&items[0].blocks[0]), "a");
        let Block::List { items: inner, .. } = &items[0].blocks[1] else {
            panic!("nested")
        };
        assert_eq!(inner[0].marker.text(), "◦");
        let Block::List { items: inner2, .. } = &inner[0].blocks[1] else {
            panic!("nested 2")
        };
        assert_eq!(inner2[0].marker.text(), "▪");
        assert_eq!(items[1].marker, Marker::Task(false));
        assert_eq!(text_of(&items[1].blocks[0]), "open");
        assert_eq!(items[2].marker, Marker::Task(true));
        let Block::List { items: nums, .. } = &d.blocks[1] else {
            panic!("ordered")
        };
        assert_eq!(nums[0].marker.text(), "3.");
        assert_eq!(nums[1].marker.text(), "4.");
    }

    #[test]
    fn loose_list() {
        let d = parse("- a\n\n- b\n");
        assert!(matches!(&d.blocks[0], Block::List { loose: true, .. }));
    }

    #[test]
    fn alerts_and_quotes() {
        let d = parse("> [!WARNING]\n> Careful.\n\n> plain quote\n");
        let Block::Quote { alert, blocks } = &d.blocks[0] else {
            panic!("quote")
        };
        assert_eq!(*alert, Some(AlertKind::Warning));
        assert_eq!(text_of(&blocks[0]), "Careful.");
        let Block::Quote { alert, blocks } = &d.blocks[1] else {
            panic!("quote")
        };
        assert_eq!(*alert, None);
        assert_eq!(text_of(&blocks[0]), "plain quote");
        assert_eq!(AlertKind::Warning.icon(), "⚠");
    }

    #[test]
    fn tables_align() {
        let d =
            parse("| L | C | R |\n| :-- | :-: | --: |\n| a | b | c |\n| long text | mid | 1 |\n");
        let Block::Table {
            align,
            header,
            rows,
        } = &d.blocks[0]
        else {
            panic!("table")
        };
        assert_eq!(align, &[Align::Left, Align::Center, Align::Right]);
        assert_eq!(
            header.iter().map(|c| plain_text(c)).collect::<Vec<_>>(),
            ["L", "C", "R"]
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(plain_text(&rows[1][0]), "long text");
    }

    #[test]
    fn html_tables() {
        let d = parse(
            "<table>\n<tr><th>Name</th><th align=\"right\">Price</th></tr>\n<tr><td><b>Cable</b></td><td style=\"text-align: right\">9</td></tr>\n<tr><td>Keyboard</td><td>49</td></tr>\n</table>\n",
        );
        let Block::Table {
            align,
            header,
            rows,
        } = &d.blocks[0]
        else {
            panic!("table: {:?}", d.blocks)
        };
        assert_eq!(align, &[Align::Left, Align::Right]);
        assert_eq!(plain_text(&header[1]), "Price");
        assert_eq!(plain_text(&rows[0][0]), "Cable");
        assert!(rows[0][0][0].style.bold);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn footnotes() {
        let (src, notes) = extract_footnotes("b[^b] a[^a] b[^b] x[^none]\n\n[^a]: A\n[^b]: B\n");
        assert_eq!(notes, vec![(1, "B".to_string()), (2, "A".to_string())]);
        assert!(src.contains("b<sup>[1]</sup> a<sup>[2]</sup> b<sup>[1]</sup> x[^none]"));
        let d = parse("See[^n].\n\n[^n]: The note.\n");
        assert_eq!(text_of(&d.blocks[0]), "See[1].");
        let Block::Paragraph(p) = &d.blocks[0] else {
            panic!()
        };
        assert!(p.iter().any(|s| s.text == "[1]" && s.style.sup));
        assert_eq!(d.notes.len(), 1);
        assert_eq!(plain_text(&d.notes[0].text), "The note.");
    }

    #[test]
    fn emoji_shortcodes_except_in_code() {
        let d = parse(
            ":rocket: Ship it :white_check_mark: :not_a_real_code: `:rocket:`\n\n```\n:tada:\n```\n",
        );
        assert_eq!(
            text_of(&d.blocks[0]),
            "🚀 Ship it ✅ :not_a_real_code: :rocket:"
        );
        assert_eq!(
            d.blocks[1],
            Block::Code {
                lang: String::new(),
                text: ":tada:".into()
            }
        );
    }

    #[test]
    fn entities() {
        assert_eq!(
            decode_entities("&copy; &amp; &lt;b&gt; &#65; &#x42; &unknown;"),
            "© & <b> A B &unknown;"
        );
    }

    #[test]
    fn readme_html_subset() {
        let d = parse(
            "<div align=\"center\">\n\n# Name\n\n</div>\n\nA <b>bold</b> word<br>next <!-- hidden -->\n\n<details><summary>More</summary>Inside</details>\n",
        );
        let Block::Center(c) = &d.blocks[0] else {
            panic!("center: {:?}", d.blocks)
        };
        assert_eq!(text_of(&c[0]), "Name");
        let Block::Paragraph(p) = &d.blocks[1] else {
            panic!()
        };
        assert_eq!(plain_text(p), "A bold word\nnext ");
        assert!(p.iter().any(|s| s.text == "bold" && s.style.bold));
        let Block::Details { summary, blocks } = &d.blocks[2] else {
            panic!("details: {:?}", d.blocks)
        };
        assert_eq!(plain_text(summary), "▸ More");
        assert_eq!(text_of(&blocks[0]), "Inside");
    }

    #[test]
    fn non_local_html_images_show_as_text() {
        let d = parse(
            "<p align=\"center\"><img src=\"https://example.com/logo.png\" alt=\"logo\"></p>\n\n<div>\n<img src=\"https://example.com/badge.svg\">\n</div>\n\n<details><summary>More</summary>\n\nhidden **text**\n\n<br>\n\n</details>\n\nend",
        );
        let all = format!("{:?}", d.blocks);
        for s in ["🖼 logo", "🖼 image", "▸ More", "hidden", "end"] {
            assert!(all.contains(s), "{s} in {all}");
        }
    }

    #[test]
    fn local_images_paragraph() {
        let d = parse(
            "![chart](img/a%20b.png) [![x](b.gif)](https://x.y)\n\n![remote](https://x.y/a.png)\n\n<img src=\"c.png\" alt=\"c\">",
        );
        let Block::Images(imgs) = &d.blocks[0] else {
            panic!("images: {:?}", d.blocks)
        };
        assert_eq!(imgs.len(), 2);
        assert_eq!(imgs[1].link.as_deref(), Some("https://x.y"));
        assert_eq!(
            local_image_path(&imgs[0].src, Path::new("/r")),
            Some(PathBuf::from("/r/img/a b.png"))
        );
        assert!(matches!(&d.blocks[1], Block::Paragraph(p) if plain_text(p) == "🖼 remote"));
        assert!(matches!(&d.blocks[2], Block::Images(i) if i[0].src == "c.png"));
        assert_eq!(
            local_image_path("50%.png", Path::new("/r")),
            Some(PathBuf::from("/r/50%.png"))
        );
        assert_eq!(
            local_image_path("data:image/png;base64,xx", Path::new("/r")),
            None
        );
        assert_eq!(local_image_path("//cdn/x.png", Path::new("/r")), None);
    }

    #[test]
    fn code_blocks_rules_and_odd_input() {
        let d = parse("```ts\nconst a = 1\n```\n\n---\n");
        assert_eq!(
            d.blocks[0],
            Block::Code {
                lang: "ts".into(),
                text: "const a = 1".into()
            }
        );
        assert_eq!(d.blocks[1], Block::Rule);
        // Never panics on odd input.
        for s in [
            "",
            "<",
            "<img",
            "[^",
            "[^x]:",
            "|a|\n|-|",
            "> [!NOTE]",
            "<details>",
            "<div align=center>\n\n</p>",
            "- [ ]",
        ] {
            let _ = parse(s);
        }
    }
}
