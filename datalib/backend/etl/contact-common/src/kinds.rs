//! The kinds of row and data node more than one source writes through this
//! crate (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

/// A person's card, from an address book, Facebook's friends or
/// LinkedIn's connections alike.
pub const CONTACT: Kind = Kind::new("Contact");

/// The place under a source, or under one of its workspaces, that holds a
/// card for each person the source lists: LinkedIn's connections,
/// Facebook's friends.
pub const PEOPLE: Kind = Kind::new("People");
