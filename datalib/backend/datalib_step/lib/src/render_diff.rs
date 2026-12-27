//! The diff group's render: what the source makes of the raw rows that
//! moved between two raw commits, at the later one and at the earlier,
//! subtracted (`datalib_etl_render::diff`) and written as one ordinary render
//! tree, with the containers above what changed.
//! `docs/dev/data_architecture_parse_and_render.md` §"Rendering the delta
//! itself".

use futures::future::BoxFuture;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use datalib_etl_organize::Source;
use datalib_etl_render::diff::{diff_document, Counts};
use datalib_etl_render::indexed_markdown::{IndexedMarkdownStore, NODES_AT_ONCE};
use datalib_etl_render::kinds::PROBLEM;
use datalib_etl_render::node_parts::{Checked, NodeParts};
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::RenderCursorRow;

use crate::events::{Emitter, OutputClaim};
use crate::organize::{declared_params, made_at};
use crate::planned_source::{PlannedSource, Processors};
use crate::render::{RenderReport, RenderSource};
use crate::source::StepEnv;

/// The two raw commits a diff group compares, from the step's
/// `params.diff`. Both required: a diff is asked for, never standing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffPair {
    pub from: String,
    pub to: String,
    /// Where each side is read: `from` and `to`, unless a pinned commit is
    /// in an older shape and the step read a copy brought to this build's
    /// (`reading_at`).
    pub read_from: String,
    pub read_to: String,
    /// The most documents either side may render before the step
    /// fails instead — for a pair a person expected to be small and is
    /// not. `params.diff.max_documents`, else [`DEFAULT_MAX_DOCUMENTS`].
    pub max_documents: usize,
}

/// What a diff renders at most, per side, when the config does not say:
/// enough for a week of a busy source, and far short of "everything".
pub const DEFAULT_MAX_DOCUMENTS: usize = 1000;

/// A side rendered past `max_documents`. Its own type so the step can
/// tell this failure from any other and say what to do about it as a
/// hint, the way an auth failure names its fix.
#[derive(Debug)]
pub struct DiffTooLarge {
    pub pin: String,
    pub max_documents: usize,
}

impl std::fmt::Display for DiffTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the diff at {} touches more than {} document(s). A diff this large was \
             probably not the one meant: choose two closer commits, or raise \
             `params.diff.max_documents` to say it was",
            self.pin, self.max_documents
        )
    }
}

impl std::error::Error for DiffTooLarge {}

fn too_large(e: &anyhow::Error) -> Option<&DiffTooLarge> {
    e.chain().find_map(|c| c.downcast_ref::<DiffTooLarge>())
}

impl DiffPair {
    pub fn reading_at(self, read_from: String, read_to: String) -> Self {
        Self {
            read_from,
            read_to,
            ..self
        }
    }
}

/// Take `diff` out of the step's params; what is left is the source
/// type's own render config, parsed as strictly as on the source's step.
pub fn split_params(mut params: serde_json::Value) -> Result<(DiffPair, serde_json::Value)> {
    let diff = params
        .as_object_mut()
        .and_then(|o| o.remove("diff"))
        .context(
            "a diff group's render step needs `params.diff = { from = <raw commit>, to = \
             <raw commit> }`: the two commits of the source's raw store to compare",
        )?;
    let table = diff
        .as_object()
        .context("parse params.diff: expected a table with `from` and `to`")?;
    if let Some(stray) = table
        .keys()
        .find(|k| !matches!(k.as_str(), "from" | "to" | "max_documents"))
    {
        anyhow::bail!(
            "parse params.diff: unknown field {stray:?}; only `from`, `to` and \
             `max_documents` are read"
        );
    }
    let max_documents = match table.get("max_documents") {
        None => DEFAULT_MAX_DOCUMENTS,
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .and_then(|n| usize::try_from(n).ok())
            .context("parse params.diff: `max_documents` is a positive whole number")?,
    };
    let commit = |key: &str| -> Result<String> {
        let value = table
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .with_context(|| {
                format!("parse params.diff: `{key}` is a raw commit and is required")
            })?;
        Ok(value.to_string())
    };
    let (from, to) = (commit("from")?, commit("to")?);
    let pair = DiffPair {
        read_from: from.clone(),
        read_to: to.clone(),
        from,
        to,
        max_documents,
    };
    anyhow::ensure!(
        pair.from != pair.to,
        "params.diff: `from` and `to` are the same commit {:?}; nothing changed between a \
         commit and itself",
        pair.from
    );
    Ok((pair, params))
}

