// What each rendered render unit was rendered from: one row per raw row a
// render unit's render asked for, found or not. The reverse of a provider's
// render unit query — a changed raw row names the render units that read it — and
// the deletion record: a render unit whose inputs are gone re-renders to
// nothing, and its documents go with it. See
// docs/dev/data_architecture_parse_and_render.md.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// Which raw rows each render unit (a conversation, a thread, a page) was
/// made from, found or not. Empty in a store that has an `organize_reads`
/// table, which says it there.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(
    table = "render_inputs",
    primary_key = "render_unit_key, input_table, input_id"
)]
pub struct RenderInputRow {
    /// The render unit, as `node_renders.render_unit_key` names it.
    ///
    /// Opaque to the driver; the same string the provider is handed back as a
    /// stale render unit.
    #[col(sql = "TEXT")]
    pub render_unit_key: String,
    /// A table of the raw store.
    #[col(sql = "TEXT")]
    pub input_table: String,
    /// The row's primary key in it as text, the columns of a longer key
    /// joined by `|`.
    ///
    /// In `pragma_table_info` order.
    #[col(sql = "TEXT")]
    pub input_id: String,
}

/// The index the reverse lookup reads through. Beside the derived DDL
/// rather than in it: `PortableTable` emits one `CREATE TABLE` per row
/// type and nothing else.
pub const INDEX_DDL: &str =
    "CREATE INDEX IF NOT EXISTS render_inputs_by_input ON render_inputs (input_table, input_id)";
