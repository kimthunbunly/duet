//! Image tabs (copane's `preview/ImageView.tsx`): the picture fitted to the pane, never enlarged
//! past its own size, under a caption line ("PNG · 1200×800 · 245.3 KB"). Animated GIFs (and
//! WebPs) play at their own frame delays; Space pauses and resumes. [`Picture`] is shared with
//! the Markdown preview for inline images.
// Wired into the app by a later change.

use crate::style::c;
use duet_core::theme::ui;
use egui::{Color32, ColorImage, Key, Modifiers, Rect, TextureHandle, TextureOptions, pos2, vec2};
use image::{AnimationDecoder, ImageFormat, RgbaImage};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Bigger pictures are scaled down before upload (GPU texture limits).
const MAX_SIDE: u32 = 4096;
/// Animations stop decoding frames past this many bytes of pixels.
const MAX_ANIMATION_BYTES: usize = 384 * 1024 * 1024;

/// What the caption says about an image file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageMeta {
    /// "png", "jpeg", "gif"...
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    pub frames: usize,
}

pub fn format_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

/// "PNG · 1200×800 · 245.3 KB", plus the frame count for an animation.
pub fn describe_image(meta: &ImageMeta) -> String {
    let frames = if meta.frames > 1 {
        format!(" · {} frames", meta.frames)
    } else {
        String::new()
    };
    format!(
        "{} · {}×{} · {}{frames}",
        meta.format.to_uppercase(),
        meta.width,
        meta.height,
        format_bytes(meta.bytes)
    )
}

/// An image's frame delay: browsers show 0 and 10 ms as 100 ms, so do we (and copane).
fn frame_delay(ms: f64) -> f64 {
    if ms <= 10.0 { 0.1 } else { ms / 1000.0 }
}

fn format_name(f: ImageFormat) -> String {
    match f {
        ImageFormat::Jpeg => "jpeg".into(),
        ImageFormat::WebP => "webp".into(),
        other => other
            .extensions_str()
            .first()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{other:?}").to_lowercase()),
    }
}

fn shrink(img: RgbaImage) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w <= MAX_SIDE && h <= MAX_SIDE {
        return img;
    }
    let scale = MAX_SIDE as f64 / w.max(h) as f64;
    let (nw, nh) = (
        ((w as f64 * scale) as u32).max(1),
        ((h as f64 * scale) as u32).max(1),
    );
    image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
}

/// A decoded picture: its frames, uploaded to the GPU the first time it is drawn.
pub struct Picture {
    pub meta: ImageMeta,
    name: String,
    /// Decoded frames waiting for upload (emptied once uploaded).
    pending: Vec<RgbaImage>,
    textures: Vec<TextureHandle>,
    /// Seconds each frame shows.
    delays: Vec<f64>,
    current: usize,
    /// When (egui time) the next frame is due; None until playing starts.
    next_at: Option<f64>,
}

impl Picture {
    /// Read and decode an image file. Errors are messages for the view.
    pub fn load(fs: &dyn duet_core::pfs::ProjectFs, path: &Path) -> Result<Self, String> {
        let bytes = fs.read(path).map_err(|e| e.to_string())?;
        Self::decode(&bytes, &path.display().to_string())
    }

    pub fn decode(bytes: &[u8], name: &str) -> Result<Self, String> {
        let format = image::guess_format(bytes)
            .map_err(|_| "not an image this viewer can read".to_string())?;
        let mut frames: Vec<(RgbaImage, f64)> = vec![];
        let animated = |frames_iter: image::Frames<'_>,
                        out: &mut Vec<(RgbaImage, f64)>|
         -> Result<(), String> {
            let mut total = 0usize;
            for f in frames_iter {
                let f = f.map_err(|e| e.to_string())?;
                let (n, d) = f.delay().numer_denom_ms();
                let ms = if d == 0 { 0.0 } else { n as f64 / d as f64 };
                let buf = shrink(f.into_buffer());
                total += buf.as_raw().len();
                out.push((buf, frame_delay(ms)));
                if total > MAX_ANIMATION_BYTES {
                    break;
                }
            }
            Ok(())
        };
        let (width, height);
        match format {
            ImageFormat::Gif => {
                let dec = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
                    .map_err(|e| e.to_string())?;
                (width, height) = image::ImageDecoder::dimensions(&dec);
                animated(dec.into_frames(), &mut frames)?;
            }
            ImageFormat::WebP => {
                let dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
                    .map_err(|e| e.to_string())?;
                (width, height) = image::ImageDecoder::dimensions(&dec);
                if dec.has_animation() {
                    animated(dec.into_frames(), &mut frames)?;
                } else {
                    let img = image::load_from_memory_with_format(bytes, format)
                        .map_err(|e| e.to_string())?;
                    frames.push((shrink(img.to_rgba8()), 0.1));
                }
            }
            _ => {
                let img = image::load_from_memory_with_format(bytes, format)
                    .map_err(|e| e.to_string())?;
                (width, height) = (img.width(), img.height());
                frames.push((shrink(img.to_rgba8()), 0.1));
            }
        }
        if frames.is_empty() {
            return Err("the image has no frames".into());
        }
        let meta = ImageMeta {
            format: format_name(format),
            width,
            height,
            bytes: bytes.len() as u64,
            frames: frames.len(),
        };
        let (pending, delays) = frames.into_iter().unzip();
        Ok(Picture {
            meta,
            name: name.to_string(),
            pending,
            textures: vec![],
            delays,
            current: 0,
            next_at: None,
        })
    }

