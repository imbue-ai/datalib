//! A problem as a node: something a step could not fully do, filed under
//! the node it is about (`docs/dev/plans/problems_as_nodes.md`). Its row
//! is built here and nowhere else, so every writer spells its kind, its
//! id and its severity one way.

use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeError};
use datalib_schema::providers::Provider;
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};

use crate::kinds::PROBLEM;

/// Whether something was lost. A problem's `severity:` term.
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
    /// The node it is about; never empty.
    pub parent_uuid: String,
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

impl ProblemNode {
    pub fn uuid(&self) -> String {
        datalib_id::problem_node_id(&self.parent_uuid, &self.step_id, &self.code)
    }

    /// Its row, in the source `provider` and `source_label` name, inside
    /// `document_uuid` when it is about something a document holds.
    pub fn row(
        &self,
        provider: Provider,
        source_label: &str,
        document_uuid: Option<&str>,
    ) -> Result<DatalibNode, DatalibNodeError> {
        let upstream = self.upstream.as_ref();
        let mut row = DatalibNode::builder()
            .uuid(self.uuid())
            .provider(provider)
            .kind(PROBLEM)
            .source_label(source_label)
            .name(self.message.clone())
            .body(self.message.clone())
            .parent_uuid(self.parent_uuid.clone())
            .document_uuid(document_uuid.map(String::from))
            .created_at(self.first_seen.clone())
            .modified_at(self.changed.clone())
            .upstream_entity_kind(upstream.map(|u| u.entity_kind.clone()))
            .upstream_id(upstream.map(|u| u.id.clone()))
            .upstream_account(upstream.and_then(|u| u.account.clone()))
            .build()?;
        row.set_supplied_terms([SearchTerm::new(
            SearchTermKind::Severity,
            self.severity.as_str(),
        )]);
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::VariantArray;

    fn problem() -> ProblemNode {
        ProblemNode {
            parent_uuid: "6f0e2c3a-0000-8000-8000-000000000001".into(),
            step_id: "slack/ingest".into(),
            code: "fetch_failed".into(),
            severity: Severity::Error,
            message: "Could not fetch the message: HTTP 503".into(),
            upstream: None,
            first_seen: "2364-02-11T09:00:00+00:00".into(),
            changed: "2364-02-11T09:05:00+00:00".into(),
        }
    }

    #[test]
    fn a_severity_reads_back_as_it_is_written() {
        for &s in Severity::VARIANTS {
            assert_eq!(Severity::parse(s.as_str()), Some(s));
        }
        assert_eq!(Severity::parse("info"), None);
    }

    /// The row is a `Problem` under its parent, named by its message, and
    /// answers to `severity:`.
    #[test]
    fn a_problem_is_a_row_under_what_it_is_about() {
        let p = problem();
        let row = p.row(Provider::Slack, "Slack", None).unwrap();
        assert_eq!(row.kind, PROBLEM.label());
        assert_eq!(row.uuid, p.uuid());
        assert_eq!(row.parent_uuid.as_deref(), Some(p.parent_uuid.as_str()));
        assert_eq!(row.name.as_deref(), Some(p.message.as_str()));
        assert_eq!(
            row.supplied_terms().unwrap(),
            [SearchTerm::new(SearchTermKind::Severity, "error")]
        );
        let again = ProblemNode {
            message: "Could not fetch the message: HTTP 504".into(),
            ..problem()
        };
        assert_eq!(again.uuid(), p.uuid(), "the message is not in the recipe");
    }
}
