//! The kinds of row and data node more than one source writes through this
//! crate (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

/// A person's card, from an address book, Facebook's friends or
/// LinkedIn's connections alike.
pub const CONTACT: Kind = Kind::new("Contact");
