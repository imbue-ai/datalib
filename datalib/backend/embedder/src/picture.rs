//! What the model reads of a picture: its pixels, decoded, turned as it is
//! shown and scaled to the model's tokens. Made here once, before anything
//! is hashed, sent or embedded, so a picture embedded on another machine
//! gives the vector it gives here. No model is read to make one.

use anyhow::{bail, ensure, Result};
use datalib_image_decode::{Decoded, Rgb, Turned};

use crate::ffi;

/// The side, in pixels, of the square one image token stands for.
pub const TOKEN_SIDE: u32 = 48;

/// A picture's pixels as the model takes them, and nothing else of the file
/// they came from.
#[derive(Clone, PartialEq, Eq)]
pub struct ModelPicture(Rgb);

/// Its size and hash: two million numbers in a failed test's log hide it.
impl std::fmt::Debug for ModelPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Rgb { width, height, .. } = self.0;
        write!(f, "ModelPicture({width}x{height} {})", self.hash())
    }
}

impl ModelPicture {
    /// The picture in `bytes`, shown turned as EXIF's `orientation` says (1
    /// to 8), scaled to as near `image_tokens` tokens as its shape allows;
    /// or why there is none. `datalib_image_decode` reads the formats
    /// stb_image does not. A HEIF file says its own turn.
    pub fn of(bytes: &[u8], orientation: u16, image_tokens: u32) -> Result<ModelPicture, String> {
        let (rgb, orientation) = match datalib_image_decode::decode(bytes) {
            Decoded::Pixels(rgb, Turned::AsStored) => (rgb, orientation),
            Decoded::Pixels(rgb, Turned::AsShown) => (rgb, 1),
            Decoded::Refused(why) => return Err(why),
            Decoded::NotOurs => (
                // SAFETY: the pointer and length are `bytes`'.
                taken(unsafe { ffi::dl_image_decode(bytes.as_ptr(), bytes.len()) })
                    .ok_or("the bytes are not an image llama.cpp decodes (JPEG, PNG, GIF, BMP)")?,
                orientation,
            ),
        };
        let shown = turned(rgb, orientation).map_err(|e| format!("{e:#}"))?;
        // SAFETY: `shown` holds three bytes a pixel, as `turned` checked.
        let scaled = taken(unsafe {
            ffi::dl_image_scaled(
                shown.pixels.as_ptr(),
                shown.width,
                shown.height,
                i32::try_from(image_tokens).map_err(|e| e.to_string())?,
            )
        });
        Ok(ModelPicture(scaled.ok_or("a picture with no pixels")?))
    }

    /// BLAKE3 over its size and its pixels: what its vector is kept under.
    /// The same picture in another file, format or turn has the same hash
    /// when it decodes to the same pixels.
    pub fn hash(&self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.0.width.to_be_bytes());
        hasher.update(&self.0.height.to_be_bytes());
        hasher.update(&self.0.pixels);
        hasher.finalize().to_hex().to_string()
    }

    /// Its pixels as a lossless WebP, which holds nothing but them.
    pub fn to_webp(&self) -> Result<Vec<u8>> {
        datalib_image_decode::encode_webp(&self.0).map_err(anyhow::Error::msg)
    }

    /// What [`Self::to_webp`] gave on another machine.
    pub fn from_webp(webp: &[u8], image_tokens: u32) -> Result<ModelPicture> {
        let rgb = match datalib_image_decode::decode(webp) {
            Decoded::Pixels(rgb, Turned::AsStored) => rgb,
            Decoded::Refused(why) => bail!("not a WebP of a picture's pixels: {why}"),
            Decoded::Pixels(_, Turned::AsShown) | Decoded::NotOurs => {
                bail!("not a WebP of a picture's pixels")
            }
        };
        let (w, h) = (rgb.width, rgb.height);
        ensure!(
            w % TOKEN_SIDE == 0
                && h % TOKEN_SIDE == 0
                && (1..=image_tokens).contains(&(w / TOKEN_SIDE * (h / TOKEN_SIDE))),
            "{w}x{h} pixels are not scaled to at most {image_tokens} tokens"
        );
        Ok(ModelPicture(rgb))
    }

    pub fn rgb(&self) -> &Rgb {
        &self.0
    }
}

/// The shim's pixels as ours, and its copy freed.
fn taken(image: *mut ffi::RawImage) -> Option<Rgb> {
    if image.is_null() {
        return None;
    }
    // SAFETY: the shim gave `image`, whose `rgb` holds three bytes for each
    // of its pixels until it is freed, once, here.
    unsafe {
        let (width, height) = (ffi::dl_image_nx(image), ffi::dl_image_ny(image));
        let len = 3 * width as usize * height as usize;
        let pixels = std::slice::from_raw_parts(ffi::dl_image_rgb(image), len).to_vec();
        ffi::dl_image_free(image);
        Some(Rgb {
            pixels,
            width,
            height,
        })
    }
}

fn turned(rgb: Rgb, orientation: u16) -> Result<Rgb> {
    if orientation == 1 {
        return Ok(rgb);
    }
    let (pixels, width, height) = turn_rgb(&rgb.pixels, rgb.width, rgb.height, orientation)?;
    Ok(Rgb {
        pixels,
        width,
        height,
    })
}

