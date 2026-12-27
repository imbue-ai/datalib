//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const GPX_TRACK: Kind = Kind::new("GPX Track");
pub const GPX_WAYPOINT: Kind = Kind::new("GPX Waypoint");
