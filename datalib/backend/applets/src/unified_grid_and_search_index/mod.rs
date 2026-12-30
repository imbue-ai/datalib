//! `datalib-applet unified_grid_and_search_index` — the grid index, the search index and
//! the embedding map, served over HTTP.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    middleware,
    response::Json,
    routing::{get, post},
    Router,
};
pub(crate) mod columns;
mod grouping;
mod library;
mod library_tree;
mod local_embedder;
mod map;
mod models;
mod mutes;
mod people_list;
mod places;
mod problems;
mod quoted_at;
mod results;
#[cfg(test)]
mod search_by_example_tests;
#[cfg(test)]
mod search_context_tests;
#[cfg(test)]
mod search_finds_itself_tests;
mod search_terms;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod serve_tests;
mod sql;
mod stored_text;
mod tiles;
mod tracks;
pub(crate) mod warm;

use datalib_columns::Identity;
use datalib_etl_render::indexed_markdown::{DocumentPage, PageAsk};
use datalib_etl_render::layout::Node;
use datalib_etl_render::order_key::OrderKey;
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_search_index::{Kept, KeptDocuments};
use datalib_unified_grid_and_search_index::grid_columns::GridColumn;
use datalib_unified_grid_and_search_index::group::Within;
use datalib_unified_grid_and_search_index::hits::index_state::{DocReport, IndexStamp};
use datalib_unified_grid_and_search_index::hits::{
    land, IndexSummary, Landed, Quote, Quoter, SearchHit,
};
use datalib_unified_grid_and_search_index::kind_columns::RowValue;
use datalib_unified_grid_and_search_index::query::{parse_query, ParsedQuery, Semantic};
use datalib_unified_grid_and_search_index::repo::{DocRow, DynIndexRepo, EdgeRowOut, MatchingRows};
use datalib_unified_grid_and_search_index::search::SearchRow;
use datalib_unified_grid_and_search_index::sort::{newest_first_by_date, Sort};
use datalib_unified_grid_and_search_index::view;
use serde::{Deserialize, Serialize};

/// The step protocol's data-root variable, which the gateway sets for every
/// applet it starts.
const DATA_ROOT_ENV: &str = datalib_step_protocol::env::DATALIB_DAG_DATA_ROOT;

/// Everything the handlers need, cloned per request.
#[derive(Clone)]
struct Index {
    /// The data root, for resolving a document's on-disk neighbours.
    root: Arc<PathBuf>,
    /// The grid index. Read-only: the `unified_grid_and_search_index` step is its only
    /// writer, so holding it open across a sync is safe.
    repo: DynIndexRepo,
    /// Embeds a Meaning search's text in this process, with the model the
    /// search index's vectors were made with.
    local_embedder: Arc<local_embedder::LocalEmbedder>,
    /// Every chunk's vector in the search index, kept across searches.
    held_vectors: Arc<datalib_unified_grid_and_search_index::search_index::HeldVectors>,
    /// How many of the index's rows hold each word searched for so far.
    word_counts: datalib_search_index::WordCounts,
    results: Arc<results::ResultCache>,
    keyed: Arc<tokio::sync::Mutex<results::KeyedCache>>,
    /// The sources the grid holds, and the commit they were read at.
    grid_sources: Arc<tokio::sync::Mutex<Option<GridSources>>>,
    /// Turns for `/sql`'s queries, [`sql::AT_ONCE`] at a time.
    sql_slots: Arc<tokio::sync::Semaphore>,
}

type GridSources = (Option<String>, Arc<Vec<String>>);

impl Index {
    /// `deadline` is how long one search may wait on the embedder.
    async fn open(
        root: PathBuf,
        models: models::ModelGate,
        deadline: std::time::Duration,
    ) -> Result<Index> {
        let root = Arc::new(root);
        let repo = datalib_unified_grid_and_search_index::dolt_repo::DoltRepo::open(root.clone())
            .await
            .with_context(|| format!("open the grid index under {}", root.display()))?;
        let models: Arc<dyn models::VerifiedModels> = Arc::new(models);
        Ok(Index {
            local_embedder: Arc::new(local_embedder::LocalEmbedder::new(
                root.clone(),
                models,
                deadline,
            )),
            held_vectors: Arc::default(),
            word_counts: Default::default(),
            results: Arc::new(results::ResultCache::default()),
            keyed: Arc::default(),
            grid_sources: Arc::default(),
            sql_slots: Arc::new(tokio::sync::Semaphore::new(sql::AT_ONCE)),
            repo: Arc::new(repo),
            root,
        })
    }
}

/// One search, answered exactly as `/search` answers it, with no server:
/// `datalib-applet search`.
pub fn search_once(root: PathBuf, p: SearchParams) -> Result<SearchResponse> {
    // A mistyped root would otherwise answer an empty index: no rows, as
    // if nothing matched.
    let grid = datalib_runtime::layout::grid_index_db(&root);
    anyhow::ensure!(
        grid.exists(),
        "{} has no grid index (no {}): is it a data root, and has a sync built its index?",
        root.display(),
        grid.display()
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    rt.block_on(async move {
        let s = if embeds(&parse_query(p.q.as_deref().unwrap_or_default())) {
            open_with_models_verified(root, datalib_embedding_models::models_dir()?).await?
        } else {
            let models = models::ModelGate::new(&root, datalib_embedding_models::models_dir());
            Index::open(root, models, ONE_SEARCH_DEADLINE).await?
        };
        Ok(answer_search(&s, p).await)
    })
}

pub use library_tree::Contents as TreeContents;

/// The Library tree over `root`, every level opened as the app opens it,
/// with what each place holds: `datalib-applet tree`.
pub fn tree_once(root: PathBuf, contents: TreeContents) -> Result<String> {
    let grid = datalib_runtime::layout::grid_index_db(&root);
    anyhow::ensure!(
        grid.exists(),
        "{} has no grid index (no {}): is it a data root, and has a sync built its index?",
        root.display(),
        grid.display()
    );
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    rt.block_on(async move {
        let models = models::ModelGate::new(&root, datalib_embedding_models::models_dir());
        let s = Index::open(root, models, ONE_SEARCH_DEADLINE).await?;
        let config = columns::Sources::read(&s.root);
        library_tree::text(&s, &config, contents).await
    })
}

/// An [`Index`] for a caller with no server warming its models: the
/// embedding model verified first, on a thread of its own, and the search
/// given a cold start's budget rather than a served request's.
///
/// Nothing warms the model for a one-off search, so one that embeds its
/// text waits for it here, however long its first hash takes, rather
/// than at the embedder's deadline. The tests open this way too, so they
/// cannot drift from what the applet does: a test that built the gate
/// itself and left it `Idle` would make its *first search* the thing that
/// verified a 300 MB model inside `EMBED_DEADLINE`.
async fn open_with_models_verified(root: PathBuf, models_dir: PathBuf) -> Result<Index> {
    let models = models::ModelGate::new(&root, Ok(models_dir));
    let gate = models.clone();
    tokio::task::spawn_blocking(move || gate.provision_now())
        .await
        .context("provision the embedding model")?;
    Index::open(root, models, ONE_SEARCH_DEADLINE).await
}

/// How long a served search waits for the embedding model to be verified:
/// under the gateway's 30 s (`APPLET_READ_TIMEOUT` in datalib-http), so a
/// model still on its way costs this search an error naming it rather than
/// a bare proxy timeout.
const EMBED_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// How long `search_once` waits for the embedding model. No gateway's proxy
/// timeout to stay under, and every one starts cold.
const ONE_SEARCH_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

/// Whether answering free text runs the embedding model. Fields and
/// words read tables, so `semantic:off` needs none.
fn embeds(parsed: &ParsedQuery) -> bool {
    !parsed.free_text.is_empty() && parsed.semantic != Semantic::Off
}

pub fn serve(socket: PathBuf, params: &serde_json::Value, read_only: bool) -> Result<()> {
    let params = warm::Params::from_json(params)?;
    let root = std::env::var_os(DATA_ROOT_ENV)
        .map(PathBuf::from)
        .with_context(|| {
            format!(
                "{DATA_ROOT_ENV} is not set. The gateway sets it to the data root; \
                 to run this by hand, set it yourself"
            )
        })?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("build tokio runtime")?;
    rt.block_on(async move {
        // Warm the model before the first search rather than during it.
        let models = models::ModelGate::new(&root, datalib_embedding_models::models_dir());
        models.warm();
        let state = Index::open(root, models.clone(), EMBED_DEADLINE).await?;
        tokio::spawn(warm::keep_warm(state.clone(), models, params));
        let listener = datalib_applet_socket::listen(&socket)
            .with_context(|| format!("listen on {}", socket.display()))?;
        // Outermost, so every route is behind it, `/health` included.
        // Everything here but `/sql`, which runs any statement a caller
        // writes. The rest change nothing.
        let gate = Arc::new(crate::gate::Gate::from_env(read_only, {
            use crate::route_list::Verb::{Get, Post};
            vec![
                (Get, "/health"),
                (Get, "/search"),
                (Get, "/search/groups"),
                (Get, "/search/keys"),
                (Get, "/search/values"),
                (Post, "/index_state"),
                (Get, "/docs"),
                (Post, "/people"),
                (Post, "/said_by_sources"),
                (Get, "/people/contacts"),
                (Get, "/people/unfiled"),
                (Get, "/cells/{z}/{x}/{y}"),
                (Get, "/embedding_map"),
                (Get, "/embedding_map/matches"),
                (Get, "/doc/{document_uuid}"),
                (Get, "/chat/{document_uuid}"),
                (Get, "/doc/{document_uuid}/quote"),
                (Get, "/node/{uuid}"),
                (Get, "/tracks/{document_uuid}"),
                (Get, "/library/children"),
                (Get, "/library/node"),
                (Post, "/library/nodes"),
                (Get, "/library/path"),
                (Get, "/sql/stores"),
            ]
        })?);
        let app = routes()
            .route(
                "/health",
                get(|| async { Json(serde_json::json!({"ok": true})) }),
            )
            .with_state(state)
            .layer(middleware::from_fn_with_state(
                gate.clone(),
                crate::gate::require_gateway,
            ));
        tracing::info!(socket = %socket.display(), "listening");
        // There was nothing to write first, so binding is all this one
        // owes before the gateway may look.
        crate::print_ready(&gate);
        axum::serve(listener, app).await.context("serve")
    })
}

/// Every route the applet answers, without the gateway check `run` puts
/// in front of them.
fn routes() -> Router<Index> {
    Router::new()
        .route("/search", get(search_handler))
        .route("/search/groups", get(groups_handler))
        .route("/search/keys", get(search_keys))
        .route("/search/values", get(search_values))
        .route("/index_state", post(index_state))
        .route("/docs", get(list_docs))
        .route("/people", post(people))
        .route("/said_by_sources", post(said_by_sources))
        .route("/people/contacts", get(people_list::contact_counts))
        .route("/people/unfiled", get(people_list::unfiled))
        .route("/cells/{z}/{x}/{y}", get(tiles::handler))
        .route("/embedding_map", get(map::handler))
        .route("/embedding_map/matches", get(map::matches_handler))
        .route("/doc/{document_uuid}", get(document))
        // The route's first name, which agents and scripts were taught.
        .route("/chat/{document_uuid}", get(document))
        .route("/doc/{document_uuid}/quote", get(quoted_at::handler))
        .route("/node/{uuid}", get(places::node_handler))
        .route("/tracks/{document_uuid}", get(tracks::handler))
        .route("/library/children", get(library::handler))
        .route("/library/node", get(library::node_handler))
        .route("/library/nodes", post(library::nodes_handler))
        .route("/library/path", get(library::path_handler))
        .route("/library/above", post(nodes_above))
        .route("/sql", post(sql::handler))
        .route("/sql/stores", get(sql::stores_handler))
}

#[derive(Debug, Deserialize)]
pub struct SearchParams {
    pub q: Option<String>,
    pub limit: Option<usize>,
    /// Where this page starts in the search's rows: the `next_offset` a
    /// previous page answered with. None is the first page.
    pub offset: Option<usize>,
    /// A grid column and direction, `created_at:desc` (see
    /// `datalib_unified_grid_and_search_index::sort`). None is newest first, or the search's rank
    /// for free text.
    pub sort: Option<String>,
    /// A row's uuid the page must reach, however far past `offset` it is:
    /// see `results::reaching`.
    pub through: Option<String>,
    /// Record ids as a JSON array: the answer says which of them are among
    /// the search's rows, wherever they fall (`SearchResponse::among`).
    pub among: Option<String>,
    /// The group whose rows to list, as `[[column, value], …]` (see
    /// `grouping`); none for the whole search.
    pub within: Option<String>,
    /// A search once had an answer per tab. It has one now, so a script
    /// still naming a tab is refused, not given a different list quietly.
    pub tab: Option<String>,
    /// For measuring the search (`scripts/search_eval.py`): also answer
    /// each ranking that was fused, its first this many documents.
    pub rankings: Option<usize>,
}

const TAB_IS_GONE: &str = "`tab` is gone: a search has one answer, every way of matching merged. \
                           Write `semantic:off` in the query to leave out search by meaning";

/// Which part of a search one request asks for.
struct PageSpec<'a> {
    sort: &'a [Sort],
    within: &'a [Within],
    offset: usize,
    limit: usize,
    through: Option<&'a str>,
    among: &'a [String],
}

#[derive(Debug, Serialize)]
pub struct SearchResponse {
    pub query_echo: serde_json::Value,
    /// The columns the rows carry, typed — see `datalib_columns`.
    pub columns: Vec<datalib_columns::ColumnSpec>,
    /// The field of a row that names it.
    pub row_key: &'static str,
    pub rows: Vec<SearchRow>,
    /// Every row the search holds, not just this page's.
    pub total: u64,
    /// The offset of the next page, or None when this one reaches the end.
    pub next_offset: Option<usize>,
    /// Where now falls in an order newest first by a date: how many rows
    /// are still to come, a calendar's meetings ahead. The grid opens
    /// below them. On the first page only; None for any other order or
    /// for free text.
    pub now_at: Option<usize>,
    /// The commit the search was read at. A later page answered at another
    /// one means the index moved in between, and what the client holds
    /// should be read again.
    pub at: Option<String>,
    /// Backend-side errors the user should know about even though we
    /// returned 200, where a swallowed error would otherwise leave the
    /// UI staring at an empty grid with no signal. The UI surfaces
    /// these as toasts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// The grid index is in another shape until an upgrade has rebuilt it,
    /// which is what `errors` says.
    pub not_now: bool,
    /// Why the query cannot be read as typed — an unknown key, a word a
    /// closed key does not take. Often a filter not finished yet, so the
    /// UI keeps what it showed and says why beside the bar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
    /// Which of the ids the request named in `among` are among the
    /// search's rows; absent when it named none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub among: Option<Vec<String>>,
    /// Each ranking the search fused, when the request asked for them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rankings: Option<Rankings>,
}

/// The rankings a free-text search fuses, each as it was before fusion.
#[derive(Debug, Serialize)]
pub struct Rankings {
    pub words: Vec<InRanking>,
    pub text: Vec<InRanking>,
    pub pictures: Vec<InRanking>,
}

/// One document of one ranking: its place there (1 is first), the score
/// that ranking gave it, and for words, which of its queries found it.
#[derive(Debug, Serialize)]
pub struct InRanking {
    pub document_uuid: String,
    pub rank: usize,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<datalib_unified_grid_and_search_index::hits::WordsTier>,
}

fn ranked_of(ranking: Ranking, n: usize) -> Vec<InRanking> {
    ranking
        .into_iter()
        .take(n)
        .enumerate()
        .map(|(i, (document_uuid, hit))| InRanking {
            rank: i + 1,
            score: hit.score,
            words: hit.words,
            document_uuid,
        })
        .collect()
}

/// Each ranking `fused_ranking` fuses, its first `n` documents.
async fn rankings_of(s: &Index, parsed: &ParsedQuery, n: usize) -> Result<Rankings, SearchFailure> {
    let (words, meaning) = tokio::join!(words_ranking(s, parsed), meaning_ranking(s, parsed));
    let Meaning { text, pictures } = meaning?;
    Ok(Rankings {
        words: ranked_of(words?, n),
        text: ranked_of(text, n),
        pictures: ranked_of(pictures, n),
    })
}

impl SearchResponse {
    /// A request the search could not read: no rows, and why.
    fn unread(errors: Vec<String>) -> Self {
        SearchResponse {
            query_echo: serde_json::json!({}),
            columns: columns::columns(),
            row_key: DatalibNodeColumn::Uuid.as_str(),
            rows: Vec::new(),
            total: 0,
            next_offset: None,
            now_at: None,
            at: None,
            errors,
            not_now: false,
            refused: Vec::new(),
            among: None,
            rankings: None,
        }
    }
}

/// Response shape for `/applet/unified_grid_and_search_index/doc/{document_uuid}`:
/// the rendered markdown, which holds no front matter, as one `body` or, asked
/// with `?pieces=true`, as the renderer's `pieces`, each message its own.
/// Per-message scrolling uses the `<div id="m-{uuid}" data-section-uuid="…">`
/// wrappers the renderer draws.
#[derive(Debug, Serialize)]
pub struct DocumentResponse {
    pub document_uuid: String,
    pub name: Option<String>,
    /// The nodes above the document, top first: its channel and
    /// workspace, its project and organization, its folders.
    pub above: Vec<datalib_unified_grid_and_search_index::search::AboveNode>,
    pub created_at: Option<String>,
    pub source_label: Option<String>,
    pub source_url: Option<String>,
    /// The configured source this document came from, as the grid's
    /// Source column shows it. `None` when no node points at it.
    pub source_ref: Option<Identity>,
    /// The picture the document is, where it is one (`datalib:photo/…`):
    /// such a document has no page, so it has no markdown and the UI draws
    /// it from the applet that serves the name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The markdown, unless `pieces` was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The markdown as the renderer's pieces in order, each fold a node
    /// around the pieces it holds, so the UI renders each message as a
    /// fragment of its own; only when asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pieces: Option<Vec<Node>>,
    /// Asked for a page: the cursor to ask `before=` for the page above
    /// it, or null when it starts the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    /// Asked for a page: the cursor to ask `after=` for the page below it,
    /// or null when it ends the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    /// The commit of the render store the document was read at. A cursor
    /// is good for this version; a page read at another may not line up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The problems filed in this document, errors first. Drawn above the
    /// body.
    pub problems: Vec<problems::DocProblem>,
    /// Anything the applet could not read while answering; the document
    /// still opens.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
    /// Outgoing edges from this markdown. The UI uses this to render
    /// the "outgoing destinations" list at the top of the doc preview
    /// AND to resolve `<span data-edge-id>` clicks inside the body to
    /// their destinations. Empty for documents with no edges (or for
    /// data roots without an `edges` table).
    pub outgoing_edges: Vec<EdgeRowOut>,
}

async fn search_handler(
    State(s): State<Index>,
    Query(p): Query<SearchParams>,
) -> Json<SearchResponse> {
    Json(answer_search(&s, p).await)
}

