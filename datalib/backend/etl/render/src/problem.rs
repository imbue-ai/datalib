//! A problem as a node: something a step could not fully do, filed under
//! the node it is about (`docs/dev/plans/problems_as_nodes.md`). Its row
//! is built here and nowhere else, so every writer spells its kind and
//! its id one way. What only a problem has (its severity, its code, the
//! step that found it) is its row of `problem_nodes`.

use std::collections::{BTreeMap, HashMap};

use datalib_id::ProblemDetail;
use datalib_schema::data_nodes::Lineage;
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeError};
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::problems::{self, ProblemRow, Reason, ScopeKind};
use datalib_schema::providers::Provider;

use crate::kinds::PROBLEM;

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
    /// The record, where the parent is not it, and the field: what tells
    /// it from its siblings of one code (`datalib_id::ProblemDetail`).
    pub record: Option<String>,
    pub field: Option<String>,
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

impl ProblemNode {
    pub fn uuid(&self) -> String {
        datalib_id::problem_node_id(
            &self.parent_uuid,
            &self.step_id,
            &self.code,
            ProblemDetail {
                record: self.record.as_deref(),
                field: self.field.as_deref(),
            },
        )
    }

    /// Its rows, in the source `provider` and `source_label` name.
    pub fn rows(
        &self,
        provider: Provider,
        source_label: &str,
    ) -> Result<ProblemRows, DatalibNodeError> {
        let upstream = self.upstream.as_ref();
        let uuid = self.uuid();
        let mut node = DatalibNode::builder()
            .uuid(uuid.clone())
            .provider(provider)
            .kind(PROBLEM)
            .source_label(source_label)
            .name(self.message.clone())
            .body(self.message.clone())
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
                uuid,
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

/// The nodes a problem may be filed under: the item it names, then the
/// document it was found in.
pub fn candidates(row: &ProblemRow) -> impl Iterator<Item = &str> {
    let document = (row.scope_kind == ScopeKind::Markdown).then_some(row.scope_key.as_str());
    document
        .and(row.item_uuid.as_deref())
        .into_iter()
        .chain(document)
}

/// `row`, which the step `step_id` found, as a node: under the item it
/// names where `held` has that as a row of the document it was found in,
/// else under the document, else under its source's data, naming the
/// record. So a problem moves only with its own document, and writing that
/// is when it is filed. `None` for a finding that says nothing was lost.
pub fn node_of(
    row: &ProblemRow,
    step_id: &str,
    held: &HashMap<String, HeldNode>,
) -> Option<ProblemNode> {
    let severity = Severity::of(row.severity)?;
    let parent = candidates(row)
        .filter_map(|uuid| held.get(uuid))
        .find(|n| n.uuid == row.scope_key || n.document_uuid.as_ref() == Some(&row.scope_key));
    let named = row.item_uuid.as_deref().unwrap_or(&row.scope_key);
    let record = match (parent, row.item_uuid.as_deref()) {
        (Some(p), Some(item)) => (p.uuid != item).then_some(item),
        (Some(_), None) => None,
        (None, _) => Some(named),
    };
    let stamp = |utc: &str| datalib_time::join_stamp(utc, row.tz_offset.as_deref());
    Some(ProblemNode {
        source_id: row.source_id.clone(),
        scope_key: row.scope_key.clone(),
        parent_uuid: parent.map_or_else(
            || datalib_uri::library::source_data_uuid(&row.source_id),
            |p| p.uuid.clone(),
        ),
        place_uuid: parent.and_then(|p| {
            if p.is_place {
                Some(p.uuid.clone())
            } else {
                p.place_uuid.clone()
            }
        }),
        document_uuid: parent.and_then(|p| p.document_uuid.clone()),
        step_id: step_id.to_string(),
        code: row
            .rule
            .clone()
            .unwrap_or_else(|| row.reason.as_str().to_string()),
        record: record.map(String::from),
        field: row.field.clone(),
        severity,
        message: message(row),
        upstream: upstream(row),
        first_seen: stamp(&row.first_seen_at_utc),
        changed: stamp(&row.changed_at_utc),
    })
}

/// The rows of every problem in `found`, each node once: where two rows
/// are one problem, the worse stands.
pub fn file(
    found: &[ProblemRow],
    step_id: &str,
    provider: Provider,
    held: &HashMap<String, HeldNode>,
) -> Result<Vec<ProblemRows>, DatalibNodeError> {
    let mut by_uuid: BTreeMap<String, ProblemNode> = BTreeMap::new();
    for p in found.iter().filter_map(|row| node_of(row, step_id, held)) {
        let uuid = p.uuid();
        let worse = by_uuid
            .get(&uuid)
            .is_none_or(|had| had.severity == Severity::Warning && p.severity == Severity::Error);
        if worse {
            by_uuid.insert(uuid, p);
        }
    }
    by_uuid
        .into_values()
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

/// What happened, in a sentence, then what the writer said of it: the
/// value it could not read, or its explanation.
fn message(row: &ProblemRow) -> String {
    let record = match row.scope_kind {
        ScopeKind::Markdown => "This record".to_string(),
        ScopeKind::Entity => format!("`{}`", row.scope_key),
    };
    let what = match (&row.field, row.scope_kind) {
        (None, _) => record,
        (Some(field), ScopeKind::Markdown) => format!("`{field}`"),
        (Some(field), ScopeKind::Entity) => format!("`{field}` of {record}"),
    };
    let happened = match row.reason {
        Reason::Undeserializable => "could not be read",
        Reason::NoIdentity => "has no identity, so the record was dropped",
        Reason::CoercionFailed => "was not in the form expected and was left empty",
        Reason::UncoveredType => "has a type the renderer does not handle and was left empty",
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
        .map(|rule| format!(" by the rule `{rule}`"))
        .unwrap_or_default();
    let said = match row.sample.trim() {
        "" => String::new(),
        sample => format!(": {sample}"),
    };
    format!("{what} {happened}{rule}{said}")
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
            let p = node_of(&row, STEP, held).expect("a warning is a problem");
            (p.parent_uuid, p.document_uuid, p.place_uuid, p.record)
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            at(&both),
            ("message".into(), some("thread"), some("channel"), None)
        );
        assert_eq!(
            at(&held(&[("thread", Some("thread"), false)])),
            (
                "thread".into(),
                some("thread"),
                some("channel"),
                some("message")
            )
        );
        assert_eq!(
            at(&held(&[])),
            (
                datalib_uri::library::source_data_uuid("slack"),
                None,
                None,
                some("message")
            )
        );
        assert_eq!(
            at(&held(&[
                ("message", Some("another"), false),
                ("thread", None, true)
            ])),
            ("thread".into(), None, some("thread"), some("message")),
            "another document's row is not this one's to file under, and \
             under a place, that place is the nearest"
        );
    }

    /// Two fields of one message, and two records no node holds, are two
    /// problems each; the sample is in no id.
    #[test]
    fn problems_of_one_code_under_one_node_are_told_apart() {
        let held = held(&[("thread", Some("thread"), false)]);
        let uuid = |row: &ProblemRow| node_of(row, STEP, &held).unwrap().uuid();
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

    #[test]
    fn a_finding_is_no_problem() {
        let row = found(
            Scope::Markdown("thread"),
            None,
            coerced("sent").severity(problems::Severity::Info),
        );
        assert_eq!(node_of(&row, STEP, &held(&[])), None);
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
        let p = node_of(&row, STEP, &held(&[])).unwrap();
        let ProblemRows { node, own } = p.rows(Provider::Slack, "Slack").unwrap();
        assert_eq!(node.kind, PROBLEM.label());
        assert_eq!(node.uuid, p.uuid());
        assert_eq!(
            node.name.as_deref(),
            Some("`text` of `messages:1` was trimmed by the rule `no_emoji`: warp")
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
