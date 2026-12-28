//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

// The UI opens these in its track view (`TRACK_KINDS`, `ui/src/cards/nodeViews.ts`).
pub const GPX_FILE: Kind = Kind::new("GPX File");
pub const GPX_ROUTE: Kind = Kind::new("GPX Route");
pub const GPX_SEGMENT: Kind = Kind::new("GPX Segment");
pub const GPX_TRACK: Kind = Kind::new("GPX Track");
pub const GPX_WAYPOINT: Kind = Kind::new("GPX Waypoint");
