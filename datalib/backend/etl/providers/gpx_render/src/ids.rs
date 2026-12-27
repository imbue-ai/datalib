//! What each of this source's uuids is minted from. The entity kinds are
//! part of the recipe, so they never change. None carries a stamp: the
//! time a point was recorded is in its key, to the second.

use datalib_id::{composite_key, IdNamespace, Identity};

fn identity(source_id: &str, entity_kind: &'static str, natural_key: String) -> Identity {
    let gpx = IdNamespace::Gpx;
    Identity::mint(gpx, source_id, None, entity_kind, natural_key, None)
}

/// A file is its first and last point (`Gpx::key`), so it may be renamed,
/// moved or edited in between and stay the same one.
pub fn file(source_id: &str, recording: &str) -> Identity {
    identity(source_id, "file", recording.to_string())
}

/// Something in a file: `is` one of [`TRACK`] and those beside it, `key` its
/// own first and last point, or its one point. `nth` counts from 0 those of
/// one file that have the same.
pub fn within(
    source_id: &str,
    recording: &str,
    is: &'static str,
    key: &str,
    nth: usize,
) -> Identity {
    let key = match nth {
        0 => composite_key(&[recording, key]),
        nth => composite_key(&[recording, key, &nth.to_string()]),
    };
    identity(source_id, is, key)
}

pub const WAYPOINT: &str = "waypoint";
pub const ROUTE: &str = "route";
pub const TRACK: &str = "track";
pub const SEGMENT: &str = "segment";

/// A folder under the source's root, by its path there (`Missions/Borg`).
pub fn folder(source_id: &str, path: &str) -> Identity {
    identity(source_id, "folder", path.to_string())
}