/// `rgb`, `nx` by `ny` pixels of three bytes each, as EXIF's `orientation`
/// says to show it: 1 as stored, 6 turned a quarter clockwise, and the
/// rest of the eight. Returns the pixels and their width and height.
pub fn turn_rgb(rgb: &[u8], nx: u32, ny: u32, orientation: u16) -> Result<(Vec<u8>, u32, u32)> {
    if !(1..=8).contains(&orientation) {
        bail!("EXIF's orientation is 1 to 8, not {orientation}");
    }
    let len = 3 * nx as usize * ny as usize;
    if rgb.len() != len {
        bail!("{} bytes for {nx}x{ny} pixels of three bytes", rgb.len());
    }
    let mut out = vec![0u8; len];
    let (mut w, mut h) = (0u32, 0u32);
    let rc = unsafe {
        ffi::dl_embedder_turn_rgb(
            rgb.as_ptr(),
            nx,
            ny,
            i32::from(orientation),
            out.as_mut_ptr(),
            &mut w,
            &mut h,
        )
    };
    if rc != 0 {
        bail!("turn {nx}x{ny} pixels to orientation {orientation}");
    }
    Ok((out, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each of EXIF's eight turns of a 3×2 picture whose pixels are the
    /// letters `abc` over `def`, as the EXIF specification draws them.
    #[test]
    fn every_exif_turn_shows_the_picture_as_the_specification_draws_it() {
        let rgb: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c, c, c]).collect();
        let shown = |orientation| {
            let (out, w, h) = turn_rgb(&rgb, 3, 2, orientation).unwrap();
            let letters: Vec<u8> = out.chunks(3).map(|px| px[0]).collect();
            let rows: Vec<String> = letters
                .chunks(w as usize)
                .map(|r| String::from_utf8(r.to_vec()).unwrap())
                .collect();
            assert_eq!(rows.len(), h as usize);
            rows.join("/")
        };
        for (orientation, want) in [
            (1, "abc/def"),
            (2, "cba/fed"),
            (3, "fed/cba"),
            (4, "def/abc"),
            (5, "ad/be/cf"),
            (6, "da/eb/fc"),
            (7, "fc/eb/da"),
            (8, "cf/be/ad"),
        ] {
            assert_eq!(shown(orientation), want, "orientation {orientation}");
        }
        assert!(turn_rgb(&rgb, 3, 2, 0).is_err());
        assert!(turn_rgb(&rgb, 3, 2, 9).is_err());
        assert!(turn_rgb(&rgb[1..], 3, 2, 1).is_err());
    }

    /// A gradient of `w` by `h` pixels as a WebP.
    fn webp(w: u32, h: u32) -> Vec<u8> {
        let pixels = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / w) as u8, (y * 255 / h) as u8, 40]))
            .collect();
        datalib_image_decode::encode_webp(&Rgb {
            pixels,
            width: w,
            height: h,
        })
        .unwrap()
    }

    /// The sizes the reference processor scales to, by its own formula, and
    /// the sides cut to whole tokens. 528x1104 is one the formula would
    /// scale again, to 528x1152, so what is sent elsewhere must be taken as
    /// it is.
    #[test]
    fn a_picture_is_scaled_to_the_models_tokens_and_survives_being_sent() {
        for ((w, h), want) in [
            ((480, 300), (1008, 624)),
            ((200, 405), (528, 1104)),
            ((2400, 1600), (960, 624)),
            ((4, 4000), (48, 13440)),
        ] {
            let p = ModelPicture::of(&webp(w, h), 1, 280).unwrap();
            assert_eq!((p.rgb().width, p.rgb().height), want, "{w}x{h}");
            let there = ModelPicture::from_webp(&p.to_webp().unwrap(), 280).unwrap();
            assert_eq!(there, p, "{w}x{h}");
            assert_eq!(there.hash(), p.hash());
        }
        let err = ModelPicture::from_webp(&webp(480, 300), 280).unwrap_err();
        assert!(format!("{err:#}").contains("480x300"), "{err:#}");
        assert!(ModelPicture::from_webp(&webp(1056, 1008), 280).is_err());
    }

    /// The hash is of the pixels shown: a file that holds the same picture
    /// on its side, with the EXIF turn that rights it, is the same picture.
    #[test]
    fn one_picture_stored_two_ways_has_one_hash() {
        let upright = Rgb {
            pixels: (0..96 * 64 * 3).map(|i| (i * 7 % 251) as u8).collect(),
            width: 96,
            height: 64,
        };
        let (pixels, width, height) = turn_rgb(&upright.pixels, 96, 64, 8).unwrap();
        let sideways = Rgb {
            pixels,
            width,
            height,
        };
        let of = |rgb: &Rgb, turn| {
            let webp = datalib_image_decode::encode_webp(rgb).unwrap();
            ModelPicture::of(&webp, turn, 280).unwrap().hash()
        };
        assert_eq!(of(&sideways, 6), of(&upright, 1));
        assert_ne!(of(&sideways, 1), of(&upright, 1));
    }

    #[test]
    fn bytes_that_are_no_picture_say_why() {
        for bytes in [&b"not an image at all"[..], b"RIFF\x1e\0\0\0WEBPVP8L", b""] {
            assert!(!ModelPicture::of(bytes, 1, 280).unwrap_err().is_empty());
        }
        assert!(ModelPicture::of(&webp(8, 8), 9, 280).is_err());
    }
}
