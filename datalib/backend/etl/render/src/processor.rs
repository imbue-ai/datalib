//! The render processor and its run context.
//!
//! Split from [`datalib_etl::processor`], which keeps the download
//! half. The two contexts share no fields: a render pass wants the raw
//! cursor and the three document sinks, a download wants the
//! store handle, the metrics scope and the interrupt hooks. In one
//! struct every field would be an `Option` and half the accessors
//! would panic on the wrong phase — and, because the sinks carry
//! `RenderedDocument`, it would put `datalib_schema` in front of every
//! downloader.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use async_trait::async_trait;

use datalib_etl::processor::PlanContext;
use datalib_etl::progress::Progress;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope, Stage};

use crate::grid_index::{RenderedDocument, RenderedNode};
pub use crate::indexed_markdown::Input;
use crate::inputs::{RawRange, RenderUnit};
use crate::pages::PageSize;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::providers::Provider;

/// One processor of a source's render step, as the step driver runs it.
#[async_trait]
pub trait RenderProcessor: Send + Sync {
    fn id(&self) -> &str;

    async fn run(&self, ctx: &RenderCtx<'_>) -> Result<String>;

    /// The renderer version this processor writes. `None` from a
    /// processor that does not version its output; the driver treats a
    /// source with any undeclared processor as undeclared overall.
    fn render_version(&self) -> Option<u32> {
        None
    }

    /// The knobs that shape this processor's output — a period, a label
    /// filter. The driver stores them beside the cursor and, when they
    /// differ from the stored ones, renders every render unit again rather
    /// than only the changed ones. A processor with no knobs returns the
    /// empty object, which never differs from itself. Every key of a
    /// render config but `common` is such a knob, and
    /// `every_render_knob_is_a_render_param` in `datalib_step` fails on
    /// one left out.
    fn render_params(&self) -> serde_json::Value {
        serde_json::json!({})
    }

    /// The `grid_rows.uuid` of the row a raw entity — `id` in raw table
    /// `table` — is, or belongs to: how a download's problem, which
    /// knows only the raw key, reaches the row a person can open. `None`
    /// where this processor has no row for it. The driver keeps the
    /// answer only when the store holds that row.
    fn item_of_entity(&self, _source_id: &str, _table: &str, _id: &str) -> Option<String> {
        None
    }

    /// Where [`item_of_entity`](Self::item_of_entity) cannot mint the
    /// uuid, because it embeds a stamp the raw key does not carry: the
    /// row's `(upstream_entity_kind, upstream_id)`, which the driver
    /// looks up in the store.
    fn upstream_of_entity(&self, _table: &str, _id: &str) -> Option<(&'static str, String)> {
        None
    }
}

/// What a provider writes to render a source whose render step runs one
/// processor over its raw store — every source but one. The processor
/// around it, [`plan_source_render`], carries the step id and the raw
/// path; this carries the knobs and the work.
#[async_trait]
pub trait SourceRender: Send + Sync + 'static {
    /// The provider's name: the first segment of the processor id,
    /// `<provider>/<source>/render`, which keys the render params the
    /// driver stores beside the cursor.
    const PROVIDER: &'static str;

    fn render_version(&self) -> u32;

    /// See [`RenderProcessor::render_params`].
    fn render_params(&self) -> serde_json::Value {
        serde_json::json!({})
    }

    /// See [`RenderProcessor::item_of_entity`].
    fn item_of_entity(&self, _source_id: &str, _table: &str, _id: &str) -> Option<String> {
        None
    }

    /// See [`RenderProcessor::upstream_of_entity`].
    fn upstream_of_entity(&self, _table: &str, _id: &str) -> Option<(&'static str, String)> {
        None
    }

    async fn run(&self, raw_path: &Path, ctx: &RenderCtx<'_>) -> Result<String>;
}

/// The render step's processors for a source rendered by one
/// [`SourceRender`]: one.
pub fn plan_source_render<R: SourceRender>(
    ctx: PlanContext,
    raw_path: &Path,
    render: R,
) -> Vec<Box<dyn RenderProcessor>> {
    vec![Box::new(SourceRenderProcessor {
        id: format!("{}/{}/render", R::PROVIDER, ctx.name),
        raw_path: raw_path.to_path_buf(),
        render,
    })]
}

struct SourceRenderProcessor<R> {
    id: String,
    raw_path: PathBuf,
    render: R,
}

#[async_trait]
impl<R: SourceRender> RenderProcessor for SourceRenderProcessor<R> {
    fn id(&self) -> &str {
        &self.id
    }

