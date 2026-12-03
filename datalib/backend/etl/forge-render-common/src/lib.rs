//! What the forge providers' render crates (github, gitlab) share. A
//! pull request and a merge request are one thing — a change request —
//! and their comments, reviews and discussion notes one stream of
//! [`Comment`]s. A provider's parse fills in [`Parsed`] from its raw
//! store; [`render_all`] writes one document per change request and its
//! grid rows. What differs between forges is a [`ForgeProfile`].

mod grid_rows;
mod markdown;
mod tree;

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl::progress::Progress;
use datalib_etl_contact_common::{
    emit_directory, people_node, ContactDoc, ContactRenderProfile, PEOPLE_RENDER_UNIT,
};
use datalib_etl_forge_ingest_common::media::Hosts;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Input, RawRange, RenderUnit, RenderUnits};
use datalib_etl_render::processor::{Containers, RenderCtx};
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::kinds::Kind;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;

/// How one forge names and lays out what is otherwise the same document.
#[derive(Debug, Clone, Copy)]
pub struct ForgeProfile {
    pub provider: Provider,
    /// The `provider:` line of the front matter.
    pub tag: &'static str,
    pub source_label: &'static str,
    /// `grid_rows.kind` of the change request's own row.
    pub doc_kind: Kind,
    /// `upstream_entity_kind` of the change request's own row.
    pub doc_entity_kind: &'static str,
    /// `upstream_entity_kind` of the account's card.
    pub user_entity_kind: &'static str,
    /// The raw table the change requests are read from.
    pub table: &'static str,
    /// Front matter keys: the repository or project, the number, and
    /// the two refs the change goes from and to.
    pub container_key: &'static str,
    pub number_key: &'static str,
    pub from_ref_key: &'static str,
    pub to_ref_key: &'static str,
    /// What goes before the number in the title: `#` or `!`.
    pub number_sigil: char,
    /// Whether the document has a Reviews section.
    pub reviews: bool,
    /// What the forge's bodies mean by a URL, and the edges an image is
    /// keyed on: the forge's uploads, and remote media
    /// (`datalib_etl_forge_ingest_common::media`).
    pub hosts: &'static Hosts,
    pub attachments: &'static str,
    pub remote_media: &'static str,
    pub render_version: u32,
}

/// A pull request or a merge request.
#[derive(Debug, Clone)]
pub struct ChangeRequest {
    pub uuid: String,
    /// Its raw row's id: the render unit key every row of the document shares.
    pub row_id: String,
    /// The repository or project it belongs to.
    pub container: String,
    /// The same, as a container in the tree; `None` leaves the change
    /// request at the top of its source.
    pub container_node: Option<Container>,
    pub number: u32,
    pub title: String,
    pub body: String,
    pub state: Option<String>,
    pub url: Option<String>,
    pub head_sha: Option<String>,
    pub base_sha: Option<String>,
    pub from_ref: Option<String>,
    pub to_ref: Option<String>,
    /// Who opened it, as the forge shows them.
    pub author: Option<String>,
    /// Who opened it, as an identifier: the author is then a chip.
    pub author_handle: Option<Handle>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub merged_at: Option<String>,
}

/// A repository or a project: the place its change requests are in.
#[derive(Debug, Clone)]
pub struct Container {
    pub uuid: String,
    /// What it is, for a person: "GitHub repository".
    pub kind: Kind,
    /// Its upstream record, as the provider's ids module spells it.
    pub entity_kind: &'static str,
    pub upstream_id: String,
}

/// Where a comment goes in its change request's document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// A review, with its state.
    Review,
    /// The conversation on the change request as a whole.
    General,
    /// Anchored to a line of the diff.
    Inline,
}

