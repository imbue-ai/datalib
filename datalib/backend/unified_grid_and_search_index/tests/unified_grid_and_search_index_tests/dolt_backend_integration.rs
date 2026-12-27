//! End-to-end integration test for the grid index's reader, `DoltRepo`.

use datalib_query::table::SearchTable;
use datalib_schema::data_nodes::PLACE_INDEX;
use datalib_schema::data_nodes::UNDER_INDEXES;
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeColumn, INDEXES as GRID_INDEXES};
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql, test_sql_id, Sql};
use datalib_table::BulkUpsertable;
use datalib_unified_grid_and_search_index::at_node::Arms;
use datalib_unified_grid_and_search_index::db::{
    among_rows, matching_sql, Matched, DOCUMENTS_INDEX,
};
use datalib_unified_grid_and_search_index::dolt_repo::{groups_sql, listing_sql, DoltRepo};
use datalib_unified_grid_and_search_index::grid_columns::GridColumn;
use datalib_unified_grid_and_search_index::group::Within;
use datalib_unified_grid_and_search_index::keys::{self, Configured, Key, Reads, Values};
use datalib_unified_grid_and_search_index::kind_columns::RowValue;
use datalib_unified_grid_and_search_index::query::{parse_query, ParsedQuery};
use datalib_unified_grid_and_search_index::repo::{DocumentStore, IndexRepo};
use datalib_unified_grid_and_search_index::sort::Sort;
use datalib_unified_grid_and_search_index::view;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The `unified_grid_and_search_index` step's handle on the root's index,
/// for seeding, as the step opens it. The repo under test opens its own,
/// read-only, once the file exists — which is exactly how the applet
/// reads what the step wrote.
pub(crate) async fn writer(root: &Path) -> sqlx::SqlitePool {
    datalib_etl_render::grid_index::open_index(&datalib_core::layout::grid_index_db(root))
        .await
        .expect("open a writer on the grid index")
}

/// What the step does at the end of each transaction that changed what a
/// reader sees: raise the generation.
pub(crate) async fn commit(writer: &sqlx::SqlitePool, _what: &str) {
    test_sql!("UPDATE store_generation SET generation = generation + 1")
        .query()
        .execute(writer)
        .await
        .expect("raise the generation");
}

/// What the step does at the end of each pass: file the problems under
/// `root` that no render store files. How many it wrote.
pub(crate) async fn file_problems(writer: &sqlx::SqlitePool, root: &Path) -> usize {
    let lock = datalib_etl_render::grid_index::WriteLock::for_index(writer.clone());
    datalib_etl_render::grid_index::step_problems::copy(&lock, root)
        .await
        .expect("copy the steps' problems into the index");
    datalib_etl_render::grid_index::problem_filing::file(writer, None, Vec::new(), None)
        .await
        .expect("file the steps' problems")
        .written
}

/// The INSERT the index itself uses, from the derived column list, so the
/// load-time columns (`touched_at_utc`, `source_id`, …) are computed as
/// the step computes them and the test cannot drift from the DDL.
pub(crate) async fn insert_rows(writer: &sqlx::SqlitePool, rows: &[DatalibNode]) {
    let columns = std::iter::once(DatalibNode::ID_COLUMN)
        .chain(DatalibNode::TYPED_COLUMNS.iter().copied())
        .collect::<Vec<_>>();
    let placeholders = vec!["?"; columns.len()].join(", ");
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!(
            "INSERT INTO datalib_nodes ({}) VALUES ({placeholders})",
            columns.join(", ")
        ),
    );
    for row in rows {
        row.bind_into(sql.query())
            .execute(writer)
            .await
            .expect("insert node");
    }
}

/// A document row: a chat, filed under `source`.
fn chat_row(uuid: &str, source: &str) -> DatalibNode {
    chat_row_at(uuid, source, "2026-04-01T10:00:00+00:00")
}

fn chat_row_at(uuid: &str, source: &str, created_at: &str) -> DatalibNode {
    let row = DatalibNode::builder()
        .uuid(uuid)
        .provider(Provider::Claude)
        .kind(datalib_schema::kinds::Kind::new("Chat"))
        .source_label("Claude")
        .is_document(true)
        .created_at(Some(created_at.to_string()))
        .name(Some("Test conv".to_string()))
        .words("summary")
        .source_url(Some(format!("https://claude.ai/chat/{uuid}")))
        .document_uuid(Some(uuid.to_string()))
        .build()
        .expect("a valid chat row");
    DatalibNode {
        source_id: Some(source.to_string()),
        ..row
    }
}

pub(crate) fn order(spelled: &str) -> Vec<Sort> {
    view::order::<GridColumn>(spelled).unwrap()
}

pub(crate) fn unique_db_path() -> PathBuf {
    tempfile::TempDir::with_prefix("datalib-dolt-itest-")
        .expect("create tempdir")
        .keep()
        .join("backend_index.sqlite")
}

/// A root with no index yet, and an index with nothing in it, read as
/// empty; an index another build wrote is refused whole, naming the step
/// that brings it up to date, rather than read around.
#[tokio::test]
async fn an_index_reads_as_empty_until_filled_and_is_refused_in_another_shape() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone())
        .await
        .unwrap_or_else(|e| panic!("open doltlite at {}: {e}", db_path.display()));
    assert!(repo.search(&parse_query(""), 100).await.unwrap().is_empty());
    let writer = writer(&root).await;

    let rows = repo.search(&parse_query(""), 100).await.unwrap();
    assert!(rows.is_empty(), "expected no rows, got {rows:?}");
    let listing = repo
        .filter_uuids(&parse_query(""), &["c-1".into()], &[], &[])
        .await
        .unwrap();
    assert!(
        listing.uuids.is_empty(),
        "expected no rows, got {listing:?}"
    );
    assert!(repo
        .rows_by_uuids(&["c-1".into()])
        .await
        .unwrap()
        .is_empty());
    assert!(repo.chat_meta("c-1").await.unwrap().is_none());
    assert!(repo
        .document_stores(&["c-1".to_string()])
        .await
        .unwrap()
        .is_empty());

    test_sql!("UPDATE _datalib_meta SET value = 'older' WHERE key = 'schema_hash'")
        .query()
        .execute(&writer)
        .await
        .unwrap();
    commit(&writer, "an older build").await;
    let err = repo.search(&parse_query(""), 100).await.unwrap_err();
    let said = err.to_string();
    assert!(
        matches!(err, datalib_core::repo::RepoError::OtherShape(_)),
        "{said}"
    );
    assert!(
        said.contains("unified_grid_and_search_index/unified_grid_and_search_index"),
        "the refusal names the step to run: {said}"
    );

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn a_row_the_index_lacks_is_missing() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;
    insert_rows(&writer, &[chat_row("week-12", "calendar")]).await;
    commit(&writer, "rows").await;

    let asked = ["week-12", "week-13"].map(String::from);
    let missing = repo.missing_rows(&asked).await.unwrap();
    assert_eq!(missing, ["week-13".to_string()].into());
}