#[allow(clippy::too_many_arguments)]
pub fn run<'a>(
    planned: PlannedSource,
    env: &'a StepEnv,
    data_root: &'a Path,
    now: &'a str,
    emitter: &'a Emitter,
    control: &'a datalib_etl::control::DownloadControl,
    pair: &'a DiffPair,
) -> BoxFuture<'a, Result<Vec<OutputClaim>>> {
    Box::pin(run_unboxed(
        planned, env, data_root, now, emitter, control, pair,
    ))
}

async fn run_unboxed(
    planned: PlannedSource,
    env: &StepEnv,
    data_root: &Path,
    now: &str,
    emitter: &Emitter,
    control: &datalib_etl::control::DownloadControl,
    pair: &DiffPair,
) -> Result<Vec<OutputClaim>> {
    emitter.declare_streams_output(true);
    let PlannedSource {
        name,
        processors,
        raw_path,
        ..
    } = planned;
    let renders = match processors {
        Processors::Render(renders) => renders,
        Processors::RenderAll(_) => anyhow::bail!(
            "source {name:?} keeps no raw store, so there are no two commits of it to compare"
        ),
        Processors::Ingest(_) | Processors::Kept => {
            anyhow::bail!("the diff driver was handed source {name:?}'s download processors")
        }
    };
    let progress = emitter.progress();
    let source = RenderSource {
        name: name.clone(),
        provider: env.provider()?,
        rendered_root: data_root.join(&env.step),
        now: now.to_string(),
        cadence: control.checkpoint_cadence.unwrap_or_default(),
        limits: Default::default(),
        raw_db: datalib_etl::doltlite_raw::db_path_for(&raw_path),
        progress: progress.clone(),
    };
    let pair = pair.clone();
    let report = tokio::task::spawn_blocking(move || render_diff_source(&*renders, source, &pair))
        .await
        .context("diff render task panicked")?;
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            // The cap is advice as much as an error: say what to do
            // where a person reads the run, like an auth failure does.
            if let Some(cap) = too_large(&e) {
                emitter.hint(cap.to_string());
            }
            return Err(e);
        }
    };
    tracing::info!(
        docs = report.docs,
        removed = report.removed,
        "diff: documents written"
    );
    progress.metric("documents_removed_total", &[], report.removed as i64);
    Ok(crate::render::claims(&env.step, &report))
}

/// Nodes by uuid.
type Nodes = BTreeMap<String, NodeParts>;

/// What `source` makes of the raw rows that differ between `pin` and
/// `since`, as they are at `pin`: of a chat, its own node and the messages
/// that changed.
fn side(
    source: &dyn Source,
    raw_db: &Path,
    pin: &str,
    since: &str,
    max_documents: usize,
) -> Result<Nodes> {
    let mut nodes = Nodes::new();
    let mut documents: BTreeSet<String> = BTreeSet::new();
    made_at(source, raw_db, pin, since, &mut |batch| {
        for uuid in &batch.gone {
            nodes.remove(uuid);
        }
        for node in batch.nodes {
            documents.extend(node.document_uuid().map(String::from));
            nodes.insert(node.uuid().to_string(), node.into());
        }
        if documents.len() > max_documents {
            return Err(DiffTooLarge {
                pin: pin.to_string(),
                max_documents,
            }
            .into());
        }
        Ok(())
    })?;
    Ok(nodes)
}

