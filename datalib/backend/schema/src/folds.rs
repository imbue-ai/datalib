// The folds a page draws itself: which of its sections are inside a
// `<details>`, with the class and summary it is drawn with, so the viewer
// draws the fold around the pieces in it rather than reading it back out of
// their markup. A chat's folds are layout, worked out when it is read, and
// are not here. Held by the render store alone.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// Which parts of a document are drawn folded away until a reader opens them.
/// A row with a `class` starts a fold; one without is in the same fold as the
/// part before it.
///
/// Drawn `<details class="{class}">` with `summary` as its `<summary>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "folds", primary_key = "document_uuid, order_key")]
pub struct FoldRow {
    /// The document.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// The part, by its `sections.order_key`.
    #[col(sql = "TEXT")]
    pub order_key: String,
    /// How the fold is styled; NULL on a row that starts none.
    #[col(sql = "TEXT")]
    pub class: Option<String>,
    /// The line shown while it is folded, as plain text.
    ///
    /// Escaped where it is drawn.
    #[col(sql = "TEXT")]
    pub summary: Option<String>,
}
