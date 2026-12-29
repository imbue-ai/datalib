//! Pictures llama.cpp's own decoder (stb_image: JPEG, PNG, GIF and BMP)
//! does not read, decoded to RGB pixels for the embedder. WebP is decoded
//! everywhere (`image-webp`); HEIC and AVIF only on macOS, by Apple's
//! ImageIO, since every HEVC decoder is copyleft and AVIF's is a C
//! library. A WebP's pixels come out as stored, and EXIF's turn is the
//! caller's to apply; a HEIF file's come out turned as the file says
//! ([`Turned`]). [`encode_webp`] puts pixels back in a file that holds
//! nothing else, to be sent to another machine.
//!
//! Also a photo's original drawn as its app shows it ([`develop_jpeg`]),
//! on macOS only, by the same ImageIO, which reads every camera's raw
//! files too.

#[cfg(any(target_os = "macos", test))]
mod develop;
#[cfg(target_os = "macos")]
mod image_io;

/// Every format a picture is embedded from on this platform: stb_image's
/// and this crate's. A picture the model could not take is filed under
/// it, so a build that decodes more reads that picture again.
#[cfg(target_os = "macos")]
pub const DECODES: &str = "jpeg png gif bmp webp heif avif";
#[cfg(not(target_os = "macos"))]
pub const DECODES: &str = "jpeg png gif bmp webp";

/// Pixels of three bytes each, row by row from the top left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgb {
    pub pixels: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Whether decoded pixels still need EXIF's turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turned {
    /// As stored: the caller turns them as EXIF says.
    AsStored,
    /// As the file says to show them. A HEIF file turns its picture with
    /// its own boxes (`irot`, `imir`), which ImageIO applies, and EXIF's
    /// turn is not read for it.
    AsShown,
}

/// What this crate makes of a picture's bytes.
#[derive(Debug, PartialEq, Eq)]
pub enum Decoded {
    Pixels(Rgb, Turned),
    /// A format this crate decodes, which it could not, and why.
    Refused(String),
    /// Not a format this crate decodes: llama.cpp's own, or none.
    NotOurs,
}

/// The formats this crate decodes, as their first bytes name them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Webp,
    /// A HEIF file: a HEIC, or an AVIF, by its `ftyp` brand.
    Heif,
}

pub fn format_of(head: &[u8]) -> Option<Format> {
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some(Format::Webp);
    }
    let heif_brands: [&[u8; 4]; 10] = [
        b"heic", b"heix", b"hevc", b"hevx", b"heim", b"heis", b"mif1", b"msf1", b"avif", b"avis",
    ];
    if head.len() >= 12 && &head[4..8] == b"ftyp" && heif_brands.iter().any(|b| &head[8..12] == *b)
    {
        return Some(Format::Heif);
    }
    None
}

/// Whether [`develop_jpeg`] draws anything on this platform.
pub const DRAWS_ORIGINALS: bool = cfg!(target_os = "macos");

/// A JPEG of a photo's original `bytes` cropped and turned as `shown`
/// says (as the file's own EXIF says when `None`), no longer than
/// `long_edge` and never larger than the original allows. Its tones and
/// colours are the file's, not its app's edits.
#[cfg(target_os = "macos")]
pub fn develop_jpeg(
    bytes: &[u8],
    shown: Option<&datalib_photo_schema::Shown>,
    long_edge: u32,
) -> Result<Vec<u8>, String> {
    image_io::develop_jpeg(bytes, shown, long_edge)
}

#[cfg(not(target_os = "macos"))]
pub fn develop_jpeg(
    _bytes: &[u8],
    _shown: Option<&datalib_photo_schema::Shown>,
    _long_edge: u32,
) -> Result<Vec<u8>, String> {
    Err("an original is drawn on macOS only".into())
}

pub fn decode(bytes: &[u8]) -> Decoded {
    let decoded = match format_of(bytes) {
        None => return Decoded::NotOurs,
        Some(Format::Webp) => webp(bytes).map(|rgb| (rgb, Turned::AsStored)),
        Some(Format::Heif) => heif(bytes).map(|rgb| (rgb, Turned::AsShown)),
    };
    match decoded {
        Ok((rgb, turned)) => Decoded::Pixels(rgb, turned),
        Err(why) => Decoded::Refused(why),
    }
}

