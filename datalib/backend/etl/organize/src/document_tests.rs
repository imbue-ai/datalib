//! The engine beside a document store: what units emit, who holds a uuid
//! two of them claim, and what a problem is filed under, all ending where
//! a run from nothing does.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Result;
use datalib_etl::blob_cas::{blake3_hex, cas_path_for, open_cas_for_render, BlobCas};
use datalib_etl::doltlite_raw;
use datalib_etl_render::blocks::Block;
use datalib_etl_render::grid_index::{RenderedDocument, RenderedNode};
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_etl_render::section::Section;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};
use sqlx::{Row as _, SqlitePool};

use super::*;

const NOW: &str = "2369-04-15T00:00:00+00:00";

static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[text("chat_id"), text("author"), json("payload")],
};
static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[json("payload")],
};
static CHAT_TITLES: Table = Table {
    name: "organize_chat_titles",
    key: "chat",
    columns: &[text("title").indexed()],
};

const RAW_DDL: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS messages (\
     id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, author TEXT, payload TEXT)",
    "CREATE INDEX IF NOT EXISTS messages_by_chat ON messages (chat_id, id)",
    "CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, payload TEXT)",
];

fn row(document: &str, uuid: &str, words: &str) -> DatalibNode {
    let is_document = document == uuid;
    DatalibNode::builder()
        .uuid(uuid)
        .kind(Kind::new("Test"))
        .provider(Provider::Test)
        .source_label("Test")
        .words(words)
        .document_uuid(Some(document.to_string()))
        .created_at(Some(NOW.to_string()))
        .is_document(is_document)
        .item_count(is_document.then_some(1))
        .build()
        .unwrap()
}

fn document(uuid: &str, rows: Vec<DatalibNode>, sections: Vec<Section>) -> RenderedDocument {
    RenderedDocument {
        document_uuid: uuid.to_string(),
        source_id: "enterprise".to_string(),
        render_unit_key: None,
        render_version: 1,
        rows,
        sections,
        text_hash_blake3: None,
        front: Default::default(),
        heading: None,
        edges: Vec::new(),
        filings: Vec::new(),
        contact: None,
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
    }
}

/// Quotes nested past what the store's reader follows.
fn undrawable() -> Block {
    (0..200).fold(Block::Plain("Engage.".into()), |inside, _| {
        Block::Quote(vec![inside])
    })
}

/// A chat, each message a node in it.
struct Chats;

#[async_trait]
impl Organize for Chats {
    fn name(&self) -> &'static str {
        "chat"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&MESSAGES, "chat_id")]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&CHAT_TITLES]
    }
    async fn build(&self, unit: &str, read: &Reader) -> Result<Output> {
        let messages = read.list(&MESSAGES, "chat_id", unit).await?;
        let uuid = format!("talk:{unit}");
        let mut rows = vec![row(&uuid, &uuid, unit)];
        let mut sections = Vec::new();
        for m in messages.iter() {
            let Some(said) = read.json(m, "payload") else {
                continue;
            };
            let name = read
                .settle(|known| {
                    let who = m.get("author").unwrap_or_default();
                    let user = known.json(&USERS, who, "payload");
                    let name = user.and_then(|u| u["name"].as_str().map(str::to_string));
                    Ok(name.unwrap_or_else(|| who.to_string()))
                })
                .await?;
            let id = said["as"].as_str().unwrap_or(m.key());
            let node = format!("message:{id}");
            match said["does"].as_str() {
                Some("fail") => anyhow::bail!("a payload this build cannot read"),
                Some("panic") => panic!("the build fell over"),
                Some("repeat") => rows.push(row(&uuid, &node, "twice")),
                _ => {}
            }
            if let Some(file) = said["file"].as_str() {
                let held = read.settle(|known| Ok(known.blob(file).is_some())).await?;
                rows.push(row(&uuid, &format!("file:{id}"), &format!("held: {held}")));
            }
            rows.push(row(&uuid, &node, &format!("{name}: {said}")));
            let says = match said["does"].as_str() {
                Some("undrawable") => undrawable(),
                _ => Block::Plain(format!("{name}: {said}")),
            };
            sections.push(Section::says(Some(&node), vec![says]));
        }
        let title = CHAT_TITLES.row(unit).set("title", format!("t{unit}"));
        Ok(Output {
            rows: vec![title],
            ..Output::emitted([document(&uuid, rows, sections)])
        })
    }
}