    async fn run(&self, ctx: &RenderCtx<'_>) -> Result<String> {
        self.render.run(&self.raw_path, ctx).await
    }

    fn render_version(&self) -> Option<u32> {
        Some(self.render.render_version())
    }

    fn render_params(&self) -> serde_json::Value {
        self.render.render_params()
    }

    fn item_of_entity(&self, source_id: &str, table: &str, id: &str) -> Option<String> {
        self.render.item_of_entity(source_id, table, id)
    }

    fn upstream_of_entity(&self, table: &str, id: &str) -> Option<(&'static str, String)> {
        self.render.upstream_of_entity(table, id)
    }
}

/// The render unit a source emits its containers under: which tables it
/// reads whole, and what each node's row says of the source.
pub struct Containers<'a> {
    pub render_unit_key: &'a str,
    pub reads: &'a [&'static str],
    pub provider: Provider,
    pub source_label: &'a str,
    pub render_version: u32,
}

/// What a render emits: a document, or a data node that is no document
/// and owns itself (a folder, a label). Both belong to the render unit
/// they name.
#[derive(Debug, Clone)]
pub enum Emitted {
    Document(RenderedDocument),
    Node(RenderedNode),
}

impl Emitted {
    /// The uuid it is stored under, a document's or a node's.
    pub fn owner(&self) -> &str {
        match self {
            Emitted::Document(md) => &md.document_uuid,
            Emitted::Node(n) => n.uuid(),
        }
    }

    pub fn render_unit_key(&self) -> Option<&str> {
        match self {
            Emitted::Document(md) => md.render_unit_key.as_deref(),
            Emitted::Node(n) => Some(&n.render_unit_key),
        }
    }
}

/// A render processor emits each finished document and node through this
/// callback. The one the render step passes (`datalib_step/lib/src/render.rs`,
/// `render_diff.rs` for a diff group) writes it into the render store.
/// `Send` so a render processor's `run` future stays `Send` like every
/// other processor's.
pub type DocCallback<'a> = dyn FnMut(Emitted) -> Result<()> + Send + 'a;

/// How a run ended one render unit it looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderUnitEnd<'a> {
    /// Built, from these raw rows — every one it asked for, found or
    /// not, so a later change to any of them names the render unit again.
    /// What the store holds under the render unit that the run did not emit
    /// is gone. A render unit declared with no rows that emitted nothing is
    /// gone only when the diff says the rows it was last built from
    /// left; otherwise its documents stay, with a warning.
    Read(&'a [Input]),
    /// Left out on purpose — a filter the renderer applies — so its
    /// documents go whatever the diff says.
    Excluded,
    /// Its build failed, for this reason. Its documents stay as they
    /// were, each with the reason as a problem, even on a full walk.
    Failed(&'a str),
}

/// Where a processor says how each render unit it looked at ended.
pub type DeclareCallback<'a> = dyn FnMut(&str, RenderUnitEnd<'_>) -> Result<()> + Send + 'a;

/// A processor reports what it could not do with raw entities — a
/// payload that would not deserialize has no document to file a
/// problem under — and the driver stores the rows under those entities.
/// The [`ReadScope`] says what the report is complete for: every
/// parse-stage row on an entity of a table the parse read whole is
/// replaced by the report, so a row that reads cleanly again is
/// cleared; a table read in part keeps what it had and gains the
/// report.
pub type ProblemsCallback<'a> = dyn FnMut(&ReadScope, &[ProblemRow]) -> Result<()> + Send + 'a;

/// Where a processor reads what render units declared when they last
/// rendered: for each unit named, the first row id it read from the
/// table named. The render step's callback reads the render store it
/// found the stale units in.
pub type DeclaredCallback<'a> =
    dyn FnMut(&[&str], &str) -> Result<HashMap<String, String>> + Send + 'a;