/// The first frame of an animated one; alpha dropped, as stb_image drops
/// a PNG's.
fn webp(bytes: &[u8]) -> Result<Rgb, String> {
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("the WebP does not decode: {e}"))?;
    let (width, height) = decoder.dimensions();
    let len = decoder
        .output_buffer_size()
        .ok_or_else(|| format!("a WebP of {width}x{height} is too large to decode"))?;
    let mut out = vec![0u8; len];
    decoder
        .read_image(&mut out)
        .map_err(|e| format!("the WebP does not decode: {e}"))?;
    let pixels = if decoder.has_alpha() {
        out.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect()
    } else {
        out
    };
    Ok(Rgb {
        pixels,
        width,
        height,
    })
}

/// `rgb` as a lossless WebP: its pixels and nothing else.
pub fn encode_webp(rgb: &Rgb) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    image_webp::WebPEncoder::new(&mut out)
        .encode(
            &rgb.pixels,
            rgb.width,
            rgb.height,
            image_webp::ColorType::Rgb8,
        )
        .map_err(|e| format!("encode {}x{} pixels: {e}", rgb.width, rgb.height))?;
    Ok(out)
}

#[cfg(target_os = "macos")]
fn heif(bytes: &[u8]) -> Result<Rgb, String> {
    image_io::decode(bytes)
}

