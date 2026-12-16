// What the search index's keyword pass reads of a render store: which
// documents and pieces changed between two commits, what each document's
// nodes take from the document as a whole (its frame), and the nodes
// around a change drawn again. `docs/dev/search.md` §"Filed node by node".

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result};
use datalib_search_index::text;
use datalib_search_index::{DrawnNode, IndexNodes, IndexSection};
use datalib_sql::{sql, Sql};
use sqlx::sqlite::SqlitePool;

use super::{
    blocking, index_facts, DocumentToIndex, IndexedMarkdownStore, KeptSection, SEARCH_DIFF,
};

/// What changed in a render store since the keyword pass last read it
/// ([`IndexedMarkdownStore::index_changes_since`]).
#[derive(Debug, Clone, Default)]
pub struct IndexChanges {
    /// The documents whose row, rows, filings or pieces changed, with the
    /// pieces that did; one the store no longer holds has gone. `None`
    /// when there is no commit to diff from, so every document is owed.
    pub named: Option<BTreeMap<String, ChangedPieces>>,
    /// A place documents sit under was renamed or moved, which may move
    /// the frame of any document below it, named or not.
    pub places_moved: bool,
}

/// Where a document changed: the order keys of the pieces that were
/// added, removed or changed, before and after, and the uuids those
/// pieces and the document's changed rows had, before and after.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedPieces {
    pub keys: BTreeSet<String>,
    pub uuids: BTreeSet<String>,
}

/// What a document's nodes take from the document as a whole
/// ([`text::frame`]), and whether a change to some of its pieces can be
/// filed node by node ([`text::by_node`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexFrame {
    pub title: String,
    pub frame: String,
    pub by_node: bool,
}

/// Every piece of every document that changed between `?1` and `?2`: its
/// key and uuid before and after. A changed row in a document names its
/// uuid alone, which the pieces that show it are found by.
const CHANGED_PIECES: Sql = sql!(
    "etl.render.store.list_changed_pieces",
    "SELECT document_uuid, order_key, uuid FROM ( \
       SELECT from_document_uuid AS document_uuid, from_order_key AS order_key, \
              from_uuid AS uuid \
         FROM dolt_diff_sections \
        WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
       UNION \
       SELECT to_document_uuid, to_order_key, to_uuid FROM dolt_diff_sections \
        WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
       UNION \
       SELECT coalesce(to_document_uuid, from_document_uuid), \
              coalesce(to_order_key, from_order_key), NULL \
         FROM dolt_diff_folds \
        WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
       UNION \
       SELECT from_document_uuid, NULL, from_uuid FROM dolt_diff_datalib_nodes \
        WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
       UNION \
       SELECT to_document_uuid, NULL, to_uuid FROM dolt_diff_datalib_nodes \
        WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged' \
     ) WHERE document_uuid IS NOT NULL"
);

/// A [`KeptSection`] read for its columns, `$from` naming `sections s`
/// and how it is reached, `$rest` what follows the joins.
macro_rules! kept_section {
    ($from:literal, $rest:literal) => {
        concat!(
            "SELECT s.document_uuid, s.order_key, s.uuid, s.text, s.text_form, s.form, \
                    f.summary, s.addressed, s.labels, \
                    COALESCE(g.author, s.heading) AS author, g.author_handle, g.created_at \
             FROM ",
            $from,
            " LEFT JOIN datalib_nodes g ON g.uuid = s.uuid \
              LEFT JOIN folds f INDEXED BY sqlite_autoindex_folds_1 \
                ON f.document_uuid = s.document_uuid AND f.order_key = s.order_key ",
            $rest
        )
    };
}

/// How many pieces a walk to a node's ends reads at most at once. It
/// reads one first, since in a chat every message starts a node, and
/// twice as many each time after.
const WALK_BATCH: i64 = 64;