/// The nodes of each document in `side`. One whose own node could not be
/// built is no document to compare; the source's own render reports why.
fn documents(side: &Nodes) -> BTreeMap<&str, Vec<NodeParts>> {
    let mut documents: BTreeMap<&str, Vec<NodeParts>> = BTreeMap::new();
    for node in side.values() {
        if let Some(document) = node.document_uuid().filter(|d| side.contains_key(*d)) {
            documents.entry(document).or_default().push(node.clone());
        }
    }
    documents
}

pub fn render_diff_source(
    renders: &dyn Source,
    source: RenderSource,
    pair: &DiffPair,
) -> Result<RenderReport> {
    let RenderSource {
        name,
        provider,
        rendered_root,
        now,
        raw_db,
        progress,
        ..
    } = source;
    let store = IndexedMarkdownStore::open(&rendered_root, provider)
        .map(|s| s.with_now(&now))
        .with_context(|| format!("open diff render store for {name}"))?;

    tracing::info!(source = %name, from = %pair.from, to = %pair.to, "diff: starting");
    // One pass per side, each scanning from the other: the raw diff names the
    // same rows either way, and a side builds the units of the rows that exist
    // at its own pin.
    let at = |pin: &str, since: &str| side(renders, &raw_db, pin, since, pair.max_documents);
    let to = at(&pair.read_to, &pair.read_from).context("build the `to` side")?;
    let from = at(&pair.read_from, &pair.read_to).context("build the `from` side")?;
    let (mut to_docs, mut from_docs) = (documents(&to), documents(&from));

    let mut totals = Counts::default();
    let mut unchanged_docs = 0usize;
    let mut changed: Vec<Changed> = Vec::new();
    let mut nodes: Vec<NodeParts> = Vec::new();
    let uuids: BTreeSet<&str> = to_docs.keys().chain(from_docs.keys()).copied().collect();
    for uuid in uuids {
        let (is, was) = (to_docs.remove(uuid), from_docs.remove(uuid));
        let status = document_status(was.is_some(), is.is_some());
        let diff = diff_document(&was.unwrap_or_default(), &is.unwrap_or_default());
        let Some((diff, counts)) = diff else {
            // Named by the scan and built the same: a raw change its reader
            // is not shown. Not a document of this diff.
            unchanged_docs += 1;
            continue;
        };
        totals += counts;
        changed.push(Changed {
            document_uuid: uuid.to_string(),
            status,
            parents: parents_outside(&diff),
        });
        nodes.extend(diff);
    }
    let docs = changed.len();
    // `to`'s where both sides know one.
    let known: HashMap<&str, &DatalibNode> = from
        .iter()
        .chain(&to)
        .map(|(uuid, node)| (uuid.as_str(), &node.row))
        .collect();
    let written: HashSet<&str> = nodes.iter().map(NodeParts::uuid).collect();
    let above = containers_above(&changed, &written, &known)?;
    nodes.extend(above);

    let removed = replace_all(&store, renders.version(), nodes)?;
    let declared = declared_params(renders).to_string();
    let stored = store.cursor()?;
    if stored.is_none_or(|c| c.raw_commit != pair.to || c.params != declared) {
        let stamp = datalib_time::split_stamp(&now);
        store.write_cursor(&RenderCursorRow {
            source_id: name.clone(),
            raw_commit: pair.to.clone(),
            params: declared,
            rendered_at_utc: stamp.utc,
            tz_offset: stamp.tz_offset,
        })?;
    }
    progress.metric("documents_rendered_total", &[], docs as i64);
    tracing::info!(
        source = %name,
        docs,
        unchanged_docs,
        added = totals.added,
        removed = totals.removed,
        modified = totals.modified,
        unchanged = totals.unchanged,
        swept = removed,
        "diff: nodes by fate"
    );
    let summary = format!(
        "diff {name}: {docs} document(s) between {} and {} ({} added, {} removed, {} modified)",
        pair.from, pair.to, totals.added, totals.removed, totals.modified
    );
    RenderReport::of(store, &summary, docs, removed, docs as u64)
}

