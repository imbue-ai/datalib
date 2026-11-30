//! `GET /library/children?node=…`: what lies directly under one node of
//! the Library tree, whatever kind of node it is. The tree reads every
//! level through this one route.
//!
//! The nodes it answers for, by the `node` it is given:
//! - none: the top, Datalib's areas: Sources, Applets, Home, Manage;
//! - `home:`: the folders and links a person keeps directly under *Home*
//!   (`home.rs`), and a folder's uuid, what is in it;
//! - a link's uuid: what lies under what it names, as if it were there;
//! - `sources:`: every source, in the config's order;
//! - `source:<group id>`: the group's steps in the config's order, then
//!   the places at its top;
//! - a place's uuid: the places in it;
//! - `applets:`: the applets a person opens, Contacts among them;
//! - `contacts:`: the labels your contacts carry;
//! - `manage:`: the Sources table, the comparisons, the indexes, every
//!   applet, the packages and `config.toml`;
//! - `manage:comparisons`, `manage:indexes`: those groups;
//! - `manage:applets`: every applet the config runs.
//!
//! The rest hold nothing: a step, a label, an applet, and the Manage
//! entries a pane shows (`manage:sources`, `manage:packages`,
//! `manage:config`).
//!
//! Every node with a `datalib:` name answers it as `name`: a group's and
//! a step's, a place's and a folder's or link's of *Home*
//! (`datalib:node/<uuid>`), and each node Datalib makes, whose uuid is
//! fixed in `ui/src/cards/libraryNodes.json`. That uuid is also how the
//! route is asked for one. `GET /library/node?node=` answers one node
//! itself, as its parent's level lists it: what a Library card rooted
//! there is called, and shows. `GET /library/path?node=` answers where a
//! node lives: its canonical path, the one place in the tree it is in, as
//! the nodes to open from the top down to it. A link of *Home* is
//! followed to what it names first, as `realpath` follows a symlink.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_contacts::LabelCount;
use datalib_home::{Entry, Target};
use datalib_unified_grid_and_search_index::places::{Ancestor, Key, Parent, Place};
use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

use super::columns::Sources;
use super::Index;

const LABEL: &str = "contacts:label:";
const GROUP: &str = "source:";
const STEP: &str = "step:";
const APPLET: &str = "applet:";
const MANAGED_APPLET: &str = "manage:applet:";
/// How a group's and a step's `datalib:` names begin (docs/dev/chips.md).
const GROUP_NAME: &str = "datalib:group/";
const STEP_NAME: &str = "datalib:step/";
const CONTACTS_APPLET: &str = "datalib_contacts";

/// A node Datalib makes that stands for no row of the config or the
/// index: an area of the top, an entry under Manage, and Contacts. Each
/// has a uuid of its own, fixed in `libraryNodes.json`, which the UI
/// reads too, so that it has a `datalib:node/` name like any other node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr, VariantArray)]
pub enum Fixed {
    #[strum(serialize = "sources:")]
    Sources,
    #[strum(serialize = "applets:")]
    Applets,
    #[strum(serialize = "home:")]
    Home,
    #[strum(serialize = "manage:")]
    Manage,
    #[strum(serialize = "contacts:")]
    Contacts,
    #[strum(serialize = "manage:sources")]
    SourcesTable,
    #[strum(serialize = "manage:comparisons")]
    Comparisons,
    #[strum(serialize = "manage:indexes")]
    Indexes,
    #[strum(serialize = "manage:applets")]
    AllApplets,
    #[strum(serialize = "manage:packages")]
    Packages,
    #[strum(serialize = "manage:config")]
    Config,
}

impl Fixed {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    fn label(self) -> &'static str {
        match self {
            Fixed::Sources | Fixed::SourcesTable => "Sources",
            Fixed::Applets | Fixed::AllApplets => "Applets",
            Fixed::Home => "Home",
            Fixed::Manage => "Manage",
            Fixed::Contacts => "Contacts",
            Fixed::Comparisons => "Comparisons",
            Fixed::Indexes => "Indexes",
            Fixed::Packages => "Packages",
            Fixed::Config => "config.toml",
        }
    }

    /// Its fixed uuid.
    pub fn uuid(self) -> &'static str {
        FIXED_UUIDS
            .get(self.as_str())
            .unwrap_or_else(|| panic!("libraryNodes.json has no uuid for {:?}", self.as_str()))
    }

    /// The node Datalib makes whose uuid is `uuid`.
    pub fn by_uuid(uuid: &str) -> Option<Self> {
        Fixed::VARIANTS.iter().copied().find(|f| f.uuid() == uuid)
    }

    fn child(self, has_children: bool) -> Child {
        Child {
            id: self.as_str().to_string(),
            label: self.label().to_string(),
            has_children,
            name: Some(node_name(self.uuid())),
            ..Default::default()
        }
    }
}

