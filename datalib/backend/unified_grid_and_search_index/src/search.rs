//! The row shape a search returns, built from `datalib_nodes` by
//! `dolt_repo::search_row_from`. Rendered markdown is never parsed back:
//! a search reads the grid index's `datalib_nodes` table, which is plain SQLite.

use serde::{Deserialize, Serialize};

/// Someone a conversation is named after: their handle, else the name
/// shown; the name this conversation knows a handle by; and how many of
/// its messages they wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SubjectPerson {
    pub value: String,
    pub name: Option<String>,
    pub items: i64,
}

/// A node above a row: its name, its kind, and the key that finds it
/// (`channel`, `project`, …), where its kind has one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct AboveNode {
    pub uuid: String,
    pub name: Option<String>,
    pub kind: String,
    pub search_key: Option<String>,
}

/// Where a quote is in what the render store keeps, and none of its words:
/// it goes into a card's address, which saved tabs and the run log keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuotedAt {
    /// The item it is of, or the node `chunk` counts from.
    pub node: String,
    /// The chunk it is of; all that the item says when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk: Option<ChunkAt>,
    /// The byte of that text it starts at.
    pub from: u32,
    /// The start of the BLAKE3 of its words, which are quoted only while
    /// they are the same.
    pub hash: String,
}

