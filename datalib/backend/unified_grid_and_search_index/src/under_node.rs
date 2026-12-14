//! The keys that keep a node of the tree and every row under it, however
//! deep: `under:<uuid>` names the node, `subject:<name>` a
//! document by its name, and `channel:`, `project:`, `org:`,
//! `account:` and `calendar:` a node of a kind that key finds
//! (`datalib_schema::kinds::NodeKey`). Every row is a node, so
//! `under:` takes the uuid of any row; the rows under a node are
//! the node itself, the nodes below it and every row of a document among
//! them ([`walk`]).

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

/// Whether a row is inside a document, as a column of a start: a walk
/// goes on through the rows inside a document only from such a start.
const INSIDE: &str = "document_uuid IS NOT NULL AND document_uuid != uuid";

/// The rows under the nodes `under` and `value` name, as one clause over
/// `datalib_nodes` and the values it binds.
/// `*` starts from every node of the key's sort, so it keeps the rows under
/// any of them; that set is tested against the rows another key reads,
/// never read from (`+`).
pub fn clause(under: Under, value: &str, negate: bool) -> (String, Vec<String>) {
    if value == ANY_VALUE {
        let start = match under {
            Under::Id => {
                format!("SELECT uuid, 0 FROM datalib_nodes WHERE {NOT_INSIDE_A_DOCUMENT}")
            }
            Under::Subject => "SELECT uuid, 0 FROM datalib_nodes WHERE is_document = 1".to_string(),
            Under::Key(key) => format!(
                "SELECT uuid, 0 FROM datalib_nodes \
                 WHERE {NOT_INSIDE_A_DOCUMENT} AND search_key = '{}'",
                key.as_str()
            ),
        };
        return (walk(&start, "+", negate), Vec::new());
    }
    let (start, bound) = match under {
        Under::Id => (
            format!(
                "SELECT uuid, {INSIDE} FROM datalib_nodes \
                 INDEXED BY sqlite_autoindex_datalib_nodes_1 WHERE uuid = ?"
            ),
            vec![value.to_string()],
        ),
        Under::Subject => (
            format!(
                "SELECT uuid, 0 FROM datalib_nodes INDEXED BY nodes_outside_documents_by_name \
                 WHERE name = ? AND {NOT_INSIDE_A_DOCUMENT} AND is_document = 1"
            ),
            vec![value.to_string()],
        ),
        Under::Key(key) => (
            format!(
                "SELECT uuid, 0 FROM datalib_nodes INDEXED BY nodes_outside_documents_by_name \
                 WHERE name = ? AND search_key = ? AND {NOT_INSIDE_A_DOCUMENT}"
            ),
            vec![value.to_string(), key.as_str().to_string()],
        ),
    };
    (walk(&start, "", negate), [bound.clone(), bound].concat())
}

/// The rows at or under the nodes `start` lists, each with whether it is
/// inside a document. Below a node the walk takes its children that are
/// not inside a document, so it reaches every document under a channel
/// without visiting one message, and what is filed under it: an album's
/// photos, a label's threads. Every row of a document it reached is then
/// kept by its `document_uuid`. From a start inside a document (a
/// comment, a section) it takes every child, since those are the rows
/// under it. A filing is written by the document that holds the node it
/// files, so the filing says whether that node is inside a document. `UNION`
/// drops a node reached a second way, so a thread under its account and
/// filed under three labels is walked once.
fn walk(start: &str, set: &str, negate: bool) -> String {
    let below = format!(
        "WITH RECURSIVE below(uuid, inside) AS ({start} \
         UNION SELECT c.uuid, 0 FROM datalib_nodes c \
         INDEXED BY nodes_outside_documents_by_parent JOIN below ON c.parent_uuid = below.uuid \
         WHERE (c.document_uuid IS NULL OR c.document_uuid = c.uuid) \
         UNION SELECT c.uuid, c.document_uuid IS NOT NULL AND c.document_uuid != c.uuid \
         FROM datalib_nodes c INDEXED BY nodes_by_parent \
         JOIN below ON c.parent_uuid = below.uuid WHERE below.inside \
         UNION SELECT f.node_uuid, f.node_uuid != f.document_uuid \
         FROM node_filings f INDEXED BY node_filings_by_under \
         JOIN below ON f.under_uuid = below.uuid) \
         SELECT uuid FROM below"
    );
    let clause = format!("({set}uuid IN ({below}) OR {set}document_uuid IN ({below}))");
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

    /// Every placeholder has its value, the walk read twice.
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
