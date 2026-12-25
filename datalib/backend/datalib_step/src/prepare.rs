//! The prepare verb (`--prepare`), sent each time the runner starts: bring
//! what this step wrote to this build's shape where that can be done in
//! place, fetching nothing; say when it cannot (`needs_rerun`); and refuse,
//! as failure kind `incompatible`, a store a newer build wrote
//! (`docs/dev/step_protocol.md` § Verbs). The runner runs the step's
//! command with `--prepare` appended at every start, so a store this
//! build has already opened costs a read of its `_datalib_meta` and
//! nothing else; only a store an earlier build left, or a build that
//! cannot name its commit, makes an ingest build a scratch store to
//! compare shapes with. What each function writes is its own business:
//! the runner reads only the exit status and the outcome line.

use std::fs::FileType;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::raw_layout::entities_db;
use datalib_store_meta::Meta;

use crate::events::{Emitter, OutputClaim};
use crate::function::Function;
use crate::source::StepEnv;
use crate::source_type::SourceType;
use datalib_runtime::models::PinnedModel;

pub async fn run(env: &StepEnv, data_root: &Path, emitter: &Emitter) -> Result<Vec<OutputClaim>> {
    for pin in needed_files(env, crate::source::params_from_env)? {
        emitter
            .needs_file(&pin)
            .context("print a needs_file line")?;
    }
    let tree = data_root.join(&env.step);
    if env.function == Function::Ingest {
        return prepare_raw_store(env, &tree, emitter).await;
    }
    remove_cache_tags(env, data_root, &tree)?;
    delete_leftovers(env, data_root, &tree);
    if env.function == Function::EmbeddingMap {
        return prepare_embedding_map(env, data_root, emitter);
    }
    // A derived store is a function of another; one in another shape is
    // rebuilt by running the step. Only its indexes moving, and the rungs
    // it has yet to climb, are made good here, by its owner's open.
    if env.function == Function::UnifiedGridAndSearchIndex {
        rewrite_inference_cache(env, data_root, emitter).await?;
    }
    let Some(derived) = derived_store(env, data_root, &tree) else {
        tracing::debug!(step = %env.step, "prepare: nothing of ours to bring up to date");
        return Ok(Vec::new());
    };
    let store = derived.path.clone();
    let standing = bring_to_shape(env, emitter, &derived).await?;
    if matches!(standing, Standing::IndexesOnly | Standing::Climbs) {
        reopen(env, &tree, &store).await?;
    }
    // Only some of the grid index's parts moved: they are emptied now, so
    // the parts that did not stay readable while the rerun fills them.
    if env.function == Function::UnifiedGridAndSearchIndex && standing == Standing::Other {
        emitter
            .progress()
            .set_message("emptying the parts of the search index this build changed");
        if datalib_etl_render::grid_index::empty_moved_parts(&store).await? {
            tracing::info!(step = %env.step, "prepare: emptied the index's moved parts; the rest stays readable");
        }
    }
    let readable = matches!(
        standing,
        Standing::Current | Standing::IndexesOnly | Standing::Climbs
    );
    if env.function == Function::RenderMarkdown
        && readable
        && !emitter.reported_needs_rerun()
        && another_version_rendered(env, &tree, crate::source::params_from_env()?).await?
    {
        tracing::info!(
            step = %env.step,
            "prepare: another version of the renderer made these documents; it needs a rerun"
        );
        emitter.needs_rerun();
    }
    if env.function == Function::UnifiedGridAndSearchIndex
        && readable
        && drawn_by_another_version(env, data_root).await?
    {
        tracing::info!(
            step = %env.step,
            "prepare: a source was drawn into the search index by another version; it needs a rerun"
        );
        emitter.needs_rerun();
    } else if env.function == Function::UnifiedGridAndSearchIndex && readable {
        let sources = crate::index_steps::groups_from_inputs(&env.inputs);
        let moved = datalib_etl_render::grid_index::sources_read_in_another_shape(
            &store, data_root, &sources,
        )
        .await?;
        if !moved.is_empty() {
            tracing::info!(
                step = %env.step,
                sources = %moved.join(", "),
                "prepare: the index read these render stores in a shape this build does not \
                 read; it needs a rerun"
            );
            emitter.needs_rerun();
        }
    }
    Ok(Vec::new())
}

/// The pinned files this step's runs read, which `--prepare` names for
/// the runner to put in place before each run: a step never downloads
/// them itself. `params` is read only by a render that may need one.
fn needed_files(
    env: &StepEnv,
    params: impl FnOnce() -> Result<serde_json::Value>,
) -> Result<Vec<PinnedModel<'static>>> {
    Ok(match env.function {
        Function::Embed => datalib_runtime::models::EMBED_MODELS.to_vec(),
        Function::EmbedImages => crate::embed_images::IMAGE_MODELS.to_vec(),
        Function::RenderMarkdown => {
            let (source_type, params) = if env.is_diff_group() {
                let (_, params) = crate::render_diff::split_params(params()?)?;
                (env.diff_source_type()?, params)
            } else {
                (env.source_type()?, params()?)
            };
            if SourceType::parse(source_type) != Some(SourceType::Perseus) {
                return Ok(Vec::new());
            }
            let config: datalib_etl_perseus_config::PerseusRenderConfig =
                serde_json::from_value(params)
                    .context("parse the params as a perseus render config")?;
            datalib_etl_perseus_render::render::align::needed_files(&config).to_vec()
        }
        _ => Vec::new(),
    })
}

/// Earlier builds marked each render tree and the index tree with a
/// `CACHEDIR.TAG`, which backup tools skip. A library put back without
/// them stays without them: the loop's store, `system/supervisor.sqlite`,
/// says their steps are up to date (`docs/user/backing_up.md`).
fn remove_cache_tags(env: &StepEnv, data_root: &Path, tree: &Path) -> Result<()> {
    let index = datalib_core::layout::unified_grid_and_search_index_dir(data_root);
    let trees: &[&Path] = match env.function {
        Function::UnifiedGridAndSearchIndex | Function::EmbeddingMap => &[tree, &index],
        _ => &[tree],
    };
    for dir in trees {
        datalib_core::layout::unmark_cache(dir)
            .with_context(|| format!("remove the cache tag in {}", dir.display()))?;
    }
    Ok(())
}

/// What earlier builds wrote into a step's tree and nothing reads now,
/// each named by its place in one of their layouts; anything else stays.
#[derive(Debug, Default)]
struct Leftovers {
    files: Vec<PathBuf>,
    /// Deleted with everything in them.
    folders: Vec<PathBuf>,
    /// Deleted when nothing is left in them, in this order.
    emptied: Vec<PathBuf>,
}

/// The grid index's files before it was plain SQLite in `db.sqlite`: the
/// doltlite store it was, with its locks, and the search terms file it
/// now holds. Relative to the index step's tree.
const RETIRED_GRID_FILES: &[&str] = &[
    "db.doltlite_db",
    "db.doltlite_db.lock",
    ".db.doltlite_db-lock",
    "search_terms.sqlite",
    "search_terms.sqlite-wal",
    "search_terms.sqlite-shm",
];
/// The search index's own file, before its tables moved into the grid
/// index's; relative to the index's `search_index/`.
const RETIRED_SEARCH_FILES: &[&str] = &["index.sqlite", "index.sqlite-wal", "index.sqlite-shm"];
/// The retired `qmd_aggregator` step's tree, under the index's group.
const RETIRED_QMD_DIR: &str = "qmd_aggregator";

/// Deletes the [`Leftovers`] of this step's function. A library already
/// clean costs a listing of the tree. Says how many entries went and how
/// many bytes they held.
fn delete_leftovers(env: &StepEnv, data_root: &Path, tree: &Path) -> (usize, u64) {
    let found = match env.function {
        Function::RenderMarkdown => render_leftovers(tree),
        Function::UnifiedGridAndSearchIndex => index_leftovers(data_root),
        _ => return (0, 0),
    };
    let (entries, bytes) = delete(&found);
    if entries > 0 {
        tracing::info!(
            step = %env.step,
            entries,
            bytes,
            "prepare: deleted files earlier builds left, which nothing reads"
        );
    }
    (entries, bytes)
}

/// A render tree before the render store was a document's one copy: a
/// `.md` per document in a folder named for the last two hex digits of
/// its id, the same under `unindexed/` (and in `unindexed/` itself), a
/// `blobs/` folder beside them, and `blobs/` and `plots/` at the top.
fn render_leftovers(tree: &Path) -> Leftovers {
    let mut found = Leftovers::default();
    for (name, kind, path) in entries(tree) {
        if !kind.is_dir() {
            continue;
        }
        match name.as_str() {
            "blobs" | "plots" => found.folders.push(path),
            datalib_core::layout::UNINDEXED_DIR => page_folder(path, true, &mut found),
            shard if is_shard(shard) => page_folder(path, false, &mut found),
            _ => {}
        }
    }
    found
}

fn page_folder(dir: PathBuf, holds_shards: bool, found: &mut Leftovers) {
    for (name, kind, path) in entries(&dir) {
        if kind.is_file() && name.ends_with(".md") {
            found.files.push(path);
        } else if kind.is_dir() && name == "blobs" {
            found.folders.push(path);
        } else if kind.is_dir() && holds_shards && is_shard(&name) {
            page_folder(path, false, found);
        }
    }
    found.emptied.push(dir);
}

fn is_shard(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The index's group before the grid index was plain SQLite and the
/// search index lived in its file.
fn index_leftovers(data_root: &Path) -> Leftovers {
    use datalib_core::layout::{
        index_step_dir, unified_grid_and_search_index_dir, SEARCH_INDEX_DIR,
    };
    let group = unified_grid_and_search_index_dir(data_root);
    let step = index_step_dir(data_root);
    let search = group.join(SEARCH_INDEX_DIR);
    let is = |path: &Path, want: fn(&FileType) -> bool| {
        std::fs::symlink_metadata(path).is_ok_and(|m| want(&m.file_type()))
    };
    let files = RETIRED_GRID_FILES
        .iter()
        .map(|name| step.join(name))
        .chain(RETIRED_SEARCH_FILES.iter().map(|name| search.join(name)))
        .filter(|path| is(path, FileType::is_file))
        .collect();
    let qmd = group.join(RETIRED_QMD_DIR);
    let folders = if is(&qmd, FileType::is_dir) {
        vec![qmd]
    } else {
        Vec::new()
    };
    Leftovers {
        files,
        folders,
        emptied: Vec::new(),
    }
}

/// `dir`'s entries, symlinks as themselves. None where it is missing.
fn entries(dir: &Path) -> Vec<(String, FileType, PathBuf)> {
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::warn!(path = %dir.display(), error = %e, "prepare: could not list a folder");
            return Vec::new();
        }
    };
    listing
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            Some((name, entry.file_type().ok()?, entry.path()))
        })
        .collect()
}

