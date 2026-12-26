// What only a problem's row has: how bad it is, what went wrong and which
// step found it. The rest of a problem is its `datalib_nodes` row, whose
// uuid this shares (`docs/dev/datalib_nodes.md` §"What only one kind of row
// has"). In every render store and in the grid index.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// Something that went wrong with a record or a document. Each problem is a
/// node too: its words are its `datalib_nodes` row, and this row has the
/// rest. Its `parent_uuid` there is what it is about: a node of this store,
/// or the source or the step, whose nodes only the grid index has.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, PortableTable, sqlx::FromRow,
)]
#[portable_table(
    table = "problem_nodes",
    primary_key = "uuid",
    // Only the grid index has them: what a source's copy is replaced by,
    // and what each search key reads. The first holds every column a
    // count of problems groups by, so the count reads it alone.
    index = "problem_nodes_by_source:source_id,step_id,severity,code,uuid",
    index = "problem_nodes_by_severity:severity,uuid",
    index = "problem_nodes_by_code:code,uuid",
    index = "problem_nodes_by_step:step_id,uuid"
)]
pub struct ProblemNodeRow {
    /// The problem's node, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub uuid: String,
    /// The source, as in `datalib_nodes.source_id`.
    #[col(sql = "TEXT")]
    pub source_id: String,
    /// What it was found in: a document's uuid, or a raw row as
    /// `<table>:<id>`.
    ///
    /// Reading that again writes its problems anew.
    #[col(sql = "TEXT")]
    pub scope_key: String,
    /// `error` or `warning`.
    ///
    /// `datalib_etl_render::problem::Severity`.
    #[col(sql = "TEXT")]
    pub severity: String,
    /// What went wrong, as the writer names it: `render_failed`.
    #[col(sql = "TEXT")]
    pub code: String,
    /// The step that found it: `slack/render_markdown`.
    #[col(sql = "TEXT")]
    pub step_id: String,
}
