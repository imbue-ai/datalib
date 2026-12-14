//! The problems table's columns, by the ids its grid names them with, and
//! the `problems` column behind each (`crate::view`). Its keys, order and
//! free text are declared on `ProblemRow`: free text is a substring of
//! the sample, the field and the rule, since there is no search index of
//! problems.

use datalib_schema::problems::ProblemRowColumn;
use strum::{EnumString, IntoStaticStr, VariantArray};

use crate::query::ParsedQuery;
use crate::sort::SortBy;
use crate::view::View;

pub type ProblemsQuery = ParsedQuery<ProblemRowColumn>;

/// Which problems a list keeps by id, beside what its query says: every
/// one, only those named, or all but those. What `muted:` comes to, since
/// a mute is kept apart from the index (`problem_mutes/README.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Ids {
    #[default]
    Any,
    Only(Vec<String>),
    Except(Vec<String>),
}

impl Ids {
    /// `where_sql` narrowed to the ids kept, bound as one JSON array.
    pub fn narrow(&self, (where_sql, mut params): (String, Vec<String>)) -> (String, Vec<String>) {
        let (ids, how) = match self {
            Ids::Any => return (where_sql, params),
            Ids::Only(ids) => (ids, "IN"),
            Ids::Except(ids) => (ids, "NOT IN"),
        };
        let joiner = if where_sql.is_empty() {
            " WHERE "
        } else {
            " AND "
        };
        params.push(serde_json::to_string(ids).unwrap_or_else(|_| "[]".into()));
        (
            format!(
                "{where_sql}{joiner}{} {how} (SELECT value FROM json_each(?))",
                ProblemRowColumn::ProblemUuid.as_str()
            ),
            params,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum ProblemColumn {
    /// The severity drawn as a coloured chip.
    SeverityChip,
    SourceRef,
    Stage,
    Reason,
    /// The reason in words (`Not Found`).
    ReasonLabel,
    /// The document drawn as its chip.
    DocumentRef,
    /// What a problem with no document is about — a listing, a
    /// configured entry, a raw record — in words.
    About,
    Field,
    Sample,
    /// Still read as `markdown_uuid`, the column's old name, which a
    /// saved sort may hold.
    #[strum(to_string = "document_uuid", serialize = "markdown_uuid")]
    DocumentUuid,
    Outcome,
    Rule,
    ItemUuid,
    FirstSeenAtUtc,
    /// Still read as `last_seen_at_utc`, the column's old name, which a
    /// saved sort may hold.
    #[strum(to_string = "changed_at_utc", serialize = "last_seen_at_utc")]
    ChangedAtUtc,
    ScopeKind,
    ScopeKey,
    Path,
    RenderVersion,
    ProblemUuid,
}

impl ProblemColumn {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

impl View for ProblemColumn {
    type Column = ProblemRowColumn;

    fn parse(id: &str) -> Option<Self> {
        id.parse().ok()
    }

    fn backing(self) -> (SortBy<ProblemRowColumn>, Option<ProblemRowColumn>) {
        use ProblemRowColumn as P;
        let same = |c| (SortBy::Column(c), Some(c));
        // Sorted, never matched whole: free text reads these.
        let text = |c| (SortBy::Column(c), None);
        match self {
            ProblemColumn::SeverityChip => same(P::Severity),
            ProblemColumn::SourceRef => same(P::SourceId),
            ProblemColumn::Stage => same(P::Stage),
            ProblemColumn::Reason => same(P::Reason),
            ProblemColumn::ReasonLabel => same(P::Reason),
            // Words read off the scope key, so sorted and kept by it.
            ProblemColumn::About => same(P::ScopeKey),
            ProblemColumn::Field => same(P::Field),
            ProblemColumn::Sample => text(P::Sample),
            // The document a markdown-scoped problem is about is its
            // scope key.
            ProblemColumn::DocumentUuid => same(P::ScopeKey),
            ProblemColumn::DocumentRef => same(P::ScopeKey),
            ProblemColumn::Outcome => same(P::Outcome),
            ProblemColumn::Rule => same(P::Rule),
            ProblemColumn::ItemUuid => same(P::ItemUuid),
            ProblemColumn::FirstSeenAtUtc => text(P::FirstSeenAtUtc),
            ProblemColumn::ChangedAtUtc => text(P::ChangedAtUtc),
            ProblemColumn::ScopeKind => same(P::ScopeKind),
            ProblemColumn::ScopeKey => same(P::ScopeKey),
            ProblemColumn::Path => text(P::Path),
            ProblemColumn::RenderVersion => text(P::RenderVersion),
            ProblemColumn::ProblemUuid => same(P::ProblemUuid),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sort a person saved names a column by the name it had then.
    #[test]
    fn a_column_is_read_by_its_old_name_and_written_by_its_new_one() {
        for (old, column, new) in [
            (
                "markdown_uuid",
                ProblemColumn::DocumentUuid,
                "document_uuid",
            ),
            (
                "last_seen_at_utc",
                ProblemColumn::ChangedAtUtc,
                "changed_at_utc",
            ),
        ] {
            assert_eq!(<ProblemColumn as View>::parse(old), Some(column));
            assert_eq!(<ProblemColumn as View>::parse(new), Some(column));
            assert_eq!(column.as_str(), new);
        }
    }
    use crate::db::build_where;
    use crate::view::{for_column, unkeyed};

    fn parse(q: &str) -> ProblemsQuery {
        ParsedQuery::parse(q)
    }

    #[test]
    fn keys_map_to_columns_and_old_spellings_agree() {
        let q = parse("source:slack -severity:info created");
        assert_eq!(q.refusal(), None);
        let (sql, params) = build_where(&q);
        assert_eq!(
            sql,
            " WHERE source_id = ? AND (severity IS NULL OR severity != ?) AND \
             (LOWER(COALESCE(field, '')) LIKE ? OR LOWER(COALESCE(rule, '')) LIKE ? \
             OR LOWER(COALESCE(sample, '')) LIKE ?)"
        );
        assert_eq!(
            params,
            ["slack", "info", "%created%", "%created%", "%created%"]
        );
        for (old, new) in [
            ("document_uuid:d", "doc:d"),
            ("scope_key:d", "doc:d"),
            ("uuid:i", "item:i"),
            ("item_uuid:i", "item:i"),
            ("problem_uuid:p", "problem:p"),
            ("scope_kind:entity", "scope:entity"),
        ] {
            assert_eq!(build_where(&parse(old)), build_where(&parse(new)), "{old}");
        }
    }

    /// A misspelled vocabulary word is refused with the valid words,
    /// never silently matched against nothing.
    #[test]
    fn a_word_outside_the_vocabulary_is_refused() {
        assert_eq!(
            parse("severity:eror stage:parse").refusal().as_deref(),
            Some("`severity:` takes one of error, warning, info, not `eror`")
        );
        assert_eq!(
            parse("-stage:prase").refusal().map(|w| w.contains("parse")),
            Some(true)
        );
        assert_eq!(parse("severity:error stage:*").refusal(), None);
        assert!(parse("colour:red").refusal().unwrap().contains("`colour:`"));
    }

    /// `before:`/`after:` bound when a problem last changed; there is no
    /// `is:` and no ranked search here.
    #[test]
    fn a_range_is_the_changed_stamp() {
        let (sql, _) = build_where(&parse("after:2025-01-01T00:00:00Z"));
        assert_eq!(sql, " WHERE changed_at_utc > ?");
        assert!(parse("is:document").refusal().is_some());
        assert!(parse("semantic:dense").refusal().is_some());
    }

    #[test]
    fn ids_narrow_the_query_by_one_bound_array() {
        let base = build_where(&parse("source:slack"));
        assert_eq!(Ids::Any.narrow(base.clone()), base);
        let (sql, params) = Ids::Except(vec!["a".into(), "b".into()]).narrow(base);
        assert_eq!(
            sql,
            " WHERE source_id = ? AND problem_uuid NOT IN (SELECT value FROM json_each(?))"
        );
        assert_eq!(params, ["slack", r#"["a","b"]"#]);
        let (sql, _) = Ids::Only(vec![]).narrow((String::new(), vec![]));
        assert_eq!(
            sql,
            " WHERE problem_uuid IN (SELECT value FROM json_each(?))"
        );
    }

    #[test]
    fn every_column_spells_as_it_parses_and_every_filtered_one_has_a_key() {
        for column in ProblemColumn::VARIANTS {
            assert_eq!(ProblemColumn::parse(column.as_str()), Some(*column));
        }
        assert_eq!(unkeyed(ProblemColumn::VARIANTS), Vec::<String>::new());
        assert_eq!(
            for_column::<ProblemColumn>("document_uuid"),
            Some(("doc", "scope_key"))
        );
        assert_eq!(
            for_column::<ProblemColumn>("source_ref"),
            Some(("source", "source_id"))
        );
        assert_eq!(for_column::<ProblemColumn>("sample"), None);
        assert!(
            !crate::view::filters_by_terms::<ProblemColumn>("severity_chip"),
            "the problems grid's own severity key is not the terms key of that name"
        );
    }
}
