//! The Library tree's routes, each taking a node by its `datalib:` name
//! (`datalib/backend/uri/README.md`) and answering nodes by theirs:
//!
//! - `GET /library/children?node=`: what lies directly under the node;
//! - `GET /library/node?node=`: the node itself, as its parent's level
//!   lists it;
//! - `GET /library/path?node=`: where it lives, its canonical path, the
//!   names to open from the top down to it;
//! - `POST /library/nodes` `{"names": […]}`: each node itself, as
//!   `/library/node` answers it, keyed by the name it was asked by; what a
//!   chip naming a node is drawn from (`docs/dev/chips.md` § "A node").
//!
//! A node is one of:
//! - an area Datalib makes (`datalib_uri::library::Area`): *Data*,
//!   *Applets*, *Home*, *Manage* and what *Manage* holds;
//! - a source's data under *Data*, its uuid minted from the source's
//!   id (`datalib_uri::library::source_data_uuid`), holding its places;
//! - a config entry: a group and its steps, each a node whose uuid is
//!   minted from its id (`datalib_uri::library::group_name`, `step_name`),
//!   and an applet (`datalib:applet/<id>`); a source's group, its config
//!   and state, lives under *Manage › Sources*;
//! - a node of a source's tree, in the index's `nodes`;
//! - a folder or a link a person keeps under *Home* (`home.rs`);
//! - a label a person made, which the Annotations applet places under
//!   its own node, a label inside a label under that one;
//! - one of your contacts (`datalib:contact/<uuid>`), which lives in the
//!   contacts applet; the tree lists places, so it shows none, as it
//!   shows no thread.
//!
//! An area, a source's data, a group, a step, a node of a source's tree,
//! a folder or link of *Home* and a person's label are each
//! `datalib:node/<uuid>`. A link of *Home*
//! opens onto what lies under what it names, and its path is that
//! thing's, as `realpath` follows a symlink. A handle (`mailto:…`) can be
//! on several contacts and in every source, so it lives nowhere: a link
//! may name it, as it may a photo.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_annotations::Label;
use datalib_contacts::ContactSummary;
use datalib_handle::Handle;
use datalib_home::Entry;
use datalib_unified_grid_and_search_index::places::{Ancestor, Key, Place};
use datalib_unified_grid_and_search_index::search::SubjectPerson;
use datalib_uri::library::{group_name, source_data_uuid, step_name, Area};
use datalib_uri::Name;
use serde::{Deserialize, Serialize};

use super::columns::Sources;
use super::Index;

const CONTACTS_APPLET: &str = "datalib_contacts";
const ANNOTATIONS_APPLET: &str = "datalib_annotations";

/// The kind a person's label shows as in the tree.
pub const LABEL_KIND: &str = "Label";

/// The kind a contact shows as.
pub const CONTACT_KIND: &str = "Contact";

/// What an area is called.
fn area_label(area: Area) -> &'static str {
    match area {
        Area::Data => "Data",
        Area::SourcesTable => "Sources",
        Area::Applets | Area::AllApplets => "Applets",
        Area::Home => "Bookmarks",
        Area::Manage => "Manage",
        Area::Comparisons => "Comparisons",
        Area::Indexes => "Indexes",
        Area::Packages => "Packages",
        Area::Config => "config.toml",
    }
}

/// A node of the tree, as its name says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Top,
    Area(Area),
    Group(String),
    Step(String),
    Applet(String),
    /// A node by its uuid: of a source's tree, of *Home*, or a person's
    /// label. Which one is read where it is kept.
    Uuid(String),
    /// One of your contacts, by its id in the contacts store.
    Contact(String),
}

impl Node {
    /// `None` for anything that is no name of a node: a photo, a handle
    /// and a file live in no tree. A group or a step is a uuid the config
    /// mints, so it is told apart with the config ([`Node::of`]).
    pub fn parse(spelled: Option<&str>) -> Option<Node> {
        let Some(s) = spelled.filter(|s| !s.is_empty()) else {
            return Some(Node::Top);
        };
        Some(match Name::parse(s)? {
            Name::Applet { id } => Node::Applet(id),
            Name::Node { id } => Area::by_uuid(&id).map_or(Node::Uuid(id), Node::Area),
            Name::Contact { id } => Node::Contact(id),
            Name::Photo { .. } | Name::Handle(_) | Name::Annotation { .. } | Name::File { .. } => {
                return None
            }
        })
    }

    /// `self`, a uuid the config mints for a group or a step read as that
    /// group or step.
    pub fn of(self, config: &Sources) -> Node {
        match self {
            Node::Uuid(uuid) => config
                .group_of_node(&uuid)
                .map(|id| Node::Group(id.to_string()))
                .or_else(|| {
                    config
                        .step_of_node(&uuid)
                        .map(|id| Node::Step(id.to_string()))
                })
                .unwrap_or(Node::Uuid(uuid)),
            node => node,
        }
    }
}

/// One child, as the tree draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Child {
    /// The `datalib:` name it is called by: what to ask for to open it,
    /// what a link to it names and a pin of it opens.
    pub name: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// A word drawn after the label: how many things are filed under a
    /// person's label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub has_children: bool,
    /// The document a place is, when it is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    /// A group's mark, by its icon name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// The source whose data this node is, or a link names: drawn as that
    /// source's group, which lives under *Manage › Sources*.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// That source's group's node, as its chip names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_node: Option<String>,
    /// The `[[groups]]` entry this node is, or a link names, by its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The `[[steps]]` entry this node is, or a link names, by its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    /// A folder or a link a person keeps under *Home*.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
    /// What a link names; absent for everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// A link whose target the library no longer has.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// A label a person made, in the Annotations app: drawn apart from a
    /// source's own labels.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub annotation_label: bool,
    /// Who a conversation with no name of its own is named after, the
    /// most active first: its chip is titled by what each is called now.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<NamedPerson>,
    /// Who wrote it, by handle: a message's sender, whose face leads its
    /// chip.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// A node of a source's tree, which the index holds: its card is the
    /// search held to it, or its document.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub indexed: bool,
    /// How many rows of the index are below it, at any depth: what
    /// `under:` it finds besides itself. Absent for a node the index
    /// holds nothing below.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<i64>,
    /// The bytes of the text of its subtree, itself included: its rows'
    /// `size_bytes` summed. Absent where `items` is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<i64>,
}

/// Someone a node is named after: their handle, which the page asks the
/// contacts app about, and the name this conversation showed for them.
/// One with no handle is known by that name alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NamedPerson {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    pub shown: String,
}

fn named_people(people: &[SubjectPerson]) -> Vec<NamedPerson> {
    people
        .iter()
        .map(|p| match Handle::parse(&p.value) {
            Some(h) => NamedPerson {
                handle: Some(h.as_str().to_string()),
                shown: p.name.clone().unwrap_or_default(),
            },
            None => NamedPerson {
                handle: None,
                shown: p.value.clone(),
            },
        })
        .collect()
}

