//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

pub const GARMIN_ACTIVITY: Kind = Kind::new("Garmin Activity");
pub const GARMIN_DAILY_LOG: Kind = Kind::new("Garmin Daily Log");
pub const GARMIN_DAY: Kind = Kind::new("Garmin Day");
pub const GARMIN_DEVICE: Kind = Kind::new("Garmin Device");
pub const GARMIN_METRICS: Kind = Kind::new("Garmin Metrics");
pub const GARMIN_RECORDS: Kind = Kind::new("Garmin Records");
pub const GARMIN_WEIGHT: Kind = Kind::new("Garmin Weight");
pub const GARMIN_RECORD: Kind = Kind::new("Garmin Record");
pub const GARMIN_BADGE: Kind = Kind::new("Garmin Badge");
pub const GARMIN_GEAR: Kind = Kind::new("Garmin Gear");
pub const GARMIN_WORKOUT: Kind = Kind::new("Garmin Workout");
pub const GARMIN_GOAL: Kind = Kind::new("Garmin Goal");
