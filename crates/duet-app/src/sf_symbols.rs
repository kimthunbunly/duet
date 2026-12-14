//! SF Symbols on macOS, drawn by the system at run time (as Doctor Mac State's menu bar does):
//! Apple's license allows using them through the system, not shipping them as pictures. Elsewhere
//! there are none and callers fall back to a font glyph.

/// A symbol as a white mask (tint it when drawing) at a point size of `pixels`, cached per context.
pub fn texture(ctx: &egui::Context, name: &str, pixels: f32) -> Option<egui::TextureHandle> {
    let id = egui::Id::unique(("sf-symbol", name, pixels.to_bits()));
    if let Some(t) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(id)) {
        return t;
    }
    let t = render(name, pixels).map(|img| ctx.load_texture(format!("sf-{name}"), img, egui::TextureOptions::LINEAR));
    ctx.data_mut(|d| d.insert_temp(id, t.clone()));
    t
}

#[cfg(target_os = "macos")]
fn render(name: &str, pixels: f32) -> Option<egui::ColorImage> {
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSImage, NSImageSymbolConfiguration};
    use objc2_foundation::{NSDictionary, NSString};
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(pixels as f64, 0.0);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&NSString::from_str(name), None)?;
    let image = image.imageWithSymbolConfiguration(&config)?;
    let tiff = image.TIFFRepresentation()?;
    let rep = NSBitmapImageRep::imageRepWithData(&tiff)?;
    let png = unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new()) }?;
    let rgba = image::load_from_memory(&png.to_vec()).ok()?.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    // A template symbol is drawn in black: keep its coverage, in white, for the tint.
    let pixels: Vec<egui::Color32> = rgba.pixels().map(|p| egui::Color32::from_white_alpha(p[3])).collect();
    (w > 0 && h > 0).then(|| egui::ColorImage::new([w, h], pixels))
}

#[cfg(not(target_os = "macos"))]
fn render(_name: &str, _pixels: f32) -> Option<egui::ColorImage> {
    None
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn draws_cpu_and_memorychip() {
        for name in ["cpu", "memorychip"] {
            let img = super::render(name, 26.0).unwrap_or_else(|| panic!("{name}"));
            assert!(img.resolution()[1] >= 20, "{name}: {:?}", img.resolution());
            assert!(img.pixels().iter().any(|p| p.a() > 200), "{name}: empty");
        }
        assert!(super::render("no.such.symbol.duet", 26.0).is_none());
    }
}