/// A node for each chat's title, and one for each name, which two users
/// may share.
struct Names;

#[async_trait]
impl Organize for Names {
    fn name(&self) -> &'static str {
        "name"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&USERS), Units::Values(&CHAT_TITLES, "title")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> Result<Output> {
        let user = read.get(&USERS, unit).await?;
        let said = user.as_ref().and_then(|u| read.json(u, "payload"));
        let name = said.as_ref().and_then(|s| s["name"].as_str());
        let name = name.unwrap_or(unit);
        let uuid = format!("name:{name}");
        let node = DataNodeRow::new(uuid, "enterprise", Kind::new("Test")).named(name.to_string());
        Ok(Output::emitted([RenderedNode::new(
            node,
            Provider::Test,
            "Test",
            "",
            1,
        )]))
    }
}

fn source() -> Source {
    Source {
        raw: vec![&MESSAGES, &USERS],
        functions: vec![Box::new(Chats), Box::new(Names)],
        ..Source::of("enterprise")
    }
}

struct World {
    dir: tempfile::TempDir,
    raw: PathBuf,
    writer: SqlitePool,
    fresh: AtomicU32,
}

struct Seals<'a> {
    store: &'a IndexedMarkdownStore,
    every: usize,
    since: usize,
}

#[async_trait]
impl Observer for Seals<'_> {
    fn batch(&mut self, batch: Batch) -> Result<bool> {
        self.since += batch.units;
        Ok(self.since >= self.every)
    }
    async fn seal(&mut self) -> Result<()> {
        self.since = 0;
        self.store.commit("part").map(drop)
    }
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("entities.doltlite_db");
        World {
            writer: doltlite_raw::open(&raw, RAW_DDL).await.unwrap(),
            fresh: AtomicU32::new(0),
            dir,
            raw,
        }
    }

    fn tree(&self) -> PathBuf {
        self.dir.path().join("enterprise/render_markdown")
    }

    async fn commit(&self, statements: &[&str]) -> String {
        for s in statements {
            Sql::dynamic(test_sql_id!(), s)
                .raw()
                .execute(&self.writer)
                .await
                .unwrap_or_else(|e| panic!("{s}: {e}"));
        }
        doltlite_raw::commit_run(&self.writer, "change")
            .await
            .unwrap();
        let head = doltlite_raw::head_commit(&self.writer).await.unwrap();
        head.unwrap()
    }

    async fn run_into(&self, tree: &Path, source: &Source, commit: &str, limits: Limits) -> Report {
        let raw = doltlite_raw::open_reader(&self.raw, Some(commit))
            .await
            .unwrap()
            .unwrap();
        let store = IndexedMarkdownStore::open(tree, Provider::Test)
            .unwrap()
            .with_now(NOW);
        let organized = Organized::beside(&store, source).await.unwrap();
        let mut seals = Seals {
            store: &store,
            every: limits.commit_every,
            since: 0,
        };
        let files = open_cas_for_render(&self.raw).await.unwrap();
        let ran =
            bring_up_to_date(source, &raw, files.as_ref(), &organized, limits, &mut seals).await;
        let ran = ran.unwrap();
        if let Some(files) = files {
            files.close().await;
        }
        if ran.finished {
            store.commit("organize").unwrap();
        }
        store.close();
        raw.close().await;
        ran
    }

    async fn go(&self, statements: &[&str]) -> Report {
        let at = self.commit(statements).await;
        self.run_into(&self.tree(), &source(), &at, small()).await
    }

    /// Whether the store is the one a run from nothing makes, where no
    /// unit failed: one that did keeps what a new store never had.
    async fn check(&self, commit: &str, context: &str) -> bool {
        let n = self.fresh.fetch_add(1, Ordering::Relaxed);
        let tree = self.dir.path().join(format!("fresh{n}/render_markdown"));
        let report = self
            .run_into(&tree, &source(), commit, Limits::default())
            .await;
        let (have, want) = (contents(&self.tree()).await, contents(&tree).await);
        for (table, want) in &want {
            if report.failed == 0 || table == "organize_failed" || table == "organize_owed" {
                let only = |a: &[Vec<String>], b: &[Vec<String>]| -> Vec<String> {
                    let rows = a.iter().filter(|r| !b.contains(r));
                    rows.map(|r| r.join("|").replace("|null", "")).collect()
                };
                let have = &have[table];
                assert!(
                    have == want,
                    "{table}: {context}\n  only here: {:#?}\n  only from nothing: {:#?}",
                    only(have, want),
                    only(want, have)
                );
            }
        }
        report.failed == 0
    }

    async fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        let reader = doltlite_raw::open_reader(&path_for(&self.tree()), None)
            .await
            .unwrap()
            .unwrap();
        let rows = rows(reader.pool(), sql).await;
        reader.close().await;
        rows
    }

    /// Each problem this step filed: what it is about, why, and in which
    /// words.
    async fn problems(&self) -> Vec<Vec<String>> {
        self.rows(
            "SELECT p.scope_key, p.code, n.preview FROM problem_nodes p \
               JOIN datalib_nodes n ON n.uuid = p.uuid ORDER BY 1, 2, 3",
        )
        .await
    }

    async fn nodes(&self) -> Vec<String> {
        let rows = self
            .rows(
                "SELECT uuid FROM datalib_nodes \
                  WHERE uuid NOT IN (SELECT uuid FROM problem_nodes) ORDER BY uuid",
            )
            .await;
        rows.into_iter().flatten().collect()
    }
}

