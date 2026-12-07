//! The keys that keep a node of the tree and every row under it, however
//! deep: `datalib_node_id:<uuid>` names the node (`notion_page:` is the
//! same key, kept because people type it on a page), `subject:<name>` a
//! document by its name, and `channel:`, `project:`, `org:`,
//! `account:` and `calendar:` a node of a kind that key finds (`datalib_schema::kinds::NodeKey`). Every node is a grid row and
//! every other row's parent is a node, so the rows under the nodes a key
//! starts from are those nodes' own rows and every row whose parent is one
//! of them or a node below them.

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
        "datalib_node_id" | "datalib_document_id" | "notion_page" => Some(Under::Id),
        "subject" | "conversation" => Some(Under::Subject),
        "org_name" => Some(Under::Key(NodeKey::Org)),
        _ => NodeKey::parse(key).map(Under::Key),
    }
}

/// The keys, as the search bar names them.
pub fn names() -> impl Iterator<Item = &'static str> {
    ["datalib_node_id", "notion_page", "subject"]
        .into_iter()
        .chain(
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
             WHERE owner_uuid IS NOT NULL AND is_document = 1 \
             AND LOWER(name) LIKE ? ESCAPE '\\' GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20"
        )),
        Under::Key(_) => Some(sql!(
            "unified_grid_and_search_index.count_node_names",
            "SELECT name, count(*) FROM datalib_nodes WHERE owner_uuid IS NOT NULL \
             AND search_key = ? AND LOWER(name) LIKE ? ESCAPE '\\' \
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
            Under::Id => "SELECT uuid FROM datalib_nodes WHERE owner_uuid IS NOT NULL".to_string(),
            Under::Subject => "SELECT uuid FROM datalib_nodes WHERE is_document = 1".to_string(),
            Under::Key(key) => format!(
                "SELECT uuid FROM datalib_nodes WHERE owner_uuid IS NOT NULL AND search_key = '{}'",
                key.as_str()
            ),
        };
        return (walk(&start, "+", negate), Vec::new());
    }
    let (start, bound) = match under {
        Under::Id => ("SELECT ?".to_string(), vec![value.to_string()]),
        Under::Subject => (
            "SELECT uuid FROM datalib_nodes INDEXED BY nodes_containers_by_name \
             WHERE name = ? AND owner_uuid IS NOT NULL AND is_document = 1"
                .to_string(),
            vec![value.to_string()],
        ),
        Under::Key(key) => (
            "SELECT uuid FROM datalib_nodes INDEXED BY nodes_containers_by_name \
             WHERE name = ? AND search_key = ? AND owner_uuid IS NOT NULL"
                .to_string(),
            vec![value.to_string(), key.as_str().to_string()],
        ),
    };
    (walk(&start, "", negate), [bound.clone(), bound].concat())
}

fn walk(start: &str, set: &str, negate: bool) -> String {
    let nodes = format!(
        "WITH RECURSIVE below(uuid) AS ({start} UNION SELECT c.uuid FROM datalib_nodes c \
         INDEXED BY nodes_containers_by_parent JOIN below ON c.parent_uuid = below.uuid \
         WHERE c.owner_uuid IS NOT NULL) \
         SELECT uuid FROM below"
    );
    // A node below the start is a row whose parent is one of the nodes,
    // so only the start is looked up by its own uuid.
    let clause = format!("({set}uuid IN ({start}) OR {set}parent_uuid IN ({nodes}))");
    // A row with no parent compares as null, which is not under the node.
    if negate {
        format!("NOT COALESCE({clause}, 0)")
    } else {
        clause
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every placeholder has its value, the node set read twice.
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
        assert_eq!(key("datalib_document_id"), Some(Under::Id));
        assert_eq!(key("notion_page"), Some(Under::Id));
        assert_eq!(key("project"), Some(Under::Key(NodeKey::Project)));
        assert_eq!(key("org_name"), Some(Under::Key(NodeKey::Org)));
        assert_eq!(key("calendar"), Some(Under::Key(NodeKey::Calendar)));
    }
}
