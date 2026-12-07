//! A Lightroom Classic catalog's own previews: which render `previews.db`
//! says is current for a photo, the sizes it was drawn at, how to turn its
//! pixels, and the JPEG of one size. The photos applet draws them, and
//! `embed_images` embeds them. Where Lightroom keeps them:
//! `etl/providers/lightroom/INGEST.md` § "The previews".

mod read;

use std::path::{Path, PathBuf};

pub use read::{bytes, current_render, Previews};

/// One size of a render, as `previews.db`'s `PyramidLevel` lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Level {
    pub level: i64,
    pub long_edge: i64,
}

/// The render `previews.db` names current for one photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Render {
    /// The catalog's `Previews.lrdata`.
    pub dir: PathBuf,
    /// The photo's file, as Lightroom names it: upper-case.
    pub uuid: String,
    /// The render: Lightroom gives each edit's previews a new one.
    pub digest: String,
    pub levels: Vec<Level>,
    /// How to turn the stored pixels to show them, Lightroom's code
    /// ([`exif_orientation`]); `None` where `previews.db` says nothing.
    pub orientation: Option<String>,
}

/// A catalog's previews: `<name> Previews.lrdata` beside `<name>.lrcat`.
pub fn previews_dir(catalog: &Path) -> Option<PathBuf> {
    let stem = catalog.file_stem()?.to_str()?;
    Some(catalog.with_file_name(format!("{stem} Previews.lrdata")))
}

/// Lightroom's file uuids are upper-case; its digests lower-case hex.
fn valid_uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
        })
}

