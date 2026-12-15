//! A library's tree read from the grid index a level at a time: a source's
//! top, a workspace's channels, an account's labels.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use datalib_etl::stop::StopFlag;
use datalib_etl_render::grid_index::{
    build_grid_index_for, close_index, RenderedDocument, RenderedNode,
};
use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_schema::data_nodes::TREE_INDEXES;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::providers::Provider;
use datalib_unified_grid_and_search_index::at_node::FACTS_SQL;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::places::{
    Key, Node, Place, PlacesPage, HOLDING_PLACES_SQL, LEVEL_SQL, NODE_SQL,
};
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use datalib_uri::library::source_data_uuid;

use crate::dolt_backend_integration::{unique_db_path, writer};
use datalib_sql::{test_sql_id, Sql};

pub(crate) const SOURCE: &str = "slack";

pub(crate) fn stamp(minute: u32) -> String {
    format!("2364-02-11T09:{minute:02}:00+00:00")
}

pub(crate) fn row(uuid: &str, parent: &str, markdown: &str, created_at: &str) -> DatalibNode {
    let document = uuid == markdown;
    DatalibNode::builder()
        .uuid(uuid)
        .provider(Provider::Slack)
        .kind(if document {
            datalib_schema::kinds::Kind::new("Slack Thread")
        } else {
            datalib_schema::kinds::Kind::new("Message")
        })
        .source_label("Slack")
        .is_document(document)
        .item_count(document.then_some(1))
        .created_at(Some(created_at.to_string()))
        .author(Some("Geordi La Forge".to_string()))
        .words(format!("about {uuid}"))
        .document_uuid(Some(markdown.to_string()))
        .parent_uuid(Some(parent.to_string()))
        .build()
        .expect("a valid row")
}

fn thread(t: &str, minute: u32) -> RenderedDocument {
    thread_in("ws", "bridge", t, minute)
}

/// A container emitted on its own, as Slack's renderer emits a workspace
/// and its channels, at `at`.
pub(crate) fn container(
    uuid: &str,
    kind: &'static str,
    name: Option<&str>,
    at: &Lineage,
) -> DataNodeRow {
    DataNodeRow::new(uuid, SOURCE, datalib_schema::kinds::Kind::new(kind))
        .named(name.map(String::from))
        .place()
        .under(at)
}

pub(crate) fn workspace(ws: &str) -> DataNodeRow {
    container(
        ws,
        "Slack Workspace",
        Some(&format!("#{ws}")),
        &Lineage::top(),
    )
}

pub(crate) fn channel(ws: &str, channel: &str) -> DataNodeRow {
    let in_workspace = Lineage::top().below(&workspace(ws));
    container(
        channel,
        "Slack Channel",
        Some(&format!("#{channel}")),
        &in_workspace,
    )
}

/// Thread `t` at `minute`, in `channel` of workspace `ws`, which are
/// emitted on their own: the thread's document tells of its own node
/// alone, as Slack's renderer does.
pub(crate) fn thread_in(ws: &str, channel_uuid: &str, t: &str, minute: u32) -> RenderedDocument {
    let in_channel = Lineage::top()
        .below(&workspace(ws))
        .below(&channel(ws, channel_uuid));
    let thread = DataNodeRow::new(t, SOURCE, datalib_schema::kinds::Kind::new("Slack Thread"))
        .named(Some(format!("#{t}")))
        .under(&in_channel);
    node_document(thread, minute)
}

