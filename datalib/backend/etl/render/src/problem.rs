//! A problem as a node: something a step could not fully do, filed under
//! the node it is about (`docs/dev/plans/problems_as_nodes.md`). Its row
//! is built here and nowhere else, so every writer spells its kind and
//! its id one way. What only a problem has (its severity, its code, the
//! step that found it) is its row of `problem_nodes`.

use std::collections::HashMap;

use datalib_schema::data_nodes::Lineage;
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeError};
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::problems::{self, ProblemRow, Reason, ScopeKind};
use datalib_schema::providers::Provider;

use crate::kinds::PROBLEM;

/// The `problems` table a render store and the grid index each had before
/// they kept a problem only as its node: part of the shape such a file
/// records, which an upgrade compares.
pub(crate) const TABLE_OF_EARLIER_BUILDS: &str = "CREATE TABLE IF NOT EXISTS problems (
    problem_uuid TEXT NOT NULL,
    source_id TEXT NOT NULL,
    stage TEXT NOT NULL,
    severity TEXT NOT NULL,
    outcome TEXT NOT NULL,
    reason TEXT NOT NULL,
    scope_kind TEXT NOT NULL,
    scope_key TEXT NOT NULL,
    item_uuid TEXT,
    field TEXT,
    path TEXT,
    rule TEXT,
    sample TEXT NOT NULL,
    first_seen_at_utc TEXT NOT NULL,
    changed_at_utc TEXT NOT NULL,
    tz_offset TEXT,
    render_version INTEGER,
    upstream_entity_kind TEXT,
    upstream_id TEXT,
    upstream_account TEXT,
    PRIMARY KEY (problem_uuid)
)";

/// Whether something was lost.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum Severity {
    /// The record, or the part of it, is not in the library.
    Error,
    /// It is, but not all of it, or not as upstream had it.
    Warning,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// `None` for a finding that says nothing was lost: it is no problem.
    pub fn of(severity: problems::Severity) -> Option<Self> {
        match severity {
            problems::Severity::Error => Some(Severity::Error),
            problems::Severity::Warning => Some(Severity::Warning),
            problems::Severity::Info => None,
        }
    }
}

/// The record upstream a problem names, where its parent is a container
/// the record would have been in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamRecord {
    pub entity_kind: String,
    pub id: String,
    pub account: Option<String>,
}

/// One problem, before it is a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemNode {
    pub uuid: String,
    pub source_id: String,
    /// [`ProblemNodeRow::scope_key`].
    pub scope_key: String,
    /// The node it is about; never empty.
    pub parent_uuid: String,
    /// The nearest place above it.
    pub place_uuid: Option<String>,
    /// The document that holds its parent, if one does.
    pub document_uuid: Option<String>,
    /// The step that found it: `slack/ingest`.
    pub step_id: String,
    /// What went wrong, as the writer names it: `fetch_failed`.
    pub code: String,
    pub severity: Severity,
    /// What happened, for a person.
    pub message: String,
    pub upstream: Option<UpstreamRecord>,
    /// When it was first seen, and when it last changed.
    pub first_seen: String,
    pub changed: String,
}

/// A problem as a store keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct ProblemRows {
    pub node: DatalibNode,
    pub own: ProblemNodeRow,
}

impl ProblemRows {
    /// Whether the two say the same of the same problem, wherever each is
    /// filed and whenever it was written.
    pub fn says_what(&self, other: &Self) -> bool {
        let said = |p: &Self| {
            (
                p.node.name.clone(),
                p.own.severity.clone(),
                p.own.code.clone(),
                p.node.upstream_entity_kind.clone(),
                p.node.upstream_id.clone(),
                p.node.upstream_account.clone(),
            )
        };
        said(self) == said(other)
    }

    /// These rows, written now, as the store keeps them given the ones it
    /// holds for the same problem: a problem found again keeps when it was
    /// first seen, and one that says the same keeps every stamp, so a
    /// standing problem changes nothing in the store.
    pub fn stamped(mut self, held: Option<&Self>) -> Self {
        let Some(held) = held else {
            return self;
        };
        self.node.created_at = held.node.created_at.clone();
        self.node.sort_key = held.node.sort_key.clone();
        if self.says_what(held) {
            self.node.modified_at = held.node.modified_at.clone();
            self.node.touched_at = held.node.touched_at.clone();
        }
        self
    }
}