async fn rows(pool: &SqlitePool, sql: &str) -> Vec<Vec<String>> {
    let rows = Sql::dynamic(test_sql_id!(), sql)
        .query()
        .fetch_all(pool)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    rows.iter()
        .map(|r| {
            (0..r.columns().len())
                .map(|i| match r.try_get::<Option<String>, _>(i) {
                    Ok(v) => v.unwrap_or_else(|| "null".into()),
                    Err(_) => r
                        .try_get::<i64, _>(i)
                        .map_or_else(|_| "?".into(), |n| n.to_string()),
                })
                .collect()
        })
        .collect()
}

/// Every row of every table but where the last run left off. A problem's
/// step is named by its tree, which a store to compare with has not.
async fn contents(tree: &Path) -> BTreeMap<String, Vec<Vec<String>>> {
    let reader = doltlite_raw::open_reader(&path_for(tree), None)
        .await
        .unwrap()
        .unwrap();
    let step = datalib_store_meta::step_of(&path_for(tree)).unwrap();
    let tables = rows(
        reader.pool(),
        "SELECT name FROM sqlite_master WHERE type = 'table' \
           AND name NOT IN ('organize_raw_cursor', '_datalib_meta')",
    )
    .await;
    let mut out = BTreeMap::new();
    for table in tables.into_iter().flatten() {
        let mut held = rows(reader.pool(), &format!("SELECT * FROM {table}")).await;
        for cell in held.iter_mut().flatten() {
            *cell = cell.replace(&step, "<step>");
        }
        held.sort();
        out.insert(table, held);
    }
    reader.close().await;
    out
}

fn small() -> Limits {
    Limits {
        units: 2,
        commit_every: 3,
        ..Limits::default()
    }
}

fn message(id: &str, chat: &str, author: &str, payload: &str) -> String {
    format!("INSERT OR REPLACE INTO messages VALUES ('{id}', '{chat}', '{author}', '{payload}')")
}

fn user(id: &str, name: &str) -> String {
    format!("INSERT OR REPLACE INTO users VALUES ('{id}', '{{\"name\":\"{name}\"}}')")
}

