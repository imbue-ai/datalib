//! `GET /library/children?node=…`: what lies directly under one node of
//! the Library tree, whatever kind of node it is. The tree reads every
//! level through this one route, so a folder a person makes
//! (docs/dev/plans/library_tree.md §3) can later sit in any level beside
//! what Datalib lists there.
//!
//! The nodes it answers for, by the `node` it is given:
//! - none: the top, your contacts and then every source in the config's
//!   order;
//! - `contacts:`: the labels your contacts carry;
//! - `contacts:label:<label>`: nothing below a label;
//! - `source:<group id>`, or a place's uuid: the places in it.

use std::collections::HashSet;
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_contacts::LabelCount;
use datalib_unified_grid_and_search_index::places::{Key, Parent, Place};
use serde::{Deserialize, Serialize};

use super::columns::Sources;
use super::Index;

pub const CONTACTS: &str = "contacts:";
const LABEL: &str = "contacts:label:";
const SOURCE: &str = "source:";

/// A node of the tree, as its `node` spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Top,
    Contacts,
    Label(String),
    SourceTop(String),
    Place(String),
}

impl Node {
    /// `None` for a spelling no node has: a place is named by its uuid
    /// alone, since what is asked goes into a query.
    pub fn parse(spelled: Option<&str>) -> Option<Node> {
        let Some(s) = spelled.filter(|s| !s.is_empty()) else {
            return Some(Node::Top);
        };
        if s == CONTACTS {
            return Some(Node::Contacts);
        }
        if let Some(label) = s.strip_prefix(LABEL) {
            return Some(Node::Label(label.to_string()));
        }
        if let Some(id) = s.strip_prefix(SOURCE) {
            return (!id.is_empty()).then(|| Node::SourceTop(id.to_string()));
        }
        datalib_uuid_text::is_dashed(s).then(|| Node::Place(s.to_string()))
    }
}

/// One child, as the tree draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Child {
    /// What to ask this route for to open it.
    pub id: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// A word drawn after the label: how many contacts carry a label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub has_children: bool,
    /// The document a place is, when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// A source's mark, by its icon name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
}

/// A source at the top: its group id, the name the config gives it, and
/// its mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    pub id: String,
    pub label: String,
    pub mark: Option<String>,
}

/// The top: your contacts first, when the library has a contacts store,
/// then each source, which opens only when it holds places.
pub fn top(
    contacts: Option<usize>,
    sources: &[SourceEntry],
    holding: &HashSet<String>,
) -> Vec<Child> {
    let contacts = contacts.map(|labels| Child {
        id: CONTACTS.to_string(),
        label: "Contacts".to_string(),
        kind: None,
        description: None,
        has_children: labels > 0,
        doc: None,
        mark: None,
    });
    contacts
        .into_iter()
        .chain(sources.iter().map(|s| Child {
            id: format!("{SOURCE}{}", s.id),
            label: s.label.clone(),
            kind: None,
            description: None,
            has_children: holding.contains(&s.id),
            doc: None,
            mark: s.mark.clone(),
        }))
        .collect()
}

/// The labels under Contacts, by name, each saying how many carry it.
pub fn labels(counts: &[LabelCount]) -> Vec<Child> {
    let mut out: Vec<Child> = counts
        .iter()
        .map(|c| Child {
            id: format!("{LABEL}{}", c.label),
            label: c.label.clone(),
            kind: Some("Label".to_string()),
            description: Some(c.contacts.to_string()),
            has_children: false,
            doc: None,
            mark: None,
        })
        .collect();
    out.sort_by(|a, b| by_name(&a.label, &b.label));
    out
}

/// A level of places: in the source's own order, and by name where the
/// source gives none (a mailbox's labels, a workspace's channels).
pub fn places(level: Vec<Place>) -> Vec<Child> {
    let mut out: Vec<(String, Child)> = level
        .into_iter()
        .map(|p| {
            let child = Child {
                label: place_label(&p),
                id: p.uuid,
                kind: Some(p.kind),
                description: None,
                has_children: p.places_below,
                doc: p.markdown_uuid,
                mark: None,
            };
            (p.sort_key, child)
        })
        .collect();
    out.sort_by(|(ak, a), (bk, b)| ak.cmp(bk).then_with(|| by_name(&a.label, &b.label)));
    out.into_iter().map(|(_, c)| c).collect()
}

/// What a place is called: its name, else the first line of its text,
/// else its kind.
pub fn place_label(p: &Place) -> String {
    let named = p.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
    let text = p
        .preview
        .as_deref()
        .map(str::trim)
        .and_then(|t| t.lines().next())
        .filter(|t| !t.is_empty());
    named.or(text).unwrap_or(&p.kind).to_string()
}

/// Names as a person reads a list: letters alike whatever their case.
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// The sources the config declares, with the name and mark the grid
/// gives each.
pub fn source_entries(sources: &Sources) -> Vec<SourceEntry> {
    sources
        .source_ids()
        .map(|id| {
            let identity = sources.identity(id);
            SourceEntry {
                id: id.to_string(),
                label: identity.label,
                mark: identity.icon,
            }
        })
        .collect()
}