#[tokio::test]
async fn dolt_repo_round_trip_search_and_chat_meta() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone())
        .await
        .unwrap_or_else(|e| panic!("open doltlite at {}: {e}", db_path.display()));
    let writer = writer(&root).await;

    commit(&writer, "schema").await;
    let message = DatalibNode::builder()
        .uuid("m-1")
        .provider(Provider::Claude)
        .kind(datalib_schema::kinds::Kind::new("User Input"))
        .source_label("Claude")
        .created_at(Some("2026-04-01T10:01:00+00:00".to_string()))
        .author(Some("acct-a".to_string()))
        .words("hello there")
        .document_uuid(Some("c-1".to_string()))
        .build()
        .unwrap();
    insert_rows(&writer, &[chat_row("c-1", "chats"), message]).await;
    commit(&writer, "rows").await;

    let rows = repo.search(&parse_query(""), 100).await.unwrap();
    assert_eq!(rows.len(), 2, "expected 2 rows, got {rows:?}");
    // Newest first: the message came a minute after the chat began.
    assert_eq!(rows[0].kind, "User Input");
    assert_eq!(rows[1].kind, "Chat");
    // The chat's row is named; its message's ends its In at the chat.
    assert_eq!(rows[1].name.as_deref(), Some("Test conv"));
    let chat = rows[0].above.last().expect("the message is in the chat");
    assert_eq!(
        (chat.uuid.as_str(), chat.name.as_deref(), chat.kind.as_str()),
        ("c-1", Some("Test conv"), "Chat")
    );
    assert_eq!(rows[0].above_uuid.as_deref(), Some("c-1"));
    assert!(rows[1].above.is_empty(), "{:?}", rows[1].above);

    let filtered = repo.search(&parse_query("kind:Chat"), 100).await.unwrap();
    assert!(!filtered.is_empty());
    assert!(filtered.iter().all(|r| r.kind == "Chat"));

    let meta = repo
        .chat_meta("c-1")
        .await
        .unwrap()
        .expect("chat meta present");
    assert_eq!(meta.name.as_deref(), Some("Test conv"));
    assert_eq!(meta.source_label.as_deref(), Some("Claude"));
    // Filed as the grid files the row: by the path's first segment.
    assert_eq!(meta.source_id.as_deref(), Some("chats"));
    assert_eq!(
        meta.source_url.as_deref(),
        Some("https://claude.ai/chat/c-1")
    );
    // NULL columns are `None`, not `Some("")`: the sqlite driver decodes a
    // NULL into an empty string when asked for a bare `String` (#13).
    assert_eq!(meta.image, None, "image was NULL");
    assert!(meta.above.is_empty(), "the index holds no node above it");

    // Where a document is kept is its source's render store at the commit
    // the index read: none before the index has read the source, and a
    // uuid it does not know is left out rather than invented.
    let kept = |uuids: &[&str]| {
        let uuids: Vec<String> = uuids.iter().map(|u| u.to_string()).collect();
        let repo = &repo;
        async move { repo.document_stores(&uuids).await.unwrap() }
    };
    for (_t, ddl) in datalib_schema::source_cursors::DDL {
        Sql::dynamic(test_sql_id!(), *ddl)
            .query()
            .execute(&writer)
            .await
            .unwrap();
    }
    commit(&writer, "no cursor yet").await;
    assert!(
        kept(&["c-1"]).await.is_empty(),
        "the index has not read the source"
    );
    test_sql!(
        "INSERT INTO source_cursors (source_id, store_commit, store_tree, indexed_at_utc, \
         tz_offset) VALUES ('chats', 'abc123', NULL, '2026-01-01T00:00:00Z', '+00:00')"
    )
    .query()
    .execute(&writer)
    .await
    .expect("insert the source's cursor");
    commit(&writer, "cursor").await;
    let batch = kept(&["c-1", "nope"]).await;
    assert_eq!(
        batch,
        [(
            "c-1".to_string(),
            DocumentStore {
                source_id: "chats".to_string(),
                commit: "abc123".to_string(),
                tree: None,
            },
        )]
        .into(),
        "an unknown uuid is absent"
    );

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

/// A search's rows are listed once, as uuids, and every page is read by
/// uuid: the listing is in the order asked for, a search's ranking keeps its
/// own order unless a sort replaces it, and the rows come back in the
/// order they were asked for, whatever order the table holds them in.
#[tokio::test]
async fn a_listing_orders_filters_and_reads_back_by_uuid() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    insert_rows(
        &writer,
        &[
            chat_row_at("c-old", "enterprise", "2026-01-01T09:00:00+00:00"),
            chat_row_at("c-new", "enterprise", "2026-03-01T09:00:00+00:00"),
            chat_row_at("c-mid", "enterprise", "2026-02-01T09:00:00+00:00"),
            chat_row_at("v-1", "voyager", "2026-02-15T09:00:00+00:00"),
        ],
    )
    .await;
    commit(&writer, "rows").await;
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let head = repo
        .head()
        .await
        .unwrap()
        .expect("a committed index has a head");

    let newest_first = repo
        .ordered_uuids(&parse_query(""), &[], &[])
        .await
        .unwrap();
    assert_eq!(newest_first.uuids, ["c-new", "v-1", "c-mid", "c-old"]);
    assert_eq!(newest_first.at.as_deref(), Some(head.as_str()));

    let enterprise = parse_query("source:enterprise");
    let oldest_first = repo
        .ordered_uuids(&enterprise, &order("created_at:asc"), &[])
        .await
        .unwrap();
    assert_eq!(oldest_first.uuids, ["c-old", "c-mid", "c-new"]);

    // A search's ranking, with a row from another source and one the index
    // does not have.
    let ranked: Vec<String> = ["c-mid", "v-1", "gone", "c-old", "c-new"]
        .map(String::from)
        .into();
    let in_rank_order = repo
        .filter_uuids(&enterprise, &ranked, &[], &[])
        .await
        .unwrap();
    assert_eq!(in_rank_order.uuids, ["c-mid", "c-old", "c-new"]);
    let (desc, asc) = (order("score:desc"), order("score:asc"));
    let by_score = |o| repo.filter_uuids(&enterprise, &ranked, o, &[]);
    assert_eq!(by_score(&desc).await.unwrap(), in_rank_order);
    assert_eq!(
        by_score(&asc).await.unwrap().uuids,
        ["c-new", "c-old", "c-mid"]
    );
    let resorted = repo
        .filter_uuids(&enterprise, &ranked, &order("created_at:desc"), &[])
        .await
        .unwrap();
    assert_eq!(resorted.uuids, ["c-new", "c-mid", "c-old"]);

    let asked: Vec<String> = ["c-old", "gone", "v-1"].map(String::from).into();
    let rows = repo.rows_by_uuids(&asked).await.unwrap();
    let got: Vec<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
    assert_eq!(got, ["c-old", "v-1"]);

    insert_rows(&writer, &[chat_row("c-later", "enterprise")]).await;
    commit(&writer, "more rows").await;
    assert_ne!(
        repo.head().await.unwrap().as_deref(),
        Some(head.as_str()),
        "a seal moves the head, so a cached listing is not reused past it"
    );

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

/// Where now falls in a listing newest first by a date is found by looking
/// at a few of its rows: the same place wherever it lies, with rows that
/// have no date last, and with rows a sync removed since the listing.
#[tokio::test]
async fn what_is_still_to_come_is_counted_off_the_listing() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    let dated = |day: usize| {
        chat_row_at(
            &format!("day-{day}"),
            "enterprise",
            &format!("2026-01-{day:02}T09:00:00+00:00"),
        )
    };
    let undated = ["undated-1", "undated-2"].map(|uuid| DatalibNode {
        created_at: None,
        ..chat_row(uuid, "enterprise")
    });
    let rows: Vec<DatalibNode> = (1..=9).map(dated).chain(undated).collect();
    insert_rows(&writer, &rows).await;
    commit(&writer, "rows").await;
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let listing = repo
        .ordered_uuids(&parse_query(""), &order("created_at:desc"), &[])
        .await
        .unwrap();
    let listed: Vec<&str> = listing.uuids.iter().map(String::as_str).collect();
    assert_eq!((listed[0], listed[8], listed.len()), ("day-9", "day-1", 11));

    async fn after(repo: &DoltRepo, listed: &[&str], day: usize) -> usize {
        let noon = format!("2026-01-{day:02}T12:00:00.000000+00:00");
        repo.count_after(listed, DatalibNodeColumn::CreatedAtUtc, &noon)
            .await
            .unwrap()
    }
    for day in 0..=10 {
        let still_to_come = 9 - day.min(9);
        assert_eq!(after(&repo, &listed, day).await, still_to_come, "day {day}");
    }
    assert_eq!(after(&repo, &[], 5).await, 0);
    // Two rows gone wherever the search looks first: those are passed over.
    let with_gone = ["day-9", "day-8", "gone-1", "gone-2", "day-2", "day-1"];
    assert_eq!(after(&repo, &with_gone, 1).await, 5);
    assert_eq!(after(&repo, &with_gone, 8).await, 1);
    assert_eq!(after(&repo, &with_gone, 9).await, 0);
    assert_eq!(after(&repo, &["gone-1", "gone-2"], 1).await, 0);

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

