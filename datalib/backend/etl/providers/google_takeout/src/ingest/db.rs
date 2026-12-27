//! This provider's raw store: the shared entity store and blob CAS,
//! with no queries of its own.

use super::schema_raw::{full_ddl, LADDER};

pub use datalib_etl::doltlite_raw::db_path_for;

datalib_etl::raw_db!(pub RawDb: CasEntityStore, full_ddl(), LADDER);