impl ProblemNode {
    /// Its rows, in the source `provider` and `source_label` name.
    pub fn rows(
        &self,
        provider: Provider,
        source_label: &str,
    ) -> Result<ProblemRows, DatalibNodeError> {
        let upstream = self.upstream.as_ref();
        let mut node = DatalibNode::builder()
            .uuid(self.uuid.clone())
            .provider(provider)
            .kind(PROBLEM)
            .source_label(source_label)
            .name(self.message.clone())
            .words(self.message.clone())
            .lineage(&Lineage {
                parent_uuid: Some(self.parent_uuid.clone()),
                place_uuid: self.place_uuid.clone(),
            })
            .document_uuid(self.document_uuid.clone())
            .created_at(self.first_seen.clone())
            .modified_at(self.changed.clone())
            .upstream_entity_kind(upstream.map(|u| u.entity_kind.clone()))
            .upstream_id(upstream.map(|u| u.id.clone()))
            .upstream_account(upstream.and_then(|u| u.account.clone()))
            .build()?;
        node.source_id = Some(self.source_id.clone());
        crate::names::clean_row(&mut node);
        Ok(ProblemRows {
            node,
            own: ProblemNodeRow {
                uuid: self.uuid.clone(),
                source_id: self.source_id.clone(),
                scope_key: self.scope_key.clone(),
                severity: self.severity.as_str().to_string(),
                code: self.code.clone(),
                step_id: self.step_id.clone(),
            },
        })
    }
}

/// A node a store holds, as far as filing a problem under it asks.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct HeldNode {
    pub uuid: String,
    pub document_uuid: Option<String>,
    pub is_place: bool,
    pub place_uuid: Option<String>,
}

/// Where a problem is filed: its parent, and what holds that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filing {
    pub parent_uuid: String,
    pub place_uuid: Option<String>,
    pub document_uuid: Option<String>,
}

impl Filing {
    pub(crate) fn under(node: &HeldNode) -> Self {
        Self {
            parent_uuid: node.uuid.clone(),
            place_uuid: if node.is_place {
                Some(node.uuid.clone())
            } else {
                node.place_uuid.clone()
            },
            document_uuid: node.document_uuid.clone(),
        }
    }

    /// Under the source's data, whose place the index knows.
    fn in_the_source(source_id: &str) -> Self {
        Self {
            parent_uuid: datalib_uri::library::source_data_uuid(source_id),
            place_uuid: None,
            document_uuid: None,
        }
    }

    /// Under the step that found it: it is about a run, not a record.
    fn under_the_step(step_id: &str) -> Self {
        let group = step_id.split_once('/').map_or(step_id, |(g, _)| g);
        Self {
            parent_uuid: datalib_uri::library::step_uuid(step_id),
            place_uuid: Some(datalib_uri::library::group_uuid(group)),
            document_uuid: None,
        }
    }
}

/// How a renderer names a node a raw record belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeName {
    Uuid(String),
    /// By `(upstream_entity_kind, upstream_id)`, where the uuid embeds a
    /// stamp the raw key does not carry.
    Upstream(&'static str, String),
    /// The document of a render unit.
    RenderUnit(String),
}

impl From<datalib_id::Identity> for NodeName {
    fn from(id: datalib_id::Identity) -> Self {
        NodeName::Uuid(id.uuid)
    }
}

/// Where a problem the download `step_id` found is filed: a record under
/// the first of `named` the store holds, else in its source; what is no
/// record under the step.
pub fn filing_of_download(row: &ProblemRow, step_id: &str, named: &[&HeldNode]) -> Filing {
    if is_about_the_run(row) {
        return Filing::under_the_step(step_id);
    }
    named.first().map_or_else(
        || Filing::in_the_source(&row.source_id),
        |n| Filing::under(n),
    )
}

/// Where the index files a problem of the step `step_id`: as
/// [`filing_of_download`] does, but `data` is the node of its source's
/// data where the index holds one, and a problem of a group that has none
/// (an index's) is under its step.
pub fn filing_of_step(
    row: &ProblemRow,
    step_id: &str,
    named: &[&HeldNode],
    data: Option<&HeldNode>,
) -> Filing {
    match named.first().copied().or(data) {
        Some(node) if !is_about_the_run(row) => Filing::under(node),
        _ => Filing::under_the_step(step_id),
    }
}

/// Whether a problem is about a part of the run, or of its config, and so
/// about no record.
fn is_about_the_run(row: &ProblemRow) -> bool {
    use datalib_etl::download_problems::Subject;
    if row.scope_kind == ScopeKind::Markdown {
        return false;
    }
    match Subject::parse(&row.scope_key) {
        Some(
            Subject::Listing(_)
            | Subject::Phase(_)
            | Subject::Setting { .. }
            | Subject::Silent(_)
            | Subject::Process(_),
        ) => true,
        Some(Subject::Record { .. } | Subject::Skipped(_)) | None => false,
    }
}