/// Make `nodes` all that `store` holds. Says how many documents went.
pub(crate) fn replace_all(
    store: &IndexedMarkdownStore,
    version: u32,
    nodes: Vec<NodeParts>,
) -> Result<usize> {
    let nodes = nodes.into_iter().map(NodeParts::checked);
    let mut nodes: Vec<Checked> = nodes.collect::<Result<_>>()?;
    let problems: Vec<_> = nodes.iter_mut().flat_map(Checked::take_problems).collect();
    let scopes: BTreeSet<String> = problems.iter().map(|p| p.scope_key.clone()).collect();
    let keep: HashSet<&str> = nodes.iter().map(|n| n.uuid()).collect();
    let (mut gone, mut documents) = (Vec::new(), 0);
    let mut after = String::new();
    loop {
        let page = store.nodes_after(&after)?;
        let Some(last) = page.last() else { break };
        after = last.uuid().to_string();
        for node in page {
            // The store files its problems itself.
            if !keep.contains(node.uuid()) && node.row.kind != PROBLEM.label() {
                documents += usize::from(node.row.is_document);
                gone.push(node.row.uuid);
            }
        }
    }
    store.transaction(|| {
        for gone in gone.chunks(NODES_AT_ONCE) {
            store.put_parts(version, &[], gone)?;
        }
        for nodes in nodes.chunks(NODES_AT_ONCE) {
            store.put_parts(version, nodes, &[])?;
        }
        let named: Vec<&str> = scopes.iter().map(String::as_str).collect();
        store.put_problems_in(&named, &problems)?;
        store.keep_problems_in_only(&scopes)
    })?;
    Ok(documents)
}

/// A document of the diff, and what it names above itself.
struct Changed {
    document_uuid: String,
    status: DiffStatus,
    parents: BTreeSet<String>,
}

/// How a document differs as a whole, for the containers above it to sum:
/// it changed, or the diff would not hold it.
fn document_status(at_from: bool, at_to: bool) -> DiffStatus {
    match (at_from, at_to) {
        (false, _) => DiffStatus::Added,
        (_, false) => DiffStatus::Removed,
        _ => DiffStatus::Modified,
    }
}

/// What two things under one container add up to.
fn combine(a: DiffStatus, b: DiffStatus) -> DiffStatus {
    if a == b {
        a
    } else {
        DiffStatus::Modified
    }
}

/// The parents the nodes of a diff document name that are none of them:
/// where it sits, and anywhere a node of it sits outside it.
fn parents_outside(nodes: &[NodeParts]) -> BTreeSet<String> {
    let own: HashSet<&str> = nodes.iter().map(NodeParts::uuid).collect();
    let parents = nodes.iter().filter_map(|n| n.row.parent_uuid.as_deref());
    let outside = parents.filter(|p| !own.contains(p));
    outside.map(String::from).collect()
}

