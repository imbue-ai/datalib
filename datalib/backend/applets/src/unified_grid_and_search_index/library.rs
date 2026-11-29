//! `GET /library/children?node=…`: what lies directly under one node of
//! the Library tree, whatever kind of node it is. The tree reads every
//! level through this one route, so a folder a person makes
//! (docs/dev/plans/library_tree.md §3) can later sit in any level beside
//! what Datalib lists there.
//!
//! The nodes it answers for, by the `node` it is given:
//! - none: the top, Datalib's areas: Sources, Applets, Manage;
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

use std::collections::HashSet;
use std::path::Path;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use datalib_contacts::LabelCount;
use datalib_unified_grid_and_search_index::places::{Key, Parent, Place};
use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

use super::columns::Sources;
use super::Index;

const LABEL: &str = "contacts:label:";
const GROUP: &str = "source:";
const STEP: &str = "step:";
const APPLET: &str = "applet:";
const MANAGED_APPLET: &str = "manage:applet:";
const CONTACTS_APPLET: &str = "datalib_contacts";

/// A node Datalib makes that stands for no row of the config or the
/// index: an area of the top, an entry under Manage, and Contacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr, VariantArray)]
pub enum Fixed {
    #[strum(serialize = "sources:")]
    Sources,
    #[strum(serialize = "applets:")]
    Applets,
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
            Fixed::Manage => "Manage",
            Fixed::Contacts => "Contacts",
            Fixed::Comparisons => "Comparisons",
            Fixed::Indexes => "Indexes",
            Fixed::Packages => "Packages",
            Fixed::Config => "config.toml",
        }
    }

    fn child(self, has_children: bool) -> Child {
        Child {
            id: self.as_str().to_string(),
            label: self.label().to_string(),
            kind: None,
            description: None,
            has_children,
            doc: None,
            mark: None,
        }
    }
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
            .unwrap_or_else(|| datalib_uuid_text::is_dashed(s).then(|| Node::Place(s.to_string())))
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
    /// A group's mark, by its icon name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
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

/// The top: Datalib's areas, in the one order they always have. *Home*,
/// the person's own, joins them with folders (§3 of the plan).
pub fn top(sources: bool, applets: bool) -> Vec<Child> {
    vec![
        Fixed::Sources.child(sources),
        Fixed::Applets.child(applets),
        Fixed::Manage.child(true),
    ]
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
        kind: None,
        description: None,
        has_children: false,
        doc: None,
        mark: None,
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
            let (node, has_children) = match fixed {
                Some(fixed) => (fixed.as_str().to_string(), labels > 0),
                None => (format!("{APPLET}{id}"), false),
            };
            Child {
                id: node,
                label: name.to_string(),
                kind: None,
                description: None,
                has_children,
                doc: None,
                mark: None,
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
                "{:?} names no node: ask for none (the top), one of {}, \
                 \"contacts:label:<label>\", \"source:<group id>\", \"step:<step id>\", \
                 \"applet:<applet id>\", \"manage:applet:<applet id>\" or a place's uuid",
                p.node.unwrap_or_default(),
                Fixed::VARIANTS
                    .iter()
                    .map(|f| format!("{:?}", f.as_str()))
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
        )
    })?;
    let failed = |e: anyhow::Error| refuse(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"));
    let config = Sources::read(&s.root);
    let running: HashSet<&str> = config.applet_ids().collect();
    let children = match node {
        Node::Top => top(
            config.source_ids().next().is_some(),
            !screens(&running, 0).is_empty(),
        ),
        Node::Fixed(Fixed::Sources) => group_level(&s, &config, config.source_ids())
            .await
            .map_err(failed)?,
        Node::Fixed(Fixed::Applets) => {
            let labels = if running.contains(CONTACTS_APPLET) {
                label_counts(&s.root)
                    .await
                    .map_err(failed)?
                    .map_or(0, |c| c.len())
            } else {
                0
            };
            screens(&running, labels)
        }
        Node::Fixed(Fixed::Contacts) => labels(
            &label_counts(&s.root)
                .await
                .map_err(failed)?
                .unwrap_or_default(),
        ),
        Node::Fixed(Fixed::Manage) => manage(
            config.comparison_ids().next().is_some(),
            config.index_ids().next().is_some(),
            !running.is_empty(),
        ),
        Node::Fixed(Fixed::Comparisons) => group_level(&s, &config, config.comparison_ids())
            .await
            .map_err(failed)?,
        Node::Fixed(Fixed::Indexes) => group_level(&s, &config, config.index_ids())
            .await
            .map_err(failed)?,
        Node::Fixed(Fixed::AllApplets) => all_applets(config.applet_ids()),
        Node::Fixed(Fixed::SourcesTable | Fixed::Packages | Fixed::Config)
        | Node::Label(_)
        | Node::Step(_)
        | Node::Applet(_)
        | Node::ManagedApplet(_) => Vec::new(),
        Node::Group(id) => {
            let mut out = steps(config.steps_of(&id));
            out.extend(places(
                level(&s, &Parent::SourceTop(id.clone()))
                    .await
                    .map_err(failed)?,
            ));
            out
        }
        Node::Place(uuid) => places(level(&s, &Parent::Node(uuid)).await.map_err(failed)?),
    };
    Ok(Json(Response { children }))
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

    /// The top is Datalib's three areas whatever the config holds, each
    /// opening only on something; Manage always opens.
    #[test]
    fn the_top_is_datalibs_areas_in_one_order() {
        let got = top(true, false);
        assert_eq!(ids(&got), ["sources:", "applets:", "manage:"]);
        let labels: Vec<&str> = got.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["Sources", "Applets", "Manage"]);
        let opens: Vec<bool> = got.iter().map(|c| c.has_children).collect();
        assert_eq!(opens, [true, false, true]);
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
}
