//! `POST /library/problems`: how many problems are under each node of the
//! Library tree, errors and warnings apart, with the search that lists
//! them. The count is that search's rows, so a count and the list it
//! opens cannot disagree (`docs/dev/plans/problems_as_nodes.md` §"The
//! count under a node").

use std::collections::BTreeMap;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use datalib_etl_render::kinds::PROBLEM;
use datalib_etl_render::problem::Severity;
use datalib_schema::search_terms::SearchTermKind;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_uri::library::{group_uuid, step_uuid};
use serde::{Deserialize, Serialize};

use super::columns::Sources;
use super::library::Node;
use super::Index;

#[derive(Debug, Deserialize)]
pub struct Body {
    /// Nodes by their `datalib:` names.
    nodes: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Count {
    /// The search that lists them.
    query: String,
    errors: u64,
    warnings: u64,
}

#[derive(Debug, Serialize)]
pub struct Response {
    /// By the name asked with; a name that is no node with problems under
    /// it (an area, an applet, a contact) is absent.
    nodes: BTreeMap<String, Count>,
}

/// The search for the problems under `node`:
///
/// - a node of a source's tree, a step's: what `node:` keeps under it;
/// - a group's: every problem of its source, its records' and its runs';
/// - a source's data, under *Data*: its records' alone, which is the
///   group's less what is filed under the group and its steps.
pub fn query_of(node: &Node, config: &Sources) -> Option<String> {
    let kind = format!("kind:{}", PROBLEM.label());
    match node {
        Node::Group(id) => Some(format!("{kind} source:{id}")),
        Node::Step(id) => Some(format!("{kind} node:{}", step_uuid(id))),
        Node::Uuid(uuid) => Some(match config.source_of_data(uuid) {
            Some(id) => {
                let runs =
                    std::iter::once(group_uuid(id)).chain(config.steps_of(id).map(step_uuid));
                let not_runs: Vec<String> = runs.map(|u| format!("-node:{u}")).collect();
                format!("{kind} source:{id} {}", not_runs.join(" "))
            }
            None => format!("{kind} node:{uuid}"),
        }),
        Node::Top | Node::Area(_) | Node::Applet(_) | Node::Contact(_) => None,
    }
}

type Refusal = (StatusCode, String);

pub async fn handler(
    State(s): State<Index>,
    Json(body): Json<Body>,
) -> Result<Json<Response>, Refusal> {
    let config = Sources::read(&s.root);
    let mut nodes = BTreeMap::new();
    for name in body.nodes {
        let Some(query) = Node::parse(Some(&name))
            .map(|n| n.of(&config))
            .and_then(|n| query_of(&n, &config))
        else {
            continue;
        };
        let values = s
            .repo
            .term_counts_among(&parse_query(&query), SearchTermKind::Severity)
            .await
            .map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("count the problems under {name}: {e}"),
                )
            })?;
        let mut count = Count {
            query,
            ..Count::default()
        };
        for (value, n) in values {
            match Severity::parse(&value) {
                Some(Severity::Error) => count.errors += n,
                Some(Severity::Warning) => count.warnings += n,
                None => {
                    let why = format!("a problem under {name} has an unknown severity {value:?}");
                    return Err((StatusCode::INTERNAL_SERVER_ERROR, why));
                }
            }
        }
        nodes.insert(name, count);
    }
    Ok(Json(Response { nodes }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_uri::library::source_data_uuid;

    fn config() -> (tempfile::TempDir, Sources) {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            "[[groups]]\nid = \"slack\"\ntype = \"slack\"\n\n\
             [[steps]]\nid = \"slack/ingest\"\ncommand = \"true\"\n\n\
             [[steps]]\nid = \"slack/render_markdown\"\ncommand = \"true\"\n",
        )
        .unwrap();
        let config = Sources::read(root.path());
        (root, config)
    }

    /// A source's data keeps its records' problems and leaves out those
    /// filed under its group and its steps, which its group's keeps.
    #[test]
    fn each_node_counts_by_one_search() {
        let (_root, config) = config();
        assert_eq!(
            query_of(&Node::Group("slack".into()), &config).as_deref(),
            Some("kind:Problem source:slack")
        );
        assert_eq!(
            query_of(&Node::Step("slack/ingest".into()), &config),
            Some(format!("kind:Problem node:{}", step_uuid("slack/ingest")))
        );
        assert_eq!(
            query_of(&Node::Uuid(source_data_uuid("slack")), &config),
            Some(format!(
                "kind:Problem source:slack -node:{} -node:{} -node:{}",
                group_uuid("slack"),
                step_uuid("slack/ingest"),
                step_uuid("slack/render_markdown"),
            ))
        );
        let place = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";
        assert_eq!(
            query_of(&Node::Uuid(place.into()), &config),
            Some(format!("kind:Problem node:{place}"))
        );
        assert_eq!(query_of(&Node::Top, &config), None);
    }
}
