//! The render framework driven without a provider, the way the runner is
//! tested without a step: a synthetic raw store, a reference renderer, and
//! random histories of mutations cut into random runs. After every run the
//! render store must equal one cold render of the raw store as it stands
//! (`docs/dev/data_architecture_parse_and_render.md` §"Incremental equals
//! cold").
//!
//! The only fake here is the provider. The store, the diff scan, the
//! driver (`render_source`) and the index (`build_grid_index`) are the
//! real ones.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use datalib_etl::doltlite_raw::{self, DiffScanSpec};
use datalib_etl::progress::Progress;
use datalib_etl_render::grid_index::{build_grid_index, open_index, RenderedDocument};
use datalib_etl_render::indexed_markdown::{blocking, IndexedMarkdownStore};
use datalib_etl_render::processor::{Input, ReadScope, RenderCtx, RenderProcessor, Unparsed};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::edges::EdgeRow;
use datalib_schema::providers::Provider;
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

use crate::render::{render_source, RenderSource};
use datalib_sql::test_sql;

const SOURCE: &str = "synth";
const NOW: &str = "2026-09-14T12:00:00+00:00";

// ── the synthetic raw store and its reference renderer ──────────────

/// Three tables, chosen for the three shapes every real render unit query has
/// to handle: the render unit entity, rows that reach a render unit through a
/// foreign key, and a table every document reads but none owns.
const RAW_DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS parents (id TEXT PRIMARY KEY, title TEXT NOT NULL, author_id TEXT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS children (id TEXT PRIMARY KEY, parent_id TEXT NOT NULL, body TEXT NOT NULL, seq INT NOT NULL)",
    "CREATE TABLE IF NOT EXISTS authors (id TEXT PRIMARY KEY, name TEXT NOT NULL)",
];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Parent {
    title: String,
    author_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    parent_id: String,
    body: String,
    seq: i64,
}

/// The raw store as the test believes it to be. The doltlite file is
/// kept equal to this by applying every mutation to both.
#[derive(Debug, Clone, Default)]
struct Model {
    parents: BTreeMap<String, Parent>,
    children: BTreeMap<String, Child>,
    authors: BTreeMap<String, String>,
}

/// Render knobs. `upper` changes every document, so a param change is
/// only right if every render unit renders again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Params {
    upper: bool,
}

impl Params {
    fn json(self) -> serde_json::Value {
        serde_json::json!({ "upper": self.upper })
    }
}

/// One document as both sides of the comparison see it: what the
/// reference renderer produces, and what a store holds of that, so not
/// the rows the store files for its problems. `content` is
/// what the `.md` file carries.
#[derive(Debug, Clone)]
struct Doc {
    content: String,
    /// `(row uuid, text)`, sorted by uuid.
    rows: Vec<(String, String)>,
    /// `(edge uuid, destination)`, sorted.
    edges: Vec<(String, String)>,
}

impl PartialEq for Doc {
    fn eq(&self, other: &Self) -> bool {
        self.rows == other.rows && self.edges == other.edges
    }
}

/// The reference renderer, shared by the model (over memory) and the
/// synthetic provider (over the pinned store). Sharing it is the point:
/// the property under test is the framework's incrementality, not this.
fn render_parent(
    id: &str,
    parent: &Parent,
    children: &[(&String, &Child)],
    authors: &BTreeMap<String, String>,
    params: Params,
) -> Doc {
    let case = |s: &str| {
        if params.upper {
            s.to_uppercase()
        } else {
            s.to_string()
        }
    };
    let author = authors
        .get(&parent.author_id)
        .cloned()
        .unwrap_or_else(|| format!("unknown:{}", parent.author_id));
    let mut rows = vec![(id.to_string(), case(&format!("{author}: {}", parent.title)))];
    let mut ordered: Vec<&(&String, &Child)> = children.iter().collect();
    ordered.sort_by_key(|(cid, c)| (c.seq, (*cid).clone()));
    let mut edges = Vec::new();
    for (cid, c) in ordered {
        rows.push(((*cid).clone(), case(&c.body)));
        if let Some(target) = c.body.strip_prefix("->") {
            edges.push((format!("{cid}->{target}"), target.to_string()));
        }
    }
    rows.sort();
    edges.sort();
    let content = rows
        .iter()
        .map(|(u, t)| format!("{u}: {t}\n"))
        .chain(edges.iter().map(|(e, d)| format!("{e} -> {d}\n")))
        .collect();
    Doc {
        content,
        rows,
        edges,
    }
}

/// One cold render of the model: what every incremental path must reach.
fn expected(model: &Model, params: Params) -> BTreeMap<String, Doc> {
    model
        .parents
        .iter()
        .map(|(id, p)| {
            let children: Vec<(&String, &Child)> = model
                .children
                .iter()
                .filter(|(_, c)| &c.parent_id == id)
                .collect();
            (
                id.clone(),
                render_parent(id, p, &children, &model.authors, params),
            )
        })
        .collect()
}

// ── the synthetic provider: the reference renderer behind the framework ──

/// What a real provider is: a scan, a load of the render units the scan
/// named, a removal for each named render unit that is gone, a document per
/// render unit, and a report of the commit it read. Plus the knobs the test
/// turns: the version and params it declares, and a point to fail at.
struct SynthRender {
    raw_db: PathBuf,
    version: AtomicU32,
    params: Mutex<Params>,
    fail_after: AtomicUsize,
    /// Raw rows this renderer will say it could not read, every run:
    /// what a real parse reports for a payload that will not
    /// deserialize. The store must carry them while they are reported
    /// and drop them the run they stop.
    unparsed: Mutex<Vec<Unparsed>>,
    /// Parents whose build fails, and how the renderer ends each one.
    broken: Mutex<BTreeMap<String, Broken>>,
    /// A parent whose render unit also reads another parent's row, as a
    /// calendar series reads the rows of its changed occurrences.
    also_reads: Mutex<BTreeMap<String, String>>,
}

/// How a renderer ends a render unit it built nothing for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Broken {
    /// Declared with no inputs, as most renderers do when a build fails.
    DeclaredEmpty,
    /// `fail_render_unit`.
    Failed,
    /// `exclude_render_unit`: left out on purpose.
    Excluded,
}

const NEVER: usize = usize::MAX;

impl SynthRender {
    fn new(raw_db: PathBuf) -> Self {
        Self {
            raw_db,
            version: AtomicU32::new(1),
            params: Mutex::new(Params { upper: false }),
            fail_after: AtomicUsize::new(NEVER),
            unparsed: Mutex::new(Vec::new()),
            broken: Mutex::new(BTreeMap::new()),
            also_reads: Mutex::new(BTreeMap::new()),
        }
    }
    fn params(&self) -> Params {
        *self.params.lock().unwrap()
    }
}