/// What a problem report is the whole truth about, and so what it
/// replaces in the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadScope {
    /// Every row of these raw tables was read: the report is complete
    /// for them, and an entity not in it reads cleanly now.
    Whole(Vec<&'static str>),
    /// Only some rows were read — the changed ones. The report adds
    /// to what the store holds and clears nothing it does not name.
    Partial,
    /// One document, by `document_uuid`, that this run could not
    /// produce at all — a conversion that failed. Replaces the
    /// document's rows, the way emitting it would; the run that does
    /// produce it clears them again.
    Document(String),
}

/// One raw row a parse could not read: the table and id that name it
/// in the raw store, and what the payload looked like. What a provider
/// records instead of `continue`ing past the row, so the row is counted
/// and reported rather than only dropped
/// (`docs/dev/data_architecture_parse_and_render.md` §"R1 — Drop, count,
/// log; never abort, never hide").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unparsed {
    pub table: &'static str,
    pub id: String,
    pub sample: String,
}

impl Unparsed {
    /// `sample` is the payload's first characters, or the parse error
    /// when the payload is not text at all.
    pub fn new(table: &'static str, id: impl Into<String>, sample: &str) -> Self {
        Unparsed {
            table,
            id: id.into(),
            sample: datalib_schema::problems::sample_of(sample),
        }
    }

    /// The sweep key: unique across a store's tables, so a `users` row
    /// and a `messages` row with the same id are two entities. The
    /// table is the prefix, which is how a whole-table report finds
    /// the rows it replaces.
    pub fn entity_id(&self) -> String {
        format!("{}:{}", self.table, self.id)
    }
}

/// The problem a document carries when a run could not produce it
/// again: [`RenderCtx::report_document_failed`]'s row, and the one the
/// driver writes on each document of a failed render unit. One recipe, so the
/// two are one row when both are written.
pub fn document_failed(
    source_id: &str,
    document_uuid: &str,
    error: &str,
    render_version: Option<u32>,
) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Markdown(document_uuid),
        Some(document_uuid),
        Outcome::Dropped,
        Problem::record(Reason::RenderFailed, error),
        render_version,
    )
}

/// Interior-mutable wrapper around the [`DocCallback`] passed to
/// [`RenderCtx::new`],
/// which [`RenderCtx::emit_doc`] calls with each rendered document, so a
/// render processor can hand documents over through a shared
/// `&RenderCtx`. The `Mutex`
/// keeps [`RenderCtx`] `Sync` (hence every `run` future `Send`); per-source
/// render is sequential, so the lock is never actually contended.
struct DocSink<'a> {
    cb: Mutex<&'a mut DocCallback<'a>>,
}

struct DeclareSink<'a> {
    cb: Mutex<&'a mut DeclareCallback<'a>>,
}

struct ProblemsSink<'a> {
    cb: Mutex<&'a mut ProblemsCallback<'a>>,
}

struct DeclaredSource<'a> {
    cb: Mutex<&'a mut DeclaredCallback<'a>>,
}

/// Driver-owned context handed to every [`RenderProcessor::run`].
pub struct RenderCtx<'a> {
    /// The source's id — its group, the directory its rendered tree
    /// lives under. Not the display name the config may also give it.
    pub name: &'a str,
    /// Workspace root — the parent of the `render_markdown/` tree render
    /// processors write into.
    pub root: &'a Path,
    /// Run timestamp, threaded through for deterministic stamping.
    pub now: &'a str,
    /// Per-source progress hook.
    pub progress: &'a Progress,
    /// The raw-store commit the previous render consumed: the `from_ref`
    /// for this run's `dolt_diff` scan. `None` means render everything —
    /// there is no earlier render, or the driver wants every render unit again
    /// (renderer version or params changed).
    pub raw_cursor: Option<&'a str>,
    /// The raw-store commit the driver pinned for this run, when it did.
    /// A provider pins the same one (`Pin::at`) rather than sampling HEAD,
    /// so what it loads is what `stale_render_units` was computed against.
    pub raw_pin: Option<&'a str>,
    /// Render units whose declared inputs changed since `raw_cursor`, from the
    /// driver's reverse lookup in `render_inputs`: render these, plus
    /// whatever the provider's own forward scan adds. `None` when the
    /// driver could not say — no cursor, or nothing declared yet — and
    /// the provider's scan is on its own.
    pub stale_render_units: Option<&'a HashSet<String>>,
    /// How much of the raw store to read at once.
    pub page_size: PageSize,
    emit: DocSink<'a>,
    declare: DeclareSink<'a>,
    problems: ProblemsSink<'a>,
    declared: Option<DeclaredSource<'a>>,
    consumed: Mutex<Option<String>>,
    /// The render units [`Self::emit_containers`] declared this run.
    containers: Mutex<HashSet<String>>,
    /// [`Self::emit_containers`] emits whatever the stale set says.
    every_container: bool,
}

