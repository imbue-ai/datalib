//! `gpx` — the download half: scan a folder for GPX files and record what
//! names each one. The files stay where they are; their waypoints and
//! where their tracks went are read by `datalib_etl_gpx_render`.

pub mod gpx;
pub mod ingest;
pub mod processor;