/// A chunk of the search index's (`datalib_search_index::Chunk`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChunkAt {
    pub start: u32,
    pub end: u32,
    pub first_section: u32,
    pub last_section: u32,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct SearchRow {
    /// Stable per-row identifier; equals the `uuid` column of `datalib_nodes`.
    pub uuid: String,
    /// The uuid of the document this row is in, its own `is_document` row. The UI
    /// opens it by this when the row is clicked
    /// (`/applet/unified_grid_and_search_index/doc/{document_uuid}`).
    pub document_uuid: Option<String>,
    /// The Contents cell: the row's `preview`, or for a free-text hit the
    /// words the search matched.
    pub snippet: String,
    /// Where `snippet` was quoted from, when that is further into the row
    /// than its opening words, so what opens the row can open it there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quoted_at: Option<QuotedAt>,
    pub sender: String,
    /// Null when the row has no source-side timestamp (e.g. contacts
    /// without a `REV:` field, or any row whose underlying entity isn't
    /// event-shaped). See data_architecture_parse_and_render.md
    /// §"Entities without a time-shape".
    pub created_at: Option<String>,
    /// When the thing last changed, where the source says; null for a
    /// row not known to have changed since `created_at`.
    pub modified_at: Option<String>,
    /// When it last changed at its source: `modified_at`, else
    /// `created_at`, unless the provider knows better. What the grid's
    /// newest-first order sorts on.
    pub touched_at: Option<String>,
    /// True on the row that is a whole rendered document, false on a
    /// row inside one. `is:document` in the search bar.
    pub is_document: bool,
    /// The row's own name, where it is a named thing: a document, a
    /// channel, a folder. `None` on a row inside a document.
    pub name: Option<String>,
    /// The nodes above the row, top first, ending at the document it is
    /// inside: a message's workspace, channel and thread, a file's
    /// folders. Read beside the row up its nodes' `parent_uuid`, its
    /// document from the document's row; never stored on it.
    pub above: Vec<AboveNode>,
    /// The nearest of `above`: what the In cell's Keep only keeps the rows
    /// under (`under:`).
    pub above_uuid: Option<String>,
    /// The In cell: `above` as chips, each named by its `datalib:node`
    /// URI. Resolved by the applet; never read from the index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub above_ref: Vec<datalib_columns::Identity>,
    /// The provider's human label ("Slack", "Claude") — a property of
    /// the source *type*, not of the configured source. Two Slack
    /// workspaces both say "Slack" here; `source_id` is what tells them
    /// apart.
    pub source: String,
    /// The `datalib_nodes.provider` tag behind `source` (`slack`, `claude`).
    pub provider: String,
    /// `source_id`, resolved for the grid's Source column: the group's
    /// name rather than its id, led by the configured source's own mark
    /// (Gmail, not Mail). Filled by the applet, which reads the config;
    /// absent from a repo's raw answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<datalib_columns::Identity>,
    /// The **id** of the configured source this row is filed under: the
    /// group's directory under the data root (`datalib_nodes.source_id`).
    /// Empty when the row carries none.
    ///
    /// Never the group's display name. The grid's "Source" column shows
    /// the name, resolved client-side from the config; this is what it
    /// resolves *from*, and what a `source:` filter matches.
    pub source_id: String,
    pub kind: String,
    /// The author as the source showed them.
    pub author: String,
    /// The author's handle where the source has one; what the Author
    /// cell resolves. Beside `author` rather than instead of it, as
    /// `source_ref` sits beside `source`.
    pub author_handle: Option<String>,
    /// The Author cell: the handle as a URI for its id, `author` for its
    /// label, the handle kind's mark. Resolved by the applet from the two
    /// fields above; never read from the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_ref: Option<datalib_columns::Identity>,
    /// On a contact's own row, who it is about: the row's name, set where
    /// `contact_records` holds a card for its document; `None` elsewhere.
    pub contact: Option<String>,
    /// A contact's first email address and phone number, as written.
    pub email: Option<String>,
    pub phone: Option<String>,
    /// Every handle the index holds for the contact a contact's own row
    /// is about (`contact_record_handles`), in handle order; what the
    /// Contact cell falls back on when neither the address nor the
    /// number makes one. Read beside the row; empty on any other row.
    #[serde(skip)]
    pub contact_handles: Vec<String>,
    /// On a contact's own row, its page, where the contact is a person
    /// rather than a group: what names them when no handle does. Read
    /// beside the row, as `contact_handles` is.
    #[serde(skip)]
    pub contact_page: Option<String>,
    /// The Contact cell: `contact` for its label, and where the contact
    /// has an address or a number that makes a handle, that handle as a
    /// URI for its id. Resolved by the applet; never read from the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_ref: Option<datalib_columns::Identity>,
    /// On a conversation's own row, who it is named after when it has no
    /// name of its own (`subject` terms on its row), the most active
    /// first. Read beside the row; empty on any other row.
    #[serde(skip)]
    pub subject_people: Vec<SubjectPerson>,
    /// The Name cell: the row's own name. On a contact's own row its
    /// Contact chip; on a conversation named by its people, a chip for
    /// each; on a document's row its chip; on a node's its name. Empty on
    /// a row inside a document. Resolved by the applet; never read from
    /// the index.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name_ref: Vec<datalib_columns::Identity>,
    /// What a `from:` term names this row's author by: the handle where
    /// there is one, else the name shown. What the Author cell's Keep
    /// only writes. Resolved by the applet; never read from the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_term: Option<String>,
    /// Public URL for the row's source artifact (Slack permalink,
    /// LinkedIn post, …); empty when the producer set none. The grid's
    /// "Open source" action follows it.
    pub source_url: String,
    /// The upstream's own id for this entity, verbatim from the
    /// `upstream_id` datalib_nodes column. Empty when the producer
    /// didn't set one (a provider not yet ported onto `datalib_id`).
    pub upstream_id: String,
    /// What sort of upstream thing the row is, in the provider's own
    /// vocabulary (`"conversation"`, `"tool_use"`, `"pr"`). Empty when
    /// the producer didn't set one. Disambiguates
    /// `upstream_id` — a bare `12345` is ambiguous between a
    /// GitHub review and a review comment.
    pub upstream_entity_kind: String,
    /// Bytes on disk for the thing this row describes — a measured
    /// file or store, a sized artifact. `None` for a row that has no
    /// meaningful size, which is most of them.
    pub size_bytes: Option<i64>,
    /// How many things this row counts — rows in a measured table,
    /// pages in a PDF. `None` for a row that is a single thing.
    pub item_count: Option<i64>,
    /// When a sync first found it deleted at its source, for one kept
    /// here; `None` for what is still there.
    pub deleted_upstream_at_utc: Option<String>,
    /// How the row differs between the two commits its diff group
    /// compares (`datalib_schema::diff_status::DiffStatus`). `None` on
    /// every real source's rows — the one thing that says a row is
    /// from a diff tree.
    pub diff_status: Option<String>,
    /// For a modified row, the columns that differ, `|`-joined.
    pub diff_changed_columns: Option<String>,
    /// The row's picture, as a `datalib:photo/…` name; `None` on a row
    /// with none of its own.
    pub image: Option<String>,
    /// On a problem's own row: `error` or `warning`, what went wrong as
    /// its writer names it, and the step that found it. Read beside the
    /// row from `problem_nodes`; `None` on any other.
    pub severity: Option<String>,
    pub code: Option<String>,
    pub step_id: Option<String>,
    /// On a problem's own row, `yes` or `no`: whether a person muted it,
    /// and for one they did, a chip saying who and when. Filled by the
    /// applet, which reads the mutes; `None` on any other row.
    pub muted: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub muted_chip: Vec<datalib_columns::Chip>,
    /// Rank score for this row, when the search ranked its free text.
    /// `None` for a query of structured terms alone. Surfaced to the UI as
    /// a sortable "Score" column.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// The row's `datalib:node/…` name, which opens its page at it. Filled
    /// by the applet; `None` for a row with no rendered page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}