fn node_name(uuid: &str) -> String {
    Name::node(uuid).write()
}

fn applet_name(id: &str) -> String {
    Name::Applet { id: id.into() }.write()
}

fn area_child(area: Area, has_children: bool) -> Child {
    Child {
        name: area.name().write(),
        label: area_label(area).to_string(),
        has_children,
        ..Default::default()
    }
}

fn source_data_name(id: &str) -> String {
    node_name(&source_data_uuid(id))
}

/// A group as a level lists it: its id, the name the config gives it,
/// its mark, whether it runs a step and whether it holds a place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry {
    pub id: String,
    pub label: String,
    pub mark: Option<String>,
    pub is_source: bool,
    pub has_steps: bool,
    pub holds_places: bool,
}

/// The top, in the one order it always has: *Data*, then what the person
/// keeps about it (the Contacts and Annotations applets, where the config
/// runs them, and *Bookmarks*), then *Manage*.
pub fn top(sources: bool, kept: Vec<Child>, home: bool) -> Vec<Child> {
    [
        vec![area_child(Area::Data, sources)],
        kept,
        vec![area_child(Area::Home, home), area_child(Area::Manage, true)],
    ]
    .concat()
}

/// The applets listed at the top: what a person keeps there, not a view
/// of *Data*.
const AT_TOP: [&str; 2] = [CONTACTS_APPLET, ANNOTATIONS_APPLET];

/// What the library has of a link's target now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// There, and holding what the tree would list under it.
    Opens,
    /// There, holding nothing the tree lists: a step, a document, a
    /// channel with no places in it.
    Leaf,
    Gone,
}

/// A level of *Home*, in the store's order (folders first, then links,
/// each by name). A folder opens when it holds anything, a link when what
/// it names does; `found` says that of each link's target, and the
/// document the target is or is in, which the link shows.
pub fn home_level(
    entries: &[Entry],
    found: impl Fn(&str) -> (Found, Option<String>),
) -> Vec<Child> {
    entries
        .iter()
        .map(|e| {
            let (found, doc) = e.target.as_deref().map(&found).unzip();
            Child {
                name: node_name(&e.uuid),
                label: e.name.clone(),
                has_children: found.map_or(e.holds, |f| f == Found::Opens),
                home: true,
                target: e.target.clone(),
                gone: found == Some(Found::Gone),
                doc: doc.flatten(),
                ..Default::default()
            }
        })
        .collect()
}

/// The node a link's target is, for listing what is under it; `None` for
/// a target that holds nothing here (a document, a photo, a contact, a
/// handle, a file).
pub fn target_node(target: &Name) -> Option<Node> {
    match target {
        Name::Applet { id } => Some(Node::Applet(id.clone())),
        Name::Node { .. } => Node::parse(Some(&target.write())),
        Name::Photo { .. }
        | Name::Contact { .. }
        | Name::Annotation { .. }
        | Name::File { .. }
        | Name::Handle(_) => None,
    }
}

/// What *Manage* holds: the sources' groups, the groups that are not
/// sources, every applet, the packages and the config, in that order.
pub fn manage(sources: bool, comparisons: bool, indexes: bool, applets: bool) -> Vec<Child> {
    vec![
        area_child(Area::SourcesTable, sources),
        area_child(Area::Comparisons, comparisons),
        area_child(Area::Indexes, indexes),
        area_child(Area::AllApplets, applets),
        area_child(Area::Packages, false),
        area_child(Area::Config, false),
    ]
}

/// A level of groups, in the order given: the config's. A group opens on
/// its steps, and a group that is no source on its places too; a
/// source's places are under its data node.
pub fn groups(entries: &[GroupEntry]) -> Vec<Child> {
    entries
        .iter()
        .map(|g| Child {
            name: group_name(&g.id),
            label: g.label.clone(),
            has_children: g.has_steps || (g.holds_places && !g.is_source),
            mark: g.mark.clone(),
            group: Some(g.id.clone()),
            ..Default::default()
        })
        .collect()
}

/// *Data*: each source's data node, in the order given, opening on
/// its places and drawn as its group.
pub fn data_nodes(entries: &[GroupEntry]) -> Vec<Child> {
    entries
        .iter()
        .map(|g| Child {
            name: source_data_name(&g.id),
            label: g.label.clone(),
            has_children: g.holds_places,
            mark: g.mark.clone(),
            source: Some(g.id.clone()),
            source_node: Some(group_name(&g.id)),
            ..Default::default()
        })
        .collect()
}

/// A group's steps, each labelled by the function its id ends in; its
/// chip says what the Sources table calls it once the server answers.
pub fn steps<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<Child> {
    ids.map(|id| Child {
        name: step_name(id),
        label: id.rsplit('/').next().unwrap_or(id).to_string(),
        step: Some(id.to_string()),
        ..Default::default()
    })
    .collect()
}

/// The applets a person opens, by id and the name they are shown by.
/// `appletBrowseSource` in `ui/src/cards/cardSources.ts` names the card
/// each opens. An applet that only serves other screens (the grid and
/// search index) has none.
const SCREENS: [(&str, &str); 3] = [
    (CONTACTS_APPLET, "Contacts"),
    (ANNOTATIONS_APPLET, "Annotations"),
    ("unified_time_series_index", "Time series"),
];

/// One applet as a level lists it: called what a person knows it as,
/// opening on the nodes it places (the Annotations applet's labels).
fn applet_child(id: &str, labels: usize) -> Child {
    let shown = SCREENS.iter().find(|(s, _)| *s == id).map(|(_, n)| *n);
    Child {
        name: applet_name(id),
        label: shown.unwrap_or(id).to_string(),
        has_children: id == ANNOTATIONS_APPLET && labels > 0,
        ..Default::default()
    }
}

/// Whether `id` is an applet a person opens: its node answers whether or
/// not the config runs it, so a pin of it can say it is not there.
fn is_screen(id: &str) -> bool {
    SCREENS.iter().any(|(s, _)| *s == id)
}

/// The applets listed at the top: those of `AT_TOP` the config runs, in
/// that order.
pub fn kept_applets(running: &HashSet<&str>, labels: usize) -> Vec<Child> {
    AT_TOP
        .iter()
        .filter(|id| running.contains(*id))
        .map(|id| applet_child(id, labels))
        .collect()
}

/// *Manage › Applets*: every applet the config runs.
pub fn all_applets<'a>(ids: impl Iterator<Item = &'a str>, labels: usize) -> Vec<Child> {
    ids.map(|id| applet_child(id, labels)).collect()
}