async fn started() -> World {
    let world = World::new().await;
    world
        .go(&[
            &user("u1", "Picard"),
            &user("u2", "Riker"),
            &message("m1", "c1", "u1", "{}"),
            &message("m2", "c1", "u2", "{}"),
            &message("m3", "c2", "u1", "{}"),
        ])
        .await;
    world
}

#[tokio::test(flavor = "multi_thread")]
async fn documents_and_nodes_follow_their_units() {
    let world = started().await;
    let all = [
        "message:m1",
        "message:m2",
        "message:m3",
        "name:Picard",
        "name:Riker",
        "name:tc1",
        "name:tc2",
        "talk:c1",
        "talk:c2",
    ];
    assert_eq!(world.nodes().await, all);
    let gone = world
        .go(&["DELETE FROM messages WHERE chat_id = 'c2'"])
        .await;
    assert_eq!(gone.documents_removed, 2, "the chat and its title");
    let left: Vec<&str> = all
        .into_iter()
        .filter(|n| !["talk:c2", "message:m3", "name:tc2"].contains(n))
        .collect();
    assert_eq!(world.nodes().await, left);
    let renamed = world.go(&[&user("u2", "Number One")]).await;
    assert_eq!(renamed.built, [("chat", 1), ("name", 1)]);
    let said = world
        .rows("SELECT preview FROM datalib_nodes WHERE uuid = 'message:m2'")
        .await;
    assert!(said[0][0].starts_with("Number One"), "{said:?}");
}

/// Of two units that claim one node the first by name has it, whichever is
/// built first, and the other's document is there again once it is free.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_two_units_claim_is_the_first_ones() {
    let world = started().await;
    world
        .go(&[&message("m2", "c1", "u2", "{\"as\":\"m3\"}")])
        .await;
    let nodes = world.nodes().await;
    assert!(nodes.contains(&"message:m3".to_string()), "{nodes:?}");
    assert!(!nodes.contains(&"talk:c2".to_string()), "{nodes:?}");
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["chat:c2", "ignored"]);
    let at = world.commit(&[]).await;
    world.check(&at, "claimed").await;

    world.go(&[&message("m2", "c1", "u2", "{}")]).await;
    assert!(world.nodes().await.contains(&"talk:c2".to_string()));
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
    let at = world.commit(&[]).await;
    world.check(&at, "free again").await;
}

/// No raw row says that a file the store had lost is there again.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_comes_back_reaches_who_asked_for_it() {
    let world = started().await;
    let hash = blake3_hex(b"Engage.");
    let carrying = format!("{{\"file\":\"{hash}\"}}");
    world.go(&[&message("m2", "c1", "u2", &carrying)]).await;
    let said = "SELECT preview FROM datalib_nodes WHERE uuid = 'file:m2'";
    assert_eq!(world.rows(said).await, [["held: false"]]);
    assert_eq!(world.go(&[]).await.units(), 0);

    let files = BlobCas::open(&cas_path_for(&world.raw)).await.unwrap();
    assert_eq!(files.put(b"Engage.", None).await.unwrap(), hash);
    files.close().await;
    let ran = world.go(&[]).await;
    assert_eq!(world.rows(said).await, [["held: true"]]);
    assert_eq!(ran.units(), 1);
    let at = world.commit(&[]).await;
    world.check(&at, "the file is back").await;
    assert_eq!(world.go(&[]).await.units(), 0);
}

/// A unit that fails keeps its document, but not one a node was taken
/// from: that document is no longer whole.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unit_does_not_keep_a_document_that_lost_a_node() {
    let world = started().await;
    world
        .go(&[
            &message("m2", "c1", "u2", "{\"as\":\"m3\"}"),
            &message("m4", "c2", "u2", "{\"does\":\"fail\"}"),
        ])
        .await;
    let nodes = world.nodes().await;
    assert!(nodes.contains(&"message:m3".to_string()), "{nodes:?}");
    assert!(!nodes.contains(&"talk:c2".to_string()), "{nodes:?}");
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["chat:c2", "render_failed"]);
}