/// The nodes a problem may be filed under: the item it names, then the
/// document it was found in.
pub fn candidates(row: &ProblemRow) -> impl Iterator<Item = &str> {
    let document = (row.scope_kind == ScopeKind::Markdown).then_some(row.scope_key.as_str());
    document
        .and(row.item_uuid.as_deref())
        .into_iter()
        .chain(document)
}

/// Where a problem the render found is filed: under the item it names
/// where `held` has that as a row of the document it was found in, else
/// under the document, else in its source. So a problem moves only with its
/// own document, and writing that is when it is filed.
fn filing_of_render(row: &ProblemRow, held: &HashMap<String, HeldNode>) -> Filing {
    candidates(row)
        .filter_map(|uuid| held.get(uuid))
        .find(|n| n.uuid == row.scope_key || n.document_uuid.as_ref() == Some(&row.scope_key))
        .map_or_else(|| Filing::in_the_source(&row.source_id), Filing::under)
}

/// `row`, which the step `step_id` found, as a node filed at `filing`.
/// `None` for a finding that says nothing was lost.
pub fn node_of(row: &ProblemRow, step_id: &str, filing: Filing) -> Option<ProblemNode> {
    let severity = Severity::of(row.severity)?;
    let stamp = |utc: &str| datalib_time::join_stamp(utc, row.tz_offset.as_deref());
    Some(ProblemNode {
        uuid: uuid_of(row),
        source_id: row.source_id.clone(),
        scope_key: row.scope_key.clone(),
        parent_uuid: filing.parent_uuid,
        place_uuid: filing.place_uuid,
        document_uuid: filing.document_uuid,
        step_id: step_id.to_string(),
        code: row
            .rule
            .clone()
            .unwrap_or_else(|| row.reason.as_str().to_string()),
        severity,
        message: message(row),
        upstream: upstream(row),
        first_seen: stamp(&row.first_seen_at_utc),
        changed: stamp(&row.changed_at_utc),
    })
}

/// The uuid of `row`'s node.
pub fn uuid_of(row: &ProblemRow) -> String {
    datalib_id::problem_node_id(&row.problem_uuid)
}

/// `row`, which the render `step_id` found `now`, as a node filed by what
/// `held` has. `None` for a finding that says nothing was lost.
pub fn node_found_now(
    row: &ProblemRow,
    step_id: &str,
    held: &HashMap<String, HeldNode>,
    now: &str,
) -> Option<ProblemNode> {
    let node = node_of(row, step_id, filing_of_render(row, held))?;
    Some(ProblemNode {
        first_seen: now.to_string(),
        changed: now.to_string(),
        ..node
    })
}

/// The rows of every problem the render found, of `found`, with the stamps
/// they carry.
pub fn file(
    found: &[ProblemRow],
    step_id: &str,
    provider: Provider,
    held: &HashMap<String, HeldNode>,
) -> Result<Vec<ProblemRows>, DatalibNodeError> {
    found
        .iter()
        .filter_map(|row| node_of(row, step_id, filing_of_render(row, held)))
        .map(|p| p.rows(provider, provider.label()))
        .collect()
}

fn upstream(row: &ProblemRow) -> Option<UpstreamRecord> {
    Some(UpstreamRecord {
        entity_kind: row.upstream_entity_kind.clone()?,
        id: row.upstream_id.clone()?,
        account: row.upstream_account.clone(),
    })
}