/// A comment, review or note on a change request.
#[derive(Debug, Clone)]
pub struct Comment {
    pub uuid: String,
    /// The raw row it came from, which its document declares.
    pub table: &'static str,
    pub row_id: String,
    /// The `row_id` of the change request it belongs to.
    pub parent_row_id: String,
    pub kind: Kind,
    /// `upstream_entity_kind`: what the forge's id is an id of.
    pub entity_kind: &'static str,
    pub section: Section,
    pub external_id: i64,
    /// The comment this one replies to; `None` for one that starts a
    /// thread.
    pub in_reply_to_id: Option<i64>,
    pub author: Option<String>,
    pub author_handle: Option<Handle>,
    pub body: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub commit_sha: Option<String>,
    /// `None` for a review its author has not submitted.
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    /// A review's state (`APPROVED`, `CHANGES_REQUESTED`, …).
    pub state: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Parsed {
    /// The change requests to render this pass — narrowed to the
    /// render units the diff named, or every one on a cold start.
    pub change_requests: Vec<ChangeRequest>,
    pub comments: Vec<Comment>,
    /// The commit everything was read at.
    pub head: Option<String>,
    /// The render units to render; `None` renders everything.
    pub render: Option<HashSet<String>>,
    /// The signed-in user.
    pub account: Option<Account>,
    /// Every repository or project a stored change request is in, by
    /// uuid, with its name: taken before [`Parsed::narrow`] drops the
    /// change requests this pass does not render.
    pub places: BTreeMap<String, (Container, String)>,
}

/// The render unit every repository or project is emitted under.
pub const CONTAINERS_RENDER_UNIT: &str = "repositories";

/// The raw table naming the signed-in account, which its card reads.
pub const ACCOUNT_TABLE: &str = "self_identity";

/// The signed-in user: the handle their own posts carry, and the name
/// their profile gives, if any.
#[derive(Debug, Clone)]
pub struct Account {
    pub handle: Handle,
    pub name: Option<String>,
}

/// The uuids a forge mints for the account's card and the `People`
/// place it is filed under.
pub struct AccountIds {
    pub people: String,
    pub card: String,
}

impl Parsed {
    /// Narrow to what changed since the cursor. A change request's row
    /// id is its render unit key, so a changed one names itself — gone or
    /// not; a changed comment names its change request, and a deleted
    /// comment is the driver's to name.
    pub fn narrow(
        &mut self,
        table: &str,
        changed: Option<HashMap<String, HashSet<String>>>,
        range: RawRange<'_>,
    ) {
        let forward = changed.map(|changed| {
            let mut out: HashSet<String> = changed.get(table).cloned().unwrap_or_default();
            for c in &self.comments {
                if changed
                    .get(c.table)
                    .is_some_and(|ids| ids.contains(&c.row_id))
                {
                    out.insert(c.parent_row_id.clone());
                }
            }
            out
        });
        self.places = self
            .change_requests
            .iter()
            .filter_map(|cr| {
                let c = cr.container_node.as_ref()?;
                Some((c.uuid.clone(), (c.clone(), cr.container.clone())))
            })
            .collect();
        self.render = range.narrow(forward.as_ref());
        if let Some(render) = self.render.as_ref() {
            self.change_requests
                .retain(|cr| render.contains(&cr.row_id));
            // Comments follow their change request: one left attached to
            // one this pass is not rendering would be grouped into a
            // document nobody emits.
            self.comments.retain(|c| render.contains(&c.parent_row_id));
        }
    }
}

/// Each repository or project a stored change request is in, once, when
/// their render unit is stale. It reads the change requests' table whole:
/// a repository goes once no change request is in it.
pub fn emit_containers(
    ctx: &RenderCtx<'_>,
    profile: &ForgeProfile,
    parsed: &Parsed,
    stanza: &str,
) -> Result<()> {
    ctx.emit_containers(
        &Containers {
            render_unit_key: CONTAINERS_RENDER_UNIT,
            reads: &[profile.table],
            provider: profile.provider,
            source_label: profile.source_label,
            render_version: profile.render_version,
        },
        || Ok(containers(parsed, stanza)),
    )?;
    Ok(())
}

/// Each repository or project in [`Parsed::places`], as a node.
pub fn containers(parsed: &Parsed, stanza: &str) -> Vec<DataNodeRow> {
    parsed
        .places
        .values()
        .map(|(c, name)| tree::container(c, name, stanza))
        .collect()
}

/// The signed-in user's card under the source's `People`, marked as the
/// account, so search reads its handle as `me`. Its own render unit
/// reads [`ACCOUNT_TABLE`] whole: a change to the profile renders this
/// card and no change request.
pub fn emit_people(
    ctx: &RenderCtx<'_>,
    profile: &ForgeProfile,
    parsed: &Parsed,
    stanza: &str,
    ids: impl FnOnce(&Handle) -> AccountIds,
) -> Result<()> {
    emit_directory(
        ctx,
        &Containers {
            render_unit_key: PEOPLE_RENDER_UNIT,
            reads: &[ACCOUNT_TABLE],
            provider: profile.provider,
            source_label: profile.source_label,
            render_version: profile.render_version,
        },
        &ContactRenderProfile {
            provider: profile.provider,
            source_label: profile.source_label.to_string(),
            contact_kind: datalib_etl_contact_common::kinds::CONTACT,
            contact_entity_kind: profile.user_entity_kind,
            account: None,
            render_version: profile.render_version,
        },
        || Ok(account_directory(parsed.account.as_ref(), stanza, ids)),
    )
}

/// The `People` place and the account's one card in it; nothing when
/// the store names no account.
pub fn account_directory(
    account: Option<&Account>,
    stanza: &str,
    ids: impl FnOnce(&Handle) -> AccountIds,
) -> (Vec<DataNodeRow>, Vec<ContactDoc>) {
    let Some(account) = account else {
        return (Vec::new(), Vec::new());
    };
    let ids = ids(&account.handle);
    let mut contact = NormalizedContact::new(stanza, account.handle.as_str(), ContactKind::Person);
    contact.names = account.name.iter().cloned().collect();
    contact.handles = vec![ContactHandle::of(account.handle.clone())];
    contact.account = true;
    let place = people_node(stanza, ids.people);
    let card = ContactDoc {
        doc_uuid: ids.card,
        contact,
        group_label: "People".to_string(),
        address_book: Some(place.clone()),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    };
    (vec![place], vec![card])
}

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub rendered: usize,
    /// Every change request rendered, with the rows it read, for the
    /// caller to declare.
    pub render_units: RenderUnits,
}

