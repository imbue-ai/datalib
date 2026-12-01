//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;
pub const ADDRESS_BOOK: Kind = Kind::new("Address book");
pub const CONTACT_GROUP: Kind = Kind::new("Contact group");