/// What happened, in a sentence, then what the writer said of it (the
/// value it could not read, or its explanation), then a raw record's id.
fn message(row: &ProblemRow) -> String {
    use datalib_etl::download_problems::Subject;
    let subject = match row.scope_kind {
        ScopeKind::Markdown => None,
        ScopeKind::Entity => Subject::parse(&row.scope_key),
    };
    let record = match &subject {
        None => "This record".to_string(),
        Some(Subject::Listing(name)) => format!("The listing {name}"),
        Some(Subject::Phase(name)) => format!("The {name} phase"),
        Some(Subject::Setting { setting, value }) => format!("The setting {setting}: {value}"),
        Some(Subject::Silent(name)) => name.to_string(),
        Some(Subject::Process(program)) => format!("The program {program}"),
        Some(Subject::Skipped(part)) => format!("An entry in {part}"),
        Some(Subject::Record { table, .. }) => format!("A record of {table}"),
    };
    let what = match (&row.field, &subject) {
        (None, _) | (_, Some(Subject::Setting { .. } | Subject::Process(_))) => record,
        (Some(field), None) => field.clone(),
        (Some(field), Some(_)) => format!("{field} of {}", lower_first(&record)),
    };
    let happened = match row.reason {
        Reason::Undeserializable => "could not be read",
        Reason::NoIdentity => "has no identity, so the record was dropped",
        Reason::CoercionFailed => "was not in the form expected and was left empty",
        Reason::UncoveredType => "has a type Datalib does not read and was left empty",
        Reason::UnsupportedJson => {
            "is a kind of content the renderer does not draw; it is shown as the source's JSON"
        }
        Reason::DeliberateLoss => "was trimmed",
        Reason::RenderFailed => "could not be rendered",
        Reason::FetchFailed => "could not be fetched from the source",
        Reason::BlobMissing => "was fetched once, but its bytes are not in the blob store",
        Reason::OverSizeLimit => "is over the size limit the config sets, so it was not fetched",
        Reason::NotFound => "is not there upstream",
        Reason::Forbidden => "cannot be read with this credential",
        Reason::Ignored => "is set, but another setting takes its place, so it does nothing",
        Reason::NoDocument => "did not render again",
        Reason::Silent => "has sent nothing new for a while",
        Reason::Noted => "is worth a note",
        Reason::NoPicture => "has no picture to read, so search by meaning cannot see it",
        Reason::NotDecoded => "is a picture in a format the search model does not read",
        Reason::NetworkRefused => "tried to reach the network, which the step may not",
    };
    let rule = row
        .rule
        .as_ref()
        .map(|rule| format!(" by the rule {rule}"))
        .unwrap_or_default();
    let said = match row.sample.trim() {
        "" => String::new(),
        sample => format!(": {sample}"),
    };
    let which = match &subject {
        Some(Subject::Record { id, .. }) => format!(" ({id})"),
        _ => String::new(),
    };
    format!("{what} {happened}{rule}{said}{which}")
}

