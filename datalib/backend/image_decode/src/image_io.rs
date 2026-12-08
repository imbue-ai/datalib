//! HEIC and AVIF through Apple's ImageIO: the first image of the file,
//! turned as the file says (a HEIF file's `irot` and `imir`, which a
//! phone writes in place of EXIF's turn), no longer than
//! [`MAX_LONG_EDGE`], drawn into an sRGB bitmap.

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNumber, CFString, CFType, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
};
use objc2_image_io::{
    kCGImageSourceCreateThumbnailFromImageAlways, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceThumbnailMaxPixelSize, CGImageSource,
};

use crate::Rgb;

/// The longest side a picture is decoded at: twice what the embedder's
/// model reads (about 1,000 px), so nothing it sees is lost, and a
/// phone's 24-megapixel photo is not drawn whole.
pub const MAX_LONG_EDGE: i32 = 2048;

pub fn decode(bytes: &[u8]) -> Result<Rgb, String> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: no options are passed.
    let source = unsafe { CGImageSource::with_data(&data, None) }
        .ok_or("ImageIO does not read these bytes")?;
    let yes: &CFType = CFBoolean::new(true);
    let edge = CFNumber::new_i32(MAX_LONG_EDGE);
    // SAFETY: constants ImageIO defines.
    let keys: [&CFString; 3] = unsafe {
        [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
        ]
    };
    let options = CFDictionary::<CFString, CFType>::from_slices(&keys, &[yes, yes, &edge]);
    // SAFETY: each option's value is the type ImageIO documents for it.
    let image = unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
        .ok_or("ImageIO reads no image in these bytes")?;
    let (width, height) = (CGImage::width(Some(&image)), CGImage::height(Some(&image)));
    if width == 0 || height == 0 {
        return Err(format!("ImageIO reads a {width}x{height} image"));
    }
    // SAFETY: a constant CoreGraphics defines.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .ok_or("CoreGraphics has no sRGB colour space")?;
    let mut rgbx = vec![0u8; width * height * 4];
    // SAFETY: `rgbx` is `height` rows of `4 * width` bytes, and outlives
    // the context, which is dropped below before it is read.
    let context = unsafe {
        CGBitmapContextCreate(
            rgbx.as_mut_ptr().cast(),
            width,
            height,
            8,
            width * 4,
            Some(&srgb),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or_else(|| format!("CoreGraphics made no {width}x{height} bitmap"))?;
    let whole = CGRect::new(
        CGPoint::new(0.0, 0.0),
        CGSize::new(width as f64, height as f64),
    );
    CGContext::draw_image(Some(&context), whole, Some(&image));
    drop(context);
    Ok(Rgb {
        pixels: rgbx
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect(),
        width: u32::try_from(width).map_err(|_| "an image wider than u32")?,
        height: u32::try_from(height).map_err(|_| "an image taller than u32")?,
    })
}