/// Each node Datalib makes, by its spelling, to its uuid: one file the UI
/// reads as well (`ui/src/cards/libraryNodes.json`).
static FIXED_UUIDS: std::sync::LazyLock<HashMap<String, String>> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../ui/src/cards/libraryNodes.json"))
        .expect("libraryNodes.json is a map of spellings to uuids")
});

fn node_name(uuid: &str) -> String {
    datalib_uri::Name::node(uuid).write()
}

/// A node of the tree, as its `node` spells it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Top,
    Fixed(Fixed),
    Label(String),
    /// A `[[groups]]` entry: a source, a comparison or an index.
    Group(String),
    Step(String),
    /// An applet a person opens, under *Applets*.
    Applet(String),
    /// An applet the config runs, under *Manage › Applets*.
    ManagedApplet(String),
    Place(String),
}

impl Node {
    /// `None` for a spelling no node has: a place is named by its uuid
    /// alone, since what is asked goes into a query.
    pub fn parse(spelled: Option<&str>) -> Option<Node> {
        let Some(s) = spelled.filter(|s| !s.is_empty()) else {
            return Some(Node::Top);
        };
        if let Ok(fixed) = s.parse::<Fixed>() {
            return Some(Node::Fixed(fixed));
        }
        let named = |prefix: &str, node: fn(String) -> Node| {
            s.strip_prefix(prefix)
                .map(|id| (!id.is_empty()).then(|| node(id.to_string())))
        };
        if let Some(label) = s.strip_prefix(LABEL) {
            return Some(Node::Label(label.to_string()));
        }
        named(MANAGED_APPLET, Node::ManagedApplet)
            .or_else(|| named(GROUP, Node::Group))
            .or_else(|| named(STEP, Node::Step))
            .or_else(|| named(APPLET, Node::Applet))
            .unwrap_or_else(|| {
                if let Some(fixed) = Fixed::by_uuid(s) {
                    return Some(Node::Fixed(fixed));
                }
                datalib_uuid_text::is_dashed(s).then(|| Node::Place(s.to_string()))
            })
    }
}

/// One child, as the tree draws it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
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
    /// A group's mark, by its icon name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    /// A folder or a link a person keeps under *Home*.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub home: bool,
    /// What a link names; absent for everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// A link whose target the library no longer has.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// The `datalib:` name it is called by, where it has one: what a
    /// link to it names and a pin of it opens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A group as a level lists it: its id, the name the config gives it,
/// its mark, and whether it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry {
    pub id: String,
    pub label: String,
    pub mark: Option<String>,
    pub has_children: bool,
}

/// The top: Datalib's areas, in the one order they always have. *Home*
/// is the person's own; everything else is Datalib's.
pub fn top(sources: bool, applets: bool, home: bool) -> Vec<Child> {
    vec![
        Fixed::Sources.child(sources),
        Fixed::Applets.child(applets),
        Fixed::Home.child(home),
        Fixed::Manage.child(true),
    ]
}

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
/// it names does; `found` says that of each link's target.
pub fn home_level(entries: &[Entry], found: impl Fn(&str) -> Found) -> Vec<Child> {
    entries
        .iter()
        .map(|e| {
            let found = e.target.as_deref().map(&found);
            Child {
                id: e.uuid.clone(),
                label: e.name.clone(),
                has_children: found.map_or(e.holds, |f| f == Found::Opens),
                home: true,
                target: e.target.clone(),
                gone: found == Some(Found::Gone),
                name: Some(node_name(&e.uuid)),
                ..Default::default()
            }
        })
        .collect()
}

