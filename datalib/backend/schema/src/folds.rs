// The folds a page draws itself: which of its sections are inside a
// `<details>`, with the class and summary it is drawn with, so the viewer
// draws the fold around the pieces in it rather than reading it back out of
// their markup. A chat's folds are layout, worked out when it is read, and
// are not here. Held by the render store alone.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// One section inside a fold. A row with a `class` is the first in it,
/// drawn `<details class="{class}">` with `summary` as its `<summary>`; one
/// without is in the same fold as the section before it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "folds", primary_key = "document_uuid, order_key")]
pub struct FoldRow {
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The section, by its `sections.order_key`.
    #[col(sql = "TEXT")]
    pub order_key: String,
    #[col(sql = "TEXT")]
    pub class: Option<String>,
    /// Plain text, escaped where it is drawn.
    #[col(sql = "TEXT")]
    pub summary: Option<String>,
}
