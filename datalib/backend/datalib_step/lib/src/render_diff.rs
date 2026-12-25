//! The diff group's render: the source's own render processors run
//! twice — the render units that moved between two raw commits, at the later
//! one and then at the earlier — into a collecting sink, the two sides
//! subtracted (`datalib_etl_render::diff`), and the result written as
//! one ordinary render tree, with the containers above what changed.
//! `docs/dev/data_architecture_parse_and_render.md` §"Rendering the delta
//! itself".

use futures::future::BoxFuture;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::diff::{diff_document, Counts};
use datalib_etl_render::emitted_page::EmittedPage;
use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_etl_render::node_parts::NodeParts;
use datalib_etl_render::processor::{Emitted, Input, RenderCtx, RenderProcessor, RenderUnitEnd};
use datalib_etl_render::section::Section;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::DiffStatus;
use datalib_schema::providers::Provider;
use datalib_schema::render_cursor::RenderCursorRow;

use crate::events::{Emitter, OutputClaim};
use crate::planned_source::{PlannedSource, Processors, Renders};
use crate::render::{
    declared_render_versions, every_stored_version_must_be_declared, seal_run, Ending, Fate,
    RenderReport, RenderSource, RunEnd,
};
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
        source_type,
        ..
    } = planned;
    let Processors::Render(renders) = processors else {
        anyhow::bail!("the diff driver was handed source {name:?}'s download processors");
    };
    anyhow::ensure!(
        !renders.is_empty(),
        "diff group {name:?}: its source's type `{source_type}` renders nothing, so there \
         is nothing to compare"
    );
    let progress = emitter.progress();
    let rendered_root = data_root.join(&env.step);
    let source = RenderSource {
        name: name.clone(),
        provider: env.provider()?,
        data_root: data_root.to_path_buf(),
        rendered_root: rendered_root.clone(),
        now: now.to_string(),
        cadence: control.checkpoint_cadence.unwrap_or_default(),
        // Each side is collected whole anyway, under its own cap.
        page_size: datalib_etl_render::pages::PageSize::DEFAULT,
        // A diff group has no store of its own to measure.
        raw_db: Some(datalib_etl::doltlite_raw::db_path_for(&raw_path)),
        progress: progress.clone(),
    };
    let pair = pair.clone();
    let report = tokio::task::spawn_blocking(move || render_diff_source(&renders, source, &pair))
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

/// One side of the comparison: what the processors emitted at one pin.
#[derive(Default)]
struct Side {
    docs: BTreeMap<String, Collected>,
    /// The nodes it emitted on their own: its containers, every one, since
    /// a side runs with `RenderCtx::emitting_every_container`.
    nodes: BTreeMap<String, RenderedNode>,
    render_units: BTreeMap<String, Vec<Input>>,
    /// Set once the sink refused a document past the cap. The refusal
    /// is an error the processor sees too, but a processor is entitled
    /// to log a document's failure and carry on — so the side fails on
    /// this after the processors return, whatever they did with it.
    capped: bool,
}

