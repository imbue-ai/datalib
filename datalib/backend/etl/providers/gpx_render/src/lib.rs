//! The render half of the `gpx` provider: each recording as a document,
//! its waypoints as nodes in it, where and when it went as cells of the
//! globe, and the folders its files are in (TRANSLATE.md). The download
//! half is [`datalib_etl_gpx`].

pub mod document;
pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
pub mod track;