/// The node of the tree a link's target is, for listing what is under
/// it; `None` for a target that holds nothing here (a step, a document,
/// a photo).
pub fn target_node(t: &Target) -> Option<Node> {
    match t {
        Target::Group(id) => Some(Node::Group(id.clone())),
        Target::Name(datalib_uri::Name::Node { id }) => {
            Node::parse(Some(id)).filter(|n| matches!(n, Node::Place(_) | Node::Fixed(_)))
        }
        Target::Step(_) | Target::Name(_) => None,
    }
}

/// What *Manage* holds: the Sources table, the groups that are not
/// sources, every applet, the packages and the config, in that order.
pub fn manage(comparisons: bool, indexes: bool, applets: bool) -> Vec<Child> {
    vec![
        Fixed::SourcesTable.child(false),
        Fixed::Comparisons.child(comparisons),
        Fixed::Indexes.child(indexes),
        Fixed::AllApplets.child(applets),
        Fixed::Packages.child(false),
        Fixed::Config.child(false),
    ]
}

/// A level of groups, in the order given: the config's.
pub fn groups(entries: &[GroupEntry]) -> Vec<Child> {
    entries
        .iter()
        .map(|g| Child {
            id: format!("{GROUP}{}", g.id),
            label: g.label.clone(),
            kind: None,
            description: None,
            has_children: g.has_children,
            doc: None,
            mark: g.mark.clone(),
            name: Some(format!("{GROUP_NAME}{}", g.id)),
            ..Default::default()
        })
        .collect()
}

/// A group's steps, each by its id and labelled by the function its id
/// ends in; its chip says what the Sources table calls it once the
/// server answers.
pub fn steps<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<Child> {
    ids.map(|id| Child {
        id: format!("{STEP}{id}"),
        label: id.rsplit('/').next().unwrap_or(id).to_string(),
        name: Some(format!("{STEP_NAME}{id}")),
        ..Default::default()
    })
    .collect()
}

/// The applets a person opens, each with the node it is: the applet's id,
/// its node, and its name. `appletBrowseSource` in
/// `ui/src/cards/cardSources.ts` names the card each node shows. An
/// applet that only serves other screens (the grid and search index) has
/// none.
const SCREENS: [(&str, Option<Fixed>, &str); 2] = [
    (CONTACTS_APPLET, Some(Fixed::Contacts), "Contacts"),
    ("unified_time_series_index", None, "Time series"),
];

/// *Applets*: those of `SCREENS` the config runs, in that order. Contacts
/// holds its labels, `labels` of them.
pub fn screens(running: &HashSet<&str>, labels: usize) -> Vec<Child> {
    SCREENS
        .iter()
        .filter(|(id, _, _)| running.contains(id))
        .map(|&(id, fixed, name)| {
            let label = name.to_string();
            match fixed {
                Some(fixed) => Child {
                    label,
                    ..fixed.child(labels > 0)
                },
                None => Child {
                    id: format!("{APPLET}{id}"),
                    label,
                    ..Default::default()
                },
            }
        })
        .collect()
}

/// *Manage › Applets*: every applet the config runs, by its id.
pub fn all_applets<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<Child> {
    ids.map(|id| Child {
        id: format!("{MANAGED_APPLET}{id}"),
        label: id.to_string(),
        kind: None,
        description: None,
        has_children: false,
        doc: None,
        mark: None,
        ..Default::default()
    })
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
            ..Default::default()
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
                name: Some(node_name(&p.uuid)),
                id: p.uuid,
                kind: Some(p.kind),
                description: None,
                has_children: p.places_below,
                doc: p.markdown_uuid,
                mark: None,
                ..Default::default()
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

/// The groups `ids` names, with the name and mark the grid gives each;
/// one opens when it runs a step or holds a place.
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
            has_children: config.steps_of(id).next().is_some() || holding.contains(id),
        }
    })
    .collect()
}

/// Where a node Datalib makes lives: an area at the top, Contacts under
/// *Applets*, the rest under *Manage*.
pub fn fixed_path(fixed: Fixed) -> Vec<String> {
    let at = |path: &[Fixed]| path.iter().map(|f| f.as_str().to_string()).collect();
    match fixed {
        Fixed::Sources | Fixed::Applets | Fixed::Home | Fixed::Manage => at(&[fixed]),
        Fixed::Contacts => at(&[Fixed::Applets, Fixed::Contacts]),
        Fixed::SourcesTable
        | Fixed::Comparisons
        | Fixed::Indexes
        | Fixed::AllApplets
        | Fixed::Packages
        | Fixed::Config => at(&[Fixed::Manage, fixed]),
    }
}