impl<'a> RenderCtx<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        name: &'a str,
        root: &'a Path,
        now: &'a str,
        progress: &'a Progress,
        raw_cursor: Option<&'a str>,
        raw_pin: Option<&'a str>,
        stale_render_units: Option<&'a HashSet<String>>,
        on_doc: &'a mut DocCallback<'a>,
        on_declare: &'a mut DeclareCallback<'a>,
        on_problems: &'a mut ProblemsCallback<'a>,
    ) -> Self {
        Self {
            name,
            root,
            now,
            progress,
            raw_cursor,
            raw_pin,
            stale_render_units,
            page_size: PageSize::DEFAULT,
            emit: DocSink {
                cb: Mutex::new(on_doc),
            },
            declare: DeclareSink {
                cb: Mutex::new(on_declare),
            },
            problems: ProblemsSink {
                cb: Mutex::new(on_problems),
            },
            declared: None,
            consumed: Mutex::new(None),
            containers: Mutex::new(HashSet::new()),
            every_container: false,
        }
    }

    pub fn with_page_size(self, page_size: PageSize) -> Self {
        Self { page_size, ..self }
    }

    /// Where [`Self::first_row_each_stale_unit_read`] reads: the render
    /// store the stale render units were found in.
    pub fn reading_declared_inputs(self, on_declared: &'a mut DeclaredCallback<'a>) -> Self {
        Self {
            declared: Some(DeclaredSource {
                cb: Mutex::new(on_declared),
            }),
            ..self
        }
    }

    /// For each render unit the driver found stale, the first row of
    /// `table` it read when it last rendered; a unit that read none is
    /// left out. A provider whose render unit key is minted from a raw
    /// key finds that key from this row, without listing every key the
    /// raw store holds.
    pub fn first_row_each_stale_unit_read(&self, table: &str) -> Result<HashMap<String, String>> {
        let Some(stale) = self.stale_render_units.filter(|s| !s.is_empty()) else {
            return Ok(HashMap::new());
        };
        let Some(declared) = &self.declared else {
            anyhow::bail!(
                "{} render units are stale, and this run has no render store to read what they declared",
                stale.len()
            );
        };
        let units: Vec<&str> = stale.iter().map(String::as_str).collect();
        let mut cb = declared.cb.lock().unwrap();
        (cb)(&units, table)
    }

    /// A diff group's side: it names the containers above every document
    /// that changed, so it needs them whether or not their own rows did.
    pub fn emitting_every_container(self) -> Self {
        Self {
            every_container: true,
            ..self
        }
    }

    /// The raw store as this run should read it — see [`RawRange`].
    pub fn raw_range(&self) -> RawRange<'a> {
        RawRange {
            cursor: self.raw_cursor,
            pin: self.raw_pin,
            stale: self.stale_render_units,
        }
    }

    /// This run rendered `render_unit_key`, and `inputs` is every raw row it
    /// asked for — found or not: a thread rendered while its author's
    /// `users` row had not arrived records `(users, U123)` anyway, so the
    /// row's arrival names the thread. See [`RenderUnitEnd::Read`] for what
    /// happens to the documents the store holds under it.
    ///
    /// Only for a render unit the run looked at; a render unit it skipped says
    /// nothing about its documents. Every emitted document carries its
    /// `render_unit_key` — that is how the driver knows which are the
    /// render unit's.
    pub fn declare_render_unit(&self, render_unit_key: &str, inputs: &[Input]) -> Result<()> {
        self.end_render_unit(render_unit_key, RenderUnitEnd::Read(inputs))
    }

    /// The renderer leaves `render_unit_key` out on purpose, so its
    /// documents go: see [`RenderUnitEnd::Excluded`].
    pub fn exclude_render_unit(&self, render_unit_key: &str) -> Result<()> {
        self.end_render_unit(render_unit_key, RenderUnitEnd::Excluded)
    }

    /// `render_unit_key`'s build failed, for reason `why`: its documents
    /// stay — see [`RenderUnitEnd::Failed`]. A render unit that holds no document
    /// yet has nothing to keep, and nothing carries `why`; report the
    /// raw rows it could not read as well.
    pub fn fail_render_unit(&self, render_unit_key: &str, why: &str) -> Result<()> {
        self.end_render_unit(render_unit_key, RenderUnitEnd::Failed(why))
    }

    /// A unit [`Self::declare_whole_tables`] declared keeps that word: it
    /// reads whole tables, so the driver's stale set names it, and a
    /// renderer that declares every stale key it has no rows for as built
    /// from nothing would otherwise keep what went.
    fn end_render_unit(&self, render_unit_key: &str, end: RenderUnitEnd<'_>) -> Result<()> {
        let from_nothing = matches!(end, RenderUnitEnd::Read(inputs) if inputs.is_empty());
        if from_nothing && self.containers.lock().unwrap().contains(render_unit_key) {
            return Ok(());
        }
        let mut cb = self.declare.cb.lock().unwrap();
        (cb)(render_unit_key, end)
    }

    /// Every render unit a render pass produced, each with the rows it read.
    pub fn declare_render_units(&self, render_units: &[RenderUnit]) -> Result<()> {
        for render_unit in render_units {
            self.declare_render_unit(&render_unit.key, &render_unit.inputs)?;
        }
        Ok(())
    }

    /// Render units this run looked at and produced nothing for: each is
    /// declared with no inputs, so its documents go if the diff says its
    /// rows left. A pass that renders some of them declares those
    /// again, after, and they stay.
    pub fn declare_empty<'k>(&self, keys: impl IntoIterator<Item = &'k str>) -> Result<()> {
        for key in keys {
            self.declare_render_unit(key, &[])?;
        }
        Ok(())
    }

    pub fn emit_doc(&self, md: RenderedDocument) -> Result<()> {
        let mut cb = self.emit.cb.lock().unwrap();
        (cb)(Emitted::Document(md))
    }

    /// A data node that is no document, under its render unit: what the
    /// unit does not emit again goes, as its documents do.
    pub fn emit_node(&self, node: RenderedNode) -> Result<()> {
        let mut cb = self.emit.cb.lock().unwrap();
        (cb)(Emitted::Node(node))
    }

    /// A source's containers, emitted under one render unit that reads
    /// `inputs`, when the driver finds it stale or the run wants every
    /// container: `nodes` is called only then. Returns whether it ran.
    pub fn emit_containers(
        &self,
        unit: &Containers<'_>,
        nodes: impl FnOnce() -> Result<Vec<DataNodeRow>>,
    ) -> Result<bool> {
        if !self.every_container && !self.raw_range().is_stale(unit.render_unit_key) {
            return Ok(false);
        }
        for node in nodes()? {
            self.emit_node(RenderedNode::new(
                node,
                unit.provider,
                unit.source_label,
                unit.render_unit_key,
                unit.render_version,
            ))?;
        }
        self.declare_whole_tables(unit)?;
        Ok(true)
    }

    /// `unit` was built from the whole of each table it reads, emitted
    /// or not; what it held and did not emit goes. It keeps that word
    /// against a later declaration of its key as built from nothing.
    pub fn declare_whole_tables(&self, unit: &Containers<'_>) -> Result<()> {
        let inputs: Vec<Input> = unit.reads.iter().map(|t| Input::whole_table(*t)).collect();
        self.declare_render_unit(unit.render_unit_key, &inputs)?;
        self.containers
            .lock()
            .unwrap()
            .insert(unit.render_unit_key.to_string());
        Ok(())
    }

    /// What this run could not do with raw entities, before it knew
    /// which documents they were for; `scope` says which tables the
    /// report is complete for. A problem that belongs to a document
    /// goes on the document's `RenderedDocument::problems` instead,
    /// where its sweep is.
    pub fn report_entity_problems(&self, scope: &ReadScope, rows: &[ProblemRow]) -> Result<()> {
        let mut cb = self.problems.cb.lock().unwrap();
        (cb)(scope, rows)
    }

    /// The common case of the above: raw payloads that would not
    /// deserialize, each dropped whole. A provider's parse collects
    /// them as [`Unparsed`] instead of `continue`ing past them, and its
    /// processor hands them here with the scope it read them under.
    pub fn report_unparsed(
        &self,
        scope: &ReadScope,
        unparsed: &[Unparsed],
        render_version: Option<u32>,
    ) -> Result<()> {
        let rows: Vec<ProblemRow> = unparsed
            .iter()
            .map(|u| {
                ProblemRow::new(
                    self.name,
                    Stage::Parse,
                    Scope::Entity(&u.entity_id()),
                    None,
                    Outcome::Dropped,
                    Problem::record(Reason::Undeserializable, &u.sample),
                    render_version,
                )
            })
            .collect();
        self.report_entity_problems(scope, &rows)
    }

    /// A document this run tried to produce and could not — the
    /// converter failed, the renderer gave up. Recorded on the
    /// document's own scope, so the run that produces it sweeps the
    /// row like any other. `sample` is the error.
    pub fn report_document_failed(
        &self,
        document_uuid: &str,
        error: &str,
        render_version: Option<u32>,
    ) -> Result<()> {
        let row = document_failed(self.name, document_uuid, error, render_version);
        self.report_entity_problems(&ReadScope::Document(document_uuid.to_string()), &[row])
    }

    /// This run pinned `raw_commit` and rendered from it. The driver
    /// records it as the cursor in the run's final transaction, and a run
    /// that rendered everything treats it as proof the walk was complete.
    /// A processor that never read a raw store — none on disk, nothing
    /// committed — says nothing, and the cursor stays where it was.
    pub fn consumed(&self, raw_commit: &str) {
        *self.consumed.lock().unwrap() = Some(raw_commit.to_string());
    }

    /// The end of most runs: declare what the pass rendered, then the
    /// commit it read, when it read one — a store with no commit yet
    /// leaves the cursor where it was.
    pub fn finish(&self, render_units: &[RenderUnit], head: Option<&str>) -> Result<()> {
        self.declare_render_units(render_units)?;
        if let Some(head) = head {
            self.consumed(head);
        }
        Ok(())
    }

    pub fn consumed_commit(&self) -> Option<String> {
        self.consumed.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A containers unit is declared by `emit_containers` with the tables it
    /// reads; a renderer that later declares it built from nothing, as one
    /// does every stale key it has no rows for, does not undo that, so the
    /// containers a listing emptied of go rather than stay with a warning.
    #[test]
    fn a_containers_unit_keeps_the_word_emit_containers_gave() {
        let progress = Progress::noop();
        let ends: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
        let mut on_doc = |_: Emitted| Ok(());
        let mut on_declare = |key: &str, end: RenderUnitEnd<'_>| {
            let empty = matches!(end, RenderUnitEnd::Read(inputs) if inputs.is_empty());
            ends.lock().unwrap().push((key.to_string(), empty));
            Ok(())
        };
        let mut on_problems = |_: &ReadScope, _: &[ProblemRow]| Ok(());
        let root = std::path::PathBuf::from("/nonexistent");
        let ctx = RenderCtx::new(
            "src",
            &root,
            "2364-01-01T00:00:00+00:00",
            &progress,
            None,
            None,
            None,
            &mut on_doc,
            &mut on_declare,
            &mut on_problems,
        );
        let unit = Containers {
            render_unit_key: "folders",
            reads: &["paths"],
            provider: Provider::Test,
            source_label: "Test",
            render_version: 1,
        };
        assert!(ctx.emit_containers(&unit, || Ok(Vec::new())).unwrap());
        ctx.declare_empty(["folders", "doc-1"]).unwrap();
        drop(ctx);
        assert_eq!(
            ends.into_inner().unwrap(),
            [("folders".to_string(), false), ("doc-1".to_string(), true)]
        );
    }
}
