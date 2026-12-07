//! What the photos applet decides about a picture from values: which of
//! the source's previews answers a size, the EXIF that tells a browser how
//! to turn one, and what a file's first bytes say it is. No I/O; `mod.rs`
//! reads what this names, and `datalib_lightroom_previews` where
//! Lightroom's previews are.

use std::path::{Path, PathBuf};

use datalib_lightroom_previews::Level;

use serde::Deserialize;
use strum::{EnumString, IntoStaticStr, VariantArray};

/// The smallest long edge a thumbnail is drawn from.
pub const THUMB_LONG_EDGE: i64 = 320;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Deserialize, EnumString, IntoStaticStr, VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Size {
    /// The smallest preview at least [`THUMB_LONG_EDGE`] across.
    Thumb,
    /// The largest preview of the current render.
    Full,
}

impl Size {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

pub fn pick(levels: &[Level], size: Size) -> Option<Level> {
    match size {
        Size::Full => datalib_lightroom_previews::largest(levels),
        Size::Thumb => datalib_lightroom_previews::smallest_at_least(levels, THUMB_LONG_EDGE),
    }
}

/// One place an Apple Photos picture may be read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplePicture {
    /// A JPEG Photos drew and keeps in the library.
    Drawn(PathBuf),
    /// The original, when a browser draws it.
    Original,
}

/// Where to look for an Apple Photos picture of `size`, best first. Photos
/// keeps a picture of an edit as it shows it (`resources/derivatives/
/// <dir>/<uuid>_1_105_c.jpeg`, or `_1_102_o.jpeg`) and a small one of
/// every original, about 360 px on its short side
/// (`resources/derivatives/masters/<dir>/<uuid>_4_5005_c.jpeg`). A
/// thumbnail takes the small one before the original; a full-size view
/// takes the original first.
pub fn apple_photos_pictures(
    library: &Path,
    directory: &str,
    uuid: &str,
    size: Size,
) -> Vec<ApplePicture> {
    let derivatives = library.join("resources/derivatives");
    let edited = ["_1_105_c.jpeg", "_1_102_o.jpeg"].map(|suffix| {
        ApplePicture::Drawn(derivatives.join(directory).join(format!("{uuid}{suffix}")))
    });
    let small = ApplePicture::Drawn(
        derivatives
            .join("masters")
            .join(directory)
            .join(format!("{uuid}_4_5005_c.jpeg")),
    );
    let mut out = edited.to_vec();
    match size {
        Size::Thumb => out.extend([small, ApplePicture::Original]),
        Size::Full => out.extend([ApplePicture::Original, small]),
    }
    out
}

/// What a file's first bytes say it is, for the types a photo library
/// holds; `None` for anything else.
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if head.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(match &head[8..12] {
            b"qt  " => "video/quicktime",
            b"heic" | b"heix" | b"mif1" | b"msf1" => "image/heic",
            _ => "video/mp4",
        });
    }
    None
}

/// `jpeg` with its EXIF replaced by one saying only `orientation`, so a
/// browser draws it turned. `None` when the bytes are not a JPEG whose
/// segments read up to the image data.
pub fn with_orientation(jpeg: &[u8], orientation: u16) -> Option<Vec<u8>> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut kept = Vec::with_capacity(jpeg.len());
    let mut at = 2usize;
    // APP0 (JFIF) stays first; ours goes right after it.
    let mut ours_at = 2usize;
    loop {
        let marker = *jpeg.get(at..at + 2)?.get(1)?;
        if jpeg[at] != 0xFF {
            return None;
        }
        // Start of scan: the image data, which no tag can follow.
        if marker == 0xDA {
            break;
        }
        let len = u16::from_be_bytes([*jpeg.get(at + 2)?, *jpeg.get(at + 3)?]) as usize;
        let segment = jpeg.get(at..at + 2 + len)?;
        let is_exif = marker == 0xE1 && segment.get(4..10) == Some(b"Exif\0\0");
        if !is_exif {
            kept.extend_from_slice(segment);
            if marker == 0xE0 && kept.len() == segment.len() {
                ours_at += segment.len();
            }
        }
        at += 2 + len;
    }
    let mut out = Vec::with_capacity(jpeg.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&kept[..ours_at - 2]);
    out.extend_from_slice(&orientation_app1(orientation));
    out.extend_from_slice(&kept[ours_at - 2..]);
    out.extend_from_slice(&jpeg[at..]);
    Some(out)
}

