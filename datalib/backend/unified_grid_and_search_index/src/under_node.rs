//! The keys that keep a node of the tree and every row under it, however
//! deep: `under:<uuid>` names the node, `subject:<name>` a
//! document by its name, and `channel:`, `project:`, `org:`,
//! `account:` and `calendar:` a node of a kind that key finds
//! (`datalib_schema::kinds::NodeKey`). Every row is a node, so
//! `under:` takes the uuid of any row; the rows under a node are
//! the node itself, the nodes below it and every row of a document among
//! them ([`rows_under`]). The index gives a source's top rows its data,
//! the node the Library names a source by, as their parent, so `under:`
//! its uuid keeps every row of the source, whether or not the index holds
//! a row for it.

use datalib_schema::data_nodes::NOT_INSIDE_A_DOCUMENT;
use datalib_schema::kinds::NodeKey;
use datalib_sql::{sql, Sql};

use crate::db::ANY_VALUE;

/// Which nodes a key starts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Under {
    /// The node of this uuid.
    Id,
    /// The documents of this name.
    Subject,
    /// The nodes of this name whose kind `NodeKey` finds.
    Key(NodeKey),
}

/// The key `key` is, when it is one of these.
pub fn key(key: &str) -> Option<Under> {
    match key {
        "under" => Some(Under::Id),
        "subject" => Some(Under::Subject),
        _ => NodeKey::parse(key).map(Under::Key),
    }
}

/// The keys, as the search bar names them.
pub fn names() -> impl Iterator<Item = &'static str> {
    ["under", "subject"].into_iter().chain(
        <NodeKey as strum::VariantArray>::VARIANTS
            .iter()
            .map(|k| k.as_str()),
    )
}

/// The names of the nodes `under` starts from that hold the `LIKE`
/// pattern bound last, with how many nodes have each, most first: what
/// the search bar suggests. The key, for a `Key`, is bound first.
pub fn names_sql(under: Under) -> Option<Sql> {
    match under {
        Under::Id => None,
        Under::Subject => Some(sql!(
            "unified_grid_and_search_index.count_document_names",
            "SELECT name, count(*) FROM datalib_nodes \
             WHERE is_document = 1 \
             AND LOWER(name) LIKE ? ESCAPE '\\' GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20"
        )),
        Under::Key(_) => Some(sql!(
            "unified_grid_and_search_index.count_node_names",
            "SELECT name, count(*) FROM datalib_nodes \
             WHERE search_key = ? AND LOWER(name) LIKE ? ESCAPE '\\' \
             GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20"
        )),
    }
}

/// The rows under the nodes `under` and `value` name, as one clause over
/// `datalib_nodes` and the values it binds.
/// `*` starts from every node of the key's sort, so it keeps the rows under
/// any of them; that set is tested against the rows another key reads,
/// never read from (`+`).
pub fn clause(under: Under, value: &str, negate: bool) -> (String, Vec<String>) {
    if value == ANY_VALUE {
        let start = match under {
            Under::Id => format!("SELECT uuid FROM datalib_nodes WHERE {NOT_INSIDE_A_DOCUMENT}"),
            Under::Subject => "SELECT uuid FROM datalib_nodes WHERE is_document = 1".to_string(),
            Under::Key(key) => format!(
                "SELECT uuid FROM datalib_nodes \
                 WHERE {NOT_INSIDE_A_DOCUMENT} AND search_key = '{}'",
                key.as_str()
            ),
        };
        return (rows_under(&start, None, "+", negate), Vec::new());
    }
    let (start, bound) = match under {
        Under::Id => ("?".to_string(), vec![value.to_string()]),
        Under::Subject => (
            format!(
                "SELECT uuid FROM datalib_nodes INDEXED BY nodes_outside_documents_by_name \
                 WHERE name = ? AND {NOT_INSIDE_A_DOCUMENT} AND is_document = 1"
            ),
            vec![value.to_string()],
        ),
        Under::Key(key) => (
            format!(
                "SELECT uuid FROM datalib_nodes INDEXED BY nodes_outside_documents_by_name \
                 WHERE name = ? AND search_key = ? AND {NOT_INSIDE_A_DOCUMENT}"
            ),
            vec![value.to_string(), key.as_str().to_string()],
        ),
    };
    // Only a uuid can name a row inside a document.
    let inside = (under == Under::Id).then_some("?");
    let times = if inside.is_some() { 4 } else { 3 };
    (
        rows_under(&start, inside, "", negate),
        std::iter::repeat_n(bound, times).flatten().collect(),
    )
}