/// Where a group lives: a source under *Sources*, a comparison and an
/// index under *Manage*; `None` for one the config does not have.
pub fn group_path(config: &Sources, id: &str) -> Option<Vec<String>> {
    let under = if config.source_ids().any(|g| g == id) {
        fixed_path(Fixed::Sources)
    } else if config.comparison_ids().any(|g| g == id) {
        fixed_path(Fixed::Comparisons)
    } else if config.index_ids().any(|g| g == id) {
        fixed_path(Fixed::Indexes)
    } else {
        return None;
    };
    Some([under, vec![format!("{GROUP}{id}")]].concat())
}

/// Where a node of a source's tree lives, given the node and those above
/// it, its own first: under its group, each place above it in turn. A node
/// that is no place (a thread, a page that is no place) is not in the tree,
/// so its path ends at its nearest place and it is the document shown there.
pub fn place_path(group: Vec<String>, ancestors: &[Ancestor]) -> (Vec<String>, Option<String>) {
    let places = ancestors
        .iter()
        .rev()
        .filter(|a| a.is_place)
        .map(|a| a.uuid.clone());
    let doc = ancestors
        .first()
        .filter(|a| !a.is_place)
        .map(|a| a.uuid.clone());
    ([group, places.collect()].concat(), doc)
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
                "{:?} names no node: ask for none (the top), one of {}, \
                 \"contacts:label:<label>\", \"source:<group id>\", \"step:<step id>\", \
                 \"applet:<applet id>\", \"manage:applet:<applet id>\", or a uuid: of a \
                 place, of a folder or link under Home, or of one of those",
                spelled.unwrap_or_default(),
                Fixed::VARIANTS
                    .iter()
                    .map(|f| format!("{:?}", f.as_str()))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        )
    })
}

fn failed(e: anyhow::Error) -> Refusal {
    refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
}

pub async fn handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<Response>, Refusal> {
    let node = node_of(p.node.as_deref())?;
    let config = Sources::read(&s.root);
    let children = level_of(&s, &config, node, true).await.map_err(failed)?;
    Ok(Json(Response { children }))
}

#[derive(Debug, Serialize)]
pub struct NodeResponse {
    node: Child,
}

/// `GET /library/node?node=`: one node itself, as its parent's level
/// lists it; 404 for one this library does not have, and for the top,
/// which is no node of its own.
pub async fn node_handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<NodeResponse>, Refusal> {
    let node = node_of(p.node.as_deref())?;
    let config = Sources::read(&s.root);
    match self_of(&s, &config, node).await.map_err(failed)? {
        Some(node) => Ok(Json(NodeResponse { node })),
        None => Err(refuse(
            StatusCode::NOT_FOUND,
            format!("this library has no node {:?}", p.node.unwrap_or_default()),
        )),
    }
}

/// `node` as the level holding it lists it, or `None` when the library
/// does not have it.
async fn self_of(s: &Index, config: &Sources, node: Node) -> anyhow::Result<Option<Child>> {
    let opens = !level_of(s, config, node.clone(), true).await?.is_empty();
    let running: HashSet<&str> = config.applet_ids().collect();
    let only = |level: Vec<Child>| {
        level.into_iter().next().map(|c| Child {
            has_children: opens,
            ..c
        })
    };
    Ok(match node {
        Node::Top => None,
        Node::Fixed(fixed) => Some(fixed.child(opens)),
        Node::Label(label) => only(labels(&[LabelCount { label, contacts: 0 }])).map(|c| Child {
            description: None,
            ..c
        }),
        Node::Group(id) if config.has_group(&id) => only(groups(&group_entries(
            config,
            [id.as_str()].into_iter(),
            &HashSet::new(),
        ))),
        Node::Step(id) if config.has_step(&id) => only(steps([id.as_str()].into_iter())),
        Node::Applet(id) => only(
            screens(&running, 0)
                .into_iter()
                .filter(|c| c.id == format!("{APPLET}{id}"))
                .collect(),
        ),
        Node::ManagedApplet(id) if running.contains(id.as_str()) => {
            only(all_applets([id.as_str()].into_iter()))
        }
        Node::Group(_) | Node::Step(_) | Node::ManagedApplet(_) => None,
        Node::Place(uuid) => match s.home.entry(&uuid).await? {
            Some(e) => {
                let found = match e.target.as_deref() {
                    Some(t) => Some(find(s, config, t).await?),
                    None => None,
                };
                only(home_level(&[e], |_| found.unwrap_or(Found::Leaf)))
            }
            None => s
                .repo
                .node(&uuid)
                .await
                .map_err(|e| anyhow::anyhow!("look up the node {uuid}: {e}"))?
                .map(|n| Child {
                    label: n.name.clone().unwrap_or_else(|| n.kind.clone()),
                    name: Some(node_name(&n.uuid)),
                    id: n.uuid,
                    kind: Some(n.kind),
                    doc: n.markdown_uuid,
                    has_children: opens,
                    ..Default::default()
                }),
        },
    })
}