/// What the search bar suggests for a key's value: the values holding
/// what was typed, among the rows the rest of the query keeps, most rows
/// first.
#[tokio::test]
async fn a_key_suggests_its_values_most_rows_first() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    let in_channel = |uuid: &str, source: &str, author: &str| {
        let mut row = chat_row(uuid, source);
        row.author = Some(author.to_string());
        row
    };
    insert_rows(
        &writer,
        &[
            in_channel("e-1", "enterprise", "bridge"),
            in_channel("e-2", "enterprise", "bridge"),
            in_channel("e-3", "enterprise", "Engineering"),
            in_channel("e-4", "enterprise", "50%_off"),
            in_channel("v-1", "voyager", "bridge"),
            chat_row("v-2", "voyager"),
        ],
    )
    .await;
    commit(&writer, "rows").await;
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    // A key on the author column, which the grid's search reads through
    // `from:` instead, so its values are the column's alone.
    static AUTHOR: datalib_query::table::SearchKey<DatalibNodeColumn> =
        datalib_query::table::SearchKey {
            key: "author",
            aliases: &[],
            column: DatalibNodeColumn::Author,
            vocabulary: None,
            case: datalib_query::table::Case::Folded,
        };
    let author = Key {
        key: "author",
        aliases: &[],
        reads: Reads::Column(&AUTHOR),
        case: datalib_query::table::Case::Folded,
        closed: None,
    };
    let values = |q: &'static str, typed: &'static str| {
        let (repo, author) = (&repo, &author);
        async move {
            repo.key_values(&parse_query(q), author, typed, &Configured::default())
                .await
                .unwrap()
        }
    };
    let pairs = |v: &[(&str, u64)]| -> Vec<(String, Option<u64>)> {
        v.iter().map(|(s, n)| (s.to_string(), Some(*n))).collect()
    };

    assert_eq!(
        values("", "").await,
        pairs(&[("bridge", 3), ("50%_off", 1), ("Engineering", 1)])
    );
    assert_eq!(values("", "ENG").await, pairs(&[("Engineering", 1)]));
    assert_eq!(
        values("", "%").await,
        pairs(&[("50%_off", 1)]),
        "a % is itself"
    );
    assert_eq!(
        values("source:voyager", "").await,
        pairs(&[("bridge", 1)]),
        "the rest of the query narrows the values"
    );

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

async fn insert_chat_row(writer: &sqlx::SqlitePool, uuid: &str) {
    insert_rows(writer, &[chat_row(uuid, "chats")]).await;
}

/// The repo reads what the step committed, never what it is writing: a
/// row inside the step's open transaction is not there, and appears at
/// its `COMMIT`. A pass holds one source's whole batch in one
/// transaction, and this is what keeps the grid from serving half of it.
#[tokio::test]
async fn a_row_the_step_has_not_committed_is_not_served() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    commit(&writer, "schema").await;
    let repo = DoltRepo::open(root.clone()).await.unwrap();

    let mut tx = writer.begin().await.unwrap();
    let row = chat_row("c-1", "chats");
    let columns = std::iter::once(DatalibNode::ID_COLUMN)
        .chain(DatalibNode::TYPED_COLUMNS.iter().copied())
        .collect::<Vec<_>>();
    let sql = Sql::dynamic(
        test_sql_id!(),
        format!(
            "INSERT INTO datalib_nodes ({}) VALUES ({})",
            columns.join(", "),
            vec!["?"; columns.len()].join(", ")
        ),
    );
    row.bind_into(sql.query()).execute(&mut *tx).await.unwrap();
    test_sql!("UPDATE store_generation SET generation = generation + 1")
        .query()
        .execute(&mut *tx)
        .await
        .unwrap();
    let before = repo.search(&parse_query(""), 100).await.unwrap();
    assert!(before.is_empty(), "served an uncommitted row: {before:?}");
    assert!(repo.chat_meta("c-1").await.unwrap().is_none());

    tx.commit().await.unwrap();
    let after = repo.search(&parse_query(""), 100).await.unwrap();
    assert_eq!(after.len(), 1, "{after:?}");
    assert!(repo.chat_meta("c-1").await.unwrap().is_some());

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

/// The order a fresh root has: the applet is up and answering before the
/// step's first pass creates the tables and commits them. The repo's
/// read-only connection opened before those tables existed, and has to
/// see them at the next read rather than answer "no rows" for the rest of
/// its life.
#[tokio::test]
async fn a_repo_opened_before_the_first_commit_reads_after_it() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;
    // Opens the handle: the file exists, nothing is in it yet.
    assert!(repo.search(&parse_query(""), 100).await.unwrap().is_empty());

    insert_chat_row(&writer, "c-1").await;
    commit(&writer, "first pass").await;
    let rows = repo.search(&parse_query(""), 100).await.unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");

    drop(repo);
    let _ = std::fs::remove_file(&db_path);
}

/// The SELECT list in `dolt_repo` is hand-written and the row mapper
/// reads each column with `try_get(..).unwrap()`, so a
/// column left out of the list comes back as a blank rather than an
/// error — the one failure nothing downstream can see. Write a row
/// with every column filled, through the same `BulkUpsertable` contract
/// the index writes with, and require every field on the wire to be
/// filled on the way back.
#[tokio::test]
async fn every_wire_field_survives_the_round_trip() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;
    commit(&writer, "schema").await;

    let row = DatalibNode::builder()
        .uuid("row-1")
        .provider(Provider::Claude)
        .kind(datalib_schema::kinds::Kind::new("Chat"))
        .source_label("Claude")
        .is_document(true)
        .created_at(Some("2026-06-02T13:00:00-07:00".to_string()))
        .modified_at(Some("2026-06-03T09:30:00-07:00".to_string()))
        .author(Some("Jean-Luc Picard".to_string()))
        .author_handle(Some("email:picard@enterprise.org".to_string()))
        .email(Some("picard@enterprise.org".to_string()))
        .phone(Some("+1 202 555 0101".to_string()))
        .name(Some("Captain's Log".to_string()))
        .words("Stardate 47988.1")
        .source_url(Some("https://claude.ai/chat/row-1".to_string()))
        .upstream_id(Some("row-1".to_string()))
        .upstream_entity_kind(Some("conversation".to_string()))
        .upstream_account(Some("org-1701".to_string()))
        .document_uuid(Some("row-1".to_string()))
        .item_count(Some(7))
        .deleted_upstream_at_utc(Some("2026-07-01T00:00:00+00:00".to_string()))
        .image(Some("datalib:photo/row-1".to_string()))
        .build()
        .unwrap();
    // The builder has no setters for these: the writer files a row under
    // its source, the render store sizes it, and a diff marks a finished row.
    let row = DatalibNode {
        source_id: Some("claude-api".to_string()),
        size_bytes: Some(4096),
        diff_status: Some("modified".to_string()),
        diff_changed_columns: Some("text".to_string()),
        ..row
    };
    let org = DatalibNode::builder()
        .uuid("org-1701")
        .provider(Provider::Claude)
        .kind(datalib_schema::kinds::Kind::new("Claude Organization"))
        .source_label("Claude")
        .name(Some("Starfleet".to_string()))
        .build()
        .unwrap();
    let org = DatalibNode {
        source_id: Some("claude-api".to_string()),
        ..org
    };
    insert_rows(&writer, &[row, org]).await;
    // The chat under an organization, so the nodes above it are read too.
    test_sql!(
        "UPDATE datalib_nodes SET \
         parent_uuid = iif(uuid = 'row-1', 'org-1701', NULL), \
         search_key = iif(uuid = 'org-1701', 'org', NULL), is_place = (uuid = 'org-1701')"
    )
    .query()
    .execute(&writer)
    .await
    .expect("make the rows nodes");
    commit(&writer, "rows").await;

    let rows = repo.search(&parse_query("is:document"), 10).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].above,
        [datalib_unified_grid_and_search_index::search::AboveNode {
            uuid: "org-1701".to_string(),
            name: Some("Starfleet".to_string()),
            kind: "Claude Organization".to_string(),
            search_key: Some("org".to_string()),
        }]
    );
    let wire = serde_json::to_value(&rows[0]).unwrap();
    // Filled by the applet from the config, or only by a free-text
    // search: absent from a repo's own answer by design.
    let not_the_repos: [&str; 5] = [
        "source_ref",
        "author_ref",
        "author_term",
        "contact_ref",
        "score",
    ];
    for key in not_the_repos {
        assert!(wire.get(key).is_none(), "{key}: {wire}");
    }
    // Set from the card `contact_records` holds for the row's document,
    // which this one has none of, or what only a problem has.
    let not_the_rows = ["contact", "severity", "code", "step_id", "muted"];
    for (key, value) in wire.as_object().unwrap() {
        if not_the_rows.contains(&key.as_str()) {
            continue;
        }
        let blank = value.is_null() || value.as_str().is_some_and(str::is_empty);
        assert!(
            !blank,
            "SearchRow.{key} came back blank from a fully populated row: \
             is its column in SEARCH_ROW_COLUMNS?"
        );
    }
    assert_eq!(wire["is_document"], true);
    assert_eq!(wire["modified_at"], "2026-06-03T09:30:00-07:00");
    drop(repo);
}