/// `/search`'s answer, which `datalib-applet search` prints as it is.
async fn answer_search(s: &Index, p: SearchParams) -> SearchResponse {
    let q = p.q.unwrap_or_default();
    let parsed = parse_query(&q);
    let refused = |why| SearchResponse {
        refused: vec![why],
        ..SearchResponse::unread(Vec::new())
    };
    if p.tab.is_some() {
        return refused(TAB_IS_GONE.to_string());
    }
    if let Some(why) = parsed.refusal() {
        return refused(why);
    }
    let (parsed, q) = match with_people(s, &q, parsed).await {
        Ok(read) => read,
        Err(unread) => return refused(unread.why()),
    };
    let limit = p.limit.unwrap_or(200).min(results::MAX_PAGE);
    let mut errors: Vec<String> = Vec::new();
    let sort = match p.sort.as_deref().map(view::order::<GridColumn>).transpose() {
        Ok(sort) => sort.unwrap_or_default(),
        Err(e) => {
            errors.push(format!("{e}; showing the default order"));
            Vec::new()
        }
    };
    // Structured terms alone are a SQL filter; free text is ranked within
    // the rows they leave (`ranked`). A ranking failure is the answer —
    // `query_echo.search_error`, no rows — not a quieter search in its place.
    // No index yet is not a failure: `search_index_missing`, and no rows.
    let mut search_error: Option<String> = None;
    let mut search_index_missing = false;
    let offset = p.offset.unwrap_or(0);
    let through = p.through.as_deref();
    let within = match p
        .within
        .as_deref()
        .map(grouping::parse_within::<GridColumn>)
        .transpose()
    {
        Ok(within) => within.unwrap_or_default(),
        Err(e) => {
            errors.push(e);
            return SearchResponse::unread(errors);
        }
    };
    let among = match p.among.as_deref().map(serde_json::from_str::<Vec<String>>) {
        None => Vec::new(),
        Some(Ok(ids)) => ids,
        Some(Err(e)) => {
            errors.push(format!("`among` is not a JSON array of ids: {e}"));
            return SearchResponse::unread(errors);
        }
    };
    let spec = PageSpec {
        sort: &sort,
        within: &within,
        offset,
        limit,
        through,
        among: &among,
    };
    let answered = search_page(s, &q, &parsed, spec).await;
    let read = answered.is_ok();
    let not_now = matches!(answered, Err(SearchFailure::OtherShape(_)));
    let page = match answered {
        Ok(page) => page,
        Err(SearchFailure::NoIndex) => {
            search_index_missing = true;
            Page::default()
        }
        Err(SearchFailure::Ranking(e)) => {
            tracing::error!(query = %q, error = %e, "a free-text search failed to rank");
            search_error = Some(e);
            Page::default()
        }
        Err(SearchFailure::OtherShape(e)) => {
            tracing::info!(query = %q, error = %e, "a structured search was refused: the grid index is in another shape");
            errors.push(format!("structured search: {e}"));
            Page::default()
        }
        Err(SearchFailure::Index(e)) => {
            let msg = format!("structured search: {e}");
            tracing::error!(query = %q, error = %e, "a structured search failed");
            errors.push(msg);
            Page::default()
        }
    };
    let now_at = match newest_first_by_date(&sort) {
        Some(column) if read && offset == 0 && parsed.free_text.is_empty() => {
            let listed: Vec<&str> = page.list.iter().map(|e| e.uuid.as_str()).collect();
            match s.repo.count_after(&listed, column, &now_utc()).await {
                Ok(n) => Some(n),
                Err(e) => {
                    errors.push(format!("find where now falls: {e}"));
                    None
                }
            }
        }
        _ => None,
    };
    let rankings = match p.rankings {
        Some(n) if read && !parsed.free_text.is_empty() => match rankings_of(s, &parsed, n).await {
            Ok(r) => Some(r),
            Err(e) => {
                errors.push(format!("list the rankings: {e}"));
                None
            }
        },
        _ => None,
    };
    let mut rows = page.rows;
    // The names and marks the config gives each source, read per
    // request: a rename lands on the next search, with no re-index.
    let sources = columns::Sources::read(&s.root);
    for row in &mut rows {
        sources.resolve(row);
        row.link = link_of(row);
    }
    if let Err(why) = mutes::mark(&s.root, &mut rows).await {
        errors.push(why);
    }
    SearchResponse {
        columns: columns::columns(),
        row_key: DatalibNodeColumn::Uuid.as_str(),
        query_echo: serde_json::json!({
            "free_text": parsed.free_text,
            "semantic_cutoff": parsed.semantic.cutoff(),
            "search_error": search_error,
            "search_index_missing": search_index_missing,
            "partial": page.partial,
        }),
        rows,
        total: page.list.len() as u64,
        next_offset: page.next_offset,
        now_at,
        at: page.at,
        errors,
        not_now,
        refused: Vec::new(),
        among: page.among,
        rankings,
    }
}

/// Pins what the search counts as now. The e2e suite sets it past its
/// fixture, which is dated in the 2360s; nothing else does.
const SEARCH_NOW_ENV: &str = "DATALIB_SEARCH_NOW";

/// Now, in the stamps' own form: UTC, `…Z`, to the microsecond.
fn now_utc() -> String {
    let clock = || datalib_time::IsoOffsetTimestamp::now_local().to_utc_micros();
    let Ok(pinned) = std::env::var(SEARCH_NOW_ENV) else {
        return clock();
    };
    match datalib_time::parse_strict(&pinned) {
        Ok(t) => t.to_utc_micros(),
        Err(e) => {
            tracing::error!(%pinned, error = %e, "{SEARCH_NOW_ENV} is not an RFC 3339 instant; using the clock");
            clock()
        }
    }
}

/// The row's name, for a row in a page: the page opens at it.
fn link_of(row: &SearchRow) -> Option<String> {
    row.document_uuid.as_ref()?;
    Some(datalib_uri::Name::node(&row.uuid).write())
}

/// Why `answer` is not the search that was asked for, one reason a line:
/// what a script reading it must not take for "nothing matched".
pub fn unanswered(answer: &SearchResponse) -> Vec<String> {
    let echo = &answer.query_echo;
    let mut why: Vec<String> = answer
        .refused
        .iter()
        .map(|r| format!("refused: {r}"))
        .collect();
    why.extend(answer.errors.iter().cloned());
    if let Some(e) = echo["search_error"].as_str() {
        why.push(format!("the search could not rank the free text: {e}"));
    }
    if let Some(e) = echo["partial"].as_str() {
        why.push(e.to_string());
    }
    if echo["search_index_missing"].as_bool() == Some(true) {
        why.push(
            "this root has no search index yet, so free text finds nothing: a source's \
             words are searchable once `unified_grid_and_search_index` has run after its render"
                .to_string(),
        );
    }
    why
}

#[derive(Debug, Deserialize)]
pub struct GroupParams {
    pub q: Option<String>,
    /// The grid columns to group by, outermost first: `source_ref,kind`.
    pub by: String,
}

#[derive(Debug, Default, Serialize)]
pub struct GroupsResponse {
    pub groups: Vec<GroupOut>,
    /// More groups than one answer carries: the rest are left out.
    pub truncated: bool,
    pub at: Option<String>,
    /// Free text the search could not rank: no groups, and why.
    pub search_error: Option<String>,
    /// Free text before the first sync has built a search index: no groups.
    pub search_index_missing: bool,
    pub errors: Vec<String>,
    /// As on `/search`.
    pub not_now: bool,
    /// As on `/search`: why the query cannot be read as typed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct GroupOut {
    /// The group's value in each grouped column, as `within=` spells it
    /// back.
    pub values: Vec<Option<String>>,
    pub count: u64,
    /// One of the group's rows, which its labels are read from: its
    /// newest, but in a count of problems by what only a problem has.
    pub sample: SearchRow,
}

/// `GET /search/groups?q=…&by=…` — the groups a search falls into, every
/// one with its count, in no order: the grid orders them. A group's rows
/// are `/search?…&within=…`.
async fn groups_handler(
    State(s): State<Index>,
    Query(p): Query<GroupParams>,
) -> Json<GroupsResponse> {
    let q = p.q.unwrap_or_default();
    let parsed = parse_query(&q);
    let mut out = GroupsResponse::default();
    if let Some(why) = parsed.refusal() {
        out.refused.push(why);
        return Json(out);
    }
    let (parsed, q) = match with_people(&s, &q, parsed).await {
        Ok(read) => read,
        Err(unread) => {
            out.refused.push(unread.why());
            return Json(out);
        }
    };
    let by = match grouping::parse_by::<GridColumn>(&p.by) {
        Ok(by) => by,
        Err(e) => {
            out.errors.push(e);
            return Json(out);
        }
    };
    let answered = group_list(&s, &q, &parsed, &by).await;
    out.not_now = matches!(answered, Err(SearchFailure::OtherShape(_)));
    match answered {
        Ok(grouping) => {
            let sources = columns::Sources::read(&s.root);
            out.truncated = grouping.truncated;
            out.at = grouping.at;
            out.groups = grouping
                .groups
                .into_iter()
                .map(|g| {
                    let mut sample = g.sample;
                    sources.resolve(&mut sample);
                    sample.link = link_of(&sample);
                    GroupOut {
                        values: g.values,
                        count: g.count,
                        sample,
                    }
                })
                .collect();
        }
        Err(SearchFailure::NoIndex) => out.search_index_missing = true,
        Err(SearchFailure::Ranking(e)) => out.search_error = Some(e),
        Err(SearchFailure::Index(e) | SearchFailure::OtherShape(e)) => {
            out.errors.push(format!("group the search: {e}"))
        }
    }
    Json(out)
}

/// The groups of a search: of the rows its ranking shows for free text, as
/// a page of one group is cut ([`search_results`]), else of every row its
/// structured terms match.
async fn group_list(
    s: &Index,
    q: &str,
    parsed: &ParsedQuery,
    by: &[RowValue<DatalibNodeColumn>],
) -> Result<datalib_unified_grid_and_search_index::group::Grouping, SearchFailure> {
    if parsed.free_text.is_empty() {
        return s.repo.group_counts(parsed, by, None).await.map_err(index);
    }
    let head = s.repo.head().await.map_err(index)?;
    let ranked = ranked(s, q, parsed, head, vectors_stamp(s, parsed))
        .await?
        .list;
    let rows: Vec<String> = ranked.iter().map(|e| e.uuid.clone()).collect();
    s.repo
        .group_counts(&parse_query(""), by, Some(&rows))
        .await
        .map_err(index)
}

#[derive(Debug)]
enum SearchFailure {
    /// No sync has built the search index yet, so free text has nothing to
    /// search. A state to show, not an error.
    NoIndex,
    Ranking(String),
    Index(String),
    /// The grid index is in another shape, as it is until the index step
    /// an upgrade runs has built it again; why, in the refusal's words.
    OtherShape(String),
}

impl std::fmt::Display for SearchFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SearchFailure::NoIndex => f.write_str("no search index yet"),
            SearchFailure::Ranking(e) | SearchFailure::Index(e) | SearchFailure::OtherShape(e) => {
                f.write_str(e)
            }
        }
    }
}

fn index(e: datalib_core::repo::RepoError) -> SearchFailure {
    match e {
        datalib_core::repo::RepoError::OtherShape(refused) => {
            SearchFailure::OtherShape(refused.to_string())
        }
        e => SearchFailure::Index(e.to_string()),
    }
}

#[derive(Default)]
struct Page {
    rows: Vec<SearchRow>,
    /// Every row of the search in order, which the page is a slice of.
    list: Arc<Vec<results::Entry>>,
    next_offset: Option<usize>,
    at: Option<String>,
    /// What part of the search could not answer, when the rest did.
    partial: Option<String>,
    among: Option<Vec<String>>,
}

/// One page of the search, with the search's score and matched words on each
/// row it ranked.
async fn search_page(
    s: &Index,
    q: &str,
    parsed: &ParsedQuery,
    spec: PageSpec<'_>,
) -> Result<Page, SearchFailure> {
    let (list, at, partial) = search_results(s, q, parsed, spec.sort, spec.within).await?;
    let limit = results::reaching(&list, spec.offset, spec.limit, spec.through);
    let (rows, next_offset) = page_rows(s, parsed, &list, spec.offset, limit).await?;
    let among = (!spec.among.is_empty()).then(|| results::among(&list, spec.among));
    Ok(Page {
        rows,
        list,
        next_offset,
        at,
        partial,
        among,
    })
}

/// The `limit` rows of `list` from `offset`, each showing what matched, and
/// where the next page starts.
async fn page_rows(
    s: &Index,
    parsed: &ParsedQuery,
    list: &[results::Entry],
    offset: usize,
    limit: usize,
) -> Result<(Vec<SearchRow>, Option<usize>), SearchFailure> {
    let (entries, next_offset) = results::page(list, offset, limit);
    quote(s, parsed, entries).await?;
    let uuids: Vec<String> = entries.iter().map(|e| e.uuid.clone()).collect();
    let mut rows = s.repo.rows_by_uuids(&uuids).await.map_err(index)?;
    let hits: std::collections::HashMap<&str, &results::Hit> = entries
        .iter()
        .filter_map(|e| Some((e.uuid.as_str(), e.hit.as_deref()?)))
        .collect();
    for row in &mut rows {
        if let Some(hit) = hits.get(row.uuid.as_str()) {
            show_hit(row, hit.score, hit.quoted.get());
        }
    }
    Ok((rows, next_offset))
}

/// the search's score, and the words the hit matched in place of the row's
/// opening words. A hit that showed nothing readable keeps the preview.
fn show_hit(row: &mut SearchRow, score: f64, quoted: Option<&results::Quoted>) {
    row.score = Some(score);
    if let Some(quoted) = quoted.filter(|q| !q.words.is_empty()) {
        row.snippet = quoted.words.clone();
        row.quoted_at = quoted.at.as_deref().cloned();
    }
}

/// Reads what each of `entries`' hits quotes, of those no page has shown
/// yet: the one thing a search reads of its documents, and only for a page.
/// A long agent session is megabytes, and a common word is in a hundred
/// thousand documents.
async fn quote(
    s: &Index,
    parsed: &ParsedQuery,
    entries: &[results::Entry],
) -> Result<(), SearchFailure> {
    let todo: Vec<(String, Arc<results::Hit>)> = entries
        .iter()
        .filter_map(|e| Some((e.uuid.clone(), e.hit.clone()?)))
        .filter(|(_, hit)| hit.quoted.get().is_none())
        .collect();
    if todo.is_empty() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let documents: Vec<String> = todo.iter().map(|(_, hit)| hit.document.clone()).collect();
    let kept_in = s.repo.document_stores(&documents).await.map_err(index)?;
    let sources = kept_in.values().map(|kept| kept.source_id.as_str());
    let names = s
        .repo
        .indexed_names(&sources.collect())
        .await
        .map_err(index)?;
    let quoter = Quoter::new(&parsed.free_text);
    let quoting = todo.len();
    let root = (*s.root).clone();
    tokio::task::spawn_blocking(datalib_sql_work::with_count(move || {
        let wanted: Vec<(String, stored_text::Wanted)> = todo
            .iter()
            .map(|(_, hit)| (hit.document.clone(), stored_text::Wanted::by(&hit.quote)))
            .collect();
        // A store that will not read leaves the hits unquoted, not lost.
        let texts = stored_text::quoted_texts(&root, &kept_in, names, &wanted).unwrap_or_else(|e| {
            tracing::warn!(error = %format!("{e:#}"), "could not read what a page quotes; quoting none");
            Default::default()
        });
        for (row, hit) in todo {
            let says = texts.get(&hit.document);
            let quoted = says.map(|says| quoted(&quoter, &row, &hit.quote, says));
            let quoted = quoted.unwrap_or_default();
            // Another page may have read it first, from the same item.
            let _ = hit.quoted.set(quoted);
        }
    }))
    .await
    .map_err(|e| SearchFailure::Ranking(format!("quoting a page's hits: {e}")))?;
    tracing::info!(
        quoting,
        read_ms = started.elapsed().as_millis() as u64,
        "quoted a page's hits"
    );
    Ok(())
}

/// What `row` shows of `says`, the text `quote` names.
fn quoted(quoter: &Quoter, row: &str, quote: &Quote, says: &stored_text::Says) -> results::Quoted {
    let chunk = says.chunk.as_deref();
    let in_item = |item: &&str| chunk.is_none_or(|chunk| quoter.better_in_item(item, chunk));
    match (says.item.as_deref().filter(in_item), chunk) {
        (Some(item), _) => {
            let node = quote.item().unwrap_or(row);
            let from = quoter.item_from(item);
            quoted_at::quoted(item, from, node, None, node != row)
        }
        (None, Some(chunk)) => {
            let from = quoter.passage_from(chunk);
            let Some(passage) = quote.passage() else {
                return results::Quoted::default();
            };
            let below = passage.chunk.start > 0;
            quoted_at::quoted(chunk, from, &passage.node, Some(passage.chunk), below)
        }
        (None, None) => results::Quoted::default(),
    }
}

/// The search's rows in order, from the cache when this query, sort and
/// group were listed at the index's current commit, and that commit.
async fn search_results(
    s: &Index,
    q: &str,
    parsed: &ParsedQuery,
    sort: &[Sort],
    within: &[Within],
) -> Result<(Arc<Vec<results::Entry>>, Option<String>, Option<String>), SearchFailure> {
    let key = results::Key {
        q: q.to_string(),
        sort: sort.to_vec(),
        within: within.to_vec(),
        at: s.repo.head().await.map_err(index)?,
        vectors: vectors_stamp(s, parsed),
    };
    if let Some(list) = s.results.get(&key) {
        return Ok((list, key.at, None));
    }
    let mut partial = None;
    let (list, at, keep) = if parsed.free_text.is_empty() {
        let listing = s
            .repo
            .ordered_uuids(parsed, sort, within)
            .await
            .map_err(index)?;
        let list: Vec<results::Entry> = listing
            .uuids
            .into_iter()
            .map(results::Entry::listed)
            .collect();
        (list, listing.at, true)
    } else {
        let answer = ranked(s, q, parsed, key.at.clone(), key.vectors.clone()).await?;
        partial = answer.partial;
        let keep = answer.keep;
        let ranked = answer.list;
        if sort.is_empty() && within.is_empty() {
            return Ok((ranked, answer.at, partial));
        }
        // The rows are the filters' already: they are only ordered.
        let uuids: Vec<String> = ranked.iter().map(|e| e.uuid.clone()).collect();
        let listing = s
            .repo
            .filter_uuids(&parse_query(""), &uuids, sort, within)
            .await
            .map_err(index)?;
        let found: std::collections::HashMap<&str, &results::Entry> =
            ranked.iter().map(|e| (e.uuid.as_str(), e)).collect();
        let list: Vec<results::Entry> = listing
            .uuids
            .iter()
            .filter_map(|uuid| found.get(uuid.as_str()).map(|e| (*e).clone()))
            .collect();
        (list, listing.at, keep)
    };
    let list = Arc::new(list);
    // Filed under the commit it was actually read at, which is the key's
    // unless a seal landed between the two reads.
    if keep {
        s.results.put(
            results::Key {
                at: at.clone(),
                ..key
            },
            list.clone(),
        );
    }
    Ok((list, at, partial))
}

/// The inference cache's file now, for a search with free text to rank by
/// meaning; `None` for one with none, which reads no vector.
fn vectors_stamp(s: &Index, parsed: &ParsedQuery) -> Option<IndexStamp> {
    (!parsed.free_text.is_empty())
        .then(|| IndexStamp::of(&datalib_runtime::layout::inference_cache_db(&s.root)))
}

/// A free-text search's ranked list, with the commit it was read at, whether
/// it may be kept, and what part of the search could not answer.
struct Ranked {
    list: Arc<Vec<results::Entry>>,
    at: Option<String>,
    keep: bool,
    partial: Option<String>,
}