/// `blob_step` is the step whose blob store holds the bodies' images.
pub fn render_all(
    profile: &ForgeProfile,
    parsed: &Parsed,
    stanza: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary::default();
    tracing::info!(
        source = stanza,
        provider = profile.tag,
        change_requests = parsed.change_requests.len(),
        cold_start = parsed.render.is_none(),
        "[render] forge scan"
    );
    let mut by_parent: HashMap<&str, Vec<&Comment>> = HashMap::new();
    for c in &parsed.comments {
        by_parent.entry(&c.parent_row_id).or_default().push(c);
    }
    progress.set_length(Some(parsed.change_requests.len() as u64));
    for cr in &parsed.change_requests {
        let comments = by_parent.remove(cr.row_id.as_str()).unwrap_or_default();
        let sections = markdown::render(profile, cr, &comments, blob_step);
        let mut problems: Vec<ProblemRow> = Vec::new();
        let tree = tree::of(profile, cr, stanza);
        let rows = grid_rows::rows_for(profile, cr, &comments, stanza, &tree, &mut problems);
        on_doc_complete(RenderedDocument {
            text_hash_blake3: None,
            document_uuid: cr.uuid.clone(),
            source_id: stanza.to_string(),
            upstream_cursor: None,
            render_unit_key: Some(cr.row_id.clone()),
            render_version: profile.render_version,
            rows,
            sections,
            edges: tree::reply_edges(&cr.uuid, &comments),
            contacts: Vec::new(),
            data_nodes: tree.data_nodes,
            filings: Vec::new(),
            photos: Vec::new(),
            problems,
            front: markdown::front(profile, cr),
        })?;
        summary.render_units.push(RenderUnit {
            key: cr.row_id.clone(),
            inputs: inputs_of(profile, cr, &comments),
        });
        summary.rendered += 1;
        progress.inc(1);
    }
    Ok(summary)
}

/// The change request's row and every raw row a comment came from, each
/// once.
fn inputs_of(profile: &ForgeProfile, cr: &ChangeRequest, comments: &[&Comment]) -> Vec<Input> {
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut inputs = vec![Input::new(profile.table, &cr.row_id)];
    for c in comments {
        if seen.insert((c.table, &c.row_id)) {
            inputs.push(Input::new(c.table, &c.row_id));
        }
    }
    inputs
}

