//! Pictures through Apple's ImageIO. [`decode`]: a HEIC or an AVIF, the
//! first image of the file, turned as the file says (a HEIF file's `irot`
//! and `imir`, which a phone writes in place of EXIF's turn), no longer
//! than [`MAX_LONG_EDGE`], drawn into an sRGB bitmap. [`develop_jpeg`]:
//! any picture ImageIO reads (a JPEG, a HEIC, a DNG or another camera's
//! raw file, a PNG, a TIFF), cropped and turned as its app shows it,
//! written as a JPEG, from the preview the file holds where that is as
//! large and of the image's shape (a DNG's), since a raw file's own decode
//! takes four times as long.

use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFMutableData, CFNumber, CFRetained, CFString, CFType,
    CGAffineTransform, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    kCGColorSpaceSRGB, CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext,
    CGImage, CGImageAlphaInfo, CGInterpolationQuality,
};
use objc2_image_io::{
    kCGImageDestinationLossyCompressionQuality, kCGImagePropertyPixelHeight,
    kCGImagePropertyPixelWidth, kCGImageSourceCreateThumbnailFromImageAlways,
    kCGImageSourceCreateThumbnailFromImageIfAbsent, kCGImageSourceCreateThumbnailWithTransform,
    kCGImageSourceThumbnailMaxPixelSize, CGImageDestination, CGImageSource,
};

use datalib_photo_schema::Shown;

use crate::develop;
use crate::Rgb;

/// The longest side a picture is decoded at: twice what the embedder's
/// model reads (about 1,000 px), so nothing it sees is lost, and a
/// phone's 24-megapixel photo is not drawn whole.
pub const MAX_LONG_EDGE: i32 = 2048;

/// The longest side an original is decoded at to be cropped: a tight
/// crop of a large photo needs more of it than the picture's long edge.
const MAX_DEVELOP_DECODE: i32 = 8192;

/// How good a JPEG [`develop_jpeg`] writes, from 0 to 1.
const JPEG_QUALITY: f64 = 0.9;

fn source_of(bytes: &[u8]) -> Result<CFRetained<CGImageSource>, String> {
    let data = CFData::from_bytes(bytes);
    // SAFETY: no options are passed.
    unsafe { CGImageSource::with_data(&data, None) }
        .ok_or_else(|| "ImageIO does not read these bytes".into())
}

/// Where ImageIO takes a picture from.
#[derive(Clone, Copy)]
enum Taken {
    /// The file's own image, decoded.
    Image,
    /// The smaller picture the file holds beside it where it holds one, as
    /// a camera's raw file does; else its image.
    Held,
}

/// The file's first image no longer than `long_edge`, turned as the file
/// says when `turned`, else as its pixels are stored.
fn image_at(
    source: &CGImageSource,
    long_edge: i32,
    turned: bool,
) -> Result<CFRetained<CGImage>, String> {
    thumbnail(source, long_edge, turned, Taken::Image)
}

/// Where a file holds a picture at least `long_edge` long and of its
/// image's shape, that picture, as stored. A camera's raw file holds the
/// camera's own drawing of it: a DNG's takes about 16 ms to read against
/// 65 ms to decode the raw.
fn held_at(source: &CGImageSource, long_edge: i32) -> Option<CFRetained<CGImage>> {
    let stored = stored_size(source)?;
    let held = thumbnail(source, long_edge, false, Taken::Held).ok()?;
    develop::held_is_enough(stored, size_of(&held), long_edge).then_some(held)
}

/// The file's first image's size as stored, from its properties.
fn stored_size(source: &CGImageSource) -> Option<(f64, f64)> {
    // SAFETY: no options are passed.
    let properties = unsafe { source.properties_at_index(0, None) }?;
    // SAFETY: ImageIO's image properties are keyed by string.
    let properties: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(properties) };
    let side = |key: &CFString| -> Option<f64> {
        let number = properties.get(key)?.downcast::<CFNumber>().ok()?;
        number.as_f64().filter(|v| *v >= 1.0)
    };
    // SAFETY: constants ImageIO defines.
    let (width, height) = unsafe { (kCGImagePropertyPixelWidth, kCGImagePropertyPixelHeight) };
    Some((side(width)?, side(height)?))
}

fn thumbnail(
    source: &CGImageSource,
    long_edge: i32,
    turned: bool,
    from: Taken,
) -> Result<CFRetained<CGImage>, String> {
    let always: &CFType = CFBoolean::new(true);
    let turn: &CFType = CFBoolean::new(turned);
    let edge = CFNumber::new_i32(long_edge);
    // SAFETY: constants ImageIO defines.
    let keys: [&CFString; 3] = unsafe {
        [
            match from {
                Taken::Image => kCGImageSourceCreateThumbnailFromImageAlways,
                Taken::Held => kCGImageSourceCreateThumbnailFromImageIfAbsent,
            },
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
        ]
    };
    let options = CFDictionary::<CFString, CFType>::from_slices(&keys, &[always, turn, &edge]);
    // SAFETY: each option's value is the type ImageIO documents for it.
    let image = unsafe { source.thumbnail_at_index(0, Some(options.as_opaque())) }
        .ok_or("ImageIO reads no image in these bytes")?;
    let (width, height) = size_of(&image);
    if width == 0 || height == 0 {
        return Err(format!("ImageIO reads a {width}x{height} image"));
    }
    Ok(image)
}

