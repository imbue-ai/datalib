//! [`IndexRepo`] — the seam to the grid index: `datalib_nodes`,
//! `documents`, `edges`.

use std::sync::Arc;

use async_trait::async_trait;

use crate::db::ChatMeta;
use crate::group::{Grouping, Within};
use crate::hits::DatalibNodeRef;
use crate::kind_columns::{KindColumn, RowValue};
use crate::problems::{Ids, ProblemsQuery};
use crate::query::ParsedQuery;
use crate::search::SearchRow;
use crate::sort::Sort;
use datalib_core::repo::RepoError;
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_schema::edges::EdgeRow;
use datalib_schema::problems::{ProblemRow, ProblemRowColumn};

/// Where a document's text is kept: its source's render store, and the
/// commit of it the grid index read, so the text and the grid's rows are
/// one rendering. `tree` is that commit's tree, which finds the commit
/// holding it once a compaction has folded the history.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct DocumentStore {
    pub source_id: String,
    pub commit: String,
    pub tree: Option<String>,
}

/// Which rows a search holds, in order, and the commit they were read at
/// (`None` for a root with no index yet).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Listing {
    pub uuids: Vec<String>,
    pub at: Option<String>,
}

/// A problem and the document it is about: its scope's, when that is a
/// document, else the document its item is a row of. `None` when it has
/// neither.
#[derive(Debug, Clone, PartialEq)]
pub struct LocatedProblem {
    pub row: ProblemRow,
    pub document_uuid: Option<String>,
    /// That document's title, where it has one.
    pub document_title: Option<String>,
}

/// Reads of the grid index: `datalib_nodes`, `documents`, `edges`.
#[async_trait]
pub trait IndexRepo: Send + Sync {
    /// The commit the index is at now, or `None` when it has none yet.
    async fn head(&self) -> Result<Option<String>, RepoError>;

    /// Every source holding a row.
    async fn source_ids(&self) -> Result<Vec<String>, RepoError>;

    /// The first `limit` places of `parent`'s level past `after`
    /// ([`crate::places`]). Empty for a root with no index yet.
    async fn places(
        &self,
        parent: &str,
        after: &crate::places::Key,
        limit: usize,
    ) -> Result<crate::places::PlacesPage, RepoError>;

    /// What the sources said of `nodes`, and of every row of those that
    /// are documents, that a person's annotations say too
    /// (`crate::source_said`).
    async fn said_by_sources(
        &self,
        nodes: &[String],
    ) -> Result<Vec<crate::source_said::SourceSaid>, RepoError>;

    /// Which of `nodes` have a place directly under them.
    async fn holding_places(&self, nodes: &[String]) -> Result<Vec<String>, RepoError>;

    /// How many rows are below each of `nodes` ([`crate::places::ITEMS_BELOW_SQL`]),
    /// keyed by uuid; a node the index holds nothing below is absent.
    async fn items_below(
        &self,
        nodes: &[String],
    ) -> Result<std::collections::HashMap<String, i64>, RepoError>;

    /// The node `uuid` names, `None` when the index holds none.
    async fn node(&self, uuid: &str) -> Result<Option<crate::places::Node>, RepoError>;

    /// The node `uuid` names and every node above it, its own first;
    /// empty when the index holds none.
    async fn ancestors(&self, uuid: &str) -> Result<Vec<crate::places::Ancestor>, RepoError>;

    /// Every row `query`'s structured terms match, in the group `within`
    /// names (all of them, for an empty path), as uuids in `sort`'s order,
    /// or newest first with none. Its free text is the search index's; nothing here
    /// reads it.
    async fn ordered_uuids(
        &self,
        query: &ParsedQuery,
        sort: &[Sort],
        within: &[Within],
    ) -> Result<Listing, RepoError>;

    /// How many of the rows [`ordered_uuids`](Self::ordered_uuids) lists
    /// for `query` and `within` are stamped after `utc` in `column`: the
    /// head of an order newest first by it that is still to come.
    async fn count_after(
        &self,
        query: &ParsedQuery,
        within: &[Within],
        column: DatalibNodeColumn,
        utc: &str,
    ) -> Result<usize, RepoError>;

    /// The rows behind `uuids`, the search's ranking, that `query`'s structured
    /// terms match: in `uuids`' order, or `sort`'s when given. A score
    /// sort is the ranking's own order, reversed for ascending.
    async fn filter_uuids(
        &self,
        query: &ParsedQuery,
        uuids: &[String],
        sort: &[Sort],
        within: &[Within],
    ) -> Result<Listing, RepoError>;

