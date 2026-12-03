//! The work a problems read does is bounded by its answer, not by the
//! library (#2118). Each test seeds a library with many problems the
//! request has no business with, counts what the request's statements did
//! (the numbers a request's `X-Datalib-Sql-Work` carries), and checks it
//! against a [`Budget`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_schema::grid_rows::GridRow;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, ProblemRowColumn, Reason, Scope};
use datalib_schema::problems::{Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};
use datalib_sql_work::Budget;
use datalib_table::BulkUpsertable;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::problems::{Ids, ProblemsQuery};
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use super::dolt_backend_integration::{commit, insert_rows, writer};

/// How many problems each step the request is not about holds.
const ELSEWHERE: usize = 2_000;
/// How many other records of the document's own source a download had a
/// problem with, and render linked to a row, in `entity_items`.
const LINKED_ELSEWHERE: usize = ELSEWHERE;

const NOT_TEMP_COPIED: &str = "unified_grid_and_search_index.insert_temp_problem";
const LISTED: &str = "step_problems.list_problems";
const CACHED: &str = "unified_grid_and_search_index.insert_cached_problems";

fn problem(source: &str, stage: Stage, scope: Scope, sample: &str) -> ProblemRow {
    ProblemRow::new(
        source,
        stage,
        scope,
        None,
        Outcome::Dropped,
        Problem::record(Reason::RenderFailed, sample).severity(Severity::Warning),
        None,
    )
}

fn fetch(source: &str, key: &str) -> ProblemRow {
    ProblemRow::new(
        source,
        Stage::Fetch,
        Scope::Entity(key),
        None,
        Outcome::Dropped,
        Problem::record(Reason::FetchFailed, "404").severity(Severity::Error),
        None,
    )
}

fn message(uuid: &str, document: &str, source: &str) -> GridRow {
    let row = GridRow::builder()
        .uuid(uuid)
        .provider(Provider::Test)
        .kind(datalib_schema::kinds::Kind::new("Test"))
        .source_label("Test")
        .conversation_uuid(document)
        .body("hello")
        .document_uuid(Some(document.to_string()))
        .build()
        .unwrap();
    GridRow {
        source_id: Some(source.to_string()),
        ..row
    }
}

/// A download's store holding `rows`, sealed.
/// Names `step` in the root's `config.toml`: a reader of every step's
/// problems reads the steps the config names.
fn name_in_config(root: &Path, step: &str) {
    use std::io::Write;
    let mut config = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("config.toml"))
        .unwrap();
    writeln!(config, "[[steps]]\nid = \"{step}\"\ncommand = \"true\"\n").unwrap();
}

async fn raw_store(root: &Path, step: &str, rows: &[ProblemRow]) -> PathBuf {
    name_in_config(root, step);
    let path = root.join(step).join("entities.doltlite_db");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let pool = datalib_etl::doltlite_raw::open(&path, &[]).await.unwrap();
    let insert = Sql::dynamic(test_sql_id!(), datalib_table::insert_sql::<ProblemRow>());
    let mut tx = pool.begin().await.unwrap();
    for row in rows {
        row.bind_into(insert.query())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    datalib_etl::doltlite_raw::commit_run(&pool, "seal")
        .await
        .unwrap();
    pool.close().await;
    path
}

/// A render's store: `document`'s own rows, rows of other documents, and
/// which row each linked raw record is.
fn render_store(
    root: &Path,
    step: &str,
    document: (&str, &[ProblemRow]),
    others: &[ProblemRow],
    linked: &[(String, String)],
) -> PathBuf {
    name_in_config(root, step);
    let store = IndexedMarkdownStore::open(&root.join(step)).unwrap();
    store.put_document_problems(document.0, document.1).unwrap();
    store
        .replace_stage_problems(Stage::GridRow, others)
        .unwrap();
    store.replace_entity_items(linked).unwrap();
    store.commit("render").unwrap();
    let path = store_path(root, step);
    store.close();
    path
}

fn store_path(root: &Path, step: &str) -> PathBuf {
    let dir = root.join(step);
    std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "doltlite_db"))
        .unwrap_or_else(|| panic!("no store in {}", dir.display()))
}

/// Two sources. The Enterprise's document `log-1` has one row of its
/// own and one download problem linked to its message; the Enterprise
/// has [`ELSEWHERE`] problems on other documents and records besides,
/// and the Defiant as many again in each of its steps.
struct Library {
    root: PathBuf,
    repo: DoltRepo,
    own: ProblemRow,
    linked: ProblemRow,
    stores: Vec<PathBuf>,
}

