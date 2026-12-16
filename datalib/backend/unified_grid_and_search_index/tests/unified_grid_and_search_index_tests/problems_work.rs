//! The work a problems read does is bounded by its answer, not by the
//! library (#2118, #2239). Each test seeds a library with many problems
//! the request has no business with, counts what the request's statements
//! did (the numbers a request's `X-Datalib-Sql-Work` carries), and checks
//! it against a [`Budget`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::datalib_nodes::DatalibNodeColumn;
use datalib_schema::problems::{Outcome, Problem, ProblemRow, Reason, Scope};
use datalib_schema::problems::{Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};
use datalib_sql_work::Budget;
use datalib_table::BulkUpsertable;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::kind_columns::{RowValue, SEVERITY, STEP};
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;

use super::dolt_backend_integration::{commit, file_problems, insert_rows, writer};

/// How many problems each step the request is not about holds.
const ELSEWHERE: usize = 2_000;
/// How many other records of the document's own source a download had a
/// problem with, and render linked to a row, in `entity_items`.
const LINKED_ELSEWHERE: usize = ELSEWHERE;

/// How many messages the library holds that have no problem.
const MESSAGES: usize = 20_000;

const LISTED: &str = "step_problems.list_problems";
const COPIED: &str = "etl.render.grid.insert_step_problems";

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
    .stamped(None, "2369-04-01T00:00:00Z", None)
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
    .stamped(None, "2369-04-01T00:00:00Z", None)
}

fn message(uuid: &str, document: &str, source: &str) -> DatalibNode {
    let row = DatalibNode::builder()
        .uuid(uuid)
        .provider(Provider::Test)
        .kind(datalib_schema::kinds::Kind::new("Test"))
        .source_label("Test")
        .words("hello")
        .document_uuid(Some(document.to_string()))
        .build()
        .unwrap();
    DatalibNode {
        source_id: Some(source.to_string()),
        ..row
    }
}