/// How many entries `path` is, itself included, and the bytes of the
/// files in it, following no symlink.
fn measure(path: &Path) -> (usize, u64) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return (0, 0);
    };
    if !meta.is_dir() {
        return (1, if meta.is_file() { meta.len() } else { 0 });
    }
    entries(path)
        .iter()
        .map(|(_, _, child)| measure(child))
        .fold((1, 0), |(n, b), (cn, cb)| (n + cn, b + cb))
}

fn delete(found: &Leftovers) -> (usize, u64) {
    let (mut entries, mut bytes) = (0, 0);
    let mut gone = |path: &Path, done: std::io::Result<()>, size: (usize, u64)| match done {
        Ok(()) => {
            entries += size.0;
            bytes += size.1;
        }
        Err(e) => tracing::warn!(
            path = %path.display(),
            error = %e,
            "prepare: could not delete a file an earlier build left"
        ),
    };
    for path in &found.files {
        let size = measure(path);
        gone(path, std::fs::remove_file(path), size);
    }
    for path in &found.folders {
        let size = measure(path);
        gone(path, std::fs::remove_dir_all(path), size);
    }
    for path in &found.emptied {
        // A folder still holding something not on the list stays.
        if std::fs::remove_dir(path).is_ok() {
            entries += 1;
        }
    }
    (entries, bytes)
}

/// What of the inference cache's shape prepare moves itself, keeping
/// every vector: its vectors, from the table where builds before the
/// vectors file kept them into that file, and its page size; no reader
/// reads around either. Every source's `embed` writes the cache, but there
/// is one `unified_grid_and_search_index` step, so its `--prepare` run
/// rewrites it.
async fn rewrite_inference_cache(env: &StepEnv, data_root: &Path, emitter: &Emitter) -> Result<()> {
    use datalib_search_index::cache;
    let path = datalib_core::layout::inference_cache_db(data_root);
    if !path.exists() || !cache::needs_rewrite(&path).await? {
        return Ok(());
    }
    meta_of(&path).await?;
    const REWRITING: &str = "rewriting the stored embeddings so search loads them faster";
    tracing::info!(step = %env.step, "prepare: {REWRITING}");
    emitter.progress().set_message(REWRITING);
    cache::rewrite(&path).await
}

/// The map is one JSON file, every byte of it a layout of the search
/// index's vectors. One this build cannot read is deleted, and the step's
/// rerun lays the map out afresh.
fn prepare_embedding_map(
    env: &StepEnv,
    data_root: &Path,
    emitter: &Emitter,
) -> Result<Vec<OutputClaim>> {
    use datalib_unified_grid_and_search_index::embedding_map as map_file;
    if let Err(e) = map_file::read(data_root) {
        tracing::info!(
            step = %env.step,
            error = format!("{e:#}"),
            "prepare: this build does not read the embedding map; it is laid out afresh"
        );
        map_file::remove(data_root)?;
        emitter.needs_rerun();
    }
    Ok(Vec::new())
}

/// The store a derived step writes, and the shape this build writes it in.
struct Derived {
    path: PathBuf,
    want: datalib_store_meta::Shape,
    /// The shape this build records at each rung of the store's ladder,
    /// for a store that keeps one.
    at_rung: Option<fn(u32) -> datalib_store_meta::Shape>,
    /// A store that climbs from below this rung is run once more.
    rerun_below: u32,
}

fn derived_store(env: &StepEnv, data_root: &Path, tree: &Path) -> Option<Derived> {
    use datalib_etl::doltlite_raw::StoreKind;
    use datalib_etl_render::{grid_index, indexed_markdown};
    use datalib_etl_time_series::store as time_series;
    let time_series = |kind| {
        (
            crate::published::time_series_store(env, data_root),
            time_series::shape(kind),
        )
    };
    if env.function == Function::RenderMarkdown {
        return Some(Derived {
            path: indexed_markdown::path_for(tree),
            want: indexed_markdown::shape(),
            at_rung: Some(indexed_markdown::shape_at),
            rerun_below: indexed_markdown::RERUN_BELOW,
        });
    }
    let (path, want) = match env.function {
        Function::UnifiedGridAndSearchIndex => (
            datalib_core::layout::grid_index_db(data_root),
            grid_index::shape(),
        ),
        Function::RenderTimeSeries => time_series(StoreKind::TimeSeries),
        Function::TimeSeriesIndex => time_series(StoreKind::TimeSeriesIndex),
        Function::RenderOccurrences => (
            datalib_etl::layout::render_occurrences_db(data_root, &env.group),
            datalib_etl_calendar_render::occurrences::store::shape(),
        ),
        Function::RenderMarkdown
        | Function::Ingest
        | Function::Embed
        | Function::EmbedImages
        | Function::EmbeddingMap => return None,
    };
    Some(Derived {
        path,
        want,
        at_rung: None,
        rerun_below: 0,
    })
}

/// Open `store` as its owner and close it: the open makes whatever of
/// this build's shape it lacks.
async fn reopen(env: &StepEnv, tree: &Path, store: &Path) -> Result<()> {
    use datalib_etl::doltlite_raw::StoreKind;
    let function = env.function;
    match function {
        Function::RenderMarkdown => {
            let tree = tree.to_path_buf();
            let provider = env.provider()?;
            tokio::task::spawn_blocking(move || {
                datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(&tree, provider)
                    .map(|s| s.close())
            })
            .await
            .context("render store open panicked")?
        }
        Function::UnifiedGridAndSearchIndex => {
            let pool = datalib_etl_render::grid_index::open_index(store).await?;
            datalib_etl_render::grid_index::close_index(pool).await
        }
        Function::RenderTimeSeries | Function::TimeSeriesIndex => {
            let kind = if function == Function::TimeSeriesIndex {
                StoreKind::TimeSeriesIndex
            } else {
                StoreKind::TimeSeries
            };
            datalib_etl_time_series::store::open(store, kind)
                .await?
                .close()
                .await;
            Ok(())
        }
        Function::RenderOccurrences => {
            datalib_etl_calendar_render::occurrences::store::open(store)
                .await?
                .close()
                .await;
            Ok(())
        }
        Function::Ingest | Function::Embed | Function::EmbedImages | Function::EmbeddingMap => {
            Ok(())
        }
    }
}

/// Whether another version of this render made what the store holds
/// ([`crate::render::another_version_rendered`]).
async fn another_version_rendered(
    env: &StepEnv,
    tree: &Path,
    params: serde_json::Value,
) -> Result<bool> {
    let (source_type, params) = if env.is_diff_group() {
        let (_, params) = crate::render_diff::split_params(params)?;
        (env.diff_source_type()?, params)
    } else {
        (env.source_type()?, params)
    };
    let tree = tree.to_path_buf();
    // Only what the processors declare is read, never the raw store.
    let planned = crate::dispatch::plan(
        source_type,
        crate::planned_source::Phase::Render,
        &env.group,
        tree.clone(),
        params,
    )?;
    let crate::planned_source::Processors::Render(renders) = planned.processors else {
        return Ok(false);
    };
    tokio::task::spawn_blocking(move || crate::render::another_version_rendered(&tree, &renders))
        .await
        .context("reading the render store's versions panicked")?
}

/// Whether a source the step reads was drawn into the search index by
/// another version of the index text: a build that draws or chunks
/// otherwise reports `needs_rerun` so the keyword pass runs again, though
/// the renders it reads did not move.
async fn drawn_by_another_version(env: &StepEnv, data_root: &Path) -> Result<bool> {
    let index = datalib_core::layout::grid_index_db(data_root);
    let cache = datalib_core::layout::inference_cache_db(data_root);
    let reader = match datalib_search_index::Reader::open(&index, &cache).await {
        Ok(Some(reader)) => reader,
        Ok(None) => return Ok(false),
        // A cache in another shape: its writer, this step, empties it.
        Err(e) if datalib_store_meta::other_shape(&e).is_some() => return Ok(true),
        Err(e) => return Err(e),
    };
    let mut drawn = Ok(false);
    for source in crate::index_steps::groups_from_inputs(&env.inputs) {
        drawn = reader.drawn_by_another_version(&source).await;
        if !matches!(drawn, Ok(false)) {
            break;
        }
    }
    reader.close().await;
    drawn
}

/// What `store`'s `_datalib_meta` says, or a refusal when a newer line of
/// datalib wrote it: opening it would drop what that build knew.
async fn meta_of(store: &Path) -> Result<Option<Meta>> {
    let meta = datalib_store_meta::guard::read_at(store)
        .await
        .with_context(|| format!("read {}'s _datalib_meta", store.display()))?;
    datalib_store_meta::refuse_if_newer(store, meta.as_ref())?;
    Ok(meta)
}

/// Where an older build kept a source's blob store, which opening the raw
/// store converts (`datalib_etl::blob_cas`, whose name for it is private).
const DOLTLITE_BLOB_STORE: &str = "blobs.doltlite_db";

async fn prepare_raw_store(
    env: &StepEnv,
    tree: &Path,
    emitter: &Emitter,
) -> Result<Vec<OutputClaim>> {
    let db = entities_db(tree);
    // A source that has never downloaded is created at this build's shape
    // by its first download; opening it here would only make it empty.
    if !db.exists() {
        tracing::debug!(step = %env.step, "prepare: no raw store yet");
        return Ok(Vec::new());
    }
    let source_type = env.source_type()?;
    let meta = meta_of(&db).await?;
    // The raw store's meta says nothing of the blob store beside it, which
    // an older build left in doltlite's format or in another shape, and
    // the open converts or climbs.
    let blobs_behind = tree.join(DOLTLITE_BLOB_STORE).exists()
        || !datalib_etl::blob_cas::in_this_shape(&datalib_etl::blob_cas::cas_path_for(&db)).await?;
    if let (Some(meta), false) = (&meta, blobs_behind) {
        if opened_by_this_build(meta) {
            tracing::debug!(step = %env.step, "prepare: this build has opened the raw store");
            return Ok(Vec::new());
        }
        // A store an older release wrote in this shape is still opened
        // once: a provider's open may also fill in what that release left
        // out (contacts' photos).
        if meta.shape() == raw_shape(source_type).await?
            && meta.datalib_version == datalib_runtime::build_id::DATALIB_VERSION
        {
            tracing::debug!(step = %env.step, "prepare: the raw store is in this build's shape");
            return Ok(Vec::new());
        }
    }
    // This step's name says download; its log has to say otherwise from
    // the start, or a long migration reads as one.
    const UPDATING: &str = "updating the raw store for this build; nothing is downloaded";
    tracing::info!(step = %env.step, "prepare: {UPDATING}");
    emitter.progress().set_message(UPDATING);
    bring_raw_store_up_to_date(source_type, &env.group, tree)
        .await
        .with_context(|| format!("prepare {}", env.step))?;
    tracing::info!(step = %env.step, "prepare: the raw store is in this build's shape");
    Ok(crate::ingest::raw_store_version(tree)
        .await?
        .map(|version| OutputClaim {
            path: env.step.clone(),
            version,
            rows: None,
        })
        .into_iter()
        .collect())
}

