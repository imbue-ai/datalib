//! What is in a GPX file: its points read, what one recording's files hold
//! between them, and the uuids of all of it. The `gpx` source's ingest and
//! render steps and the search applet's track view read a file through this,
//! so that a waypoint on the map is the same node as in the Library.

mod file;
mod holds;
pub mod ids;
pub mod stored;

pub use file::{ends, key, parse, time_in, Fix, Gpx, Line, Waypoint};
pub use holds::{fullest_first, Drawn, Holds, Own, Placed, Segment};