/// The labels a person made directly in `parent` (`None`: at the top,
/// under the Annotations applet's node), by name, each saying how many
/// things are filed directly under it and opening on the labels inside it.
pub fn labels(all: &[Label], parent: Option<&str>) -> Vec<Child> {
    let mut out: Vec<Child> = all
        .iter()
        .filter(|l| l.parent_uuid.as_deref() == parent)
        .map(label_child)
        .collect();
    out.sort_by(|a, b| by_name(&a.label, &b.label));
    out
}

fn label_child(l: &Label) -> Child {
    Child {
        name: l.node.clone(),
        label: l.name.clone(),
        kind: Some(LABEL_KIND.to_string()),
        description: Some(l.filed.to_string()),
        has_children: l.has_labels,
        annotation_label: true,
        ..Default::default()
    }
}

/// A level of places: in the source's own order, and by name where the
/// source gives none (a mailbox's labels, a workspace's channels).
pub fn places(level: Vec<Place>) -> Vec<Child> {
    let mut out: Vec<(String, Child)> = level
        .into_iter()
        .map(|p| {
            let child = Child {
                name: node_name(&p.uuid),
                label: p.label(),
                kind: Some(p.kind),
                has_children: p.places_below,
                doc: p.document_uuid,
                people: named_people(&p.named_after),
                ..Default::default()
            };
            (p.sort_key, child)
        })
        .collect();
    out.sort_by(|(ak, a), (bk, b)| ak.cmp(bk).then_with(|| by_name(&a.label, &b.label)));
    out.into_iter().map(|(_, c)| c).collect()
}

/// Names as a person reads a list: letters alike whatever their case.
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// The groups `ids` names, with the name and mark the grid gives each,
/// whether each runs a step and whether it holds a place.
pub fn group_entries<'a>(
    config: &Sources,
    ids: impl Iterator<Item = &'a str>,
    holding: &HashSet<String>,
) -> Vec<GroupEntry> {
    ids.map(|id| {
        let identity = config.identity(id);
        GroupEntry {
            id: id.to_string(),
            label: identity.label,
            mark: identity.icon,
            is_source: config.is_source(id),
            has_steps: config.steps_of(id).next().is_some(),
            holds_places: holding.contains(id),
        }
    })
    .collect()
}

/// Where an area lives: at the top, or under *Manage*.
pub fn area_path(area: Area) -> Vec<String> {
    let at = |path: &[Area]| path.iter().map(|a| a.name().write()).collect();
    match area {
        Area::Data | Area::Applets | Area::Home | Area::Manage => at(&[area]),
        Area::SourcesTable
        | Area::Comparisons
        | Area::Indexes
        | Area::AllApplets
        | Area::Packages
        | Area::Config => at(&[Area::Manage, area]),
    }
}

/// Where a group lives: a source's under *Manage › Sources*, a
/// comparison and an index under *Manage*; `None` for one the config
/// does not have.
pub fn group_path(config: &Sources, id: &str) -> Option<Vec<String>> {
    let under = if config.is_source(id) {
        area_path(Area::SourcesTable)
    } else if config.comparison_ids().any(|g| g == id) {
        area_path(Area::Comparisons)
    } else if config.index_ids().any(|g| g == id) {
        area_path(Area::Indexes)
    } else {
        return None;
    };
    Some([under, vec![group_name(id)]].concat())
}

/// Where the places of group `id` hang: a source's under its data node
/// in *Data*, any other group's under the group itself.
pub fn places_root_path(config: &Sources, id: &str) -> Option<Vec<String>> {
    if config.is_source(id) {
        Some([area_path(Area::Data), vec![source_data_name(id)]].concat())
    } else {
        group_path(config, id)
    }
}

/// Where an applet lives: Contacts and Annotations at the top, one whose
/// card is a view of *Data* under *Data*, any other under *Manage ›
/// Applets*.
pub fn applet_path(id: &str) -> Vec<String> {
    let under = if AT_TOP.contains(&id) {
        vec![]
    } else if is_screen(id) {
        area_path(Area::Data)
    } else {
        area_path(Area::AllApplets)
    };
    [under, vec![applet_name(id)]].concat()
}

/// Where a node of a source's tree lives, given the node and those above
/// it, its own first: under where its group's places hang
/// (`places_root_path`), each place above it in turn. A node
/// that is no place (a thread, a page that is no place) is not in the tree,
/// so its path ends at its nearest place and it is the document shown there,
/// by its `datalib:node/` name.
pub fn place_path(root: Vec<String>, ancestors: &[Ancestor]) -> (Vec<String>, Option<String>) {
    let places = ancestors
        .iter()
        .rev()
        .filter(|a| a.is_place)
        .map(|a| node_name(&a.uuid));
    let doc = ancestors
        .first()
        .filter(|a| !a.is_place)
        .map(|a| node_name(&a.uuid));
    ([root, places.collect()].concat(), doc)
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

/// `node` read, or why it names none.
fn node_of(spelled: Option<&str>) -> Result<Node, Refusal> {
    Node::parse(spelled).ok_or_else(|| {
        refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "{:?} names no node of the Library tree: ask for none (the top), or by \
                 its `datalib:` name: datalib:node/<uuid>, datalib:applet/<id> or \
                 datalib:contact/<uuid>",
                spelled.unwrap_or_default(),
            ),
        )
    })
}