fn valid_digest(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The smallest size at least `long_edge` across, else the largest there
/// is; `None` for a render with no sizes.
pub fn smallest_at_least(levels: &[Level], long_edge: i64) -> Option<Level> {
    levels
        .iter()
        .filter(|l| l.long_edge >= long_edge)
        .min_by_key(|l| l.long_edge)
        .or_else(|| levels.iter().max_by_key(|l| l.long_edge))
        .copied()
}

/// The largest size of a render.
pub fn largest(levels: &[Level]) -> Option<Level> {
    levels.iter().max_by_key(|l| l.long_edge).copied()
}

/// `<a>/<abcd>/<uuid>-<digest>`, the stem both preview formats share.
/// `None` for a uuid or digest not shaped as Lightroom writes them, so
/// nothing from a database becomes a path unchecked.
fn stem(dir: &Path, uuid: &str, digest: &str) -> Option<PathBuf> {
    (valid_uuid(uuid) && valid_digest(digest)).then(|| {
        dir.join(&uuid[..1])
            .join(&uuid[..4])
            .join(format!("{uuid}-{digest}"))
    })
}

/// A newer catalog's previews: one JPEG per size, named for its long edge.
fn loose_file(dir: &Path, uuid: &str, digest: &str, long_edge: i64) -> Option<PathBuf> {
    let stem = stem(dir, uuid, digest)?;
    let name = format!("{}_{long_edge}", stem.file_name()?.to_str()?);
    Some(stem.with_file_name(name))
}

/// An older catalog's previews: every size in one `.lrprev`.
fn lrprev_file(dir: &Path, uuid: &str, digest: &str) -> Option<PathBuf> {
    let stem = stem(dir, uuid, digest)?;
    let name = format!("{}.lrprev", stem.file_name()?.to_str()?);
    Some(stem.with_file_name(name))
}

/// The JPEG of `level` inside an `.lrprev`: a run of sections, each a
/// 32-byte header — `AgHg`, the header's length (u16), a version and a
/// kind byte, the data's length and the padding's (u64 each, big-endian),
/// and a name such as `level_3` — then the data, then the padding.
fn lrprev_level(bytes: &[u8], level: i64) -> Option<&[u8]> {
    let want = format!("level_{level}");
    let mut at = 0usize;
    while at < bytes.len() {
        let head = bytes.get(at..at + 24)?;
        if &head[..4] != b"AgHg" {
            return None;
        }
        let head_len = u16::from_be_bytes([head[4], head[5]]) as usize;
        let data_len = usize::try_from(u64::from_be_bytes(head[8..16].try_into().ok()?)).ok()?;
        let pad_len = usize::try_from(u64::from_be_bytes(head[16..24].try_into().ok()?)).ok()?;
        let name = bytes.get(at + 24..at + head_len)?;
        let name = name.split(|b| *b == 0).next()?;
        let data_at = at.checked_add(head_len)?;
        let data = bytes.get(data_at..data_at.checked_add(data_len)?)?;
        if name == want.as_bytes() {
            return Some(data);
        }
        at = data_at.checked_add(data_len)?.checked_add(pad_len)?;
    }
    None
}

/// EXIF's Orientation for a Lightroom orientation code, which names the
/// stored picture's corners, clockwise from `A` at its top left, that
/// the shown picture's top edge runs between. `AB` is upright; a code
/// read backwards (`BA`) is the same turn, mirrored. `None` for a code
/// this does not know.
///
/// A preview's pixels are stored unturned and `previews.db` says how to
/// show them. `BC` is the commonest turn in a real library, as a
/// camera's commonest portrait (EXIF 6) would be, and a `BC` preview drawn
/// as stored lies on its side, its top to the left. The mirrored codes
/// are a handful of photos in that library and not yet seen drawn.
pub fn exif_orientation(code: &str) -> Option<u16> {
    Some(match code {
        "AB" => 1,
        "BA" => 2,
        "CD" => 3,
        "DC" => 4,
        "AD" => 5,
        "BC" => 6,
        "CB" => 7,
        "DA" => 8,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "90A53874-ACC1-45EE-A843-81BFFE893F0A";
    const DIGEST: &str = "3219a2e16918837c891ac13b27c31f04";

    #[test]
    fn previews_sit_beside_their_catalog() {
        assert_eq!(
            previews_dir(Path::new("/Pictures/Ship Log.lrcat")),
            Some(PathBuf::from("/Pictures/Ship Log Previews.lrdata"))
        );
    }

    /// The file names catalog 03 holds, and nothing a database row could
    /// smuggle a path through.
    #[test]
    fn a_preview_is_named_for_its_file_render_and_size() {
        let dir = Path::new("/p");
        assert_eq!(
            loose_file(dir, UUID, DIGEST, 1512),
            Some(PathBuf::from(format!("/p/9/90A5/{UUID}-{DIGEST}_1512")))
        );
        assert_eq!(
            lrprev_file(dir, UUID, DIGEST),
            Some(PathBuf::from(format!("/p/9/90A5/{UUID}-{DIGEST}.lrprev")))
        );
        assert_eq!(loose_file(dir, "../../etc/passwd", DIGEST, 1), None);
        assert_eq!(loose_file(dir, UUID, "../x", 1), None);
        assert_eq!(loose_file(dir, &UUID.to_lowercase(), DIGEST, 1), None);
    }

    #[test]
    fn a_size_is_the_smallest_big_enough_else_the_largest() {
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
        let at_least = |edge| smallest_at_least(&levels, edge).map(|l| l.level);
        assert_eq!(at_least(320), Some(1));
        assert_eq!(at_least(321), Some(2));
        assert_eq!(at_least(1024), Some(3));
        assert_eq!(at_least(4000), Some(3));
        assert_eq!(largest(&levels).map(|l| l.level), Some(3));
        assert_eq!(smallest_at_least(&[], 1), None);
        assert_eq!(largest(&[]), None);
    }

    fn section(name: &str, data: &[u8], pad: usize) -> Vec<u8> {
        let mut out = b"AgHg".to_vec();
        out.extend(32u16.to_be_bytes());
        out.extend([1, 0]);
        out.extend((data.len() as u64).to_be_bytes());
        out.extend((pad as u64).to_be_bytes());
        let mut field = name.as_bytes().to_vec();
        field.resize(8, 0);
        out.extend(field);
        out.extend(data);
        out.extend(vec![0; pad]);
        out
    }

    /// The layout of a real `.lrprev` from 2020: a `header` section of
    /// Lua text, then one JPEG section per level, each padded.
    #[test]
    fn reads_one_level_out_of_an_lrprev() {
        let mut file = section("header", b"pyramid = {}", 11);
        file.extend(section("level_1", b"\xFF\xD8\xFFsmall", 6));
        file.extend(section("level_2", b"\xFF\xD8\xFFlarger", 0));
        assert_eq!(lrprev_level(&file, 2), Some(&b"\xFF\xD8\xFFlarger"[..]));
        assert_eq!(lrprev_level(&file, 1), Some(&b"\xFF\xD8\xFFsmall"[..]));
        assert_eq!(lrprev_level(&file, 3), None);
        assert_eq!(lrprev_level(&file[..40], 2), None, "a cut file is no level");
        assert_eq!(lrprev_level(b"not a preview at all", 1), None);
    }

    #[test]
    fn every_lightroom_turn_has_an_exif_orientation() {
        let codes = ["AB", "BA", "CD", "DC", "AD", "BC", "CB", "DA"];
        let mut seen: Vec<u16> = codes.iter().map(|c| exif_orientation(c).unwrap()).collect();
        seen.sort_unstable();
        assert_eq!(seen, (1..=8).collect::<Vec<_>>());
        assert_eq!(exif_orientation("AB"), Some(1));
        assert_eq!(exif_orientation("BC"), Some(6));
        assert_eq!(exif_orientation("DA"), Some(8));
        assert_eq!(exif_orientation("XY"), None);
    }
}
