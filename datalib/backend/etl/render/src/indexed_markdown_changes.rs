//! What changed in a render store between two commits, node by node: the
//! one diff that every pass copying out of the store reads (the grid copy,
//! the keyword pass). Each pass keeps the commit it last read and asks
//! what changed since; the diff walks the rows that changed, not the store.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw::RowChange;
use datalib_sql::sql;
use futures::TryStreamExt;

use super::{blocking, IndexedMarkdownStore};

/// What a pass reads of a store since the commit it last read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changes {
    /// No commit to start from, or one this store cannot name: the pass
    /// reads the store whole.
    Whole,
    Since(Changed),
}

/// Everything that is not what it was at the commit asked about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changed {
    /// Each node whose row, piece, outgoing edges, filings, images or
    /// track changed, or that came or went.
    pub nodes: BTreeMap<String, NodeChange>,
    /// The documents whose own facts changed: the render's row, which
    /// holds its heading, front matter and key, its contact record or its
    /// photos.
    pub documents: BTreeSet<String>,
    /// The problems filed as nodes whose row changed, came or went.
    pub problems: Vec<String>,
    pub took: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeChange {
    /// The documents it was in or is in; empty for a node in none.
    pub documents: BTreeSet<String>,
    /// Its row went.
    pub gone: bool,
    /// What is said of where the nodes under it sit may have changed too:
    /// it came or went, sits elsewhere, or is a place (a node in no
    /// document, or a document's own row) of another name or kind.
    pub changes_below: bool,
}

impl Changed {
    /// Every document a change names: the ones a pass that copies whole
    /// documents reads again. A node in no document stands for itself.
    pub fn documents_touched(&self) -> BTreeSet<String> {
        let mut out = self.documents.clone();
        for (uuid, change) in &self.nodes {
            if change.documents.is_empty() {
                out.insert(uuid.clone());
            } else {
                out.extend(change.documents.iter().cloned());
            }
        }
        out
    }

    /// The nodes to look under for more that changed. This store keeps no
    /// index of what is under a node; the grid index does
    /// (`grid_index::nodes_under`).
    pub fn look_under(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|(_, change)| change.changes_below)
            .map(|(uuid, _)| uuid.clone())
            .collect()
    }

    fn node(&mut self, uuid: String) -> &mut NodeChange {
        self.nodes.entry(uuid).or_default()
    }
}

/// `(uuid, document it was in, document it is in, diff_type, changes_below)`.
type NodeRow = (String, Option<String>, Option<String>, String, bool);
/// `(node or NULL, its document)` for the side a row was on and the side
/// it is on; a side the row is not on is NULL in both.
type PartRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

