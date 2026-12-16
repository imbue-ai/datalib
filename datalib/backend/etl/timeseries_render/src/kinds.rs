//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const SENSOR_DEVICE: Kind = Kind::new("Sensor Device");
pub const SENSOR_TIMESERIES: Kind = Kind::new("Sensor Timeseries");