#[async_trait]
impl RenderProcessor for SynthRender {
    fn id(&self) -> &str {
        "synth/synth/render"
    }
    fn render_version(&self) -> Option<u32> {
        Some(self.version.load(Ordering::SeqCst))
    }
    fn render_params(&self) -> serde_json::Value {
        self.params().json()
    }

    async fn run(&self, ctx: &RenderCtx<'_>) -> Result<String> {
        // Pinned at what the driver diffed against, so the rows loaded are
        // the rows the stale set was computed from; HEAD only on a run the
        // driver did not pin.
        let Some(reader) =
            blocking(doltlite_raw::open_reader(&self.raw_db, ctx.raw_pin)).context("open raw")?
        else {
            return Ok("nothing committed".into());
        };
        let pool = reader.pool().clone();
        let pin = reader.pin().clone();
        // The forward projection: only what a *new* row of a primary or
        // child table maps to. A changed author reaches its parents
        // through the inputs they declared; a removed row names its
        // render unit the same way.
        let scan = blocking(doltlite_raw::scan_render_units(
            &pool,
            ctx.raw_cursor,
            &pin,
            &DiffScanSpec {
                fanout_query: None,
                render_unit_query: "
                    SELECT DISTINCT render_unit FROM (
                        SELECT to_id AS render_unit FROM dolt_diff_parents
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type IN ('added', 'modified')
                        UNION
                        SELECT to_parent_id FROM dolt_diff_children
                         WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type IN ('added', 'modified')
                    ) WHERE render_unit IS NOT NULL
                ",
            },
        ))?;
        let model = blocking(load_model(&pool))?;
        blocking(pool.close());
        let unparsed = self.unparsed.lock().unwrap().clone();
        ctx.report_unparsed(
            &ReadScope::Whole(vec!["parents"]),
            &unparsed,
            self.render_version(),
        )?;

        // What to render: everything when either side says so, else the
        // union of the driver's stale set and the forward projection.
        let render: Option<HashSet<String>> = match (ctx.stale_render_units, scan.render.as_ref()) {
            (Some(stale), Some(forward)) => Some(stale.union(forward).cloned().collect()),
            _ => None,
        };

        let params = self.params();
        let version = self.version.load(Ordering::SeqCst);
        let fail_after = self.fail_after.load(Ordering::SeqCst);
        let broken = self.broken.lock().unwrap().clone();
        let also_reads = self.also_reads.lock().unwrap().clone();
        let docs = expected(&model, params);
        let mut rendered = 0usize;
        // Every render unit this run looks at, present in the store or not: a
        // stale render unit whose parent is gone is declared with the rows it
        // asked for and emits nothing, which is how its documents go.
        let mut to_render: Vec<String> = model.parents.keys().cloned().collect();
        if let Some(r) = &render {
            to_render = r.iter().cloned().collect();
            to_render.sort();
        }
        for id in to_render {
            if rendered == fail_after {
                bail!("synthetic failure after {rendered} document(s)");
            }
            rendered += 1;
            match broken.get(&id) {
                Some(Broken::DeclaredEmpty) => {
                    ctx.declare_render_unit(&id, &[])?;
                    continue;
                }
                Some(Broken::Failed) => {
                    ctx.fail_render_unit(&id, "synthetic build failure")?;
                    continue;
                }
                Some(Broken::Excluded) => {
                    ctx.exclude_render_unit(&id)?;
                    continue;
                }
                None => {}
            }
            let mut inputs = vec![Input::new("parents", &id)];
            if let Some(other) = also_reads.get(&id) {
                inputs.push(Input::new("parents", other));
            }
            if let Some(parent) = model.parents.get(&id) {
                inputs.push(Input::new("authors", &parent.author_id));
                for (cid, c) in &model.children {
                    if c.parent_id == id {
                        inputs.push(Input::new("children", cid));
                    }
                }
            }
            ctx.declare_render_unit(&id, &inputs)?;
            let Some(doc) = docs.get(&id) else {
                continue;
            };
            ctx.emit_doc(to_rendered(&id, doc, version))?;
        }
        ctx.consumed(pin.commit());
        Ok(format!("rendered {rendered}"))
    }
}

async fn load_model(pool: &SqlitePool) -> Result<Model> {
    let mut model = Model::default();
    for r in test_sql!("SELECT id, title, author_id FROM parents")
        .query()
        .fetch_all(pool)
        .await?
    {
        model.parents.insert(
            r.try_get(0)?,
            Parent {
                title: r.try_get(1)?,
                author_id: r.try_get(2)?,
            },
        );
    }
    for r in test_sql!("SELECT id, parent_id, body, seq FROM children")
        .query()
        .fetch_all(pool)
        .await?
    {
        model.children.insert(
            r.try_get(0)?,
            Child {
                parent_id: r.try_get(1)?,
                body: r.try_get(2)?,
                seq: r.try_get(3)?,
            },
        );
    }
    for r in test_sql!("SELECT id, name FROM authors")
        .query()
        .fetch_all(pool)
        .await?
    {
        model.authors.insert(r.try_get(0)?, r.try_get(1)?);
    }
    Ok(model)
}