/// Where a node lives: the nodes to open from the top down to it, and,
/// for a node the tree does not list (a thread), the document to show at
/// the last of them.
#[derive(Debug, Serialize)]
pub struct PathResponse {
    path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    doc: Option<String>,
}

/// `GET /library/path?node=`: where `node` lives, its canonical path; a
/// link of *Home* answers where what it names lives. 404 for a node the
/// library does not have, a link whose target is gone among them.
pub async fn path_handler(
    State(s): State<Index>,
    Query(p): Query<Params>,
) -> Result<Json<PathResponse>, Refusal> {
    let node = node_of(p.node.as_deref())?;
    let config = Sources::read(&s.root);
    match canonical(&s, &config, node, true).await.map_err(failed)? {
        Some((path, doc)) => Ok(Json(PathResponse { path, doc })),
        None => Err(refuse(
            StatusCode::NOT_FOUND,
            format!("this library has no node {:?}", p.node.unwrap_or_default()),
        )),
    }
}

/// Where `node` lives, following a link of *Home* when `follow` (once: a
/// link to a link lives nowhere); `None` when the library does not have it.
async fn canonical(
    s: &Index,
    config: &Sources,
    node: Node,
    follow: bool,
) -> anyhow::Result<Option<(Vec<String>, Option<String>)>> {
    let alone = |path: Vec<String>| Some((path, None));
    Ok(match node {
        Node::Top => alone(Vec::new()),
        Node::Fixed(fixed) => alone(fixed_path(fixed)),
        Node::Label(label) => {
            alone([fixed_path(Fixed::Contacts), vec![format!("{LABEL}{label}")]].concat())
        }
        Node::Applet(id) => alone(vec![
            Fixed::Applets.as_str().to_string(),
            format!("{APPLET}{id}"),
        ]),
        Node::ManagedApplet(id) => alone(
            [
                fixed_path(Fixed::AllApplets),
                vec![format!("{MANAGED_APPLET}{id}")],
            ]
            .concat(),
        ),
        Node::Group(id) => group_path(config, &id).and_then(alone),
        Node::Step(id) if config.has_step(&id) => {
            let group = id.split('/').next().unwrap_or_default();
            group_path(config, group)
                .map(|path| [path, vec![format!("{STEP}{id}")]].concat())
                .and_then(alone)
        }
        Node::Step(_) => None,
        Node::Place(uuid) => match s.home.entry(&uuid).await? {
            Some(e) if e.is_folder() => {
                let mut path = vec![uuid.clone()];
                let mut up = e.parent_uuid;
                while let Some(parent) = up {
                    up = s.home.entry(&parent).await?.and_then(|p| p.parent_uuid);
                    path.push(parent);
                }
                path.push(Fixed::Home.as_str().to_string());
                path.reverse();
                alone(path)
            }
            Some(link) => match link.target.as_deref().and_then(Target::parse) {
                Some(target) if follow => match spelled(&target) {
                    Some(node) => Box::pin(canonical(s, config, node, false)).await?,
                    None => None,
                },
                _ => None,
            },
            None => {
                let ancestors = s
                    .repo
                    .ancestors(&uuid)
                    .await
                    .map_err(|e| anyhow::anyhow!("read the nodes above {uuid}: {e}"))?;
                match ancestors.first() {
                    None => None,
                    Some(own) => group_path(config, &own.source_id)
                        .map(|group| place_path(group, &ancestors)),
                }
            }
        },
    })
}

