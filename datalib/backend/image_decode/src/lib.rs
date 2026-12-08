//! Pictures llama.cpp's own decoder (stb_image: JPEG, PNG, GIF and BMP)
//! does not read, decoded to RGB pixels for the embedder. WebP is decoded
//! everywhere (`image-webp`); HEIC and AVIF only on macOS, by Apple's
//! ImageIO, since every HEVC decoder is copyleft and AVIF's is a C
//! library. A WebP's pixels come out as stored, and EXIF's turn is the
//! caller's to apply; a HEIF file's come out turned as the file says
//! ([`Turned`]).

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
}