/// Rows of one document share the walk up the tree from it, and each has
/// the path once, however many of them are on the page.
#[tokio::test]
async fn a_page_of_one_documents_rows_gives_each_its_path_once() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;
    let messages = ["m-1", "m-2", "m-3"].map(|uuid| {
        DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Claude)
            .kind(datalib_schema::kinds::Kind::new("User Input"))
            .source_label("Claude")
            .document_uuid(Some("c-1".to_string()))
            .build()
            .unwrap()
    });
    let org = DatalibNode::builder()
        .uuid("org-1701")
        .provider(Provider::Claude)
        .kind(datalib_schema::kinds::Kind::new("Claude Organization"))
        .source_label("Claude")
        .name(Some("Starfleet".to_string()))
        .build()
        .unwrap();
    insert_rows(&writer, &[org, chat_row("c-1", "chats")]).await;
    insert_rows(&writer, &messages).await;
    test_sql!("UPDATE datalib_nodes SET parent_uuid = 'org-1701' WHERE uuid = 'c-1'")
        .query()
        .execute(&writer)
        .await
        .expect("put the chat under the organization");
    commit(&writer, "rows").await;

    let rows = repo
        .search(&parse_query("-is:document kind:\"User Input\""), 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    for row in rows {
        let above: Vec<&str> = row.above.iter().map(|n| n.uuid.as_str()).collect();
        assert_eq!(above, ["org-1701", "c-1"], "{}", row.uuid);
    }
}

/// The keys the search has no index for: the planner reads the whole table
/// and sorts what matches. Over 74,000 synthetic rows that took 3-6 ms,
/// where walking the newest-first index and testing each row took 32-35
/// ms; an indexed key is faster than either. Columns people rarely narrow
/// by; one that turns out common earns an index, and leaves this list.
const SCANS: &[&str] = &[
    "created_at",
    "modified_at",
    "touched_at",
    "org",
    "size_bytes",
    "item_count",
    "diff_changed_columns",
    // Filled only on a contact's own row, and narrowed by from that row.
    "contact",
    "email",
    "phone",
];

/// The keys that keep a handful of rows from two indexes and sort them:
/// `id:` matches a row's own id or the `Message-ID` an email's sender
/// stamped on it, and each names one record. They must still read
/// `datalib_nodes` by an index, never by a scan.
const FEW: &[&str] = &["id"];

/// A key the search bar offers must be served by an index in the order
/// the grid sorts by, with no sort of its own, or be one of [`SCANS`]: a
/// new key does not pass until someone decides which. Beside `is:document`
/// it must search the same index, not the flag's: the planner has no
/// statistics and took the flag's index on a tie, so a one-source table
/// read every document in the library (seconds, on a real root). Fails
/// naming the query whose plan does neither, a key in `SCANS` that an
/// index now serves, and an index no query uses. `before:`/`after:` are
/// ranges on `created_at_utc`, which cannot share an index with a
/// newest-first order.
#[tokio::test]
async fn every_filter_key_is_served_by_an_index() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    // Every index the grid index has, so a filter is planned among them
    // all: the children's indexes too.

    let tree = datalib_schema::data_nodes::TREE_INDEXES.iter().copied();
    for ddl in GRID_INDEXES
        .iter()
        .map(|(_t, ddl)| *ddl)
        .chain(tree)
        .chain([PLACE_INDEX])
        .chain(UNDER_INDEXES.iter().copied())
    {
        Sql::dynamic(test_sql_id!(), ddl)
            .query()
            .execute(&writer)
            .await
            .expect("create");
    }
    let key_queries: Vec<(String, bool)> = DatalibNode::KEYS
        .iter()
        .filter(|k| !FEW.contains(&k.key))
        .map(|k| (format!("{}:{}", k.key, x(k.key)), SCANS.contains(&k.key)))
        .collect();
    let queries = key_queries
        .iter()
        .map(|(q, scans)| (q.as_str(), *scans))
        // The unfiltered grid, `is:` and its inverse.
        .chain([("", false), ("is:document", false), ("-is:document", false)]);
    let mut unserved: Vec<String> = Vec::new();
    let mut used: std::collections::BTreeSet<String> = Default::default();
    for key in FEW {
        for q in [
            format!("{key}:{}", x(key)),
            format!("{key}:{} is:document", x(key)),
        ] {
            let plan = plan_of(&writer, &q).await;
            if plan.iter().any(|d| d.starts_with("SCAN datalib_nodes")) {
                unserved.push(format!("{q:?} (reads every row): {plan:?}"));
            }
            match searched_index(&plan) {
                Some(index) => {
                    used.insert(index.to_string());
                }
                None => unserved.push(format!("{q:?} (not served): {plan:?}")),
            }
        }
    }
    for (q, scans) in queries {
        let plan = plan_of(&writer, q).await;
        // A filter must SEARCH an index on its own column. SCANning the
        // newest-first index in order and testing each row also avoids a
        // sort, and is the slow walk this test exists to catch; only the
        // unfiltered grid may do it.
        let served = if q.is_empty() {
            plan.iter().any(|d| {
                d.starts_with("SCAN datalib_nodes USING") && d.contains("nodes_by_touched")
            })
        } else {
            searched_index(&plan).is_some()
        };
        let sorts = plan.iter().any(|d| d.contains("TEMP B-TREE"));
        let as_expected = if scans { !served } else { served && !sorts };
        if !as_expected {
            let why = if scans {
                "listed in SCANS but served"
            } else {
                "not served"
            };
            unserved.push(format!("{q:?} ({why}): {plan:?}"));
        }
        // A Browse card is a key and the flag. Every per-column index
        // holds `is_document` between the stamp and `uuid`, so rows that
        // share a stamp are put in `uuid` order after the search: a sort
        // of ties, never of the whole result.
        if served && !scans && q.contains(':') && !q.contains("is:") {
            let with_flag = format!("{q} is:document");
            let paired = plan_of(&writer, &with_flag).await;
            let full_sort = paired
                .iter()
                .any(|d| d.contains("TEMP B-TREE") && !d.contains("LAST TERM OF ORDER BY"));
            if searched_index(&paired) != searched_index(&plan) || full_sort {
                unserved.push(format!(
                    "{with_flag:?} (not served as {q:?} is): {paired:?}"
                ));
            }
        }
        for detail in &plan {
            if let Some(rest) = detail.split("INDEX ").nth(1) {
                used.insert(rest.split_whitespace().next().unwrap_or("").to_string());
            }
        }
    }
    // A cell is a range of the location column, at any resolution: its
    // rows are a set read off that column's index and the search starts
    // from them, however many ranges cover the place and whatever time or
    // flag is beside them. Half a globe, written as one `OR` a range, was
    // priced above a walk of every row by date, and took 38 s.
    let cell = "86283082fffffff";
    for q in [
        format!("h3:{cell}"),
        format!("near:{cell},2km"),
        "near:37.8,-122.4,800m".to_string(),
        "near:10,0,5000km after:1900".to_string(),
        "bbox:-122.6,37.7,-122.3,37.9".to_string(),
        "bbox:120,-50,-120,70".to_string(),
        "bbox:120,-50,-120,70 after:1900".to_string(),
        "bbox:120,-50,-120,70 bbox:120,-50,179,70 after:1900".to_string(),
        "is:document bbox:-170,5,-50,75 after:1900".to_string(),
    ] {
        let plan = plan_of(&writer, &q).await;
        let has = |wanted: &str| plan.iter().any(|d| d.starts_with(wanted));
        if has("SEARCH located USING COVERING INDEX nodes_by_h3 ")
            && has("SEARCH datalib_nodes USING INTEGER PRIMARY KEY (rowid=?)")
        {
            used.insert("nodes_by_h3".to_string());
        } else {
            unserved.push(format!("{q:?} (not served by its location): {plan:?}"));
        }
    }
    // What is left out of a walk of every row by date is tested by row id,
    // so the walk reads its index and no row of the table: one read of the
    // table for each row of a large library takes most of a minute.
    for q in [
        "-under:00000000-0000-4000-8000-000000000001",
        "-channel:x after:2025",
        "-bbox:-170,5,-50,75",
        "-bbox:-170,5,-50,75 -under:00000000-0000-4000-8000-000000000001 before:2025",
        "after:2025 -source:x",
        "after:2025 -kind:x",
    ] {
        let plan = plan_of(&writer, q).await;
        let walk = |d: &String| {
            d.split_once("datalib_nodes USING COVERING INDEX nodes_by_touched")
                .is_some_and(|(how, _)| how == "SCAN " || how == "SEARCH ")
        };
        if !plan.iter().any(walk) {
            unserved.push(format!("{q:?} (reads the table as it walks): {plan:?}"));
        }
    }
    // A key that keeps the rows under a node finds its nodes by name among
    // the rows not inside a document, reads what is under them off
    // `node_descendants` by its key, and goes down from a row inside a
    // document filed under one of them, or named, through every child.
    // The rows come out by node and are sorted after. `at:` reads a
    // node's own rows and what is filed there off the document's index.
    let node = "00000000-0000-4000-8000-000000000001";
    let by_name = "nodes_outside_documents_by_name";
    let walk = ["PRIMARY KEY", "nodes_by_parent", "node_filings_by_under"];
    for (q, wanted) in [
        ("channel:x".to_string(), [&[by_name][..], &walk].concat()),
        ("subject:x".to_string(), [&[by_name][..], &walk].concat()),
        (format!("under:{node}"), walk.to_vec()),
        (format!("at:{node}"), vec!["nodes_in_document"]),
    ] {
        let plan = plan_of(&writer, &q).await;
        for index in wanted {
            let served = |d: &String| {
                d.contains(&format!("INDEX {index} "))
                    || (index == "PRIMARY KEY" && d.contains("USING PRIMARY KEY (ancestor_uuid=?)"))
            };
            if !plan.iter().any(served) {
                unserved.push(format!("{q:?} (not served by {index}): {plan:?}"));
            }
        }
        if plan.iter().any(|d| d.starts_with("SCAN datalib_nodes")) {
            unserved.push(format!("{q:?} (reads every row): {plan:?}"));
        }
        for detail in &plan {
            if let Some(rest) = detail.split("INDEX ").nth(1) {
                used.insert(rest.split_whitespace().next().unwrap_or("").to_string());
            }
        }
    }
    // The other direction: an index no query plans with is a cost every
    // write pays for nothing.
    let unused: Vec<&str> = GRID_INDEXES
        .iter()
        .map(|(_t, ddl)| *ddl)
        .chain(UNDER_INDEXES.iter().copied())
        .filter_map(|ddl| ddl.split_whitespace().nth(5))
        .filter(|name| !used.contains(*name))
        .collect();
    assert!(
        unused.is_empty(),
        "no filter key plans with these: {unused:?}"
    );
    assert!(
        unserved.is_empty(),
        "these keys are not what the test expects of them:\n{}",
        unserved.join("\n")
    );
}

