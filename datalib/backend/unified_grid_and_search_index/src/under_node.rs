//! The keys that keep a node of the tree and every row under it, however
//! deep: `datalib_node_id:<uuid>` names the node, `subject:<name>` a
//! document by its name, and `channel:<name>` a node of a kind that key
//! finds (`datalib_schema::kinds::NodeKey`). Every node is a grid row and
//! every other row's parent is a node, so the rows under a set of nodes
//! are those whose own uuid, or whose parent, is one of the nodes or a
//! node below them.

use datalib_schema::kinds::NodeKey;
use datalib_sql::{sql, Sql};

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
        "datalib_node_id" | "datalib_document_id" => Some(Under::Id),
        "subject" | "conversation" => Some(Under::Subject),
        _ => NodeKey::parse(key).map(Under::Key),
    }
}

/// The keys, as the search bar names them.
pub fn names() -> impl Iterator<Item = &'static str> {
    ["datalib_node_id", "subject"].into_iter().chain(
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
            "SELECT n.name, count(*) FROM data_nodes n \
             JOIN grid_rows d ON d.uuid = n.uuid AND d.is_document = 1 \
             WHERE LOWER(n.name) LIKE ? ESCAPE '\\' GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20"
        )),
        Under::Key(_) => Some(sql!(
            "unified_grid_and_search_index.count_node_names",
            "SELECT name, count(*) FROM data_nodes WHERE search_key = ? \
             AND LOWER(name) LIKE ? ESCAPE '\\' GROUP BY 1 ORDER BY 2 DESC, 1 LIMIT 20"
        )),
    }
}

/// The rows under the nodes `under` and `value` name, as one clause over
/// `grid_rows` and the values it binds.
pub fn clause(under: Under, value: &str, negate: bool) -> (String, Vec<String>) {
    let (start, bound) = match under {
        Under::Id => ("SELECT ?".to_string(), vec![value.to_string()]),
        Under::Subject => (
            "SELECT n.uuid FROM data_nodes n INDEXED BY data_nodes_by_name WHERE n.name = ? \
             AND EXISTS (SELECT 1 FROM grid_rows d WHERE d.uuid = n.uuid AND d.is_document = 1)"
                .to_string(),
            vec![value.to_string()],
        ),
        Under::Key(key) => (
            "SELECT uuid FROM data_nodes INDEXED BY data_nodes_by_name \
             WHERE name = ? AND search_key = ?"
                .to_string(),
            vec![value.to_string(), key.as_str().to_string()],
        ),
    };
    let nodes = format!(
        "WITH RECURSIVE below(uuid) AS ({start} UNION SELECT c.uuid FROM data_nodes c \
         INDEXED BY data_nodes_by_parent JOIN below ON c.parent_uuid = below.uuid) \
         SELECT uuid FROM below"
    );
    let clause = format!("(uuid IN ({nodes}) OR parent_uuid IN ({nodes}))");
    // A row with no parent compares as null, which is not under the node.
    let clause = if negate {
        format!("NOT COALESCE({clause}, 0)")
    } else {
        clause
    };
    (clause, [bound.clone(), bound].concat())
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
        assert_eq!(key("channel"), Some(Under::Key(NodeKey::Channel)));
        assert_eq!(key("datalib_document_id"), Some(Under::Id));
        assert_eq!(key("project"), None);
    }
}