/// Comments in the order the document shows them: reviews, then the
/// general conversation, then the inline threads by `(path, line)`,
/// each chronological. A reply sits in its thread's anchor, whatever
/// position it carries itself.
fn ordered<'a>(comments: &[&'a Comment]) -> Ordered<'a> {
    let by_time = |a: &&Comment, b: &&Comment| {
        a.created_at
            .cmp(&b.created_at)
            .then(a.external_id.cmp(&b.external_id))
    };
    let of = |section: Section| -> Vec<&'a Comment> {
        let mut v: Vec<&'a Comment> = comments
            .iter()
            .copied()
            .filter(|c| c.section == section)
            .collect();
        v.sort_by(by_time);
        v
    };
    let own_anchor = |c: &Comment| {
        (
            c.path.clone().unwrap_or_else(|| "unknown".into()),
            c.line.unwrap_or(0),
        )
    };
    let inline: Vec<&'a Comment> = comments
        .iter()
        .copied()
        .filter(|c| c.section == Section::Inline)
        .collect();
    let anchor_of_thread: HashMap<i64, (String, i64)> = inline
        .iter()
        .filter(|c| c.in_reply_to_id.is_none())
        .map(|c| (c.external_id, own_anchor(c)))
        .collect();
    let mut threads: std::collections::BTreeMap<(String, i64), Vec<&'a Comment>> =
        Default::default();
    for c in inline {
        let anchor = c
            .in_reply_to_id
            .and_then(|p| anchor_of_thread.get(&p).cloned())
            .unwrap_or_else(|| own_anchor(c));
        threads.entry(anchor).or_default().push(c);
    }
    for thread in threads.values_mut() {
        thread.sort_by(by_time);
    }
    Ordered {
        reviews: of(Section::Review),
        general: of(Section::General),
        inline: threads,
    }
}

/// A payload's string field for a provider's parse, empty when absent.
pub fn str_field(p: &serde_json::Value, key: &str) -> String {
    p.get(key).and_then(|v| v.as_str()).unwrap_or("").into()
}

pub fn opt_str(p: &serde_json::Value, key: &str) -> Option<String> {
    p.get(key).and_then(|v| v.as_str()).map(String::from)
}

struct Ordered<'a> {
    reviews: Vec<&'a Comment>,
    general: Vec<&'a Comment>,
    inline: std::collections::BTreeMap<(String, i64), Vec<&'a Comment>>,
}