/// Whether this very build has opened the store: the owner rewrites the
/// build's version and commit into `_datalib_meta` on every open, after
/// its migrations, so a store that names both is in this build's shape.
/// A build that cannot name its commit cannot tell, and compares shapes.
pub(crate) fn opened_by_this_build(stored: &Meta) -> bool {
    let commit = datalib_runtime::build_id::git_hash();
    commit.is_some()
        && stored.git_hash == commit
        && stored.datalib_version == datalib_runtime::build_id::DATALIB_VERSION
}

/// The shape a raw store of `source_type` is in at this build: read off a
/// new one made in a scratch directory, since only the provider's open
/// knows its DDL and its ladders. Made once per process and type. What a
/// render requires of the raw store it reads (`require_raw_shape`).
pub(crate) async fn raw_shape(source_type: &str) -> Result<datalib_store_meta::Shape> {
    static MADE: std::sync::Mutex<std::collections::BTreeMap<String, datalib_store_meta::Shape>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    if let Some(shape) = MADE.lock().expect("unpoisoned").get(source_type) {
        return Ok(shape.clone());
    }
    let scratch = tempfile::tempdir().context("a scratch directory for this build's shape")?;
    let raw = scratch.path().join("ingest");
    crate::dispatch::migrate(source_type, &raw).await?;
    let shape = datalib_store_meta::guard::read_at(&entities_db(&raw))
        .await?
        .with_context(|| format!("a new {source_type} store records no _datalib_meta"))?
        .shape();
    MADE.lock()
        .expect("unpoisoned")
        .insert(source_type.to_string(), shape.clone());
    Ok(shape)
}

/// The raw store a render reads is in this build's shape, or the render
/// is refused before any provider reads it, naming the download step that
/// brings it there: the launch's prepare pass migrates every raw store, so
/// a refusal here is one that pass could not migrate. A store this very
/// build opened is in its shape by construction; any other is compared
/// with a new store made in scratch. No store yet is nothing to read.
pub(crate) async fn require_raw_shape(raw_db: &Path, source_type: &str) -> Result<()> {
    if !raw_db.exists() {
        return Ok(());
    }
    let meta = datalib_store_meta::guard::read_at(raw_db)
        .await
        .with_context(|| format!("read {}'s _datalib_meta", raw_db.display()))?;
    if meta.as_ref().is_some_and(opened_by_this_build) {
        return Ok(());
    }
    let want = raw_shape(source_type).await?;
    let step = datalib_store_meta::step_of(raw_db);
    datalib_store_meta::require(raw_db, step.as_deref(), meta.as_ref(), &want)
}

/// The raw tree a diff group reads, and the two commits it reads there.
/// Both pinned commits hold this build's shape: the source's own tree, at
/// the commits the config names. Otherwise a copy of the tree, made in a
/// temporary directory that lives as long as this value, holding each
/// pinned commit brought to this build's shape the way the prepare pass
/// brings a head, since that pass never touches the commits before it.
pub(crate) struct PinnedRaw {
    pub tree: PathBuf,
    pub from: String,
    pub to: String,
    _copy: Option<tempfile::TempDir>,
}

pub(crate) async fn pinned_raw(
    tree: &Path,
    source_type: &str,
    from: &str,
    to: &str,
    scratch_in: &Path,
) -> Result<PinnedRaw> {
    let want = raw_shape(source_type).await?;
    let db = entities_db(tree);
    if shape_at(&db, from).await? == Some(want.clone()) && shape_at(&db, to).await? == Some(want) {
        return Ok(PinnedRaw {
            tree: tree.to_path_buf(),
            from: from.to_string(),
            to: to.to_string(),
            _copy: None,
        });
    }
    std::fs::create_dir_all(scratch_in)
        .with_context(|| format!("make {}", scratch_in.display()))?;
    let copy = tempfile::Builder::new()
        .prefix(".pinned-")
        .tempdir_in(scratch_in)
        .context("a scratch directory for the pinned commits")?;
    // The copy's last two folders are the tree's own, `<group>/<function>`:
    // a blob store names its step by them, and a render links each blob
    // under that step, so a link drawn from the copy names the source's
    // tree, which holds the same bytes.
    let step = tree
        .parent()
        .and_then(Path::file_name)
        .zip(tree.file_name())
        .with_context(|| format!("{} is not `<group>/<function>`", tree.display()))?;
    let scratch = copy.path().join(step.0).join(step.1);
    copy_tree(tree, &scratch)?;
    let mut migrated = Vec::new();
    for commit in [from, to] {
        datalib_etl::doltlite_raw::rewind_copy_to(&entities_db(&scratch), commit).await?;
        crate::dispatch::migrate(source_type, &scratch)
            .await
            .with_context(|| format!("bring commit {commit} to this build's shape"))?;
        let head = datalib_etl::doltlite_raw::head_commit_at_path(&entities_db(&scratch))
            .await?
            .with_context(|| format!("the copy at {commit} has no commit"))?;
        migrated.push(head);
    }
    let [from, to] = <[String; 2]>::try_from(migrated).expect("two commits");
    Ok(PinnedRaw {
        tree: scratch,
        from,
        to,
        _copy: Some(copy),
    })
}

async fn shape_at(db: &Path, commit: &str) -> Result<Option<datalib_store_meta::Shape>> {
    let reader = datalib_etl::doltlite_raw::open_reader(db, Some(commit))
        .await?
        .with_context(|| format!("{} holds no table at {commit}", db.display()))?;
    let meta = datalib_store_meta::read(reader.pool()).await;
    reader.close().await;
    Ok(meta?.map(|m| m.shape()))
}

fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("make {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("list {}", from.display()))? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copy {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// The source's own migration, then its older problems named, then the
/// keys of what it holds.
async fn bring_raw_store_up_to_date(source_type: &str, group: &str, tree: &Path) -> Result<()> {
    crate::dispatch::migrate(source_type, tree).await?;
    adopt_sourceless_problems(group, tree).await?;
    fill_keys(tree).await
}

/// Fills the blob store's `refs` from every edge of the raw store that
/// holds its bytes, a page at a time, so a document naming one of what an
/// older build stored finds it, and a seal whose keys did not land is
/// made whole. A source with no blob store has no keys.
async fn fill_keys(tree: &Path) -> Result<()> {
    let cas_path = datalib_etl::blob_cas::cas_path_for(&entities_db(tree));
    if !cas_path.is_file() {
        return Ok(());
    }
    let raw = datalib_etl::doltlite_raw::open_bare(&entities_db(tree)).await?;
    let cas = match datalib_etl::blob_cas::BlobCas::open(&cas_path).await {
        Ok(cas) => cas,
        Err(e) => {
            raw.close().await;
            return Err(e);
        }
    };
    let filled = async {
        let edges = datalib_etl::blob_cas::edges_of(&raw).await?;
        datalib_etl::blob_cas::sync_refs(
            &raw,
            cas.pool(),
            &edges,
            datalib_etl::blob_cas::Since::Everything,
        )
        .await
    }
    .await;
    cas.close().await;
    raw.close().await;
    let n = filled.with_context(|| format!("fill the keys of {}", cas_path.display()))?;
    tracing::debug!(keys = n, "prepare: filled the blob store's keys");
    Ok(())
}

/// Name the source on the problems an older build wrote naming none, so
/// they count on the source's row from launch rather than from its next
/// sync. Committed only when there was one to name.
async fn adopt_sourceless_problems(group: &str, tree: &Path) -> Result<()> {
    // Bare: only the provider's own open knows its DDL and ladder, and
    // one without them reads a store its ladder's migrations have run on
    // as newer.
    let pool = datalib_etl::doltlite_raw::open_bare(&entities_db(tree)).await?;
    let adopted = async {
        let n = datalib_etl::doltlite_raw::adopt_sourceless_problems(&pool, group).await?;
        if n > 0 {
            datalib_etl::doltlite_raw::commit_run(
                &pool,
                &format!("prepare {group}: name the source on {n} problems"),
            )
            .await?;
        }
        anyhow::Ok(n)
    }
    .await;
    pool.close().await;
    let n = adopted.with_context(|| format!("name {group}'s source on its problems"))?;
    if n > 0 {
        tracing::info!(
            group,
            problems = n,
            "prepare: named the source on older problems"
        );
    }
    Ok(())
}

/// Where a derived store stands against the shape this build writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// Not written yet: in no shape at all.
    Absent,
    Current,
    /// Its tables are this build's and its indexes are not: its owner's
    /// open makes them, which costs creating them rather than a rebuild.
    IndexesOnly,
    /// It records the shape this build writes at a lower rung of the
    /// store's own ladder or of the shared one: its owner's open climbs the
    /// rest, in place.
    Climbs,
    /// Its tables are another shape, or it records none: its step
    /// rebuilds it.
    Other,
}

fn standing(
    have: Option<&datalib_store_meta::Shape>,
    want: &datalib_store_meta::Shape,
    at_rung: Option<fn(u32) -> datalib_store_meta::Shape>,
) -> Standing {
    match have {
        Some(have) if have == want => Standing::Current,
        Some(have) if have.differs_only_in_indexes(want) => Standing::IndexesOnly,
        Some(have) if climbs_to(have, want, at_rung) => Standing::Climbs,
        _ => Standing::Other,
    }
}

/// Whether the rungs above `have` lead to `want`: the open climbs both
/// ladders from any store whose tables are what they start from.
fn climbs_to(
    have: &datalib_store_meta::Shape,
    want: &datalib_store_meta::Shape,
    at_rung: Option<fn(u32) -> datalib_store_meta::Shape>,
) -> bool {
    let (from, to) = (have.versions, want.versions);
    let tables = if from.schema == to.schema {
        Some(want.tables.clone())
    } else {
        at_rung.map(|at| at(from.schema).tables)
    };
    from.schema <= to.schema && from.shared <= to.shared && tables.as_ref() == Some(&have.tables)
}