/// A download's store holding `rows`, sealed.
async fn raw_store(root: &Path, step: &str, rows: &[ProblemRow]) -> PathBuf {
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
    let store =
        IndexedMarkdownStore::open(&root.join(step), datalib_schema::providers::Provider::Test)
            .unwrap();
    store.put_document_problems(document.0, document.1).unwrap();
    store
        .replace_stage_problems(Stage::DatalibNode, others)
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

/// Two sources and [`MESSAGES`] messages. One download problem is linked
/// to the message of the Enterprise's document `log-1`; the Enterprise has
/// [`ELSEWHERE`] problems on other documents and records besides, and the
/// Defiant as many again in each of its steps. The index files each
/// download's; the ones a render store keeps are not read here.
struct Library {
    root: PathBuf,
    repo: DoltRepo,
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
    let mut messages = vec![
        message("log-1-row", "log-1", "enterprise"),
        message("msg-1", "log-1", "enterprise"),
        message("msg-other", "log-2", "enterprise"),
    ];
    messages
        .extend((0..MESSAGES).map(|i| message(&format!("quiet-{i}"), "log-quiet", "enterprise")));
    insert_rows(&index, &messages).await;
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
            &elsewhere("enterprise", Stage::DatalibNode),
            &links,
        ),
        raw_store(&root, "defiant/ingest", &fetched_elsewhere("defiant")).await,
        render_store(
            &root,
            "defiant/render_markdown",
            ("defiant-log", &[]),
            &elsewhere("defiant", Stage::DatalibNode),
            &[],
        ),
    ];
    let index = writer(&root).await;
    assert_eq!(file_problems(&index, &root).await, 2 * ELSEWHERE + 1);
    index.close().await;
    let repo = DoltRepo::open(Arc::new(root.clone())).await.unwrap();
    Library {
        root,
        repo,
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

/// Opening one document read every problem in the library and copied
/// each into a table of the request's own, one `INSERT` a row: 3.8 s on a
/// library of 114k problems, for a banner of none. It reads the few nodes
/// filed in the document, and opens no store.
#[tokio::test(flavor = "multi_thread")]
async fn a_documents_problems_cost_its_problems_not_the_librarys() {
    let lib = library().await;
    let before = opened(&lib.stores);
    // The first read checks the index's shape, some 120 rows; the
    // problems themselves are a few.
    let budget = Budget::rows_scanned(150).runs(LISTED, 0).runs(COPIED, 0);
    let (rows, _) = budget
        .check("a document's problems", lib.repo.document_problems("log-1"))
        .await;
    let rows = rows.unwrap();
    let [linked] = &rows[..] else {
        panic!("{rows:?}");
    };
    assert_eq!(
        linked.uuid,
        datalib_id::problem_node_id(&lib.linked.problem_uuid)
    );
    assert_eq!(linked.severity, "error");
    assert_eq!(linked.about.as_deref(), Some("msg-1"));
    assert_eq!(opened(&lib.stores), before, "a step's store was opened");
}

/// The numbers on the Manage screen and the list each opens are asked for
/// whenever the index changes, so they walk the problems, never the rest
/// of the library, and open no step's store.
#[tokio::test(flavor = "multi_thread")]
async fn counting_and_listing_problems_walks_the_problems_alone() {
    let lib = library().await;
    let before = opened(&lib.stores);
    let total = 2 * ELSEWHERE + 1;
    let q = parse_query("kind:Problem muted:no").with_muted(&[]);
    // Each problem is found, looked up in its own table once a column,
    // and sampled.
    let whole = Budget::rows_scanned(5 * total as u64)
        .runs(LISTED, 0)
        .runs(COPIED, 0);
    let (groups, _) = whole
        .check(
            "the counts by source, step and severity",
            lib.repo.group_counts(
                &q,
                &[
                    RowValue::Column(DatalibNodeColumn::SourceId),
                    RowValue::OfKind(&STEP),
                    RowValue::OfKind(&SEVERITY),
                ],
                None,
            ),
        )
        .await;
    let mut counts: Vec<(Vec<String>, u64)> = groups
        .unwrap()
        .groups
        .into_iter()
        .map(|g| (g.values.into_iter().flatten().collect(), g.count))
        .collect();
    counts.sort();
    let of = |source: &str, count: usize| {
        (
            vec![
                source.to_string(),
                format!("{source}/ingest"),
                "error".to_string(),
            ],
            count as u64,
        )
    };
    assert_eq!(
        counts,
        [of("defiant", ELSEWHERE), of("enterprise", ELSEWHERE + 1)]
    );

    let one = parse_query("kind:Problem source:defiant muted:no").with_muted(&[]);
    let (listing, _) = whole
        .check(
            "one source's problems",
            lib.repo.ordered_uuids(&one, &[], &[]),
        )
        .await;
    assert_eq!(listing.unwrap().uuids.len(), ELSEWHERE);
    assert_eq!(opened(&lib.stores), before, "a read opened a step's store");
}

/// The index step's copy reads a source's stores again only once one of
/// them has moved, and writes the rows that changed, not the source's.
#[tokio::test(flavor = "multi_thread")]
async fn the_index_copies_a_source_again_only_once_its_stores_moved() {
    use datalib_etl_render::grid_index::{step_problems, WriteLock};
    let lib = library().await;
    let index = writer(&lib.root).await;
    let lock = WriteLock::for_index(index.clone());
    let again = step_problems::copy(&lock, &lib.root).await.unwrap();
    // The index's own folder moves at every write it makes, so its group
    // is read on every pass; no source's is.
    assert_eq!(
        (again.groups_read, again.rows_put, again.rows_removed),
        (1, 0, 0),
        "nothing moved"
    );

    // The Defiant's download finds one more problem.
    raw_store(
        &lib.root,
        "defiant/ingest",
        &[fetch("defiant", "messages:new")],
    )
    .await;
    let (moved, statements) = Budget::rows_scanned(8 * ELSEWHERE as u64)
        .runs(COPIED, 1)
        .check(
            "the copy once a store moved",
            step_problems::copy(&lock, &lib.root),
        )
        .await;
    let moved = moved.unwrap();
    assert_eq!(
        (moved.groups_read, moved.rows_put, moved.rows_removed),
        (2, 1, 0),
        "{}",
        datalib_sql_work::budget::table(&statements)
    );
    index.close().await;
}