#[derive(Debug, Default, Deserialize)]
pub struct Params {
    node: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Response {
    children: Vec<Child>,
}

/// An error is `{"error": …}`, as the gateway's own are.
type Refusal = (StatusCode, Json<serde_json::Value>);

fn refuse(status: StatusCode, why: String) -> Refusal {
    (status, Json(serde_json::json!({ "error": why })))
}

/// The most places one level is read with at once; a level is read whole.
const PAGE: usize = 1000;

pub async fn handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<Response>, Refusal> {
    let node = Node::parse(p.node.as_deref()).ok_or_else(|| {
        refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "{:?} names no node: ask for none (the top), \"contacts:\", \
                 \"contacts:label:<label>\", \"source:<group id>\" or a place's uuid",
                p.node.unwrap_or_default()
            ),
        )
    })?;
    let failed = |e: anyhow::Error| refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    let children = match node {
        Node::Top => {
            let sources = source_entries(&Sources::read(&s.root));
            let holding: HashSet<String> = s
                .repo
                .sources_with_places()
                .await
                .map_err(|e| failed(anyhow::anyhow!("list the sources that hold places: {e}")))?
                .into_iter()
                .collect();
            let contacts = label_counts(&s.root).await.map_err(failed)?;
            top(contacts.map(|c| c.len()), &sources, &holding)
        }
        Node::Contacts => labels(
            &label_counts(&s.root)
                .await
                .map_err(failed)?
                .unwrap_or_default(),
        ),
        Node::Label(_) => Vec::new(),
        Node::SourceTop(id) => places(level(&s, &Parent::SourceTop(id)).await.map_err(failed)?),
        Node::Place(uuid) => places(level(&s, &Parent::Node(uuid)).await.map_err(failed)?),
    };
    Ok(Json(Response { children }))
}

/// The labels your contacts carry, read from the contacts store without
/// being its writer; `None` on a library with no contacts store.
async fn label_counts(root: &Path) -> anyhow::Result<Option<Vec<LabelCount>>> {
    let Some(reader) = datalib_contacts::read::ContactsReader::open(root).await? else {
        return Ok(None);
    };
    let counts = reader.label_counts().await;
    reader.close().await;
    Ok(Some(counts?))
}

/// Every place directly in `parent`, a page at a time.
async fn level(s: &Index, parent: &Parent) -> anyhow::Result<Vec<Place>> {
    let mut out = Vec::new();
    let mut after = Key::default();
    loop {
        let page = s
            .repo
            .places(parent, &after, PAGE)
            .await
            .map_err(|e| anyhow::anyhow!("list the places in {}: {e}", parent.bound()))?;
        out.extend(page.places);
        match page.after {
            Some(next) => after = next,
            None => return Ok(out),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: &str = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";

    #[test]
    fn a_node_is_read_in_the_one_shape_each_kind_has() {
        assert_eq!(Node::parse(None), Some(Node::Top));
        assert_eq!(Node::parse(Some("")), Some(Node::Top));
        assert_eq!(Node::parse(Some("contacts:")), Some(Node::Contacts));
        assert_eq!(
            Node::parse(Some("contacts:label:senior-staff")),
            Some(Node::Label("senior-staff".into()))
        );
        assert_eq!(
            Node::parse(Some("source:slack")),
            Some(Node::SourceTop("slack".into()))
        );
        assert_eq!(Node::parse(Some(PLACE)), Some(Node::Place(PLACE.into())));
        assert_eq!(Node::parse(Some("source:")), None);
        assert_eq!(Node::parse(Some("../config.toml")), None);
    }

    fn source(id: &str) -> SourceEntry {
        SourceEntry {
            id: id.into(),
            label: id.into(),
            mark: Some(id.into()),
        }
    }

    /// Contacts lead, then the sources in the config's order, each opening
    /// only when it holds places; a library with no contacts store has no
    /// Contacts.
    #[test]
    fn the_top_is_contacts_then_the_sources_in_config_order() {
        let sources = [source("slack"), source("garmin")];
        let holding: HashSet<String> = ["slack".to_string()].into();
        let got = top(Some(2), &sources, &holding);
        let ids: Vec<&str> = got.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["contacts:", "source:slack", "source:garmin"]);
        assert!(got[0].has_children);
        assert!(got[1].has_children);
        assert!(!got[2].has_children);
        assert_eq!(got[1].mark.as_deref(), Some("slack"));
        assert_eq!(top(None, &sources, &holding).len(), 2);
        assert!(!top(Some(0), &[], &holding)[0].has_children);
    }

    #[test]
    fn labels_are_by_name_whatever_their_case_and_say_how_many_carry_each() {
        let counts = [
            LabelCount {
                label: "senior-staff".into(),
                contacts: 4,
            },
            LabelCount {
                label: "Away team".into(),
                contacts: 2,
            },
        ];
        let got = labels(&counts);
        assert_eq!(got[0].label, "Away team");
        assert_eq!(got[0].id, "contacts:label:Away team");
        assert_eq!(got[1].description.as_deref(), Some("4"));
        assert!(got.iter().all(|c| !c.has_children));
    }

    fn place(uuid: &str, sort_key: &str, name: Option<&str>, preview: Option<&str>) -> Place {
        Place {
            uuid: uuid.into(),
            sort_key: sort_key.into(),
            kind: "Slack Channel".into(),
            name: name.map(str::to_string),
            preview: preview.map(str::to_string),
            markdown_uuid: None,
            places_below: false,
        }
    }

    /// A level keeps the source's order where it gives one, and is by name
    /// where it does not; a place with no name is called by its text, then
    /// by its kind.
    #[test]
    fn places_keep_the_sources_order_then_go_by_name() {
        let got = places(vec![
            place("c", "", Some("ten-forward"), None),
            place("a", "", Some("Bridge"), None),
            place("b", "0", Some("Away keyed"), None),
            place("d", "", None, Some("  Shift roster\nmore")),
            place("e", "", None, None),
        ]);
        let labels: Vec<&str> = got.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Bridge",
                "Shift roster",
                "Slack Channel",
                "ten-forward",
                "Away keyed"
            ]
        );
    }
}