/// The ranking of a free-text search, narrowed to its structured terms:
/// the list every sort and group of it is cut from, so it is ranked once
/// per search and commit rather than once per group.
/// With the commit it was read at, and whether it may be cached: a
/// ranking one of whose parts failed is not, so the next search ranks
/// again.
async fn ranked(
    s: &Index,
    q: &str,
    parsed: &ParsedQuery,
    at: Option<String>,
    vectors: Option<IndexStamp>,
) -> Result<Ranked, SearchFailure> {
    let key = results::Key {
        q: q.to_string(),
        sort: Vec::new(),
        within: Vec::new(),
        at,
        vectors,
    };
    let cached = |list, at| Ranked {
        list,
        at,
        keep: true,
        partial: None,
    };
    if let Some(list) = s.results.get(&key) {
        return Ok(cached(list, key.at));
    }
    let _turn = s.results.turn(&key).await;
    if let Some(list) = s.results.get(&key) {
        return Ok(cached(list, key.at));
    }
    let answer = fused_ranking(s, parsed).await?;
    let at = key.at.clone();
    // A part that failed may answer next time: answer without it, and ask
    // again.
    let keep = answer.partial.is_none();
    let list = Arc::new(landed(s, parsed, answer.ranking).await?);
    if keep {
        s.results.put(
            results::Key {
                at: at.clone(),
                ..key
            },
            list.clone(),
        );
    }
    Ok(Ranked {
        list,
        at,
        keep,
        partial: answer.partial,
    })
}

/// `ranking` as a search's list: each document at the row its hit lands on.
async fn landed(
    s: &Index,
    parsed: &ParsedQuery,
    ranking: Ranking,
) -> Result<Vec<results::Entry>, SearchFailure> {
    let keyed = keyed(s, parsed).await?;
    let documents_only = parsed.documents() == Some(true);
    if let Some(keyed) = keyed {
        return Ok(ranking
            .into_iter()
            .filter_map(|(document, hit)| {
                let at = land(&document, &hit, Some(keyed.get(&document)?), documents_only);
                Some(results::Entry::found(document, hit.score, at))
            })
            .collect());
    }
    // What filters keep was read from the grid. With none, a hit may name a
    // row the grid lacks: a message gone from it leaves its document.
    let mut at: Vec<Landed> = ranking
        .iter()
        .map(|(document, hit)| land(document, hit, None, documents_only))
        .collect();
    let rows: Vec<String> = at.iter().map(|at| at.row.clone()).collect();
    let missing = s.repo.missing_rows(&rows).await.map_err(index)?;
    let mut reopened = Vec::new();
    for (at, (document, hit)) in at.iter_mut().zip(&ranking) {
        if missing.contains(&at.row) {
            *at = land(document, hit, Some(&Kept::Whole), documents_only);
            reopened.push(document.clone());
        }
    }
    let gone = s.repo.missing_rows(&reopened).await.map_err(index)?;
    if !gone.is_empty() {
        tracing::error!(hits = gone.len(), "hits resolved to no node");
    }
    Ok(ranking
        .into_iter()
        .zip(at)
        .filter(|(_, at)| !gone.contains(&at.row))
        .map(|((document, hit), at)| results::Entry::found(document, hit.score, at))
        .collect())
}

/// One ranking of a search's documents, best first, each with its hit.
type Ranking = Vec<datalib_unified_grid_and_search_index::search_index::DocumentHit>;

/// A search's one ranking: its words and, unless `semantic:off`, its
/// meaning, of the text and of the pictures, each within the rows the
/// search's filters keep, fused by reciprocal rank, one entry a document.
/// Every document found is in it: one cut to its best has lost the newest
/// by the time it is sorted by date.
///
/// A part that fails costs that part and says so, since the rest are still
/// true matches and search by meaning has a model to wait for: the first
/// sync of a source searched by meaning downloads it. With nothing else to
/// show, the failure is the answer.
async fn fused_ranking(s: &Index, parsed: &ParsedQuery) -> Result<Answer, SearchFailure> {
    let (words, meaning) = tokio::join!(words_ranking(s, parsed), meaning_ranking(s, parsed));
    let mut failed: Option<SearchFailure> = None;
    let mut part = |name: &str, answer: Result<Ranking, SearchFailure>| match answer {
        Ok(ranking) => ranking,
        Err(e) => {
            if matches!(e, SearchFailure::OtherShape(_)) {
                tracing::info!(part = name, error = %e, "part of a search was refused: the grid index is in another shape");
            } else {
                tracing::error!(part = name, error = %e, "part of a search could not answer");
            }
            failed.get_or_insert(e);
            Vec::new()
        }
    };
    let words = part("words", words);
    let meaning = match meaning {
        Ok(Meaning { text, pictures }) => nearest_first(text, pictures),
        Err(e) => part("meaning", Err(e)),
    };
    let rankings = [(FUSED_WEIGHT.words, words), (FUSED_WEIGHT.meaning, meaning)];
    let partial = match failed {
        Some(failure) if rankings.iter().all(|(_, r)| r.is_empty()) => return Err(failure),
        Some(failure @ (SearchFailure::Index(_) | SearchFailure::OtherShape(_))) => {
            return Err(failure)
        }
        Some(failure) => Some(format!(
            "Part of this search could not answer, so results may be missing: {failure}"
        )),
        None => None,
    };
    Ok(Answer {
        ranking: fuse(&rankings),
        partial,
    })
}

/// A ranking, and what part of the search could not answer.
struct Answer {
    ranking: Ranking,
    partial: Option<String>,
}

/// One ranking by meaning: each document once, at the nearer of its text
/// and its pictures, which one model embeds into one space. A tie goes to
/// the text.
fn nearest_first(text: Ranking, pictures: Ranking) -> Ranking {
    let mut both: Ranking = text.into_iter().chain(pictures).collect();
    both.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    both.retain(|(document, _)| seen.insert(document.clone()));
    both
}

/// How much each ranking counts when fused, and the `K` of
/// `weight / (K + rank)`: tuned on a private set of queries against one
/// real library (`docs/dev/search.md` §"How the rankings are fused").
struct FusedWeight {
    words: f64,
    meaning: f64,
    k: f64,
}

const FUSED_WEIGHT: FusedWeight = FusedWeight {
    words: 0.75,
    meaning: 1.0,
    k: 5.0,
};

/// Weighted reciprocal rank fusion, by document: a document scores the
/// sum, over the rankings it is in, of `weight / (K + rank)`, so one near
/// the top of two beats one at the top of one. It is shown with the hit of
/// the first ranking that found it, so put the most precise first, and a
/// tie keeps that order. The hit takes the chunk a later ranking by
/// meaning found of the same item.
fn fuse(rankings: &[(f64, Ranking)]) -> Ranking {
    let mut fused: Ranking = Vec::new();
    let mut at: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (weight, ranking) in rankings {
        for (rank, (doc, hit)) in ranking.iter().enumerate() {
            let score = weight / (FUSED_WEIGHT.k + (rank + 1) as f64);
            match at.get(doc.as_str()) {
                Some(&i) => {
                    let first = &mut fused[i].1;
                    first.score += score;
                    if first.passage.is_none() && first.item == hit.item {
                        first.passage = hit.passage.clone();
                    }
                }
                None => {
                    at.insert(doc, fused.len());
                    let hit = SearchHit {
                        score,
                        ..hit.clone()
                    };
                    fused.push((doc.clone(), hit));
                }
            }
        }
    }
    fused.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    fused
}

/// The words of every document, ranked by BM25 over the search index's
/// messages.
async fn words_ranking(s: &Index, parsed: &ParsedQuery) -> Result<Ranking, SearchFailure> {
    let keyed = keyed(s, parsed).await?;
    let scope = search_scope(s).await?;
    datalib_unified_grid_and_search_index::search_index::word_hits(
        &s.root,
        &parsed.free_text,
        Some(scope.as_slice()),
        keyed.as_deref(),
        &s.word_counts,
    )
    .await
    .map_err(|e| SearchFailure::Ranking(format!("the search index's words: {e:#}")))?
    .ok_or(SearchFailure::NoIndex)
}

/// The documents nearest the free text by cosine, scored here over the
/// stored vectors, down to the search's cutoff, and none with
/// `semantic:off`. Structured terms narrow the documents before any is
/// scored. The search index's vectors, with the query embedded here.
async fn meaning_ranking(s: &Index, parsed: &ParsedQuery) -> Result<Meaning, SearchFailure> {
    let Some(cutoff) = parsed.semantic.cutoff() else {
        return Ok(Meaning::default());
    };
    let text = parsed.free_text.clone();
    if text.trim().is_empty() {
        return Ok(Meaning::default());
    }
    search_index_nearest(s, parsed, text, cutoff).await
}

/// A search's rankings by meaning: of the documents' text, and of their
/// pictures. A picture is held to the text's cutoff: a caption is about
/// 0.73 from its own picture and 0.57 from others
/// (`datalib/backend/embedder/README.md`), on either side of it.
#[derive(Default)]
pub(super) struct Meaning {
    pub(super) text: Ranking,
    pub(super) pictures: Ranking,
}

fn embedding_failed(e: anyhow::Error) -> SearchFailure {
    SearchFailure::Ranking(format!("{e:#}"))
}

async fn search_index_nearest(
    s: &Index,
    parsed: &ParsedQuery,
    text: String,
    cutoff: f64,
) -> Result<Meaning, SearchFailure> {
    let started = std::time::Instant::now();
    let embedder = s.local_embedder.clone();
    let query = tokio::task::spawn_blocking(move || embedder.embed(&text))
        .await
        .map_err(|e| SearchFailure::Ranking(format!("query embedder task: {e}")))?
        .map_err(embedding_failed)?;
    let embedded = started.elapsed();
    let keyed = keyed(s, parsed).await?;
    let among = keyed.as_deref();
    let narrowed = started.elapsed();
    let scope = search_scope(s).await?;
    let held = &s.held_vectors;
    let scope = Some(scope.as_slice());
    let hits = held
        .nearest(&s.root, &query, scope, among, cutoff)
        .await
        .map_err(embedding_failed)?
        .ok_or(SearchFailure::NoIndex)?;
    let pictures = held
        .nearest_images(&s.root, &query, scope, among, cutoff)
        .await
        .map_err(embedding_failed)?
        .unwrap_or_default();
    tracing::info!(
        embed_ms = embedded.as_millis() as u64,
        narrow_ms = (narrowed - embedded).as_millis() as u64,
        score_ms = (started.elapsed() - narrowed).as_millis() as u64,
        among = among.map(|a| a.len()),
        cutoff,
        text = hits.len(),
        pictures = pictures.len(),
        "scored the search index's vectors"
    );
    Ok(Meaning {
        text: hits,
        pictures,
    })
}

/// What the structured terms keep of each document they reach: the rows
/// they keep, or all of it when they keep only the document's own row. A
/// long chat whose last message falls in a date window keeps its row too,
/// and that must not bring back its other days; the row itself stays
/// kept, since a page's own text is named by it, or by no row at all.
fn kept_of(rows: Vec<MatchingRows>) -> KeptDocuments {
    rows.into_iter()
        .map(|m| {
            let kept = match (m.own_row, m.uuids.len()) {
                (true, 1) => Kept::Whole,
                _ => Kept::Sections(m.uuids.into_iter().collect()),
            };
            (m.document_uuid, kept)
        })
        .collect()
}

/// What the search's filters keep, worked out once for this query and the
/// index's commit and shared by every answer and page of it. `None` when
/// there is no filter.
async fn keyed(
    s: &Index,
    parsed: &ParsedQuery,
) -> Result<Option<Arc<results::Keyed>>, SearchFailure> {
    if parsed.terms.is_empty() {
        return Ok(None);
    }
    let key = (
        format!("{:?}", parsed.terms),
        s.repo.head().await.map_err(index)?,
    );
    let mut cache = s.keyed.lock().await;
    if let Some(keyed) = cache.get(&key) {
        return Ok(Some(keyed));
    }
    let rows = s.repo.matching_rows(parsed).await.map_err(index)?;
    let keyed = Arc::new(kept_of(rows));
    cache.put(key, keyed.clone());
    Ok(Some(keyed))
}

/// The documents a free-text search finds, best first: what the embedding
/// map lights up and the places map counts, the same list the grid shows.
async fn ranked_documents(
    s: &Index,
    q: &str,
    parsed: &ParsedQuery,
) -> Result<Vec<String>, SearchFailure> {
    let head = s.repo.head().await.map_err(index)?;
    let list = ranked(s, q, parsed, head, vectors_stamp(s, parsed))
        .await?
        .list;
    Ok(list.iter().map(|e| e.document().to_string()).collect())
}

/// The sources the grid holds at its current commit.
async fn grid_sources(s: &Index) -> Result<Arc<Vec<String>>, SearchFailure> {
    let head = s.repo.head().await.map_err(index)?;
    let mut held = s.grid_sources.lock().await;
    if let Some((at, sources)) = held.as_ref() {
        if *at == head {
            return Ok(sources.clone());
        }
    }
    let sources = Arc::new(s.repo.source_ids().await.map_err(index)?);
    *held = Some((head, sources.clone()));
    Ok(sources)
}

/// What a ranking reads: the sources the grid holds.
///
/// The search index can hold a source the grid does not: one turned off
/// keeps its documents and chunks there, so its embeddings survive, while
/// the grid leaves out a render store it can no longer read (one in
/// another shape after an upgrade). A hit there has no row to show, yet
/// it would take a place in the ranking's cut and its vectors would be held
/// and scored.
async fn search_scope(s: &Index) -> Result<Arc<Vec<String>>, SearchFailure> {
    grid_sources(s).await
}

/// Cap on how many documents one `/index_state` call may ask about, which
/// bounds the work a single request can trigger. The grid's default
/// result limit is 200; a client wanting more chunks its requests.
const INDEX_STATE_MAX_DOCS: usize = 2_000;

#[derive(Debug, Deserialize)]
pub struct IndexStateRequest {
    /// The documents to report on. Duplicates are fine — they collapse.
    pub document_uuids: Vec<String>,
}