impl<'a> Ordered<'a> {
    fn flat(self) -> impl Iterator<Item = &'a Comment> {
        self.reviews
            .into_iter()
            .chain(self.general)
            .chain(self.inline.into_values().flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::edges::EdgeKind;

    fn comment(id: i64, section: Section, reply_to: Option<i64>, at: &str) -> Comment {
        Comment {
            uuid: format!("u{id}"),
            table: "t",
            row_id: format!("r{id}"),
            parent_row_id: "pr".into(),
            kind: datalib_schema::kinds::Kind::new("k"),
            entity_kind: "e",
            section,
            external_id: id,
            in_reply_to_id: reply_to,
            author: None,
            author_handle: None,
            body: String::new(),
            url: None,
            path: Some(format!("f{id}.rs")),
            line: Some(id),
            commit_sha: None,
            created_at: Some(at.into()),
            updated_at: None,
            state: None,
        }
    }

    /// The account is one card, marked as the account and filed under the
    /// source's `People`; a store that names no account has neither.
    #[test]
    fn the_account_is_one_card_under_people() {
        let ids = |h: &Handle| AccountIds {
            people: "people".into(),
            card: format!("card:{}", h.as_str()),
        };
        let account = Account {
            handle: Handle::github("jlpicard").unwrap(),
            name: Some("Jean-Luc Picard".into()),
        };
        let (places, cards) = account_directory(Some(&account), "gh", ids);
        assert_eq!(places.len(), 1);
        assert_eq!(places[0].uuid, "people");
        let [card] = cards.as_slice() else {
            panic!("one card, got {}", cards.len());
        };
        assert_eq!(card.doc_uuid, "card:github:jlpicard");
        assert!(card.contact.account);
        assert_eq!(card.contact.names, ["Jean-Luc Picard"]);
        assert_eq!(
            card.contact.handles,
            [ContactHandle::of(account.handle.clone())]
        );
        assert_eq!(
            card.address_book.as_ref().map(|p| p.uuid.as_str()),
            Some("people")
        );

        let (places, cards) = account_directory(None, "gh", ids);
        assert!(places.is_empty() && cards.is_empty());
    }

    /// A change request is read together inside its repository, a
    /// place; its comments sit inside it, and a review reply is an edge
    /// to the comment it answers, not a parent. An issue comment with the
    /// same number is a different record and is not answered.
    #[test]
    fn a_change_request_sits_in_its_repository_and_a_reply_is_an_edge() {
        let profile = ForgeProfile {
            provider: Provider::Github,
            tag: "github",
            source_label: "GitHub",
            doc_kind: datalib_schema::kinds::Kind::new("GitHub PR"),
            doc_entity_kind: "pull_request",
            user_entity_kind: "user",
            table: "pull_requests",
            container_key: "repo",
            number_key: "pr_number",
            from_ref_key: "head_ref",
            to_ref_key: "base_ref",
            number_sigil: '#',
            reviews: true,
            hosts: &markdown::tests::HOSTS,
            attachments: "test_attachments",
            remote_media: "test_remote_media",
            render_version: 1,
        };
        let cr = ChangeRequest {
            uuid: "pr".into(),
            row_id: "pr".into(),
            container: "enterprise-d/warp".into(),
            container_node: Some(Container {
                uuid: "repo".into(),
                kind: datalib_schema::kinds::Kind::new("GitHub repository"),
                entity_kind: "repository",
                upstream_id: "1701".into(),
            }),
            number: 7,
            title: "Realign the nacelles".into(),
            body: String::new(),
            state: None,
            url: None,
            head_sha: None,
            base_sha: None,
            from_ref: None,
            to_ref: None,
            author: None,
            author_handle: None,
            created_at: None,
            updated_at: None,
            merged_at: None,
        };
        let mut first = comment(1, Section::Inline, None, "2364-01-01");
        first.parent_row_id = "pr".into();
        first.entity_kind = "pr_review_comment";
        let mut reply = comment(2, Section::Inline, Some(1), "2364-01-02");
        reply.parent_row_id = "pr".into();
        reply.entity_kind = "pr_review_comment";
        let mut other = comment(1, Section::General, None, "2364-01-03");
        other.uuid = "u1-issue".into();
        other.parent_row_id = "pr".into();
        other.entity_kind = "issue_comment";
        let parsed = Parsed {
            change_requests: vec![cr],
            comments: vec![first, reply, other],
            ..Parsed::default()
        };
        let mut docs = Vec::new();
        render_all(
            &profile,
            &parsed,
            "gh",
            "gh/ingest",
            &Progress::noop(),
            &mut |d| {
                docs.push(d);
                Ok(())
            },
        )
        .unwrap();
        let doc = &docs[0];
        let data_nodes: Vec<(&str, Option<&str>, bool, bool)> = doc
            .data_nodes
            .iter()
            .map(|n| {
                (
                    n.uuid.as_str(),
                    n.parent_uuid.as_deref(),
                    n.is_place,
                    n.read_together,
                )
            })
            .collect();
        assert_eq!(
            data_nodes,
            vec![("pr", Some("repo"), false, true)],
            "the change request carries its own node alone"
        );
        type At<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<&'a str>);
        let at: Vec<At<'_>> = doc
            .rows
            .iter()
            .map(|r| {
                (
                    r.uuid.as_str(),
                    r.parent_uuid.as_deref(),
                    r.read_uuid.as_deref(),
                    r.place_uuid.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            at,
            vec![
                ("pr", Some("repo"), None, Some("repo")),
                ("u1-issue", Some("pr"), Some("pr"), Some("repo")),
                ("u1", Some("pr"), Some("pr"), Some("repo")),
                ("u2", Some("pr"), Some("pr"), Some("repo")),
            ]
        );
        let edges: Vec<(i64, Option<&str>, Option<&str>)> = doc
            .edges
            .iter()
            .map(|e| {
                (
                    e.kind,
                    e.src_anchor_uuid.as_deref(),
                    e.dst_anchor_uuid.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            edges,
            vec![(EdgeKind::ReplyTo.as_i64(), Some("u2"), Some("u1"))]
        );
    }

    /// A reply is shown in its thread, under the anchor the thread
    /// started at, even when its own position names another line.
    #[test]
    fn a_reply_sits_in_its_threads_anchor() {
        let c = [
            comment(2, Section::Inline, Some(1), "2024-01-02"),
            comment(1, Section::Inline, None, "2024-01-01"),
            comment(3, Section::General, None, "2024-01-03"),
            comment(4, Section::Review, None, "2024-01-04"),
        ];
        let refs: Vec<&Comment> = c.iter().collect();
        let ids: Vec<i64> = ordered(&refs).flat().map(|c| c.external_id).collect();
        assert_eq!(ids, vec![4, 3, 1, 2]);
        assert_eq!(ordered(&refs).inline.len(), 1, "one thread, not two");
    }
}