/// The document that is `node`, written at `minute`: its row is the
/// node's.
pub(crate) fn node_document(node: DataNodeRow, minute: u32) -> RenderedDocument {
    let t = node.uuid.clone();
    let own = DatalibNode::builder()
        .node(&node)
        .provider(Provider::Slack)
        .source_label("Slack")
        .is_document(true)
        .item_count(Some(1))
        .created_at(Some(stamp(minute)))
        .author(Some("Geordi La Forge".to_string()))
        .words(format!("about {t}"))
        .document_uuid(Some(t.clone()))
        .build()
        .expect("a valid row");
    RenderedDocument {
        heading: None,
        text_hash_blake3: None,
        document_uuid: t.to_string(),
        source_id: SOURCE.to_string(),
        render_unit_key: None,
        render_version: 1,
        rows: vec![own],
        sections: Vec::new(),
        front: Default::default(),
        edges: Vec::new(),
        contact: None,
        filings: Vec::new(),
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

/// A workspace `ws` with two channels, `bridge` and `ops`, each a place no
/// document holds a row for, emitted on their own; and a label `lbl`
/// emitted in an account `acct` that nothing tells of.
fn containers() -> Vec<DataNodeRow> {
    let account = container("acct", "Account", None, &Lineage::top());
    let label = container(
        "lbl",
        "Label",
        Some("#lbl"),
        &Lineage::top().below(&account),
    );
    vec![
        workspace("ws"),
        channel("ws", "bridge"),
        channel("ws", "ops"),
        label,
    ]
}

/// Threads `t1`..`t3` in `bridge`, each a document. `t1` holds messages
/// `m1`..`m5` a minute apart from minute 10. `t2` and `t3` are filed under
/// the label `lbl`, and `t2` under the workspace too.
fn documents() -> Vec<RenderedDocument> {
    let (mut t1, mut t2, mut t3) = (thread("t1", 1), thread("t2", 2), thread("t3", 3));
    for i in 1..=5 {
        let m = format!("m{i}");
        t1.rows.push(row(&m, "t1", "t1", &stamp(9 + i)));
    }
    for under in ["lbl", "ws"] {
        t2.filings.push(FilingRow::new("t2", "t2", under));
    }
    t3.filings.push(FilingRow::new("t3", "t3", "lbl"));
    vec![t1, t2, t3]
}

/// A library holding `containers()` and `documents()`, rendered and
/// indexed as a sync does.
struct Library {
    root: Arc<PathBuf>,
    repo: DoltRepo,
}

async fn seeded() -> Library {
    let root = Arc::new(unique_db_path().parent().unwrap().to_path_buf());
    sync(&root, containers(), documents(), vec![]).await;
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    Library { root, repo }
}

impl Library {
    async fn sync(&self, nodes: Vec<DataNodeRow>, docs: Vec<RenderedDocument>, gone: Vec<&str>) {
        sync(&self.root, nodes, docs, gone).await;
    }
}

/// Emit `nodes`, render `docs`, drop the documents `gone`, and index what
/// moved.
pub(crate) async fn sync(
    root: &Path,
    nodes: Vec<DataNodeRow>,
    docs: Vec<RenderedDocument>,
    gone: Vec<&str>,
) {
    let rendered = datalib_etl::layout::render_markdown_root(root, SOURCE);
    let gone: Vec<String> = gone.into_iter().map(String::from).collect();
    let nodes: Vec<datalib_etl_render::processor::Emitted> = nodes
        .into_iter()
        .map(|n| {
            RenderedNode::new(n, Provider::Slack, "Slack", "workspaces and channels", 1).into()
        })
        .collect();
    tokio::task::spawn_blocking(move || {
        let store =
            IndexedMarkdownStore::open(&rendered, datalib_schema::providers::Provider::Test)
                .expect("open the render store");
        store.put_nodes(&nodes).expect("emit the containers");
        for d in &docs {
            store.put_document(d).expect("render a document");
        }
        store.remove_documents(&gone).expect("drop documents");
        store.commit("test render").expect("commit");
        store.close();
    })
    .await
    .expect("render");
    let pool = writer(root).await;
    build_grid_index_for(
        &pool,
        root,
        &[SOURCE.to_string()],
        |_: &str| {},
        None,
        &StopFlag::new(),
    )
    .await
    .expect("index");
    close_index(pool).await.expect("close the index");
}

/// The parent `spelled` names in these tests: a source's top as
/// `source:<id>`, its data node, else a place's uuid.
fn parent(spelled: &str) -> String {
    match spelled.strip_prefix("source:") {
        Some(id) => source_data_uuid(id),
        None => spelled.to_string(),
    }
}

async fn page(repo: &DoltRepo, parent_of: &str, after: &Key, limit: usize) -> PlacesPage {
    let parent = parent(parent_of);
    repo.places(&parent, after, limit)
        .await
        .unwrap_or_else(|e| panic!("places in {parent_of}: {e}"))
}

/// The whole of a level, read `limit` places at a time.
async fn level(repo: &DoltRepo, parent: &str, limit: usize) -> Vec<Place> {
    let (mut listed, mut after) = (Vec::new(), Key::default());
    loop {
        let p = page(repo, parent, &after, limit).await;
        assert!(p.places.len() <= limit, "{p:?}");
        listed.extend(p.places);
        let Some(next) = p.after else { break listed };
        after = next;
    }
}

async fn uuids(repo: &DoltRepo, parent: &str) -> Vec<String> {
    let one_by_one = level(repo, parent, 1).await;
    assert_eq!(one_by_one, level(repo, parent, 10).await, "{parent}");
    one_by_one.into_iter().map(|p| p.uuid).collect()
}

/// A place that arrives after a page was read, before the page's last
/// place, is on no later page, and one after it is on the next: the cursor
/// is a key, never a count.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_place_moves_no_page() {
    let library = seeded().await;
    let repo = &library.repo;
    let first = page(repo, "ws", &Key::default(), 1).await;
    assert_eq!(first.places[0].uuid, "bridge");
    assert!(first.at.is_some(), "a page names the commit it was read at");
    let after = first.after.expect("more after bridge");

    library
        .sync(
            vec![channel("ws", "academy"), channel("ws", "medical")],
            vec![
                thread_in("ws", "academy", "t6", 6),
                thread_in("ws", "medical", "t7", 7),
            ],
            vec![],
        )
        .await;
    let rest = page(repo, "ws", &after, 10).await;
    let rest: Vec<&str> = rest.places.iter().map(|p| p.uuid.as_str()).collect();
    assert_eq!(rest, ["medical", "ops"]);
    assert_eq!(
        uuids(repo, "ws").await,
        ["academy", "bridge", "medical", "ops"]
    );
}

/// A container emitted again at another key, or in another place, is
/// listed once, where it now is, wherever it is listed from. A listing of
/// places once held a container in two places, and on two pages of one.
#[tokio::test(flavor = "multi_thread")]
async fn a_container_emitted_again_elsewhere_is_listed_once_where_it_is() {
    let library = seeded().await;
    let repo = &library.repo;
    assert_eq!(uuids(repo, "ws").await, ["bridge", "ops"]);

    let renamed = channel("ws", "bridge")
        .named(Some("#main-bridge".to_string()))
        .sort_key("9".to_string());
    library.sync(vec![renamed], vec![], vec![]).await;
    assert_eq!(
        uuids(repo, "ws").await,
        ["ops", "bridge"],
        "once, at its key"
    );
    let p = level(repo, "ws", 10).await;
    assert_eq!(p[1].name.as_deref(), Some("#main-bridge"));

    let at_top = container("bridge", "Slack Channel", None, &Lineage::top());
    library.sync(vec![at_top], vec![], vec![]).await;
    assert_eq!(uuids(repo, "ws").await, ["ops"], "moved out of ws");
    assert_eq!(uuids(repo, "source:slack").await, ["bridge", "ws"]);

    library
        .sync(vec![channel("ws", "bridge")], vec![], vec![])
        .await;
    assert_eq!(uuids(repo, "ws").await, ["bridge", "ops"]);
    assert_eq!(uuids(repo, "source:slack").await, ["ws"]);
}

/// A level holds places alone, each once: not the threads and messages
/// that live there, nor what is filed there.
/// Each says what it is and whether places lie below it, and one that is a
/// document names it. A label whose account nothing tells of is under
/// that account, not at its source's top, and another source's top holds
/// none of these.
#[tokio::test(flavor = "multi_thread")]
async fn a_level_holds_only_places() {
    let library = seeded().await;
    let repo = &library.repo;
    let top = level(repo, "source:slack", 10).await;
    assert_eq!(
        top,
        [Place {
            uuid: "ws".into(),
            sort_key: String::new(),
            kind: "Slack Workspace".into(),
            name: Some("#ws".into()),
            preview: Some(String::new()),
            document_uuid: None,
            places_below: true,
            named_after: Vec::new(),
        }]
    );
    assert_eq!(
        uuids(repo, "ws").await,
        ["bridge", "ops"],
        "t2 is filed there but no place"
    );
    let channels = level(repo, "ws", 10).await;
    assert!(
        channels.iter().all(|c| !c.places_below),
        "threads are not places: {channels:?}"
    );
    assert_eq!(uuids(repo, "bridge").await, Vec::<String>::new());
    assert_eq!(uuids(repo, "acct").await, ["lbl"]);
    assert_eq!(uuids(repo, "source:email").await, Vec::<String>::new());
    assert_eq!(
        repo.holding_places(&[source_data_uuid("slack"), source_data_uuid("email")])
            .await
            .expect("read the top"),
        [source_data_uuid("slack")]
    );

    let mut wiki = thread("wiki", 8);
    wiki.rows[0].is_place = true;
    library.sync(vec![], vec![wiki], vec![]).await;
    let page = level(repo, "bridge", 10).await;
    assert_eq!(page.len(), 1, "{page:?}");
    assert_eq!(page[0].document_uuid.as_deref(), Some("wiki"));
    assert_eq!(page[0].preview.as_deref(), Some("about wiki"));
}

pub(crate) async fn plan(w: &sqlx::SqlitePool, sql: &str, binds: usize) -> Vec<String> {
    let mut query = Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}")).query();
    for _ in 0..binds {
        query = query.bind("x");
    }
    query
        .fetch_all(w)
        .await
        .expect("explain")
        .iter()
        .map(|r| sqlx::Row::get::<String, _>(r, "detail"))
        .collect()
}

