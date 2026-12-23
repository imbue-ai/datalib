//! The render half of the `baby_connect` provider: one document per child,
//! every entry logged for the child with its note, and their `datalib_nodes`. The download half is
//! [`datalib_etl_baby_connect`]; what becomes what is TRANSLATE.md.

pub mod categories;
pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
pub mod render;
pub mod store;
