// Glyphs rasterized by Core Text, so text looks like in other Mac apps:
// the system's antialiasing and, with font smoothing, its slightly heavier
// strokes. The glyph is drawn white on opaque black, which is what turns
// smoothing on, and its brightness becomes the coverage mask.
//
// Color fonts, synthetic bold and italic, and variable fonts at another
// weight than their default are left to swash (None).

use std::collections::HashMap;

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::TCFType;
use core_foundation::url::{CFURL, CFURLRef};
use core_graphics::base::{kCGBitmapByteOrder32Little, kCGImageAlphaPremultipliedFirst};
use core_graphics::color_space::CGColorSpace;
use core_graphics::context::CGContext;
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use core_text::font::CTFont;
use core_text::font_descriptor::{
    CTFontDescriptor, CTFontDescriptorRef, kCTFontColorGlyphsTrait, kCTFontOrientationDefault,
};
use cosmic_text::fontdb::{ID, Source};
use cosmic_text::{CacheKey, CacheKeyFlags, FontSystem};

use super::{Coverage, RasterGlyph};

#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    fn CTFontManagerCreateFontDescriptorsFromURL(url: CFURLRef) -> CFArrayRef;
}

// What a font face can be drawn with: None leaves it to swash.
struct Face {
    // The face at 1 px, sized per glyph with `clone_with_font_size`.
    font: CTFont,
    sizes: HashMap<u32, CTFont>,
}

pub struct CoreText {
    smoothing: bool,
    faces: HashMap<ID, Option<Face>>,
}

// Room for font smoothing, which widens strokes past the glyph's bounds.
const PAD: i32 = 1;

impl CoreText {
    pub fn new(smoothing: bool) -> Self {
        Self {
            smoothing,
            faces: HashMap::new(),
        }
    }

    pub fn rasterize(&mut self, system: &FontSystem, key: CacheKey) -> Option<Option<RasterGlyph>> {
        if key.flags.contains(CacheKeyFlags::FAKE_ITALIC) {
            return None;
        }
        let info = system.db().face(key.font_id)?;
        if key.font_weight.0 >= 600 && info.weight.0 < 600 {
            return None;
        }
        let face = self
            .faces
            .entry(key.font_id)
            .or_insert_with(|| load(system, key.font_id))
            .as_mut()?;
        // A variable font at another weight than its default: swash applies the axis.
        if key.font_weight.0 != info.weight.0 && face.font.get_variation_axes().is_some() {
            return None;
        }
        let size = f32::from_bits(key.font_size_bits);
        let font = face
            .sizes
            .entry(key.font_size_bits)
            .or_insert_with(|| face.font.clone_with_font_size(size as f64));
        Some(draw(font, key, self.smoothing))
    }
}

fn load(system: &FontSystem, id: ID) -> Option<Face> {
    let (source, index) = system.db().face_source(id)?;
    let descriptor = match source {
        Source::File(path) | Source::SharedFile(path, _) => {
            let url = CFURL::from_path(&path, false)?;
            let array =
                unsafe { CTFontManagerCreateFontDescriptorsFromURL(url.as_concrete_TypeRef()) };
            if array.is_null() {
                return None;
            }
            let array: CFArray<CTFontDescriptor> =
                unsafe { CFArray::wrap_under_create_rule(array) };
            let item = array.get(index as isize)?;
            unsafe {
                CTFontDescriptor::wrap_under_get_rule(
                    item.as_concrete_TypeRef() as CTFontDescriptorRef
                )
            }
        }
        Source::Binary(data) if index == 0 => {
            core_text::font_manager::create_font_descriptor(data.as_ref().as_ref()).ok()?
        }
        Source::Binary(_) => return None,
    };
    let font = core_text::font::new_from_descriptor(&descriptor, 1.0);
    if font.symbolic_traits() & kCTFontColorGlyphsTrait != 0 {
        log::debug!(
            "Core Text: {} has color glyphs, drawn by swash",
            font.postscript_name()
        );
        return None;
    }
    Some(Face {
        font,
        sizes: HashMap::new(),
    })
}

fn draw(font: &CTFont, key: CacheKey, smoothing: bool) -> Option<RasterGlyph> {
    let glyph = key.glyph_id;
    let bounds = font.get_bounding_rects_for_glyphs(kCTFontOrientationDefault, &[glyph]);
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return None;
    }
    let (dx, dy) = (key.x_bin.as_float() as f64, key.y_bin.as_float() as f64);
    let (min_x, min_y) = (bounds.origin.x + dx, bounds.origin.y - dy);
    let left = min_x.floor() as i32 - PAD;
    let right = (min_x + bounds.size.width).ceil() as i32 + PAD;
    let bottom = min_y.floor() as i32 - PAD;
    let top = (min_y + bounds.size.height).ceil() as i32 + PAD;
    let (width, height) = ((right - left) as u32, (top - bottom) as u32);

    let mut context = CGContext::create_bitmap_context(
        None,
        width as usize,
        height as usize,
        8,
        width as usize * 4,
        &CGColorSpace::create_device_rgb(),
        kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little,
    );
    let all = CGRect::new(
        &CGPoint::new(0.0, 0.0),
        &CGSize::new(width as f64, height as f64),
    );
    context.set_rgb_fill_color(0.0, 0.0, 0.0, 1.0);
    context.fill_rect(all);
    context.set_allows_antialiasing(true);
    context.set_should_antialias(true);
    context.set_allows_font_smoothing(smoothing);
    context.set_should_smooth_fonts(smoothing);
    context.set_allows_font_subpixel_positioning(true);
    context.set_should_subpixel_position_fonts(true);
    context.set_allows_font_subpixel_quantization(false);
    context.set_should_subpixel_quantize_fonts(false);
    context.set_rgb_fill_color(1.0, 1.0, 1.0, 1.0);
    // The pen, in the bitmap's coordinates (origin at the bottom left).
    let pen = CGPoint::new(dx - left as f64, -dy - bottom as f64);
    font.draw_glyphs(&[glyph], &[pen], context.clone());

    // Rows come top first, pixels as B, G, R, A.
    let rgba = context
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[b, g, r, _]| [255, 255, 255, r.max(g).max(b)])
        .collect();
    Some(RasterGlyph {
        width,
        height,
        left,
        top,
        coverage: Coverage::Mask,
        rgba,
    })
}
