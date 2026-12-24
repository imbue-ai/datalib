//! The one event every calendar service is read into ([`Event`]), the
//! document one is drawn as ([`EventDocument`]), and a series run forward
//! (`occurrences`). `README.md` has the model, recurring events included.

pub mod kinds;
pub mod occurrences;
pub mod recur;
pub mod render;
pub mod rrule;
pub mod types;
pub mod when;

pub use render::{calendar_node, Calendar, EventDocument};
pub use types::{Attendee, Event, EventLink, GuestAnswers, Person, QuestionAnswer};
pub use when::EventTime;
