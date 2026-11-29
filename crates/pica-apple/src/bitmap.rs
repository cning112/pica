//! Turning a `CGImage` into the pixels Pica displays.

use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo,
};

/// Tightly packed sRGB RGBA8, top row first, alpha not premultiplied.
pub(crate) struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Draws `image` into an sRGB bitmap, which converts it from whatever colour
/// space it is in. `Err` says why it could not be drawn.
pub(crate) fn to_srgb(image: &CGImage) -> Result<Pixels, String> {
    let width = CGImage::width(Some(image));
    let height = CGImage::height(Some(image));
    if width == 0 || height == 0 {
        return Err("image has a zero dimension".to_string());
    }
    let side = |value: usize| u32::try_from(value).map_err(|_| "image is too large".to_string());
    let (w, h) = (side(width)?, side(height)?);
    pica_core::formats::check_size(w, h, pica_core::formats::MAX_DECODE_PIXELS)
        .map_err(|error| error.reason())?;

    // SAFETY: a constant CFString exported by CoreGraphics.
    let name = unsafe { kCGColorSpaceSRGB };
    let space = CGColorSpace::with_name(Some(name)).ok_or("sRGB is unavailable")?;
    let stride = width * 4;
    let mut rgba = vec![0u8; stride * height];
    let layout = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
    // SAFETY: `rgba` holds `height` rows of `stride` bytes, matching the
    // arguments, and outlives the context, which is dropped before it is read.
    let context = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            width,
            height,
            8,
            stride,
            Some(&space),
            layout,
        )
    }
    .ok_or("could not create a bitmap")?;
    let area = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), area, Some(image));
    drop(context);

    let opaque = matches!(
        CGImage::alpha_info(Some(image)),
        CGImageAlphaInfo::None | CGImageAlphaInfo::NoneSkipFirst | CGImageAlphaInfo::NoneSkipLast
    );
    if !opaque {
        unpremultiply(&mut rgba);
    }
    Ok(Pixels {
        width: w,
        height: h,
        rgba,
    })
}

fn unpremultiply(rgba: &mut [u8]) {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = u32::from(pixel[3]);
        if alpha != 0 && alpha != 255 {
            for value in &mut pixel[..3] {
                *value = ((u32::from(*value) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}