/// Keys whose one value names one thing, so few rows: their index needs no
/// `source_id`, because the rows read for it are few.
const NAMES_ONE_THING: &[&str] = &["id"];

/// What may stand beside a source and one other key.
const BESIDE: &[&str] = &[
    "",
    " is:document",
    " after:2025-01-01",
    " is:document after:2025-01-01",
    " from:riker",
    " email:x",
];

/// Each way a node has rows, and the index a search at it reads: `None`
/// where it has two ways, each read off its own.
const AT_ARMS: &[(Arms, Option<&str>)] = {
    const fn arms(held: bool, filed: bool, own: bool) -> Arms {
        Arms { held, filed, own }
    }
    &[
        (arms(true, false, false), Some("nodes_by_place")),
        (arms(false, true, false), Some("nodes_in_document")),
        (arms(false, false, true), Some("nodes_in_document")),
        (arms(true, true, false), None),
        (arms(true, false, true), None),
        (arms(false, true, true), None),
        (arms(true, true, true), None),
    ]
};

/// Each statement a search of `parsed` runs, by what it is for.
fn statements_of(
    parsed: &ParsedQuery,
    within: &[Within],
) -> Vec<(&'static str, (String, Vec<String>))> {
    let mut statements = vec![("listing", listing_sql(parsed, &[], within))];
    if within.is_empty() {
        let by = [RowValue::Column(DatalibNodeColumn::Author)];
        statements.push(("groups", groups_sql(parsed, &by, None)));
        statements.push((
            "matching",
            matching_sql("datalib_nodes", Matched::Rows, parsed),
        ));
    }
    statements
}