/// An APP1 segment holding one big-endian TIFF directory with one tag,
/// Orientation (0x0112, a SHORT).
fn orientation_app1(orientation: u16) -> Vec<u8> {
    let mut tiff = Vec::with_capacity(26);
    tiff.extend_from_slice(b"MM\0\x2A");
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&orientation.to_be_bytes());
    tiff.extend_from_slice(&[0, 0]);
    tiff.extend_from_slice(&0u32.to_be_bytes());
    let len = (2 + 6 + tiff.len()) as u16;
    let mut seg = vec![0xFF, 0xE1];
    seg.extend_from_slice(&len.to_be_bytes());
    seg.extend_from_slice(b"Exif\0\0");
    seg.extend_from_slice(&tiff);
    seg
}

/// Whether a browser draws it. A RAW file, a TIFF or a HEIC (outside
/// Safari) it does not, so an original of one is refused with a reason.
pub fn drawable(content_type: &str) -> bool {
    matches!(
        content_type,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "video/mp4" | "video/quicktime"
    )
}

/// Where the original may be: its absolute path, then its path relative
/// to the catalog, for a library that moved with its catalog.
pub fn original_candidates(
    absolute: Option<&str>,
    relative_to_catalog: Option<&str>,
    catalog: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = absolute.map(PathBuf::from).into_iter().collect();
    if let (Some(rel), Some(dir)) = (relative_to_catalog, catalog.and_then(Path::parent)) {
        out.push(dir.join(rel));
    }
    out
}

