//! Made-up picture files for the tests of `embed_images` and
//! `embed-pictures`: real ones, since a picture is decoded before anything
//! is made of it.

/// A gradient of `w` by `h` pixels as a WebP file, whose EXIF says to turn
/// it by `exif`.
pub(crate) fn webp_file(w: u32, h: u32, exif: Option<u16>) -> Vec<u8> {
    let pixels: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, 40]))
        .collect();
    let mut out = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut out);
    if let Some(turn) = exif {
        encoder.set_exif_metadata(exif_of(turn));
    }
    encoder
        .encode(&pixels, w, h, image_webp::ColorType::Rgb8)
        .unwrap();
    out
}

/// EXIF that says to turn a picture by `orientation`, and nothing else.
pub(crate) fn exif_of(orientation: u16) -> Vec<u8> {
    let mut tiff = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    tiff.extend([0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
    tiff.extend(orientation.to_be_bytes());
    tiff.extend([0; 6]);
    tiff
}