/// A build that errs, one that panics and one no store would take each
/// cost their own unit only, which keeps its document and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unit_keeps_its_document_and_says_why() {
    for (does, says) in [
        ("fail", "a payload this build cannot read"),
        ("panic", "the build fell over"),
        ("repeat", "two of its rows have the uuid"),
    ] {
        let world = started().await;
        let payload = format!("{{\"does\":\"{does}\"}}");
        let broken = world
            .go(&[
                &message("m2", "c1", "u2", &payload),
                &message("m4", "c3", "u2", &payload),
                &message("m5", "c4", "u2", "{}"),
            ])
            .await;
        assert_eq!(broken.failed, 2, "{does}");
        let nodes = world.nodes().await;
        assert!(nodes.contains(&"message:m2".to_string()), "{does}");
        assert!(nodes.contains(&"talk:c4".to_string()), "{does}");
        let problems = world.problems().await;
        let about: Vec<&str> = problems.iter().map(|p| p[0].as_str()).collect();
        assert_eq!(about, ["chat:c3", "talk:c1"], "{does}: {problems:?}");
        assert!(
            problems.iter().all(|p| p[2].contains(says)),
            "{does}: {problems:?}"
        );
        world
            .go(&["UPDATE messages SET payload = '{}' WHERE id IN ('m2', 'm4')"])
            .await;
        assert_eq!(world.problems().await, Vec::<Vec<String>>::new(), "{does}");
    }
}

/// A piece no reader could draw is found while the document is stored, and
/// takes only itself out of it.
#[tokio::test(flavor = "multi_thread")]
async fn what_cannot_be_drawn_is_a_problem_before_anyone_opens_it() {
    let world = started().await;
    let undrawable = "{\"does\":\"undrawable\"}";
    let ran = world.go(&[&message("m2", "c1", "u2", undrawable)]).await;
    assert_eq!(ran.failed, 0);
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["talk:c1", "render_failed"]);
    let store = IndexedMarkdownStore::open_for_reading(&world.tree(), None)
        .unwrap()
        .unwrap();
    let text = store.document_text("talk:c1").unwrap().unwrap();
    store.close();
    assert!(
        text.contains("Picard") && text.contains("could not be shown"),
        "{text}"
    );
    world.go(&[&message("m2", "c1", "u2", "{}")]).await;
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
}

/// Every unit that reads a row that will not parse finds the one problem,
/// which stands until none does.
#[tokio::test(flavor = "multi_thread")]
async fn an_unparsable_row_is_one_problem_however_many_read_it() {
    let world = started().await;
    world
        .go(&["UPDATE users SET payload = '{' WHERE id = 'u1'"])
        .await;
    let found = world
        .rows("SELECT fn, unit FROM organize_problems ORDER BY 1, 2")
        .await;
    assert_eq!(found, [["chat", "c1"], ["chat", "c2"], ["name", "u1"]]);
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["users:u1", "undeserializable"]);

    world
        .go(&["DELETE FROM messages WHERE author = 'u1'"])
        .await;
    assert_eq!(world.problems().await, problems, "one unit still reads it");
    world.go(&[&user("u1", "Picard")]).await;
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
}

/// A store an earlier build filled is brought along where it is: what it
/// put under other units is taken over, or goes.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_another_writer_filled_is_taken_over() {
    let world = World::new().await;
    let of = |uuid: &str, message: &str| RenderedDocument {
        render_unit_key: Some("an older key".to_string()),
        ..document(
            uuid,
            vec![row(uuid, uuid, "old"), row(uuid, message, "old")],
            Vec::new(),
        )
    };
    let store = IndexedMarkdownStore::open(&world.tree(), Provider::Test)
        .unwrap()
        .with_now(NOW);
    for md in [
        of("talk:c1", "message:m9"),
        of("talk:old", "message:m1"),
        of("talk:no one's", "message:no one's"),
    ] {
        store.put_document(&md).unwrap();
    }
    store.commit("an older build's").unwrap();
    store.close();
    let at = world
        .commit(&[&user("u1", "Picard"), &message("m1", "c1", "u1", "{}")])
        .await;
    let stopped = Limits {
        stop_after: Some(0),
        ..small()
    };
    world.run_into(&world.tree(), &source(), &at, stopped).await;
    assert_eq!(
        world.nodes().await.len(),
        6,
        "nothing goes before it is replaced"
    );
    world.run_into(&world.tree(), &source(), &at, small()).await;
    assert_eq!(
        world.nodes().await,
        ["message:m1", "name:Picard", "name:tc1", "talk:c1"]
    );
    world.check(&at, "taken over").await;
}