fn to_rendered(id: &str, doc: &Doc, version: u32) -> RenderedDocument {
    let rows = doc
        .rows
        .iter()
        .map(|(uuid, text)| {
            DatalibNode::builder()
                .uuid(uuid)
                .provider(Provider::Test)
                .kind(datalib_schema::kinds::Kind::new("Synth"))
                .source_label("Synth")
                .words(text)
                .document_uuid(Some(id.to_string()))
                // The parent's own row, named by its uuid, is the document.
                .is_document(uuid == id)
                .item_count(Some(1))
                .build()
                .expect("row")
        })
        .collect();
    let edges = doc
        .edges
        .iter()
        .map(|(edge_uuid, dst)| EdgeRow {
            kind: datalib_schema::edges::EdgeKind::Link.as_i64(),
            edge_uuid: edge_uuid.clone(),
            src_document_uuid: id.to_string(),
            src_anchor_uuid: None,
            dst_document_uuid: dst.clone(),
            dst_anchor_uuid: None,
            label: Some("mentions".into()),
        })
        .collect();
    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: id.to_string(),
        source_id: SOURCE.into(),
        render_unit_key: Some(id.to_string()),
        render_version: version,
        rows,
        sections: vec![datalib_etl_render::section::Section::says(
            Some(id),
            datalib_etl_render::blocks::markdown(&doc.content),
        )],
        front: Default::default(),
        edges,
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

// ── the raw store the test writes ───────────────────────────────────

#[derive(Debug, Clone)]
enum Mutation {
    InsertParent(String, Parent),
    Retitle(String, String),
    DeleteParent(String),
    InsertChild(String, Child),
    Rebody(String, String),
    DeleteChild(String),
    RenameAuthor(String, String),
    DeleteAuthor(String),
}

fn apply_to_model(model: &mut Model, m: &Mutation) {
    match m {
        Mutation::InsertParent(id, p) => {
            model.parents.insert(id.clone(), p.clone());
        }
        Mutation::Retitle(id, title) => {
            model.parents.get_mut(id).unwrap().title = title.clone();
        }
        Mutation::DeleteParent(id) => {
            model.parents.remove(id);
            model.children.retain(|_, c| &c.parent_id != id);
        }
        Mutation::InsertChild(id, c) => {
            model.children.insert(id.clone(), c.clone());
        }
        Mutation::Rebody(id, body) => {
            model.children.get_mut(id).unwrap().body = body.clone();
        }
        Mutation::DeleteChild(id) => {
            model.children.remove(id);
        }
        Mutation::RenameAuthor(id, name) => {
            model.authors.insert(id.clone(), name.clone());
        }
        Mutation::DeleteAuthor(id) => {
            model.authors.remove(id);
        }
    }
}

async fn apply_to_store(pool: &SqlitePool, m: &Mutation) -> Result<()> {
    match m {
        Mutation::InsertParent(id, p) => {
            test_sql!("INSERT INTO parents (id, title, author_id) VALUES (?, ?, ?)")
                .query()
                .bind(id)
                .bind(&p.title)
                .bind(&p.author_id)
                .execute(pool)
                .await?;
        }
        Mutation::Retitle(id, title) => {
            test_sql!("UPDATE parents SET title = ? WHERE id = ?")
                .query()
                .bind(title)
                .bind(id)
                .execute(pool)
                .await?;
        }
        Mutation::DeleteParent(id) => {
            test_sql!("DELETE FROM children WHERE parent_id = ?")
                .query()
                .bind(id)
                .execute(pool)
                .await?;
            test_sql!("DELETE FROM parents WHERE id = ?")
                .query()
                .bind(id)
                .execute(pool)
                .await?;
        }
        Mutation::InsertChild(id, c) => {
            test_sql!("INSERT INTO children (id, parent_id, body, seq) VALUES (?, ?, ?, ?)")
                .query()
                .bind(id)
                .bind(&c.parent_id)
                .bind(&c.body)
                .bind(c.seq)
                .execute(pool)
                .await?;
        }
        Mutation::Rebody(id, body) => {
            test_sql!("UPDATE children SET body = ? WHERE id = ?")
                .query()
                .bind(body)
                .bind(id)
                .execute(pool)
                .await?;
        }
        Mutation::DeleteChild(id) => {
            test_sql!("DELETE FROM children WHERE id = ?")
                .query()
                .bind(id)
                .execute(pool)
                .await?;
        }
        Mutation::RenameAuthor(id, name) => {
            test_sql!("INSERT OR REPLACE INTO authors (id, name) VALUES (?, ?)")
                .query()
                .bind(id)
                .bind(name)
                .execute(pool)
                .await?;
        }
        Mutation::DeleteAuthor(id) => {
            test_sql!("DELETE FROM authors WHERE id = ?")
                .query()
                .bind(id)
                .execute(pool)
                .await?;
        }
    }
    Ok(())
}

/// A small deterministic generator, so a failure prints a seed that
/// reproduces it and the test needs no dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            None
        } else {
            Some(&items[self.below(items.len())])
        }
    }
}

fn mutation(rng: &mut Rng, model: &Model, counter: &mut usize) -> Mutation {
    let parents: Vec<String> = model.parents.keys().cloned().collect();
    let children: Vec<String> = model.children.keys().cloned().collect();
    let authors: Vec<String> = model.authors.keys().cloned().collect();
    *counter += 1;
    let n = *counter;
    // Weighted towards growth so histories have something to delete.
    match rng.below(10) {
        0 | 1 => Mutation::InsertParent(
            format!("p{n}"),
            Parent {
                title: format!("title {n}"),
                author_id: format!("a{}", rng.below(3)),
            },
        ),
        2 if !parents.is_empty() => {
            Mutation::Retitle(rng.pick(&parents).unwrap().clone(), format!("title {n}"))
        }
        3 if !parents.is_empty() => Mutation::DeleteParent(rng.pick(&parents).unwrap().clone()),
        4..=6 if !parents.is_empty() => {
            let parent = rng.pick(&parents).unwrap().clone();
            let body = match rng.pick(&parents) {
                Some(target) if rng.chance(3) => format!("->{target}"),
                _ => format!("body {n}"),
            };
            Mutation::InsertChild(
                format!("c{n}"),
                Child {
                    parent_id: parent,
                    body,
                    seq: n as i64,
                },
            )
        }
        7 if !children.is_empty() => {
            Mutation::Rebody(rng.pick(&children).unwrap().clone(), format!("body {n}"))
        }
        8 if !children.is_empty() => Mutation::DeleteChild(rng.pick(&children).unwrap().clone()),
        _ => {
            let id = match rng.pick(&authors) {
                Some(a) if rng.chance(2) => a.clone(),
                _ => format!("a{}", rng.below(3)),
            };
            Mutation::RenameAuthor(id, format!("name {n}"))
        }
    }
}

// ── reading the stores back ─────────────────────────────────────────

fn docs_of(rendered: &[RenderedDocument]) -> BTreeMap<String, Doc> {
    rendered
        .iter()
        .map(|md| {
            let mut rows: Vec<(String, String)> = md
                .rows
                .iter()
                .filter(|r| r.kind != datalib_etl_render::kinds::PROBLEM.label())
                .map(|r| (r.uuid.clone(), r.preview.clone()))
                .collect();
            rows.sort();
            let mut edges: Vec<(String, String)> = md
                .edges
                .iter()
                .map(|e| (e.edge_uuid.clone(), e.dst_document_uuid.clone()))
                .collect();
            edges.sort();
            (
                md.document_uuid.clone(),
                Doc {
                    content: String::new(),
                    rows,
                    edges,
                },
            )
        })
        .collect()
}

/// Documents, each document's text as the store spells it, and each
/// document's render version.
type StoreView = (BTreeMap<String, Doc>, BTreeMap<String, String>, Vec<u32>);