/// One byte range of a file, from a `Range: bytes=a-b` header; `None` for
/// no range or one this does not serve (several, or a suffix past the
/// start), which is answered with the whole file.
pub fn byte_range(header: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let spec = header?.strip_prefix("bytes=")?;
    if spec.contains(',') || len == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", n) => {
            let n: u64 = n.parse().ok()?;
            (len.saturating_sub(n), len - 1)
        }
        (a, "") => (a.parse().ok()?, len - 1),
        (a, b) => (a.parse().ok()?, b.parse::<u64>().ok()?.min(len - 1)),
    };
    (start <= end && start < len).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An edit is shown as Photos draws it at either size; with none, a
    /// thumbnail is the small picture Photos keeps and a full view is the
    /// original.
    #[test]
    fn an_apple_photos_picture_is_looked_for_in_the_library() {
        let lib = Path::new("/P/Tng.photoslibrary");
        let drawn = |p: &str| ApplePicture::Drawn(lib.join("resources/derivatives").join(p));
        let edited = [drawn("1/1A2B_1_105_c.jpeg"), drawn("1/1A2B_1_102_o.jpeg")];
        let small = drawn("masters/1/1A2B_4_5005_c.jpeg");
        assert_eq!(
            apple_photos_pictures(lib, "1", "1A2B", Size::Thumb),
            [edited.to_vec(), vec![small.clone(), ApplePicture::Original]].concat()
        );
        assert_eq!(
            apple_photos_pictures(lib, "1", "1A2B", Size::Full),
            [edited.to_vec(), vec![ApplePicture::Original, small]].concat()
        );
    }

    #[test]
    fn strum_and_serde_agree() {
        for s in Size::VARIANTS {
            let via_serde: Size = serde_json::from_value(serde_json::json!(s.as_str())).unwrap();
            assert_eq!(via_serde, *s);
            assert_eq!(s.as_str().parse::<Size>().unwrap(), *s);
        }
    }

    #[test]
    fn a_thumbnail_is_the_smallest_size_big_enough() {
        let levels = [
            Level {
                level: 1,
                long_edge: 320,
            },
            Level {
                level: 2,
                long_edge: 756,
            },
            Level {
                level: 3,
                long_edge: 1512,
            },
        ];
        assert_eq!(pick(&levels, Size::Thumb).map(|l| l.level), Some(1));
        assert_eq!(pick(&levels, Size::Full).map(|l| l.level), Some(3));
        let small = [Level {
            level: 1,
            long_edge: 112,
        }];
        assert_eq!(pick(&small, Size::Thumb).map(|l| l.level), Some(1));
        assert_eq!(pick(&[], Size::Full), None);
    }

    #[test]
    fn the_type_comes_from_the_bytes() {
        assert_eq!(sniff(b"\xFF\xD8\xFF\xE0"), Some("image/jpeg"));
        assert_eq!(sniff(b"\0\0\0\x18ftypqt  \0\0"), Some("video/quicktime"));
        assert_eq!(sniff(b"\0\0\0\x18ftypheic\0\0"), Some("image/heic"));
        assert!(!drawable("image/heic"));
        assert_eq!(sniff(b"II*\0"), None, "a TIFF or a RAW is not drawn");
    }

    #[test]
    fn an_original_moved_with_its_catalog_is_found_beside_it() {
        assert_eq!(
            original_candidates(
                Some("/old/disk/a.jpg"),
                Some("../../photos/a.jpg"),
                Some(Path::new("/lib/cat/c.lrcat"))
            ),
            [
                PathBuf::from("/old/disk/a.jpg"),
                PathBuf::from("/lib/cat/../../photos/a.jpg")
            ]
        );
    }

    #[test]
    fn a_single_byte_range_is_served_and_others_are_not() {
        assert_eq!(byte_range(Some("bytes=0-99"), 1000), Some((0, 99)));
        assert_eq!(byte_range(Some("bytes=900-"), 1000), Some((900, 999)));
        assert_eq!(byte_range(Some("bytes=-100"), 1000), Some((900, 999)));
        assert_eq!(byte_range(Some("bytes=0-5000"), 1000), Some((0, 999)));
        assert_eq!(byte_range(Some("bytes=0-1,5-6"), 1000), None);
        assert_eq!(byte_range(Some("bytes=2000-"), 1000), None);
        assert_eq!(byte_range(None, 1000), None);
    }

    fn segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, marker];
        s.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(payload);
        s
    }

    /// The markers before the image data, and the Orientation an EXIF
    /// segment among them holds.
    fn read_back(jpeg: &[u8]) -> (Vec<u8>, Option<u16>) {
        let (mut markers, mut orientation, mut at) = (Vec::new(), None, 2);
        while jpeg[at + 1] != 0xDA {
            let len = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
            let seg = &jpeg[at..at + 2 + len];
            markers.push(seg[1]);
            if seg[1] == 0xE1 && &seg[4..10] == b"Exif\0\0" {
                let tiff = &seg[10..];
                assert_eq!(&tiff[..2], b"MM");
                assert_eq!(u16::from_be_bytes([tiff[10], tiff[11]]), 0x0112);
                orientation = Some(u16::from_be_bytes([tiff[18], tiff[19]]));
            }
            at += 2 + len;
        }
        (markers, orientation)
    }

    /// A turned photo's preview was drawn as stored, on its side: the
    /// served picture has to say how to turn it.
    #[test]
    fn a_turned_preview_carries_its_orientation() {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend(segment(0xE0, b"JFIF\0\x01\x02"));
        jpeg.extend(segment(0xE1, b"Exif\0\0MM\0\x2A\0\0\0\x08\0\0"));
        jpeg.extend(segment(0xE1, b"http://ns.adobe.com/xap/1.0/\0<x/>"));
        jpeg.extend(segment(0xDB, &[0; 4]));
        let scan = [0xFF, 0xDA, 0x00, 0x02, 0x12, 0x34, 0xFF, 0xD9];
        jpeg.extend(scan);

        let out = with_orientation(&jpeg, 6).unwrap();
        let (markers, orientation) = read_back(&out);
        assert_eq!(markers, vec![0xE0, 0xE1, 0xE1, 0xDB]);
        assert_eq!(orientation, Some(6));
        assert!(out.ends_with(&scan));

        assert_eq!(with_orientation(b"not a jpeg", 6), None);
        assert_eq!(with_orientation(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00], 6), None);
    }
}