    pub fn animated(&self) -> bool {
        self.delays.len() > 1
    }

    /// Display size in points: one image pixel per point.
    pub fn size(&self) -> egui::Vec2 {
        vec2(
            self.meta.width.max(1) as f32,
            self.meta.height.max(1) as f32,
        )
    }

    fn upload(&mut self, ctx: &egui::Context) {
        if !self.textures.is_empty() || self.pending.is_empty() {
            return;
        }
        for (i, f) in self.pending.drain(..).enumerate() {
            let size = [f.width() as usize, f.height() as usize];
            let img = ColorImage::from_rgba_unmultiplied(size, f.as_raw());
            self.textures.push(ctx.load_texture(
                format!("{}#{i}", self.name),
                img,
                TextureOptions::LINEAR,
            ));
        }
    }

    /// The frame to draw now. Playing advances by the frames' delays and asks for a repaint when
    /// the next one is due; paused keeps the frame it is on.
    pub fn texture(&mut self, ctx: &egui::Context, playing: bool) -> Option<egui::TextureId> {
        self.upload(ctx);
        if self.animated() {
            if playing {
                let now = ctx.input(|i| i.time);
                let mut next = self.next_at.unwrap_or(now + self.delays[self.current]);
                // Far behind (the view was hidden): start from now instead of racing through.
                if now - next > 1.0 {
                    next = now;
                }
                while now >= next {
                    self.current = (self.current + 1) % self.textures.len().max(1);
                    next += self.delays.get(self.current).copied().unwrap_or(0.1);
                }
                self.next_at = Some(next);
                ctx.request_repaint_after(Duration::from_secs_f64((next - now).max(0.005)));
            } else {
                self.next_at = None;
            }
        }
        self.textures.get(self.current).map(|t| t.id())
    }