/// A source can be half the library, and SQLite, which has no statistics,
/// guesses that its index narrows as hard as any other: `source:x
/// channel:y` read all 585k rows of a source from the table to find none
/// in the channel, 43 s cold. Beside another key, every statement a search
/// runs must start from that key's index; the listing must read nothing
/// else, so that a key wider than its source (one account in seven
/// sources) costs a walk of the index and not of the table.
/// Beside anything else the source's own index serves, as it did.
#[tokio::test]
async fn beside_a_key_a_source_is_tested_never_walked() {
    for reversed in [false, true] {
        let db_path = unique_db_path();
        let root = Arc::new(db_path.parent().unwrap().to_path_buf());
        let writer = self::writer(&root).await;
        // Two indexes SQLite rates the same are a tie it breaks by the
        // order they were made in: no plan here may rest on that order.
        if reversed {
            let made = GRID_INDEXES.iter().map(|(_t, ddl)| *ddl);
            for ddl in made.chain([PLACE_INDEX]).rev() {
                let name = ddl.split_whitespace().nth(5).expect("an index name");
                Sql::dynamic(test_sql_id!(), format!("DROP INDEX {name}"))
                    .query()
                    .execute(&writer)
                    .await
                    .expect("drop");
                Sql::dynamic(test_sql_id!(), ddl)
                    .query()
                    .execute(&writer)
                    .await
                    .expect("create");
            }
        }
        // Dropping an index drops what the planner was told of it; the
        // step's open tells it again.
        datalib_etl_render::grid_index::close_index(writer)
            .await
            .expect("close");
        let writer = self::writer(&root).await;
        let mut wrong: Vec<String> = Vec::new();
        for key in DatalibNode::KEYS {
            if key.column == DatalibNodeColumn::SourceId || SCANS.contains(&key.key) {
                continue;
            }
            let alone = plan_of(&writer, &format!("{}:{}", key.key, x(key.key))).await;
            let index = searched_index(&alone).expect("served alone").to_string();
            let covered = !NAMES_ONE_THING.contains(&key.key);
            let held = |column| Within {
                by: RowValue::Column(column),
                value: Some("x".to_string()),
            };
            for beside in BESIDE {
                // The source and the key as typed, and as the groups of a
                // grouped grid that have been opened.
                for (q, within) in [
                    (
                        format!("source:x {}:{}{beside}", key.key, x(key.key)),
                        vec![],
                    ),
                    (
                        format!("{}:{}{beside}", key.key, x(key.key)),
                        vec![held(DatalibNodeColumn::SourceId)],
                    ),
                    (format!("source:x{beside}"), vec![held(key.column)]),
                ] {
                    let parsed = parse_query(&q);
                    for (what, (sql, params)) in statements_of(&parsed, &within) {
                        let plan = explain(&writer, &sql, &params).await;
                        // `email:` is in no index, so its row is read.
                        let reads_the_index_alone =
                            covered && what != "groups" && !beside.contains("email");
                        let wanted = if reads_the_index_alone {
                            format!("SEARCH datalib_nodes USING COVERING INDEX {index} ")
                        } else {
                            "SEARCH datalib_nodes USING ".to_string()
                        };
                        if searched_index(&plan) != Some(index.as_str())
                            || !plan.iter().any(|d| d.starts_with(&wanted))
                        {
                            wrong.push(format!("{what} of {q:?} within {within:?}: {plan:?}"));
                        }
                    }
                }
            }
        }
        for (arms, index) in AT_ARMS {
            let node = "00000000-0000-8000-a000-000000000002";
            for beside in BESIDE {
                for (q, within) in [
                    (format!("source:x at:{node}{beside}"), vec![]),
                    (format!("at:{node}{beside}"), vec![]),
                    (
                        format!("at:{node}{beside}"),
                        vec![Within {
                            by: RowValue::Column(DatalibNodeColumn::SourceId),
                            value: Some("x".to_string()),
                        }],
                    ),
                ] {
                    let read = std::collections::HashMap::from([(node.to_string(), *arms)]);
                    let parsed = parse_query(&q).with_arms(&read);
                    for (what, (sql, params)) in statements_of(&parsed, &within) {
                        let plan = explain(&writer, &sql, &params).await;
                        let reads_the_index_alone = what != "groups" && !beside.contains("email");
                        let first = plan.iter().find(|d| d.contains(" datalib_nodes"));
                        let starts = |with: &str| first.is_some_and(|d| d.starts_with(with));
                        let right = match index {
                            Some(index) if reads_the_index_alone => starts(&format!(
                                "SEARCH datalib_nodes USING COVERING INDEX {index} "
                            )),
                            Some(index) => searched_index(&plan) == Some(*index),
                            None => plan.iter().any(|d| d == "MULTI-INDEX OR"),
                        };
                        // However many ways it holds rows, no one is read
                        // off what is wider than the node.
                        let wide = plan.iter().any(|d| {
                            d.starts_with("SCAN datalib_nodes")
                                || [
                                    "nodes_by_source_id",
                                    "nodes_by_is_document",
                                    "nodes_by_touched",
                                ]
                                .iter()
                                .any(|index| d.contains(index))
                        });
                        if !right || wide {
                            wrong.push(format!(
                                "{what} of {q:?} ({arms:?}) within {within:?}: {plan:?}"
                            ));
                        }
                    }
                }
            }
        }
        for q in [
            "source:x",
            "source:x is:document",
            "source:x after:2025-01-01",
            "source:x is:document after:2025-01-01",
            "source:x from:riker",
            "source:x from:riker is:document",
            "source:x -kind:x",
            "source:x channel:*",
            "source:x email:x",
        ] {
            let plan = plan_of(&writer, q).await;
            if searched_index(&plan) != Some("nodes_by_source_id") {
                wrong.push(format!("{q:?} (not by its source): {plan:?}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "{} plans (indexes made in reverse: {reversed}):\n{}",
            wrong.len(),
            wrong.join("\n")
        );
    }
}

/// A value `key` takes: its first word where its words are closed.
fn x(key: &str) -> &'static str {
    match keys::grid().find(key).map(|k| k.values()) {
        Some(Values::Words(words)) => words[0],
        _ => "x",
    }
}

async fn plan_of(db: &sqlx::SqlitePool, q: &str) -> Vec<String> {
    let (sql, params) = listing_sql(&parse_query(q), &[], &[]);
    explain(db, &sql, &params).await
}

pub(crate) async fn explain(db: &sqlx::SqlitePool, sql: &str, params: &[String]) -> Vec<String> {
    let mut query = Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}")).query();
    for p in params {
        query = query.bind(p.clone());
    }
    query
        .fetch_all(db)
        .await
        .expect("explain")
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect()
}

/// The `nodes_by_*` index a plan SEARCHes `datalib_nodes` with.
fn searched_index(plan: &[String]) -> Option<&str> {
    plan.iter()
        .filter(|d| d.starts_with("SEARCH datalib_nodes USING"))
        .find_map(|d| d.split("INDEX ").nth(1)?.split_whitespace().next())
        .filter(|name| name.starts_with("nodes_"))
}

/// A search narrowed to documents, alone or within sources, reads the
/// documents' index and no row of the table: fetching each document's
/// row took seconds a search on a cold disk, in a library of 60k
/// documents. Beside any other key the plan is the planner's, but a key
/// on a column still reads that key's index alone: what a filter keeps
/// comes out of it as row ids, and the row and its document are read
/// from `rows` by those. Reading each kept row's document from the table
/// took 1.2 s for one source of 82k rows, cold.
#[tokio::test]
async fn a_narrowing_to_documents_reads_their_index_alone() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;

    for ddl in GRID_INDEXES
        .iter()
        .map(|(_t, ddl)| *ddl)
        .chain(datalib_schema::search_terms::TERMS_DDL.iter().copied())
    {
        Sql::dynamic(test_sql_id!(), ddl)
            .query()
            .execute(&writer)
            .await
            .expect("create");
    }
    let plan_of = |sql: String, params: Vec<String>| {
        let writer = writer.clone();
        async move {
            let mut explain =
                Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}")).query();
            for p in &params {
                explain = explain.bind(p.clone());
            }
            explain
                .fetch_all(&writer)
                .await
                .expect("explain")
                .iter()
                .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
                .collect::<Vec<String>>()
        }
    };
    let covered = format!("SEARCH datalib_nodes USING COVERING INDEX {DOCUMENTS_INDEX} ");
    for q in [
        "is:document",
        "source:x is:document",
        "-source:x source:y is:document",
    ] {
        for read in [Matched::Rows, Matched::Documents] {
            let (sql, params) = matching_sql("datalib_nodes", read, &parse_query(q));
            let plan = plan_of(sql, params).await;
            assert!(
                plan.iter().any(|d| d.starts_with(&covered)),
                "{q:?} reading {read:?}: {plan:?}"
            );
        }
    }
    // `id:` also reads the few rows an email's `Message-ID` names by
    // their row id ([`FEW`]).
    for q in ["source:x", "kind:x", "from:riker source:x"] {
        let (sql, params) = matching_sql("datalib_nodes", Matched::Rows, &parse_query(q));
        let plan = plan_of(sql, params).await;
        let reads_the_table = plan
            .iter()
            .filter(|d| d.contains(" datalib_nodes ") || d.ends_with(" datalib_nodes"))
            .any(|d| !d.contains("COVERING INDEX"));
        assert!(!reads_the_table, "{q:?}: {plan:?}");
    }
    for q in [
        "-is:document",
        "kind:x is:document",
        "after:2025-01-01 is:document",
    ] {
        let (sql, _) = matching_sql("datalib_nodes", Matched::Rows, &parse_query(q));
        assert!(!sql.contains("INDEXED BY"), "{q:?}: {sql}");
    }
}