impl Side {
    /// What `source` makes of the raw rows that differ between `pin` and
    /// `since`, as they are at `pin`: of a chat, its own node and the
    /// messages that changed.
    fn organized(
        source: &dyn datalib_etl_organize::Source,
        raw_db: &Path,
        pin: &str,
        since: &str,
        max_documents: usize,
    ) -> Result<Self> {
        let mut nodes: BTreeMap<String, (u32, NodeParts)> = BTreeMap::new();
        let mut documents: BTreeSet<String> = BTreeSet::new();
        crate::organize::made_at(source, raw_db, pin, since, &mut |batch| {
            for uuid in &batch.gone {
                nodes.remove(uuid);
            }
            for node in batch.nodes {
                documents.extend(node.document_uuid().map(String::from));
                nodes.insert(node.uuid().to_string(), (source.version(), node.into()));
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
        let mut side = Side::default();
        let mut parts: BTreeMap<String, Vec<(u32, NodeParts)>> = BTreeMap::new();
        for (uuid, (version, node)) in nodes {
            match node.document_uuid() {
                Some(document) => {
                    let document = document.to_string();
                    parts.entry(document).or_default().push((version, node));
                }
                None => {
                    side.nodes.insert(uuid, rendered_node(node.row, version)?);
                }
            }
        }
        for (uuid, parts) in parts {
            // One whose own node could not be built is no document to
            // compare; the source's own render reports why.
            let own = parts.iter().find(|(_, node)| node.uuid() == uuid);
            let Some(version) = own.map(|(version, _)| *version) else {
                continue;
            };
            let nodes = parts.into_iter().map(|(_, node)| node);
            let md = RenderedDocument::of_parts(&uuid, version, nodes)?;
            let sections = md.sections.clone();
            side.render_units.insert(uuid.clone(), Vec::new());
            side.docs.insert(uuid, Collected { md, sections });
        }
        Ok(side)
    }

    /// Keep what one side made, unless that is a document past the cap.
    fn keep(&mut self, out: Emitted, pin: &str, max_documents: usize) -> Result<()> {
        if let Some(render_unit) = out.render_unit_key() {
            self.render_units
                .entry(render_unit.to_string())
                .or_default();
        }
        let md = match out {
            Emitted::Document(md) => md,
            Emitted::Node(node) => {
                self.nodes.insert(node.uuid().to_string(), node);
                return Ok(());
            }
        };
        let held = self.docs.contains_key(&md.document_uuid);
        if self.capped || (self.docs.len() >= max_documents && !held) {
            self.capped = true;
            return Err(DiffTooLarge {
                pin: pin.to_string(),
                max_documents,
            }
            .into());
        }
        let sections = md.sections.clone();
        let uuid = md.document_uuid.clone();
        self.docs.insert(uuid, Collected { md, sections });
        Ok(())
    }
}

/// The node a row in no document is, as a processor emits one.
fn rendered_node(row: DatalibNode, version: u32) -> Result<RenderedNode> {
    let provider = Provider::parse(&row.provider);
    let provider = provider.with_context(|| format!("no provider {:?}", row.provider))?;
    let node = DataNodeRow::of_row(&row);
    let unit = row.uuid;
    Ok(RenderedNode::new(
        node,
        provider,
        row.source_label,
        unit,
        version,
    ))
}

/// One emitted document with its markdown as sections, read off the
/// file the renderer just wrote when it declared none.
struct Collected {
    md: RenderedDocument,
    sections: Vec<Section>,
}

pub fn render_diff_source(
    renders: &Renders,
    source: RenderSource,
    pair: &DiffPair,
) -> Result<RenderReport> {
    let RenderSource {
        name,
        provider,
        data_root,
        rendered_root,
        now,
        raw_db,
        progress,
        ..
    } = source;
    let declared_params = renders.declared_params();
    let store = IndexedMarkdownStore::open(&rendered_root, provider)
        .map(|s| s.with_now(&now))
        .with_context(|| format!("open diff render store for {}", name))?;

    tracing::info!(source = %name, from = %pair.from, to = %pair.to, "diff: starting");
    // One pass per side, each scanning from the other: the raw diff
    // names the same rows either way, and a side renders the render units of
    // the rows that exist at its own pin. A row deleted between the two
    // has no render unit at `to` — nothing there to load it into — and is
    // named only by the pass at `from`; an added one only by the pass at
    // `to`. The stale set is empty rather than absent so the scan
    // decides alone: `None` would mean "render everything".
    let none_stale: HashSet<String> = HashSet::new();
    let max = pair.max_documents;
    let side = |pin: &str, since: &str| match renders {
        Renders::Processors(processors) => collect(
            processors,
            &name,
            &data_root,
            &now,
            &progress,
            Some(since),
            pin,
            &none_stale,
            max,
        ),
        Renders::Organize(source) => {
            let raw_db = raw_db.as_deref().context("a diff has a raw store")?;
            Side::organized(&**source, raw_db, pin, since, max)
        }
    };
    let to_side = side(&pair.read_to, &pair.read_from).context("render the `to` side")?;
    let from_side = side(&pair.read_from, &pair.read_to).context("render the `from` side")?;
    tracing::info!(
        source = %name,
        render_units = to_side.render_units.len(),
        to_docs = to_side.docs.len(),
        from_docs = from_side.docs.len(),
        "diff: both sides rendered"
    );

    let mut docs = 0usize;
    let mut unchanged_docs = 0usize;
    let mut totals = Counts::default();
    let mut emitted: BTreeSet<String> = BTreeSet::new();
    let mut changed: Vec<Changed> = Vec::new();
    let uuids: BTreeSet<&String> = to_side.docs.keys().chain(from_side.docs.keys()).collect();
    store.begin_batch()?;
    let written = (|| -> Result<()> {
        let mut page = EmittedPage::default();
        for uuid in uuids {
            let to = to_side.docs.get(uuid);
            let from = from_side.docs.get(uuid);
            let diff = diff_document(
                from.map(|c| (c.md.rows.as_slice(), c.sections.as_slice())),
                to.map(|c| (c.md.rows.as_slice(), c.sections.as_slice())),
            );
            let base = to.or(from).expect("a uuid comes from one side");
            let sections_same = to.is_some_and(|t| from.is_some_and(|f| t.sections == f.sections));
            if diff.counts.changed() == 0 && sections_same {
                // Named by the scan, rendered the same: a raw change the
                // renderer does not show. Not a document of this diff.
                unchanged_docs += 1;
                continue;
            }
            totals.added += diff.counts.added;
            totals.removed += diff.counts.removed;
            totals.modified += diff.counts.modified;
            totals.unchanged += diff.counts.unchanged;
            changed.push(Changed {
                document_uuid: uuid.to_string(),
                status: document_status(from.is_some(), to.is_some()),
                parents: parents_outside(uuid, &diff.rows),
            });
            // The source's processors ran under the diff group's name, so
            // every id here is already the diff's own — a diff row is
            // about the source's entity but is not it, and the source's
            // own row keeps its uuid. `upstream_id` is the backpointer to
            // the real thing, which is what a person copying it wants.
            let doc = RenderedDocument {
                document_uuid: uuid.to_string(),
                source_id: name.clone(),
                render_unit_key: base.md.render_unit_key.clone(),
                render_version: base.md.render_version,
                rows: diff.rows,
                sections: diff.sections,
                front: base.md.front.clone(),
                heading: base.md.heading.clone(),
                edges: base.md.edges.clone(),
                // The people are the source's; a diff row only compares.
                contact: None,
                filings: Vec::new(),
                photos: Vec::new(),
                images: Vec::new(),
                problems: base.md.problems.clone(),
            };
            emitted.insert(doc.document_uuid.clone());
            page.push(&store, Emitted::Document(doc))?;
            docs += 1;
            progress.metric("documents_rendered_total", &[], docs as i64);
        }
        let known = known_nodes(&to_side, &from_side);
        for node in containers_above(&changed, &emitted, &known)? {
            emitted.insert(node.uuid().to_string());
            page.push(&store, Emitted::Node(node))?;
        }
        page.write(&store)
            .context("store the documents and the containers above what changed")?;
        // Every render unit either side rendered, with what the `to` side
        // read — the declaration a later run's reverse lookup would use,
        // and what the sweep below keys on.
        for (render_unit, inputs) in to_side.render_units.iter().chain(
            from_side
                .render_units
                .iter()
                .filter(|(b, _)| !to_side.render_units.contains_key(*b)),
        ) {
            store
                .put_inputs(render_unit, inputs)
                .with_context(|| format!("record inputs of render unit {render_unit}"))?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = store.rollback_batch();
        return Err(e);
    }
    store.commit_batch()?;

    // Every run is a full walk, so the per-render-unit sweep has nothing to
    // weigh: what a side declared goes the way it always has.
    let render_units: BTreeMap<String, Ending> = to_side
        .render_units
        .keys()
        .chain(from_side.render_units.keys())
        .map(|render_unit| {
            let ending = Ending {
                fate: Fate::Swept,
                inputs_unwritten: false,
            };
            (render_unit.clone(), ending)
        })
        .collect();
    let stored_cursor = store.cursor()?;
    let declared_params_text = declared_params.to_string();
    // Every run is a full walk of a fixed pair, so whatever an earlier
    // pair produced and this one did not is swept.
    let sealed = seal_run(
        &store,
        RunEnd {
            source_id: &name,
            sweep: true,
            keep: &emitted,
            render_units: &render_units,
            cursor: Some(&pair.to)
                .filter(|to| {
                    stored_cursor
                        .as_ref()
                        .is_none_or(|c| c.raw_commit != **to || c.params != declared_params_text)
                })
                .map(|to| {
                    let stamp = datalib_time::split_stamp(&now);
                    RenderCursorRow {
                        source_id: name.clone(),
                        raw_commit: to.clone(),
                        params: declared_params_text.clone(),
                        rendered_at_utc: stamp.utc,
                        tz_offset: stamp.tz_offset,
                    }
                }),
        },
    )?;
    tracing::info!(
        source = %name,
        docs,
        unchanged_docs,
        added = totals.added,
        removed = totals.removed,
        modified = totals.modified,
        unchanged = totals.unchanged,
        swept = sealed.removed,
        "diff: rows by fate"
    );
    let msg = format!(
        "diff {name}: {docs} document(s) between {} and {} ({} added, {} removed, {} modified)",
        pair.from, pair.to, totals.added, totals.removed, totals.modified
    );
    store
        .commit(&msg)
        .with_context(|| format!("commit diff render store for {}", name))?;
    let versions = store.render_versions()?;
    let problems = store.own_problem_counts()?;
    let holdings = store.holdings()?;
    let head = store.content_version()?;
    store.close();
    if let Renders::Processors(processors) = renders {
        let declared = declared_render_versions(processors);
        every_stored_version_must_be_declared(&name, &rendered_root, &versions, declared.as_ref())?;
    }
    Ok(RenderReport {
        docs,
        removed: sealed.removed,
        holdings,
        problems,
        head,
        // No checkpoints: the one commit seals every document.
        unsealed: docs as u64,
    })
}

/// Run every processor once at `pin`, scanning from `cursor`, and keep
/// what it emitted rather than storing it. The renderer still writes
/// its `.md` and blobs to their real paths; the file is read back at
/// once when the renderer declared no sections, and overwritten by the
/// subtraction's result later. The side stops at `max_documents`: a
/// diff that big was not the one asked for, and failing on the
/// document after the cap costs that many renders and no more.
#[allow(clippy::too_many_arguments)]
fn collect(
    processors: &[Box<dyn RenderProcessor>],
    name: &str,
    data_root: &Path,
    now: &str,
    progress: &Progress,
    cursor: Option<&str>,
    pin: &str,
    stale: &HashSet<String>,
    max_documents: usize,
) -> Result<Side> {
    let side = Mutex::new(Side::default());
    let mut on_doc = |out: Emitted| side.lock().unwrap().keep(out, pin, max_documents);
    // A side that could not build a render unit has no document for it, and
    // the diff shows it gone on that side.
    let mut on_declare = |render_unit: &str, end: RenderUnitEnd<'_>| -> Result<()> {
        let inputs = match end {
            RenderUnitEnd::Read(inputs) => inputs.to_vec(),
            RenderUnitEnd::Excluded => Vec::new(),
            RenderUnitEnd::Failed(_) => return Ok(()),
        };
        let mut side = side.lock().unwrap();
        side.render_units.insert(render_unit.to_string(), inputs);
        Ok(())
    };
    // A diff compares documents; what a side could not parse is not
    // part of the comparison and has its own home in the source's
    // render store.
    let mut on_problems =
        |_: &datalib_etl_render::processor::ReadScope,
         _: &[datalib_schema::problems::ProblemRow]| Ok(());
    for proc in processors {
        let ctx = RenderCtx::new(
            name,
            data_root,
            now,
            progress,
            cursor,
            Some(pin),
            Some(stale),
            &mut on_doc,
            &mut on_declare,
            &mut on_problems,
        )
        .emitting_every_container();
        futures::executor::block_on(proc.run(&ctx))
            .with_context(|| format!("processor {} at {pin}", proc.id()))?;
    }
    let side = side.into_inner().unwrap();
    if side.capped {
        return Err(DiffTooLarge {
            pin: pin.to_string(),
            max_documents,
        }
        .into());
    }
    Ok(side)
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

/// The parents a diff document names that are none of its own rows:
/// where it sits, and anywhere a row of it sits outside it.
fn parents_outside(document_uuid: &str, rows: &[DatalibNode]) -> BTreeSet<String> {
    let own: HashSet<&str> = std::iter::once(document_uuid)
        .chain(rows.iter().map(|r| r.uuid.as_str()))
        .collect();
    rows.iter()
        .filter_map(|r| r.parent_uuid.as_ref())
        .filter(|p| !own.contains(p.as_str()))
        .cloned()
        .collect()
}

/// A node either side knows, and what its row is written with.
struct Known {
    node: DataNodeRow,
    provider: Provider,
    source_label: String,
    render_unit_key: String,
    render_version: u32,
}

/// Every node either side emitted on its own or holds as a row of a
/// document, the `to` side's where both know one.
fn known_nodes(to: &Side, from: &Side) -> HashMap<String, Known> {
    let mut known: HashMap<String, Known> = HashMap::new();
    for side in [to, from] {
        for n in side.nodes.values() {
            known.entry(n.uuid().to_string()).or_insert_with(|| Known {
                node: n.node.clone(),
                provider: n.provider,
                source_label: n.source_label.clone(),
                render_unit_key: n.render_unit_key.clone(),
                render_version: n.render_version,
            });
        }
        for doc in side.docs.values() {
            let md = &doc.md;
            let Some(row) = md.rows.iter().find(|r| r.is_document) else {
                continue;
            };
            let Some(provider) = Provider::parse(&row.provider) else {
                continue;
            };
            for node in md.nodes() {
                known.entry(node.uuid.clone()).or_insert_with(|| Known {
                    node,
                    provider,
                    source_label: row.source_label.clone(),
                    render_unit_key: md
                        .render_unit_key
                        .clone()
                        .unwrap_or_else(|| md.document_uuid.clone()),
                    render_version: md.render_version,
                });
            }
        }
    }
    known
}

/// Each container between a changed document and the top of the source,
/// once, as the node it is in the source, emitted on its own, with how what
/// lies under it differs: added or removed when everything under it was,
/// modified otherwise. A container with no change under it is left out.
/// A parent no side knows fails the diff by name rather than leave a
/// row pointing nowhere.
fn containers_above(
    changed: &[Changed],
    documents: &BTreeSet<String>,
    known: &HashMap<String, Known>,
) -> Result<Vec<RenderedNode>> {
    let mut status: BTreeMap<&str, DiffStatus> = BTreeMap::new();
    for doc in changed {
        for parent in &doc.parents {
            let mut at = Some(parent.as_str());
            let mut steps = 0usize;
            while let Some(uuid) = at.filter(|u| !documents.contains(*u)) {
                let k = known.get(uuid).with_context(|| {
                    format!(
                        "diff document {} sits under {uuid}, which neither side's render \
                         emitted or holds",
                        doc.document_uuid
                    )
                })?;
                status
                    .entry(k.node.uuid.as_str())
                    .and_modify(|s| *s = combine(*s, doc.status))
                    .or_insert(doc.status);
                steps += 1;
                anyhow::ensure!(
                    steps <= known.len(),
                    "the containers above diff document {} name each other in a loop",
                    doc.document_uuid
                );
                at = k.node.parent_uuid.as_deref();
            }
        }
    }
    Ok(status
        .into_iter()
        .map(|(uuid, s)| {
            let k = &known[uuid];
            RenderedNode::new(
                k.node.clone(),
                k.provider,
                k.source_label.clone(),
                k.render_unit_key.clone(),
                k.render_version,
            )
            .differing(s)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// One processor, `n` documents; the sink refuses the one past the
    /// cap — and the side fails even when the processor, as contact-common
    /// does, logs a document's failure and carries on.
    #[test]
    fn a_side_past_the_cap_fails_the_step() {
        struct Emits(usize, bool);
        #[async_trait::async_trait]
        impl RenderProcessor for Emits {
            fn id(&self) -> &str {
                "emits"
            }
            async fn run(&self, ctx: &RenderCtx<'_>) -> Result<String> {
                for i in 0..self.0 {
                    let emitted = ctx.emit_doc(RenderedDocument {
                        document_uuid: format!("d{i}"),
                        source_id: "s".into(),
                        render_unit_key: None,
                        render_version: 1,
                        rows: vec![],
                        sections: vec![Section::says(
                            Some(&format!("d{i}")),
                            datalib_etl_render::blocks::markdown("x"),
                        )],
                        front: Default::default(),
                        heading: None,
                        edges: vec![],
                        contact: None,
                        filings: Vec::new(),
                        photos: Vec::new(),
                        images: Vec::new(),
                        problems: vec![],
                    });
                    // `true`: swallow the sink's answer, as a provider that
                    // treats every failed document as that document's own.
                    if !self.1 {
                        emitted?;
                    }
                }
                Ok("ok".into())
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        let none: HashSet<String> = HashSet::new();
        let run = |n: usize, cap: usize, swallows: bool| {
            let procs: Vec<Box<dyn RenderProcessor>> = vec![Box::new(Emits(n, swallows))];
            collect(
                &procs,
                "s",
                dir.path(),
                "now",
                &progress,
                None,
                "c",
                &none,
                cap,
            )
        };
        assert_eq!(
            run(3, 3, false).unwrap().docs.len(),
            3,
            "at the cap is fine"
        );
        for swallows in [false, true] {
            let err = match run(4, 3, swallows) {
                Ok(_) => panic!("the fourth document must fail the side (swallows={swallows})"),
                Err(e) => e,
            };
            assert!(too_large(&err).is_some(), "{err:#}");
            let text = format!("{err:#}");
            assert!(text.contains("more than 3 document(s)"), "{text}");
            assert!(text.contains("max_documents"), "{text}");
        }
    }

    mod organized {
        use super::*;
        use async_trait::async_trait;
        use datalib_etl::doltlite_raw;
        use datalib_etl_organize::{
            text, Function, NodeParts, Output, Reader, Source, Table, Units,
        };
        use datalib_etl_render::node_parts::DocumentFacts;
        use datalib_etl_render::order_key::OrderKey;
        use datalib_schema::kinds::Kind;
        use datalib_sql::{test_sql, test_sql_id, Sql};

        static MESSAGES: Table = Table {
            name: "messages",
            key: "id",
            columns: &[text("chat_id"), text("says")],
        };

        fn row(chat: &str, uuid: &str, words: &str) -> DatalibNode {
            DatalibNode::builder()
                .uuid(uuid)
                .kind(Kind::new("Test"))
                .provider(Provider::Test)
                .source_label("Test")
                .words(words)
                .document_uuid(Some(chat.to_string()))
                .parent_uuid((chat != uuid).then(|| chat.to_string()))
                .is_document(chat == uuid)
                .item_count(Some(1))
                .build()
                .map(|row| DatalibNode {
                    source_id: Some("bridge-diff".to_string()),
                    ..row
                })
                .unwrap()
        }

        struct Bridge;

        #[async_trait]
        impl Source for Bridge {
            fn id(&self) -> &str {
                "bridge-diff"
            }
            fn version(&self) -> u32 {
                1
            }
            fn raw(&self) -> Vec<&'static Table> {
                vec![&MESSAGES]
            }
            fn functions(&self) -> &'static [Function] {
                static FUNCTIONS: &[Function] = &[
                    Function::new("message", Units::Rows(&MESSAGES)),
                    Function::new("chat", Units::Values(&MESSAGES, "chat_id")),
                ];
                FUNCTIONS
            }
            async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
                if name == "chat" {
                    anyhow::ensure!(unit != "holodeck", "the safeties are off");
                    return Ok(Output::nodes([NodeParts {
                        document: Some(DocumentFacts::default()),
                        ..NodeParts::of(row(unit, unit, ""))
                    }]));
                }
                let Some(m) = read.get(&MESSAGES, unit).await? else {
                    return Ok(Output::default());
                };
                let says = m.get("says").unwrap_or_default();
                let section = Section::says(Some(unit), datalib_etl_render::blocks::markdown(says));
                Ok(Output::nodes([NodeParts {
                    section: Some(section.at(OrderKey::default().text(unit))),
                    ..NodeParts::of(row(m.get("chat_id").unwrap_or_default(), unit, says))
                }]))
            }
        }

        fn renders() -> Renders {
            Renders::Organize(Box::new(Bridge))
        }

        /// A raw store with three chats, and one more that cannot be built,
        /// and its two commits.
        async fn raw_store(at: &Path) -> (String, String) {
            let ddl = [
                "CREATE TABLE IF NOT EXISTS messages (\
                 id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, says TEXT)",
                "CREATE INDEX IF NOT EXISTS messages_by_chat ON messages (chat_id, id)",
            ];
            let writer = doltlite_raw::open(at, &ddl).await.unwrap();
            let mut commits = Vec::new();
            for statements in [
                vec![
                    "INSERT INTO messages VALUES ('m1', 'bridge', 'Report.'), \
                     ('m2', 'bridge', 'Engage.'), ('m3', 'bridge', 'Hold.'), \
                     ('m5', 'ten-forward', 'Tea.'), ('m6', 'sickbay', 'Next.')",
                ],
                vec![
                    "UPDATE messages SET says = 'Belay that.' WHERE id = 'm2'",
                    "DELETE FROM messages WHERE id IN ('m3', 'm6')",
                    "INSERT INTO messages VALUES ('m4', 'bridge', 'Make it so.'), \
                     ('m7', 'holodeck', 'Computer, end program.')",
                ],
            ] {
                for sql in statements {
                    let sql = Sql::dynamic(test_sql_id!(), sql);
                    sql.query().execute(&writer).await.unwrap();
                }
                doltlite_raw::commit_run(&writer, "change").await.unwrap();
                let head = doltlite_raw::head_commit(&writer).await.unwrap();
                commits.push(head.unwrap());
            }
            writer.close().await;
            (commits.remove(0), commits.remove(0))
        }

        fn pair(from: &str, to: &str, max_documents: usize) -> DiffPair {
            DiffPair {
                from: from.into(),
                to: to.into(),
                read_from: from.into(),
                read_to: to.into(),
                max_documents,
            }
        }

        fn at(dir: &Path, raw: &Path) -> RenderSource {
            RenderSource {
                name: "bridge-diff".into(),
                provider: Provider::Test,
                data_root: dir.to_path_buf(),
                rendered_root: dir.join("bridge-diff/render_markdown"),
                now: "2369-04-15T00:00:00+00:00".into(),
                cadence: Default::default(),
                page_size: datalib_etl_render::pages::PageSize::DEFAULT,
                raw_db: Some(raw.to_path_buf()),
                progress: Progress::default(),
            }
        }

        /// A chat in the diff is its own node and the messages that changed:
        /// what was said around them is not built, and a chat nobody wrote
        /// in is not there, nor one that cannot be built.
        #[tokio::test(flavor = "multi_thread")]
        async fn a_diff_of_nodes_holds_the_ones_that_changed() {
            let dir = tempfile::tempdir().unwrap();
            let raw = dir.path().join("entities.doltlite_db");
            let (from, to) = raw_store(&raw).await;
            let source = at(dir.path(), &raw);
            let rendered = source.rendered_root.clone();
            let ran = tokio::task::spawn_blocking(move || {
                render_diff_source(&renders(), source, &pair(&from, &to, 3))
            });
            assert_eq!(ran.await.unwrap().unwrap().docs, 2);

            let path = datalib_etl_render::indexed_markdown::path_for(&rendered);
            let store = doltlite_raw::open_reader(&path, None)
                .await
                .unwrap()
                .unwrap();
            let rows: Vec<(String, String)> = test_sql!(
                "SELECT uuid || ' in ' || document_uuid, coalesce(diff_status, '') \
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
            let raw = dir.path().join("entities.doltlite_db");
            let (from, to) = raw_store(&raw).await;
            let source = at(dir.path(), &raw);
            let ran = tokio::task::spawn_blocking(move || {
                render_diff_source(&renders(), source, &pair(&from, &to, 1))
            });
            let Err(err) = ran.await.unwrap() else {
                panic!("three chats changed and one was allowed");
            };
            assert!(too_large(&err).is_some(), "{err:#}");
        }
    }

    fn known(uuid: &str, parent: Option<&str>) -> (String, Known) {
        let node = DataNodeRow::new(uuid, "s-diff", datalib_schema::kinds::Kind::new("Folder"))
            .named(Some(uuid.to_string()))
            .place()
            .under(&datalib_schema::data_nodes::Lineage {
                parent_uuid: parent.map(str::to_string),
                ..Default::default()
            });
        let k = Known {
            node,
            provider: Provider::Test,
            source_label: "Test".into(),
            render_unit_key: "folders".into(),
            render_version: 1,
        };
        (uuid.to_string(), k)
    }

    fn changed(uuid: &str, status: DiffStatus, parent: &str) -> Changed {
        Changed {
            document_uuid: uuid.into(),
            status,
            parents: [parent.to_string()].into(),
        }
    }

    /// A diff emits each container above a changed document once, up to
    /// the top, saying added or removed only when everything under it
    /// was; a container with nothing changed under it is left out.
    #[test]
    fn a_diff_keeps_the_containers_above_what_changed() {
        let known: HashMap<String, Known> = [
            known("top", None),
            known("grown", Some("top")),
            known("emptied", Some("top")),
            known("quiet", Some("top")),
        ]
        .into_iter()
        .collect();
        let docs = [
            changed("a", DiffStatus::Added, "grown"),
            changed("b", DiffStatus::Modified, "grown"),
            changed("c", DiffStatus::Removed, "emptied"),
            changed("d", DiffStatus::Removed, "emptied"),
        ];
        let documents: BTreeSet<String> = ["a", "b", "c", "d"].map(String::from).into();
        let emitted = containers_above(&docs, &documents, &known).unwrap();
        let got: Vec<(&str, Option<&str>, DiffStatus)> = emitted
            .iter()
            .map(|n| {
                (
                    n.uuid(),
                    n.node.parent_uuid.as_deref(),
                    n.diff_status.unwrap(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("emptied", Some("top"), DiffStatus::Removed),
                ("grown", Some("top"), DiffStatus::Modified),
                ("top", None, DiffStatus::Modified),
            ]
        );

        let only_added = [changed("a", DiffStatus::Added, "grown")];
        let emitted = containers_above(&only_added, &documents, &known).unwrap();
        assert!(
            emitted
                .iter()
                .all(|n| n.diff_status == Some(DiffStatus::Added)),
            "everything under it added: {emitted:?}"
        );
    }

    /// A parent no side knows fails the diff by name, rather than leave a
    /// row pointing at nothing.
    #[test]
    fn a_parent_no_side_knows_fails_the_diff() {
        let known: HashMap<String, Known> = [known("top", None)].into_iter().collect();
        let docs = [changed("a", DiffStatus::Added, "elsewhere")];
        let err = containers_above(&docs, &BTreeSet::new(), &known)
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