fn size_of(image: &CGImage) -> (usize, usize) {
    (CGImage::width(Some(image)), CGImage::height(Some(image)))
}

/// An sRGB bitmap of `width` by `height` that CoreGraphics keeps, its
/// fourth byte unused.
fn bitmap(width: usize, height: usize) -> Result<CFRetained<CGContext>, String> {
    // SAFETY: a constant CoreGraphics defines.
    let srgb = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))
        .ok_or("CoreGraphics has no sRGB colour space")?;
    // SAFETY: a null `data` asks CoreGraphics to allocate the bitmap.
    unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            0,
            Some(&srgb),
            CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or_else(|| format!("CoreGraphics made no {width}x{height} bitmap"))
}

pub fn decode(bytes: &[u8]) -> Result<Rgb, String> {
    let source = source_of(bytes)?;
    let image = image_at(&source, MAX_LONG_EDGE, true)?;
    let (width, height) = size_of(&image);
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

/// A JPEG of the picture `bytes` hold, cropped and turned as `shown`
/// says (as the file says when `None`), no longer than `long_edge`.
pub fn develop_jpeg(
    bytes: &[u8],
    shown: Option<&Shown>,
    long_edge: u32,
) -> Result<Vec<u8>, String> {
    let source = source_of(bytes)?;
    let as_stored = shown.is_some();
    // A preview Lightroom writes into a DNG is of the photo cropped; one
    // of a crop the shape of the whole would pass `held_is_enough` and be
    // cropped again.
    let may_hold = shown.is_some_and(|s| s.crop.is_none());
    let kept_share = shown.and_then(|s| s.crop).map_or(1.0, |c| {
        (c.right - c.left).abs().max((c.bottom - c.top).abs())
    });
    let mut decode_edge =
        ((f64::from(long_edge) / kept_share.max(0.05)).ceil() as i32).clamp(1, MAX_DEVELOP_DECODE);
    let (image, plan) = loop {
        let held = may_hold.then(|| held_at(&source, decode_edge)).flatten();
        let image = match held {
            Some(held) => held,
            None => image_at(&source, decode_edge, !as_stored)?,
        };
        let (w, h) = size_of(&image);
        let plan = develop::plan((w as f64, h as f64), shown, long_edge)?;
        // ImageIO drew it smaller than asked only when the file is no
        // larger; drawn as large as asked and still short, ask for more.
        let capped = w.max(h) as i32 >= decode_edge;
        if plan.short_by > 1.01 && capped && decode_edge < MAX_DEVELOP_DECODE {
            decode_edge = ((w.max(h) as f64 * plan.short_by).ceil() as i32).min(MAX_DEVELOP_DECODE);
            continue;
        }
        break (image, plan);
    };
    let (_, stored_height) = size_of(&image);
    let context = bitmap(plan.width, plan.height)?;
    let t = develop::for_core_graphics(&plan, stored_height as f64);
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::High);
    CGContext::concat_ctm(
        Some(&context),
        CGAffineTransform {
            a: t.a,
            b: t.b,
            c: t.c,
            d: t.d,
            tx: t.tx,
            ty: t.ty,
        },
    );
    let (w, h) = size_of(&image);
    let whole = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64));
    CGContext::draw_image(Some(&context), whole, Some(&image));
    let drawn = CGBitmapContextCreateImage(Some(&context))
        .ok_or("CoreGraphics made no image of the bitmap")?;
    jpeg(&drawn)
}

fn jpeg(image: &CGImage) -> Result<Vec<u8>, String> {
    let out = CFMutableData::new(None, 0).ok_or("CoreFoundation made no buffer")?;
    let jpeg_type = CFString::from_static_str("public.jpeg");
    // SAFETY: no options are passed.
    let destination = unsafe { CGImageDestination::with_data(&out, &jpeg_type, 1, None) }
        .ok_or("ImageIO writes no JPEG")?;
    let quality = CFNumber::new_f64(JPEG_QUALITY);
    // SAFETY: a constant ImageIO defines.
    let key: [&CFString; 1] = [unsafe { kCGImageDestinationLossyCompressionQuality }];
    let options = CFDictionary::<CFString, CFType>::from_slices(&key, &[&quality]);
    // SAFETY: the quality option's value is the CFNumber ImageIO documents.
    unsafe { destination.add_image(image, Some(options.as_opaque())) };
    // SAFETY: one image was added, as the destination was made for.
    if !unsafe { destination.finalize() } {
        return Err("ImageIO could not write the JPEG".into());
    }
    Ok(out.to_vec())
}
