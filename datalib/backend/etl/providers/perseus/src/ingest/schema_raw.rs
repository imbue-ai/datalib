//! Raw-store schema for the `perseus` provider.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::doltlite_raw::Migration;
use datalib_etl_macros::CasEdgeRow;

pub const PERSEUS_FILES: &str = "perseus_files";

/// One TEI file, by its file name (`name`), which is all that tells two
/// apart: `owner_id` is always `""`. Its bytes are in the blob store
/// beside this one, under `blake3`.
#[derive(Debug, Clone, PartialEq, Eq, CasEdgeRow)]
#[cas_edge_row(table = "perseus_files", owner_index = false)]
pub struct PerseusFileRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

impl PerseusFileRow {
    pub fn new(name: &str, blake3: String) -> Self {
        Self {
            id: Self::pk_recipe("", name),
            owner_id: String::new(),
            name: name.to_string(),
            blake3: Some(blake3),
        }
    }
}

pub const LADDER: &[Migration] = &[];

pub fn full_ddl() -> Vec<String> {
    let mut out = PerseusFileRow::all_ddl();
    out.push(datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string());
    out
}