/// Each container between a changed document and the top of the source,
/// once, as a place, with how what lies under it differs: added or removed
/// when everything under it was, modified otherwise. A container with no
/// change under it is left out, and one that is `written` is its document's
/// to say. A parent neither side knows fails the diff by name rather than
/// leave a node pointing nowhere.
fn containers_above(
    changed: &[Changed],
    written: &HashSet<&str>,
    known: &HashMap<&str, &DatalibNode>,
) -> Result<Vec<NodeParts>> {
    let mut status: BTreeMap<&str, DiffStatus> = BTreeMap::new();
    for doc in changed {
        for parent in &doc.parents {
            let mut at = Some(parent.as_str());
            let mut steps = 0usize;
            while let Some(uuid) = at.filter(|u| !written.contains(u)) {
                let row = known.get(uuid).with_context(|| {
                    format!(
                        "diff document {} sits under {uuid}, which neither side made",
                        doc.document_uuid
                    )
                })?;
                status
                    .entry(row.uuid.as_str())
                    .and_modify(|s| *s = combine(*s, doc.status))
                    .or_insert(doc.status);
                steps += 1;
                anyhow::ensure!(
                    steps <= known.len(),
                    "the containers above diff document {} name each other in a loop",
                    doc.document_uuid
                );
                at = row.parent_uuid.as_deref();
            }
        }
    }
    let places = status.into_iter().map(|(uuid, status)| {
        let row = known[uuid];
        let provider = Provider::parse(&row.provider);
        let provider = provider.with_context(|| format!("no provider {:?}", row.provider))?;
        let mut place = NodeParts::place(&DataNodeRow::of_row(row), provider, &row.source_label)?;
        place.row.diff_status = Some(status.as_str().to_string());
        Ok(place)
    });
    places.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::{self, Bridge};
    use datalib_sql::test_sql;

    #[test]
    fn diff_is_split_off_and_the_rest_is_the_render_config() {
        let (pair, rest) = split_params(serde_json::json!({
            "diff": {"from": "a", "to": "b"},
            "common": {"x": 1}
        }))
        .unwrap();
        assert_eq!(
            pair,
            DiffPair {
                from: "a".into(),
                to: "b".into(),
                read_from: "a".into(),
                read_to: "b".into(),
                max_documents: DEFAULT_MAX_DOCUMENTS,
            }
        );
        assert_eq!(rest, serde_json::json!({"common": {"x": 1}}));
        let (pair, _) = split_params(serde_json::json!({
            "diff": {"from": "a", "to": "b", "max_documents": 7}
        }))
        .unwrap();
        assert_eq!(pair.max_documents, 7);
        for bad in [
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!("many"),
        ] {
            let err = split_params(
                serde_json::json!({"diff": {"from": "a", "to": "b", "max_documents": bad}}),
            )
            .unwrap_err()
            .to_string();
            assert!(err.contains("positive whole number"), "{err}");
        }
    }

    /// Three chats, and one more that cannot be built, and the raw store's
    /// two commits.
    async fn two_commits(raw_db: &Path) -> (String, String) {
        let from = bridge::commit(
            raw_db,
            &["INSERT INTO messages VALUES ('m1', 'bridge', 'Report.'), \
               ('m2', 'bridge', 'Engage.'), ('m3', 'bridge', 'Hold.'), \
               ('m5', 'ten-forward', 'Tea.'), ('m6', 'sickbay', 'Next.')"],
        );
        let from = from.await;
        let to = bridge::commit(
            raw_db,
            &[
                "UPDATE messages SET says = 'Belay that.' WHERE id = 'm2'",
                "DELETE FROM messages WHERE id IN ('m3', 'm6')",
                "INSERT INTO messages VALUES ('m4', 'bridge', 'Make it so.'), \
                 ('m7', 'holodeck', 'Computer, end program.')",
            ],
        );
        (from, to.await)
    }

    async fn diffed(source: RenderSource, max_documents: usize) -> Result<RenderReport> {
        let (from, to) = two_commits(&source.raw_db).await;
        let pair = DiffPair {
            read_from: from.clone(),
            read_to: to.clone(),
            from,
            to,
            max_documents,
        };
        let ran = tokio::task::spawn_blocking(move || render_diff_source(&Bridge, source, &pair));
        ran.await.unwrap()
    }

    /// A chat in the diff is its own node and the messages that changed: what
    /// was said around them is not built, and a chat nobody wrote in is not
    /// there, nor one that cannot be built, nor what an earlier pair left.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_diff_of_nodes_holds_the_ones_that_changed() {
        let dir = tempfile::tempdir().unwrap();
        let source = bridge::run_in(dir.path());
        let rendered = source.rendered_root.clone();
        let store = IndexedMarkdownStore::open(&rendered, Provider::Test).unwrap();
        let folder = NodeParts::of(folder("an earlier pair's", None));
        store
            .put_parts(1, &[folder.checked().unwrap()], &[])
            .unwrap();
        store.close();
        assert_eq!(diffed(source, 3).await.unwrap().docs, 2);

        let path = datalib_etl_render::indexed_markdown::path_for(&rendered);
        let store = datalib_etl::doltlite_raw::open_reader(&path, None);
        let store = store.await.unwrap().unwrap();
        let rows: Vec<(String, String)> = test_sql!(
            "SELECT uuid || ' in ' || coalesce(document_uuid, '-'), coalesce(diff_status, '') \
               FROM datalib_nodes ORDER BY 1"
        )
        .query_as()
        .fetch_all(store.pool())
        .await
        .unwrap();
        store.close().await;
        let rows: Vec<(&str, &str)> = rows.iter().map(|(a, b)| (&**a, &**b)).collect();
        assert_eq!(
            rows,
            [
                ("bridge in bridge", "unchanged"),
                ("m2 in bridge", "modified"),
                ("m3 in bridge", "removed"),
                ("m4 in bridge", "added"),
                ("m6 in sickbay", "removed"),
                ("sickbay in sickbay", "removed"),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_diff_of_too_many_documents_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let Err(err) = diffed(bridge::run_in(dir.path()), 1).await else {
            panic!("three chats changed and one was allowed");
        };
        let said = format!("{err:#}");
        assert!(too_large(&err).is_some(), "{said}");
        assert!(said.contains("max_documents"), "{said}");
    }

    fn folder(uuid: &str, parent: Option<&str>) -> DatalibNode {
        let kind = datalib_schema::kinds::Kind::new("Folder");
        let node = DataNodeRow::new(uuid, "s-diff", kind)
            .named(Some(uuid.to_string()))
            .place()
            .under(&datalib_schema::data_nodes::Lineage {
                parent_uuid: parent.map(str::to_string),
                ..Default::default()
            });
        NodeParts::place(&node, Provider::Test, "Test").unwrap().row
    }

    fn above(folders: &[DatalibNode], docs: &[(&str, DiffStatus, &str)]) -> Result<Vec<String>> {
        let known = folders.iter().map(|f| (f.uuid.as_str(), f)).collect();
        let changed: Vec<Changed> = docs
            .iter()
            .map(|(uuid, status, parent)| Changed {
                document_uuid: uuid.to_string(),
                status: *status,
                parents: [parent.to_string()].into(),
            })
            .collect();
        let written = docs.iter().map(|(uuid, ..)| *uuid).collect();
        let places = containers_above(&changed, &written, &known)?;
        let said = |n: &NodeParts| {
            let (parent, status) = (n.row.parent_uuid.as_deref(), n.row.diff_status.as_deref());
            format!(
                "{} in {}: {}",
                n.uuid(),
                parent.unwrap_or("-"),
                status.unwrap()
            )
        };
        Ok(places.iter().map(said).collect())
    }

    /// A diff has each container above a changed document once, up to the
    /// top, saying added or removed only when everything under it was; a
    /// container with nothing changed under it is left out.
    #[test]
    fn a_diff_keeps_the_containers_above_what_changed() {
        use DiffStatus::{Added, Modified, Removed};
        let folders = [
            folder("top", None),
            folder("grown", Some("top")),
            folder("emptied", Some("top")),
            folder("quiet", Some("top")),
        ];
        let docs = [
            ("a", Added, "grown"),
            ("b", Modified, "grown"),
            ("c", Removed, "emptied"),
            ("d", Removed, "emptied"),
        ];
        assert_eq!(
            above(&folders, &docs).unwrap(),
            [
                "emptied in top: removed",
                "grown in top: modified",
                "top in -: modified"
            ]
        );
        assert_eq!(
            above(&folders, &docs[..1]).unwrap(),
            ["grown in top: added", "top in -: added"]
        );
    }

    /// Rather than leave a node pointing at nothing.
    #[test]
    fn a_parent_no_side_knows_fails_the_diff() {
        let docs = [("a", DiffStatus::Added, "elsewhere")];
        let err = above(&[folder("top", None)], &docs)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("diff document a sits under elsewhere"),
            "{err}"
        );
    }

    #[test]
    fn a_missing_or_degenerate_pair_is_refused() {
        let err = split_params(serde_json::json!({})).unwrap_err().to_string();
        assert!(err.contains("params.diff"), "{err}");
        let err = split_params(serde_json::json!({"diff": {"from": "a", "to": "a"}}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("same commit"), "{err}");
        let err = split_params(serde_json::json!({"diff": {"from": "a"}}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("`to` is a raw commit"), "{err}");
        let err = split_params(serde_json::json!({"diff": {"from": "a", "to": "b", "x": 1}}))
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }
}
