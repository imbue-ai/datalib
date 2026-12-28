//! What each of this source's uuids is minted from. The entity kinds are
//! part of the recipe, so they never change. An id begins with the time in
//! the key of what it names, so that ids sort by when things were recorded;
//! being in the key, that time moves only when the id would anyway. The rest
//! of the id is a hash of the source, the kind and the whole key, time and
//! place, so two things recorded in the same second have two ids.

use datalib_etl_gpx::gpx::time_in;
use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

const IDS: Minter = Minter::new(IdNamespace::Gpx, RecordStampPrecision::Seconds);

/// A file is the first point in it (`Gpx::key`), so it may be renamed,
/// moved, edited or recorded on, and stay the same one.
pub fn file(source_id: &str, recording: &str) -> Identity {
    IDS.mint(source_id, "file", recording.to_string(), time_in(recording))
}

/// Something in a file: `is` one of [`TRACK`] and those beside it, `key` its
/// own first point. `nth` counts from 0 those of one file that have the same.
pub fn within(
    source_id: &str,
    recording: &str,
    is: &'static str,
    key: &str,
    nth: usize,
) -> Identity {
    let at = time_in(key);
    let key = match nth {
        0 => composite_key(&[recording, key]),
        nth => composite_key(&[recording, key, &nth.to_string()]),
    };
    IDS.mint(source_id, is, key, at)
}

pub const WAYPOINT: &str = "waypoint";
pub const ROUTE: &str = "route";
pub const TRACK: &str = "track";
pub const SEGMENT: &str = "segment";

/// A folder under the source's root, by its path there (`Missions/Borg`).
pub fn folder(source_id: &str, path: &str) -> Identity {
    IDS.mint(source_id, "folder", path.to_string(), None)
}
