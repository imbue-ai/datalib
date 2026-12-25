// What every table and column of a render store holds, kept as rows in the
// store itself: doltlite drops the comments of a `CREATE TABLE`, and whoever
// opens the file has no code to read. The rows come from the `SAYS` of each
// table's `PortableTable`; `etl/organize` writes those of its own tables.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What each table and each column of this store holds, in words. Start
/// here: `SELECT * FROM data_dictionary WHERE column_name = '*'` lists the
/// tables. It is for whoever reads the store; Datalib itself never reads it.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    PortableTable,
    sqlx::FromRow,
)]
#[portable_table(table = "data_dictionary", primary_key = "table_name, column_name")]
pub struct MeaningRow {
    /// A table of this store.
    #[col(sql = "TEXT")]
    pub table_name: String,
    /// One of its columns, or `*` for the table as a whole.
    #[col(sql = "TEXT")]
    pub column_name: String,
    /// What it holds.
    #[col(sql = "TEXT")]
    pub meaning: String,
}

/// A table's name, and what it (`*`) and each of its columns hold.
pub type Says = (&'static str, &'static [(&'static str, &'static str)]);

/// The rows that say `said`.
pub fn rows(said: impl IntoIterator<Item = Says>) -> Vec<MeaningRow> {
    let of = |(table, columns): Says| {
        columns.iter().map(move |(column, meaning)| MeaningRow {
            table_name: table.to_string(),
            column_name: column.to_string(),
            meaning: meaning.to_string(),
        })
    };
    said.into_iter().flat_map(of).collect()
}