fn lower_first(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|c| c.to_lowercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::problems::{Outcome, Problem, Scope, Stage};
    use strum::VariantArray;

    const STEP: &str = "slack/render_markdown";

    fn held(nodes: &[(&str, Option<&str>, bool)]) -> HashMap<String, HeldNode> {
        nodes
            .iter()
            .map(|(uuid, document, is_place)| {
                (
                    uuid.to_string(),
                    HeldNode {
                        uuid: uuid.to_string(),
                        document_uuid: document.map(String::from),
                        is_place: *is_place,
                        place_uuid: Some("channel".to_string()),
                    },
                )
            })
            .collect()
    }

    fn found(scope: Scope<'_>, item: Option<&str>, problem: Problem) -> ProblemRow {
        ProblemRow::new(
            "slack",
            Stage::Render,
            scope,
            item,
            Outcome::Nulled,
            problem,
            None,
        )
        .stamped(None, "2364-02-11T09:00:00.000000+00:00", Some("+01:00"))
    }

    fn coerced(field: &str) -> Problem {
        Problem::field(field, Reason::CoercionFailed, "yesterday")
    }

    #[test]
    fn a_severity_reads_back_as_it_is_written() {
        for &s in Severity::VARIANTS {
            assert_eq!(Severity::parse(s.as_str()), Some(s));
        }
        assert_eq!(Severity::parse("info"), None);
    }

    /// A problem is filed under the nearest node that exists: the item, else
    /// its document, else the source's data.
    #[test]
    fn a_problem_is_under_the_nearest_node_there_is() {
        let row = found(Scope::Markdown("thread"), Some("message"), coerced("sent"));
        let both = held(&[
            ("message", Some("thread"), false),
            ("thread", Some("thread"), false),
        ]);
        let at = |held: &HashMap<_, _>| {
            let p =
                node_of(&row, STEP, filing_of_render(&row, held)).expect("a warning is a problem");
            (p.parent_uuid, p.document_uuid, p.place_uuid)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            at(&both),
            ("message".into(), some("thread"), some("channel"))
        );
        assert_eq!(
            at(&held(&[("thread", Some("thread"), false)])),
            ("thread".into(), some("thread"), some("channel"))
        );
        assert_eq!(
            at(&held(&[])),
            (datalib_uri::library::source_data_uuid("slack"), None, None)
        );
        assert_eq!(
            at(&held(&[
                ("message", Some("another"), false),
                ("thread", None, true)
            ])),
            ("thread".into(), None, some("thread")),
            "another document's row is not this one's to file under, and \
             under a place, that place is the nearest"
        );
    }

    /// Every problem the store holds is a node of its own, whatever makes
    /// it one: two fields of one message, two records no node holds.
    #[test]
    fn problems_of_one_code_under_one_node_are_told_apart() {
        let held = held(&[("thread", Some("thread"), false)]);
        let uuid = |row: &ProblemRow| {
            node_of(row, STEP, filing_of_render(row, &held))
                .unwrap()
                .uuid
        };
        let in_thread = |p| found(Scope::Markdown("thread"), Some("thread"), p);
        let raw = |key: &str| found(Scope::Entity(key), None, coerced("sent"));
        assert_ne!(
            uuid(&in_thread(coerced("sent"))),
            uuid(&in_thread(coerced("edited")))
        );
        assert_ne!(uuid(&raw("messages:1")), uuid(&raw("messages:2")));
        let again = Problem::field("sent", Reason::CoercionFailed, "tomorrow");
        assert_eq!(uuid(&in_thread(coerced("sent"))), uuid(&in_thread(again)));
    }

    /// A download's record goes under the first node named for it that the
    /// store holds; what the run could not do, under the download's step.
    #[test]
    fn a_download_problem_is_under_its_record_or_its_step() {
        use datalib_uri::library::{group_uuid, source_data_uuid, step_uuid};
        let ingest = "slack/ingest";
        let channel = HeldNode {
            uuid: "channel".into(),
            document_uuid: None,
            is_place: true,
            place_uuid: Some("workspace".into()),
        };
        let at = |key: &str, named: &[&HeldNode]| {
            let row = found(Scope::Entity(key), None, coerced("sent"));
            let f = filing_of_download(&row, ingest, named);
            (f.parent_uuid, f.place_uuid)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            at("messages:1", &[&channel]),
            ("channel".into(), some("channel"))
        );
        let source = (source_data_uuid("slack"), None);
        assert_eq!(at("messages:1", &[]), source);
        assert_eq!(at("skipped:mbox:ab12", &[]), source);
        let step = (step_uuid(ingest), Some(group_uuid("slack")));
        for key in [
            "listing:channels",
            "phase:bookmarks",
            "config:only_channels:ten-forward",
            "silent:holodeck",
        ] {
            assert_eq!(at(key, &[]), step, "{key}");
        }
    }

    /// Each names what it is about before what went wrong, and a raw
    /// record's id last.
    #[test]
    fn a_message_leads_with_what_happened() {
        let said = |key: &str, reason, sample: &str| {
            let problem = Problem::explained(reason, None, sample);
            message(&found(Scope::Entity(key), None, problem))
        };
        assert_eq!(
            said("files:F1", Reason::FetchFailed, "HTTP 503"),
            "A record of files could not be fetched from the source: HTTP 503 (F1)"
        );
        assert_eq!(
            said("listing:channels", Reason::FetchFailed, "HTTP 503"),
            "The listing channels could not be fetched from the source: HTTP 503"
        );
        assert_eq!(
            said("config:only_channels:bridge", Reason::NotFound, ""),
            "The setting only_channels: bridge is not there upstream"
        );
        assert_eq!(
            said("silent:holodeck", Reason::Silent, "since Tuesday"),
            "holodeck has sent nothing new for a while: since Tuesday"
        );
    }

    #[test]
    fn a_finding_is_no_problem() {
        let row = found(
            Scope::Markdown("thread"),
            None,
            coerced("sent").severity(problems::Severity::Info),
        );
        assert_eq!(node_of(&row, STEP, Filing::in_the_source("slack")), None);
    }

    /// The row is a `Problem` named by its message, on the clock it was
    /// found by; its severity, code and step are in its own table.
    #[test]
    fn a_problem_is_two_rows_of_one_uuid() {
        let row = found(
            Scope::Entity("messages:1"),
            None,
            Problem::lossy("no_emoji", Some("text".into()), "warp"),
        );
        let p = node_of(&row, STEP, Filing::in_the_source("slack")).unwrap();
        let ProblemRows { node, own } = p.rows(Provider::Slack, "Slack").unwrap();
        assert_eq!(node.kind, PROBLEM.label());
        assert_eq!(node.uuid, p.uuid);
        assert_eq!(
            node.name.as_deref(),
            Some("text of a record of messages was trimmed by the rule no_emoji: warp (1)")
        );
        assert_eq!(
            node.created_at.as_deref(),
            Some("2364-02-11T10:00:00+01:00")
        );
        assert_eq!(node.source_id.as_deref(), Some("slack"));
        assert_eq!(
            own,
            ProblemNodeRow {
                uuid: node.uuid,
                source_id: "slack".into(),
                scope_key: "messages:1".into(),
                severity: "warning".into(),
                code: "no_emoji".into(),
                step_id: STEP.into(),
            }
        );
    }
}
