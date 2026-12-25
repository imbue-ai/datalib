//! The node a calendar event is ([`EventDocument`]), and a series run
//! forward (`occurrences`). `README.md` has the model, recurring events included.

pub mod kinds;
pub mod occurrences;
pub mod recur;
pub mod render;

pub use render::{calendar_node, Calendar, EventDocument};