    /// The groups the rows `query`'s structured terms match fall into, by
    /// the values `by`, and among `among` alone when given
    /// (the search's ranking, for free text).
    async fn group_counts(
        &self,
        query: &ParsedQuery,
        by: &[RowValue<datalib_schema::datalib_nodes::DatalibNodeColumn>],
        among: Option<&[String]>,
    ) -> Result<Grouping, RepoError>;

    /// The values `column` takes among the rows `query`'s structured terms
    /// match, those holding `typed` (case-blind), most rows first: what the
    /// search bar suggests for a key's value.
    async fn value_counts(
        &self,
        query: &ParsedQuery,
        column: datalib_schema::datalib_nodes::DatalibNodeColumn,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError>;

    /// The names of the nodes `under` starts from that hold `typed`
    /// (case-blind), with how many nodes have each: what the search bar
    /// suggests for `channel:` and `subject:`.
    async fn node_name_counts(
        &self,
        under: crate::under_node::Under,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError>;

    /// The values the search terms of `kinds` (their codes) hold that
    /// hold `typed`, or, `by_name`, that were seen under a name holding it,
    /// among the rows `query`'s structured terms match, most rows first:
    /// what the search bar suggests for a terms key. Empty before the
    /// first index pass writes the terms.
    async fn term_value_counts(
        &self,
        query: &ParsedQuery,
        kinds: &[u8],
        typed: &str,
        by_name: bool,
    ) -> Result<Vec<(String, u64)>, RepoError>;

    /// [`IndexRepo::value_counts`], over the problems.
    async fn problem_value_counts(
        &self,
        query: &ProblemsQuery,
        column: ProblemRowColumn,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError>;

    /// How many located rows `q`'s structured terms keep in each cell at
    /// `resolution`, as `(stored cell, count)`: inside `ranges` of stored
    /// cells when given, and among the rows `among` names when given.
    async fn cell_counts(
        &self,
        q: &ParsedQuery,
        resolution: datalib_h3::Resolution,
        ranges: Option<&[std::ops::RangeInclusive<i64>]>,
        among: Option<&[String]>,
    ) -> Result<Vec<(i64, i64)>, RepoError>;

    /// The rows `uuids` name, in that order; one the index no longer has is
    /// left out.
    async fn rows_by_uuids(&self, uuids: &[String]) -> Result<Vec<SearchRow>, RepoError>;

    /// The first `limit` rows `query`'s structured terms match, newest
    /// first.
    async fn search(&self, query: &ParsedQuery, limit: usize) -> Result<Vec<SearchRow>, RepoError> {
        let listing = self.ordered_uuids(query, &[], &[]).await?;
        let page = &listing.uuids[..limit.min(listing.uuids.len())];
        self.rows_by_uuids(page).await
    }

    /// Fetch the per-markdown header data (title, account, channel, …)
    /// for the chat preview pane. Returns `Ok(None)` when no row
    /// matches. `document_uuid` is the document's id, the one its
    /// `chat/{document_uuid}` route takes.
    async fn chat_meta(&self, document_uuid: &str) -> Result<Option<ChatMeta>, RepoError>;

    /// Where each of `document_uuids` is kept, keyed by the document's
    /// uuid. A document of a source the grid index
    /// has not read is left out.
    async fn document_stores(
        &self,
        document_uuids: &[String],
    ) -> Result<std::collections::HashMap<String, DocumentStore>, RepoError>;

    /// The rows of the documents the search's hits name, by `document_uuid`.
    async fn datalib_node_refs_for_documents(
        &self,
        document_uuids: &[String],
    ) -> Result<Vec<DatalibNodeRef>, RepoError>;

    /// Every row that is a whole document, with just what the embedding
    /// map shows of it. Empty for a root with no index yet.
    async fn document_rows(&self) -> Result<Vec<MapDocRow>, RepoError>;

    /// The documents a query's structured terms match: the distinct
    /// `document_uuid` behind every matching row, a message's as much as
    /// a document's. Free text is left out — the search index answers that.
    async fn matching_documents(
        &self,
        q: &ParsedQuery,
    ) -> Result<std::collections::HashSet<String>, RepoError>;

    /// Each row in a document that a query's structured terms match, as
    /// `(uuid, document_uuid, is_document)`. Free text is left out.
    async fn matching_rows(
        &self,
        q: &ParsedQuery,
    ) -> Result<Vec<(String, String, bool)>, RepoError>;

    /// Which of `document_uuids` hold a row `q`'s structured terms match.
    async fn documents_kept(
        &self,
        q: &ParsedQuery,
        document_uuids: &[String],
    ) -> Result<std::collections::HashSet<String>, RepoError>;

    /// List outgoing edges originating from `document_uuid`. Each
    /// returned [`EdgeRowOut`] pairs the raw edge with whatever
    /// destination metadata the UI needs to render an "outgoing
    /// destinations" list (today: the destination markdown's title).
    /// Returns an empty Vec when the doc has no outgoing edges.
    async fn outgoing_edges(&self, document_uuid: &str) -> Result<Vec<EdgeRowOut>, RepoError>;

    /// Every source's records of whoever holds each of `handles`, and of
    /// the person each contact's page in `pages` is about, with the
    /// numbers that may be theirs; `people::People::of` makes them one
    /// account per source.
    async fn people(
        &self,
        handles: &[String],
        pages: &[String],
    ) -> Result<crate::people::PeopleRows, RepoError>;

    /// Every handle the grid's rows were written by, with how much it
    /// wrote and the name it wrote the most under.
    async fn authors(&self) -> Result<Vec<crate::authors::Author>, RepoError>;

    /// List rendered documents (their document rows), newest first,
    /// for the document-picker card. Returns an empty Vec for an empty
    /// or missing store — like [`datalib_node_refs_for_documents`](Self::datalib_node_refs_for_documents),
    /// a bare data root just means there's nothing to pick yet.
    async fn list_docs(&self, limit: usize) -> Result<Vec<DocRow>, RepoError>;

    /// [`Self::value_counts`] of what only one kind of row has.
    async fn kind_value_counts(
        &self,
        query: &ParsedQuery,
        column: &'static KindColumn,
        typed: &str,
    ) -> Result<Vec<(String, u64)>, RepoError>;

    /// Every problem `query` matches, in the group `within` names, as
    /// their ids in `sort`'s order, or the table's own (last changed first).
    /// Empty for a root with no index, or an index without the table.
    async fn problem_keys(
        &self,
        query: &ProblemsQuery,
        ids: &Ids,
        sort: &[Sort<ProblemRowColumn>],
        within: &[Within<ProblemRowColumn>],
    ) -> Result<Listing, RepoError>;

    /// The problems `keys` name, in that order; one the index no longer
    /// has is left out.
    async fn problems_by_keys(&self, keys: &[String]) -> Result<Vec<LocatedProblem>, RepoError>;

    /// The groups the problems `query` matches fall into, by `by`.
    async fn problem_groups(
        &self,
        query: &ProblemsQuery,
        ids: &Ids,
        by: &[RowValue<ProblemRowColumn>],
    ) -> Result<Grouping<LocatedProblem>, RepoError>;

    /// The problems on one document: the markdown-scoped rows keyed on
    /// it, plus any entity-scoped row about one of its items.
    async fn document_problems(&self, document_uuid: &str) -> Result<Vec<ProblemRow>, RepoError>;
}

/// One outgoing edge, joined with the destination markdown's metadata
/// for direct UI rendering. Producers fill `edge` from the `edges`
/// table; `dst_title` is the title on the destination document's own row,
/// so the UI doesn't have to round-trip a second request per edge.
#[derive(Debug, Clone, serde::Serialize)]
pub struct EdgeRowOut {
    /// The raw edge from the `edges` table.
    #[serde(flatten)]
    pub edge: EdgeRow,
    /// Human-readable title of the destination markdown. `None` when
    /// the destination is missing from `documents` (dangling FK — e.g.
    /// the destination was deleted but the edge wasn't pruned).
    pub dst_title: Option<String>,
}

/// One document, from its document row, for the document-picker card: just
/// enough to render a pickable list (title, provenance, recency) and
/// address the document (`document_uuid`, the id its
/// `chat/{document_uuid}` route takes).
#[derive(Debug, Clone, serde::Serialize)]
pub struct DocRow {
    pub document_uuid: String,
    /// Human-readable title; `None` when the renderer didn't set one.
    pub title: Option<String>,
    pub kind: String,
    pub provider: String,
    pub created_at: Option<String>,
}

/// One document row as the embedding map draws it: the point's
/// identity, its label, and what it can be coloured by.
#[derive(Debug, Clone, serde::Serialize)]
pub struct MapDocRow {
    /// What the map's points are keyed by: a point's path is its id.
    pub document_uuid: String,
    pub title: String,
    pub provider: String,
    /// The provider's human label ("Slack"), as the grid's `source`.
    pub source_label: String,
    pub source_id: String,
    pub kind: String,
    pub created_at: Option<String>,
}

/// Convenience alias for the dyn-dispatched index handle used by HTTP
/// handlers via `axum::State`.
pub type DynIndexRepo = Arc<dyn IndexRepo>;