/// A level, of a place or at a source's top, is one range of `nodes_that_are_places`
/// read in order with no sort, and so is each place's question of whether
/// more lie below it; nothing reads a table whole. And every index made
/// for the tree is one some read of it plans with.
/// A `datalib:node/…` link opens any node by its uuid: a place, and a
/// thread that is a document and no place.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_is_read_by_its_uuid() {
    let library = seeded().await;
    let repo = &library.repo;
    assert_eq!(
        repo.node("bridge").await.expect("read bridge"),
        Some(Node {
            uuid: "bridge".into(),
            source_id: SOURCE.into(),
            kind: "Slack Channel".into(),
            name: Some("#bridge".into()),
            preview: Some(String::new()),
            document_uuid: None,
            author_handle: None,
            places_below: false,
            named_after: Vec::new(),
        })
    );
    let thread = repo
        .node("t1")
        .await
        .expect("read t1")
        .expect("t1 is a node");
    assert_eq!(thread.document_uuid.as_deref(), Some("t1"), "{thread:?}");
    assert_eq!(repo.node("nowhere").await.expect("read nowhere"), None);
}

/// A node's canonical path: the node, then each node above it to the top
/// of its source, saying which are places. A thread is no place; its
/// channel and workspace are.
#[tokio::test(flavor = "multi_thread")]
async fn a_nodes_ancestors_are_read_up_to_its_source() {
    let library = seeded().await;
    let up = library
        .repo
        .ancestors("t1")
        .await
        .expect("read t1's ancestors");
    let read: Vec<(&str, bool)> = up.iter().map(|a| (a.uuid.as_str(), a.is_place)).collect();
    assert_eq!(read, [("t1", false), ("bridge", true), ("ws", true)]);
    assert!(up.iter().all(|a| a.source_id == SOURCE));
    assert!(library.repo.ancestors("nowhere").await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_read_of_the_tree_is_served_by_its_index() {
    let library = seeded().await;
    let w = writer(&library.root).await;
    let level = "SEARCH n USING INDEX nodes_that_are_places (parent_uuid=";
    let below = "SEARCH b USING COVERING INDEX nodes_that_are_places (parent_uuid=";
    let holding =
        "SEARCH datalib_nodes EXISTS USING COVERING INDEX nodes_that_are_places (parent_uuid=";
    let mut used = std::collections::BTreeSet::new();
    let mut unserved = Vec::new();
    for (sql, binds, wanted) in [
        (LEVEL_SQL.to_string(), 4, vec![level, below]),
        (HOLDING_PLACES_SQL.to_string(), 1, vec![holding]),
        (
            NODE_SQL.to_string(),
            1,
            vec!["SEARCH n USING INDEX sqlite_autoindex_datalib_nodes_1 (uuid=?)"],
        ),
        (FACTS_SQL.to_string(), 1, vec![]),
    ] {
        let plan = plan(&w, &sql, binds).await;
        let searched = wanted.iter().all(|w| plan.iter().any(|d| d.starts_with(w)));
        let sorts = plan.iter().any(|d| d.contains("FOR ORDER BY"));
        if !searched || sorts || reads_a_whole_table(&plan) {
            unserved.push(format!("{sql}: {plan:?}"));
        }
        used.extend(index_names(&plan));
    }
    assert!(unserved.is_empty(), "{}", unserved.join("\n"));
    let unused: Vec<&str> = TREE_INDEXES
        .iter()
        .filter_map(|ddl| ddl.split_whitespace().nth(5))
        .filter(|name| !used.contains(*name))
        .collect();
    assert!(unused.is_empty(), "no read plans with these: {unused:?}");
}

/// `SCAN CONSTANT ROW` is a `SELECT` of no table.
fn reads_a_whole_table(plan: &[String]) -> bool {
    plan.iter()
        .any(|d| d.starts_with("SCAN") && d != "SCAN CONSTANT ROW" && !d.contains("VIRTUAL TABLE"))
}

fn index_names(plan: &[String]) -> Vec<String> {
    plan.iter()
        .filter_map(|d| d.split("INDEX ").nth(1))
        .filter_map(|rest| rest.split_whitespace().next())
        .map(String::from)
        .collect()
}