/// How `store` stands against `want`, reporting `needs_rerun` when only
/// its step can bring it there. The caller opens it when only its indexes
/// moved.
async fn bring_to_shape(env: &StepEnv, emitter: &Emitter, derived: &Derived) -> Result<Standing> {
    let store = &derived.path;
    if !store.exists() {
        tracing::debug!(step = %env.step, "prepare: no store yet");
        return Ok(Standing::Absent);
    }
    let meta = meta_of(store).await?;
    let have = meta.map(|m| m.shape());
    let climbs_from = have.as_ref().map(|have| have.versions.schema);
    let standing = standing(have.as_ref(), &derived.want, derived.at_rung);
    match standing {
        Standing::Other => {
            tracing::info!(step = %env.step, "prepare: the store is in another shape; it needs a rerun");
            emitter.needs_rerun();
        }
        Standing::IndexesOnly => {
            tracing::info!(step = %env.step, "prepare: making the store's new indexes")
        }
        Standing::Climbs => {
            emitter
                .progress()
                .set_message("updating the store for this build; nothing is rendered again");
            tracing::info!(step = %env.step, "prepare: bringing the store up to date in place");
            if climbs_from.is_some_and(|rung| rung < derived.rerun_below) {
                tracing::info!(step = %env.step, "prepare: the store lacks what its step's next run writes; it needs a rerun");
                emitter.needs_rerun();
            }
        }
        Standing::Current | Standing::Absent => {
            tracing::debug!(step = %env.step, "prepare: the store is in this build's shape")
        }
    }
    Ok(standing)
}

