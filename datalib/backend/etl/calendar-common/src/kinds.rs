//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

pub const CALENDAR: Kind = Kind::new("Calendar").found_by(NodeKey::Calendar);

pub const EVENT: Kind = Kind::new("Event");
pub const RECURRING_EVENT: Kind = Kind::new("Recurring Event");
pub const CHANGED_OCCURRENCE: Kind = Kind::new("Changed Occurrence");