/// The render store at one commit, as documents and their text.
fn render_store_at(data_root: &Path, commit: Option<&str>) -> StoreView {
    try_render_store_at(data_root, commit).expect("a readable commit")
}

/// `None` when the commit holds no table, which a reader skips.
fn try_render_store_at(data_root: &Path, commit: Option<&str>) -> Option<StoreView> {
    let root = datalib_etl::layout::render_markdown_root(data_root, SOURCE);
    let store = IndexedMarkdownStore::open_for_reading(&root, commit).expect("open for reading")?;
    let pin = store.pin().unwrap().clone();
    let rendered = store.documents(&pin).expect("documents");
    let versions = rendered.iter().map(|d| d.render_version).collect();
    let texts = store.document_texts().expect("document texts");
    store.close();
    Some((docs_of(&rendered), texts, versions))
}

async fn index_docs(pool: &SqlitePool) -> BTreeMap<String, Doc> {
    let mds = test_sql!("SELECT uuid FROM datalib_nodes WHERE source_id = ? AND is_document = 1")
        .query()
        .bind(SOURCE)
        .fetch_all(pool)
        .await
        .unwrap();
    let mut out = BTreeMap::new();
    for md in mds {
        let uuid: String = md.try_get(0).unwrap();
        let mut rows: Vec<(String, String)> = test_sql!(
            "SELECT uuid, preview FROM datalib_nodes WHERE document_uuid = ? AND kind <> 'Problem'"
        )
        .query()
        .bind(&uuid)
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.try_get(0).unwrap(), r.try_get(1).unwrap()))
        .collect();
        rows.sort();
        let mut edges: Vec<(String, String)> =
            test_sql!("SELECT edge_uuid, dst_document_uuid FROM edges WHERE src_document_uuid = ?")
                .query()
                .bind(&uuid)
                .fetch_all(pool)
                .await
                .unwrap()
                .into_iter()
                .map(|r| (r.try_get(0).unwrap(), r.try_get(1).unwrap()))
                .collect();
        edges.sort();
        out.insert(
            uuid,
            Doc {
                content: String::new(),
                rows,
                edges,
            },
        );
    }
    out
}

fn diff(want: &BTreeMap<String, Doc>, got: &BTreeMap<String, Doc>) -> String {
    let mut out = String::new();
    for (k, v) in want {
        match got.get(k) {
            None => out.push_str(&format!("missing {k}\n")),
            Some(g) if g != v => {
                out.push_str(&format!("differs {k}:\n  want {v:?}\n  got  {g:?}\n"))
            }
            _ => {}
        }
    }
    for k in got.keys() {
        if !want.contains_key(k) {
            out.push_str(&format!("extra {k}\n"));
        }
    }
    out
}

// ── the model test ──────────────────────────────────────────────────

struct World {
    data_root: PathBuf,
    raw_db: PathBuf,
    model: Model,
    counter: usize,
    index: SqlitePool,
    /// What each run saw, for the failure message.
    history: Vec<String>,
}

impl World {
    async fn new(data_root: &Path) -> World {
        let raw_dir = data_root.join(SOURCE).join("raw");
        std::fs::create_dir_all(&raw_dir).unwrap();
        let raw_db = doltlite_raw::db_path_for(&raw_dir);
        let index = open_index(&datalib_core::layout::grid_index_db(data_root))
            .await
            .unwrap();
        let pool = doltlite_raw::open(&raw_db, RAW_DDL).await.unwrap();
        assert!(
            doltlite_raw::has_dolt_extensions(&pool).await,
            "this build links doltlite"
        );
        pool.close().await;
        World {
            data_root: data_root.to_path_buf(),
            raw_db,
            model: Model::default(),
            counter: 0,
            index,
            history: Vec::new(),
        }
    }

    /// Apply these mutations to the model and the store, and commit. One
    /// writer per open, closed before the render opens its reader.
    async fn commit(&mut self, mutations: &[Mutation]) -> Option<String> {
        let pool = doltlite_raw::open(&self.raw_db, RAW_DDL).await.unwrap();
        for m in mutations {
            apply_to_store(&pool, m).await.unwrap();
            apply_to_model(&mut self.model, m);
            self.history.push(format!("  {m:?}"));
        }
        self.history.push("  -- commit".into());
        let hash = doltlite_raw::commit_run(&pool, "wave").await.unwrap();
        pool.close().await;
        hash
    }

    /// Apply a wave of mutations to the model and the store, and commit.
    /// One writer per open, closed before the render opens its reader.
    async fn commit_wave(&mut self, rng: &mut Rng, mutations: usize) -> Option<String> {
        let pool = doltlite_raw::open(&self.raw_db, RAW_DDL).await.unwrap();
        for _ in 0..mutations {
            let m = mutation(rng, &self.model, &mut self.counter);
            apply_to_store(&pool, &m).await.unwrap();
            apply_to_model(&mut self.model, &m);
            self.history.push(format!("  {m:?}"));
        }
        self.history.push("  -- commit".into());
        let hash = doltlite_raw::commit_run(&pool, "wave").await.unwrap();
        pool.close().await;
        hash
    }

    async fn render(&self, synth: &SynthRender, seal_often: bool) -> Result<()> {
        self.render_report(synth, seal_often).await.map(|_| ())
    }

    async fn render_report(
        &self,
        synth: &SynthRender,
        seal_often: bool,
    ) -> Result<crate::render::RenderReport> {
        let processors: Vec<Box<dyn RenderProcessor>> =
            vec![Box::new(SynthRender::clone_of(synth))];
        let source = RenderSource {
            name: SOURCE.into(),
            provider: datalib_schema::providers::Provider::Test,
            data_root: self.data_root.clone(),
            rendered_root: datalib_etl::layout::render_markdown_root(&self.data_root, SOURCE),
            now: NOW.into(),
            cadence: if seal_often {
                datalib_etl::checkpointer::Cadence {
                    at_most_every: std::time::Duration::ZERO,
                }
            } else {
                Default::default()
            },
            page_size: datalib_etl_render::pages::PageSize::DEFAULT,
            raw_db: Some(self.raw_db.clone()),
            progress: Progress::noop(),
        };
        tokio::task::spawn_blocking(move || render_source(&processors, source))
            .await
            .unwrap()
    }

    async fn index(&self) {
        build_grid_index(&self.index, &self.data_root, |_: &str| {}, Some(NOW))
            .await
            .unwrap();
    }
}