/// The raw-store shape of every source type, by release: what a store a
/// past build left looks like, so a test can build one and migrate it.
/// `raw_shapes/current.json` is this tree's; a release copies it to
/// `raw_shapes/<version>.json` (`raw_shapes/README.md`).
#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use datalib_store_meta::{StoreKind, Versions};
    use serde::{Deserialize, Serialize};
    use strum::VariantArray;

    use super::*;

    use datalib_sql::{test_sql, test_sql_id, Sql};
    const SHAPES_DIR: &str = "datalib/backend/datalib_step/raw_shapes";

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct Shape {
        schema_hash: String,
        schema_version: u32,
        shared_schema_version: u32,
        /// Every table and index the store declares, as `sqlite_master`
        /// holds it, by name.
        sql: Vec<String>,
    }

    type Shapes = BTreeMap<String, Shape>;

    async fn plain_pool(path: &Path) -> sqlx::SqlitePool {
        sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .unwrap()
    }

    async fn shape_of(db: &Path) -> Shape {
        let meta = datalib_store_meta::guard::read_at(db)
            .await
            .unwrap()
            .expect("a migrated store has _datalib_meta");
        let reader = datalib_etl::doltlite_raw::open_reader(db, None)
            .await
            .unwrap()
            .expect("a migrated store has a commit");
        let sql: Vec<String> = test_sql!(
            "SELECT sql FROM sqlite_master WHERE sql IS NOT NULL \
             AND name NOT LIKE 'sqlite_%' AND name != '_datalib_meta' ORDER BY name"
        )
        .query_scalar()
        .fetch_all(reader.pool())
        .await
        .unwrap();
        reader.pool().close().await;
        Shape {
            schema_hash: meta.schema_hash,
            schema_version: meta.schema_version,
            shared_schema_version: meta.shared_schema_version,
            sql,
        }
    }

    /// A store as this build creates it, in a directory that lives as long
    /// as the handle.
    async fn fresh(source_type: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("ingest");
        std::fs::create_dir_all(&raw).unwrap();
        crate::dispatch::migrate(source_type, &raw).await.unwrap();
        (dir, raw)
    }

    /// Each source type's store as this build creates it. A type with no
    /// raw store (Perseus) has no entry.
    async fn current_shapes() -> Shapes {
        let mut shapes = Shapes::new();
        for &t in SourceType::VARIANTS {
            let (_dir, raw) = fresh(t.as_str()).await;
            if entities_db(&raw).exists() {
                shapes.insert(t.as_str().to_string(), shape_of(&entities_db(&raw)).await);
            }
        }
        shapes
    }

    /// Every table's columns as SQLite reports them, and every index by
    /// name: what two stores must agree on to be in one shape, however
    /// each got there (`CREATE` or `ALTER`).
    async fn columns_of(db: &Path) -> BTreeMap<String, Vec<String>> {
        let reader = datalib_etl::doltlite_raw::open_reader(db, None)
            .await
            .unwrap()
            .expect("a migrated store has a commit");
        let objects: Vec<(String, String)> = test_sql!(
            "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'index') \
             AND name NOT LIKE 'sqlite_%' AND name != '_datalib_meta' ORDER BY name"
        )
        .query_as()
        .fetch_all(reader.pool())
        .await
        .unwrap();
        let mut out = BTreeMap::new();
        for (kind, name) in objects {
            let columns: Vec<String> = if kind == "table" {
                test_sql!("SELECT name || ' ' || type || ' notnull=' || \"notnull\" || ' default=' || \
                     ifnull(dflt_value, '-') || ' pk=' || pk FROM pragma_table_info(?) ORDER BY cid").query_scalar()
                .bind(&name)
                .fetch_all(reader.pool())
                .await
                .unwrap()
            } else {
                Vec::new()
            };
            out.insert(format!("{kind} {name}"), columns);
        }
        reader.pool().close().await;
        out
    }

    /// A store as the build of `release` left it: the tables it declared,
    /// one made-up row in each, at the ladder heights it recorded. The row
    /// matters: an open rebuilds an empty table whatever shape it is in,
    /// so only a table with something in it shows a missing rung.
    async fn store_at(dir: &Path, shape: &Shape, release: &str) -> PathBuf {
        let raw = dir.join("ingest");
        std::fs::create_dir_all(&raw).unwrap();
        let db = entities_db(&raw);
        let pool = plain_pool(&db).await;
        let (tables, rest): (Vec<_>, Vec<_>) = shape
            .sql
            .iter()
            .partition(|s| s.starts_with("CREATE TABLE"));
        for stmt in tables.into_iter().chain(rest) {
            // Audited: the SQL is checked in under raw_shapes/, written by
            // this test from a store this repo's own code created.
            Sql::dynamic(test_sql_id!(), stmt)
                .query()
                .execute(&pool)
                .await
                .unwrap_or_else(|e| panic!("{stmt}: {e}"));
        }
        let names: Vec<String> = test_sql!(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'"
        )
        .query_scalar()
        .fetch_all(&pool)
        .await
        .unwrap();
        for table in names {
            one_row(&pool, &table).await;
        }
        let versions = Versions {
            schema: shape.schema_version,
            shared: shape.shared_schema_version,
        };
        let recorded = datalib_store_meta::Shape {
            tables: shape.schema_hash.clone(),
            indexes: None,
            versions,
        };
        datalib_store_meta::write(&pool, StoreKind::Raw, &recorded)
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = 'datalib_version'")
            .query()
            .bind(release)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("SELECT dolt_commit('-Am', ?)")
            .query()
            .bind(format!("a store as {release} left it"))
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        raw
    }

    /// Insert a row whose every column holds a value of its declared type.
    /// A column named for a stamp holds one; other text is `{}`, which
    /// passes a JSON check, and on a second try 64 hex digits, which pass
    /// a hash-length check. A third try leaves every nullable column but
    /// a stamp null, for a check that one of two columns is empty
    /// (`sync_scope_state`'s token or time).
    async fn one_row(pool: &sqlx::SqlitePool, table: &str) {
        let columns: Vec<(String, String, bool)> = test_sql!(
            "SELECT name, upper(type), \"notnull\" = 1 OR pk > 0 \
             FROM pragma_table_info(?) ORDER BY cid"
        )
        .query_as()
        .bind(table)
        .fetch_all(pool)
        .await
        .unwrap();
        let hex = format!("'{}'", "a".repeat(64));
        let mut last_error = None;
        for (text, nulls) in [("'{}'", false), (hex.as_str(), false), ("'{}'", true)] {
            let values: Vec<String> = columns
                .iter()
                .map(|(name, ty, required)| match ty.as_str() {
                    _ if name.ends_with("_at") || name.ends_with("_utc") => {
                        "'2024-03-20T18:28:51Z'".to_string()
                    }
                    t if t.contains("INT") => "1".to_string(),
                    t if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") => {
                        "1.5".to_string()
                    }
                    _ if nulls && !required => "NULL".to_string(),
                    t if t.contains("BLOB") => "x'00'".to_string(),
                    _ => text.to_string(),
                })
                .collect();
            let names: Vec<String> = columns.iter().map(|(n, _, _)| format!("\"{n}\"")).collect();
            let sql = Sql::dynamic(
                test_sql_id!(),
                format!(
                    "INSERT INTO \"{table}\" ({}) VALUES ({})",
                    names.join(", "),
                    values.join(", ")
                ),
            );
            // Audited: table and column names come from sqlite_master and
            // pragma_table_info of a store this test just built, quoted.
            match sql.query().execute(pool).await {
                Ok(_) => return,
                Err(e) => last_error = Some(e),
            }
        }
        panic!("no made-up row fits {table}: {last_error:?}");
    }

    fn shapes_dir() -> PathBuf {
        runfiles::Runfiles::create()
            .expect("runfiles tree")
            .rlocation(format!("_main/{SHAPES_DIR}"))
            .unwrap_or_else(|| panic!("rlocation for {SHAPES_DIR}"))
    }

    fn recorded(dir: &Path) -> BTreeMap<String, Shapes> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .map(|p| {
                let release = p.file_stem().unwrap().to_string_lossy().into_owned();
                let text = std::fs::read_to_string(&p).unwrap();
                let shapes =
                    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
                (release, shapes)
            })
            .collect()
    }

    /// `raw_shapes/current.json` is what this tree creates. Regenerate with
    /// `bazel run //datalib/backend/datalib_step:raw_shapes.update`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_current_raw_shapes_are_recorded() {
        let fresh = format!(
            "{}\n",
            serde_json::to_string_pretty(&current_shapes().await).unwrap()
        );
        let rel = format!("{SHAPES_DIR}/current.json");
        if std::env::var("INSTA_UPDATE").as_deref() == Ok("always") {
            let root = std::env::var("INSTA_WORKSPACE_ROOT").unwrap_or_else(|_| ".".into());
            let path = Path::new(&root).join(&rel);
            std::fs::write(&path, fresh)
                .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
            return;
        }
        let on_disk = std::fs::read_to_string(shapes_dir().join("current.json")).unwrap();
        assert_eq!(
            on_disk, fresh,
            "{rel} is out of date with the providers' raw DDL and ladders; run \
             `bazel run //datalib/backend/datalib_step:raw_shapes.update`"
        );
    }

    /// The upgrade a person makes: a store every past release left, opened
    /// by this build's migrate as a launch runs it, ends in this build's
    /// shape and records it. A later open that skips the ladder fails here
    /// too, as a newer store or a wrong shape. A non-additive
    /// change with no rung on the provider's ladder fails here, naming the
    /// release and the source type, instead of in someone's data root.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_recorded_raw_shape_migrates_to_this_build() {
        // One case per distinct (source type, shape); the first release
        // that recorded a shape names it.
        let mut cases: Vec<(String, String, Shape)> = Vec::new();
        for (release, shapes) in recorded(&shapes_dir()) {
            for (source_type, shape) in shapes {
                if SourceType::parse(&source_type).is_none() {
                    continue;
                }
                if !cases
                    .iter()
                    .any(|(t, _, s)| *t == source_type && *s == shape)
                {
                    cases.push((source_type, release.clone(), shape));
                }
            }
        }
        let mut wants: BTreeMap<String, (BTreeMap<String, Vec<String>>, Shape)> = BTreeMap::new();
        for (source_type, _, _) in &cases {
            if !wants.contains_key(source_type) {
                let (_dir, fresh_raw) = fresh(source_type).await;
                let db = entities_db(&fresh_raw);
                wants.insert(
                    source_type.clone(),
                    (columns_of(&db).await, shape_of(&db).await),
                );
            }
        }
        // Every column this build declares is in one of SQLite's four
        // storage classes, so every store migrated to it is too.
        let mut other_types = Vec::new();
        for (source_type, (objects, _)) in &wants {
            for (object, columns) in objects {
                for column in columns {
                    let ty = column.split(' ').nth(1).unwrap_or("");
                    if !["TEXT", "INTEGER", "REAL", "BLOB"].contains(&ty) {
                        other_types.push(format!("{source_type}: {object}: {column}"));
                    }
                }
            }
        }
        assert!(other_types.is_empty(), "{}", other_types.join("\n"));
        let wants = std::sync::Arc::new(wants);
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(4));
        let mut set = tokio::task::JoinSet::new();
        for (source_type, release, shape) in cases {
            let (wants, limit) = (wants.clone(), limit.clone());
            set.spawn(async move {
                let _permit = limit.acquire_owned().await.unwrap();
                let (want, want_shape) = &wants[&source_type];
                migrated_shape_failures(&source_type, &release, &shape, want, want_shape).await
            });
        }
        let mut failures = Vec::new();
        while let Some(f) = set.join_next().await {
            failures.extend(f.unwrap());
        }
        failures.sort();
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    async fn migrated_shape_failures(
        source_type: &str,
        release: &str,
        shape: &Shape,
        want: &BTreeMap<String, Vec<String>>,
        want_shape: &Shape,
    ) -> Vec<String> {
        let mut failures = Vec::new();
        let dir = tempfile::tempdir().unwrap();
        let raw = store_at(dir.path(), shape, release).await;
        if let Err(e) = bring_raw_store_up_to_date(source_type, "enterprise", &raw).await {
            failures.push(format!("{source_type} from {release}: {e:#}"));
            return failures;
        }
        let got = columns_of(&entities_db(&raw)).await;
        for (object, columns) in want {
            if got.get(object) != Some(columns) {
                failures.push(format!(
                    "{source_type} from {release}: {object} migrated to {:?}, this build \
                     creates {columns:?}",
                    got.get(object)
                ));
            }
        }
        for object in got.keys().filter(|o| !want.contains_key(*o)) {
            failures.push(format!(
                "{source_type} from {release}: {object} is left over; this build has none"
            ));
        }
        let (got, want) = (shape_of(&entities_db(&raw)).await, want_shape);
        if got.schema_hash != want.schema_hash {
            failures.push(format!(
                "{source_type} from {release}: recorded shape {}, this build's {}",
                got.schema_hash, want.schema_hash
            ));
        }
        if (got.schema_version, got.shared_schema_version)
            != (want.schema_version, want.shared_schema_version)
        {
            failures.push(format!(
                "{source_type} from {release}: ladders at {:?}, this build's at {:?}",
                (got.schema_version, got.shared_schema_version),
                (want.schema_version, want.shared_schema_version)
            ));
        }
        failures
    }

    /// A contacts store every past release left holds cards whose photos
    /// were never put in the blob store, since only this build's download
    /// puts them there; migrating it puts them there, so each card's page
    /// has its photo to link.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_contacts_store_from_every_release_puts_its_cards_photos_in_the_blob_store() {
        const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABAQMAAAAl21bKAAAAA1BMVEX/AAAZ4gk3AAAAAXRSTlMAQObYZgAAAApJREFUCNdjYAAAAAIAAeIhvDMAAAAASUVORK5CYII=";
        let card = format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:tng-picard\r\nFN:Jean-Luc Picard\r\n\
             PHOTO;ENCODING=b;TYPE=PNG:{PNG_B64}\r\nEND:VCARD\r\n"
        );
        let photo = datalib_etl_contacts::ingest::photo::card_photo(&card)
            .0
            .expect("the card carries a photo");
        let hash = datalib_etl::blob_cas::blake3_hex(&photo.bytes);
        let releases: Vec<(String, Shape)> = recorded(&shapes_dir())
            .into_iter()
            .filter_map(|(release, mut shapes)| Some((release, shapes.remove("contacts")?)))
            .collect();
        assert!(!releases.is_empty(), "no release recorded a contacts store");
        for (release, shape) in releases {
            let dir = tempfile::tempdir().unwrap();
            let raw = store_at(dir.path(), &shape, &release).await;
            let pool = plain_pool(&entities_db(&raw)).await;
            test_sql!("UPDATE contacts SET payload = json_object('vcard', ?)")
                .query()
                .bind(&card)
                .execute(&pool)
                .await
                .unwrap();
            test_sql!("SELECT dolt_commit('-Am', 'a card with a photo')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
            pool.close().await;

            crate::dispatch::migrate("contacts", &raw).await.unwrap();

            let cas = datalib_etl::blob_cas::BlobCas::open_reader(
                &raw.join(datalib_etl::raw_layout::BLOBS_DB),
            )
            .await
            .unwrap();
            let held = cas.describe(&hash).await.unwrap();
            cas.close().await;
            assert_eq!(
                held.and_then(|h| h.content_type).as_deref(),
                Some("image/png"),
                "contacts from {release}: the card's photo is not in the blob store"
            );
        }
    }

    /// Migrating a store already in this build's shape commits nothing, so
    /// a launch on an up-to-date root moves no version and re-renders
    /// nothing.
    /// The shortcut holds only for this very build, and only when it can
    /// name its commit: a store another commit or release opened, or one
    /// stamped `unknown`, still has its shape compared.
    #[test]
    fn only_a_store_this_build_opened_skips_the_comparison() {
        let mine = Meta {
            datalib_version: datalib_runtime::build_id::DATALIB_VERSION.to_string(),
            git_hash: datalib_runtime::build_id::git_hash(),
            doltlite_version: None,
            schema_hash: "any".into(),
            index_hash: None,
            schema_version: 0,
            shared_schema_version: 0,
            store_kind: None,
            written_at_utc: "2369-04-15T00:00:00Z".into(),
            parts: Default::default(),
        };
        assert_eq!(
            opened_by_this_build(&mine),
            datalib_runtime::build_id::git_hash().is_some()
        );
        let other_commit = Meta {
            git_hash: Some("not-this-commit".into()),
            ..mine.clone()
        };
        assert!(!opened_by_this_build(&other_commit));
        let other_release = Meta {
            datalib_version: "0.0.0-elsewhere".into(),
            ..mine.clone()
        };
        assert!(!opened_by_this_build(&other_release));
        let unstamped = Meta {
            git_hash: None,
            ..mine
        };
        assert!(!opened_by_this_build(&unstamped));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_store_in_this_builds_shape_migrates_to_the_same_commit() {
        for &t in SourceType::VARIANTS {
            let (_dir, raw) = fresh(t.as_str()).await;
            let before = crate::ingest::raw_store_version(&raw).await.unwrap();
            crate::dispatch::migrate(t.as_str(), &raw).await.unwrap();
            let after = crate::ingest::raw_store_version(&raw).await.unwrap();
            assert_eq!(before, after, "{t}: a second migrate committed");
        }
    }

    fn env_of(step: &str, function: Function) -> StepEnv {
        env_of_type("email", step, function)
    }

    fn env_of_type(source_type: &str, step: &str, function: Function) -> StepEnv {
        let args = crate::source::RunArgs {
            function: function.as_str().into(),
            group_type: Some(source_type.into()),
            source_type: None,
        };
        StepEnv::new(step.into(), &args, Vec::new()).unwrap()
    }

    /// Set one `_datalib_meta` row of a store and commit it.
    async fn set_meta(db: &Path, key: &str, value: &str) {
        let pool = plain_pool(db).await;
        test_sql!(
            "INSERT INTO _datalib_meta (key, value, written_at_utc) \
             VALUES (?, ?, '2026-01-01T00:00:00+00:00') \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value"
        )
        .query()
        .bind(key)
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("SELECT dolt_commit('-Am', 'set a meta row')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    /// What an older build stored has no keys; the prepare pass that brings
    /// its store to this build fills them from the edges that hold their
    /// bytes, so a document naming one finds it before the next download.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prepare_fills_the_keys_of_what_an_older_build_stored() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("mail/ingest");
        crate::dispatch::migrate("email", &tree).await.unwrap();
        let cas_path = datalib_etl::blob_cas::cas_path_for(&entities_db(&tree));
        // Written as a download writes, but with no keys: an older build's.
        let db = datalib_etl_email::ingest::RawDb::open(&entities_db(&tree))
            .await
            .unwrap();
        let eml = db
            .cas()
            .put(
                b"Subject: Away team\r\n\r\nMake it so.",
                Some("message/rfc822"),
            )
            .await
            .unwrap();
        let mut edge = datalib_etl_email::ingest::schema_raw::EmlBlobRow::new("e1", "b1");
        edge.blake3 = Some(eml);
        let mut tx = db.pool().begin().await.unwrap();
        datalib_etl_email::ingest::db::write_eml_edges_in_tx(&mut tx, &[edge])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        datalib_etl::doltlite_raw::commit_run(db.pool(), "an older build stored an email")
            .await
            .unwrap();
        db.close().await;
        let read = || datalib_blob_store::read_ref(&cas_path, "email_blobs", "b1", None);
        assert_eq!(
            read().await.unwrap(),
            None,
            "no key before the prepare pass"
        );

        super::bring_raw_store_up_to_date("email", "mail", &tree)
            .await
            .unwrap();
        assert_eq!(
            read().await.unwrap().map(|s| s.content_type),
            Some(Some("message/rfc822".to_string()))
        );
    }

    /// A render reads a raw store only in this build's shape: one this
    /// build opened passes on that alone, one another build wrote in the
    /// same shape passes on the comparison, and one in another shape is
    /// refused, naming the download step that brings it up to date.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_render_refuses_a_raw_store_in_another_shape() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("mail/ingest");
        crate::dispatch::migrate("email", &tree).await.unwrap();
        let db = entities_db(&tree);
        super::require_raw_shape(&db, "email").await.unwrap();
        set_meta(&db, "git_hash", "another-commit").await;
        super::require_raw_shape(&db, "email").await.unwrap();
        set_meta(&db, "schema_hash", "an older shape").await;
        let e = super::require_raw_shape(&db, "email").await.unwrap_err();
        let refused = datalib_store_meta::other_shape(&e).expect("refused for its shape");
        assert_eq!(refused.step.as_deref(), Some("mail/ingest"));
    }

    /// The runner runs `--prepare` at every start, so a raw store this
    /// release already shaped is left alone: no claim, no commit, even
    /// where opening it would have moved a meta row (another commit of
    /// the same release).
    /// A store an older release wrote is opened once, and its new version
    /// reported.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_raw_store_this_release_shaped_is_not_opened() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/ingest", Function::Ingest);
        let tree = root.path().join(&env.step);
        crate::dispatch::migrate("email", &tree).await.unwrap();
        let db = entities_db(&tree);
        set_meta(&db, "git_hash", "another commit of this release").await;
        let before = crate::ingest::raw_store_version(&tree).await.unwrap();
        let emitter = Emitter::new(env.step.clone());
        let claims = run(&env, root.path(), &emitter).await.unwrap();
        assert!(claims.is_empty(), "{claims:?}");
        assert!(!emitter.reported_needs_rerun());
        assert_eq!(
            crate::ingest::raw_store_version(&tree).await.unwrap(),
            before,
            "nothing sealed"
        );

        set_meta(&db, "datalib_version", "0.1.0").await;
        let claims = run(&env, root.path(), &Emitter::new(env.step.clone()))
            .await
            .unwrap();
        assert_eq!(claims.len(), 1, "an older release's store is opened");
        let meta = datalib_store_meta::guard::read_at(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            meta.datalib_version,
            datalib_runtime::build_id::DATALIB_VERSION
        );
    }

    /// A raw store in this release's shape is still opened while an older
    /// build's doltlite blob store sits beside it, since the open is what
    /// moves those blobs into the plain file; skipped, they would read as
    /// missing for good.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_blob_store_beside_a_current_raw_store_is_converted() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/ingest", Function::Ingest);
        let tree = root.path().join(&env.step);
        crate::dispatch::migrate("email", &tree).await.unwrap();
        let plain = tree.join(datalib_etl::raw_layout::BLOBS_DB);
        if plain.exists() {
            std::fs::remove_file(&plain).unwrap();
        }
        let old = tree.join(DOLTLITE_BLOB_STORE);
        // The shape every doltlite blob store had: sizes in `byte_len`.
        let ddl = datalib_etl::blob_cas::CAS_OBJECTS_DDL.replace("size_bytes", "byte_len");
        let pool = datalib_etl::doltlite_raw::open(&old, &[ddl.as_str()])
            .await
            .unwrap();
        let hash = "a".repeat(64);
        test_sql!("INSERT INTO cas_objects VALUES (?, 5, 'text/plain', x'68656c6c6f')")
            .query()
            .bind(&hash)
            .execute(&pool)
            .await
            .unwrap();
        datalib_etl::doltlite_raw::commit_run(&pool, "download: blobs")
            .await
            .unwrap();
        pool.close().await;

        run(&env, root.path(), &Emitter::new(env.step.clone()))
            .await
            .unwrap();
        assert!(!old.exists(), "the old blob store is converted and removed");
        let cas = datalib_etl::blob_cas::BlobCas::open_reader(&plain)
            .await
            .unwrap();
        assert!(
            cas.describe(&hash).await.unwrap().is_some(),
            "the blob moved"
        );
        cas.close().await;
    }

    /// A store a newer line of datalib wrote is refused, whichever step
    /// owns it, as `incompatible`, and is left as it is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_store_a_newer_build_wrote_is_refused_as_incompatible() {
        let root = tempfile::tempdir().unwrap();
        let ingest = env_of("mail/ingest", Function::Ingest);
        let tree = root.path().join(&ingest.step);
        crate::dispatch::migrate("email", &tree).await.unwrap();
        let db = entities_db(&tree);
        set_meta(&db, "datalib_version", "99.0.0").await;
        let before = crate::ingest::raw_store_version(&tree).await.unwrap();
        let err = run(&ingest, root.path(), &Emitter::new(ingest.step.clone()))
            .await
            .unwrap_err();
        assert_eq!(
            crate::hints::classify(&err),
            datalib_step_protocol::FailureKind::Incompatible,
            "{err:#}"
        );
        assert_eq!(
            crate::ingest::raw_store_version(&tree).await.unwrap(),
            before
        );

        let render = env_of("mail/render_markdown", Function::RenderMarkdown);
        let tree = root.path().join(&render.step);
        tokio::task::spawn_blocking({
            let tree = tree.clone();
            move || {
                datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
                    &tree,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap()
                .close()
            }
        })
        .await
        .unwrap();
        set_meta(
            &datalib_etl_render::indexed_markdown::path_for(&tree),
            "datalib_version",
            "99.0.0",
        )
        .await;
        let err = run(&render, root.path(), &Emitter::new(render.step.clone()))
            .await
            .unwrap_err();
        assert_eq!(
            crate::hints::classify(&err),
            datalib_step_protocol::FailureKind::Incompatible
        );
    }

    /// What `_datalib_meta` says this store's shape is, as an older build
    /// would have left it.
    async fn written_by_an_older_build(db: &Path) {
        let pool = plain_pool(db).await;
        test_sql!("UPDATE _datalib_meta SET value = 'an older shape' WHERE key = 'schema_hash'")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        // The grid index is plain SQLite, and has no commit to make.
        if db.extension().is_some_and(|e| e == "doltlite_db") {
            test_sql!("SELECT dolt_commit('-Am', 'an older build')")
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
    }

    /// For a render store in this build's shape `--prepare` reports
    /// nothing; for one an older build wrote in another shape it reports
    /// `needs_rerun`, and leaves the store untouched. A render that has
    /// never run has no shape to be behind in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_render_store_in_another_shape_reports_needs_rerun() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/render_markdown", Function::RenderMarkdown);
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            emitter.reported_needs_rerun()
        };
        assert!(!run_prepare().await, "no store yet");

        let tree = root.path().join(&env.step);
        tokio::task::spawn_blocking({
            let tree = tree.clone();
            move || {
                datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
                    &tree,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap()
                .close()
            }
        })
        .await
        .unwrap();
        assert!(!run_prepare().await, "this build's shape");

        let db = datalib_etl_render::indexed_markdown::path_for(&tree);
        written_by_an_older_build(&db).await;
        assert!(run_prepare().await, "an older build's shape");
    }

    /// A `RENDER_VERSION` raised with no table changed is a rerun too, or
    /// what the new render says would wait for the source's next record. A
    /// source on `etl/organize` has its version in its params.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn documents_another_render_version_made_report_needs_rerun() {
        use datalib_etl_render::grid_index::RenderedDocument;
        let root = tempfile::tempdir().unwrap();
        let env = env_of_type("notion", "notes/render_markdown", Function::RenderMarkdown);
        let tree = root.path().join(&env.step);
        let this_build = datalib_etl_notion_render::render::render::RENDER_VERSION;
        for (version, owed) in [(this_build, false), (this_build - 1, true)] {
            let tree = tree.clone();
            tokio::task::spawn_blocking(move || {
                let store = datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
                    &tree,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap();
                let row = datalib_schema::datalib_nodes::DatalibNode::builder()
                    .uuid("d1")
                    .provider(datalib_schema::providers::Provider::Test)
                    .kind(datalib_schema::kinds::Kind::new("Test"))
                    .source_label("Test")
                    .words("Engage.")
                    .document_uuid(Some("d1".to_string()))
                    .is_document(true)
                    .item_count(Some(1))
                    .build()
                    .unwrap();
                store
                    .put_document(&RenderedDocument {
                        heading: None,
                        document_uuid: "d1".into(),
                        source_id: "notes".into(),
                        render_unit_key: None,
                        render_version: version,
                        rows: vec![row],
                        sections: Vec::new(),
                        front: Default::default(),
                        edges: Vec::new(),
                        contact: None,
                        filings: Vec::new(),
                        photos: Vec::new(),
                        images: Vec::new(),
                        problems: Vec::new(),
                    })
                    .unwrap();
                store.commit("test").unwrap();
                store.close();
            })
            .await
            .unwrap();
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            assert_eq!(emitter.reported_needs_rerun(), owed, "version {version}");
        }
    }

    /// A render store whose tables are this build's and whose indexes are
    /// not is brought up to date by prepare itself, which makes the
    /// indexes, rather than reporting `needs_rerun`: the store then reads
    /// as this build's shape.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_store_missing_only_an_index_gets_it_without_a_rerun() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/render_markdown", Function::RenderMarkdown);
        let tree = root.path().join(&env.step);
        tokio::task::spawn_blocking({
            let tree = tree.clone();
            move || {
                datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
                    &tree,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap()
                .close()
            }
        })
        .await
        .unwrap();
        let db = datalib_etl_render::indexed_markdown::path_for(&tree);
        let pool = plain_pool(&db).await;
        test_sql!("DROP INDEX node_renders_by_render_unit")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'fewer' WHERE key = 'index_hash'")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        test_sql!("SELECT dolt_commit('-Am', 'an older build, one index short')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let emitter = Emitter::new(env.step.clone());
        run(&env, root.path(), &emitter).await.unwrap();
        assert!(!emitter.reported_needs_rerun());
        let meta = datalib_store_meta::guard::read_at(&db).await.unwrap();
        assert_eq!(
            meta.map(|m| m.shape()),
            Some(datalib_etl_render::indexed_markdown::shape())
        );
        let pool = plain_pool(&db).await;
        let made: i64 = test_sql!(
            "SELECT count(*) FROM sqlite_master WHERE type = 'index' \
             AND name = 'node_renders_by_render_unit'"
        )
        .query_scalar()
        .fetch_one(&pool)
        .await
        .unwrap();
        pool.close().await;
        assert_eq!(made, 1);
    }

    /// A render store below its ladder's top climbs in prepare, which
    /// fills what it lacks from what the store holds, rather than
    /// rendering every document of the source again. It asks for one
    /// run all the same, which files the download's problems: a source
    /// with nothing new to download would get no other.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_render_store_below_its_ladders_top_climbs_and_asks_for_a_run() {
        use datalib_etl_render::indexed_markdown;
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/render_markdown", Function::RenderMarkdown);
        let tree = root.path().join(&env.step);
        tokio::task::spawn_blocking({
            let tree = tree.clone();
            move || {
                indexed_markdown::IndexedMarkdownStore::open(
                    &tree,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap()
                .close()
            }
        })
        .await
        .unwrap();
        let db = indexed_markdown::path_for(&tree);
        let pool = plain_pool(&db).await;
        let below = indexed_markdown::shape_at(0);
        for (key, value) in [
            ("schema_hash", below.tables.clone()),
            ("schema_version", "0".to_string()),
        ] {
            test_sql!("UPDATE _datalib_meta SET value = ? WHERE key = ?")
                .query()
                .bind(value)
                .bind(key)
                .execute(&pool)
                .await
                .unwrap();
        }
        test_sql!("SELECT dolt_commit('-Am', 'a build below the top')")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let meta = datalib_store_meta::guard::read_at(&db).await.unwrap();
        assert_eq!(
            meta.map(|m| m.shape()),
            Some(below),
            "set up as that build left it"
        );

        let emitter = Emitter::new(env.step.clone());
        run(&env, root.path(), &emitter).await.unwrap();
        assert!(emitter.reported_needs_rerun());
        let meta = datalib_store_meta::guard::read_at(&db).await.unwrap();
        assert_eq!(meta.map(|m| m.shape()), Some(indexed_markdown::shape()));

        let again = Emitter::new(env.step.clone());
        run(&env, root.path(), &again).await.unwrap();
        assert!(!again.reported_needs_rerun(), "once it has climbed");
    }

    /// The document viewer reads a document at the commit the index read.
    /// Once a store it read is in another shape, the index's prepare
    /// reports `needs_rerun`, so the upgrade has it read that store again
    /// before the library opens.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_index_that_read_a_store_now_in_another_shape_reports_needs_rerun() {
        use datalib_etl_render::{grid_index, indexed_markdown};
        let root = tempfile::tempdir().unwrap();
        let env = StepEnv {
            inputs: vec!["mail/render_markdown".into()],
            ..env_of(
                "unified_grid_and_search_index/unified_grid_and_search_index",
                Function::UnifiedGridAndSearchIndex,
            )
        };
        let rendered = datalib_etl::layout::render_markdown_root(root.path(), "mail");
        let db = indexed_markdown::path_for(&rendered);
        tokio::task::spawn_blocking({
            let rendered = rendered.clone();
            move || {
                let store = indexed_markdown::IndexedMarkdownStore::open(
                    &rendered,
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap();
                store.commit("an empty render").unwrap();
                store.close()
            }
        })
        .await
        .unwrap();
        let grid = datalib_core::layout::grid_index_db(root.path());
        let pool = grid_index::open_index(&grid).await.unwrap();
        grid_index::build_grid_index_for(
            &pool,
            root.path(),
            &["mail".to_string()],
            |_: &str| {},
            None,
            &datalib_etl::stop::StopFlag::new(),
        )
        .await
        .unwrap();
        grid_index::close_index(pool).await.unwrap();
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            emitter.reported_needs_rerun()
        };
        assert!(
            !run_prepare().await,
            "it read the store in this build's shape"
        );

        let store = plain_pool(&db).await;
        test_sql!("UPDATE _datalib_meta SET value = 'another' WHERE key = 'schema_hash'")
            .query()
            .execute(&store)
            .await
            .unwrap();
        test_sql!("SELECT dolt_commit('-Am', 'another shape')")
            .query()
            .execute(&store)
            .await
            .unwrap();
        store.close().await;
        let read = datalib_etl::doltlite_raw::head_commit_at_path(&db)
            .await
            .unwrap()
            .unwrap();
        let index = plain_pool(&grid).await;
        test_sql!("UPDATE source_cursors SET store_commit = ? WHERE source_id = 'mail'")
            .query()
            .bind(read)
            .execute(&index)
            .await
            .unwrap();
        index.close().await;
        assert!(run_prepare().await, "it read the store in another shape");
    }

    /// Its indexes moving, or rungs of the shared ladder it has yet to
    /// climb, are made good in place; tables moving, a newer ladder, or no
    /// recorded shape, is a rebuild.
    #[test]
    fn a_store_stands_by_its_whole_shape() {
        let want = datalib_store_meta::Shape {
            tables: "t".into(),
            indexes: Some("i".into()),
            versions: Versions {
                schema: 0,
                shared: 1,
            },
        };
        let with = |f: &dyn Fn(&mut datalib_store_meta::Shape)| {
            let mut s = want.clone();
            f(&mut s);
            s
        };
        assert_eq!(standing(Some(&want), &want, None), Standing::Current);
        assert_eq!(
            standing(Some(&with(&|s| s.indexes = None)), &want, None),
            Standing::IndexesOnly
        );
        assert_eq!(
            standing(Some(&with(&|s| s.tables = "older".into())), &want, None),
            Standing::Other
        );
        assert_eq!(
            standing(Some(&with(&|s| s.versions.shared = 0)), &want, None),
            Standing::Climbs
        );
        assert_eq!(
            standing(Some(&with(&|s| s.versions.shared = 9)), &want, None),
            Standing::Other
        );
        assert_eq!(standing(None, &want, None), Standing::Other);
    }

    /// A store at a lower rung of its ladder climbs in place when it
    /// records exactly what this build wrote at that rung; otherwise its
    /// step rebuilds it.
    #[test]
    fn a_store_on_a_lower_rung_of_this_builds_ladder_climbs() {
        fn at(rung: u32) -> datalib_store_meta::Shape {
            datalib_store_meta::Shape {
                tables: format!("t{rung}"),
                indexes: Some("i".into()),
                versions: Versions {
                    schema: rung,
                    shared: 1,
                },
            }
        }
        let want = at(2);
        assert_eq!(standing(Some(&at(1)), &want, Some(at)), Standing::Climbs);
        assert_eq!(standing(Some(&at(0)), &want, Some(at)), Standing::Climbs);
        let other = datalib_store_meta::Shape {
            tables: "older".into(),
            ..at(1)
        };
        assert_eq!(standing(Some(&other), &want, Some(at)), Standing::Other);
        assert_eq!(standing(Some(&at(1)), &want, None), Standing::Other);
    }

    /// What 0.62.0 and 0.63.0 recorded, copied from a library each wrote:
    /// a build that changes only what a rung brings over must not have
    /// every source of those libraries rendered again.
    #[test]
    fn a_render_store_of_the_last_releases_climbs() {
        let released = datalib_store_meta::Shape {
            tables: "f1324eab59272557d3f768592379becb1e56b2f1fa8be398c54308914ac8a816".into(),
            indexes: Some(
                "315496f88a4ca6f37e85d79404ddcf95c7975553b4394730c1d2210d8cfaadcb".into(),
            ),
            versions: Versions {
                schema: 3,
                shared: 6,
            },
        };
        assert_eq!(
            standing(
                Some(&released),
                &datalib_etl_render::indexed_markdown::shape(),
                Some(datalib_etl_render::indexed_markdown::shape_at)
            ),
            Standing::Climbs
        );
    }

    /// The same for the grid index, whose store sits at its own fixed path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_grid_index_in_another_shape_asks_for_a_rerun() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of(
            "unified_grid_and_search_index/unified_grid_and_search_index",
            Function::UnifiedGridAndSearchIndex,
        );
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            emitter.reported_needs_rerun()
        };
        assert!(!run_prepare().await, "no index yet");

        let db = datalib_core::layout::grid_index_db(root.path());
        let edit = |sql: &'static str| {
            let db = db.clone();
            async move {
                let pool = plain_pool(&db).await;
                Sql::dynamic(test_sql_id!(), sql)
                    .query()
                    .execute(&pool)
                    .await
                    .unwrap();
                pool.close().await;
            }
        };
        let pool = datalib_etl_render::grid_index::open_index(&db)
            .await
            .unwrap();
        datalib_etl_render::grid_index::close_index(pool)
            .await
            .unwrap();
        assert!(!run_prepare().await, "this build's shape");

        // Made before an index this build reads by: prepare makes it.
        edit("DROP INDEX nodes_by_author").await;
        edit("UPDATE _datalib_meta SET value = 'fewer' WHERE key = 'index_hash'").await;
        assert!(!run_prepare().await, "an index alone is made in place");
        let meta = datalib_store_meta::guard::read_at(&db).await.unwrap();
        assert_eq!(
            meta.map(|m| m.shape()),
            Some(datalib_etl_render::grid_index::shape())
        );

        // Only the keyword tables moved: prepare empties them, and the grid
        // reads again at once while the rerun fills them.
        edit(
            "UPDATE _datalib_meta SET value = 'older' \
             WHERE key IN ('schema_hash', 'schema_hash.keywords')",
        )
        .await;
        assert!(
            run_prepare().await,
            "the step fills the keyword tables again"
        );
        let meta = datalib_store_meta::guard::read_at(&db).await.unwrap();
        assert_eq!(
            meta.map(|m| m.shape()),
            Some(datalib_etl_render::grid_index::shape())
        );
        let grid = datalib_etl_render::grid_index::open_for_reading(&db)
            .await
            .unwrap()
            .expect("the grid reads while its keyword tables are filled again");
        grid.close().await;

        written_by_an_older_build(&db).await;
        assert!(run_prepare().await, "an older build's shape");
    }

    /// A map an earlier build wrote, naming each point by its file's path,
    /// is deleted and `--prepare` reports `needs_rerun`, whose run lays it
    /// out afresh; a map this build wrote is kept and nothing is reported.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_embedding_map_this_build_does_not_read_is_laid_out_afresh() {
        use datalib_unified_grid_and_search_index::embedding_map as map_file;
        let root = tempfile::tempdir().unwrap();
        let env = env_of(
            "unified_grid_and_search_index/embedding_map",
            Function::EmbeddingMap,
        );
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            emitter.reported_needs_rerun()
        };
        assert!(!run_prepare().await, "no map yet");

        let current = map_file::EmbeddingMap {
            made_at: "2026-11-20T10:00:00-08:00".into(),
            dim: 768,
            epochs: 200,
            seed: map_file::SeedCounts::default(),
            unembedded: 0,
            points: vec![map_file::MapPoint {
                document: "c-1a".into(),
                x: 1.0,
                y: 2.0,
            }],
        };
        map_file::write(root.path(), &current).unwrap();
        assert!(!run_prepare().await, "this build's map");
        assert_eq!(map_file::read(root.path()).unwrap(), Some(current));

        let by_path = serde_json::json!({
            "made_at": "2026-09-25T10:00:00-07:00", "dim": 768, "epochs": 200,
            "seed": {"kept": 0, "near_neighbours": 0, "fresh": 1}, "unembedded": 0,
            "points": [{"path": "slack/render_markdown/1a/c-1a.md", "x": 1.0, "y": 2.0}],
        });
        std::fs::write(map_file::path(root.path()), by_path.to_string()).unwrap();
        assert!(run_prepare().await, "an earlier build's map");
        assert_eq!(map_file::read(root.path()).unwrap(), None, "deleted");
    }

    /// A cache in the 4 KB pages an earlier build wrote is rewritten at
    /// launch, with nothing to rerun and every vector kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_inference_cache_in_small_pages_is_rewritten() {
        use datalib_search_index::{cache, InferenceCache};
        let root = tempfile::tempdir().unwrap();
        let env = env_of(
            "unified_grid_and_search_index/unified_grid_and_search_index",
            Function::UnifiedGridAndSearchIndex,
        );
        let path = datalib_core::layout::inference_cache_db(root.path());
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            assert!(!emitter.reported_needs_rerun());
        };
        run_prepare().await;
        assert!(!path.exists(), "none is made");

        let made = InferenceCache::open(&path).await.unwrap();
        made.put("gemma", &[("a".to_string(), vec![0.5; 768])])
            .await
            .unwrap();
        made.close().await;
        let pool = plain_pool(&path).await;
        for sql in [
            test_sql!("PRAGMA journal_mode = DELETE"),
            test_sql!("PRAGMA page_size = 4096"),
            test_sql!("VACUUM"),
            test_sql!("PRAGMA journal_mode = WAL"),
        ] {
            sql.query().execute(&pool).await.unwrap();
        }
        pool.close().await;
        assert!(cache::needs_rewrite(&path).await.unwrap(), "set up");

        run_prepare().await;
        assert!(!cache::needs_rewrite(&path).await.unwrap());
        let kept = InferenceCache::open(&path).await.unwrap();
        let missing = kept.missing("gemma", &["a".to_string()]).await.unwrap();
        kept.close().await;
        assert!(missing.is_empty());
    }

    /// A new version of the index's drawing or chunking moves nothing the
    /// `unified_grid_and_search_index` step's keyword pass reads, so
    /// `--prepare` reports `needs_rerun` to run that pass again:
    /// when a source it reads was drawn by another version, and not before

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_search_index_drawn_by_another_version_reports_needs_rerun() {
        let root = tempfile::tempdir().unwrap();
        let env = StepEnv {
            inputs: vec!["mail/render_markdown".into()],
            ..env_of(
                "unified_grid_and_search_index/unified_grid_and_search_index",
                Function::UnifiedGridAndSearchIndex,
            )
        };
        let run_prepare = || async {
            let emitter = Emitter::new(env.step.clone());
            run(&env, root.path(), &emitter).await.unwrap();
            emitter.reported_needs_rerun()
        };
        assert!(!run_prepare().await, "no index yet");
        let grid = datalib_core::layout::grid_index_db(root.path());
        let pool = datalib_etl_render::grid_index::open_index(&grid)
            .await
            .unwrap();
        datalib_etl_render::grid_index::close_index(pool)
            .await
            .unwrap();
        assert!(
            !run_prepare().await,
            "a grid in this build's shape, nothing searched yet"
        );
        let put = |key: datalib_search_index::IndexKey| async {
            let path = datalib_core::layout::grid_index_db(root.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let index = datalib_search_index::Index::open(&path).await.unwrap();
            index
                .put(&[datalib_search_index::IndexDoc {
                    source_id: "mail".into(),
                    document_uuid: "d".into(),
                    key,
                    title: "Ten Forward".into(),
                    head: None,
                    context: String::new(),
                    sections: Vec::new(),
                }])
                .await
                .unwrap();
            index.close().await;
        };
        put(datalib_search_index::IndexKey {
            text_hash_blake3: "h".into(),
            text_version: 0,
        })
        .await;
        assert!(run_prepare().await, "drawn by an older version");
        put(datalib_search_index::IndexKey::drawn_now("h")).await;
        assert!(!run_prepare().await, "this build's version");
    }

    /// A tag an earlier build left on a render tree or the index tree is
    /// gone after the prepare at the next start, so a backup tool that
    /// skips caches copies the whole library.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_cache_tags_an_earlier_build_left_are_removed() {
        let root = tempfile::tempdir().unwrap();
        let tagged = [
            "mail/render_markdown",
            "unified_grid_and_search_index",
            "unified_grid_and_search_index/unified_grid_and_search_index",
        ];
        for dir in tagged {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
            datalib_core::layout::mark_cache(&root.path().join(dir));
        }
        for (step, function) in [
            ("mail/render_markdown", Function::RenderMarkdown),
            (
                "unified_grid_and_search_index/unified_grid_and_search_index",
                Function::UnifiedGridAndSearchIndex,
            ),
        ] {
            let env = env_of(step, function);
            run(&env, root.path(), &Emitter::new(env.step.clone()))
                .await
                .unwrap();
        }
        for dir in tagged {
            assert!(
                !root.path().join(dir).join("CACHEDIR.TAG").exists(),
                "{dir} is still tagged"
            );
        }
    }

    fn touch(root: &Path, rel: &str, bytes: usize) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    /// Every path under `root`, folders included, relative and sorted,
    /// following no symlink.
    fn listing(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                );
                if entry.file_type().unwrap().is_dir() {
                    pending.push(path);
                }
            }
        }
        out.sort();
        out
    }

    /// A render tree an upgrade from a November build left: the `.md`
    /// copies in their shard folders and under `unindexed/`, the
    /// `blobs/` and `plots/` pages. They go; the store, its lock, and
    /// everything not in one of those layouts stay, and so does what a
    /// symlink in them points at. A second prepare finds nothing.
    #[test]
    fn a_render_tree_loses_the_markdown_files_earlier_builds_wrote() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        touch(outside.path(), "photo.png", 5);
        let tree = root.path().join("mail/render_markdown");
        for kept in [
            "indexed_markdown.doltlite_db",
            "indexed_markdown.doltlite_db.lock",
            "notes.md",
            "md-1/all.md",
            "5g/a.md",
            "AB/a.md",
        ] {
            touch(&tree, kept, 1);
        }
        for old in [
            "55/00000000-0000-85ee-bff7-b3a1f5972355.md",
            "55/00000000-0000-85ee-bff7-b3a1f5972455.md",
            "55/blobs/photo-1.png",
            "ff/00000000-0000-85ee-bff7-b3a1f59723ff.md",
            "unindexed/0a/00000000-0000-85ee-bff7-b3a1f597230a.md",
            "unindexed/00000000-0000-85ee-bff7-b3a1f5972300.md",
            "blobs/photo-2.png",
            "plots/pm25.html",
        ] {
            touch(&tree, old, 10);
        }
        std::os::unix::fs::symlink(outside.path(), tree.join("blobs/linked")).unwrap();
        std::fs::create_dir_all(tree.join("0c")).unwrap();
        let env = env_of("mail/render_markdown", Function::RenderMarkdown);

        let (entries, bytes) = delete_leftovers(&env, root.path(), &tree);
        assert_eq!(
            listing(&tree),
            [
                "5g",
                "5g/a.md",
                "AB",
                "AB/a.md",
                "indexed_markdown.doltlite_db",
                "indexed_markdown.doltlite_db.lock",
                "md-1",
                "md-1/all.md",
                "notes.md",
            ]
        );
        assert!(outside.path().join("photo.png").exists());
        // Five `.md` files; 55/blobs, blobs and plots with the three
        // pictures and the link in them; and the folders 55, ff, 0a, 0c and
        // unindexed, left empty. Eight files of ten bytes.
        assert_eq!((entries, bytes), (5 + 7 + 5, 80));
        assert_eq!(delete_leftovers(&env, root.path(), &tree), (0, 0));
    }

    /// A file an earlier build did not write as a document, in a shard
    /// folder, stays, and so does its folder.
    #[test]
    fn a_shard_folder_keeps_a_file_that_is_not_markdown() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("mail/render_markdown");
        touch(&tree, "55/00000000-0000-85ee-bff7-b3a1f5972355.md", 10);
        touch(&tree, "55/kept.json", 1);
        let env = env_of("mail/render_markdown", Function::RenderMarkdown);
        assert_eq!(delete_leftovers(&env, root.path(), &tree), (1, 10));
        assert_eq!(listing(&tree), ["55", "55/kept.json"]);
    }

    /// The index's group as a build before the grid index was plain SQLite
    /// left it: the doltlite store and its locks, the search terms file,
    /// the search index's own file, and the retired aggregator's tree with
    /// its link to the shared models. They go; the index, the cache, its
    /// vectors file and the models stay. A second prepare finds nothing.
    #[test]
    fn the_index_loses_the_files_earlier_builds_kept() {
        let root = tempfile::tempdir().unwrap();
        let models = tempfile::tempdir().unwrap();
        touch(models.path(), "m.gguf", 7);
        let group = root.path().join("unified_grid_and_search_index");
        let tree = group.join("unified_grid_and_search_index");
        for kept in [
            "unified_grid_and_search_index/db.sqlite",
            "unified_grid_and_search_index/db.sqlite-wal",
            "search_index/inference_cache.sqlite",
            "search_index/vectors.embeddinggemma-2-Q8_0.7aa6dd56.1.f16",
        ] {
            touch(&group, kept, 1);
        }
        for old in [
            "unified_grid_and_search_index/db.doltlite_db",
            "unified_grid_and_search_index/db.doltlite_db.lock",
            "unified_grid_and_search_index/.db.doltlite_db-lock",
            "unified_grid_and_search_index/search_terms.sqlite",
            "unified_grid_and_search_index/search_terms.sqlite-wal",
            "search_index/index.sqlite",
            "qmd_aggregator/qmd/index.sqlite",
        ] {
            touch(&group, old, 10);
        }
        std::os::unix::fs::symlink(models.path(), group.join("qmd_aggregator/models")).unwrap();
        let env = env_of(
            "unified_grid_and_search_index/unified_grid_and_search_index",
            Function::UnifiedGridAndSearchIndex,
        );

        let (entries, bytes) = delete_leftovers(&env, root.path(), &tree);
        assert_eq!(
            listing(&group),
            [
                "search_index",
                "search_index/inference_cache.sqlite",
                "search_index/vectors.embeddinggemma-2-Q8_0.7aa6dd56.1.f16",
                "unified_grid_and_search_index",
                "unified_grid_and_search_index/db.sqlite",
                "unified_grid_and_search_index/db.sqlite-wal",
            ]
        );
        assert!(models.path().join("m.gguf").exists());
        // Six files, and the aggregator's two folders with its index and
        // the link. Seven files of ten bytes.
        assert_eq!((entries, bytes), (6 + 4, 70));
        assert_eq!(delete_leftovers(&env, root.path(), &tree), (0, 0));
    }

    /// A source that has never downloaded gets no store from a prepare:
    /// its first download creates one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_source_with_no_store_is_left_without_one() {
        let root = tempfile::tempdir().unwrap();
        let env = env_of("mail/ingest", Function::Ingest);
        let claims = run(&env, root.path(), &Emitter::new(env.step.clone()))
            .await
            .unwrap();
        assert!(claims.is_empty());
        assert!(!root.path().join("mail").exists());
    }
}