/// The tree's node a link's target is: a group, a step, or a node or a
/// document by its uuid. `None` for a photo, which lives in no tree.
fn spelled(target: &Target) -> Option<Node> {
    match target {
        Target::Group(id) => Some(Node::Group(id.clone())),
        Target::Step(id) => Some(Node::Step(id.clone())),
        Target::Name(datalib_uri::Name::Node { id }) => Node::parse(Some(id)),
        Target::Name(datalib_uri::Name::Doc { page, .. }) => Some(Node::Place(page.clone())),
        Target::Name(datalib_uri::Name::Photo { .. }) => None,
    }
}

/// What lies directly under `node`. A link is followed to what it names
/// when `follow`, and only then: a link to a link opens onto nothing.
async fn level_of(
    s: &Index,
    config: &Sources,
    node: Node,
    follow: bool,
) -> anyhow::Result<Vec<Child>> {
    let running: HashSet<&str> = config.applet_ids().collect();
    Ok(match node {
        Node::Top => top(
            config.source_ids().next().is_some(),
            !screens(&running, 0).is_empty(),
            !s.home.children(None).await?.is_empty(),
        ),
        Node::Fixed(Fixed::Sources) => group_level(s, config, config.source_ids()).await?,
        Node::Fixed(Fixed::Applets) => {
            let labels = if running.contains(CONTACTS_APPLET) {
                label_counts(&s.root).await?.map_or(0, |c| c.len())
            } else {
                0
            };
            screens(&running, labels)
        }
        Node::Fixed(Fixed::Home) => home_children(s, config, None).await?,
        Node::Fixed(Fixed::Contacts) => labels(&label_counts(&s.root).await?.unwrap_or_default()),
        Node::Fixed(Fixed::Manage) => manage(
            config.comparison_ids().next().is_some(),
            config.index_ids().next().is_some(),
            !running.is_empty(),
        ),
        Node::Fixed(Fixed::Comparisons) => group_level(s, config, config.comparison_ids()).await?,
        Node::Fixed(Fixed::Indexes) => group_level(s, config, config.index_ids()).await?,
        Node::Fixed(Fixed::AllApplets) => all_applets(config.applet_ids()),
        Node::Fixed(Fixed::SourcesTable | Fixed::Packages | Fixed::Config)
        | Node::Label(_)
        | Node::Step(_)
        | Node::Applet(_)
        | Node::ManagedApplet(_) => Vec::new(),
        Node::Group(id) => {
            let mut out = steps(config.steps_of(&id));
            out.extend(places(level(s, &Parent::SourceTop(id.clone())).await?));
            out
        }
        Node::Place(uuid) => match s.home.entry(&uuid).await? {
            Some(e) if e.is_folder() => home_children(s, config, Some(&uuid)).await?,
            Some(link) => {
                let named = link.target.as_deref().and_then(Target::parse);
                match named.as_ref().and_then(target_node) {
                    Some(node) if follow => Box::pin(level_of(s, config, node, false)).await?,
                    _ => Vec::new(),
                }
            }
            None => places(level(s, &Parent::Node(uuid)).await?),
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
    Ok(home_level(&entries, |t| found[t]))
}

/// What the library has of `target`: a group or a step while the config
/// names it, a node the index holds or a folder or link of *Home*, a
/// document whose node the index holds. A photo is never called gone.
async fn find(s: &Index, config: &Sources, target: &str) -> anyhow::Result<Found> {
    let there = |yes: bool, opens: bool| match (yes, opens) {
        (false, _) => Found::Gone,
        (true, true) => Found::Opens,
        (true, false) => Found::Leaf,
    };
    let (node, is_doc) = match Target::parse(target) {
        None => return Ok(Found::Gone),
        Some(Target::Group(id)) => return Ok(there(config.has_group(&id), true)),
        Some(Target::Step(id)) => return Ok(there(config.has_step(&id), false)),
        Some(Target::Name(datalib_uri::Name::Photo { .. })) => return Ok(Found::Leaf),
        Some(Target::Name(datalib_uri::Name::Node { id })) => (id, false),
        Some(Target::Name(datalib_uri::Name::Doc { page, .. })) => (page, true),
    };
    if let Some(fixed) = Fixed::by_uuid(&node) {
        let holds = !matches!(fixed, Fixed::SourcesTable | Fixed::Packages | Fixed::Config);
        return Ok(there(!is_doc, holds));
    }
    if let Some(e) = s.home.entry(&node).await? {
        return Ok(there(true, !is_doc && e.is_folder() && e.holds));
    }
    let indexed = s
        .repo
        .node(&node)
        .await
        .map_err(|e| anyhow::anyhow!("look up the node {node}: {e}"))?;
    Ok(match indexed {
        None => Found::Gone,
        Some(n) => there(true, !is_doc && n.places_below),
    })
}

/// A level of the groups `ids` names, each opening when it runs a step
/// or holds a place.
async fn group_level<'a>(
    s: &Index,
    config: &Sources,
    ids: impl Iterator<Item = &'a str>,
) -> anyhow::Result<Vec<Child>> {
    let holding: HashSet<String> = s
        .repo
        .sources_with_places()
        .await
        .map_err(|e| anyhow::anyhow!("list the sources that hold places: {e}"))?
        .into_iter()
        .collect();
    Ok(groups(&group_entries(config, ids, &holding)))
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
        for &fixed in Fixed::VARIANTS {
            assert_eq!(Node::parse(Some(fixed.as_str())), Some(Node::Fixed(fixed)));
        }
        assert_eq!(
            Node::parse(Some("contacts:label:senior-staff")),
            Some(Node::Label("senior-staff".into()))
        );
        assert_eq!(
            Node::parse(Some("source:slack")),
            Some(Node::Group("slack".into()))
        );
        assert_eq!(
            Node::parse(Some("step:slack/ingest")),
            Some(Node::Step("slack/ingest".into()))
        );
        assert_eq!(
            Node::parse(Some("applet:unified_time_series_index")),
            Some(Node::Applet("unified_time_series_index".into()))
        );
        assert_eq!(
            Node::parse(Some("manage:applet:datalib_contacts")),
            Some(Node::ManagedApplet("datalib_contacts".into()))
        );
        assert_eq!(Node::parse(Some(PLACE)), Some(Node::Place(PLACE.into())));
        for nothing in [
            "source:",
            "step:",
            "applet:",
            "manage:applet:",
            "manage:x",
            "../config.toml",
        ] {
            assert_eq!(Node::parse(Some(nothing)), None, "{nothing}");
        }
    }

    fn ids(level: &[Child]) -> Vec<&str> {
        level.iter().map(|c| c.id.as_str()).collect()
    }

    /// The top is Datalib's areas and *Home* whatever the config holds,
    /// each opening only on something; Manage always opens.
    #[test]
    fn the_top_is_datalibs_areas_in_one_order() {
        let got = top(true, false, false);
        assert_eq!(ids(&got), ["sources:", "applets:", "home:", "manage:"]);
        let labels: Vec<&str> = got.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Sources", "Applets", "Home", "Manage"]);
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, false, true]);
        assert_eq!(
            ids(&manage(false, true, true)),
            [
                "manage:sources",
                "manage:comparisons",
                "manage:indexes",
                "manage:applets",
                "manage:packages",
                "manage:config"
            ]
        );
        let opens: Vec<bool> = manage(false, true, true)
            .iter()
            .map(|c| c.has_children)
            .collect();
        assert_eq!(opens, [false, false, true, true, false, false]);
    }

    /// A group lists its steps first, in the config's order, each named
    /// for its function until its chip says more.
    #[test]
    fn a_groups_steps_are_listed_by_id_in_the_order_given() {
        let got = steps(["slack/ingest", "slack/render_markdown"].into_iter());
        assert_eq!(
            ids(&got),
            ["step:slack/ingest", "step:slack/render_markdown"]
        );
        assert_eq!(got[1].label, "render_markdown");
        assert!(got.iter().all(|c| !c.has_children));
    }

    /// Applets lists only the applets a person opens that the config runs;
    /// Manage › Applets lists every one it runs.
    #[test]
    fn applets_are_the_screens_the_config_runs() {
        let running: HashSet<&str> = ["unified_grid_and_search_index", "datalib_contacts"].into();
        let got = screens(&running, 2);
        assert_eq!(ids(&got), ["contacts:"]);
        assert!(got[0].has_children);
        assert!(!screens(&running, 0)[0].has_children);
        let running: HashSet<&str> = ["unified_time_series_index", "datalib_contacts"].into();
        let got = screens(&running, 0);
        assert_eq!(ids(&got), ["contacts:", "applet:unified_time_series_index"]);
        assert_eq!(got[1].label, "Time series");
        assert!(screens(&HashSet::new(), 3).is_empty());
        assert_eq!(
            ids(&all_applets(["unified_grid_and_search_index"].into_iter())),
            ["manage:applet:unified_grid_and_search_index"]
        );
    }

    /// Groups keep the order given and carry their name and mark.
    #[test]
    fn groups_keep_the_config_order() {
        let entry = |id: &str, has_children| GroupEntry {
            id: id.into(),
            label: id.to_uppercase(),
            mark: Some(id.into()),
            has_children,
        };
        let got = groups(&[entry("slack", true), entry("garmin", false)]);
        assert_eq!(ids(&got), ["source:slack", "source:garmin"]);
        assert_eq!(got[0].label, "SLACK");
        assert_eq!(got[0].mark.as_deref(), Some("slack"));
        assert!(!got[1].has_children);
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
        let entries = [
            entry("f", "Work", None, true),
            entry("e", "Empty", None, false),
            entry("s", "Slack", Some("datalib:group/slack"), false),
            entry("b", "#bridge", Some(&node), false),
            entry("d", "Mail", Some("datalib:group/tng_email"), false),
            entry("x", "Download", Some("datalib:step/slack/ingest"), false),
        ];
        let got = home_level(&entries, |t| match t {
            "datalib:group/tng_email" => Found::Gone,
            "datalib:step/slack/ingest" => Found::Leaf,
            _ => Found::Opens,
        });
        assert_eq!(ids(&got), ["f", "e", "s", "b", "d", "x"]);
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, true, true, false, false]);
        let gone: Vec<bool> = got.iter().map(|c| c.gone).collect();
        assert_eq!(gone, [false, false, false, false, true, false]);
        assert!(got.iter().all(|c| c.home));
        assert_eq!(got[3].target.as_deref(), Some(node.as_str()));
        assert_eq!(got[4].label, "Mail");
    }

    /// Every node Datalib makes has a uuid of its own in the one file the
    /// UI reads too, none shared, and is asked for by it as by its
    /// spelling; its `name` is that uuid's.
    #[test]
    fn each_node_datalib_makes_has_a_fixed_uuid() {
        let mut seen = HashSet::new();
        for &fixed in Fixed::VARIANTS {
            let uuid = fixed.uuid();
            assert!(datalib_uuid_text::is_dashed(uuid), "{fixed:?}: {uuid}");
            assert!(seen.insert(uuid), "{fixed:?} shares {uuid}");
            assert_eq!(Node::parse(Some(uuid)), Some(Node::Fixed(fixed)));
            assert_eq!(
                fixed.child(false).name,
                Some(format!("datalib:node/{uuid}"))
            );
        }
        assert_eq!(
            FIXED_UUIDS.len(),
            Fixed::VARIANTS.len(),
            "a uuid for no node"
        );
        assert_eq!(Node::parse(Some(PLACE)), Some(Node::Place(PLACE.into())));
        assert_eq!(
            target_node(&Target::parse(&format!("datalib:node/{}", Fixed::Manage.uuid())).unwrap()),
            Some(Node::Fixed(Fixed::Manage))
        );
    }

    /// A node Datalib makes, a group of each kind and a place each live in
    /// one place in the tree; a thread lives at its nearest place, shown
    /// there.
    #[test]
    fn each_node_has_one_canonical_path() {
        assert_eq!(fixed_path(Fixed::Contacts), ["applets:", "contacts:"]);
        assert_eq!(fixed_path(Fixed::Config), ["manage:", "manage:config"]);
        assert_eq!(fixed_path(Fixed::Home), ["home:"]);
        let ancestor = |uuid: &str, is_place: bool| Ancestor {
            uuid: uuid.into(),
            is_place,
            source_id: "slack".into(),
        };
        let group = vec!["sources:".to_string(), "source:slack".to_string()];
        let (path, doc) = place_path(
            group.clone(),
            &[
                ancestor("t1", false),
                ancestor("bridge", true),
                ancestor("ws", true),
            ],
        );
        assert_eq!(path, ["sources:", "source:slack", "ws", "bridge"]);
        assert_eq!(doc.as_deref(), Some("t1"));
        let (path, doc) = place_path(group, &[ancestor("bridge", true), ancestor("ws", true)]);
        assert_eq!(path, ["sources:", "source:slack", "ws", "bridge"]);
        assert_eq!(doc, None);
    }
}