/// A store in another shape is refused until the step named in the
/// refusal rewrites it, which an upgrade does: 503, the answer to ask
/// again later, at `info`. Anything else is a failure.
fn failed(e: anyhow::Error) -> Refusal {
    if datalib_store_meta::other_shape(&e).is_some() {
        tracing::info!(error = %format!("{e:#}"), "refused a read of a store in another shape");
        return refuse(StatusCode::SERVICE_UNAVAILABLE, format!("{e:#}"));
    }
    refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

fn not_here(spelled: Option<String>) -> Refusal {
    refuse(
        StatusCode::NOT_FOUND,
        format!("this library has no node {:?}", spelled.unwrap_or_default()),
    )
}

/// `GET /library/children?node=`.
pub async fn handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<Response>, Refusal> {
    let config = Sources::read(&s.root);
    let node = node_of(p.node.as_deref())?.of(&config);
    let mut children = level_of(&s, &config, node, true).await.map_err(failed)?;
    count_below(&s, &mut children).await.map_err(failed)?;
    Ok(Json(Response { children }))
}

/// Give each child that is a node the index counts how many rows are below
/// it, and their bytes.
async fn count_below(s: &Index, children: &mut [Child]) -> anyhow::Result<()> {
    let uuids: Vec<Option<String>> = children
        .iter()
        .map(|c| match Name::parse(&c.name) {
            Some(Name::Node { id }) => Some(id),
            _ => None,
        })
        .collect();
    let asked: Vec<String> = uuids.iter().flatten().cloned().collect();
    if asked.is_empty() {
        return Ok(());
    }
    let below = s
        .repo
        .below(&asked)
        .await
        .map_err(|e| e.into_anyhow().context("count the rows below each child"))?;
    for (child, uuid) in children.iter_mut().zip(uuids) {
        let below = uuid.and_then(|u| below.get(&u).copied());
        child.items = below.map(|b| b.items);
        child.bytes = below.map(|b| b.bytes);
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct NodeResponse {
    node: Child,
}

/// `GET /library/node?node=`: one node itself, as its parent's level
/// lists it; 404 for one this library does not have, and for the top,
/// which is asked for with no `node` and has no level above it to list it.
pub async fn node_handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<NodeResponse>, Refusal> {
    let config = Sources::read(&s.root);
    let node = node_of(p.node.as_deref())?.of(&config);
    match self_of(&s, &config, node, Below::Counted)
        .await
        .map_err(failed)?
    {
        Some(node) => Ok(Json(NodeResponse { node })),
        None => Err(not_here(p.node)),
    }
}

#[derive(Debug, Deserialize)]
pub struct NodesRequest {
    names: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct NodesResponse {
    nodes: HashMap<String, Child>,
}

/// The most names one `POST /library/nodes` asks about: more than a page
/// of chips draws at once.
const MOST_NAMES: usize = 500;

/// `POST /library/nodes`: each of `names` as `/library/node` answers it,
/// keyed by the name as it was asked; a name of no node this library has
/// is absent. What lies below each is not read: a chip does not open, so
/// `has_children` is only what the node's own row says.
pub async fn nodes_handler(
    State(s): State<Index>,
    Json(req): Json<NodesRequest>,
) -> Result<Json<NodesResponse>, Refusal> {
    if req.names.len() > MOST_NAMES {
        return Err(refuse(
            StatusCode::BAD_REQUEST,
            format!(
                "asked about {} names; ask about at most {MOST_NAMES} at once",
                req.names.len()
            ),
        ));
    }
    let config = Sources::read(&s.root);
    let mut nodes = HashMap::new();
    for spelled in req.names {
        let Some(node) = Node::parse(Some(&spelled)) else {
            continue;
        };
        let read = self_of(&s, &config, node.of(&config), Below::Unread)
            .await
            .map_err(failed)?;
        if let Some(child) = read {
            nodes.insert(spelled, child);
        }
    }
    Ok(Json(NodesResponse { nodes }))
}

/// Where a node lives: the names to open from the top down to it, and,
/// for a node the tree does not list (a thread, a contact), its name, to
/// show at the last of them.
#[derive(Debug, Serialize)]
pub struct PathResponse {
    path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    open: Option<String>,
}

/// `GET /library/path?node=`: where `node` lives, its canonical path; a
/// link of *Home* answers where what it names lives. 404 for a node the
/// library does not have, a link whose target is gone among them.
pub async fn path_handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<PathResponse>, Refusal> {
    let config = Sources::read(&s.root);
    let node = node_of(p.node.as_deref())?.of(&config);
    match canonical(&s, &config, node, true).await.map_err(failed)? {
        Some((path, open)) => Ok(Json(PathResponse { path, open })),
        None => Err(not_here(p.node)),
    }
}

/// The node a uuid names, read where each kind is kept.
enum Kept {
    Home(Entry),
    Indexed(datalib_unified_grid_and_search_index::places::Node),
    /// A person's label, with every label, to find those around it.
    Label(Label, Vec<Label>),
}

/// What `uuid` is, asked of each place one is kept, in this order: a
/// folder or link of *Home* (one row of a small store), a node of the
/// index (one key), then a person's label, which reads every label. The
/// areas are told apart before (`Node::parse`). A miss of the first two
/// (a link whose target is gone among them) pays for the last; fine at
/// any number of labels a person keeps, and worth a second look before
/// another kind joins the chain.
async fn kept(s: &Index, uuid: &str) -> anyhow::Result<Option<Kept>> {
    if let Some(e) = s.home.entry(uuid).await? {
        return Ok(Some(Kept::Home(e)));
    }
    let indexed = s
        .repo
        .node(uuid)
        .await
        .map_err(|e| e.into_anyhow().context(format!("look up the node {uuid}")))?;
    if let Some(n) = indexed {
        return Ok(Some(Kept::Indexed(n)));
    }
    let all = all_labels(&s.root).await?.unwrap_or_default();
    Ok(all
        .iter()
        .find(|l| l.label_uuid == uuid)
        .cloned()
        .map(|l| Kept::Label(l, all)))
}

/// Whether [`self_of`] reads what lies below a node to say whether it
/// opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Below {
    Counted,
    Unread,
}

/// `node` as the level holding it lists it, or `None` when the library
/// does not have it.
async fn self_of(
    s: &Index,
    config: &Sources,
    node: Node,
    below: Below,
) -> anyhow::Result<Option<Child>> {
    let opens = match below {
        Below::Counted => Some(!level_of(s, config, node.clone(), true).await?.is_empty()),
        Below::Unread => None,
    };
    let running: HashSet<&str> = config.applet_ids().collect();
    let only = |level: Vec<Child>| {
        level.into_iter().next().map(|c| Child {
            has_children: opens.unwrap_or(c.has_children),
            ..c
        })
    };
    if let Some(id) = source_of_data(config, &node) {
        let one = group_entries(config, [id].into_iter(), &HashSet::new());
        return Ok(only(data_nodes(&one)));
    }
    Ok(match node {
        Node::Top => None,
        Node::Area(area) => Some(area_child(area, opens.unwrap_or(true))),
        Node::Group(id) => only(groups(&group_entries(
            config,
            [id.as_str()].into_iter(),
            &HashSet::new(),
        ))),
        Node::Step(id) => only(steps([id.as_str()].into_iter())),
        Node::Applet(id) if running.contains(id.as_str()) || is_screen(&id) => {
            only(vec![applet_child(&id, 0)])
        }
        Node::Applet(_) => None,
        Node::Contact(id) => contact(&s.root, &id).await?.map(|c| Child {
            name: Name::Contact { id: c.contact_id }.write(),
            label: c.name,
            kind: Some(CONTACT_KIND.into()),
            ..Default::default()
        }),
        Node::Uuid(uuid) => match kept(s, &uuid).await? {
            None => None,
            Some(Kept::Home(e)) => {
                let found = match e.target.as_deref() {
                    Some(t) => Some(find(s, config, t).await?),
                    None => None,
                };
                only(home_level(&[e], |_| {
                    found.clone().unwrap_or((Found::Leaf, None))
                }))
                .map(|c| naming_its_source(config, c))
            }
            Some(Kept::Label(l, _)) => Some(Child {
                description: None,
                ..label_child(&l)
            }),
            Some(Kept::Indexed(n)) => Some(Child {
                name: node_name(&n.uuid),
                label: n.label(),
                mark: config.identity(&n.source_id).icon,
                has_children: opens.unwrap_or(n.places_below),
                people: named_people(&n.named_after),
                author: n.author_handle.clone(),
                indexed: true,
                kind: Some(n.kind),
                doc: n.document_uuid,
                ..Default::default()
            }),
        },
    })
}

/// Where `node` lives, and the name of what to show there when the tree
/// does not list it, following a link of *Home* when `follow` (once: a
/// link to a link lives nowhere); `None` when the library does not have it.
async fn canonical(
    s: &Index,
    config: &Sources,
    node: Node,
    follow: bool,
) -> anyhow::Result<Option<(Vec<String>, Option<String>)>> {
    let alone = |path: Vec<String>| Some((path, None));
    if let Some(id) = source_of_data(config, &node) {
        return Ok(places_root_path(config, id).and_then(alone));
    }
    Ok(match node {
        Node::Top => alone(Vec::new()),
        Node::Area(area) => alone(area_path(area)),
        Node::Applet(id) => (config.applet_ids().any(|a| a == id) || is_screen(&id))
            .then(|| applet_path(&id))
            .and_then(alone),
        Node::Group(id) => group_path(config, &id).and_then(alone),
        Node::Step(id) => {
            let group = id.split('/').next().unwrap_or_default();
            group_path(config, group)
                .map(|path| [path, vec![step_name(&id)]].concat())
                .and_then(alone)
        }
        Node::Contact(id) => contact(&s.root, &id).await?.map(|c| {
            let name = Name::Contact { id: c.contact_id }.write();
            (applet_path(CONTACTS_APPLET), Some(name))
        }),
        Node::Uuid(uuid) => match kept(s, &uuid).await? {
            None => None,
            Some(Kept::Home(e)) if e.is_folder() => {
                let mut path = vec![node_name(&uuid)];
                path.extend(
                    s.home
                        .folders_above(&uuid)
                        .await?
                        .iter()
                        .map(|f| node_name(f)),
                );
                path.push(Area::Home.name().write());
                path.reverse();
                alone(path)
            }
            Some(Kept::Home(link)) => {
                let named = link.target.as_deref().and_then(Name::parse);
                match named.as_ref().and_then(spelled) {
                    Some(node) if follow => {
                        Box::pin(canonical(s, config, node.of(config), false)).await?
                    }
                    _ => None,
                }
            }
            Some(Kept::Label(l, all)) => alone(
                [
                    applet_path(ANNOTATIONS_APPLET),
                    label_path(&l, &all).iter().map(|u| node_name(u)).collect(),
                ]
                .concat(),
            ),
            Some(Kept::Indexed(_)) => {
                let ancestors = s.repo.ancestors(&uuid).await.map_err(|e| {
                    e.into_anyhow()
                        .context(format!("read the nodes above {uuid}"))
                })?;
                match ancestors.first() {
                    None => None,
                    Some(own) => places_root_path(config, &own.source_id)
                        .map(|root| place_path(root, &ancestors)),
                }
            }
        },
    })
}

/// The source whose data node `node` is.
fn source_of_data<'a>(config: &'a Sources, node: &Node) -> Option<&'a str> {
    match node {
        Node::Uuid(uuid) => config.source_of_data(uuid),
        _ => None,
    }
}

/// The node a link's target is, wherever it lives: anything but a photo
/// or a handle, which live in no tree.
fn spelled(target: &Name) -> Option<Node> {
    match target {
        Name::Photo { .. } | Name::Handle(_) => None,
        _ => Node::parse(Some(&target.write())),
    }
}

/// What lies directly under `node`. A link is followed to what it names
/// when `follow`, and only then: a link to a link opens onto nothing.
pub(super) async fn level_of(
    s: &Index,
    config: &Sources,
    node: Node,
    follow: bool,
) -> anyhow::Result<Vec<Child>> {
    let node = node.of(config);
    if let Some(id) = source_of_data(config, &node) {
        return Ok(places(level(s, &source_data_uuid(id)).await?));
    }
    let running: HashSet<&str> = config.applet_ids().collect();
    let label_count = || async {
        anyhow::Ok(if running.contains(ANNOTATIONS_APPLET) {
            all_labels(&s.root).await?.map_or(0, |l| l.len())
        } else {
            0
        })
    };
    Ok(match node {
        Node::Top => top(
            config.source_ids().next().is_some(),
            kept_applets(&running, label_count().await?),
            !s.home.children(None).await?.is_empty(),
        ),
        Node::Area(Area::Data) => data_nodes(&entries(s, config, config.source_ids()).await?),
        // The tree lists it nowhere, and a link a person keeps may name it.
        Node::Area(Area::Applets) => Vec::new(),
        Node::Area(Area::Home) => home_children(s, config, None).await?,
        Node::Area(Area::Manage) => manage(
            config.source_ids().next().is_some(),
            config.comparison_ids().next().is_some(),
            config.index_ids().next().is_some(),
            !running.is_empty(),
        ),
        Node::Area(Area::SourcesTable) => groups(&entries(s, config, config.source_ids()).await?),
        Node::Area(Area::Comparisons) => {
            groups(&entries(s, config, config.comparison_ids()).await?)
        }
        Node::Area(Area::Indexes) => groups(&entries(s, config, config.index_ids()).await?),
        Node::Area(Area::AllApplets) => all_applets(config.applet_ids(), label_count().await?),
        Node::Area(Area::Packages | Area::Config) | Node::Step(_) | Node::Contact(_) => Vec::new(),
        Node::Applet(id) if id == ANNOTATIONS_APPLET && running.contains(id.as_str()) => {
            labels(&all_labels(&s.root).await?.unwrap_or_default(), None)
        }
        Node::Applet(_) => Vec::new(),
        Node::Group(id) => {
            let mut out = steps(config.steps_of(&id));
            if !config.is_source(&id) {
                out.extend(places(level(s, &source_data_uuid(&id)).await?));
            }
            out
        }
        Node::Uuid(uuid) => match s.home.entry(&uuid).await? {
            Some(e) if e.is_folder() => home_children(s, config, Some(&uuid)).await?,
            Some(link) => {
                let named = link.target.as_deref().and_then(Name::parse);
                match named.as_ref().and_then(target_node) {
                    Some(node) if follow => {
                        Box::pin(level_of(s, config, node.of(config), false)).await?
                    }
                    _ => Vec::new(),
                }
            }
            // The index has nothing under a uuid it does not hold, so a
            // node it does not list is asked of the labels.
            None => {
                let held = places(level(s, &uuid).await?);
                if held.is_empty() {
                    let all = all_labels(&s.root).await?.unwrap_or_default();
                    labels(&all, Some(&uuid))
                } else {
                    held
                }
            }
        },
    })
}

/// What lies directly in a folder of *Home* (`None`: *Home* itself),
/// each link saying whether what it names is gone.
async fn home_children(
    s: &Index,
    config: &Sources,
    parent: Option<&str>,
) -> anyhow::Result<Vec<Child>> {
    let entries = s.home.children(parent).await?;
    let mut found = HashMap::new();
    for target in entries.iter().filter_map(|e| e.target.as_deref()) {
        found.insert(target, find(s, config, target).await?);
    }
    Ok(home_level(&entries, |t| found[t].clone())
        .into_iter()
        .map(|c| naming_its_source(config, c))
        .collect())
}

/// A link of *Home* with the source whose data, or the group or step, it
/// names, if it does.
fn naming_its_source(config: &Sources, link: Child) -> Child {
    let Some(Name::Node { id }) = link.target.as_deref().and_then(Name::parse) else {
        return link;
    };
    let own = |id: Option<&str>| id.map(str::to_string);
    let source = config.source_of_data(&id);
    Child {
        source: own(source),
        source_node: source.map(group_name),
        group: own(config.group_of_node(&id)),
        step: own(config.step_of_node(&id)),
        ..link
    }
}

/// What the library has of `target`: a group, a step or an applet while
/// the config names it; an area; a folder or link of *Home*, a node the
/// index holds, a person's label; a contact the contacts store has. A photo or a handle is never called
/// gone: neither is kept in one place to look in.
/// What the library has of a link's target, and the document the target
/// is or is in.
async fn find(
    s: &Index,
    config: &Sources,
    target: &str,
) -> anyhow::Result<(Found, Option<String>)> {
    let there = |yes: bool, opens: bool| match (yes, opens) {
        (false, _) => Found::Gone,
        (true, true) => Found::Opens,
        (true, false) => Found::Leaf,
    };
    let uuid = match Name::parse(target) {
        None => return Ok((Found::Gone, None)),
        Some(Name::Applet { id }) => {
            let runs = config.applet_ids().any(|a| a == id);
            return Ok((there(runs, id == ANNOTATIONS_APPLET), None));
        }
        Some(
            Name::Photo { .. } | Name::Handle(_) | Name::Annotation { .. } | Name::File { .. },
        ) => return Ok((Found::Leaf, None)),
        Some(Name::Contact { id }) => {
            return Ok((there(contact(&s.root, &id).await?.is_some(), false), None));
        }
        Some(Name::Node { id }) => id,
    };
    if let Some(area) = Area::by_uuid(&uuid) {
        let holds = !matches!(area, Area::Packages | Area::Config);
        return Ok((there(true, holds), None));
    }
    if config.group_of_node(&uuid).is_some() {
        return Ok((Found::Opens, None));
    }
    if config.step_of_node(&uuid).is_some() {
        return Ok((Found::Leaf, None));
    }
    if let Some(id) = config.source_of_data(&uuid) {
        let holds = !level(s, &source_data_uuid(id)).await?.is_empty();
        return Ok((there(true, holds), None));
    }
    Ok(match kept(s, &uuid).await? {
        None => (Found::Gone, None),
        Some(Kept::Home(e)) => (there(true, e.is_folder() && e.holds), None),
        Some(Kept::Indexed(n)) => (there(true, n.places_below), n.document_uuid),
        Some(Kept::Label(l, _)) => (there(true, l.has_labels), None),
    })
}

/// The groups `ids` names, each saying whether it runs a step and holds
/// a place.
async fn entries<'a>(
    s: &Index,
    config: &Sources,
    ids: impl Iterator<Item = &'a str>,
) -> anyhow::Result<Vec<GroupEntry>> {
    let ids: Vec<&str> = ids.collect();
    let data: Vec<String> = ids.iter().map(|id| source_data_uuid(id)).collect();
    let holding: HashSet<String> = s
        .repo
        .holding_places(&data)
        .await
        .map_err(|e| e.into_anyhow().context("list the sources that hold places"))?
        .into_iter()
        .collect();
    let holding: HashSet<String> = ids
        .iter()
        .zip(&data)
        .filter(|(_, uuid)| holding.contains(*uuid))
        .map(|(id, _)| id.to_string())
        .collect();
    Ok(group_entries(config, ids.into_iter(), &holding))
}