/// A listing sorted, or a search grouped, by what its index does not hold
/// reads the rows themselves, and by row id, in the table's order: read in
/// the order of the index that found them, 1.4M rows took 10 to 55 s on a
/// cold disk. What the index holds reads no row.
#[tokio::test]
async fn a_sort_and_a_grouping_read_their_rows_in_the_tables_order() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    commit(&writer, "schema").await;
    const BY_ROW_ID: &str = "SEARCH datalib_nodes USING INTEGER PRIMARY KEY (rowid=?)";
    // What is read of the table, but for the few rows `under:` looks up by
    // their uuid.
    let read = |(sql, params): (String, Vec<String>)| {
        let writer = writer.clone();
        async move {
            let mut plan = explain(&writer, &sql, &params).await;
            plan.retain(|d| {
                d.contains(" datalib_nodes")
                    && !d.contains("COVERING INDEX")
                    && !d.ends_with("sqlite_autoindex_datalib_nodes_1 (uuid=?)")
            });
            plan
        }
    };
    let sorted = |q: &str, sort: &str| read(listing_sql(&parse_query(q), &order(sort), &[]));
    let grouped = |q: &str, by: DatalibNodeColumn| {
        read(groups_sql(&parse_query(q), &[RowValue::Column(by)], None))
    };
    let none: [&str; 0] = [];
    let under = "under:00000000-0000-8000-a000-000000000002";
    // What a search leaves out is tested in the index too.
    for q in [
        under,
        "source:x",
        "source:x -kind:y",
        "is:document",
        "is:document -kind:y -source:x",
        "channel:x -kind:y",
        "after:2024-01-01",
        "after:2024-01-01 -kind:y",
        "kind:x",
        "kind:x -source:y",
    ] {
        for sort in [
            "created_at:desc",
            "name_ref",
            "size_bytes:desc",
            "author_ref:desc",
            "source_ref,created_at",
        ] {
            assert_eq!(sorted(q, sort).await, [BY_ROW_ID], "{q} by {sort}");
        }
        for by in [DatalibNodeColumn::Author, DatalibNodeColumn::Name] {
            assert_eq!(grouped(q, by).await, [BY_ROW_ID], "{q} grouped by {by:?}");
        }
        for by in [DatalibNodeColumn::SourceId, DatalibNodeColumn::Kind] {
            assert_eq!(grouped(q, by).await, none, "{q} grouped by {by:?}");
        }
        for sort in ["touched_at", "source_ref", "kind:desc,touched_at:desc"] {
            assert_eq!(sorted(q, sort).await, none, "{q} by {sort}");
        }
    }
    // A ranking's rows are found by their uuids, in the uuids' order.
    let ranked = ["x".to_string()];
    let by = [RowValue::Column(DatalibNodeColumn::SourceId)];
    assert_eq!(
        read(groups_sql(&parse_query(""), &by, Some(&ranked))).await,
        [BY_ROW_ID]
    );
}

/// A date range grouped by source or by kind comes off an index alone: read
/// from the table, in date order, the groups of 1.2M rows took 17 s. The
/// rows a ranking found are found by an index alone too, then read in the
/// table's order.
#[tokio::test]
async fn groups_of_a_date_range_read_no_row_of_the_table() {
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let writer = writer(&root).await;
    commit(&writer, "schema").await;
    let wide = parse_query("after:2024-01-01");
    let grouped = |by| groups_sql(&wide, &[RowValue::Column(by)], None).0;
    let ranked = format!(
        "SELECT uuid FROM datalib_nodes WHERE {} ORDER BY touched_at_utc",
        among_rows("datalib_nodes")
    );
    for (sql, index) in [
        (grouped(DatalibNodeColumn::SourceId), "nodes_by_touched"),
        (grouped(DatalibNodeColumn::Kind), "nodes_by_touched"),
        (ranked, "sqlite_autoindex_datalib_nodes_1"),
    ] {
        let plan: Vec<(i64, i64, i64, String)> =
            Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                .query_as()
                .bind("[]")
                .fetch_all(&writer)
                .await
                .unwrap();
        let covered = format!("SEARCH datalib_nodes USING COVERING INDEX {index} ");
        assert!(
            plan.iter().any(|(_, _, _, d)| d.starts_with(&covered)),
            "{sql}: {plan:?}"
        );
    }
}

/// A track is found where it was, and at a place and a time only where it
/// was there then: the ferry crosses the bay on the 13th and is in Sydney
/// on the 14th.
#[tokio::test]
async fn a_place_and_a_time_find_the_tracks_that_were_there_then() {
    use datalib_h3::{ancestor, locate, stored, Resolution};
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;
    let bay = (37.8199, -122.4783);
    let sydney = (-33.86, 151.21);
    let node = |uuid: &str, ended: Option<&str>, geo: Option<(f64, f64)>| {
        DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Gpx)
            .kind(datalib_schema::kinds::Kind::new("Log"))
            .source_label("GPX")
            .is_document(true)
            .created_at(ended.map(str::to_string))
            .geo(geo)
            .build()
            .unwrap()
    };
    insert_rows(
        &writer,
        &[
            node("ferry", Some("2364-04-14T09:30:00Z"), None),
            node("coarse", Some("2364-04-13T08:30:00Z"), None),
            node("route", None, None),
            node("photo", Some("2364-04-13T08:15:00Z"), Some(bay)),
            node("later", Some("2364-04-20T08:15:00Z"), Some(bay)),
        ],
    )
    .await;
    let ms = |at: &str| datalib_time::parse_strict(at).unwrap().to_unix_millis();
    for (track, at, place, times) in [
        (
            "ferry",
            9,
            bay,
            Some(("2364-04-13T08:00:00Z", "2364-04-13T08:30:00Z")),
        ),
        (
            "ferry",
            9,
            sydney,
            Some(("2364-04-14T09:00:00Z", "2364-04-14T09:30:00Z")),
        ),
        (
            "coarse",
            6,
            bay,
            Some(("2364-04-13T08:00:00Z", "2364-04-13T08:30:00Z")),
        ),
        ("route", 9, bay, None),
    ] {
        let at = Resolution::try_from(at).unwrap();
        let cell = ancestor(locate(place.0, place.1).unwrap(), at).unwrap();
        let (first, last) = times.map(|(a, b)| (ms(a), ms(b))).unzip();
        test_sql!("INSERT INTO track_cells VALUES (?, ?, ?, ?, ?, 7)")
            .query()
            .bind(track)
            .bind(stored(cell))
            .bind(first.map_or(-1, |ms| ms - ms % 3_600_000))
            .bind(first)
            .bind(last)
            .execute(&writer)
            .await
            .unwrap();
    }
    test_sql!("UPDATE datalib_nodes SET document_uuid = 'voyage' WHERE uuid = 'ferry'")
        .query()
        .execute(&writer)
        .await
        .unwrap();
    commit(&writer, "tracks").await;

    let near_bay = "near:37.8199,-122.4783,1km";
    let on = |day: u32| {
        let next = day + 1;
        format!("after:2364-04-{day}T00:00:00Z before:2364-04-{next}T00:00:00Z")
    };
    let mut asked = Vec::new();
    for (q, wanted) in [
        (
            near_bay.to_string(),
            vec!["coarse", "ferry", "later", "photo", "route"],
        ),
        // Then, not on the day it had left for Sydney.
        (
            format!("{near_bay} {}", on(13)),
            vec!["coarse", "ferry", "photo"],
        ),
        (format!("{near_bay} {}", on(14)), vec![]),
        ("near:-33.86,151.21,1km".into(), vec!["ferry"]),
        (format!("{near_bay} near:-33.86,151.21,1km"), vec!["ferry"]),
        ("near:0,0,1km".into(), vec![]),
        // It ended on the 14th, and was going on the 13th.
        (on(13), vec!["coarse", "ferry", "photo"]),
        (on(14), vec!["ferry"]),
        (on(15), vec![]),
        // A cell finer than the index's is the one that index has it in.
        (
            format!(
                "h3:{} {}",
                ancestor(locate(bay.0, bay.1).unwrap(), Resolution::Twelve).unwrap(),
                on(13)
            ),
            vec!["coarse", "ferry", "photo"],
        ),
        (
            "-near:-33.86,151.21,1km".into(),
            vec!["coarse", "later", "photo", "route"],
        ),
        (format!("-{near_bay} {}", on(13)), vec![]),
        (format!("{near_bay} is:document source:nothing"), vec![]),
        (
            "is:document -id:nothing".into(),
            vec!["coarse", "ferry", "later", "photo", "route"],
        ),
    ] {
        let found = repo.search(&parse_query(&q), 10).await.unwrap();
        let mut found: Vec<String> = found.into_iter().map(|r| r.uuid).collect();
        found.sort();
        assert_eq!(found, wanted, "{q}");
        asked.push(q);
    }

    // The map counts in a cell the tracks that a search for that cell too
    // finds, whichever of the resolutions they are held at.
    let held = repo.track_resolutions().await.unwrap();
    assert_eq!(held, [Resolution::Six, Resolution::Nine]);
    let mut counted = 0;
    for q in &asked {
        for held in &held {
            for drawn in [Resolution::Two, Resolution::Six, *held] {
                let everywhere = [datalib_h3::all_stored_at(*held)];
                let counts = repo
                    .track_counts(&parse_query(q), drawn, &everywhere, None)
                    .await
                    .unwrap();
                let of_held: &[&str] = match held {
                    Resolution::Six => &["coarse"],
                    _ => &["ferry", "route"],
                };
                for (cell, n) in counts {
                    let cell = datalib_h3::from_stored(cell).unwrap();
                    let there = parse_query(&format!("{q} h3:{cell}"));
                    let there = repo.search(&there, 10).await.unwrap();
                    let there = there.iter().filter(|r| of_held.contains(&r.uuid.as_str()));
                    assert_eq!(n, there.count() as i64, "{q} in {cell}");
                    counted += n;
                }
            }
        }
    }
    assert!(counted > 0);
    let bay_at = |r| stored(ancestor(locate(bay.0, bay.1).unwrap(), r).unwrap());
    let sydney_at = |r| stored(ancestor(locate(sydney.0, sydney.1).unwrap(), r).unwrap());
    let counts = async |q: &str, among: Option<&[String]>| {
        let everywhere = [datalib_h3::all_stored_at(Resolution::Nine)];
        let q = parse_query(q);
        let mut counts = repo
            .track_counts(&q, Resolution::Two, &everywhere, among)
            .await
            .unwrap();
        counts.sort();
        counts
    };
    let (in_bay, in_sydney) = (bay_at(Resolution::Two), sydney_at(Resolution::Two));
    let mut both = vec![(in_bay, 2), (in_sydney, 1)];
    both.sort();
    assert_eq!(counts("", None).await, both);
    // Where it was on the 13th, not everywhere it ever went.
    assert_eq!(counts(&on(13), None).await, [(in_bay, 1)]);
    // Free text names a document: every track in it is counted.
    let voyage = ["voyage".to_string()];
    let mut in_it = vec![(in_bay, 1), (in_sydney, 1)];
    in_it.sort();
    assert_eq!(counts("", Some(&voyage)).await, in_it);
}

