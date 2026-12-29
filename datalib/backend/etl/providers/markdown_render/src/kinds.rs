//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const NOTE: Kind = Kind::new("Note");
pub use datalib_etl_render::kinds::HEADING;