impl IndexedMarkdownStore {
    /// What changed since the keyword pass read `since` (its commit and
    /// tree) up to this reader's commit. Every document is owed with no
    /// commit, or one this store cannot resolve.
    pub fn index_changes_since(&self, since: Option<(&str, Option<&str>)>) -> Result<IndexChanges> {
        let pin = self
            .pin()
            .context("the keyword pass reads a pinned reader")?
            .clone();
        let from = match since {
            Some((commit, tree)) => self
                .resolve_commit(commit, tree)?
                // Neither is there: the diff below fails on it and says so.
                .or_else(|| Some(commit.to_string())),
            None => None,
        };
        let scan = blocking(datalib_etl::doltlite_raw::scan_render_units(
            &self.pool,
            from.as_deref(),
            &pin,
            &SEARCH_DIFF,
        ))?;
        let (Some(from), Some(named)) = (from, scan.changed_render_units) else {
            return Ok(IndexChanges::default());
        };
        let rows: Vec<(String, Option<String>, Option<String>)> = blocking(async {
            CHANGED_PIECES
                .query_as()
                .bind(&from)
                .bind(pin.commit())
                .fetch_all(&self.pool)
                .await
                .context("read which pieces changed")
        })?;
        let mut changed: BTreeMap<String, ChangedPieces> = named
            .into_iter()
            .map(|doc| (doc, ChangedPieces::default()))
            .collect();
        for (doc, key, uuid) in rows {
            // A row of a document the scan did not name is one no search
            // reads: a node in no document is filed by the grid alone.
            let Some(pieces) = changed.get_mut(&doc) else {
                continue;
            };
            pieces.keys.extend(key);
            pieces.uuids.extend(uuid);
        }
        Ok(IndexChanges {
            named: Some(changed),
            places_moved: scan.render.is_none(),
        })
    }

    /// The frame of each of these documents the store holds, or of every
    /// document with `None`: `None` for one held with no text kept, which
    /// the index cannot draw.
    pub fn index_frames(
        &self,
        document_uuids: Option<&[String]>,
    ) -> Result<BTreeMap<String, Option<IndexFrame>>> {
        let uuids: Vec<String> = match document_uuids {
            Some(uuids) => uuids.to_vec(),
            None => self
                .document_rows()?
                .into_iter()
                .map(|r| r.document_uuid)
                .collect(),
        };
        let rows = self.documents_to_index(&uuids)?;
        let mut places = self.places_of(&uuids)?;
        let mut first: HashMap<String, KeptSection> = blocking(async {
            sql!(
                "etl.render.store.read_first_kept_sections",
                kept_section!(
                    "json_each(?1) j CROSS JOIN sections s INDEXED BY sqlite_autoindex_sections_1 \
                       ON s.document_uuid = j.value AND s.order_key = ( \
                         SELECT min(order_key) FROM sections \
                           INDEXED BY sqlite_autoindex_sections_1 \
                          WHERE document_uuid = j.value)",
                    ""
                )
            )
            .query_as::<KeptSection>()
            .bind(serde_json::to_string(&uuids)?)
            .fetch_all(&self.pool)
            .await
            .context("read each document's first piece")
        })?
        .into_iter()
        .map(|k| (k.document_uuid.clone(), k))
        .collect();
        let mut out = BTreeMap::new();
        for DocumentToIndex {
            row,
            name,
            provider,
        } in rows
        {
            if row.text_hash_blake3.is_none() {
                out.insert(row.document_uuid, None);
                continue;
            }
            let mut facts = index_facts(&row, &provider);
            facts.places = places.remove(&row.document_uuid).unwrap_or_default();
            let pieces = first
                .remove(&row.document_uuid)
                .map(KeptSection::piece)
                .transpose()?
                .into_iter()
                .collect::<Vec<_>>();
            let title = text::title(name, &facts);
            let head = text::head(&pieces, &facts);
            let opens_with_a_message = pieces
                .first()
                .is_some_and(|p| text::draw_piece(p).lead.is_some());
            out.insert(
                row.document_uuid,
                Some(IndexFrame {
                    frame: text::frame(&title, head.as_deref(), opens_with_a_message),
                    by_node: text::by_node(head.as_deref(), opens_with_a_message),
                    title,
                }),
            );
        }
        Ok(out)
    }

    /// The nodes of a document filed node by node ([`IndexFrame::by_node`])
    /// that hold or border what `changed` names, drawn again as they are at
    /// this reader's commit, and the nodes it named that the document no
    /// longer has. Reads the pieces of those nodes and no others.
    pub fn index_nodes(
        &self,
        source_id: &str,
        document_uuid: &str,
        title: &str,
        changed: &ChangedPieces,
    ) -> Result<IndexNodes> {
        let walk = Walk {
            pool: &self.pool,
            document_uuid,
            drawn: BTreeMap::new(),
            first_start: HashMap::new(),
        };
        let (nodes, gone) = blocking(walk.around(changed))?;
        Ok(IndexNodes {
            source_id: source_id.to_string(),
            document_uuid: document_uuid.to_string(),
            title: title.to_string(),
            nodes,
            gone,
        })
    }
}