/// Every label a person made, read from the Annotations store without
/// being its writer; `None` on a library with no Annotations store. The
/// Annotations applet places them, but no applet can ask another, so this
/// one reads its store: fine while we own both.
async fn all_labels(root: &Path) -> anyhow::Result<Option<Vec<Label>>> {
    let Some(reader) = datalib_annotations::read::AnnotationsReader::open(root).await? else {
        return Ok(None);
    };
    let labels = reader.labels().await;
    reader.close().await;
    Ok(Some(labels?))
}

/// The uuids of the labels `l` is inside, from the top, then its own.
fn label_path(l: &Label, all: &[Label]) -> Vec<String> {
    let mut out = vec![l.label_uuid.clone()];
    let mut up = l.parent_uuid.clone();
    while let Some(p) = up.filter(|p| !out.contains(p)) {
        up = all
            .iter()
            .find(|x| x.label_uuid == p)
            .and_then(|x| x.parent_uuid.clone());
        out.push(p);
    }
    out.reverse();
    out
}

/// The contact `id` is now, read from the contacts store as the labels
/// are read from theirs; `None` on a library with no contacts store.
async fn contact(root: &Path, id: &str) -> anyhow::Result<Option<ContactSummary>> {
    let Some(reader) = datalib_contacts::read::ContactsReader::open(root).await? else {
        return Ok(None);
    };
    let found = reader.contact(id).await;
    reader.close().await;
    found
}