async fn library() -> Library {
    datalib_sql_work::budget::start_counting();
    let dir = tempfile::TempDir::with_prefix("datalib-problems-work-")
        .unwrap()
        .keep();
    let root = dir.clone();
    let index = writer(&root).await;
    insert_rows(
        &index,
        &[
            message("log-1-row", "log-1", "enterprise"),
            message("msg-1", "log-1", "enterprise"),
            message("msg-other", "log-2", "enterprise"),
        ],
    )
    .await;
    commit(&index, "rows").await;
    index.close().await;

    let own = problem(
        "enterprise",
        Stage::Render,
        Scope::Markdown("log-1"),
        "stardate",
    );
    let linked = fetch("enterprise", "messages:1");
    let elsewhere = |source: &str, stage| -> Vec<ProblemRow> {
        (0..ELSEWHERE)
            .map(|i| {
                let doc = format!("{source}-doc-{i}");
                problem(source, stage, Scope::Markdown(&doc), &doc)
            })
            .collect()
    };
    let fetched_elsewhere = |source: &str| -> Vec<ProblemRow> {
        (0..ELSEWHERE)
            .map(|i| fetch(source, &format!("messages:other-{i}")))
            .collect()
    };
    let mut links = vec![("messages:1".to_string(), "msg-1".to_string())];
    links
        .extend((0..LINKED_ELSEWHERE).map(|i| (format!("messages:other-{i}"), "msg-other".into())));
    let mut enterprise_raw = fetched_elsewhere("enterprise");
    enterprise_raw.push(linked.clone());
    let stores = vec![
        raw_store(&root, "enterprise/ingest", &enterprise_raw).await,
        render_store(
            &root,
            "enterprise/render_markdown",
            ("log-1", std::slice::from_ref(&own)),
            &elsewhere("enterprise", Stage::GridRow),
            &links,
        ),
        raw_store(&root, "defiant/ingest", &fetched_elsewhere("defiant")).await,
        render_store(
            &root,
            "defiant/render_markdown",
            ("defiant-log", &[]),
            &elsewhere("defiant", Stage::GridRow),
            &[],
        ),
    ];
    let repo = DoltRepo::open(Arc::new(root.clone())).await.unwrap();
    Library {
        root,
        repo,
        own,
        linked,
        stores,
    }
}

fn opened(stores: &[PathBuf]) -> Vec<usize> {
    stores
        .iter()
        .map(|s| datalib_step_problems::times_opened(s))
        .collect()
}

fn ids(rows: &[ProblemRow]) -> Vec<&str> {
    let mut ids: Vec<&str> = rows.iter().map(|r| r.problem_uuid.as_str()).collect();
    ids.sort();
    ids
}

/// Opening one document read every problem in the library and copied
/// each into a table of the request's own, one `INSERT` a row: 3.8 s on a
/// library of 114k problems, for a banner of none. Now it walks a few rows
/// of its own source's stores, by index, and copies nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_documents_problems_cost_its_problems_not_the_librarys() {
    let lib = library().await;
    // Each store opened reads its catalog, some 80 rows; the problems
    // themselves are a few rows.
    let budget = Budget::rows_scanned(400)
        .runs(LISTED, 0)
        .runs(NOT_TEMP_COPIED, 0)
        .runs(CACHED, 0);
    let (rows, _) = budget
        .check("a document's problems", lib.repo.document_problems("log-1"))
        .await;
    let rows = rows.unwrap();
    let mut want = vec![
        lib.own.problem_uuid.as_str(),
        lib.linked.problem_uuid.as_str(),
    ];
    want.sort();
    assert_eq!(ids(&rows), want);
    let linked = rows
        .iter()
        .find(|r| r.problem_uuid == lib.linked.problem_uuid)
        .unwrap();
    assert_eq!(linked.item_uuid.as_deref(), Some("msg-1"));
}

/// A document's request opened every step's stores. It opens its own
/// source's, once each, and no other source's.
#[tokio::test(flavor = "multi_thread")]
async fn opening_a_document_opens_only_its_own_sources_stores() {
    let lib = library().await;
    let before = opened(&lib.stores);
    lib.repo.document_problems("log-1").await.unwrap();
    let after = opened(&lib.stores);
    let delta: Vec<usize> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
    assert_eq!(
        delta,
        [1, 1, 0, 0],
        "the Enterprise's two stores once each, the Defiant's not at all: {:?}",
        lib.stores
    );
}

/// The loop's record, saying `step` is running.
async fn mark_running(root: &Path, step: &str) {
    use datalib_supervisor_store::record::{LoopState, StepRow};
    use datalib_supervisor_store::state::StateKind;
    let store = datalib_supervisor_store::store::Store::open(root)
        .await
        .unwrap();
    let state = LoopState {
        steps: [(
            step.to_string(),
            StepRow {
                state: Some(StateKind::Running),
                ..Default::default()
            },
        )]
        .into(),
    };
    store
        .save_state(&LoopState::default(), &state)
        .await
        .unwrap();
}

/// What the deadline below allows a request: far more than it takes, and
/// far less than the gateway's 30 s, after which a person sees a 504.
const ANSWERS_WITHIN: Duration = Duration::from_secs(10);

async fn answers<T>(what: &str, work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(ANSWERS_WITHIN, work)
        .await
        .unwrap_or_else(|_| panic!("{what} did not answer within {ANSWERS_WITHIN:?}"))
}