/// Which documents the search index holds and has embedded. The route and
/// its fields keep the names they had when the search index answered them.
#[derive(Debug, Serialize)]
pub struct IndexStateResponse {
    /// False when no `unified_grid_and_search_index` keyword pass has written the search index
    /// yet, so every document is legitimately un-indexed rather than
    /// unknown.
    pub index_present: bool,
    pub summary: IndexSummary,
    /// document_uuid → state. Every requested uuid appears.
    pub docs: std::collections::HashMap<String, DocReport>,
    /// Same contract as `/search`: errors the user should see even
    /// though we answered 200.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

async fn index_state(
    State(s): State<Index>,
    Json(req): Json<IndexStateRequest>,
) -> Json<IndexStateResponse> {
    let mut errors: Vec<String> = Vec::new();
    // Dedupe first: many nodes share one markdown, and the caller
    // is not required to have collapsed them.
    let mut uuids: Vec<String> = req.document_uuids;
    uuids.sort();
    uuids.dedup();
    if uuids.len() > INDEX_STATE_MAX_DOCS {
        errors.push(format!(
            "index_state: asked about {} documents, answering the first {INDEX_STATE_MAX_DOCS}",
            uuids.len()
        ));
        uuids.truncate(INDEX_STATE_MAX_DOCS);
    }
    let every = |report: DocReport| -> std::collections::HashMap<String, DocReport> {
        uuids.iter().map(|u| (u.clone(), report.clone())).collect()
    };
    let opened = datalib_unified_grid_and_search_index::search_index::open(&s.root).await;
    let reader = match opened {
        Ok(Some(reader)) => reader,
        Ok(None) => {
            return Json(IndexStateResponse {
                index_present: false,
                summary: IndexSummary::default(),
                docs: every(DocReport {
                    indexed: Some(false),
                    embedded: Some(false),
                    note: Some("no search index yet".to_string()),
                }),
                errors,
            });
        }
        Err(e) => {
            errors.push(format!("search index: {e:#}"));
            return Json(IndexStateResponse {
                index_present: false,
                summary: IndexSummary::default(),
                docs: every(DocReport {
                    indexed: None,
                    embedded: None,
                    note: Some("the search index could not be opened".to_string()),
                }),
                errors,
            });
        }
    };
    let model = datalib_search_index::model_key();
    let read = async {
        let states = reader.states(&model, &uuids).await?;
        let coverage = reader.coverage(&model).await?;
        anyhow::Ok((states, coverage))
    }
    .await;
    reader.close().await;
    let (docs, summary) = match read {
        Ok((states, (documents, embedded))) => (
            uuids
                .iter()
                .map(|u| {
                    let report = match states.get(u) {
                        Some(&embedded) => DocReport {
                            indexed: Some(true),
                            embedded: Some(embedded),
                            note: None,
                        },
                        None => DocReport {
                            indexed: Some(false),
                            embedded: Some(false),
                            note: None,
                        },
                    };
                    (u.clone(), report)
                })
                .collect(),
            IndexSummary {
                documents,
                embedded,
            },
        ),
        Err(e) => {
            errors.push(format!("search index: {e:#}"));
            (
                every(DocReport {
                    indexed: None,
                    embedded: None,
                    note: Some("index state could not be read".to_string()),
                }),
                IndexSummary::default(),
            )
        }
    };
    Json(IndexStateResponse {
        index_present: true,
        summary,
        docs,
        errors,
    })
}

#[derive(Deserialize)]
struct PeopleBody {
    #[serde(default)]
    handles: Vec<String>,
    /// Contacts' own pages, by their ids.
    #[serde(default)]
    pages: Vec<String>,
}

/// Every source's account of whoever holds each asked-for handle, ranked,
/// and of who each contact's page is about
/// (`datalib_unified_grid_and_search_index::people`).
async fn people(
    State(s): State<Index>,
    Json(body): Json<PeopleBody>,
) -> Result<Json<datalib_unified_grid_and_search_index::people::People>, StatusCode> {
    match s.repo.people(&body.handles, &body.pages).await {
        Ok(rows) => Ok(Json(
            datalib_unified_grid_and_search_index::people::People::of(rows),
        )),
        Err(e) => {
            tracing::error!(error = %e, "could not read people by handle");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[derive(serde::Deserialize)]
struct AboveBody {
    uuids: Vec<String>,
}

/// `{above: {<uuid>: [<uuid>, …]}}`: each asked-for node with every node
/// it is at or under.
async fn nodes_above(
    State(s): State<Index>,
    Json(body): Json<AboveBody>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let pairs = s.repo.nodes_above(&body.uuids).await.map_err(|e| {
        tracing::error!(error = %e, "could not list the nodes above");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let mut above: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (node, ancestor) in pairs {
        above.entry(node).or_default().push(ancestor);
    }
    Ok(Json(serde_json::json!({ "above": above })))
}

#[derive(serde::Deserialize)]
struct SaidBody {
    targets: Vec<String>,
}

/// `{said: {<target>: [{kind, value, source_id}]}}`: what the sources said
/// of each target that a person's annotations say too, their labels,
/// keywords, stars and pick (`source_said`), for a node (a document, a
/// message) or a photo; nothing for anything else, which no source
/// annotates.
async fn said_by_sources(
    State(s): State<Index>,
    Json(body): Json<SaidBody>,
) -> Result<Json<serde_json::Value>, StatusCode> {
    let mut out = serde_json::Map::new();
    for t in &body.targets {
        let node = match datalib_uri::Name::parse(t) {
            Some(datalib_uri::Name::Node { id } | datalib_uri::Name::Photo { id }) => id,
            _ => {
                out.insert(t.clone(), serde_json::json!([]));
                continue;
            }
        };
        match s.repo.said_by_sources(&[node]).await {
            Ok(said) => {
                out.insert(t.clone(), serde_json::json!(said));
            }
            Err(e) => {
                tracing::error!(error = %e, "could not read what the sources said");
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        }
    }
    Ok(Json(serde_json::json!({ "said": out })))
}

/// `parsed` with each `me` and `contact:` value given the handles it
/// reaches, and each key that finds what a person said, or muted, given
/// the rows of it, and the key its results are cached under: the query and those
/// handles and the commits they were read at, so a search after they
/// change is a new search. Then each value is read against the grid index
/// (`IndexRepo::read_values`), and one no row matches is refused unless
/// it names something the build or `config.toml` defines.
async fn with_people(
    s: &Index,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), Unread> {
    let (parsed, key) = with_me(&s.root, q, parsed).await?;
    let (parsed, key) = with_contacts(&s.root, &key, parsed).await?;
    let (parsed, key) = with_said(&s.root, &key, parsed).await?;
    let (parsed, key) = mutes::with_muted(&s.root, &key, parsed).await?;
    let configured = columns::Sources::read(&s.root).configured();
    let parsed = s
        .repo
        .read_values(parsed, &configured)
        .await
        .map_err(|e| format!("read the query's values: {e}"))?;
    match parsed.refusal() {
        Some(why) => Err(Unread::Refused(why)),
        None => Ok((parsed, key)),
    }
}

/// Why a query was not read: the person's to change, or ours to answer for.
#[derive(Debug)]
enum Unread {
    Refused(String),
    Failed(String),
}

impl Unread {
    fn why(self) -> String {
        match self {
            Unread::Refused(why) | Unread::Failed(why) => why,
        }
    }
}

impl From<String> for Unread {
    fn from(failed: String) -> Self {
        Unread::Failed(failed)
    }
}

/// Each term on a key that finds what a person said (`label:`,
/// `rating:`, `pick:`, `comment:`) given the rows of what their matching
/// annotations are about, read from the Annotations store now (a detached
/// read: the `datalib_annotations` applet stays its one writer). A contact
/// is every handle it reaches, read from the contacts store. No store, no
/// rows: what a source said is still found.
async fn with_said(
    root: &std::path::Path,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), String> {
    use datalib_annotations::read::AnnotationsReader;
    use datalib_annotations::AnnotationKind;
    use datalib_unified_grid_and_search_index::query::SaidRows;
    use datalib_unified_grid_and_search_index::terms_keys::Said;
    let asked = parsed.said_asked();
    if asked.is_empty() {
        return Ok((parsed, q.to_string()));
    }
    let Some(reader) = AnnotationsReader::open(root)
        .await
        .map_err(|e| format!("read the Annotations app's store: {e:#}"))?
    else {
        return Ok((parsed, q.to_string()));
    };
    let commit = reader.commit().to_string();
    let said = reader.said().await;
    reader.close().await;
    let terms = said
        .map_err(|e| format!("read the Annotations app's store: {e:#}"))?
        .terms();
    let kind = |said: Said| match said {
        Said::Label => AnnotationKind::Filing,
        Said::Rating => AnnotationKind::Rating,
        Said::Pick => AnnotationKind::Pick,
        Said::Comment => AnnotationKind::Comment,
    };
    let matched: Vec<(usize, std::collections::BTreeSet<&str>)> = asked
        .iter()
        .map(|(i, said, value)| {
            let targets = terms
                .iter()
                .filter(|t| t.kind == kind(*said) && value.matches(&t.value))
                .map(|t| t.target.as_str())
                .collect();
            (*i, targets)
        })
        .collect();
    let contacts: std::collections::BTreeSet<String> = matched
        .iter()
        .flat_map(|(_, targets)| targets.iter())
        .filter_map(|t| match datalib_uri::Name::parse(t) {
            Some(datalib_uri::Name::Contact { id }) => Some(id),
            _ => None,
        })
        .collect();
    let mut reach: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut key = format!("{q}\u{1f}said={commit}");
    if !contacts.is_empty() {
        if let Some(people) = datalib_contacts::read::ContactsReader::open(root)
            .await
            .map_err(|e| format!("read the contacts app's store: {e:#}"))?
        {
            key.push_str(&format!("\u{1f}contacts={}", people.commit()));
            let mut failed = None;
            for id in &contacts {
                match people.handles(id).await {
                    Ok(handles) => {
                        reach.insert(
                            id.clone(),
                            handles.unwrap_or_default().into_iter().collect(),
                        );
                    }
                    Err(e) => {
                        failed = Some(format!("read contact `{id}`: {e:#}"));
                        break;
                    }
                }
            }
            people.close().await;
            if let Some(why) = failed {
                return Err(why);
            }
        }
    }
    let rows = matched
        .into_iter()
        .map(|(i, targets)| {
            let mut rows = SaidRows::default();
            for t in targets {
                match datalib_uri::Name::parse(t) {
                    Some(datalib_uri::Name::Node { id } | datalib_uri::Name::Photo { id }) => {
                        rows.nodes.push(id)
                    }
                    Some(datalib_uri::Name::Contact { id }) => rows
                        .handles
                        .extend(reach.get(&id).into_iter().flatten().cloned()),
                    Some(datalib_uri::Name::Handle(h)) => rows.handles.push(h.as_str().to_string()),
                    Some(
                        datalib_uri::Name::Applet { .. }
                        | datalib_uri::Name::Annotation { .. }
                        | datalib_uri::Name::File { .. },
                    )
                    | None => {}
                }
            }
            (i, rows)
        })
        .collect();
    Ok((parsed.with_said_rows(rows), key))
}

/// Each `me` value given the owner's handles: `me:self`, the stand-in
/// sources write for them, every handle a source says is its account's
/// own, and every handle of the contacts the person marked as themself,
/// read from the contacts store now. Refused before there is an index.
async fn with_me(
    root: &std::path::Path,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), String> {
    if !parsed.names_me() {
        return Ok((parsed, q.to_string()));
    }
    let accounts = search_terms::account_handles(root)
        .await
        .map_err(|e| format!("read the account's handles: {e:#}"))?
        .ok_or_else(|| {
            "`me` reads the account's handles, which the grid index holds once it is built"
                .to_string()
        })?;
    let marked = marked_as_me(root)
        .await
        .map_err(|e| format!("read the contacts marked as you: {e:#}"))?;
    let mut mine: Vec<String> = std::iter::once(datalib_handle::Handle::me().as_str().to_string())
        .chain(accounts)
        .collect();
    let new: Vec<String> = marked.into_iter().filter(|h| !mine.contains(h)).collect();
    mine.extend(new);
    let key = format!("{q}\u{1f}me={}", mine.join(","));
    Ok((parsed.with_me_handles(&mine), key))
}

/// None on a root without a contacts app.
async fn marked_as_me(root: &std::path::Path) -> anyhow::Result<Vec<String>> {
    let Some(reader) = datalib_contacts::read::ContactsReader::open(root).await? else {
        return Ok(Vec::new());
    };
    let handles = reader.me_handles().await;
    reader.close().await;
    Ok(handles?.into_iter().collect())
}

/// `parsed` with each `contact:` value given the handles its contact
/// reaches, read from the contacts store now (a detached read: the
/// `datalib_contacts` applet stays its one writer). Refused, saying why,
/// when the query names a contact and the root has no contacts store, or
/// the store has no such contact.
async fn with_contacts(
    root: &std::path::Path,
    q: &str,
    parsed: ParsedQuery,
) -> Result<(ParsedQuery, String), String> {
    let ids = parsed.contact_ids();
    if ids.is_empty() {
        return Ok((parsed, q.to_string()));
    }
    let reader = datalib_contacts::read::ContactsReader::open(root)
        .await
        .map_err(|e| format!("read the contacts app's store: {e:#}"))?
        .ok_or_else(|| {
            "`contact:` reads the contacts app, which this library does not have".to_string()
        })?;
    let mut reached: std::collections::HashMap<String, Vec<String>> = Default::default();
    let mut failed: Option<String> = None;
    for id in &ids {
        match reader.handles(id).await {
            Ok(Some(handles)) => {
                reached.insert(id.clone(), handles.into_iter().collect());
            }
            Ok(None) => {
                failed = Some(format!("the contacts app has no contact `{id}`"));
                break;
            }
            Err(e) => {
                failed = Some(format!("read contact `{id}`: {e:#}"));
                break;
            }
        }
    }
    reader.close().await;
    if let Some(why) = failed {
        return Err(why);
    }
    let key = ids.iter().fold(q.to_string(), |key, id| {
        format!("{key}\u{1f}{id}={}", reached[id].join(","))
    });
    Ok((parsed.with_contact_handles(&reached), key))
}

/// The contacts whose name holds `typed`, as `contact:<id>` values
/// labelled with the name; none on a root without a contacts app.
async fn contacts_named(
    root: &std::path::Path,
    typed: &str,
) -> Result<Vec<datalib_columns::ValueSuggestion>, String> {
    let Some(reader) = datalib_contacts::read::ContactsReader::open(root)
        .await
        .map_err(|e| format!("{e:#}"))?
    else {
        return Ok(Vec::new());
    };
    let found = reader.search(typed, CONTACTS_OFFERED).await;
    reader.close().await;
    Ok(found
        .map_err(|e| format!("{e:#}"))?
        .into_iter()
        .map(|c| datalib_columns::ValueSuggestion {
            value: format!(
                "{}{}",
                datalib_unified_grid_and_search_index::terms_keys::CONTACT,
                c.contact_id
            ),
            count: None,
            label: Some(c.name),
        })
        .collect())
}

/// The most contacts one suggestion answer leads with.
const CONTACTS_OFFERED: u32 = 8;

/// The keys the search bar offers as a person types.
async fn search_keys() -> Json<Vec<datalib_columns::SearchKeySpec>> {
    Json(columns::grid_keys())
}

/// `GET /search/values?key=…&typed=…&q=…`: what the search bar suggests
/// for one key's value. The rest of the query narrows it by its
/// structured terms; its free text does not, which would be a ranked search
/// per keystroke.
async fn search_values(
    State(s): State<Index>,
    Query(p): Query<columns::ValuesParams>,
) -> Result<Json<Vec<datalib_columns::ValueSuggestion>>, (StatusCode, String)> {
    use datalib_unified_grid_and_search_index::keys::{self, Reads};
    // A date, the words free text ranks by, a key the grid lacks: nothing
    // to offer.
    let Some(key) = keys::grid().find(&p.key) else {
        return Ok(Json(Vec::new()));
    };
    let (narrowed, _) = with_people(&s, &p.q, parse_query(&p.q))
        .await
        .map_err(|unread| (StatusCode::BAD_REQUEST, unread.why()))?;
    let failed = |e: String| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("suggest values: {e}"),
        )
    };
    // Your contacts first: one picked reaches every handle linked to it.
    let mut out = match key.reads {
        Reads::Terms(k) if k.person => contacts_named(&s.root, &p.typed).await.map_err(failed)?,
        _ => Vec::new(),
    };
    let values = s
        .repo
        .key_values(
            &narrowed,
            key,
            &p.typed,
            &columns::Sources::read(&s.root).configured(),
        )
        .await
        .map_err(|e| failed(e.to_string()))?;
    out.extend(columns::suggested(values));
    Ok(Json(out))
}

async fn list_docs(State(s): State<Index>) -> Result<Json<Vec<DocRow>>, StatusCode> {
    match s.repo.list_docs(500).await {
        Ok(rows) => Ok(Json(rows)),
        Err(e) => {
            tracing::error!(error = %e, "could not list the documents");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct DocumentParams {
    /// Answer with `pieces` rather than `body`.
    #[serde(default)]
    pieces: bool,
    /// With `pieces`: answer a page of at most this many of the document's
    /// top-level nodes, rather than all of them.
    limit: Option<usize>,
    /// The page around this item's piece.
    at: Option<String>,
    /// The page ending just before this cursor, one a page gave.
    before: Option<String>,
    /// The page from this cursor on, one a page gave.
    after: Option<String>,
}

const MAX_PAGE: usize = 1000;

impl DocumentParams {
    /// The page asked for, if one is: `Err` names a request that cannot be
    /// answered.
    fn page(&self) -> Result<Option<(PageAsk, usize)>, &'static str> {
        let Some(limit) = self.limit else {
            return match (&self.at, &self.before, &self.after) {
                (None, None, None) => Ok(None),
                _ => Err("at, before and after page a document: give limit too"),
            };
        };
        if !self.pieces {
            return Err("a page of a document comes as pieces: give pieces=true");
        }
        if !(1..=MAX_PAGE).contains(&limit) {
            return Err("limit takes 1 to 1000");
        }
        let cursor =
            |c: &str| OrderKey::parse(c).ok_or("before and after take a cursor a page gave");
        let ask = match (&self.at, &self.before, &self.after) {
            (None, None, None) => PageAsk::Start,
            (Some(uuid), None, None) => PageAsk::At(uuid.clone()),
            (None, Some(c), None) => PageAsk::Before(cursor(c)?),
            (None, None, Some(c)) => PageAsk::After(cursor(c)?),
            _ => return Err("give one of at, before and after"),
        };
        Ok(Some((ask, limit)))
    }
}

async fn document(
    State(s): State<Index>,
    Path(document_uuid): Path<String>,
    Query(p): Query<DocumentParams>,
) -> Result<Json<DocumentResponse>, StatusCode> {
    let page = p.page().map_err(|why| {
        tracing::warn!(document = %document_uuid, why, "a document asked for in a way it cannot be answered");
        StatusCode::BAD_REQUEST
    })?;
    // The document's markdown as its render store spells it; structured
    // metadata comes from datalib_nodes.
    let where_kept = s
        .repo
        .document_stores(std::slice::from_ref(&document_uuid))
        .await
        .map_err(|e| {
            tracing::error!(document = %document_uuid, error = %e, "could not find where the document is kept");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    if where_kept.is_empty() {
        return Err(StatusCode::NOT_FOUND);
    }
    let meta = s
        .repo
        .chat_meta(&document_uuid)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let version = where_kept.get(&document_uuid).map(|k| k.commit.clone());
    let root = (*s.root).clone();
    let document = document_uuid.clone();
    let read = tokio::task::spawn_blocking(datalib_sql_work::with_count(move || match page {
        Some((ask, limit)) => stored_text::page(&root, &where_kept, &document, ask, limit),
        None => Ok(stored_text::spell(&root, &where_kept)?
            .remove(&document)
            .map(|doc| DocumentPage {
                nodes: doc.nodes,
                ..Default::default()
            })),
    }))
    .await
    .map_err(|e| {
        tracing::error!(document = %document_uuid, error = %e, "reading the document panicked");
        StatusCode::INTERNAL_SERVER_ERROR
    })?
    .map_err(|e| {
        tracing::error!(document = %document_uuid, error = %format!("{e:#}"), "could not read the document");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;
    let (pieces, before, after) = match read {
        // A picture's document is drawn by its applet, not from a page.
        _ if meta.image.is_some() => (Vec::new(), None, None),
        Some(page) => (page.nodes, page.before, page.after),
        // The store at the commit the index read no longer holds it.
        None => return Err(StatusCode::NOT_FOUND),
    };
    let (body, pieces) = if p.pieces {
        (None, Some(pieces))
    } else {
        (Some(datalib_etl_render::layout::joined(&pieces)), None)
    };
    // Synthesize page-level URLs for providers that don't carry one in
    // `source_url`. Claude/ChatGPT use the conversation UUID directly
    // in their public URL scheme, and for those providers the document
    // is the chat, so its uuid drops straight in.
    let source_url = meta
        .source_url
        .or_else(|| match meta.source_label.as_deref() {
            Some("Claude") => Some(format!("https://claude.ai/chat/{document_uuid}")),
            Some("ChatGPT") => Some(format!("https://chatgpt.com/c/{document_uuid}")),
            _ => None,
        });
    let source_ref = meta
        .source_id
        .as_deref()
        .map(|id| columns::Sources::read(&s.root).identity(id));
    let outgoing_edges = s
        .repo
        .outgoing_edges(&document_uuid)
        .await
        .unwrap_or_default();
    // A read that fails is said, not swallowed: the document still opens,
    // and the banner says the problems could not be read.
    let (problems, errors) = match s.repo.document_problems(&document_uuid).await {
        Ok(rows) => {
            let uuids: Vec<&str> = rows.iter().map(|p| p.uuid.as_str()).collect();
            let (muted, errors) = match mutes::among(&s.root, &uuids).await {
                Ok(muted) => (muted, Vec::new()),
                Err(why) => (Default::default(), vec![why]),
            };
            let problems = rows
                .into_iter()
                .map(|p| {
                    let muted = muted.contains(&p.uuid);
                    problems::DocProblem::of(p, &document_uuid, muted)
                })
                .collect();
            (problems, errors)
        }
        Err(e) => (
            Vec::new(),
            vec![format!("could not read this document's problems: {e}")],
        ),
    };
    Ok(Json(DocumentResponse {
        document_uuid,
        name: meta.name,
        above: meta.above,
        created_at: meta.created_at,
        source_label: meta.source_label,
        source_url,
        source_ref,
        image: meta.image,
        body,
        pieces,
        before,
        after,
        version,
        outgoing_edges,
        problems,
        errors,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_unified_grid_and_search_index::search::QuotedAt;

    use datalib_sql::test_sql;
    /// A chat whose last message falls in a date window keeps its own row
    /// as well as that day's messages; meaning must rank it by those
    /// messages, not by every day of it. The row itself stays kept: a
    /// page's own text is named by it, and was dropped from every search
    /// with a filter that also kept one of the page's comments.
    #[test]
    fn a_kept_document_row_counts_whole_only_without_kept_messages() {
        let matching = |document: &str, uuids: &[&str]| MatchingRows {
            document_uuid: document.to_string(),
            uuids: uuids.iter().map(|u| u.to_string()).collect(),
            own_row: uuids.contains(&document),
        };
        let kept = kept_of(vec![
            matching("bridge-log", &["bridge-log", "stardate-2"]),
            matching("away-team", &["stardate-3"]),
            matching("ten-forward", &["ten-forward"]),
        ]);
        assert_eq!(
            kept["bridge-log"],
            Kept::Sections(["stardate-2".to_string(), "bridge-log".to_string()].into())
        );
        assert_eq!(
            kept["away-team"],
            Kept::Sections(["stardate-3".to_string()].into())
        );
        assert_eq!(kept["ten-forward"], Kept::Whole);
    }

    /// Commits one chat per `(uuid, created_at)` to the root's grid index,
    /// the way the `unified_grid_and_search_index` step writes and seals it.
    async fn index_chats(root: &std::path::Path, chats: &[(&str, &str)]) {
        let docs: Vec<Doc> = chats
            .iter()
            .map(|(uuid, created_at)| (*uuid, *created_at, "Chat", None))
            .collect();
        index_documents(root, &docs).await;
    }

    /// A document's uuid, when it was made, its kind and its author.
    type Doc<'a> = (&'a str, &'a str, &'a str, Option<&'a str>);

    /// Commits one document per entry to the root's grid index, the way
    /// the `unified_grid_and_search_index` step writes and seals it.
    async fn index_documents(root: &std::path::Path, docs: &[Doc<'_>]) {
        let rows = docs
            .iter()
            .map(|(uuid, created_at, kind, author)| {
                document_row(uuid, created_at, kind)
                    .author(author.map(String::from))
                    .build()
                    .unwrap()
            })
            .collect();
        index_rows(root, rows).await;
    }

    fn document_row(
        uuid: &str,
        created_at: &str,
        kind: &str,
    ) -> datalib_schema::datalib_nodes::DatalibNodeBuilder {
        datalib_schema::datalib_nodes::DatalibNode::builder()
            .uuid(uuid)
            .provider(datalib_schema::providers::Provider::Claude)
            .stored_kind(kind)
            .source_label("Claude")
            .is_document(true)
            .created_at(Some(created_at.to_string()))
            .words("")
            .document_uuid(Some(uuid.to_string()))
            .item_count(Some(1))
    }

    /// `row` as a document of its own, under the source it names, else
    /// `enterprise`.
    fn own_document(
        row: datalib_schema::datalib_nodes::DatalibNode,
    ) -> datalib_etl_render::grid_index::RenderedDocument {
        let source = row
            .source_id
            .clone()
            .unwrap_or_else(|| "enterprise".to_string());
        datalib_etl_render::grid_index::RenderedDocument {
            heading: None,
            document_uuid: row.uuid.clone(),
            source_id: source,
            rows: vec![row],
            sections: Vec::new(),
            front: Default::default(),
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            track: Vec::new(),
            images: Vec::new(),
            problems: Vec::new(),
        }
    }

    /// Writes `docs` into their sources' render stores and runs the grid
    /// index over them, as a sync does: the index reads each store at its
    /// head and records that commit, which is where the route reads a
    /// document's text.
    async fn render_and_index(
        root: &std::path::Path,
        docs: Vec<datalib_etl_render::grid_index::RenderedDocument>,
    ) {
        let sources: std::collections::BTreeSet<String> =
            docs.iter().map(|d| d.source_id.clone()).collect();
        let at = root.to_path_buf();
        tokio::task::spawn_blocking(move || {
            for source in sources_of(&docs) {
                let store = datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
                    &datalib_etl::layout::render_markdown_root(&at, &source),
                    datalib_schema::providers::Provider::Test,
                )
                .unwrap();
                for d in docs.iter().filter(|d| d.source_id == source) {
                    store.put_document(d).unwrap();
                }
                store.commit("test render").unwrap();
                store.close();
            }
        })
        .await
        .unwrap();
        let pool = datalib_etl_render::grid_index::open_index(
            &datalib_runtime::layout::grid_index_db(root),
        )
        .await
        .unwrap();
        let sources: Vec<String> = sources.into_iter().collect();
        datalib_etl_render::grid_index::build_grid_index_for(
            &pool,
            root,
            &sources,
            |_: &str| {},
            None,
            &datalib_etl::stop::StopFlag::new(),
        )
        .await
        .unwrap();
        datalib_etl_render::grid_index::close_index(pool)
            .await
            .unwrap();
    }

    fn sources_of(docs: &[datalib_etl_render::grid_index::RenderedDocument]) -> Vec<String> {
        let set: std::collections::BTreeSet<String> =
            docs.iter().map(|d| d.source_id.clone()).collect();
        set.into_iter().collect()
    }

    /// `sections` as `doc`'s pieces, with a row under it for each node a
    /// piece names that it does not hold yet, as a renderer hands them over.
    fn with_pieces(
        doc: &mut datalib_etl_render::grid_index::RenderedDocument,
        sections: Vec<datalib_etl_render::section::Section>,
    ) {
        for uuid in sections.iter().filter_map(|s| s.uuid.clone()) {
            if doc.rows.iter().all(|r| r.uuid != uuid) {
                let mut piece = document_row(&uuid, "2026-01-01T00:00:00Z", "Message")
                    .document_uuid(Some(doc.document_uuid.clone()))
                    .build()
                    .unwrap();
                piece.is_document = false;
                doc.rows.push(piece);
            }
        }
        doc.sections = sections;
    }

    /// Commits each row as a document of its own.
    async fn index_rows(
        root: &std::path::Path,
        rows: Vec<datalib_schema::datalib_nodes::DatalibNode>,
    ) {
        use datalib_etl_render::grid_index::{apply_one, open_index, WriteLock};

        let pool = open_index(&datalib_runtime::layout::grid_index_db(root))
            .await
            .unwrap();
        let lock = WriteLock::for_index(pool.clone());
        for row in rows {
            apply_one(&lock, &own_document(row)).await.unwrap();
        }
        datalib_etl_render::grid_index::seal(&lock).await.unwrap();
        pool.close().await;
    }

    /// The route sends the document as its render store spells it, as the
    /// renderer's pieces when asked, so the UI can render each message as a
    /// fragment of its own, and joined as `body` otherwise. It reads the
    /// store at the commit the index read: a render the index has not read
    /// yet changes nothing until it has, so the text always matches the
    /// grid's rows.
    // The render store's reader blocks in place, which needs worker threads.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_document_route_sends_each_message_as_a_piece() {
        use datalib_etl_render::section::Section;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uuid = "00000000-0000-4000-8000-0000000000d1";
        let class = || "msg msg--claude".to_string();
        let opening = "00000000-0000-4000-8000-0000000000a1";
        let mut sections = vec![
            Section::says(
                Some(opening),
                datalib_etl_render::blocks::markdown("# Ten Forward\n\n"),
            ),
            Section::in_box(
                "m1",
                class(),
                datalib_etl_render::blocks::markdown(
                    "Tea, Earl Grey 🫖 <div style=\"display:none\">\n\n",
                ),
            ),
            Section::in_box(
                "m2",
                class(),
                datalib_etl_render::blocks::markdown("Make it so.\n\n"),
            ),
        ];
        datalib_etl_render::section::fold("tool-group", "🛠 1 tool step", &mut sections[1..2]);
        let body = Some(datalib_etl_render::section::join(&sections));
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Chat")
                .build()
                .unwrap(),
        );
        with_pieces(&mut doc, sections.clone());
        doc.front = datalib_etl_render::front_matter::Front::new().name("name", "Ten Forward");
        render_and_index(root, vec![doc.clone()]).await;

        let s = index_over(root).await;
        let got = pieces_of(&s, uuid).await;
        let boxed = |uuid: &str, md: &str| Node::Piece {
            uuid: Some(uuid.into()),
            class: Some(class()),
            md: md.into(),
        };
        assert_eq!(
            got,
            vec![
                Node::Piece {
                    uuid: Some(opening.into()),
                    class: None,
                    md: "# Ten Forward\n\n".into()
                },
                Node::Fold {
                    fold: "tool-group".into(),
                    summary: "🛠 1 tool step".into(),
                    pieces: vec![boxed(
                        "m1",
                        "Tea, Earl Grey 🫖 <div style=\"display:none\">\n\n"
                    )],
                },
                boxed("m2", "Make it so.\n\n"),
            ],
            "no front matter, a message what is inside its box, a fold around its pieces"
        );
        let Json(whole) = document(
            State(s.clone()),
            Path(uuid.to_string()),
            Query(DocumentParams::default()),
        )
        .await
        .unwrap();
        assert_eq!(whole.body, body, "the body is the document");
        assert_eq!(Some(datalib_etl_render::layout::joined(&got)), body);
        assert_eq!(whole.pieces, None, "pieces only when asked");

        let mut since = doc.clone();
        since.sections = vec![Section::says(
            Some(uuid),
            datalib_etl_render::blocks::markdown("rewritten since\n"),
        )];
        let store = datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open(
            &datalib_etl::layout::render_markdown_root(root, &doc.source_id),
            datalib_schema::providers::Provider::Test,
        )
        .unwrap();
        let rerendered = since.clone();
        tokio::task::spawn_blocking(move || {
            store.put_document(&rerendered).unwrap();
            store.commit("a render the index has not read").unwrap();
            store.close();
        })
        .await
        .unwrap();
        assert_eq!(
            Some(datalib_etl_render::layout::joined(
                &pieces_of(&s, uuid).await
            )),
            body,
            "what the index read"
        );

        render_and_index(root, vec![since]).await;
        let got = pieces_of(&s, uuid).await;
        assert_eq!(
            datalib_etl_render::layout::joined(&got),
            "rewritten since\n\n"
        );
    }

    /// Agents and scripts were taught the route's first name, so
    /// `/chat/{uuid}` answers what `/doc/{uuid}` does.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_answers_by_its_route_and_by_the_routes_first_name() {
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uuid = "00000000-0000-4000-8000-0000000000d3";
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Chat")
                .build()
                .unwrap(),
        );
        with_pieces(
            &mut doc,
            vec![
                datalib_etl_render::section::Section::says(
                    Some("00000000-0000-4000-8000-0000000000a3"),
                    datalib_etl_render::blocks::markdown("# Ten Forward\n\n"),
                ),
                datalib_etl_render::section::Section::in_box(
                    "m1",
                    "msg".into(),
                    datalib_etl_render::blocks::markdown("m1 said\n\n"),
                ),
            ],
        );
        render_and_index(root, vec![doc]).await;
        let app = routes().with_state(index_over(root).await);
        let mut bodies = Vec::new();
        for path in [format!("/doc/{uuid}"), format!("/chat/{uuid}")] {
            let asked = axum::http::Request::get(&path)
                .body(axum::body::Body::empty())
                .unwrap();
            let answer = app.clone().oneshot(asked).await.unwrap();
            assert_eq!(answer.status(), StatusCode::OK, "{path}");
            bodies.push(
                axum::body::to_bytes(answer.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            );
        }
        assert_eq!(bodies[0], bodies[1]);
    }

    /// A compaction folds a render store's history into one commit of the
    /// same tree, and the grid index still names the commit it read until
    /// it runs again. The document must still open: after an upgrade
    /// compacted every render store, every document answered 500.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_document_opens_after_its_render_store_is_folded() {
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uuid = "00000000-0000-4000-8000-0000000000d4";
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Chat")
                .build()
                .unwrap(),
        );
        doc.sections = vec![datalib_etl_render::section::Section::says(
            Some(uuid),
            datalib_etl_render::blocks::markdown("# Ten Forward\n\nfirst render\n"),
        )];
        render_and_index(root, vec![doc.clone()]).await;
        doc.sections = vec![datalib_etl_render::section::Section::says(
            Some(uuid),
            datalib_etl_render::blocks::markdown("# Ten Forward\n\nsecond render\n"),
        )];
        render_and_index(root, vec![doc.clone()]).await;

        let store = datalib_etl_render::indexed_markdown::path_for(
            &datalib_etl::layout::render_markdown_root(root, &doc.source_id),
        );
        let folded = datalib_etl::doltlite_raw::fold_history(&store)
            .await
            .unwrap();
        assert!(folded.is_some(), "the store had history to fold");

        let app = routes().with_state(index_over(root).await);
        let asked = axum::http::Request::get(format!("/doc/{uuid}"))
            .body(axum::body::Body::empty())
            .unwrap();
        let answer = app.oneshot(asked).await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
        let body = axum::body::to_bytes(answer.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains("second render"),
            "the text the index read: {}",
            String::from_utf8_lossy(&body)
        );
    }

    /// Asked a page at a time, the route walks a document in its own
    /// order, by the cursors each page gives, and the pages joined are the
    /// body; a fold comes whole, a page around an item holds it, and a
    /// request that names two places is refused.
    // The render store's reader blocks in place, which needs worker threads.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_document_route_answers_a_page_at_a_time() {
        use datalib_etl_render::section::Section;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uuid = "00000000-0000-4000-8000-0000000000d2";
        let boxed = |u: &str| {
            Section::in_box(
                u,
                "msg".into(),
                datalib_etl_render::blocks::markdown(&format!("{u} said\n\n")),
            )
        };
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Chat")
                .build()
                .unwrap(),
        );
        let mut pieces = vec![
            Section::says(
                Some("00000000-0000-4000-8000-0000000000a2"),
                datalib_etl_render::blocks::markdown(
                    "---\nname: \"Ten Forward\"\n---\n\n# Ten Forward\n\n",
                ),
            ),
            boxed("m1"),
            boxed("m2"),
            boxed("m3"),
            boxed("m4"),
        ];
        datalib_etl_render::section::fold("tool-group", "🛠 2 tool steps", &mut pieces[2..4]);
        with_pieces(&mut doc, pieces);
        render_and_index(root, vec![doc]).await;
        let s = index_over(root).await;
        let ask = |params: DocumentParams| {
            let s = s.clone();
            async move { document(State(s), Path(uuid.to_string()), Query(params)).await }
        };
        let page = |at: Option<&str>, after: Option<String>| DocumentParams {
            pieces: true,
            limit: Some(1),
            at: at.map(str::to_string),
            after,
            ..Default::default()
        };

        let Json(whole) = ask(DocumentParams::default()).await.unwrap();
        let mut pages = vec![ask(page(None, None)).await.unwrap().0];
        while let Some(after) = pages.last().unwrap().after.clone() {
            pages.push(ask(page(None, Some(after))).await.unwrap().0);
        }
        assert_eq!(pages.len(), 4, "the title, m1, the fold whole, m4");
        assert_eq!(pages[0].before, None);
        assert!(pages[1].before.is_some());
        assert!(
            matches!(&pages[2].pieces.as_ref().unwrap()[0], Node::Fold { pieces, .. } if pieces.len() == 2)
        );
        let joined: String = pages
            .iter()
            .map(|p| datalib_etl_render::layout::joined(p.pieces.as_ref().unwrap()))
            .collect();
        assert_eq!(Some(joined), whole.body);
        assert!(whole.version.is_some() && pages.iter().all(|p| p.version == whole.version));

        let around = ask(page(Some("m3"), None)).await.unwrap().0;
        assert!(matches!(&around.pieces.unwrap()[..], [Node::Fold { .. }]));

        let both = DocumentParams {
            before: pages[2].before.clone(),
            ..page(None, pages[1].after.clone())
        };
        assert_eq!(ask(both).await.unwrap_err(), StatusCode::BAD_REQUEST);
        let not_a_cursor = page(None, Some("2".into()));
        assert_eq!(
            ask(not_a_cursor).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
        let no_limit = DocumentParams {
            at: Some("m1".into()),
            pieces: true,
            ..Default::default()
        };
        assert_eq!(ask(no_limit).await.unwrap_err(), StatusCode::BAD_REQUEST);
    }

    /// The document's pieces, as the route answers them when asked.
    async fn pieces_of(s: &Index, uuid: &str) -> Vec<Node> {
        let Json(got) = document(
            State(s.clone()),
            Path(uuid.to_string()),
            Query(DocumentParams {
                pieces: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(got.body, None, "no body beside the pieces");
        got.pieces.expect("the route sends the pieces")
    }

    /// Read from the search index, a hit is the message holding the words,
    /// and lands there, quoted from it. A word only the thread's title
    /// holds finds it too, and an excluded word drops a message, not the
    /// thread.
    // The render store's reader blocks in place, which needs worker threads.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_words_search_reads_the_search_index_and_lands_on_the_message() {
        use datalib_etl_render::section::Section;
        use datalib_search_index::{IndexDoc, IndexSection};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let uuid = "00000000-0000-4000-8000-0000000000e1";
        let (m1, m2, m3) = (
            "00000000-0000-4000-8000-0000000000f1",
            "00000000-0000-4000-8000-0000000000f2",
            "00000000-0000-4000-8000-0000000000f3",
        );
        let sections = vec![
            Section::says(
                Some("00000000-0000-4000-8000-0000000000a4"),
                datalib_etl_render::blocks::markdown(
                    "---\nname: \"Engineering\"\n---\n\n# Engineering\n\n",
                ),
            ),
            Section::says(
                Some(m1),
                datalib_etl_render::blocks::markdown("The warp core is stable."),
            ),
            Section::says(
                Some(m2),
                datalib_etl_render::blocks::markdown("Deck twelve reports a coolant leak."),
            ),
            Section::says(
                Some(m3),
                datalib_etl_render::blocks::markdown("Seal the warp core, the coolant is venting."),
            ),
        ];
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Chat")
                .build()
                .unwrap(),
        );
        for m in [m1, m2, m3] {
            let mut message = document_row(m, "2026-01-01T00:00:00Z", "Message")
                .document_uuid(Some(uuid.to_string()))
                .build()
                .unwrap();
            message.is_document = false;
            doc.rows.push(message);
        }
        with_pieces(&mut doc, sections.clone());
        render_and_index(root, vec![doc.clone()]).await;

        let index =
            datalib_search_index::Index::open(&datalib_runtime::layout::grid_index_db(root))
                .await
                .unwrap();
        index
            .put(&[IndexDoc {
                source_id: doc.source_id.clone(),
                document_uuid: uuid.into(),
                key: datalib_search_index::IndexKey::drawn_now("h"),
                title: "Engineering".into(),
                head: None,
                context: String::new(),
                sections: sections
                    .iter()
                    .enumerate()
                    .map(|(i, s)| IndexSection {
                        order_key: format!("{i:06}"),
                        parts: Vec::new(),
                        uuid: s.uuid.clone(),
                        text: s.md(),
                        lead: None,
                    })
                    .collect(),
            }])
            .await
            .unwrap();
        index.close().await;

        let s = index_over(root).await;
        let found = search(&s, "warp coolant semantic:off", None, 10, None).await;
        assert_eq!(found.rows.len(), 1, "{:?}", found.query_echo);
        assert_eq!(found.rows[0].uuid, m3, "the message holding both words");
        assert!(
            found.rows[0].snippet.contains("venting"),
            "{:?}",
            found.rows[0].snippet
        );

        let titled = search(&s, "engineering semantic:off", None, 10, None).await;
        assert_eq!(titled.rows.len(), 1, "{:?}", titled.query_echo);
        let without = search(&s, "warp -coolant semantic:off", None, 10, None).await;
        assert_eq!(without.rows.len(), 1, "{:?}", without.query_echo);
        assert_eq!(without.rows[0].uuid, m1, "the message without the word");
    }

    const PAGE: &str = "00000000-0000-4000-8000-0000000000e1";

    /// An index over one page that says `said`, whose last chunk is the one
    /// that means what `asked` does.
    async fn page_whose_end_means(root: &std::path::Path, asked: &str, said: &str) -> Index {
        use datalib_etl_render::section::Section;
        use datalib_search_index::{ChunkedDoc, Index as Keywords, InferenceCache};
        let uuid = PAGE;
        let mut doc = own_document(
            document_row(uuid, "2026-01-01T00:00:00Z", "Page")
                .build()
                .unwrap(),
        );
        with_pieces(
            &mut doc,
            vec![Section::says(
                Some(uuid),
                datalib_etl_render::blocks::markdown(said),
            )],
        );
        let source = doc.source_id.clone();
        render_and_index(root, vec![doc]).await;

        let drawn = {
            let rendered = datalib_etl::layout::render_markdown_root(root, &source);
            tokio::task::spawn_blocking(move || {
                let store =
                    datalib_etl_render::indexed_markdown::IndexedMarkdownStore::open_for_reading(
                        &rendered, None,
                    )
                    .unwrap()
                    .unwrap();
                let docs = store.index_docs(&source, &[uuid.to_string()]).unwrap();
                store.close();
                docs
            })
            .await
            .unwrap()
        };
        let keywords = Keywords::open(&datalib_runtime::layout::grid_index_db(root))
            .await
            .unwrap();
        keywords.put(&drawn).await.unwrap();
        keywords.close().await;

        // The page's last chunk is the one that means what is asked.
        let s = index_over(root).await;
        let meant = s.local_embedder.embed(asked).unwrap();
        let away: Vec<f32> = meant.iter().map(|x| -x).collect();
        let cut =
            ChunkedDoc::cut(&drawn[0], &datalib_search_index::chunk::four_bytes_a_token).unwrap();
        let (last, rest) = cut.chunks.split_last().unwrap();
        assert!(!rest.is_empty(), "the page is cut in several");
        let mut vectors: Vec<(String, Vec<f32>)> = rest
            .iter()
            .map(|c| (c.hash.clone(), away.clone()))
            .collect();
        vectors.push((last.hash.clone(), meant));
        let model = datalib_search_index::model_key();
        let cache = InferenceCache::open(&datalib_runtime::layout::inference_cache_db(root))
            .await
            .unwrap();
        cache.file_chunks(&model, &[cut]).await.unwrap();
        cache.put(&model, &vectors).await.unwrap();
        cache.close().await;
        s
    }

    /// What the route reads where `row` says its quote is.
    async fn words_at(s: &Index, row: &SearchRow) -> Option<String> {
        let at = row.quoted_at.as_ref()?;
        let document = row.document_uuid.as_deref().unwrap();
        let at = serde_json::to_string(at).unwrap();
        quote_route(s, document, at).await.unwrap()
    }

    async fn quote_route(
        s: &Index,
        document: &str,
        at: String,
    ) -> Result<Option<String>, StatusCode> {
        let query = Query(quoted_at::QuoteParams { at });
        let answer = quoted_at::handler(State(s.clone()), Path(document.to_string()), query);
        answer.await.map(|Json(answer)| answer.words)
    }

    /// Where a quote is goes into a card's address, which saved tabs and
    /// the run log keep, so it holds none of the words; and a place whose
    /// words are no longer the ones quoted gives none.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_quotes_place_holds_no_words_and_gives_none_once_they_changed() {
        const ASKED: &str = "quarrels with Romulans";
        let filler = "The sensors showed nothing but dust and starlight that night. ".repeat(80);
        let said = format!("{filler}\n\nThe Romulans decloaked and the captains raged.\n");
        let tmp = tempfile::tempdir().unwrap();
        let s = page_whose_end_means(tmp.path(), ASKED, &said).await;
        for typed in [ASKED, "decloaked semantic:off"] {
            let found = search(&s, typed, None, 10, None).await;
            let row = &found.rows[0];
            assert!(row.snippet.contains("decloaked"), "{}", row.snippet);
            assert_eq!(words_at(&s, row).await, Some(row.snippet.clone()));

            let at = row.quoted_at.clone().unwrap();
            let kept = serde_json::to_string(&at).unwrap().to_lowercase();
            for word in row.snippet.split_whitespace().filter(|w| w.len() > 4) {
                assert!(!kept.contains(&word.to_lowercase()), "{word} in {kept}");
            }
            for from in [at.from + 1, u32::MAX] {
                let mut moved = row.clone();
                moved.quoted_at = Some(QuotedAt { from, ..at.clone() });
                assert_eq!(words_at(&s, &moved).await, None, "{typed} from {from}");
            }
        }
        let asked = quote_route(&s, PAGE, "the captains raged".into()).await;
        assert_eq!(asked, Err(StatusCode::BAD_REQUEST));
    }

    /// A document found by its meaning is quoted from the chunk that
    /// matched, as plain words. It was quoted from the first line of the
    /// whole page holding any word typed, so a page whose second half was
    /// what matched showed its opening for saying "with".
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hit_by_meaning_is_quoted_from_the_chunk_that_matched() {
        const ASKED: &str = "quarrels with Romulans";
        let opening = "Riker took the turbolift with Data to Ten Forward. ".repeat(40);
        let filler = "The sensors showed nothing but dust and starlight that night. ".repeat(40);
        let said = format!(
            "## Ten Forward\n\n{opening}\n\n## The Neutral Zone\n\n{filler}\n\n\
             The **Romulans** decloaked off the bow, and the two captains *raged* at each other.\n"
        );
        let tmp = tempfile::tempdir().unwrap();
        let s = page_whose_end_means(tmp.path(), ASKED, &said).await;
        let found = search(&s, ASKED, None, 10, None).await;
        assert_eq!(uuids(&found), [PAGE], "{:?}", found.query_echo);
        assert_eq!(
            found.rows[0].snippet,
            "The Romulans decloaked off the bow, and the two captains raged at each other."
        );
        let row = &found.rows[0];
        assert_eq!(words_at(&s, row).await, Some(row.snippet.clone()));

        // By words, it says whether they are past the page's opening.
        for (typed, inside) in [("decloaked", true), ("turbolift", false)] {
            let q = format!("{typed} semantic:off");
            let found = search(&s, &q, None, 10, None).await;
            let row = &found.rows[0];
            let words = inside.then(|| row.snippet.clone());
            assert_eq!(words_at(&s, row).await, words, "{typed}");
        }
    }

    /// A page found by its words too is quoted from the chunk nearest in
    /// meaning, not from the first place that holds as many of them; from
    /// elsewhere only where more of them are together.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_hit_by_words_and_meaning_is_quoted_from_the_chunk_unless_more_words_are_elsewhere() {
        const TOP: &str = "The captains raged about dinner in Ten Forward.";
        const END: &str = "The captains raged at each other as the Romulans decloaked.";
        let filler = "The sensors showed nothing but dust and starlight that night. ".repeat(80);
        let said = format!("{TOP}\n\n{filler}\n\n{END}\n");
        let tmp = tempfile::tempdir().unwrap();
        let s = page_whose_end_means(tmp.path(), "captains raged", &said).await;
        for (typed, quoted) in [("captains raged", END), ("captains raged dinner", TOP)] {
            let words = format!("{typed} semantic:off");
            assert_eq!(uuids(&search(&s, &words, None, 10, None).await), [PAGE]);
            let found = search(&s, typed, None, 10, None).await;
            let snippet = &found.rows[0].snippet;
            assert!(snippet.starts_with(quoted), "{typed}: {snippet}");
            assert_eq!(found.rows[0].quoted_at.is_some(), quoted == END, "{typed}");
        }
    }

    /// A row titled `Holodeck safety review`, of `source`.
    fn holodeck_row(
        uuid: &str,
        at: &str,
        kind: &str,
        source: &str,
    ) -> datalib_schema::datalib_nodes::DatalibNode {
        let mut row = document_row(uuid, at, kind)
            .name(Some("Holodeck safety review".to_string()))
            .build()
            .unwrap();
        row.source_id = Some(source.to_string());
        row
    }

    /// `docs` in the grid index, and in the search index with `title`, each
    /// row one piece saying `text`: a message's piece its own, a document
    /// with no messages one page.
    async fn index_with_text(
        root: &std::path::Path,
        docs: &[datalib_etl_render::grid_index::RenderedDocument],
        title: &str,
        text: &str,
    ) {
        use datalib_etl_render::grid_index::{apply_one, open_index, seal, WriteLock};
        use datalib_search_index::{IndexDoc, IndexSection};
        let pool = open_index(&datalib_runtime::layout::grid_index_db(root))
            .await
            .unwrap();
        let lock = WriteLock::for_index(pool.clone());
        for doc in docs {
            apply_one(&lock, doc).await.unwrap();
        }
        seal(&lock).await.unwrap();
        pool.close().await;
        let index =
            datalib_search_index::Index::open(&datalib_runtime::layout::grid_index_db(root))
                .await
                .unwrap();
        let indexed: Vec<IndexDoc> = docs
            .iter()
            .map(|doc| {
                let messages: Vec<IndexSection> = doc
                    .rows
                    .iter()
                    .filter(|r| !r.is_document)
                    .enumerate()
                    .map(|(i, r)| IndexSection {
                        order_key: format!("{i:06}"),
                        parts: Vec::new(),
                        uuid: Some(r.uuid.clone()),
                        text: text.to_string(),
                        lead: Some("Holodeck log".to_string()),
                    })
                    .collect();
                let sections = if messages.is_empty() {
                    vec![IndexSection {
                        order_key: "0".into(),
                        parts: Vec::new(),
                        uuid: None,
                        text: text.to_string(),
                        lead: None,
                    }]
                } else {
                    messages
                };
                IndexDoc {
                    source_id: doc.source_id.clone(),
                    document_uuid: doc.document_uuid.clone(),
                    key: datalib_search_index::IndexKey::drawn_now("h"),
                    title: title.into(),
                    head: None,
                    context: String::new(),
                    sections,
                }
            })
            .collect();
        index.put(&indexed).await.unwrap();
        index.close().await;
    }

    /// Repro (#1887): a filter was applied to a ranking cut to its best
    /// thousand, and lost an older email a thousand newer chats outranked.
    #[tokio::test]
    async fn a_source_keeps_a_match_ranked_past_the_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let email = "00000000-0000-4000-8000-00000000e0e0";
        let mut docs = vec![own_document(holodeck_row(
            email,
            "2026-01-01T09:00:00+00:00",
            "Email",
            "tng_email",
        ))];
        docs.extend((0..1_000).map(|i| {
            own_document(holodeck_row(
                &format!("00000000-0000-4000-8000-{i:012}"),
                "2026-02-01T09:00:00+00:00",
                "Chat",
                "holodeck_logs",
            ))
        }));
        index_with_text(tmp.path(), &docs, "Safety review", "holodeck drill").await;
        let s = index_over(tmp.path()).await;
        let every = search(&s, "holodeck semantic:off", None, 10, None).await;
        assert_eq!(every.total, 1_001, "{:?}", every.query_echo);
        let kept = search(&s, "holodeck source:tng_email semantic:off", None, 10, None).await;
        assert_eq!(uuids(&kept), [email], "{:?}", kept.query_echo);
    }

    /// A search by words was cut to its best thousand documents before it
    /// was sorted, so the newest to say a common word was missing from
    /// "newest first", and from its group, with nothing to say so.
    #[tokio::test]
    async fn every_match_is_there_to_sort_and_group() {
        let tmp = tempfile::tempdir().unwrap();
        // Equal scores fall back to the id: this one ranks last.
        let newest = "ffffffff-0000-4000-8000-00000000e0e0";
        let older = 1_200;
        let mut docs = vec![own_document(holodeck_row(
            newest,
            "2026-03-01T09:00:00+00:00",
            "Email",
            "tng_email",
        ))];
        docs.extend((0..older).map(|i| {
            own_document(holodeck_row(
                &format!("00000000-0000-4000-8000-{i:012}"),
                "2026-02-01T09:00:00+00:00",
                "Chat",
                "holodeck_logs",
            ))
        }));
        index_with_text(tmp.path(), &docs, "Safety review", "holodeck drill").await;
        let s = index_over(tmp.path()).await;
        let by_date = search(
            &s,
            "holodeck semantic:off",
            None,
            1,
            Some("touched_at:desc"),
        )
        .await;
        assert_eq!(uuids(&by_date), [newest], "{:?}", by_date.query_echo);
        assert_eq!(by_date.total, older + 1);
        let best_first = search(&s, "holodeck semantic:off", None, 1, None).await;
        assert_eq!(best_first.total, older + 1);
        let by_source = groups(&s, "holodeck semantic:off", "source_ref").await;
        let counts: Vec<u64> = by_source.groups.iter().map(|g| g.count).collect();
        assert_eq!(counts, [older, 1]);
    }

    /// A word matches as written, `+` and `-` ones too, case and accents
    /// folded; another form of it is meaning's to find. With porter stems
    /// `drill` found "drills" and `late -drill` dropped the log.
    #[tokio::test]
    async fn a_word_matches_as_written() {
        let tmp = tempfile::tempdir().unwrap();
        let log = "00000000-0000-4000-8000-00000000e0e0";
        let docs = [own_document(holodeck_row(
            log,
            "2026-01-01T09:00:00+00:00",
            "Email",
            "tng_email",
        ))];
        index_with_text(
            tmp.path(),
            &docs,
            "Safety review",
            "the drills were running late",
        )
        .await;
        let s = index_over(tmp.path()).await;
        for (q, found) in [
            ("drills", true),
            ("DRILLS", true),
            ("drill", false),
            ("run", false),
            ("+drills", true),
            ("late -drills", false),
            ("late -drill", true),
            ("\"drills were\"", true),
            ("\"drill\"", false),
        ] {
            let r = search(&s, &format!("{q} semantic:off"), None, 10, None).await;
            let want: &[&str] = if found { &[log] } else { &[] };
            assert_eq!(uuids(&r), want, "{q}: {:?}", r.query_echo);
        }
    }

    /// Repro (#1887): a ranking cut its matches, not its documents, before
    /// keeping one per document: one long chat whose every message says the
    /// word filled the cut, and an older document saying it was never
    /// found. The names ranker did this with a chat's title on each
    /// message, and the words with the best eight thousand messages.
    #[tokio::test]
    async fn one_long_conversation_does_not_crowd_out_another_document() {
        let tmp = tempfile::tempdir().unwrap();
        let older = "00000000-0000-4000-8000-00000000e0e0";
        let long = "00000000-0000-4000-8000-00000000c0c0";
        let mut chat = own_document(holodeck_row(
            long,
            "2026-02-01T09:00:00+00:00",
            "Chat",
            "holodeck_logs",
        ));
        for i in 0..8_001 {
            let mut message = holodeck_row(
                &format!("00000000-0000-4000-8000-{i:012}"),
                "2026-02-01T09:00:00+00:00",
                "Message",
                "holodeck_logs",
            );
            message.is_document = false;
            message.document_uuid = Some(long.to_string());
            chat.rows.push(message);
        }
        let email = own_document(holodeck_row(
            older,
            "2026-01-01T09:00:00+00:00",
            "Email",
            "tng_email",
        ));
        index_with_text(
            tmp.path(),
            &[chat, email],
            "Safety review",
            "holodeck drill",
        )
        .await;

        let s = index_over(tmp.path()).await;
        let found = search(&s, "holodeck semantic:off", None, 10, None).await;
        let documents: std::collections::HashSet<Option<&str>> = found
            .rows
            .iter()
            .map(|r| r.document_uuid.as_deref())
            .collect();
        assert!(
            documents.contains(&Some(older)) && documents.contains(&Some(long)),
            "found only {documents:?} ({:?})",
            found.query_echo
        );
    }

    /// Whether any test in this process has the file `(dev, ino)` open.
    /// The caller keeps a name linked to that file, so its number cannot
    /// be handed to another test's file while it looks. Each descriptor
    /// is asked with `fstat` on an open of `/dev/fd/N`: on macOS, `stat`
    /// of that path answers with devfs's device number, not the file's,
    /// and the open is a `dup`. `NONBLOCK`, so a pipe with no writer left
    /// does not hang the open on Linux, where it is a fresh open.
    fn held_open((dev, ino): (u64, u64)) -> bool {
        use rustix::fs::{Mode, OFlags};
        use std::os::unix::fs::MetadataExt;
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        std::fs::read_dir("/dev/fd")
            .unwrap()
            .flatten()
            .filter_map(|entry| rustix::fs::open(entry.path(), flags, Mode::empty()).ok())
            .filter_map(|fd| std::fs::File::from(fd).metadata().ok())
            .any(|m| (m.dev(), m.ino()) == (dev, ino))
    }

    /// A reset deletes the grid index, and the next pass makes a new file
    /// under the same name. The applet's held reader lets go of the old
    /// one at its next read, or it would answer from rows that are gone,
    /// and hold their disk, until it restarted.
    #[tokio::test]
    async fn a_rebuilt_grid_index_is_reopened() {
        use std::os::unix::fs::MetadataExt;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (a, b, c) = (
            "00000000-0000-4000-8000-0000000000a1",
            "00000000-0000-4000-8000-0000000000b2",
            "00000000-0000-4000-8000-0000000000c3",
        );
        index_chats(root, &[(a, "2026-01-01T00:00:00Z")]).await;
        index_chats(root, &[(b, "2026-01-02T00:00:00Z")]).await;
        let s = index_over(root).await;
        let found = |rows: Vec<datalib_unified_grid_and_search_index::search::SearchRow>| {
            rows.into_iter().map(|r| r.uuid).collect::<Vec<_>>()
        };
        let uuids = vec![a.to_string(), b.to_string(), c.to_string()];
        assert_eq!(found(s.repo.rows_by_uuids(&uuids).await.unwrap()), [a, b]);

        let db = datalib_runtime::layout::grid_index_db(root);
        let before = std::fs::metadata(&db).map(|m| (m.dev(), m.ino())).unwrap();
        assert!(held_open(before), "the first read left no reader open");
        // Freed, the inode's number goes to the next file made on this
        // disk, by any test; a second name keeps it ours.
        std::fs::hard_link(&db, root.join("the deleted grid index")).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db.display()));
        }
        index_chats(root, &[(c, "2026-01-03T00:00:00Z")]).await;

        assert_eq!(found(s.repo.rows_by_uuids(&uuids).await.unwrap()), [c]);
        assert!(
            !held_open(before),
            "the reader still holds the grid index a reset deleted"
        );
    }

    /// A pasted uuid or address is a filter on the search terms, answered
    /// without the search index, which this root does not have yet.
    #[tokio::test]
    async fn a_pasted_id_or_address_is_a_filter_without_the_search_index() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (
            "00000000-0000-4000-8000-0000000000a1",
            "00000000-0000-4000-8000-0000000000b2",
        );
        index_rows(
            tmp.path(),
            vec![
                document_row(a, "2026-01-01T09:00:00+00:00", "Chat")
                    .author_handle(Some("email:ann@example.com".to_string()))
                    .build()
                    .unwrap(),
                document_row(b, "2026-01-02T09:00:00+00:00", "Chat")
                    .author_handle(Some("email:bo@example.com".to_string()))
                    .build()
                    .unwrap(),
            ],
        )
        .await;
        let index_missing = |r: &SearchResponse| r.query_echo["search_index_missing"] == true;
        let s = index_over(tmp.path()).await;
        let by_id = search(&s, a, None, 10, None).await;
        assert!(!index_missing(&by_id), "{:?}", by_id.query_echo);
        assert_eq!(uuids(&by_id), [a]);

        let by_address = search(&s, "Bo@Example.com", None, 10, None).await;
        assert_eq!(uuids(&by_address), [b]);
        let without = search(&s, "-bo@example.com", None, 10, None).await;
        assert_eq!(uuids(&without), [a]);

        let kept = search(&s, &format!("{a} kind:Chat"), None, 10, None).await;
        assert_eq!(uuids(&kept), [a]);
        let narrowed = search(&s, &format!("{a} kind:Email"), None, 10, None).await;
        assert_eq!(uuids(&narrowed), Vec::<&str>::new());
    }

    /// A grid that holds one page asks whether its selected rows are still
    /// in a new search, wherever they fall in it: `among` answers for every
    /// row the search holds, not just the page.
    #[tokio::test]
    async fn among_says_which_named_rows_are_in_the_search_past_the_page() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            "00000000-0000-4000-8000-0000000000a1",
            "00000000-0000-4000-8000-0000000000b2",
            "00000000-0000-4000-8000-0000000000c3",
        );
        index_rows(
            tmp.path(),
            vec![
                document_row(a, "2026-01-01T09:00:00+00:00", "Chat")
                    .build()
                    .unwrap(),
                document_row(b, "2026-01-02T09:00:00+00:00", "Chat")
                    .build()
                    .unwrap(),
                document_row(c, "2026-01-03T09:00:00+00:00", "Email")
                    .build()
                    .unwrap(),
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;
        let params = SearchParams {
            q: Some("kind:Chat".to_string()),
            limit: Some(1),
            offset: None,
            sort: None,
            through: None,
            among: Some(serde_json::json!([c, a, b]).to_string()),
            within: None,
            tab: None,
            rankings: None,
        };
        let r = search_handler(State(s.clone()), Query(params)).await.0;
        assert_eq!(r.rows.len(), 1, "one page of one row");
        assert_eq!(r.among, Some(vec![a.to_string(), b.to_string()]));
        assert_eq!(search(&s, "kind:Chat", None, 1, None).await.among, None);
    }

    /// Commits each row as a document of its own, with the search terms a
    /// render supplies for it (an email's To and Cc).
    async fn index_rows_with_terms(
        root: &std::path::Path,
        rows: Vec<(
            datalib_schema::datalib_nodes::DatalibNode,
            Vec<(datalib_schema::search_terms::SearchTermKind, &str)>,
        )>,
    ) {
        use datalib_etl_render::grid_index::{apply_one, open_index, WriteLock};
        use datalib_schema::search_terms::SearchTerm;

        let pool = open_index(&datalib_runtime::layout::grid_index_db(root))
            .await
            .unwrap();
        let lock = WriteLock::for_index(pool.clone());
        for (mut row, supplied) in rows {
            row.set_supplied_terms(
                supplied
                    .into_iter()
                    .map(|(kind, value)| SearchTerm::new(kind, value)),
            );
            apply_one(&lock, &own_document(row)).await.unwrap();
        }
        datalib_etl_render::grid_index::seal(&lock).await.unwrap();
        pool.close().await;
    }

    /// Three messages: Ann writes to Bo, copying Cy; Bo answers Ann; a
    /// model, known by name alone, writes a note.
    async fn mail(root: &std::path::Path) {
        use datalib_schema::search_terms::SearchTermKind::{Cc, To};
        let from = |uuid: &str, at: &str, name: &str, handle: Option<&str>| {
            document_row(uuid, at, "Email")
                .author(Some(name.to_string()))
                .author_handle(handle.map(String::from))
                .build()
                .unwrap()
        };
        index_rows_with_terms(
            root,
            vec![
                (
                    from(
                        "m-1",
                        "2026-01-01T09:00:00+00:00",
                        "Ann",
                        Some("email:ann@example.com"),
                    ),
                    vec![(To, "email:bo@example.com"), (Cc, "email:cy@example.com")],
                ),
                (
                    from(
                        "m-2",
                        "2026-01-02T09:00:00+00:00",
                        "Bo",
                        Some("email:bo@example.com"),
                    ),
                    vec![(To, "email:ann@example.com")],
                ),
                (
                    from("m-3", "2026-01-03T09:00:00+00:00", "claude-opus", None),
                    Vec::new(),
                ),
            ],
        )
        .await;
    }

    /// No source here says who the owner is, so `me` finds nothing until
    /// the person marks their contact; then it reaches every handle the
    /// contact holds, at once and with no re-index, and unmarking takes
    /// it back.
    #[tokio::test]
    async fn me_reaches_the_contacts_marked_as_me() {
        use datalib_contacts::{store_path, Store};
        let tmp = tempfile::tempdir().unwrap();
        mail(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let found = |q: &'static str| {
            let s = s.clone();
            async move {
                let r = search(&s, q, None, 10, None).await;
                assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
                uuids(&r).iter().map(|u| u.to_string()).collect::<Vec<_>>()
            }
        };
        assert!(found("from:me").await.is_empty());

        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let ann = store
            .create(
                "Ann",
                &[datalib_handle::Handle::email("ann@example.com").unwrap()],
            )
            .await
            .unwrap();
        store.set_me(&ann, true).await.unwrap();
        store.close().await;
        assert_eq!(found("from:me").await, ["m-1"]);
        assert_eq!(found("to:me").await, ["m-2"]);

        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        store.set_me(&ann, false).await.unwrap();
        store.close().await;
        assert!(found("from:me").await.is_empty());
    }

    /// An index an older build wrote is refused, naming the step that
    /// brings it up to date, where it would otherwise fail on a missing
    /// table or quietly find only the stand-in "Me".
    #[tokio::test]
    async fn me_on_an_index_in_another_shape_says_what_to_run() {
        let tmp = tempfile::tempdir().unwrap();
        index_in_another_shape(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let r = search(&s, "from:me", None, 10, None).await;
        assert!(r.rows.is_empty());
        let step = "unified_grid_and_search_index/unified_grid_and_search_index";
        assert!(
            r.refused.iter().any(|why| why.contains(step)),
            "{:?}",
            r.refused
        );
    }

    /// A grid index as an older build left it, the way an upgrade finds it
    /// until the index step has built it again.
    async fn index_in_another_shape(root: &std::path::Path) {
        mail(root).await;
        let path = datalib_runtime::layout::grid_index_db(root);
        use sqlx::{ConnectOptions, Connection};
        let mut conn = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(datalib_runtime::plain_sqlite::uri(&path))
            .connect()
            .await
            .unwrap();
        test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'")
            .query()
            .execute(&mut conn)
            .await
            .unwrap();
        conn.close().await.unwrap();
    }

    /// The level of every line logged on this thread while the guard lives.
    struct Levels(Arc<std::sync::Mutex<Vec<tracing::Level>>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Levels {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            self.0.lock().unwrap().push(*event.metadata().level());
        }
    }

    fn record_levels() -> (
        Arc<std::sync::Mutex<Vec<tracing::Level>>>,
        tracing::subscriber::DefaultGuard,
    ) {
        use tracing_subscriber::layer::SubscriberExt;
        let levels = Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Levels(levels.clone()));
        (levels, tracing::subscriber::set_default(subscriber))
    }

    fn worst(levels: &std::sync::Mutex<Vec<tracing::Level>>) -> Option<tracing::Level> {
        // `Level` orders by verbosity: ERROR is the least.
        levels.lock().unwrap().iter().min().copied()
    }

    /// While an upgrade rebuilds the grid index, the Library tree's reads
    /// of it answered 500 and the UI logged each as an error. Each Library
    /// route answers 503, says why, and logs it at `info`.
    #[tokio::test]
    async fn the_library_refuses_an_index_in_another_shape_with_a_503() {
        let tmp = tempfile::tempdir().unwrap();
        index_in_another_shape(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let (levels, _guard) = record_levels();
        let params = |node: String| -> library::Params {
            serde_json::from_value(serde_json::json!({ "node": node })).unwrap()
        };
        let data = || params(datalib_uri::library::Area::Data.name().write());
        let doc = || params("datalib:node/0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10".to_string());
        let step = "unified_grid_and_search_index/unified_grid_and_search_index";
        let (status, why) = library::handler(State(s.clone()), Query(data()))
            .await
            .unwrap_err();
        assert_eq!(status, axum::http::StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            why.0["error"].as_str().unwrap().contains(step),
            "{:?}",
            why.0
        );
        for (route, answer) in [
            (
                "node",
                library::node_handler(State(s.clone()), Query(doc()))
                    .await
                    .map(|_| ()),
            ),
            (
                "path",
                library::path_handler(State(s.clone()), Query(doc()))
                    .await
                    .map(|_| ()),
            ),
        ] {
            let (status, why) = answer.unwrap_err();
            assert_eq!(
                status,
                axum::http::StatusCode::SERVICE_UNAVAILABLE,
                "{route}: {:?}",
                why.0
            );
        }
        assert_eq!(worst(&levels), Some(tracing::Level::INFO));
    }

    /// A structured search over an index in another shape says so in its
    /// `errors`, as it did, and logs it at `info`, not as a failed search.
    #[tokio::test]
    async fn a_structured_search_of_an_index_in_another_shape_is_logged_at_info() {
        let tmp = tempfile::tempdir().unwrap();
        index_in_another_shape(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let (levels, _guard) = record_levels();
        let r = search(&s, "", None, 10, None).await;
        let step = "unified_grid_and_search_index/unified_grid_and_search_index";
        assert!(
            r.errors
                .iter()
                .any(|e| e.starts_with("structured search:") && e.contains(step)),
            "{:?}",
            r.errors
        );
        assert!(r.not_now && groups(&s, "", "kind").await.not_now);
        assert_eq!(worst(&levels), Some(tracing::Level::INFO));
    }

    /// Each person key reads the search terms in its role: a handle by its
    /// one value, a quoted name whole, a bare name or part of an address
    /// in part, `with:` in any role, `-` the rows without. `author:` is
    /// `from:`, which also finds an author known by name alone.
    #[tokio::test]
    async fn a_person_is_found_in_the_role_the_key_names() {
        let tmp = tempfile::tempdir().unwrap();
        mail(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        for (q, want) in [
            ("from:Ann@Example.com", vec!["m-1"]),
            ("author:ann", vec!["m-1"]),
            ("from:email:bo@example.com", vec!["m-2"]),
            ("from:claude", vec!["m-3"]),
            // Quoted, a name is matched whole, case-blind.
            (r#"author:"ann""#, vec!["m-1"]),
            (r#"author:"An""#, vec![]),
            (r#"from:"claude-opus""#, vec!["m-3"]),
            (r#"-author:"claude-opus""#, vec!["m-2", "m-1"]),
            ("to:ann@example.com", vec!["m-2"]),
            ("cc:cy@example.com", vec!["m-1"]),
            ("to:cy@example.com", vec![]),
            ("recipient:cy@example.com", vec!["m-1"]),
            ("with:ann@example.com", vec!["m-2", "m-1"]),
            ("involves:cy", vec!["m-1"]),
            ("-with:ann@example.com", vec!["m-3"]),
            ("with:ann@example.com kind:Email -from:bo", vec!["m-1"]),
        ] {
            let r = search(&s, q, None, 10, None).await;
            assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
            assert_eq!(uuids(&r), want, "{q}");
        }
    }

    /// A contact's card is about its person: `with:` finds it by any of
    /// its handles or names, and `from:` does not, since nobody wrote it.
    #[tokio::test]
    async fn with_finds_the_card_about_a_person_and_from_does_not() {
        use datalib_schema::search_terms::SearchTermKind::About;
        let tmp = tempfile::tempdir().unwrap();
        let card = document_row("card-ann", "2026-01-01T09:00:00+00:00", "Contact")
            .build()
            .unwrap();
        let message = document_row("m-ann", "2026-01-02T09:00:00+00:00", "Email")
            .author(Some("Ann".to_string()))
            .author_handle(Some("email:ann@example.com".to_string()))
            .build()
            .unwrap();
        index_rows_with_terms(
            tmp.path(),
            vec![
                (
                    card,
                    vec![(About, "email:ann@example.com"), (About, "Ann Example")],
                ),
                (message, Vec::new()),
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;
        for (q, want) in [
            ("with:ann@example.com", vec!["m-ann", "card-ann"]),
            (r#"with:"Ann Example""#, vec!["card-ann"]),
            ("from:ann@example.com", vec!["m-ann"]),
        ] {
            let r = search(&s, q, None, 10, None).await;
            assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
            assert_eq!(uuids(&r), want, "{q}");
        }
    }

    /// A person key's values come from the search terms of its kinds,
    /// most rows first, among the rows the rest of the query keeps.
    #[tokio::test]
    async fn a_person_key_suggests_handles_and_names() {
        let tmp = tempfile::tempdir().unwrap();
        mail(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let values = |key: &str, typed: &str, q: &str| {
            let params = columns::ValuesParams {
                key: key.into(),
                typed: typed.into(),
                q: q.into(),
            };
            let s = s.clone();
            async move {
                let got = search_values(State(s), Query(params)).await.unwrap().0;
                got.into_iter().map(|v| v.value).collect::<Vec<_>>()
            }
        };
        assert_eq!(
            values("from", "ann", "").await,
            ["Ann", "email:ann@example.com"]
        );
        assert_eq!(
            values("with", "example.com", "").await,
            [
                "email:ann@example.com",
                "email:bo@example.com",
                "email:cy@example.com"
            ]
        );
        assert_eq!(
            values("to", "", "from:bo@example.com").await,
            ["email:ann@example.com"]
        );
        // Any part of a value, case-blind, by trigram or, shorter, by
        // reading every value.
        assert_eq!(
            values("from", "XAMPLE.c", "").await,
            ["email:ann@example.com", "email:bo@example.com"]
        );
        assert_eq!(
            values("from", "nn", "").await,
            ["Ann", "email:ann@example.com"]
        );
    }

    /// Picard writes as "Jean-Luc" by email and Slack; Riker, as "Will",
    /// writes to Picard's address; Troi writes to Riker.
    async fn bridge(root: &std::path::Path) {
        use datalib_schema::search_terms::SearchTermKind::To;
        let from = |uuid: &str, at: &str, name: &str, handle: &str| {
            document_row(uuid, at, "Email")
                .author(Some(name.to_string()))
                .author_handle(Some(handle.to_string()))
                .build()
                .unwrap()
        };
        index_rows_with_terms(
            root,
            vec![
                (
                    from(
                        "b-1",
                        "2026-01-01T09:00:00+00:00",
                        "Jean-Luc",
                        "email:jlp@e.org",
                    ),
                    Vec::new(),
                ),
                (
                    from(
                        "b-2",
                        "2026-01-02T09:00:00+00:00",
                        "Jean-Luc",
                        "slack:T1/U_JLP",
                    ),
                    Vec::new(),
                ),
                (
                    from(
                        "b-3",
                        "2026-01-03T09:00:00+00:00",
                        "Will",
                        "email:wtr@e.org",
                    ),
                    vec![(To, "email:jlp@e.org")],
                ),
                (
                    from(
                        "b-4",
                        "2026-01-04T09:00:00+00:00",
                        "Deanna",
                        "email:troi@e.org",
                    ),
                    vec![(To, "email:wtr@e.org")],
                ),
            ],
        )
        .await;
    }

    /// A name reaches the handles seen under it: Picard is "Jean-Luc" on
    /// his rows, so `to:jean` finds what was sent to his address, though
    /// the address itself holds no "jean".
    #[tokio::test]
    async fn a_name_finds_the_handles_seen_under_it() {
        let tmp = tempfile::tempdir().unwrap();
        bridge(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        for (q, want) in [
            ("to:jean", vec!["b-3"]),
            (r#"to:"Jean-Luc""#, vec!["b-3"]),
            (r#"to:"Jean""#, vec![]),
            ("with:will", vec!["b-4", "b-3"]),
            ("from:jean", vec!["b-2", "b-1"]),
        ] {
            let r = search(&s, q, None, 10, None).await;
            assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
            assert_eq!(uuids(&r), want, "{q}");
        }
    }

    /// A contact is every handle linked to it, a merged-away contact's
    /// too, read when the search runs: a link made after
    /// a search changes the next one. A contact the store lacks, or a root
    /// with no contacts app, is refused by name.
    #[tokio::test]
    async fn a_contact_is_every_handle_linked_to_it() {
        use datalib_contacts::{store_path, Store};
        let tmp = tempfile::tempdir().unwrap();
        bridge(tmp.path()).await;
        let s = index_over(tmp.path()).await;
        let refused = search(&s, "from:contact:nobody", None, 10, None).await;
        assert!(
            refused.refused.iter().any(|r| r.contains("contacts app")),
            "{:?}",
            refused.refused
        );

        let email = |s: &str| datalib_handle::Handle::email(s).unwrap();
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        let picard = store
            .create("Captain", &[email("jlp@e.org")])
            .await
            .unwrap();
        store.close().await;

        let found = |q: String| {
            let s = s.clone();
            async move {
                let r = search(&s, &q, None, 10, None).await;
                assert!(r.refused.is_empty() && r.errors.is_empty(), "{q}: {r:?}");
                uuids(&r).iter().map(|u| u.to_string()).collect::<Vec<_>>()
            }
        };
        assert_eq!(found(format!("from:contact:{picard}")).await, ["b-1"]);
        assert_eq!(
            found(format!("with:contact:{picard}")).await,
            ["b-3", "b-1"]
        );

        // Linking his Slack handle widens the next search at once.
        let store = Store::open(&store_path(tmp.path())).await.unwrap();
        store
            .link(
                &datalib_handle::Handle::slack("T1", "U_JLP").unwrap(),
                &picard,
                datalib_contacts::WhenHeld::Refuse,
                &datalib_contacts::HandleFrom::default(),
            )
            .await
            .unwrap();
        store.close().await;
        assert_eq!(
            found(format!("from:contact:{picard}")).await,
            ["b-2", "b-1"]
        );

        let unknown = search(&s, "from:contact:no-such-id", None, 10, None).await;
        assert!(
            unknown
                .refused
                .iter()
                .any(|r| r.contains("no contact `no-such-id`")),
            "{:?}",
            unknown.refused
        );

        let params = columns::ValuesParams {
            key: "from".into(),
            typed: "capt".into(),
            q: String::new(),
        };
        let offered = search_values(State(s.clone()), Query(params))
            .await
            .unwrap()
            .0;
        assert_eq!(offered[0].value, format!("contact:{picard}"));
        assert_eq!(offered[0].label.as_deref(), Some("Captain"));
    }

    /// The index the applet serves over `root`, opened by its own
    /// [`Index::open`], with the embedding model every test in this binary
    /// shares ([`shared_embedder`]).
    pub(super) async fn index_over(root: &std::path::Path) -> Index {
        let mut s = Index::open(
            root.to_path_buf(),
            models::ModelGate::new(root, Ok(datalib_search_fixture::models_dir())),
            ONE_SEARCH_DEADLINE,
        )
        .await
        .expect("open an index");
        s.local_embedder = shared_embedder();
        s
    }

    /// The embedding model, verified by the applet's own
    /// [`open_with_models_verified`] and loaded once for the whole test
    /// binary: each test's own would hash the model's 300 MB again (its
    /// verified stamp lives beside the model, in that test's root) and
    /// load it again. Verified on a thread of its own, since a test's
    /// runtime cannot block on another.
    fn shared_embedder() -> Arc<local_embedder::LocalEmbedder> {
        static SHARED: std::sync::OnceLock<(
            tempfile::TempDir,
            Arc<local_embedder::LocalEmbedder>,
        )> = std::sync::OnceLock::new();
        SHARED
            .get_or_init(|| {
                let root = super::search_tests::fixture_root();
                let opened = std::thread::scope(|scope| {
                    scope
                        .spawn(|| {
                            tokio::runtime::Runtime::new()
                                .expect("a runtime to verify the model on")
                                .block_on(open_with_models_verified(
                                    root.path().to_path_buf(),
                                    datalib_search_fixture::models_dir(),
                                ))
                        })
                        .join()
                        .expect("verifying the model panicked")
                })
                .expect("open an index with the embedding model verified");
                (root, opened.local_embedder)
            })
            .1
            .clone()
    }

    pub(super) async fn search(
        s: &Index,
        q: &str,
        offset: Option<usize>,
        limit: usize,
        sort: Option<&str>,
    ) -> SearchResponse {
        let params = SearchParams {
            q: Some(q.to_string()),
            limit: Some(limit),
            offset,
            sort: sort.map(String::from),
            through: None,
            among: None,
            within: None,
            tab: None,
            rankings: None,
        };
        search_handler(State(s.clone()), Query(params)).await.0
    }

    /// One part of what a search merges, on its own, read the way a search
    /// reads its pages: what each part finds has rules of its own, and the
    /// merged answer would hide a part's misses behind another's hits.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Part {
        Words,
        Meaning,
        Pictures,
    }

    pub(super) async fn search_part(
        s: &Index,
        q: &str,
        part: Part,
        offset: usize,
        limit: usize,
    ) -> SearchResponse {
        let parsed = parse_query(q);
        assert_eq!(parsed.refusal(), None, "{q}");
        let (parsed, _) = with_people(s, q, parsed).await.unwrap();
        let ranking = match part {
            Part::Words => words_ranking(s, &parsed).await,
            Part::Meaning => meaning_ranking(s, &parsed).await.map(|m| m.text),
            Part::Pictures => meaning_ranking(s, &parsed).await.map(|m| m.pictures),
        };
        let answered = async {
            let list = landed(s, &parsed, ranking?).await?;
            let (mut rows, next_offset) = page_rows(s, &parsed, &list, offset, limit).await?;
            let sources = columns::Sources::read(&s.root);
            for row in &mut rows {
                sources.resolve(row);
                row.link = link_of(row);
            }
            Ok::<_, SearchFailure>((rows, list.len(), next_offset))
        };
        match answered.await {
            Ok((rows, total, next_offset)) => SearchResponse {
                rows,
                total: total as u64,
                next_offset,
                query_echo: serde_json::json!({ "search_error": null }),
                ..SearchResponse::unread(Vec::new())
            },
            Err(e) => SearchResponse {
                query_echo: serde_json::json!({ "search_error": e.to_string() }),
                ..SearchResponse::unread(Vec::new())
            },
        }
    }

    pub(super) fn uuids(r: &SearchResponse) -> Vec<&str> {
        r.rows.iter().map(|row| row.uuid.as_str()).collect()
    }

    /// The first page of an order newest first by a date says how many
    /// rows are still to come, so the grid opens below them; any other
    /// order says nothing. The stamps to come are centuries out so the
    /// calendar cannot reach them.
    #[tokio::test]
    async fn a_newest_first_date_order_says_where_now_falls() {
        let tmp = tempfile::tempdir().unwrap();
        index_chats(
            tmp.path(),
            &[
                ("past-1", "2020-01-01T09:00:00+00:00"),
                ("past-2", "2020-01-02T09:00:00+00:00"),
                ("past-3", "2020-01-03T09:00:00+00:00"),
                ("ahead-1", "2900-01-01T09:00:00+00:00"),
                ("ahead-2", "2900-01-02T09:00:00+00:00"),
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;
        let now_at = |r: SearchResponse| r.now_at;

        assert_eq!(now_at(search(&s, "", None, 2, None).await), Some(2));
        assert_eq!(
            now_at(search(&s, "", None, 2, Some("created_at:desc")).await),
            Some(2)
        );
        assert_eq!(
            now_at(search(&s, "", None, 2, Some("created_at")).await),
            None
        );
        assert_eq!(now_at(search(&s, "", None, 2, Some("kind")).await), None);
        assert_eq!(now_at(search(&s, "", Some(2), 2, None).await), None);
    }

    /// Following `next_offset` from the first page reads every row once,
    /// newest first, all at one commit; a seal in between is a new search,
    /// answered at the new commit, so the client can tell what it holds
    /// is stale.
    #[tokio::test]
    async fn pages_read_the_search_once_and_a_seal_starts_a_new_one() {
        let tmp = tempfile::tempdir().unwrap();
        index_chats(
            tmp.path(),
            &[
                ("c-1", "2026-01-01T09:00:00+00:00"),
                ("c-2", "2026-01-02T09:00:00+00:00"),
                ("c-3", "2026-01-03T09:00:00+00:00"),
                ("c-4", "2026-01-04T09:00:00+00:00"),
                ("c-5", "2026-01-05T09:00:00+00:00"),
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;

        let first = search(&s, "", None, 2, None).await;
        assert_eq!(uuids(&first), ["c-5", "c-4"]);
        assert_eq!((first.total, first.next_offset), (5, Some(2)));
        let at = first
            .at
            .clone()
            .expect("a committed index answers with its commit");
        let key = results::Key {
            q: String::new(),
            sort: Vec::new(),
            within: Vec::new(),
            at: Some(at.clone()),
            vectors: None,
        };
        assert!(
            s.results.get(&key).is_some(),
            "the list is kept for the next page"
        );

        let second = search(&s, "", first.next_offset, 2, None).await;
        assert_eq!(uuids(&second), ["c-3", "c-2"]);
        let last = search(&s, "", second.next_offset, 2, None).await;
        assert_eq!(uuids(&last), ["c-1"]);
        assert_eq!(last.next_offset, None);
        assert_eq!([&second.at, &last.at], [&first.at, &first.at]);

        index_chats(tmp.path(), &[("c-6", "2026-01-06T09:00:00+00:00")]).await;
        let after = search(&s, "", Some(2), 2, None).await;
        assert_ne!(after.at.as_deref(), Some(at.as_str()));
        assert_eq!(after.total, 6);
        assert_eq!(uuids(&after), ["c-4", "c-3"]);
    }

    /// An index the search cannot read is said, as an error the grid
    /// shows, not answered as an empty result.
    #[tokio::test]
    async fn a_search_the_index_cannot_answer_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let pool = datalib_etl_render::grid_index::open_index(
            &datalib_runtime::layout::grid_index_db(tmp.path()),
        )
        .await
        .unwrap();
        for ddl in [
            test_sql!("DROP TABLE datalib_nodes"),
            test_sql!("CREATE TABLE datalib_nodes (only_column TEXT)"),
        ] {
            ddl.query().execute(&pool).await.unwrap();
        }
        test_sql!("UPDATE store_generation SET generation = generation + 1")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let s = index_over(tmp.path()).await;

        let r = search(&s, "", None, 10, None).await;
        assert!(r.rows.is_empty());
        assert_eq!(r.total, 0);
        assert_eq!(r.errors.len(), 1, "{:?}", r.errors);
        assert!(r.errors[0].contains("no such column"), "{:?}", r.errors);

        let g = groups(&s, "", "kind").await;
        assert!(g.groups.is_empty());
        assert_eq!(g.errors.len(), 1, "{:?}", g.errors);

        let params = map::MatchParams {
            q: Some("source:enterprise".to_string()),
        };
        let matched = map::matches_handler(State(s), Query(params)).await.0;
        assert!(matched.document_uuids.is_empty());
        assert_eq!(matched.errors.len(), 1, "{:?}", matched.errors);
    }

    fn row(snippet: &str) -> SearchRow {
        SearchRow {
            snippet: snippet.into(),
            ..SearchRow::default()
        }
    }

    fn ranking(documents: &[(&str, f64, &str)]) -> Ranking {
        documents
            .iter()
            .map(|(uuid, score, matched)| {
                let hit = SearchHit {
                    score: *score,
                    item: Some(matched.to_string()),
                    words: None,
                    passage: None,
                };
                (uuid.to_string(), hit)
            })
            .collect()
    }

    fn order(ranking: &Ranking) -> Vec<&str> {
        ranking.iter().map(|(uuid, _)| uuid.as_str()).collect()
    }

    /// A document both rankings found is one entry, shown with the first
    /// ranking's hit and scored by both, so one near the top of two beats
    /// one at the top of one.
    #[test]
    fn fusion_lists_each_document_once_with_the_first_rankings_hit() {
        let fused = fuse(&[
            (
                0.75,
                ranking(&[
                    ("away-team-chat", 1.0, "warp core breach"),
                    ("email", 1.0, "warp"),
                ]),
            ),
            (
                1.0,
                ranking(&[
                    ("lone-top", 1.0, "a chunk"),
                    ("away-team-chat", 1.0, ""),
                    ("email", 1.0, ""),
                ]),
            ),
        ]);
        assert_eq!(order(&fused), ["away-team-chat", "email", "lone-top"]);
        assert_eq!(fused[0].1.item.as_deref(), Some("warp core breach"));
        let k = FUSED_WEIGHT.k;
        assert_eq!(fused[0].1.score, 0.75 / (k + 1.0) + 1.0 / (k + 2.0));
        assert_eq!(fused[2].1.score, 1.0 / (k + 1.0));
    }

    /// Unweighted, the top of each ranking tied and the words' won, so a
    /// query asked in other words than the document's lost its best match
    /// by meaning to any document holding one of its words.
    #[test]
    fn the_top_by_meaning_outranks_the_top_by_words_alone() {
        let fused = fuse(&[
            (
                FUSED_WEIGHT.words,
                ranking(&[("holds-a-word", 3.0, "warp")]),
            ),
            (
                FUSED_WEIGHT.meaning,
                ranking(&[("means-it", 0.8, "a chunk")]),
            ),
        ]);
        assert_eq!(order(&fused), ["means-it", "holds-a-word"]);
    }

    /// Text and pictures are one ranking by meaning: a document is placed
    /// once, at whichever of them is nearer, and keeps that one's hit.
    #[test]
    fn meaning_ranks_each_document_at_its_nearer_text_or_picture() {
        let text = ranking(&[
            ("memo", 0.74, "a chunk"),
            ("photo-album", 0.70, "a caption"),
            ("tie", 0.68, "the text"),
        ]);
        let pictures = ranking(&[
            ("photo-album", 0.79, "a picture"),
            ("snapshot", 0.72, "a picture"),
            ("tie", 0.68, "the picture"),
        ]);
        let meaning = nearest_first(text, pictures);
        assert_eq!(order(&meaning), ["photo-album", "memo", "snapshot", "tie"]);
        assert_eq!(meaning[0].1.item.as_deref(), Some("a picture"));
        assert_eq!(meaning[3].1.item.as_deref(), Some("the text"));
    }

    /// A hit shows the words it matched; one that matched nothing readable
    /// (markup alone) keeps the row's own opening words rather
    /// than blanking the Contents cell.
    #[test]
    fn a_hit_shows_its_words_unless_it_has_none() {
        let mut matched = row("opening words");
        let quoted = |words: &str| results::Quoted {
            words: words.to_string(),
            at: Some(Box::new(QuotedAt {
                node: "u".into(),
                chunk: None,
                from: 900,
                hash: "0".into(),
            })),
        };
        show_hit(&mut matched, 0.9, Some(&quoted("the words it matched")));
        assert_eq!(matched.score, Some(0.9));
        assert_eq!(matched.snippet, "the words it matched");
        assert!(matched.quoted_at.is_some());

        let mut unreadable = row("opening words");
        show_hit(&mut unreadable, 0.5, Some(&quoted("")));
        assert_eq!(unreadable.score, Some(0.5));
        assert_eq!(unreadable.snippet, "opening words");
        assert!(unreadable.quoted_at.is_none());
    }

    pub(super) async fn groups(s: &Index, q: &str, by: &str) -> GroupsResponse {
        let params = GroupParams {
            q: Some(q.to_string()),
            by: by.to_string(),
        };
        groups_handler(State(s.clone()), Query(params)).await.0
    }

    pub(super) async fn search_within(
        s: &Index,
        q: &str,
        within: &str,
        limit: usize,
    ) -> SearchResponse {
        let params = SearchParams {
            q: Some(q.to_string()),
            limit: Some(limit),
            offset: None,
            sort: None,
            through: None,
            among: None,
            within: Some(within.to_string()),
            tab: None,
            rankings: None,
        };
        search_handler(State(s.clone()), Query(params)).await.0
    }

    async fn crew(root: &std::path::Path) {
        index_documents(
            root,
            &[
                ("log-1", "2026-01-01T09:00:00+00:00", "Log", Some("picard")),
                ("log-2", "2026-01-02T09:00:00+00:00", "Log", Some("riker")),
                ("log-3", "2026-01-03T09:00:00+00:00", "Log", Some("picard")),
                ("note-1", "2026-01-04T09:00:00+00:00", "Note", None),
                ("note-2", "2026-01-05T09:00:00+00:00", "Note", Some("data")),
            ],
        )
        .await;
    }

    /// Every group comes with its true count and its newest row, whose
    /// labels the grid shows the group by before any of its rows are read;
    /// a nested group names a value in each column, a missing one as null.
    #[tokio::test]
    async fn a_search_falls_into_groups_each_counted_with_its_newest_row() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let by_kind = groups(&s, "", "kind").await;
        assert!(by_kind.errors.is_empty(), "{:?}", by_kind.errors);
        let mut got: Vec<(Vec<Option<String>>, u64, String)> = by_kind
            .groups
            .iter()
            .map(|g| (g.values.clone(), g.count, g.sample.uuid.clone()))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                (vec![Some("Log".into())], 3, "log-3".into()),
                (vec![Some("Note".into())], 2, "note-2".into()),
            ]
        );
        assert!(by_kind.at.is_some());

        let nested = groups(&s, "", "kind,author").await;
        let mut paths: Vec<(Vec<Option<String>>, u64)> = nested
            .groups
            .iter()
            .map(|g| (g.values.clone(), g.count))
            .collect();
        paths.sort();
        assert_eq!(
            paths,
            [
                (vec![Some("Log".into()), Some("picard".into())], 2),
                (vec![Some("Log".into()), Some("riker".into())], 1),
                (vec![Some("Note".into()), None], 1),
                (vec![Some("Note".into()), Some("data".into())], 1),
            ]
        );
    }

    /// A group's rows are a search of their own: paged, newest first, and
    /// a group with no value in a column is the rows with none.
    #[tokio::test]
    async fn a_group_lists_its_own_rows() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let logs = search_within(&s, "", r#"[["kind","Log"]]"#, 2).await;
        assert_eq!(uuids(&logs), ["log-3", "log-2"]);
        assert_eq!((logs.total, logs.next_offset), (3, Some(2)));

        let unsigned = search_within(&s, "", r#"[["kind","Note"],["author",null]]"#, 10).await;
        assert_eq!(uuids(&unsigned), ["note-1"]);
    }

    /// A column no row value can group, or a group that does not read,
    /// is said rather than answered as the whole search.
    #[tokio::test]
    async fn a_grouping_that_does_not_read_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let by_score = groups(&s, "", "score").await;
        assert!(by_score.groups.is_empty());
        assert_eq!(by_score.errors.len(), 1, "{:?}", by_score.errors);

        let garbled = search_within(&s, "", "kind:Log", 10).await;
        assert!(garbled.rows.is_empty());
        assert_eq!(garbled.errors.len(), 1, "{:?}", garbled.errors);
    }

    /// Each column of a sort breaks the ties of the one before; a sort
    /// that puts score beside a column is refused, and the default order
    /// shown.
    #[tokio::test]
    async fn a_sort_of_several_columns_breaks_ties_in_turn() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let r = search(&s, "", None, 10, Some("kind:desc,created_at:asc")).await;
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(uuids(&r), ["note-1", "note-2", "log-1", "log-2", "log-3"]);

        let refused = search(&s, "", None, 10, Some("kind,score")).await;
        assert_eq!(refused.errors.len(), 1, "{:?}", refused.errors);
        assert_eq!(
            uuids(&refused),
            ["note-2", "note-1", "log-3", "log-2", "log-1"]
        );
    }

    /// A key the search does not have is refused by name, by the search
    /// and by the groups, rather than quietly matching every row. It is
    /// a refusal, not an error: mid-keystroke, `is:do` is a filter not
    /// yet finished, and the grid toasted every error it was handed.
    #[tokio::test]
    async fn an_unknown_key_is_refused_not_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let r = search(&s, "rank:captain", None, 10, None).await;
        assert!(r.rows.is_empty());
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        assert_eq!(r.refused.len(), 1, "{:?}", r.refused);
        assert!(r.refused[0].contains("`rank:`"), "{:?}", r.refused);

        let g = groups(&s, "rank:captain", "kind").await;
        assert!(g.groups.is_empty());
        assert!(g.errors.is_empty(), "{:?}", g.errors);
        assert_eq!(g.refused.len(), 1, "{:?}", g.refused);

        let org = search(&s, "org:*", None, 10, None).await;
        assert!(
            org.refused.is_empty() && org.errors.is_empty(),
            "a key every column now has: {:?} {:?}",
            org.refused,
            org.errors
        );
    }

    /// `author:*` (`from:*`, through the search terms) is the rows with an
    /// author, `-author:*` the ones without.
    #[tokio::test]
    async fn a_star_keeps_the_rows_with_a_value() {
        let tmp = tempfile::tempdir().unwrap();
        crew(tmp.path()).await;
        let s = index_over(tmp.path()).await;

        let signed = search(&s, "author:*", None, 10, None).await;
        assert_eq!(uuids(&signed), ["note-2", "log-3", "log-2", "log-1"]);
        let unsigned = search(&s, "-author:*", None, 10, None).await;
        assert_eq!(uuids(&unsigned), ["note-1"]);
    }

    /// A sort the grid names reorders the whole search, not the page; one
    /// this build does not know says so and answers in the default order.
    #[tokio::test]
    async fn a_sort_orders_the_whole_search_and_an_unknown_one_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        index_chats(
            tmp.path(),
            &[
                ("c-1", "2026-01-01T09:00:00+00:00"),
                ("c-2", "2026-01-02T09:00:00+00:00"),
                ("c-3", "2026-01-03T09:00:00+00:00"),
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;

        let oldest = search(&s, "", None, 2, Some("created_at:asc")).await;
        assert_eq!(uuids(&oldest), ["c-1", "c-2"]);
        assert!(oldest.errors.is_empty(), "{:?}", oldest.errors);

        let unknown = search(&s, "", None, 2, Some("warp_factor")).await;
        assert_eq!(uuids(&unknown), ["c-3", "c-2"]);
        assert_eq!(unknown.errors.len(), 1, "{:?}", unknown.errors);
    }

    /// "Oldest first" and "smallest first" once opened on every row with
    /// no date or no size, and a lowercase name sorted after every capital.
    #[tokio::test]
    async fn a_sort_puts_rows_with_no_value_last_either_way_and_ignores_case() {
        let tmp = tempfile::tempdir().unwrap();
        let row = |uuid: &str, created: &str, author: Option<&str>, size: Option<i64>| {
            let mut row = document_row(uuid, created, "Chat")
                .author(author.map(String::from))
                .build()
                .unwrap();
            row.size_bytes = size;
            row
        };
        let mut undated = row("no-date", "2026-01-02T09:00:00+00:00", None, None);
        undated.created_at = None;
        index_rows(
            tmp.path(),
            vec![
                row(
                    "old",
                    "2026-01-01T09:00:00+00:00",
                    Some("jlpicard"),
                    Some(10),
                ),
                row("new", "2026-01-03T09:00:00+00:00", Some("Worf"), Some(30)),
                row("blank", "2026-01-02T09:00:00+00:00", Some(""), Some(20)),
                undated,
            ],
        )
        .await;
        let s = index_over(tmp.path()).await;
        let order = |sort: &'static str| {
            let s = &s;
            async move {
                let r = search(s, "", None, 10, Some(sort)).await;
                assert!(r.errors.is_empty(), "{sort}: {:?}", r.errors);
                uuids(&r).iter().map(|u| u.to_string()).collect::<Vec<_>>()
            }
        };

        assert_eq!(
            order("created_at:asc").await,
            ["old", "blank", "new", "no-date"]
        );
        assert_eq!(
            order("created_at:desc").await,
            ["new", "blank", "old", "no-date"]
        );
        assert_eq!(
            order("size_bytes:asc").await,
            ["old", "blank", "new", "no-date"]
        );
        assert_eq!(
            order("size_bytes:desc").await,
            ["new", "blank", "old", "no-date"]
        );

        let authors = order("author_ref:asc").await;
        assert_eq!(authors[..2], ["old", "new"], "jlpicard sorts before Worf");
        let backwards = order("author_ref:desc").await;
        assert_eq!(backwards[..2], ["new", "old"]);
        for blanks in [&authors, &backwards] {
            assert!(
                blanks[2..].contains(&"blank".to_string())
                    && blanks[2..].contains(&"no-date".to_string()),
                "a blank name and no name come last: {blanks:?}"
            );
        }
    }
}