/// A sync that changed nothing a function reads leaves the store alone,
/// its last commit and all.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_no_function_reads_moves_nothing() {
    let world = started().await;
    let head = || async {
        world
            .rows("SELECT hash FROM dolt_branches WHERE name = 'main'")
            .await
    };
    let before = head().await;
    let ran = world
        .go(&["CREATE TABLE read_by_none (id TEXT PRIMARY KEY)"])
        .await;
    assert!(!ran.moved);
    assert_eq!(head().await, before);
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn random_change(rng: &mut Rng) -> String {
    let (m, c, u) = (rng.below(8), rng.below(4), rng.below(4));
    match rng.below(9) {
        0 => format!("DELETE FROM messages WHERE id = 'm{m}'"),
        1 => format!("DELETE FROM users WHERE id = 'u{u}'"),
        2 => format!("DELETE FROM messages WHERE chat_id = 'c{c}'"),
        3 => user(&format!("u{u}"), &format!("Ensign {}", rng.below(2))),
        4 => format!("INSERT OR REPLACE INTO users VALUES ('u{u}', '{{')"),
        _ => {
            let payload = match rng.below(40) {
                0 => "{\"does\":\"fail\"}".to_string(),
                1..=3 => "{\"does\":\"undrawable\"}".to_string(),
                4 => "{".to_string(),
                5..=20 => format!("{{\"as\":\"m{}\"}}", rng.below(8)),
                n => format!("{{\"n\":{n}}}"),
            };
            let (m, c, u) = (format!("m{m}"), format!("c{c}"), format!("u{u}"));
            message(&m, &c, &u, &payload)
        }
    }
}

/// Long random histories, forward and back, some runs cut off, with ids
/// claimed twice and given up, and rows that cannot be read or drawn.
#[tokio::test(flavor = "multi_thread")]
async fn random_histories_end_where_a_run_from_nothing_does() {
    let mut set = tokio::task::JoinSet::new();
    for seed in 1..=8 {
        set.spawn(async move {
            let mut rng = Rng(seed * 0x9E37_79B9);
            let world = World::new().await;
            let mut commits = vec![world.commit(&[&message("m1", "c1", "u1", "{}")]).await];
            let (mut checks, mut exact) = (0, 0);
            for step in 0..25 {
                let changes: Vec<String> = (0..=rng.below(5))
                    .map(|_| random_change(&mut rng))
                    .collect();
                let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
                commits.push(world.commit(&changes).await);
                let to = match rng.below(4) {
                    0 => commits[rng.below(commits.len())].clone(),
                    _ => commits[commits.len() - 1].clone(),
                };
                let stops = rng.below(3) == 0;
                let limits = Limits {
                    units: 1 + rng.below(4),
                    commit_every: 1 + rng.below(4),
                    stop_after: stops.then(|| rng.below(6)),
                    ..Limits::default()
                };
                let ran = world.run_into(&world.tree(), &source(), &to, limits).await;
                if ran.finished {
                    checks += 1;
                    let context = format!("seed {seed}, step {step}");
                    exact += usize::from(world.check(&to, &context).await);
                }
            }
            (checks, exact)
        });
    }
    let (mut checks, mut exact) = (0, 0);
    while let Some(done) = set.join_next().await {
        let (c, e) = done.unwrap();
        checks += c;
        exact += e;
    }
    assert!(exact * 2 > checks, "{exact} of {checks} compared every row");
}
