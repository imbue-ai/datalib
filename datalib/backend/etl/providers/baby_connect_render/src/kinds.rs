//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const CHILD: Kind = Kind::new("Child");

/// An entry whose category this build does not know. A known category is
/// a kind of its own, named in `categories::label`.
pub const ENTRY: Kind = Kind::new("Entry");

/// The kind of an entry of category `cat`.
pub fn of_category(cat: Option<i64>) -> Kind {
    cat.and_then(crate::categories::label)
        .map_or(ENTRY, Kind::new)
}