    /// Draw the current frame into `rect`.
    pub fn paint(&mut self, ui: &egui::Ui, rect: Rect, playing: bool) {
        if let Some(id) = self.texture(ui.ctx(), playing) {
            ui.painter().image(
                id,
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    }
}

/// A size `w`×`h` shrunk to fit `avail`, never enlarged, keeping the aspect ratio.
pub fn fit(size: egui::Vec2, avail: egui::Vec2) -> egui::Vec2 {
    let scale = (avail.x / size.x).min(avail.y / size.y).clamp(0.0, 1.0);
    vec2((size.x * scale).max(1.0), (size.y * scale).max(1.0))
}

/// An image tab.
pub struct ImageView {
    fs: duet_core::pfs::Fs,
    path: PathBuf,
    pic: Option<Picture>,
    /// Why the picture can't be shown (deleted, unreadable).
    error: Option<String>,
    paused: bool,
}

impl ImageView {
    pub fn open(fs: duet_core::pfs::Fs, path: &Path) -> Result<Self, String> {
        let pic = Picture::load(fs.as_ref(), path)?;
        Ok(ImageView {
            fs,
            path: path.to_path_buf(),
            pic: Some(pic),
            error: None,
            paused: false,
        })
    }

    /// Read the file again (it changed on disk). A failure keeps the tab with a message.
    pub fn reload(&mut self) {
        if !self.fs.exists(&self.path) {
            self.pic = None;
            self.error = Some("The file was deleted".into());
            return;
        }
        match Picture::load(self.fs.as_ref(), &self.path) {
            Ok(p) => {
                self.pic = Some(p);
                self.error = None;
            }
            Err(e) => {
                self.pic = None;
                self.error = Some(format!("Can't read this image: {e}"));
            }
        }
    }

    pub fn meta(&self) -> Option<&ImageMeta> {
        self.pic.as_ref().map(|p| &p.meta)
    }

    /// For the status bar: "PNG 1200×800".
    pub fn info(&self) -> String {
        match self.meta() {
            Some(m) => format!("{} {}×{}", m.format.to_uppercase(), m.width, m.height),
            None => String::new(),
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, focused: bool) {
        let rect = ui.available_rect_before_wrap();
        ui.painter().rect_filled(rect, 0.0, c(ui::BG));
        let animated = self.pic.as_ref().is_some_and(|p| p.animated());
        if focused && animated && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
            self.paused = !self.paused;
        }

        // Caption.
        let font = egui::FontId::monospace(12.0);
        let cap_h = 24.0;
        let caption = match self.meta() {
            Some(m) => describe_image(m),
            None => self
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        };
        let painter = ui.painter_at(rect);
        let cap_y = rect.top() + cap_h / 2.0;
        let r = painter.text(
            pos2(rect.left() + 10.0, cap_y),
            egui::Align2::LEFT_CENTER,
            caption,
            font.clone(),
            c(ui::DIM),
        );
        if animated {
            let state = if self.paused {
                "⏸ paused · Space plays"
            } else {
                "▶ playing · Space pauses"
            };
            painter.text(
                pos2(r.right() + 18.0, cap_y),
                egui::Align2::LEFT_CENTER,
                state,
                font,
                c(ui::ACCENT),
            );
        }

        let body = Rect::from_min_max(pos2(rect.left(), rect.top() + cap_h), rect.max).shrink(12.0);
        if let Some(pic) = &mut self.pic
            && self.error.is_none()
        {
            let size = fit(pic.size(), body.size().max(vec2(1.0, 1.0)));
            let at = Rect::from_center_size(body.center(), size);
            pic.paint(ui, at, !self.paused);
        } else {
            let msg = self
                .error
                .clone()
                .unwrap_or_else(|| "Can't read this image".into());
            painter.text(
                body.center(),
                egui::Align2::CENTER_CENTER,
                msg,
                egui::FontId::proportional(14.0),
                c(ui::WARN),
            );
        }
        ui.allocate_rect(rect, egui::Sense::click());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_formatting() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(251_187), "245.3 KB");
        assert_eq!(format_bytes(3 * 1024 * 1024), "3.0 MB");
        let m = ImageMeta {
            format: "png".into(),
            width: 1200,
            height: 800,
            bytes: 251_187,
            frames: 1,
        };
        assert_eq!(describe_image(&m), "PNG · 1200×800 · 245.3 KB");
        let g = ImageMeta {
            format: "gif".into(),
            width: 10,
            height: 10,
            bytes: 100,
            frames: 12,
        };
        assert_eq!(describe_image(&g), "GIF · 10×10 · 100 B · 12 frames");
    }

    #[test]
    fn fits_without_enlarging() {
        assert_eq!(fit(vec2(64.0, 32.0), vec2(800.0, 600.0)), vec2(64.0, 32.0));
        assert_eq!(
            fit(vec2(1600.0, 800.0), vec2(800.0, 600.0)),
            vec2(800.0, 400.0)
        );
        assert_eq!(
            fit(vec2(400.0, 1200.0), vec2(800.0, 600.0)),
            vec2(200.0, 600.0)
        );
    }

    #[test]
    fn delays_like_browsers() {
        assert_eq!(frame_delay(0.0), 0.1);
        assert_eq!(frame_delay(10.0), 0.1);
        assert_eq!(frame_delay(50.0), 0.05);
    }

    fn encode(format: ImageFormat, img: &RgbaImage) -> Vec<u8> {
        let mut out = Cursor::new(vec![]);
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut out, format)
            .expect("encode");
        out.into_inner()
    }

    #[test]
    fn decodes_png_and_animated_gif() {
        let png = encode(ImageFormat::Png, &RgbaImage::new(64, 32));
        let p = Picture::decode(&png, "x").expect("png");
        assert_eq!(
            (
                p.meta.format.as_str(),
                p.meta.width,
                p.meta.height,
                p.meta.frames
            ),
            ("png", 64, 32, 1)
        );
        assert!(!p.animated());

        let mut gif = vec![];
        {
            let mut enc = image::codecs::gif::GifEncoder::new(&mut gif);
            let frames = (0..3u8).map(|i| {
                image::Frame::from_parts(
                    RgbaImage::from_pixel(4, 4, image::Rgba([i * 80, 0, 0, 255])),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(50, 1),
                )
            });
            enc.encode_frames(frames).expect("gif");
        }
        let g = Picture::decode(&gif, "g").expect("gif");
        assert_eq!(g.meta.frames, 3);
        assert!(g.animated());
        assert_eq!(g.delays, vec![0.05; 3]);
        assert!(describe_image(&g.meta).ends_with("3 frames"));

        assert!(Picture::decode(b"not an image", "z").is_err());
        assert!(Picture::decode(&png[..20], "t").is_err());
    }

    #[test]
    fn image_tab_shows_and_survives_deletion() {
        let path = std::env::temp_dir().join(format!("duet-img-{}.png", std::process::id()));
        RgbaImage::new(30, 10).save(&path).expect("png");
        let mut view = ImageView::open(duet_core::pfs::local(), &path).expect("open");
        assert_eq!(view.info(), "PNG 30×10");
        let ctx = egui::Context::default();
        let mut full = ctx.run_ui(egui::RawInput::default(), |ui| view.show(ui, true));
        full.textures_delta.clear();
        std::fs::remove_file(&path).expect("rm");
        view.reload();
        assert_eq!(view.error.as_deref(), Some("The file was deleted"));
        let mut full = ctx.run_ui(egui::RawInput::default(), |ui| view.show(ui, true));
        full.textures_delta.clear();
        assert!(ImageView::open(duet_core::pfs::local(), &path).is_err());
    }
}