/// `h3:<cell>` finds the rows located in a cell by H3's parent links, so
/// not one that lies in the cell on the map but descends from a neighbour
/// (datalib/backend/h3/README.md § "Inside a cell"); `-h3:<cell>` keeps
/// everything else, rows with no location included. `near:` finds what is
/// within its radius of a point or of a cell's centre.
#[tokio::test]
async fn a_cell_finds_the_rows_located_in_it() {
    use datalib_h3::{ancestor, locate, Resolution};
    let db_path = unique_db_path();
    let root = Arc::new(db_path.parent().unwrap().to_path_buf());
    let repo = DoltRepo::open(root.clone()).await.unwrap();
    let writer = writer(&root).await;

    let town = Resolution::Six;
    let (lat, lng) = (37.8199, -122.4783);
    let cell = ancestor(locate(lat, lng).unwrap(), town).unwrap();
    // A point in `cell` on the map whose finest cell descends from a
    // neighbour: the edge case `h3:` leaves out.
    let edge = (0..400)
        .flat_map(|i| {
            (0..400).map(move |j| (lat - 0.2 + i as f64 * 0.001, lng - 0.2 + j as f64 * 0.001))
        })
        .find(|&(a, b)| {
            let point = h3o::LatLng::new(a, b).unwrap();
            point.to_cell(town) == cell && ancestor(locate(a, b).unwrap(), town) != Some(cell)
        })
        .expect("a cell has an edge");
    let located = |uuid: &str, geo: Option<(f64, f64)>| {
        DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Lightroom)
            .kind(datalib_schema::kinds::Kind::new("Photo"))
            .source_label("Lightroom")
            .is_document(true)
            .geo(geo)
            .build()
            .unwrap()
    };
    insert_rows(
        &writer,
        &[
            located("bridge", Some((lat, lng))),
            located("edge", Some(edge)),
            located("risa", Some((-33.86, 151.21))),
            located("nowhere", None),
        ],
    )
    .await;
    commit(&writer, "rows").await;

    let found = |q: String| {
        let repo = &repo;
        async move {
            let mut uuids: Vec<String> = repo
                .search(&parse_query(&q), 10)
                .await
                .unwrap()
                .into_iter()
                .map(|r| r.uuid)
                .collect();
            uuids.sort();
            uuids
        }
    };
    assert_eq!(found(format!("h3:{cell}")).await, ["bridge"]);
    assert_eq!(
        found(format!("-h3:{cell}")).await,
        ["edge", "nowhere", "risa"]
    );
    let region = ancestor(cell, Resolution::Two).unwrap();
    assert_eq!(found(format!("h3:{region}")).await, ["bridge", "edge"]);

    // A circle is lat,lng,radius or cell,radius.
    let bridge = h3o::LatLng::new(lat, lng).unwrap();
    let to_edge = bridge.distance_km(h3o::LatLng::new(edge.0, edge.1).unwrap());
    let reach = |km: f64| format!("{lat},{lng},{km}km");
    assert_eq!(
        found(format!("near:{}", reach(to_edge + 0.05))).await,
        ["bridge", "edge"]
    );
    assert_eq!(found(format!("near:{lat},{lng},10m")).await, ["bridge"]);
    assert_eq!(found("near:-33.86,151.21,1km".into()).await, ["risa"]);
    assert_eq!(found(format!("near:{cell},30km")).await, ["bridge", "edge"]);
    assert_eq!(
        found(format!("-near:{}", reach(to_edge + 0.05))).await,
        ["nowhere", "risa"]
    );

    // A box is west,south,east,north, and holds what lies inside it.
    let bay = format!(
        "{},{},{},{}",
        lng - 0.25,
        lat - 0.25,
        lng + 0.25,
        lat + 0.25
    );
    assert_eq!(found(format!("bbox:{bay}")).await, ["bridge", "edge"]);
    assert_eq!(found("bbox:150,-34,152,-33".into()).await, ["risa"]);
    assert_eq!(found(format!("-bbox:{bay}")).await, ["nowhere", "risa"]);

    // Counted by cell, a row's coarse cell is its parent by H3's links.
    let sydney = ancestor(locate(-33.86, 151.21).unwrap(), Resolution::Two).unwrap();
    let mut counts = repo
        .cell_counts(&parse_query(""), Resolution::Two, None, None)
        .await
        .unwrap();
    counts.sort();
    let mut want = vec![
        (datalib_h3::stored(region), 2),
        (datalib_h3::stored(sydney), 1),
    ];
    want.sort();
    assert_eq!(counts, want);
    let near_bay = datalib_h3::merged_ranges(&[ancestor(cell, Resolution::One).unwrap()]);
    let counts = repo
        .cell_counts(&parse_query(""), Resolution::Two, Some(&near_bay), None)
        .await
        .unwrap();
    assert_eq!(counts, vec![(datalib_h3::stored(region), 2)]);

    // A tile at a fine resolution can need more ranges than SQLite joins
    // `SELECT`s by `UNION ALL` (500): they are bound as one value, and each
    // is still a walk of the index, never a scan of the table.
    let many: Vec<_> = (0..600i64)
        .map(|k| k * 10..=k * 10 + 1)
        .chain(near_bay.iter().cloned())
        .collect();
    let counts = repo
        .cell_counts(&parse_query(""), Resolution::Two, Some(&many), None)
        .await
        .unwrap();
    assert_eq!(counts, vec![(datalib_h3::stored(region), 2)]);
    let (sql, params) = datalib_unified_grid_and_search_index::db::cell_counts_sql(
        "datalib_nodes",
        &parse_query("is:document"),
        datalib_h3::parent_bits(Resolution::Two),
        Some(&many),
        None,
    );
    let plan = explain(&writer, &sql, &params).await;
    assert!(
        plan.iter()
            .any(|d| d.starts_with("SEARCH datalib_nodes USING")
                && d.contains("INDEX nodes_by_h3 (h3>? AND h3<?)")),
        "{plan:?}"
    );
    assert!(
        plan.iter().all(|d| !d.starts_with("SCAN datalib_nodes")),
        "{plan:?}"
    );

    let counts = repo
        .cell_counts(
            &parse_query(&format!("h3:{cell}")),
            Resolution::Two,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(counts, vec![(datalib_h3::stored(region), 1)]);
    let among = ["bridge".to_string()];
    let counts = repo
        .cell_counts(&parse_query(""), Resolution::Two, None, Some(&among))
        .await
        .unwrap();
    assert_eq!(counts, vec![(datalib_h3::stored(region), 1)]);
}