impl SynthRender {
    fn clone_of(other: &SynthRender) -> SynthRender {
        SynthRender {
            raw_db: other.raw_db.clone(),
            version: AtomicU32::new(other.version.load(Ordering::SeqCst)),
            params: Mutex::new(other.params()),
            fail_after: AtomicUsize::new(other.fail_after.load(Ordering::SeqCst)),
            unparsed: Mutex::new(other.unparsed.lock().unwrap().clone()),
            broken: Mutex::new(other.broken.lock().unwrap().clone()),
            also_reads: Mutex::new(other.also_reads.lock().unwrap().clone()),
        }
    }
}

fn assert_store_is(world: &World, want: &BTreeMap<String, Doc>, ctx: &str) {
    let (got, texts, _) = render_store_at(&world.data_root, None);
    let d = diff(want, &got);
    assert!(
        d.is_empty(),
        "{ctx}: render store ≠ cold render:\n{d}\nhistory:\n{}",
        world.history.join("\n")
    );
    let want_texts: BTreeMap<String, String> = want
        .iter()
        .map(|(id, d)| (id.clone(), format!("{}\n", d.content)))
        .collect();
    assert_eq!(
        texts, want_texts,
        "{ctx}: the store does not spell each document as it was rendered"
    );
}

/// Every commit the run made is one a consumer may read: each document
/// in it is either the run's answer or the previous run's, and nothing
/// unchanged between the two ever went missing. The store's birth commit
/// holds no table, so a reader skips it rather than reading it as empty.
fn assert_every_commit_is_truthful(
    world: &World,
    commits: &[(String, String)],
    before: &BTreeMap<String, Doc>,
    after: &BTreeMap<String, Doc>,
    ctx: &str,
) {
    for (c, msg) in commits {
        let Some((got, _, _)) = try_render_store_at(&world.data_root, Some(c)) else {
            assert!(
                msg.starts_with("Initialize data repository"),
                "{ctx}: commit {c} ({msg}) holds no table"
            );
            continue;
        };
        for (uuid, doc) in &got {
            let ok = before.get(uuid) == Some(doc) || after.get(uuid) == Some(doc);
            assert!(
                ok,
                "{ctx}: commit {c} holds a torn or invented document {uuid}: {doc:?}"
            );
        }
        for (uuid, doc) in before {
            if after.get(uuid) == Some(doc) {
                assert!(
                    got.contains_key(uuid),
                    "{ctx}: commit {c} lost {uuid}, which neither run changed"
                );
            }
        }
    }
}

/// `(hash, message)` of every commit in the render store, newest first.
fn log_of(world: &World) -> Vec<(String, String)> {
    let root = datalib_etl::layout::render_markdown_root(&world.data_root, SOURCE);
    if !datalib_etl_render::indexed_markdown::path_for(&root).exists() {
        return Vec::new();
    }
    let Some(store) = IndexedMarkdownStore::open_for_reading(&root, None).unwrap() else {
        return Vec::new();
    };
    let c = store.log().unwrap();
    store.close();
    c
}

fn commits_of(world: &World) -> Vec<String> {
    log_of(world).into_iter().map(|(h, _)| h).collect()
}

/// Random histories, random run boundaries, random checkpoint cadence,
/// occasional version bumps, param changes and mid-run failures; the
/// real index reading the result. Seeds are fixed so a failure names one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incremental_render_equals_cold_render_under_random_histories() {
    let mut set = tokio::task::JoinSet::new();
    for seed in 1..=12u64 {
        set.spawn(one_random_history(seed));
    }
    while let Some(done) = set.join_next().await {
        if let Err(e) = done {
            std::panic::resume_unwind(e.into_panic());
        }
    }
}

async fn one_random_history(seed: u64) {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let synth = SynthRender::new(world.raw_db.clone());
    let mut params = Params { upper: false };
    let mut before = BTreeMap::new();

    for run in 0..10 {
        let ctx = format!("seed {seed} run {run}");
        for _ in 0..(1 + rng.below(3)) {
            let mutations = 1 + rng.below(5);
            world.commit_wave(&mut rng, mutations).await;
        }
        if rng.chance(6) {
            synth.version.fetch_add(1, Ordering::SeqCst);
            world.history.push("  -- version bump".into());
        }
        if rng.chance(6) {
            params = Params {
                upper: !params.upper,
            };
            *synth.params.lock().unwrap() = params;
            world.history.push("  -- params changed".into());
        }
        world.history.push(format!("== run {run}"));
        let after = expected(&world.model, params);
        let seal_often = rng.chance(2);
        let commits_before = commits_of(&world);

        // Sometimes fail partway, then recover. The trip-wire counts
        // documents the run actually renders, so an incremental run
        // with fewer than that simply succeeds — it was then an
        // ordinary run, and is checked as one below.
        let mut succeeded = false;
        if rng.chance(4) && !after.is_empty() {
            synth
                .fail_after
                .store(rng.below(after.len()), Ordering::SeqCst);
            let res = world.render(&synth, seal_often).await;
            synth.fail_after.store(NEVER, Ordering::SeqCst);
            succeeded = res.is_ok();
            if !succeeded && !commits_of(&world).is_empty() {
                let (got, _, _) = render_store_at(&world.data_root, None);
                for (uuid, doc) in &got {
                    let ok = before.get(uuid) == Some(doc) || after.get(uuid) == Some(doc);
                    assert!(ok, "{ctx}: after a failed run, {uuid} is torn: {doc:?}");
                }
            }
        }

        if !succeeded {
            world
                .render(&synth, seal_often)
                .await
                .unwrap_or_else(|e| panic!("{ctx}: {e:#}"));
        }
        assert_store_is(&world, &after, &ctx);
        let new_commits: Vec<(String, String)> = log_of(&world)
            .into_iter()
            .filter(|(c, _)| !commits_before.contains(c))
            .collect();
        // A batch is SQL-committed only on its way into a dolt
        // commit, so nothing is ever left for the next open to
        // rescue — not even after the failed run above.
        for (c, msg) in &new_commits {
            assert!(
                !msg.starts_with("rescue:"),
                "{ctx}: commit {c} is a rescue — a batch was SQL-committed and never sealed"
            );
        }
        assert_every_commit_is_truthful(&world, &new_commits, &before, &after, &ctx);
        let (_, _, versions) = render_store_at(&world.data_root, None);
        let v = synth.version.load(Ordering::SeqCst);
        assert!(
            versions.iter().all(|x| *x == v),
            "{ctx}: documents at a version the renderer no longer declares: {versions:?}"
        );

        if rng.chance(2) {
            world.index().await;
            let got = index_docs(&world.index).await;
            let d = diff(&after, &got);
            assert!(d.is_empty(), "{ctx}: index ≠ render store:\n{d}");
        }
        before = after;
    }
    world.index().await;
    let got = index_docs(&world.index).await;
    let want = expected(&world.model, params);
    let d = diff(&want, &got);
    assert!(d.is_empty(), "seed {seed}: final index ≠ cold render:\n{d}");
    world.index.close().await;
}