impl IndexedMarkdownStore {
    /// What changed between `since` (a commit and its tree, as a pass
    /// recorded them) and the commit this reader is pinned at.
    pub fn changes_since(&self, since: Option<(&str, Option<&str>)>) -> Result<Changes> {
        let pin = self.pin().context("a change list reads a pinned reader")?;
        let Some((commit, tree)) = since else {
            return Ok(Changes::Whole);
        };
        let from = self
            .resolve_commit(commit, tree)?
            // Neither is there: the diff below fails on it, and says so.
            .unwrap_or_else(|| commit.to_string());
        let to = pin.commit();
        let started = std::time::Instant::now();
        let nodes: Vec<NodeRow> = match blocking(
            sql!(
                "etl.render.changes.list_changed_nodes",
                "SELECT coalesce(to_uuid, from_uuid), from_document_uuid, to_document_uuid, \
                        diff_type, \
                        diff_type != 'modified' \
                          OR to_parent_uuid IS NOT from_parent_uuid \
                          OR to_document_uuid IS NOT from_document_uuid \
                          OR ((to_document_uuid IS NULL OR to_document_uuid = to_uuid) \
                              AND (to_name IS NOT from_name OR to_kind IS NOT from_kind)) \
                   FROM dolt_diff_datalib_nodes WHERE from_ref = ?1 AND to_ref = ?2"
            )
            .query_as()
            .bind(&from)
            .bind(to)
            .fetch_all(&self.pool),
        ) {
            Ok(rows) => rows,
            Err(e) if datalib_etl::pin::missing_schema(&e).is_some() => {
                return Err(anyhow::Error::new(e).context(
                    "the change list names a table or column this store does not have: \
                     a bug in the query, not a commit the store has lost",
                ))
            }
            // Datalib never replaces a store's file, so a commit it cannot
            // name means somebody did by hand. Said on every pass until
            // one finishes and records a commit this store has.
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    from,
                    "the render store does not have the commit this pass last read; \
                     reading it whole"
                );
                return Ok(Changes::Whole);
            }
        };
        let mut out = Changed::default();
        for (uuid, was_in, is_in, diff_type, changes_below) in nodes {
            let change = RowChange::parse(&diff_type).with_context(|| {
                format!(
                    "dolt_diff_datalib_nodes: a diff_type this build does not know: {diff_type:?}"
                )
            })?;
            let node = out.node(uuid);
            node.documents.extend(was_in.into_iter().chain(is_in));
            node.gone |= change == RowChange::Removed;
            node.changes_below |= changes_below;
        }
        // Streamed, not collected: a source rendered again whole names
        // every row it holds here.
        blocking(async {
            let mut parts = sql!(
                "etl.render.changes.list_changed_node_parts",
                "SELECT from_uuid, from_document_uuid, to_uuid, to_document_uuid \
                   FROM dolt_diff_sections WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION ALL \
                 SELECT from_src_anchor_uuid, from_src_document_uuid, \
                        to_src_anchor_uuid, to_src_document_uuid \
                   FROM dolt_diff_edges WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION ALL \
                 SELECT from_node_uuid, from_document_uuid, to_node_uuid, to_document_uuid \
                   FROM dolt_diff_node_filings WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION ALL \
                 SELECT from_row_uuid, from_document_uuid, to_row_uuid, to_document_uuid \
                   FROM dolt_diff_row_images WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION ALL \
                 SELECT NULL, NULL, n.uuid, n.document_uuid \
                   FROM (SELECT DISTINCT coalesce(to_node_uuid, from_node_uuid) AS uuid \
                           FROM dolt_diff_track_cells \
                          WHERE from_ref = ?1 AND to_ref = ?2) went \
                  CROSS JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 \
                     ON n.uuid = went.uuid"
            )
            .query_as::<PartRow>()
            .bind(&from)
            .bind(to)
            .fetch(&self.pool);
            while let Some((was_node, was_in, is_node, is_in)) = parts.try_next().await? {
                for (node, document) in [(was_node, was_in), (is_node, is_in)] {
                    match (node, document) {
                        (Some(node), Some(document)) => {
                            out.node(node).documents.insert(document);
                        }
                        (None, Some(document)) => {
                            out.documents.insert(document);
                        }
                        (_, None) => {}
                    }
                }
            }
            Ok::<_, sqlx::Error>(())
        })
        .context("diff the pieces, edges, filings, images and tracks")?;
        let documents: Vec<String> = blocking(
            sql!(
                "etl.render.changes.list_changed_document_facts",
                "SELECT coalesce(to_uuid, from_uuid) \
                   FROM dolt_diff_node_renders WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION \
                 SELECT coalesce(to_document_uuid, from_document_uuid) \
                   FROM dolt_diff_contact_records WHERE from_ref = ?1 AND to_ref = ?2 \
                 UNION \
                 SELECT coalesce(to_document_uuid, from_document_uuid) \
                   FROM dolt_diff_source_photos WHERE from_ref = ?1 AND to_ref = ?2"
            )
            .query_scalar()
            .bind(&from)
            .bind(to)
            .fetch_all(&self.pool),
        )
        .context("diff the documents' own facts")?;
        out.documents.extend(documents);
        out.problems = blocking(datalib_etl::doltlite_raw::changed_keys(
            &self.pool,
            "problem_nodes",
            &from,
            to,
        ))?
        .into_iter()
        .map(|c| c.key)
        .collect();
        out.took = started.elapsed();
        Ok(Changes::Since(out))
    }
}