/// [`clause`] with a `-`, for a search that walks every row by date. The
/// index it walks has none of the columns the clause reads, and fetching
/// them from the table for each row of a large library takes most of a
/// minute; a set of row ids it can test as it walks. Any other search reads
/// few enough rows that gathering the set first is the slower way.
pub fn left_out_of_a_walk(under: Under, value: &str) -> (String, Vec<String>) {
    let (kept, bound) = clause(under, value, false);
    (
        format!("rowid NOT IN (SELECT rowid FROM datalib_nodes WHERE {kept})"),
        bound,
    )
}

/// The rows at or under the nodes `start` lists. What is not inside a
/// document is read off `node_descendants`, which has every node and
/// document under each node above it, filings and a source's top node
/// included, and every row of a document found there is kept by its
/// `document_uuid`. What is inside a document is reached from the rows of
/// it filed under one of those nodes (an email filed under a label), or
/// from `inside`, a start that names such a row (a comment, a section),
/// and takes every row below it.
fn rows_under(start: &str, inside: Option<&str>, set: &str, negate: bool) -> String {
    let at_or_below =
        format!("SELECT a.node_uuid FROM node_descendants a WHERE a.ancestor_uuid IN ({start})");
    let inside_start = inside.map_or(String::new(), |start| {
        format!(
            "SELECT uuid FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
             WHERE uuid IN ({start}) AND document_uuid IS NOT NULL AND document_uuid != uuid \
             UNION "
        )
    });
    let inside_rows = format!(
        "WITH RECURSIVE inside(uuid) AS ({inside_start}\
         SELECT f.node_uuid FROM node_descendants a \
         JOIN node_filings f INDEXED BY node_filings_by_under ON f.under_uuid = a.node_uuid \
         WHERE a.ancestor_uuid IN ({start}) AND f.node_uuid != f.document_uuid \
         UNION SELECT c.uuid FROM datalib_nodes c INDEXED BY nodes_by_parent \
         JOIN inside ON c.parent_uuid = inside.uuid) \
         SELECT uuid FROM inside"
    );
    let clause = format!(
        "({set}document_uuid IN ({at_or_below}) \
         OR ({set}document_uuid IS NULL AND {set}uuid IN ({at_or_below})) \
         OR {set}uuid IN ({inside_rows}))"
    );
    // A row in no document compares as null, which is not under the node.
    if negate {
        format!("NOT COALESCE({clause}, 0)")
    } else {
        clause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every placeholder has its value, the start read in each arm.
    #[test]
    fn a_clause_binds_each_placeholder() {
        for under in [Under::Id, Under::Subject, Under::Key(NodeKey::Channel)] {
            let (sql, bound) = clause(under, "bridge", false);
            assert_eq!(sql.matches('?').count(), bound.len(), "{sql}");
        }
        let (sql, bound) = clause(Under::Key(NodeKey::Channel), ANY_VALUE, false);
        assert!(
            sql.contains("search_key = 'channel'") && bound.is_empty(),
            "{sql}"
        );
        assert_eq!(key("channel"), Some(Under::Key(NodeKey::Channel)));
        assert_eq!(key("under"), Some(Under::Id));
        assert_eq!(key("node"), None);
        assert_eq!(key("project"), Some(Under::Key(NodeKey::Project)));
        assert_eq!(key("org"), Some(Under::Key(NodeKey::Org)));
        assert_eq!(key("calendar"), Some(Under::Key(NodeKey::Calendar)));
    }
}