/// The point of `render_inputs`: a row every document reads but none
/// owns — an author — re-renders exactly the documents that declared it,
/// not the whole source. Before, `authors` was a fan-out table and one
/// rename rendered everything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_input_re_renders_only_the_render_units_that_declared_it() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    let parent = |n: u32, author: &str| {
        Mutation::InsertParent(
            format!("p{n}"),
            Parent {
                title: format!("title {n}"),
                author_id: author.into(),
            },
        )
    };
    world
        .commit(&[
            Mutation::RenameAuthor("a0".into(), "ann".into()),
            Mutation::RenameAuthor("a1".into(), "bob".into()),
            parent(1, "a0"),
            parent(2, "a0"),
            parent(3, "a1"),
            parent(4, "a1"),
            parent(5, "a1"),
        ])
        .await;
    let first = world.render_report(&synth, false).await.unwrap();
    assert_eq!(first.docs, 5, "cold: every parent renders");

    world
        .commit(&[Mutation::RenameAuthor("a0".into(), "anne".into())])
        .await;
    let second = world.render_report(&synth, false).await.unwrap();
    assert_eq!(
        second.docs, 2,
        "ann's two parents render again; bob's three are not even looked at"
    );
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after rename",
    );

    world.commit(&[Mutation::DeleteParent("p3".into())]).await;
    let third = world.render_report(&synth, false).await.unwrap();
    assert_eq!(
        (third.docs, third.removed),
        (0, 1),
        "a deleted parent is named by its own removed row and its document goes"
    );
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after delete",
    );
    world.index.close().await;
}

/// A raw row the renderer cannot read is a problem on that entity in
/// the render store and an error in the step's report, through the
/// real driver; the run in which the row reads cleanly clears it —
/// and the row is not in a document, so it cleared through the
/// entity sweep, not the document one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_raw_row_is_a_problem_until_it_reads() {
    use datalib_etl_render::problem::Severity;
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    world
        .commit(&[Mutation::InsertParent(
            "p1".into(),
            Parent {
                title: "title".into(),
                author_id: "a0".into(),
            },
        )])
        .await;
    synth
        .unparsed
        .lock()
        .unwrap()
        .push(Unparsed::new("parents", "p9", "{\"title\": 42"));
    let first = world.render_report(&synth, false).await.unwrap();
    assert_eq!(
        first.problems.get(&Severity::Error),
        Some(&1),
        "{:?}",
        first.problems
    );
    assert_eq!(first.problems.get(&Severity::Warning), None);
    // Reported again on a second run: still one row, not two.
    let again = world.render_report(&synth, false).await.unwrap();
    assert_eq!(again.problems.get(&Severity::Error), Some(&1));
    synth.unparsed.lock().unwrap().clear();
    let fixed = world.render_report(&synth, false).await.unwrap();
    assert!(fixed.problems.is_empty(), "{:?}", fixed.problems);
    world.index.close().await;
}

/// A steady-state run writes nothing: the diff names no render unit, the
/// store's HEAD does not move, and the index reads nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_over_an_unchanged_store_moves_nothing() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let mut rng = Rng(7);
    let synth = SynthRender::new(world.raw_db.clone());
    world.commit_wave(&mut rng, 12).await;
    world.render(&synth, false).await.unwrap();
    let head = commits_of(&world);
    world.render(&synth, false).await.unwrap();
    assert_eq!(
        commits_of(&world),
        head,
        "a second run over the same commit committed something"
    );
    world.index.close().await;
}

/// A render reports its store's HEAD exactly as the store spells it, which
/// is how a seal spells its commit (`doltlite_raw`'s
/// `a_seal_and_the_head_read_after_it_name_one_commit_the_same_way`). Spelled
/// any other way, the index would run once more on every sync, for a commit
/// it had already read at the seal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_reports_its_head_as_the_store_spells_it() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    world
        .commit(&[
            Mutation::RenameAuthor("a0".into(), "ann".into()),
            Mutation::InsertParent(
                "p1".into(),
                Parent {
                    title: "title 1".into(),
                    author_id: "a0".into(),
                },
            ),
        ])
        .await;
    let report = world.render_report(&synth, true).await.unwrap();
    let store = datalib_etl_render::indexed_markdown::path_for(
        &datalib_etl::layout::render_markdown_root(&world.data_root, SOURCE),
    );
    let head = doltlite_raw::content_version_at_path(&store).await.unwrap();
    assert!(head.is_some(), "the render must have committed");
    let claimed: Vec<String> = crate::render::claims("s/render_markdown", &report)
        .into_iter()
        .map(|c| c.version)
        .collect();
    assert_eq!(claimed, head.into_iter().collect::<Vec<_>>());
}

/// Every download commits a `sync_runs` row, so a raw store's head moves
/// on every sync. A render that then rewrote its cursor moved its own
/// version too, and everything downstream (the keyword index, the grid
/// index) ran again with nothing to do: about 8 s a source per refresh.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raw_commit_with_nothing_to_render_moves_no_version() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    world
        .commit(&[Mutation::RenameAuthor("a0".into(), "ann".into()), parent(1)])
        .await;
    let first = world.render_report(&synth, false).await.unwrap().head;

    let pool = doltlite_raw::open(&world.raw_db, RAW_DDL).await.unwrap();
    doltlite_raw::start_run(
        &pool,
        &serde_json::json!({}),
        &datalib_time::IsoOffsetTimestamp::now_local(),
    )
    .await
    .unwrap();
    doltlite_raw::commit_run(&pool, "a run that fetched nothing")
        .await
        .unwrap();
    pool.close().await;

    let second = world.render_report(&synth, false).await.unwrap();
    assert_eq!(second.docs, 0);
    assert_eq!(second.head, first, "nothing was rendered, so nothing moved");
}

// ── what a render unit that built nothing does to its documents ──────────

fn parent(n: u32) -> Mutation {
    Mutation::InsertParent(
        format!("p{n}"),
        Parent {
            title: format!("title {n}"),
            author_id: "a0".into(),
        },
    )
}

/// Two parents rendered, so a later run has a document to lose.
async fn two_rendered(world: &mut World, synth: &SynthRender) {
    world
        .commit(&[
            Mutation::RenameAuthor("a0".into(), "ann".into()),
            parent(1),
            parent(2),
        ])
        .await;
    let first = world.render_report(synth, false).await.unwrap();
    assert_eq!(first.docs, 2);
}

