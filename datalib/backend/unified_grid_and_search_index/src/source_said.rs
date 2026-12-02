//! What the sources said of a thing that a person's annotations say too:
//! the labels, keywords, stars and pick each source gave its rows, read
//! off the search terms, so the Annotations card can draw a source's own
//! beside what the person said (`datalib_annotations`). A source's is the
//! source's: nothing here writes anything.

use datalib_schema::search_terms::SearchTermKind;
use datalib_sql::{sql, Sql};
use serde::Serialize;

/// The kinds of term that say what an annotation says.
pub const KINDS: &[SearchTermKind] = &[
    SearchTermKind::Label,
    SearchTermKind::Keyword,
    SearchTermKind::Rating,
    SearchTermKind::Pick,
];

/// One thing a source said, each once per source: its kind's name
/// (`label`, `keyword`, `rating`, `pick`) and value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceSaid {
    pub kind: &'static str,
    pub value: String,
    pub source_id: String,
}

/// The terms of [`KINDS`] on every row of the documents bound as `?1` and
/// on the rows bound as `?2`, each a JSON array of uuids; the kinds' codes
/// are bound as `?3`.
pub const SOURCE_SAID_SQL: Sql = sql!(
    "unified_grid_and_search_index.list_said_by_sources",
    "SELECT DISTINCT t.kind, v.value, g.source_id FROM grid_rows g \
       JOIN terms t INDEXED BY terms_by_row ON t.row_id = g.rowid \
       JOIN vals v ON v.val_id = t.val_id \
      WHERE (g.conversation_uuid IN (SELECT value FROM json_each(?1)) \
             OR g.uuid IN (SELECT value FROM json_each(?2))) \
        AND t.kind IN (SELECT value FROM json_each(?3)) \
      ORDER BY g.source_id, t.kind, v.value"
);

/// A row [`SOURCE_SAID_SQL`] answered, by its kind's code; `None` for a
/// code this build does not know.
pub fn said_of(kind: i64, value: String, source_id: String) -> Option<SourceSaid> {
    Some(SourceSaid {
        kind: SearchTermKind::from_code(kind)?.as_str(),
        value,
        source_id,
    })
}

/// [`KINDS`]' codes, as [`SOURCE_SAID_SQL`] binds them.
pub fn kind_codes() -> String {
    serde_json::Value::from(KINDS.iter().map(|k| k.code()).collect::<Vec<_>>()).to_string()
}