/// Every place directly in `parent`, a page at a time.
async fn level(s: &Index, parent: &str) -> anyhow::Result<Vec<Place>> {
    let mut out = Vec::new();
    let mut after = Key::default();
    loop {
        let page = s.repo.places(parent, &after, PAGE).await.map_err(|e| {
            e.into_anyhow()
                .context(format!("list the places in {parent}"))
        })?;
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
    use strum::VariantArray;

    const PLACE: &str = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";

    fn names(level: &[Child]) -> Vec<&str> {
        level.iter().map(|c| c.name.as_str()).collect()
    }

    fn area(a: Area) -> String {
        a.name().write()
    }

    /// A node is asked for by its `datalib:` name, and by nothing else: an
    /// area's uuid reads as the area, a document as its page's node, and
    /// the old route-only spellings and a group's or a step's retired
    /// names as nothing.
    #[test]
    fn a_node_is_asked_for_by_its_name() {
        assert_eq!(Node::parse(None), Some(Node::Top));
        assert_eq!(Node::parse(Some("")), Some(Node::Top));
        for &a in Area::VARIANTS {
            assert_eq!(Node::parse(Some(&area(a))), Some(Node::Area(a)));
        }
        assert_eq!(
            Node::parse(Some("datalib:applet/datalib_contacts")),
            Some(Node::Applet("datalib_contacts".into()))
        );
        assert_eq!(
            Node::parse(Some(&format!("datalib:node/{PLACE}"))),
            Some(Node::Uuid(PLACE.into()))
        );
        assert_eq!(
            Node::parse(Some(&format!("datalib:node/Ten-Forward-{PLACE}"))),
            Some(Node::Uuid(PLACE.into()))
        );
        for nothing in [
            "sources:",
            "source:slack",
            "step:slack/ingest",
            "contacts:label:",
            "manage:sources",
            PLACE,
            "datalib:photo/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10",
            "datalib:group/slack",
            "datalib:step/slack/ingest",
        ] {
            assert_eq!(Node::parse(Some(nothing)), None, "{nothing}");
        }
    }

    /// A group's and a step's node read as that group and step while the
    /// config has them, and as a uuid like any other once it does not.
    #[test]
    fn a_group_or_a_step_is_its_node_read_with_the_config() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            "[[groups]]\nid = \"slack\"\ntype = \"slack\"\n\n\
             [[steps]]\nid = \"slack/ingest\"\ncommand = \"true\"\n",
        )
        .unwrap();
        let config = Sources::read(root.path());
        let read = |name: String| Node::parse(Some(&name)).map(|n| n.of(&config));
        assert_eq!(read(group_name("slack")), Some(Node::Group("slack".into())));
        assert_eq!(
            read(step_name("slack/ingest")),
            Some(Node::Step("slack/ingest".into()))
        );
        assert_eq!(
            read(group_name("garmin")),
            Some(Node::Uuid(datalib_uri::library::group_uuid("garmin")))
        );
        assert_eq!(read(area(Area::Manage)), Some(Node::Area(Area::Manage)));
    }

    /// The top is the areas and *Home* whatever the config holds, each
    /// opening only on something; Manage always opens.
    #[test]
    fn the_top_is_the_areas_in_one_order() {
        let got = top(true, vec![applet_child(ANNOTATIONS_APPLET, 0)], false);
        assert_eq!(
            names(&got),
            [
                area(Area::Data),
                applet_name(ANNOTATIONS_APPLET),
                area(Area::Home),
                area(Area::Manage)
            ]
        );
        let labels: Vec<&str> = got.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Data", "Annotations", "Bookmarks", "Manage"]);
        assert_eq!(top(true, Vec::new(), false).len(), 3);
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, false, true]);
        let held = manage(true, false, true, true);
        assert_eq!(
            names(&held),
            [
                area(Area::SourcesTable),
                area(Area::Comparisons),
                area(Area::Indexes),
                area(Area::AllApplets),
                area(Area::Packages),
                area(Area::Config)
            ]
        );
        let opens: Vec<bool> = held.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, true, true, false, false]);
    }

    /// A group lists its steps, in the config's order, each named
    /// for its function until its chip says more.
    #[test]
    fn a_groups_steps_are_listed_in_the_order_given() {
        let got = steps(["slack/ingest", "slack/render_markdown"].into_iter());
        assert_eq!(
            names(&got),
            [
                step_name("slack/ingest"),
                step_name("slack/render_markdown")
            ]
        );
        assert_eq!(got[1].label, "render_markdown");
        assert_eq!(got[1].step.as_deref(), Some("slack/render_markdown"));
        assert!(got.iter().all(|c| !c.has_children));
    }

    /// The top lists Contacts and Annotations where the config runs them,
    /// Annotations opening on its labels; Manage › Applets lists every
    /// applet; Time series is a view of Data.
    #[test]
    fn the_applets_at_the_top_are_those_the_config_runs() {
        let running: HashSet<&str> = [
            "unified_grid_and_search_index",
            "datalib_contacts",
            "datalib_annotations",
        ]
        .into();
        let got = kept_applets(&running, 2);
        assert_eq!(
            names(&got),
            [
                "datalib:applet/datalib_contacts",
                "datalib:applet/datalib_annotations"
            ]
        );
        assert_eq!(got[0].label, "Contacts");
        assert!(!got[0].has_children);
        assert_eq!(got[1].label, "Annotations");
        assert!(got[1].has_children);
        assert!(!kept_applets(&running, 0)[1].has_children);
        let running: HashSet<&str> = ["unified_time_series_index", "datalib_contacts"].into();
        assert_eq!(
            names(&kept_applets(&running, 0)),
            ["datalib:applet/datalib_contacts"]
        );
        assert!(kept_applets(&HashSet::new(), 3).is_empty());
        let all = all_applets(["unified_grid_and_search_index"].into_iter(), 0);
        assert_eq!(
            names(&all),
            ["datalib:applet/unified_grid_and_search_index"]
        );
        assert_eq!(all[0].label, "unified_grid_and_search_index");
        assert_eq!(
            applet_path("datalib_contacts"),
            ["datalib:applet/datalib_contacts"]
        );
        assert_eq!(
            applet_path("unified_time_series_index"),
            [
                area(Area::Data),
                "datalib:applet/unified_time_series_index".to_string()
            ]
        );
        assert_eq!(
            applet_path("unified_grid_and_search_index")[1],
            area(Area::AllApplets)
        );
    }

    fn entry(id: &str, is_source: bool, has_steps: bool, holds_places: bool) -> GroupEntry {
        GroupEntry {
            id: id.into(),
            label: id.to_uppercase(),
            mark: Some(id.into()),
            is_source,
            has_steps,
            holds_places,
        }
    }

    /// Groups keep the order given and carry their name and mark. A
    /// source's group opens on its steps alone; a comparison's on its
    /// places too.
    #[test]
    fn groups_keep_the_config_order() {
        let got = groups(&[
            entry("slack", true, true, true),
            entry("garmin", true, false, true),
            entry("slack-diff", false, false, true),
        ]);
        assert_eq!(
            names(&got),
            [
                group_name("slack"),
                group_name("garmin"),
                group_name("slack-diff")
            ]
        );
        assert_eq!(got[0].label, "SLACK");
        assert_eq!(got[2].group.as_deref(), Some("slack-diff"));
        assert_eq!(got[0].mark.as_deref(), Some("slack"));
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, true]);
        assert!(got.iter().all(|c| c.source.is_none()));
    }

    /// *Data* lists each source's data node, minted from its id and
    /// naming its source, opening only on places.
    #[test]
    fn a_sources_data_is_a_node_of_its_own() {
        let got = data_nodes(&[
            entry("slack", true, true, true),
            entry("garmin", true, true, false),
        ]);
        assert_eq!(
            got[0].name,
            format!("datalib:node/{}", source_data_uuid("slack"))
        );
        assert_eq!(got[0].label, "SLACK");
        assert_eq!(got[0].mark.as_deref(), Some("slack"));
        assert_eq!(got[0].source.as_deref(), Some("slack"));
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false]);
    }

    /// A person's label is a node the Annotations applet places: its own
    /// level lists the labels directly in it, by name whatever their case,
    /// each saying how much is filed under it and whether labels lie
    /// inside it; its path runs through the labels it is in.
    #[test]
    fn labels_nest_under_the_annotations_applet() {
        let label = |uuid: &str, name: &str, parent: Option<&str>, has_labels| Label {
            label_uuid: uuid.into(),
            node: format!("datalib:node/{uuid}"),
            name: name.into(),
            parent_uuid: parent.map(str::to_string),
            role: None,
            path: Vec::new(),
            filed: 3,
            has_labels,
        };
        let all = [
            label("w", "work", None, true),
            label("c", "Clients", Some("w"), false),
            label("a", "Away team", None, false),
        ];
        let top = labels(&all, None);
        assert_eq!(names(&top), ["datalib:node/a", "datalib:node/w"]);
        assert_eq!(top[1].kind.as_deref(), Some(LABEL_KIND));
        assert_eq!(top[1].description.as_deref(), Some("3"));
        assert!(top[1].has_children && top[1].annotation_label);
        assert_eq!(names(&labels(&all, Some("w"))), ["datalib:node/c"]);
        assert_eq!(label_path(&all[1], &all), ["w", "c"]);
    }

    fn place(uuid: &str, sort_key: &str, name: Option<&str>, preview: Option<&str>) -> Place {
        Place {
            uuid: uuid.into(),
            sort_key: sort_key.into(),
            kind: "Slack Channel".into(),
            name: name.map(str::to_string),
            preview: preview.map(str::to_string),
            document_uuid: None,
            places_below: false,
            named_after: Vec::new(),
        }
    }

    /// A conversation's place carries who it is named after, in the
    /// order the index gave, each by handle where it has one and by the
    /// name shown where it does not.
    #[test]
    fn a_conversations_place_carries_its_people() {
        let mut dm = place("dm", "", Some("+447700900102"), None);
        dm.named_after = vec![
            SubjectPerson {
                value: "tel:+447700900102".into(),
                name: Some("+447700900102".into()),
                items: 4,
            },
            SubjectPerson {
                value: "Mr. Collins".into(),
                name: None,
                items: 0,
            },
        ];
        let got = places(vec![dm]);
        assert_eq!(
            got[0].people,
            [
                NamedPerson {
                    handle: Some("tel:+447700900102".into()),
                    shown: "+447700900102".into(),
                },
                NamedPerson {
                    handle: None,
                    shown: "Mr. Collins".into(),
                },
            ]
        );
        let json = serde_json::to_value(&got[0]).expect("serialize");
        assert_eq!(
            json["people"][1],
            serde_json::json!({"shown": "Mr. Collins"})
        );
        assert!(places(vec![place("c", "", Some("bridge"), None)])[0]
            .people
            .is_empty());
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
        assert_eq!(got[0].name, "datalib:node/a");
    }

    /// A folder of *Home* opens when it holds anything; a link opens when
    /// what it names can hold anything and is still there; a gone link is
    /// marked and keeps its name.
    #[test]
    fn home_lists_folders_and_links_as_the_store_orders_them() {
        let entry = |uuid: &str, name: &str, target: Option<&str>, holds: bool| Entry {
            uuid: uuid.into(),
            parent_uuid: None,
            name: name.into(),
            target: target.map(str::to_string),
            holds,
        };
        let node = format!("datalib:node/{PLACE}");
        let (slack, mail, download) = (
            group_name("slack"),
            group_name("tng_email"),
            step_name("slack/ingest"),
        );
        let entries = [
            entry("f", "Work", None, true),
            entry("e", "Empty", None, false),
            entry("s", "Slack", Some(&slack), false),
            entry("b", "#bridge", Some(&node), false),
            entry("d", "Mail", Some(&mail), false),
            entry("x", "Download", Some(&download), false),
        ];
        let got = home_level(&entries, |t| match t {
            t if t == mail => (Found::Gone, None),
            t if t == download => (Found::Leaf, None),
            t if t == node => (Found::Opens, Some(PLACE.to_string())),
            _ => (Found::Opens, None),
        });
        assert_eq!(
            names(&got),
            [
                "datalib:node/f",
                "datalib:node/e",
                "datalib:node/s",
                "datalib:node/b",
                "datalib:node/d",
                "datalib:node/x"
            ]
        );
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, true, true, false, false]);
        let gone: Vec<bool> = got.iter().map(|c| c.gone).collect();
        assert_eq!(gone, [false, false, false, false, true, false]);
        assert!(got.iter().all(|c| c.home));
        assert_eq!(got[3].target.as_deref(), Some(node.as_str()));
        let docs: Vec<Option<&str>> = got.iter().map(|c| c.doc.as_deref()).collect();
        assert_eq!(docs, [None, None, None, Some(PLACE), None, None]);
        assert_eq!(got[4].label, "Mail");
        assert_eq!(
            target_node(&Name::parse(&area(Area::Manage)).unwrap()),
            Some(Node::Area(Area::Manage))
        );
    }

    /// An area, a group of each kind and a place each live in one place
    /// in the tree: a source's group under *Manage › Sources*, its places
    /// under its data node in *Data*, a comparison's under the group; a
    /// thread lives at its nearest place, shown there.
    #[test]
    fn each_node_has_one_canonical_path() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("config.toml"),
            "[[groups]]\nid = \"slack\"\ntype = \"slack\"\n\n\
             [[groups]]\nid = \"slack-diff\"\ntype = \"diff\"\n",
        )
        .unwrap();
        let config = Sources::read(root.path());
        let data = format!("datalib:node/{}", source_data_uuid("slack"));
        assert_eq!(
            group_path(&config, "slack").unwrap(),
            [
                area(Area::Manage),
                area(Area::SourcesTable),
                group_name("slack")
            ]
        );
        assert_eq!(
            places_root_path(&config, "slack").unwrap(),
            [area(Area::Data), data.clone()]
        );
        assert_eq!(
            places_root_path(&config, "slack-diff"),
            group_path(&config, "slack-diff")
        );
        assert_eq!(
            config.source_of_data(&source_data_uuid("slack")),
            Some("slack")
        );
        assert_eq!(config.source_of_data(&source_data_uuid("slack-diff")), None);
        assert_eq!(
            area_path(Area::Config),
            [area(Area::Manage), area(Area::Config)]
        );
        assert_eq!(area_path(Area::Home), [area(Area::Home)]);
        let ancestor = |uuid: &str, is_place: bool| Ancestor {
            uuid: uuid.into(),
            is_place,
            source_id: "slack".into(),
        };
        let top = places_root_path(&config, "slack").unwrap();
        let (path, doc) = place_path(
            top.clone(),
            &[
                ancestor("t1", false),
                ancestor("bridge", true),
                ancestor("ws", true),
            ],
        );
        assert_eq!(
            path,
            [
                area(Area::Data),
                data,
                "datalib:node/ws".to_string(),
                "datalib:node/bridge".to_string()
            ]
        );
        assert_eq!(doc.as_deref(), Some("datalib:node/t1"));
        let (_, doc) = place_path(top, &[ancestor("bridge", true), ancestor("ws", true)]);
        assert_eq!(doc, None);
    }
}