fn held(world: &World) -> BTreeMap<String, Doc> {
    render_store_at(&world.data_root, None).0
}

/// A build that failed declares its render unit with nothing, though the
/// rows it was built from are all still upstream. That must not delete
/// the render unit's document: it stays as it was, with a warning on it,
/// until the render unit renders again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_unit_declared_with_nothing_whose_rows_did_not_leave_keeps_its_document() {
    use datalib_etl_render::problem::Severity;
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;
    let before = held(&world);

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    world
        .commit(&[Mutation::Retitle("p1".into(), "retitled".into())])
        .await;
    let narrowed = world.render_report(&synth, false).await.unwrap();
    assert_eq!(narrowed.removed, 0, "p1's rows are all still upstream");
    assert_eq!(held(&world).get("p1"), before.get("p1"), "p1 as it was");
    assert_eq!(narrowed.problems.get(&Severity::Warning), Some(&1));

    // A standing problem commits nothing.
    let head = commits_of(&world);
    world.render(&synth, false).await.unwrap();
    assert_eq!(commits_of(&world), head);

    synth.broken.lock().unwrap().clear();
    world
        .commit(&[Mutation::Retitle("p1".into(), "fixed".into())])
        .await;
    let fixed = world.render_report(&synth, false).await.unwrap();
    assert_eq!(fixed.docs, 1);
    assert!(fixed.problems.is_empty(), "{:?}", fixed.problems);
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after the fix",
    );
}

/// The other half: a render unit declared with nothing whose rows the diff
/// reports removed is gone, and so is its document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_unit_declared_with_nothing_whose_rows_left_loses_its_document() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    world.commit(&[Mutation::DeleteParent("p1".into())]).await;
    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!(report.removed, 1);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after the delete",
    );
}

/// A failed render unit's document survives a full walk — here a version
/// bump, which also must not fail the step over the older version the
/// kept document carries, nor make every later run a full walk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_render_unit_survives_a_full_walk() {
    use datalib_etl_render::problem::Severity;
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;
    let before = held(&world);

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::Failed);
    synth.version.fetch_add(1, Ordering::SeqCst);
    let walk = world.render_report(&synth, false).await.unwrap();
    assert_eq!(walk.removed, 0);
    assert_eq!(held(&world).get("p1"), before.get("p1"), "p1 as it was");
    assert_eq!(walk.problems.get(&Severity::Error), Some(&1));

    let next = world.render_report(&synth, false).await.unwrap();
    assert_eq!(next.docs, 0, "the run after the walk is not another walk");
}

/// A version bump is a full walk, and common: a render unit declared with
/// nothing on one keeps its document unless its rows left, as on a
/// narrowed run, or every silent build failure deletes at the next bump.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_unit_declared_with_nothing_keeps_its_document_through_a_full_walk() {
    use datalib_etl_render::problem::Severity;
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;
    let before = held(&world);

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    synth.version.fetch_add(1, Ordering::SeqCst);
    let walk = world.render_report(&synth, false).await.unwrap();
    assert_eq!(walk.removed, 0, "p1's rows are all still upstream");
    assert_eq!(held(&world).get("p1"), before.get("p1"), "p1 as it was");
    assert_eq!(walk.problems.get(&Severity::Warning), Some(&1));

    let next = world.render_report(&synth, false).await.unwrap();
    assert_eq!(next.docs, 0, "the run after the walk is not another walk");
}

/// On a full walk too, a render unit declared with nothing whose rows the
/// diff since the cursor reports removed is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_render_unit_declared_with_nothing_whose_rows_left_goes_on_a_full_walk() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    world.commit(&[Mutation::DeleteParent("p1".into())]).await;
    synth.version.fetch_add(1, Ordering::SeqCst);
    let walk = world.render_report(&synth, false).await.unwrap();
    assert_eq!(walk.removed, 1);
    assert!(walk.problems.is_empty(), "{:?}", walk.problems);
    assert!(!held(&world).contains_key("p1"));
}

/// Another render unit that already read every row of a render unit declared with
/// nothing is not evidence it is gone: a calendar series reads all of a
/// changed occurrence's rows, and the occurrence's failed build must
/// not delete it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_another_render_unit_already_read_are_no_evidence() {
    use datalib_etl_render::problem::Severity;
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    synth
        .also_reads
        .lock()
        .unwrap()
        .insert("p2".into(), "p1".into());
    two_rendered(&mut world, &synth).await;
    let before = held(&world);

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    world
        .commit(&[Mutation::Retitle("p1".into(), "retitled".into())])
        .await;
    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!(report.removed, 0, "p2 read p1's rows before this run too");
    assert_eq!(held(&world).get("p1"), before.get("p1"), "p1 as it was");
    assert_eq!(report.problems.get(&Severity::Warning), Some(&1));
}

/// A re-key: a render unit new this run reads every row a render unit declared
/// with nothing was built from, so those rows left it, and it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rows_a_new_render_unit_took_over_are_evidence() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    synth
        .also_reads
        .lock()
        .unwrap()
        .insert("p3".into(), "p1".into());
    world
        .commit(&[parent(3), Mutation::Retitle("p1".into(), "retitled".into())])
        .await;
    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!(report.removed, 1);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(!held(&world).contains_key("p1"));
    assert!(held(&world).contains_key("p3"));
}

/// A render unit the renderer leaves out on purpose goes, though its rows
/// are all still upstream: the renderer's word is the evidence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_excluded_render_unit_loses_its_document() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered(&mut world, &synth).await;

    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::Excluded);
    world
        .commit(&[Mutation::Retitle("p1".into(), "retitled".into())])
        .await;
    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!(report.removed, 1);
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert!(!held(&world).contains_key("p1"));
}

// ── a reset raw store ────────────────────────────────────────────────

/// Two parents, each with a child, both by one author, rendered.
async fn two_rendered_with_children(world: &mut World, synth: &SynthRender) {
    let child = |parent: &str, body: &str| Child {
        parent_id: parent.into(),
        body: body.into(),
        seq: 0,
    };
    world
        .commit(&[
            Mutation::RenameAuthor("a0".into(), "ann".into()),
            parent(1),
            parent(2),
            Mutation::InsertChild("c1".into(), child("p1", "one")),
            Mutation::InsertChild("c2".into(), child("p2", "two")),
        ])
        .await;
    let first = world.render_report(synth, false).await.unwrap();
    assert_eq!(first.docs, 2);
}

