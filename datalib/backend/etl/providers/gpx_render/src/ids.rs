//! What each of this source's uuids is minted from. The entity kinds are
//! part of the recipe, so they never change. None carries a stamp: the
//! time a point was recorded is in its key, to the second.

use datalib_id::{composite_key, IdNamespace, Identity};

fn identity(source_id: &str, entity_kind: &'static str, natural_key: String) -> Identity {
    let gpx = IdNamespace::Gpx;
    Identity::mint(gpx, source_id, None, entity_kind, natural_key, None)
}

/// A recording is its first and last point (`Gpx::key`), so the file may be
/// renamed, moved or edited in between and stay the same one.
pub fn track(source_id: &str, recording: &str) -> Identity {
    identity(source_id, "track", recording.to_string())
}

/// A waypoint is its recording and its own point. `nth` counts from 0 those
/// of one recording at one place and time.
pub fn waypoint(source_id: &str, recording: &str, point: &str, nth: usize) -> Identity {
    let key = match nth {
        0 => composite_key(&[recording, point]),
        nth => composite_key(&[recording, point, &nth.to_string()]),
    };
    identity(source_id, "waypoint", key)
}

/// A folder under the source's root, by its path there (`Missions/Borg`).
pub fn folder(source_id: &str, path: &str) -> Identity {
    identity(source_id, "folder", path.to_string())
}
