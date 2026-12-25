// Directed edges between source and destination anchors. An anchor is
// either a whole document (identified by document_uuid) or a span inside
// one (identified by document_uuid +
// anchor_uuid, where anchor_uuid is the same value emitted by the
// renderer as `data-section-uuid` on the wrapping element). Edges are
// how Datalib records discovered linkages between documents — e.g.
// first-word-of-greek-section ↔ first-word-of-english-section. The table is intentionally generic:
// src and dst are symmetric in shape (both can be whole docs or spans).
// A render that records no edges leaves the table empty.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// A link from one place to another: a reply to the message it answers, a
/// sentence to its translation. Each end is a document, or a node or passage
/// in one.
///
/// Both anchors are described by (document_uuid, anchor_uuid?) where the
/// anchor_uuid is null for whole-document anchors.
#[derive(Debug, Clone, Serialize, Deserialize, PortableTable, sqlx::FromRow)]
#[portable_table(table = "edges", primary_key = "edge_uuid")]
pub struct EdgeRow {
    /// The edge's id, worked out from the two ends and the label, so reading
    /// the source again gives the same one.
    ///
    /// `datalib_id::edge_id` over (src_document_uuid, src_anchor_uuid,
    /// dst_document_uuid, dst_anchor_uuid, label). The document card stamps
    /// it, as `data-edge-id`, on the element its source anchor names (when
    /// src_anchor_uuid is set), so a click resolves back to the edge.
    #[col(sql = "TEXT")]
    pub edge_uuid: String,
    /// The document the edge starts in, a `datalib_nodes.uuid`.
    ///
    /// A re-render of that document replaces its edges, found by this column.
    #[col(sql = "TEXT")]
    pub src_document_uuid: String,
    /// The node in that document it starts at, or a passage its text marks
    /// with this uuid. NULL means the whole document.
    ///
    /// This value MUST match a `data-section-uuid` attribute the renderer
    /// emits in the markdown body (either an existing datalib_node section
    /// anchor, or a sub-section span the renderer wraps specifically for this
    /// edge).
    #[col(sql = "TEXT")]
    pub src_anchor_uuid: Option<String>,
    /// The document it leads to: the same one, or another.
    #[col(sql = "TEXT")]
    pub dst_document_uuid: String,
    /// The node in that document it leads to, or a passage its text marks
    /// with this uuid. NULL means the whole document.
    ///
    /// The UI passes this value as `selectedSectionUuid` so ChatBody.vue
    /// scrolls to and highlights `[data-section-uuid=...]` — the same
    /// mechanism datalib_node clicks already use.
    #[col(sql = "TEXT")]
    pub dst_anchor_uuid: Option<String>,
    /// The words shown for the link, where it has its own (`cross-language`,
    /// `url-target`).
    ///
    /// The document card shows it ahead of the destination's title.
    #[col(sql = "TEXT")]
    pub label: Option<String>,
    /// What the edge means, as a number; `edge_kinds` says the word for each.
    ///
    /// An [`EdgeKind`].
    #[col(sql = "INTEGER")]
    pub kind: i64,
}

/// The words beside `edges.kind`'s numbers, in the grid index and in every
/// render store: one row per [`EdgeKind`], written from the enum each time
/// the store's owner opens it.
pub const EDGE_KINDS_DDL: &str =
    "CREATE TABLE IF NOT EXISTS edge_kinds (kind INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE)";

/// What `edge_kinds` holds, for a store's `data_dictionary`.
pub const EDGE_KINDS_SAYS: crate::data_dictionary::Says = (
    "edge_kinds",
    &[
        (
            "*",
            "The word for each number in `edges.kind`. For whoever reads the store; Datalib knows \
             the numbers.",
        ),
        ("kind", "The number."),
        (
            "name",
            "The word: `link` is one drawn between two places, `reply_to` says the first \
             answers the second.",
        ),
    ],
);

/// What an edge means. Stored as a number, since an index holds one per
/// reply: each variant's number is fixed and never reused, and a number
/// this build does not know parses to `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::IntoStaticStr, strum::VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum EdgeKind {
    /// A link a renderer drew between two places: an edition's chapter
    /// to its counterpart, a sentence to its translation.
    Link = 0,
    /// The source says the item at `src` answers the one at `dst`: a
    /// quote-reply, an email's `In-Reply-To`, a review comment's reply.
    ReplyTo = 1,
}

impl EdgeKind {
    pub fn as_i64(self) -> i64 {
        self as i64
    }

    /// The word for it, as `edge_kinds` spells it.
    pub fn name(self) -> &'static str {
        self.into()
    }

    pub fn parse(n: i64) -> Option<Self> {
        use strum::VariantArray;
        Self::VARIANTS.iter().copied().find(|k| k.as_i64() == n)
    }
}

#[cfg(test)]
mod edge_kind_tests {
    use super::*;

    /// The numbers are on disk in every store: a renumbered variant would
    /// silently change what stored edges mean.
    #[test]
    fn each_edge_kind_keeps_its_number() {
        assert_eq!(EdgeKind::Link.as_i64(), 0);
        assert_eq!(EdgeKind::ReplyTo.as_i64(), 1);
        assert_eq!(EdgeKind::parse(1), Some(EdgeKind::ReplyTo));
        assert_eq!(EdgeKind::parse(99), None);
    }
}