/// What the reverse lookup says from the render store's cursor to the
/// raw store's HEAD, and the tables it diffed to say it.
fn reverse_lookup_now(world: &World) -> (crate::render::ReverseLookup, BTreeSet<String>) {
    let root = datalib_etl::layout::render_markdown_root(&world.data_root, SOURCE);
    let store =
        IndexedMarkdownStore::open(&root, datalib_schema::providers::Provider::Test).unwrap();
    let cursor = store
        .cursor()
        .unwrap()
        .expect("a rendered store has a cursor");
    let mut diffed = BTreeSet::new();
    let lookup = crate::render::reverse_lookup_with(
        &store,
        Some(&world.raw_db),
        Some(&cursor.raw_commit),
        &mut |pool, table, from, to| {
            diffed.insert(table.to_string());
            blocking(doltlite_raw::changed_keys(pool, table, from, to))
        },
    )
    .unwrap();
    store.close();
    (lookup, diffed)
}

/// Every input the store says `render units` were last built from.
fn declared_inputs(world: &World, render_units: &[&str]) -> Vec<Input> {
    let root = datalib_etl::layout::render_markdown_root(&world.data_root, SOURCE);
    let store =
        IndexedMarkdownStore::open(&root, datalib_schema::providers::Provider::Test).unwrap();
    let inputs = store.inputs_of(render_units).unwrap();
    store.close();
    let mut all: Vec<Input> = inputs.into_values().flatten().collect();
    all.sort_by(|a, b| (&a.table, &a.id).cmp(&(&b.table, &b.id)));
    all
}

/// After `--reset <source>/ingest` empties the raw store, the reverse
/// lookup names every render unit stale and every declared row removed
/// without diffing a table: each held rows at the cursor and holds none
/// now, which says every row left. Diffing them cost time in proportion
/// to every row that left (24s of 86s on a real Lightroom reset).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_raw_store_is_looked_up_without_diffing_its_emptied_tables() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered_with_children(&mut world, &synth).await;
    let declared = declared_inputs(&world, &["p1", "p2"]);
    assert_eq!(declared.len(), 6, "{declared:?}");

    doltlite_raw::reset_store(&world.raw_db).await.unwrap();
    world.model = Model::default();

    let (lookup, diffed) = reverse_lookup_now(&world);
    assert_eq!(diffed, BTreeSet::new(), "no emptied table is diffed");
    let stale = lookup.stale.expect("the lookup could say");
    assert_eq!(stale, HashSet::from(["p1".into(), "p2".into()]));
    let removed = lookup.removed.expect("the lookup could say");
    for input in &declared {
        assert!(removed.contains(input), "{input:?} left with its table");
    }

    // p1's renderer declares it with nothing, so only the removal
    // evidence above can take its document; p2 declares the row it
    // looked for and found gone.
    synth
        .broken
        .lock()
        .unwrap()
        .insert("p1".into(), Broken::DeclaredEmpty);
    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!((report.docs, report.removed), (0, 2));
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_store_is(&world, &BTreeMap::new(), "after the reset");
}

/// A raw store replaced since the last render no longer holds the
/// commit the render's cursor names: the runner resets a step whose
/// program takes no `--reset` by deleting its tree, and its next run
/// writes a new file. The provider's diff cannot start from that commit
/// and reads everything; the run has to be a full render too, or nothing
/// sweeps the documents of records the new store does not have.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_raw_store_replaced_since_the_cursor_is_rendered_in_full_and_swept() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered_with_children(&mut world, &synth).await;

    let raw_dir = world.raw_db.parent().unwrap().to_path_buf();
    std::fs::remove_dir_all(&raw_dir).unwrap();
    std::fs::create_dir_all(&raw_dir).unwrap();
    world.model = Model::default();
    world
        .commit(&[Mutation::RenameAuthor("a0".into(), "ann".into()), parent(1)])
        .await;

    let report = world.render_report(&synth, false).await.unwrap();
    assert_eq!(report.removed, 1, "p2's document went with its record");
    assert_store_is(
        &world,
        &expected(&world.model, synth.params()),
        "after the raw store was replaced",
    );
}

/// One table emptied beside others that changed: the emptied one is
/// answered from what was declared, the rest are diffed as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_emptied_table_is_not_diffed_beside_tables_that_changed() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered_with_children(&mut world, &synth).await;

    world
        .commit(&[
            Mutation::DeleteChild("c1".into()),
            Mutation::DeleteChild("c2".into()),
            Mutation::Retitle("p1".into(), "retitled".into()),
        ])
        .await;
    let (lookup, diffed) = reverse_lookup_now(&world);
    assert!(!diffed.contains("children"), "{diffed:?}");
    assert!(diffed.contains("parents"), "{diffed:?}");
    assert_eq!(
        lookup.stale.expect("the lookup could say"),
        HashSet::from(["p1".into(), "p2".into()])
    );
    let removed = lookup.removed.expect("the lookup could say");
    assert!(removed.contains(&Input::new("children", "c1")));
    assert!(removed.contains(&Input::new("children", "c2")));
    assert!(!removed.contains(&Input::new("parents", "p1")));
    assert!(!removed.contains(&Input::new("authors", "a0")));

    world.render(&synth, false).await.unwrap();
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after emptying children",
    );
}

/// A render unit that only looked up a key its table never had read nothing
/// that changed when the table empties, so it is not stale and lost no
/// row. Telling it apart takes the diff, so the table gets one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_emptied_table_a_render_unit_only_missed_in_is_diffed() {
    let td = tempfile::tempdir().unwrap();
    let mut world = World::new(td.path()).await;
    let synth = SynthRender::new(world.raw_db.clone());
    two_rendered_with_children(&mut world, &synth).await;
    world
        .commit(&[Mutation::InsertParent(
            "p3".into(),
            Parent {
                title: "by nobody".into(),
                author_id: "a9".into(),
            },
        )])
        .await;
    world.render(&synth, false).await.unwrap();
    assert!(declared_inputs(&world, &["p3"]).contains(&Input::new("authors", "a9")));

    world.commit(&[Mutation::DeleteAuthor("a0".into())]).await;
    let (lookup, diffed) = reverse_lookup_now(&world);
    assert!(diffed.contains("authors"), "{diffed:?}");
    assert_eq!(
        lookup.stale.expect("the lookup could say"),
        HashSet::from(["p1".into(), "p2".into()])
    );
    let removed = lookup.removed.expect("the lookup could say");
    assert!(removed.contains(&Input::new("authors", "a0")));
    assert!(!removed.contains(&Input::new("authors", "a9")));

    world.render(&synth, false).await.unwrap();
    assert_store_is(
        &world,
        &expected(&world.model, Params { upper: false }),
        "after emptying authors",
    );
}