/// A node found by [`Walk::node_holding`]: its first and last pieces' keys
/// and its uuid.
struct Span {
    start: String,
    end: String,
    uuid: String,
}

/// Reads a document's pieces outward from what changed to the ends of the
/// nodes that hold them, drawing each piece once.
struct Walk<'a> {
    pool: &'a SqlitePool,
    document_uuid: &'a str,
    drawn: BTreeMap<String, IndexSection>,
    /// The key of the first piece that names each uuid and starts a node,
    /// which is the one that does ([`datalib_search_index::starts_node`]).
    first_start: HashMap<String, Option<String>>,
}

impl Walk<'_> {
    async fn around(mut self, changed: &ChangedPieces) -> Result<(Vec<DrawnNode>, Vec<String>)> {
        let doc = self.document_uuid;
        let Some(first_key) = sql!(
            "etl.render.store.find_first_piece_key",
            "SELECT min(order_key) FROM sections INDEXED BY sqlite_autoindex_sections_1 \
              WHERE document_uuid = ?"
        )
        .query_scalar::<Option<String>>()
        .bind(doc)
        .fetch_one(self.pool)
        .await
        .context("read the document's first piece")?
        else {
            anyhow::bail!("document {doc} has no pieces, so it is not filed node by node");
        };
        let mut keys: BTreeSet<String> = changed.keys.clone();
        keys.extend(
            sql!(
                "etl.render.store.list_piece_keys_of_uuids",
                "SELECT s.order_key FROM json_each(?2) j \
                 CROSS JOIN sections s INDEXED BY sections_by_uuid \
                   ON s.document_uuid = ?1 AND s.uuid = j.value"
            )
            .query_scalar::<String>()
            .bind(doc)
            .bind(serde_json::to_string(&changed.uuids)?)
            .fetch_all(self.pool)
            .await
            .context("read the pieces that show the changed rows")?,
        );
        // Each changed key's neighbours, and the key itself where it is
        // still there: a node that holds any of them may have moved.
        let mut anchors: BTreeSet<String> = BTreeSet::new();
        let neighbours: Vec<(Option<String>, Option<String>, Option<String>)> = sql!(
            "etl.render.store.list_neighbours_of_piece_keys",
            "SELECT \
               (SELECT max(order_key) FROM sections INDEXED BY sqlite_autoindex_sections_1 \
                 WHERE document_uuid = ?1 AND order_key < j.value), \
               (SELECT order_key FROM sections INDEXED BY sqlite_autoindex_sections_1 \
                 WHERE document_uuid = ?1 AND order_key = j.value), \
               (SELECT min(order_key) FROM sections INDEXED BY sqlite_autoindex_sections_1 \
                 WHERE document_uuid = ?1 AND order_key > j.value) \
             FROM json_each(?2) j"
        )
        .query_as()
        .bind(doc)
        .bind(serde_json::to_string(&keys)?)
        .fetch_all(self.pool)
        .await
        .context("read the pieces beside the changed ones")?;
        for (before, at, after) in neighbours {
            anchors.extend([before, at, after].into_iter().flatten());
        }
        let mut spans: BTreeMap<String, Span> = BTreeMap::new();
        for anchor in anchors {
            let held = spans
                .range(..=anchor.clone())
                .next_back()
                .is_some_and(|(_, span)| anchor <= span.end);
            if !held {
                let span = self.node_holding(&anchor, &first_key).await?;
                spans.insert(span.start.clone(), span);
            }
        }
        // The document's own node holds what comes before its first item,
        // so it can come or go only where its first piece changed.
        let mut candidates: BTreeSet<&str> = changed
            .uuids
            .iter()
            .map(String::as_str)
            .filter(|u| *u != doc)
            .collect();
        if keys.first().is_some_and(|k| *k <= first_key) {
            candidates.insert(doc);
        }
        let mut nodes = Vec::with_capacity(spans.len());
        for span in spans.into_values() {
            candidates.remove(span.uuid.as_str());
            nodes.push(DrawnNode {
                sections: self
                    .drawn
                    .range(span.start.clone()..=span.end.clone())
                    .map(|(_, s)| s.clone())
                    .collect(),
                opens: span.start == first_key,
                uuid: span.uuid,
            });
        }
        let gone = candidates.into_iter().map(str::to_string).collect();
        Ok((nodes, gone))
    }

    /// The node that holds the piece at `anchor`: back to the piece that
    /// starts it, or the document's first, then on to the next that starts
    /// one.
    async fn node_holding(&mut self, anchor: &str, first_key: &str) -> Result<Span> {
        let doc = self.document_uuid;
        let mut before = anchor.to_string();
        let mut inclusive = true;
        let mut batch_size = 1;
        let (start, uuid) = 'back: loop {
            let batch = if inclusive {
                sql!(
                    "etl.render.store.read_pieces_back_from",
                    kept_section!(
                        "sections s INDEXED BY sqlite_autoindex_sections_1",
                        "WHERE s.document_uuid = ?1 AND s.order_key <= ?2 \
                         ORDER BY s.order_key DESC LIMIT ?3"
                    )
                )
            } else {
                sql!(
                    "etl.render.store.read_pieces_back_before",
                    kept_section!(
                        "sections s INDEXED BY sqlite_autoindex_sections_1",
                        "WHERE s.document_uuid = ?1 AND s.order_key < ?2 \
                         ORDER BY s.order_key DESC LIMIT ?3"
                    )
                )
            }
            .query_as::<KeptSection>()
            .bind(doc)
            .bind(&before)
            .bind(batch_size)
            .fetch_all(self.pool)
            .await
            .context("read the pieces before a changed one")?;
            for kept in batch {
                let key = kept.order_key.clone();
                if let Some(uuid) = self.starts(kept).await? {
                    break 'back (key, uuid);
                }
                if key == first_key {
                    break 'back (key, doc.to_string());
                }
                before = key;
            }
            anyhow::ensure!(
                before.as_str() > first_key,
                "document {doc}'s pieces end before its first key {first_key}"
            );
            inclusive = false;
            batch_size = (batch_size * 2).min(WALK_BATCH);
        };
        let mut end;
        let mut after = anchor.max(start.as_str()).to_string();
        let mut batch_size = 1;
        // Every piece from `start` to `after` was drawn on the way back.
        loop {
            let batch: Vec<KeptSection> = sql!(
                "etl.render.store.read_pieces_after",
                kept_section!(
                    "sections s INDEXED BY sqlite_autoindex_sections_1",
                    "WHERE s.document_uuid = ?1 AND s.order_key > ?2 \
                     ORDER BY s.order_key LIMIT ?3"
                )
            )
            .query_as()
            .bind(doc)
            .bind(&after)
            .bind(batch_size)
            .fetch_all(self.pool)
            .await
            .context("read the pieces after a changed one")?;
            let read = batch.len();
            end = after.clone();
            for kept in batch {
                let key = kept.order_key.clone();
                if self.starts(kept).await?.is_some() {
                    return Ok(Span { start, end, uuid });
                }
                end = key.clone();
                after = key;
            }
            if read < batch_size as usize {
                return Ok(Span { start, end, uuid });
            }
            batch_size = (batch_size * 2).min(WALK_BATCH);
        }
    }

    /// Draws `kept` and keeps the drawing; the uuid of the node it starts,
    /// where it starts one.
    async fn starts(&mut self, kept: KeptSection) -> Result<Option<String>> {
        let key = kept.order_key.clone();
        let section = text::draw_piece(&kept.piece()?);
        let starts = datalib_search_index::starts_node(&section, self.document_uuid);
        let uuid = section.uuid.clone();
        self.drawn.insert(key.clone(), section);
        let Some(uuid) = uuid.filter(|_| starts) else {
            return Ok(None);
        };
        let first = self.first_start_of(&uuid).await?;
        Ok((first.as_deref() == Some(key.as_str())).then_some(uuid))
    }

    /// The key of the first piece naming `uuid` that would start a node:
    /// a uuid starts one node, at its first.
    async fn first_start_of(&mut self, uuid: &str) -> Result<Option<String>> {
        if let Some(first) = self.first_start.get(uuid) {
            return Ok(first.clone());
        }
        let pieces: Vec<KeptSection> = sql!(
            "etl.render.store.read_pieces_of_uuid",
            kept_section!(
                "sections s INDEXED BY sections_by_uuid",
                "WHERE s.document_uuid = ?1 AND s.uuid = ?2 ORDER BY s.order_key"
            )
        )
        .query_as()
        .bind(self.document_uuid)
        .bind(uuid)
        .fetch_all(self.pool)
        .await
        .context("read the pieces that name a uuid")?;
        let mut first = None;
        for kept in pieces {
            let key = kept.order_key.clone();
            let section = text::draw_piece(&kept.piece()?);
            if datalib_search_index::starts_node(&section, self.document_uuid) {
                first = Some(key);
                break;
            }
        }
        self.first_start.insert(uuid.to_string(), first.clone());
        Ok(first)
    }
}