#[cfg(not(target_os = "macos"))]
fn heif(_bytes: &[u8]) -> Result<Rgb, String> {
    Err("a HEIC or an AVIF, which is decoded on macOS only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(rel: &str) -> Vec<u8> {
        std::fs::read(rel).unwrap_or_else(|e| panic!("read {rel}: {e}"))
    }

    #[test]
    fn the_first_bytes_name_the_format() {
        assert_eq!(format_of(b"RIFF\x08\x06\0\0WEBPVP8L"), Some(Format::Webp));
        assert_eq!(format_of(b"\0\0\0\x18ftypheic\0\0"), Some(Format::Heif));
        assert_eq!(format_of(b"\0\0\0\x1cftypavif\0\0"), Some(Format::Heif));
        assert_eq!(
            format_of(b"\0\0\0\x18ftypqt  \0\0"),
            None,
            "a QuickTime movie"
        );
        assert_eq!(
            format_of(b"\xFF\xD8\xFF\xE0\0\x10JFIF\0"),
            None,
            "llama.cpp's"
        );
        assert_eq!(decode(b"\x89PNG\r\n\x1a\n...."), Decoded::NotOurs);
    }

    /// The Discord fixture's WebP is 480x300, opaque.
    #[test]
    fn a_webp_is_decoded_to_its_pixels() {
        let bytes = fixture(
            "datalib/backend/etl/providers/discord/tests/fixtures/discord_tng/files/warp_core.webp",
        );
        let Decoded::Pixels(rgb, Turned::AsStored) = decode(&bytes) else {
            panic!("the fixture's WebP decodes, as stored");
        };
        assert_eq!((rgb.width, rgb.height), (480, 300));
        assert_eq!(rgb.pixels.len(), 480 * 300 * 3);
        assert!(rgb.pixels.iter().any(|&b| b != 0), "not all black");
    }

    #[test]
    fn a_broken_webp_is_refused_with_why() {
        let Decoded::Refused(why) = decode(b"RIFF\x08\x06\0\0WEBPVP8 garbage") else {
            panic!("refused");
        };
        assert!(why.starts_with("the WebP does not decode"), "{why}");
    }

    /// A HEIC and an AVIF `sips` made of the WebP, 480x300 as stored, and
    /// a HEIC ImageIO wrote of it turned to EXIF's 6, which carries both
    /// `irot` 3 and EXIF's 6 (`exiftool -n -Rotation -Orientation`): it
    /// comes out turned once, 300x480.
    #[test]
    fn a_heic_and_an_avif_are_decoded_on_a_mac_alone() {
        for (name, shown) in [
            ("warp_core.heic", (480, 300)),
            ("warp_core.avif", (480, 300)),
            ("warp_core_turned.heic", (300, 480)),
        ] {
            let bytes = fixture(&format!("datalib/backend/image_decode/testdata/{name}"));
            let decoded = decode(&bytes);
            if cfg!(target_os = "macos") {
                let Decoded::Pixels(rgb, Turned::AsShown) = decoded else {
                    panic!("{name}: {decoded:?}");
                };
                assert_eq!((rgb.width, rgb.height), shown, "{name}");
                assert_eq!(rgb.pixels.len(), 480 * 300 * 3, "{name}");
            } else {
                assert_eq!(
                    decoded,
                    Decoded::Refused("a HEIC or an AVIF, which is decoded on macOS only".into()),
                    "{name}"
                );
            }
        }
    }

    /// A 40x30 BMP in four colours, red top left, green top right, blue
    /// bottom left, white bottom right.
    fn quadrants() -> Vec<u8> {
        let (w, h) = (40u32, 30u32);
        let row = (w * 3).div_ceil(4) * 4;
        let mut bmp = Vec::new();
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&(54 + row * h).to_le_bytes());
        bmp.extend_from_slice(&[0; 4]);
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&w.to_le_bytes());
        bmp.extend_from_slice(&h.to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes());
        bmp.extend_from_slice(&24u16.to_le_bytes());
        bmp.extend_from_slice(&[0; 24]);
        // Rows run bottom up, each pixel blue, green, red.
        for y in (0..h).rev() {
            let mut line = Vec::new();
            for x in 0..w {
                let rgb: [u8; 3] = match (x < w / 2, y < h / 2) {
                    (true, true) => [255, 0, 0],
                    (false, true) => [0, 255, 0],
                    (true, false) => [0, 0, 255],
                    (false, false) => [255, 255, 255],
                };
                line.extend_from_slice(&[rgb[2], rgb[1], rgb[0]]);
            }
            line.resize(row as usize, 0);
            bmp.extend_from_slice(&line);
        }
        bmp
    }

    /// The colour nearest the pixel at (`x`, `y`) of four.
    #[cfg(target_os = "macos")]
    fn colour_at(rgb: &Rgb, x: u32, y: u32) -> &'static str {
        let at = ((y * rgb.width + x) * 3) as usize;
        let p = &rgb.pixels[at..at + 3];
        match (p[0] > 128, p[1] > 128, p[2] > 128) {
            (true, false, false) => "red",
            (false, true, false) => "green",
            (false, false, true) => "blue",
            (true, true, true) => "white",
            _ => "mixed",
        }
    }

    /// EXIF 6 shows the stored top left at the top right; a crop of the
    /// stored right half keeps green and white, before the turn.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_original_is_drawn_cropped_and_turned() {
        use datalib_photo_schema::{Crop, Shown};
        let turned = Shown {
            turn: 6,
            crop: None,
        };
        let jpeg = develop_jpeg(&quadrants(), Some(&turned), 1000).unwrap();
        let rgb = image_io::decode(&jpeg).unwrap();
        assert_eq!((rgb.width, rgb.height), (30, 40));
        assert_eq!(colour_at(&rgb, 25, 5), "red");
        assert_eq!(colour_at(&rgb, 25, 35), "green");
        assert_eq!(colour_at(&rgb, 5, 5), "blue");
        assert_eq!(colour_at(&rgb, 5, 35), "white");

        let right_half = Shown {
            turn: 1,
            crop: Some(Crop {
                left: 0.5,
                top: 0.0,
                right: 1.0,
                bottom: 1.0,
                angle_degrees: 0.0,
            }),
        };
        let jpeg = develop_jpeg(&quadrants(), Some(&right_half), 10).unwrap();
        let rgb = image_io::decode(&jpeg).unwrap();
        assert_eq!(
            (rgb.width, rgb.height),
            (7, 10),
            "20x30 kept, scaled to the long edge asked"
        );
        assert_eq!(colour_at(&rgb, 3, 2), "green");
        assert_eq!(colour_at(&rgb, 3, 8), "white");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_original_is_drawn_on_a_mac_alone() {
        assert_eq!(
            develop_jpeg(&quadrants(), None, 100),
            Err("an original is drawn on macOS only".into())
        );
    }
}