/// During a sync a document request waited on a store being written and
/// the gateway gave up after 30 s. While a step runs, no problems read
/// opens its doltlite store: a document of its source, and each of the
/// problems grid's reads, answer without it.
#[tokio::test(flavor = "multi_thread")]
async fn a_running_steps_store_is_opened_by_no_read() {
    let lib = library().await;
    // The problems grid has read every store once.
    lib.repo
        .problem_keys(&ProblemsQuery::parse(""), &Ids::Any, &[], &[])
        .await
        .unwrap();
    let running = "enterprise/render_markdown";
    mark_running(&lib.root, running).await;
    let store = lib.stores[1].clone();
    // Its writer holds rows it has not sealed.
    let writer = IndexedMarkdownStore::open(&lib.root.join(running)).unwrap();
    writer
        .put_document_problems(
            "log-1",
            &[problem(
                "enterprise",
                Stage::Render,
                Scope::Markdown("log-1"),
                "mid-write",
            )],
        )
        .unwrap();
    let before = datalib_step_problems::times_opened(&store);

    let rows = answers("a document", lib.repo.document_problems("log-1"))
        .await
        .unwrap();
    let mut want = vec![
        lib.own.problem_uuid.as_str(),
        lib.linked.problem_uuid.as_str(),
    ];
    want.sort();
    assert_eq!(
        ids(&rows),
        want,
        "the render's rows as last read, not the ones it is writing"
    );
    let q = ProblemsQuery::parse("");
    let listing = answers(
        "the problem keys",
        lib.repo.problem_keys(&q, &Ids::Any, &[], &[]),
    )
    .await
    .unwrap();
    answers(
        "problems by key",
        lib.repo.problems_by_keys(&listing.uuids[..10]),
    )
    .await
    .unwrap();
    answers(
        "the problem groups",
        lib.repo
            .problem_groups(&q, &Ids::Any, &[ProblemRowColumn::Severity]),
    )
    .await
    .unwrap();
    answers(
        "a column's values",
        lib.repo
            .problem_value_counts(&q, ProblemRowColumn::SourceId, ""),
    )
    .await
    .unwrap();
    assert_eq!(
        datalib_step_problems::times_opened(&store),
        before,
        "a running step's store was opened"
    );
    writer.close();
}

/// The problems grid copied every problem in the library into a table of
/// the request's own on every request. The copy is kept: a request whose
/// stores have not moved reads none of them and copies nothing, and walks
/// what its answer covers; when one source's store moves, only that
/// source's stores are read again.
#[tokio::test(flavor = "multi_thread")]
async fn the_problems_grid_reads_a_store_again_only_once_it_has_moved() {
    let lib = library().await;
    let q = ProblemsQuery::parse("");
    let total = lib
        .repo
        .problem_keys(&q, &Ids::Any, &[], &[])
        .await
        .unwrap()
        .uuids
        .len();
    assert_eq!(total, 4 * ELSEWHERE + 2);

    // Every route walks at most the rows it covers, a few times over.
    let whole = Budget::rows_scanned(4 * total as u64)
        .runs(LISTED, 0)
        .runs(NOT_TEMP_COPIED, 0)
        .runs(CACHED, 0);
    let (listing, _) = whole
        .check(
            "the problem keys",
            lib.repo.problem_keys(&q, &Ids::Any, &[], &[]),
        )
        .await;
    let keys = listing.unwrap().uuids;
    let (page, _) = Budget::rows_scanned(200)
        .runs(LISTED, 0)
        .runs(NOT_TEMP_COPIED, 0)
        .runs(CACHED, 0)
        .check(
            "a page of problems by key",
            lib.repo.problems_by_keys(&keys[..20]),
        )
        .await;
    assert_eq!(page.unwrap().len(), 20);
    let (groups, _) = whole
        .check(
            "the problem groups",
            lib.repo
                .problem_groups(&q, &Ids::Any, &[ProblemRowColumn::Severity]),
        )
        .await;
    assert_eq!(groups.unwrap().groups.len(), 2);
    let (values, _) = whole
        .check(
            "a column's values",
            lib.repo
                .problem_value_counts(&q, ProblemRowColumn::SourceId, ""),
        )
        .await;
    assert_eq!(values.unwrap().len(), 2);

    // The Defiant's download finds one more problem.
    raw_store(
        &lib.root,
        "defiant/ingest",
        &[fetch("defiant", "messages:new")],
    )
    .await;
    let before = opened(&lib.stores);
    let (listing, statements) = Budget::rows_scanned(4 * total as u64)
        .runs(LISTED, 1)
        .runs(NOT_TEMP_COPIED, 0)
        .check(
            "the problem keys once a store moved",
            lib.repo.problem_keys(&q, &Ids::Any, &[], &[]),
        )
        .await;
    assert_eq!(listing.unwrap().uuids.len(), total + 1);
    let delta: Vec<usize> = opened(&lib.stores)
        .iter()
        .zip(&before)
        .map(|(a, b)| a - b)
        .collect();
    assert_eq!(delta, [0, 0, 1, 0], "only the store that moved");
    assert!(
        statements
            .get(CACHED)
            .is_some_and(|w| w.rows <= (2 * ELSEWHERE + 1) as u64),
        "only its source's rows are copied again: {}",
        datalib_sql_work::budget::table(&statements)
    );
}
