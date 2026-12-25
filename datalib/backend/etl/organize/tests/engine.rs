//! The engine against a small made-up source: whatever the raw rows did
//! and wherever a run stopped, the store an incremental run leaves is the
//! one a run from nothing makes, reads and all.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{bail, Result};
use async_trait::async_trait;
use datalib_etl::blob_cas::{blake3_hex, cas_path_for, open_cas_for_render, BlobCas};
use datalib_etl::doltlite_raw;
use datalib_etl::raw_index::RawIndex;
use datalib_etl_organize::{
    blob, json, text, value, Function, Limits, Output, Reader, Report, Row, Run, Source, Table,
    Units,
};
use datalib_etl_organize_replay::commit;
use datalib_etl_render::blocks::Block;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::indexed_markdown::{path_for, IndexedMarkdownStore};
use datalib_etl_render::node_parts::{DocumentFacts, NodeParts};
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::node_filings::FilingRow;
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_schema::providers::Provider;
use datalib_sql::{test_sql_id, Sql};
use serde_json::Value;
use sqlx::{Row as _, SqlitePool};

const NOW: &str = "2369-04-15T00:00:00+00:00";

static CHATS: Table = Table {
    name: "chats",
    key: "id",
    columns: &[text("name"), text("kind")],
};
static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[
        text("chat_id"),
        text("author"),
        json("payload"),
        value(&MESSAGES_BY_ANSWERED),
    ],
};
/// Which message each answers, which only its payload says.
static MESSAGES_BY_ANSWERED: RawIndex =
    RawIndex::new("messages_by_answered", "messages", "{payload->$.reply_to}");
static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[json("payload")],
};
/// One the source does not list.
static LOGS: Table = Table {
    name: "logs",
    key: "id",
    columns: &[],
};
/// A message under each tag its payload names, which no raw column does.
static TAGGED: Table = Table {
    name: "organize_tagged",
    key: "id",
    columns: &[text("tag").indexed()],
};

const RAW_DDL: &[&str] = &[
    // `seen` is a column the source does not declare.
    "CREATE TABLE IF NOT EXISTS chats (id TEXT PRIMARY KEY, name TEXT, kind TEXT, seen TEXT)",
    "CREATE TABLE IF NOT EXISTS messages (\
     id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, author TEXT, payload TEXT)",
    "CREATE INDEX IF NOT EXISTS messages_by_chat ON messages (chat_id, id)",
    "CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, payload TEXT)",
    "CREATE TABLE IF NOT EXISTS logs (id TEXT PRIMARY KEY)",
];

const MESSAGE: Function = Function::new("message", Units::Rows(&MESSAGES)).writes(&TAGGED);
const CHAT: Function = Function::new("chat", Units::Values(&MESSAGES, "chat_id"));
const TAG: Function = Function::new("tag", Units::Values(&TAGGED, "tag"));
/// A message others answer, whether or not it is held.
const ANSWERED: Function = Function::new(
    "answered",
    Units::Values(&MESSAGES, MESSAGES_BY_ANSWERED.name),
);
const NAME: Function = Function::new("name", Units::Rows(&USERS)).and(Units::Rows(&CHATS));
const PART: Function = Function::new("part", Units::Rows(&MESSAGES));

struct Enterprise {
    functions: &'static [Function],
    version: u32,
}

/// What every test runs but the few that need another.
const SHIP: Enterprise = Enterprise {
    functions: &[MESSAGE, CHAT, TAG, NAME, ANSWERED],
    version: 1,
};

#[async_trait]
impl Source for Enterprise {
    fn id(&self) -> &str {
        "enterprise"
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&CHATS, &MESSAGES, &USERS]
    }
    fn functions(&self) -> &'static [Function] {
        self.functions
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        match name {
            "message" => message(unit, read).await,
            "chat" => self.chat(unit, read).await,
            // A place for the chats that are direct messages, as a later
            // version has it.
            "dms" => {
                let chats = read.whole(&CHATS).await?;
                let any = chats.iter().any(|c| c.get("kind") == Some("dm"));
                Ok(Output::nodes(any.then(|| place("dms", "DMs"))))
            }
            "tag" => {
                let tagged = read.list(&TAGGED, "tag", unit).await?;
                let name = format!("{} messages", tagged.len());
                Ok(Output::nodes([place(&format!("tag:{unit}"), &name)]))
            }
            "answered" => {
                let answers = read
                    .list(&MESSAGES, MESSAGES_BY_ANSWERED.name, unit)
                    .await?;
                let name = format!("{} answers", answers.len());
                Ok(Output::nodes([place(&format!("answered:{unit}"), &name)]))
            }
            // Two users may share one.
            "name" => {
                let user = read.get(&USERS, unit).await?;
                let said = user.and_then(|u| read.json(&u, "payload"));
                let name = said.and_then(|s| s["name"].as_str().map(str::to_string));
                let name = name.unwrap_or_else(|| unit.to_string());
                Ok(Output::nodes([place(&format!("name:{name}"), &name)]))
            }
            "part" => {
                let whole = read.get(&CHATS, "c1").await?.expect("the chat");
                let made = read.once(&whole, || {
                    MADE.fetch_add(1, Ordering::Relaxed);
                    if whole.get("kind") == Some("torn") {
                        let torn = Problem::record(Reason::UncoveredType, "torn");
                        read.report_row(&CHATS, "c1", Severity::Warning, torn);
                    }
                    whole.get("name").unwrap_or_default().to_string()
                });
                Ok(Output::nodes([place(&format!("part:{unit}"), &made)]))
            }
            "listed" => Ok(Output::nodes([place(&format!("listed:{unit}"), "Listed")])),
            "unindexed" => refused(read.list(&MESSAGES, "author", "u1").await),
            "undeclared column" => refused(read.list(&USERS, "email", "x").await),
            "own table" => refused(read.whole(&TAGGED).await),
            "unlisted" => refused(read.whole(&LOGS).await),
            "waits" => std::future::pending().await,
            other => unreachable!("{other}"),
        }
    }
}

/// How often the function `part` made what its units share.
static MADE: AtomicU32 = AtomicU32::new(0);

fn refused(asked: Result<Vec<Row>>) -> Result<Output> {
    asked.map(|_| Output::default())
}

fn place(uuid: &str, name: &str) -> NodeParts {
    let node = DataNodeRow::new(uuid, "enterprise", Kind::new("Test")).named(name.to_string());
    NodeParts::place(&node, Provider::Test, "Test").unwrap()
}

fn row(document: &str, uuid: &str, name: &str) -> DatalibNode {
    let is_document = document == uuid;
    let row = DatalibNode::builder()
        .uuid(uuid)
        .kind(Kind::new("Test"))
        .provider(Provider::Test)
        .source_label("Test")
        .words(name)
        .document_uuid(Some(document.to_string()))
        .parent_uuid((!is_document).then(|| document.to_string()))
        .created_at(Some(NOW.to_string()))
        .is_document(is_document)
        .item_count(Some(1))
        .build()
        .unwrap();
    DatalibNode {
        source_id: Some("enterprise".to_string()),
        name: Some(name.to_string()),
        ..row
    }
}

/// Quotes nested past what the store's reader follows.
fn undrawable() -> Block {
    (0..200).fold(Block::Plain("Engage.".into()), |inside, _| {
        Block::Quote(vec![inside])
    })
}

/// A node in its chat, one under it for its file, and a place it may hand
/// to another message.
async fn message(unit: &str, read: &Reader) -> Result<Output> {
    let Some(m) = read.get(&MESSAGES, unit).await? else {
        bail!("a message that is gone was built");
    };
    let Some(said) = read.json(&m, "payload") else {
        return Ok(Output::default());
    };
    for _ in 0..said["torn"].as_u64().unwrap_or(0) {
        let torn = Problem::record(Reason::UncoveredType, "torn");
        read.report_row(&MESSAGES, unit, Severity::Warning, torn);
    }
    let chat = format!("talk:{}", m.get("chat_id").unwrap_or_default());
    let who = m.get("author").unwrap_or_default();
    let user = read.get(&USERS, who).await?;
    let user = user.and_then(|u| read.json(&u, "payload"));
    let name = user.and_then(|u| u["name"].as_str().map(str::to_string));
    let mut name = name.unwrap_or_else(|| format!("user {who}"));
    let id = said["as"].as_str().unwrap_or(unit);
    let uuid = format!("message:{id}");
    let mut nodes = Vec::new();
    match said["does"].as_str() {
        Some("fail") => bail!("a payload this build cannot read"),
        Some("panic") => panic!("the build fell over"),
        Some("repeat") => nodes.push(NodeParts::of(row(&chat, &uuid, "twice"))),
        _ => {}
    }
    if let Some(to) = said["reply_to"].as_str() {
        name += match read.get(&MESSAGES, to).await? {
            Some(_) => " replies",
            None => " replies to nothing held",
        };
    }
    if let Some(file) = said["file"].as_str() {
        let held = read.settle(|known| Ok(known.blob(file).is_some())).await?;
        let mut file = row(&chat, &format!("file:{id}"), &format!("held: {held}"));
        file.parent_uuid = Some(uuid.clone());
        nodes.push(NodeParts::of(file));
    }
    if let Some(file) = said["reads"].as_str() {
        let bytes = match said["at"].as_str() {
            Some(path) => read.bytes_on_disk(Path::new(path), file).await?,
            None => read.bytes(file).await?,
        };
        let words = bytes.map(|b| String::from_utf8_lossy(&b).into_owned());
        let words = format!("reads {}", words.as_deref().unwrap_or("nothing"));
        let mut file = row(&chat, &format!("file:{id}"), &words);
        file.parent_uuid = Some(uuid.clone());
        nodes.push(NodeParts::of(file));
    }
    if let Some(pinned) = said["pin"].as_str() {
        nodes.push(place(&format!("pin:{pinned}"), "Pin"));
    }
    let tags = said["tags"].as_array().into_iter().flatten();
    let tags: Vec<&str> = tags.filter_map(Value::as_str).collect();
    let filed = tags
        .iter()
        .map(|t| FilingRow::new(&chat, &uuid, format!("tag:{t}")));
    let says = match said["does"].as_str() {
        Some("undrawable") => undrawable(),
        _ => Block::Plain(name.clone()),
    };
    let mut node = row(&chat, &uuid, &name);
    node.author_handle = Some(format!("test:{who}"));
    nodes.push(NodeParts {
        section: Some(Section::says(Some(&uuid), vec![says]).at(OrderKey::default().text(id))),
        filings: filed.collect(),
        ..NodeParts::of(node)
    });
    let row = |tag: &&str| {
        let row = TAGGED.row(format!("{unit}|{tag}"));
        row.set("tag", tag.to_string())
    };
    Ok(Output {
        rows: tags.iter().map(row).collect(),
        nodes,
    })
}

impl Enterprise {
    /// A chat, which knows of its messages only what they add up to.
    async fn chat(&self, unit: &str, read: &Reader) -> Result<Output> {
        let uuid = format!("talk:{unit}");
        let chat = read.get(&CHATS, unit).await?;
        let field = |c: &str| chat.as_ref().and_then(|r| r.get(c)).map(str::to_string);
        let sum = read.adds_up(&uuid).await?;
        let name = field("name").unwrap_or_else(|| unit.to_string());
        let mut own = row(&uuid, &uuid, &format!("{name} ({})", sum.item_count));
        own.item_count = Some(sum.item_count);
        if self.version > 1 && field("kind").as_deref() == Some("dm") {
            own.parent_uuid = Some("dms".to_string());
        }
        Ok(Output::nodes([NodeParts {
            document: Some(DocumentFacts::default()),
            ..NodeParts::of(own)
        }]))
    }
}

async fn opened(raw: &Path) -> SqlitePool {
    let index = MESSAGES_BY_ANSWERED.create_sql();
    let ddl = [RAW_DDL, &[index.as_str()]].concat();
    doltlite_raw::open(raw, &ddl).await.unwrap()
}

struct World {
    dir: tempfile::TempDir,
    raw: PathBuf,
    writer: SqlitePool,
    fresh: AtomicU32,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("entities.doltlite_db");
        World {
            writer: opened(&raw).await,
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

    async fn run_into(
        &self,
        tree: &Path,
        source: &dyn Source,
        params: &str,
        at: &str,
        limits: Limits,
    ) -> Result<Report> {
        let raw = doltlite_raw::open_reader(&self.raw, Some(at)).await?;
        let raw = raw.unwrap();
        let store = IndexedMarkdownStore::open(tree, Provider::Test)?.with_now(NOW);
        let files = open_cas_for_render(&self.raw).await?;
        let run = Run {
            source,
            params,
            raw: &raw,
            raw_db: &self.raw,
            blobs: files.as_ref(),
            store: &store,
            limits,
        };
        let ran = commit(&run).await;
        if let Some(files) = files {
            files.close().await;
        }
        store.close();
        raw.close().await;
        ran
    }

    /// Bring the store to `commit`.
    async fn to(&self, source: &dyn Source, commit: &str, limits: Limits) -> Report {
        let tree = self.tree();
        let ran = self.run_into(&tree, source, "", commit, limits).await;
        ran.unwrap()
    }

    /// Commit `statements`, and bring the store there.
    async fn go(&self, statements: &[&str]) -> Report {
        let at = self.commit(statements).await;
        self.to(&SHIP, &at, small()).await
    }

    /// Whether the store is the one a run from nothing makes, and holds what
    /// the ship's rows say it should.
    async fn check(&self, source: &dyn Source, commit: &str, context: &str) -> bool {
        let whole = self.is_the_one_from_nothing(source, commit, context).await;
        if let (true, Some((nodes, filings))) = (whole, self.expected(commit).await) {
            let held = self
                .rows(
                    "SELECT uuid, name, parent_uuid FROM datalib_nodes \
                  WHERE uuid NOT IN (SELECT uuid FROM problem_nodes) ORDER BY uuid",
                )
                .await;
            assert_eq!(held, nodes, "{context}, at {commit}");
            let held = self
                .rows("SELECT node_uuid, under_uuid FROM node_filings ORDER BY 1, 2")
                .await;
            assert_eq!(held, filings, "{context}, at {commit}");
        }
        whole
    }

    /// Checks the store against the one a run from nothing makes, and says
    /// whether every unit was built: one that was not keeps what a new
    /// store never had.
    async fn is_the_one_from_nothing(
        &self,
        source: &dyn Source,
        commit: &str,
        context: &str,
    ) -> bool {
        let n = self.fresh.fetch_add(1, Ordering::Relaxed);
        let tree = self.dir.path().join(format!("fresh{n}/render_markdown"));
        let limits = Limits::default();
        let report = self.run_into(&tree, source, "", commit, limits).await;
        let failed = report.unwrap().failed;
        let (have, want) = (contents(&self.tree()).await, contents(&tree).await);
        std::fs::remove_dir_all(&tree).unwrap();
        let only = |a: &[Vec<String>], b: &[Vec<String>]| -> String {
            let rows = a.iter().filter(|r| !b.contains(r));
            let rows: Vec<String> = rows.map(|r| r.join("|").replace("|null", "")).collect();
            rows.join("\n    ")
        };
        let mut wrong = String::new();
        for (table, want) in &want {
            let have = &have[table];
            if have != want && (failed == 0 || table == "organize_owed") {
                let (here, there) = (only(have, want), only(want, have));
                wrong += &format!("\n{table}: here\n    {here}\n  from nothing\n    {there}");
            }
        }
        assert!(wrong.is_empty(), "{context}, at {commit}{wrong}");
        failed == 0
    }

    /// The nodes and filings of the raw rows, worked out without the
    /// engine: a run from nothing uses it too, and one bug in it can leave
    /// both stores wrong in the same way. None where a payload asks for
    /// more than tags, a pin and a reply.
    async fn expected(&self, commit: &str) -> Option<(Vec<Vec<String>>, Vec<Vec<String>>)> {
        let raw = doltlite_raw::open_reader(&self.raw, Some(commit)).await;
        let raw = raw.unwrap().unwrap();
        let users = rows(raw.pool(), "SELECT id, payload FROM users").await;
        let chats = rows(raw.pool(), "SELECT id, name FROM chats").await;
        let sql = "SELECT id, chat_id, author, payload FROM messages";
        let messages = rows(raw.pool(), sql).await;
        raw.close().await;

        let mut names: BTreeMap<&str, String> = BTreeMap::new();
        for user in &users {
            let said: Value = serde_json::from_str(&user[1]).ok()?;
            names.insert(&user[0], said["name"].as_str()?.to_string());
        }
        let mut nodes = BTreeSet::new();
        let mut filings = Vec::new();
        let mut node = |uuid: String, name: String, parent: &str| {
            nodes.insert(vec![uuid, name, parent.to_string()]);
        };
        let mut tagged: BTreeMap<String, usize> = BTreeMap::new();
        let mut held: BTreeMap<&str, usize> = BTreeMap::new();
        let mut answered: BTreeMap<String, usize> = BTreeMap::new();
        for m in &messages {
            let [id, chat, by, payload] = &m[..] else {
                unreachable!()
            };
            let said: Value = serde_json::from_str(payload).ok()?;
            if ["as", "does", "file"].iter().any(|k| !said[k].is_null()) {
                return None;
            }
            let mut name = names.get(by.as_str()).cloned();
            let name = name.get_or_insert_with(|| format!("user {by}"));
            if let Some(to) = said["reply_to"].as_str() {
                *name += match messages.iter().any(|m| m[0] == to) {
                    true => " replies",
                    false => " replies to nothing held",
                };
                *answered.entry(to.to_string()).or_default() += 1;
            }
            *held.entry(chat).or_default() += 1;
            node(
                format!("message:{id}"),
                name.clone(),
                &format!("talk:{chat}"),
            );
            for tag in said["tags"].as_array().into_iter().flatten() {
                let tag = tag.as_str().unwrap();
                *tagged.entry(tag.to_string()).or_default() += 1;
                filings.push(vec![format!("message:{id}"), format!("tag:{tag}")]);
            }
            if let Some(pinned) = said["pin"].as_str() {
                node(format!("pin:{pinned}"), "Pin".into(), "null");
            }
        }
        for (chat, n) in held {
            let row = chats.iter().find(|c| c[0] == chat);
            let name = row.map_or(chat, |c| c[1].as_str());
            node(format!("talk:{chat}"), format!("{name} ({n})"), "null");
        }
        for (to, n) in answered {
            node(format!("answered:{to}"), format!("{n} answers"), "null");
        }
        for (tag, n) in tagged {
            node(format!("tag:{tag}"), format!("{n} messages"), "null");
        }
        for name in names
            .into_values()
            .chain(chats.iter().map(|c| c[0].clone()))
        {
            node(format!("name:{name}"), name, "null");
        }
        filings.sort();
        Some((nodes.into_iter().collect(), filings))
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

    /// How many messages the chat `uuid` says it holds.
    async fn count(&self, uuid: &str) -> String {
        let sql = format!("SELECT item_count FROM datalib_nodes WHERE uuid = '{uuid}'");
        self.rows(&sql).await.concat().concat()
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
        ..Limits::default()
    }
}

fn sent(id: &str, chat: &str, author: &str, payload: &str) -> String {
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
            &sent("m1", "c1", "u1", "{}"),
            &sent("m2", "c1", "u2", "{}"),
            &sent("m3", "c2", "u1", "{}"),
        ])
        .await;
    world
}

#[tokio::test(flavor = "multi_thread")]
async fn nodes_follow_their_units() {
    let world = started().await;
    let all = [
        "message:m1",
        "message:m2",
        "message:m3",
        "name:Picard",
        "name:Riker",
        "talk:c1",
        "talk:c2",
    ];
    assert_eq!(world.nodes().await, all);
    let gone = world
        .go(&["DELETE FROM messages WHERE chat_id = 'c2'"])
        .await;
    assert_eq!((gone.nodes_removed, gone.documents_removed), (2, 1));
    let left: Vec<&str> = all
        .into_iter()
        .filter(|n| !["talk:c2", "message:m3"].contains(n))
        .collect();
    assert_eq!(world.nodes().await, left);
    let renamed = world.go(&[&user("u2", "Number One")]).await;
    assert_eq!(
        renamed.built,
        [
            ("message", 1),
            ("chat", 1),
            ("tag", 0),
            ("name", 1),
            ("answered", 0)
        ]
    );
    let said = world
        .rows("SELECT preview FROM datalib_nodes WHERE uuid = 'message:m2'")
        .await;
    assert!(said[0][0].starts_with("Number One"), "{said:?}");
}

/// Of two units that claim one node the first by name has it, whichever is
/// built first; the other is without it until it is free.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_two_units_claim_is_the_first_ones() {
    let world = started().await;
    let carrying = "{\"as\":\"m3\"}";
    world.go(&[&sent("m2", "c1", "u2", carrying)]).await;
    let holds = "SELECT document_uuid FROM datalib_nodes WHERE uuid = 'message:m3'";
    assert_eq!(world.rows(holds).await, [["talk:c1"]]);
    assert!(world.nodes().await.contains(&"talk:c2".to_string()));
    assert_eq!(world.count("talk:c1").await, "2");
    assert_eq!(world.count("talk:c2").await, "0");
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["message:m3", "ignored"]);
    let at = world.commit(&[]).await;
    world.check(&SHIP, &at, "claimed").await;

    world.go(&[&sent("m2", "c1", "u2", "{}")]).await;
    assert_eq!(world.rows(holds).await, [["talk:c2"]]);
    assert_eq!(world.count("talk:c2").await, "1");
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
    let at = world.commit(&[]).await;
    world.check(&SHIP, &at, "free again").await;
}

/// The holder let go and a later unit took the node in one batch, and the
/// unit before that one, which had asked for it too, was never told.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_passed_on_goes_to_the_first_who_asked_for_it() {
    let world = World::new().await;
    let claiming = |m: &str, n: u32| sent(m, "c1", "u1", &format!("{{\"as\":\"x\",\"n\":{n}}}"));
    world
        .go(&[&claiming("m1", 0), &claiming("m2", 0), &claiming("m3", 0)])
        .await;
    world
        .go(&[&sent("m1", "c1", "u1", "{}"), &claiming("m3", 1)])
        .await;
    let holds = "SELECT unit FROM organize_nodes WHERE uuid = 'message:x'";
    assert_eq!(world.rows(holds).await, [["m2"]]);
}

/// The chat is built again for a message in it, and no other message is.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_message_builds_itself_and_its_chats_row() {
    let world = started().await;
    let before = world.count("talk:c1").await;
    let ran = world.go(&[&sent("m4", "c1", "u2", "{}")]).await;
    assert_eq!(
        ran.built,
        [
            ("message", 1),
            ("chat", 1),
            ("tag", 0),
            ("name", 0),
            ("answered", 0)
        ]
    );
    assert_eq!((before.as_str(), ran.nodes), ("2", 2));
    assert_eq!(world.count("talk:c1").await, "3");
}

/// A message says whether the blob store holds the file it names.
#[tokio::test(flavor = "multi_thread")]
async fn a_unit_asks_what_the_blob_store_holds() {
    let world = started().await;
    let files = BlobCas::open(&cas_path_for(&world.raw)).await.unwrap();
    let held = files.put(b"Engage.", None).await.unwrap();
    files.close().await;
    for (hash, says) in [
        (blake3_hex(b"Belay that."), "held: false"),
        (held, "held: true"),
    ] {
        let carrying = format!("{{\"file\":\"{hash}\"}}");
        world.go(&[&sent("m2", "c1", "u2", &carrying)]).await;
        let said = "SELECT preview FROM datalib_nodes WHERE uuid = 'file:m2'";
        assert_eq!(world.rows(said).await, [[says]]);
    }
}

/// Units that want more bytes than a batch may hold are handed theirs a file
/// at a time, and two that want the same file read it once.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_is_handed_only_so_many_bytes_at_once() {
    let mut statements = Vec::new();
    for bytes in [1 << 20, 1] {
        let world = started().await;
        let files = BlobCas::open(&cas_path_for(&world.raw)).await.unwrap();
        let engage = files.put(b"Engage.", None).await.unwrap();
        let energize = files.put(b"Energize.", None).await.unwrap();
        files.close().await;
        let lost = blake3_hex(b"Belay that.");
        let messages: Vec<String> = [&engage, &energize, &engage, &lost]
            .iter()
            .enumerate()
            .map(|(i, file)| {
                let reading = format!("{{\"reads\":\"{file}\"}}");
                sent(&format!("m{}", i + 5), "c1", "u2", &reading)
            })
            .collect();
        let messages: Vec<&str> = messages.iter().map(String::as_str).collect();
        let at = world.commit(&messages).await;
        let limits = Limits {
            bytes,
            ..Limits::default()
        };
        statements.push(world.to(&SHIP, &at, limits).await.statements);
        let said = "SELECT preview FROM datalib_nodes WHERE uuid GLOB 'file:*' ORDER BY uuid";
        let [engage, energize] = ["reads Engage.", "reads Energize."];
        assert_eq!(
            world.rows(said).await,
            [[engage], [energize], [engage], ["reads nothing"]]
        );
        // Nothing else to answer in the whole batch.
        let at = world
            .commit(&[&sent(
                "m9",
                "c1",
                "u2",
                &format!("{{\"reads\":\"{lost}\"}}"),
            )])
            .await;
        assert!(world.to(&SHIP, &at, limits).await.finished);
        assert_eq!(world.rows(said).await.len(), 5);
    }
    assert_eq!(
        statements[1] - statements[0],
        1,
        "one more for one more file"
    );
}

/// A file its owner keeps is read where it is, for as long as it holds the
/// bytes the raw row says; one that is gone is a failure, which keeps what
/// the unit had.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_on_disk_is_read_only_while_it_is_the_one_the_row_names() {
    let world = started().await;
    let dir = tempfile::tempdir().unwrap();
    let order = dir.path().join("order.txt");
    std::fs::write(&order, "Engage.").unwrap();
    let reading = |of: &[u8], note: &str| {
        let (hash, at) = (blake3_hex(of), order.display());
        let payload = format!("{{\"reads\":\"{hash}\",\"at\":\"{at}\",\"note\":\"{note}\"}}");
        sent("m5", "c1", "u2", &payload)
    };
    let said = "SELECT preview FROM datalib_nodes WHERE uuid = 'file:m5'";
    assert_eq!(world.go(&[&reading(b"Engage.", "")]).await.failed, 0);
    assert_eq!(world.rows(said).await, [["reads Engage."]]);
    assert_eq!(world.go(&[&reading(b"Belay that.", "")]).await.failed, 0);
    assert_eq!(world.rows(said).await, [["reads nothing"]]);

    world.go(&[&reading(b"Engage.", "")]).await;
    std::fs::remove_file(&order).unwrap();
    let at = world.commit(&[&reading(b"Engage.", "again")]).await;
    let ran = world.to(&SHIP, &at, Limits::default()).await;
    assert_eq!(ran.failed, 1);
    assert_eq!(world.rows(said).await, [["reads Engage."]]);
}

/// A unit that fails keeps its nodes, but not one that was taken from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unit_does_not_keep_a_node_it_lost() {
    let world = started().await;
    world
        .go(&[
            &sent("m2", "c1", "u2", "{\"as\":\"m3\"}"),
            &sent("m3", "c2", "u1", "{\"does\":\"fail\"}"),
        ])
        .await;
    let holds = "SELECT document_uuid FROM datalib_nodes WHERE uuid = 'message:m3'";
    assert_eq!(world.rows(holds).await, [["talk:c1"]]);
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["message:m3", "render_failed"]);
}

/// A build that errs, one that panics and one no store would take each
/// cost their own unit only, which keeps its nodes and says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_unit_keeps_its_nodes_and_says_why() {
    for (does, says) in [
        ("fail", "a payload this build cannot read"),
        ("panic", "the build fell over"),
        ("repeat", "two of its nodes have the uuid"),
    ] {
        let world = started().await;
        let payload = format!("{{\"does\":\"{does}\"}}");
        let broken = world
            .go(&[
                &sent("m2", "c1", "u2", &payload),
                &sent("m4", "c3", "u2", &payload),
                &sent("m5", "c4", "u2", "{}"),
            ])
            .await;
        assert_eq!(broken.failed, 2, "{does}");
        let nodes = world.nodes().await;
        assert!(nodes.contains(&"message:m2".to_string()), "{does}");
        assert!(nodes.contains(&"talk:c4".to_string()), "{does}");
        let problems = world.problems().await;
        let about: Vec<&str> = problems.iter().map(|p| p[0].as_str()).collect();
        assert_eq!(about, ["message:m4", "talk:c1"], "{does}: {problems:?}");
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
    let ran = world.go(&[&sent("m2", "c1", "u2", undrawable)]).await;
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
    world.go(&[&sent("m2", "c1", "u2", "{}")]).await;
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
}

/// One thing wrong with a row in two places is one problem that says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_problem_found_twice_says_it_was() {
    let world = started().await;
    world.go(&[&sent("m2", "c1", "u2", "{\"torn\":2}")]).await;
    let problems = world.problems().await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0][..2], ["messages:m2", "uncovered_type"]);
    assert!(problems[0][2].contains("2 times"), "{problems:?}");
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
        .rows("SELECT function, unit FROM organize_problems ORDER BY 1, 2")
        .await;
    assert_eq!(
        found,
        [["message", "m1"], ["message", "m3"], ["name", "u1"]]
    );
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
    // As an earlier build stored one: whole.
    let of = |uuid: &str, message: &str| RenderedDocument {
        document_uuid: uuid.to_string(),
        source_id: "enterprise".to_string(),
        rows: vec![row(uuid, uuid, "old"), row(uuid, message, "old")],
        sections: vec![Section::says(Some(uuid), vec![Block::Plain("old".into())])],
        front: Default::default(),
        heading: None,
        edges: Vec::new(),
        filings: Vec::new(),
        contact: None,
        photos: Vec::new(),
        images: Vec::new(),
        problems: Vec::new(),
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
    // About a document that stays, and not found by this build.
    let old = ProblemRow::new(
        "enterprise",
        Stage::Render,
        Scope::Markdown("talk:c1"),
        None,
        Severity::Warning,
        Problem::record(Reason::UncoveredType, "an older build said so"),
    );
    store.put_problems_in(&["talk:c1"], &[old]).unwrap();
    store.commit("an older build's").unwrap();
    store.close();
    let at = world
        .commit(&[&user("u1", "Picard"), &sent("m1", "c1", "u1", "{}")])
        .await;
    let stopped = Limits {
        stop_after: Some(0),
        ..small()
    };
    world.to(&SHIP, &at, stopped).await;
    assert_eq!(world.problems().await.len(), 1);
    assert_eq!(
        world.nodes().await.len(),
        6,
        "nothing goes before it is replaced"
    );
    world.to(&SHIP, &at, small()).await;
    assert_eq!(
        world.nodes().await,
        ["message:m1", "name:Picard", "talk:c1"]
    );
    assert_eq!(world.problems().await, Vec::<Vec<String>>::new());
    world.check(&SHIP, &at, "taken over").await;
}

/// A sync that changed nothing a function reads leaves the store alone,
/// its last commit and all: a column none declares is not read.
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
        .go(&[
            "INSERT INTO logs VALUES ('l1')",
            "UPDATE chats SET seen = 'today'",
        ])
        .await;
    assert_eq!((ran.moved, ran.raw_changes, ran.units()), (false, 0, 0));
    assert_eq!(ran.everything_because, None);
    assert_eq!(head().await, before);
}

const START: &[&str] = &[
    "INSERT INTO users VALUES ('u1', '{\"name\":\"Picard\"}'), ('u2', '{\"name\":\"Riker\"}')",
    "INSERT INTO chats VALUES ('c1', 'Bridge', 'channel', ''), ('c2', 'Riker', 'dm', '')",
    "INSERT INTO messages VALUES \
     ('m1', 'c1', 'u1', '{\"tags\":[\"warp\"]}'), \
     ('m2', 'c1', 'u2', '{\"reply_to\":\"m1\"}'), \
     ('m3', 'c2', 'u1', '{\"tags\":[\"warp\",\"tea\"]}')",
];

/// One-statement changes that between them reach every kind of read, and
/// each other: applied in any order they delete what was made, make what
/// was missing, and put values back.
const CHANGES: &[&str] = &[
    "UPDATE users SET payload = '{\"name\":\"Captain Picard\"}' WHERE id = 'u1'",
    "UPDATE users SET payload = '{\"name\":\"Riker\"}' WHERE id = 'u1'",
    "DELETE FROM users WHERE id = 'u1'",
    "INSERT OR REPLACE INTO users VALUES ('u3', '{\"name\":\"Data\"}')",
    "INSERT OR REPLACE INTO messages VALUES ('m4', 'c1', 'u3', '{\"reply_to\":\"m9\",\"tags\":[\"tea\"]}')",
    "INSERT OR REPLACE INTO messages VALUES ('m9', 'c3', 'u2', '{}')",
    "DELETE FROM messages WHERE id = 'm1'",
    "UPDATE messages SET chat_id = 'c2' WHERE id = 'm1'",
    "UPDATE messages SET payload = '{\"tags\":[\"tea\"],\"pin\":\"p\"}' WHERE id = 'm1'",
    "UPDATE messages SET payload = '{\"as\":\"m1\",\"pin\":\"p\"}' WHERE id = 'm3'",
    "UPDATE messages SET payload = '{\"does\":\"fail\"}' WHERE id = 'm3'",
    "DELETE FROM messages WHERE chat_id = 'c2'",
    "UPDATE chats SET name = 'Main Bridge' WHERE id = 'c1'",
    "DELETE FROM chats WHERE id = 'c1'",
    "INSERT OR REPLACE INTO chats VALUES ('c3', 'Ten Forward', 'dm', '')",
    "DELETE FROM messages",
];

/// Every pair of changes, with a run stopped partway between them. Each
/// first change has a store of its own, so they run side by side.
#[tokio::test(flavor = "multi_thread")]
async fn every_pair_of_changes_ends_where_a_run_from_nothing_does() {
    let mut set = tokio::task::JoinSet::new();
    for (i, first) in CHANGES.iter().enumerate() {
        set.spawn(async move {
            let world = World::new().await;
            world.go(START).await;
            for (j, second) in CHANGES.iter().enumerate() {
                let one = world.commit(&[first]).await;
                let two = world.commit(&[second]).await;
                let stop = Limits {
                    units: 1,
                    stop_after: Some((i + j) % 5),
                    ..Limits::default()
                };
                world.to(&SHIP, &one, stop).await;
                world.to(&SHIP, &two, small()).await;
                let context = format!("{first:?} then {second:?}, stopped");
                world.check(&SHIP, &two, &context).await;
                // Back to where every pair starts: the changes in reverse.
                let mut back = vec![
                    "DELETE FROM users",
                    "DELETE FROM chats",
                    "DELETE FROM messages",
                ];
                back.extend(START);
                world.go(&back).await;
            }
            let start = world.commit(&[]).await;
            world.check(&SHIP, &start, "back at the start").await;
        });
    }
    while let Some(done) = set.join_next().await {
        done.unwrap();
    }
}

/// xorshift, so a seed names one history.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// `wild` makes ids claimed twice and given up, and rows that cannot be
/// read, built or drawn.
fn random_change(rng: &mut Rng, wild: bool) -> String {
    let (m, c, u) = (rng.below(10), rng.below(4), rng.below(4));
    match rng.below(10) {
        0 => format!("DELETE FROM messages WHERE id = 'm{m}'"),
        1 => format!("DELETE FROM chats WHERE id = 'c{c}'"),
        2 => format!("DELETE FROM users WHERE id = 'u{u}'"),
        3 => user(&format!("u{u}"), &format!("Ensign {}", rng.below(3))),
        4 => format!(
            "INSERT OR REPLACE INTO chats VALUES ('c{c}', 'Deck {}', '{}', '')",
            rng.below(3),
            ["dm", "channel"][rng.below(2)]
        ),
        5 => format!("UPDATE messages SET chat_id = 'c{c}' WHERE id = 'm{m}'"),
        6 if wild => format!("INSERT OR REPLACE INTO users VALUES ('u{u}', '{{')"),
        _ => {
            let payload = match rng.below(60) {
                0 => "{\"does\":\"fail\"}".to_string(),
                1..=20 => format!("{{\"reply_to\":\"m{}\"}}", rng.below(10)),
                21..=40 if wild => format!("{{\"as\":\"m{}\"}}", rng.below(10)),
                41..=43 if wild => "{\"does\":\"undrawable\"}".to_string(),
                44 if wild => "{".to_string(),
                _ => format!("{{\"tags\":[\"t{}\"]}}", rng.below(3)),
            };
            let (m, c, u) = (format!("m{m}"), format!("c{c}"), format!("u{u}"));
            sent(&m, &c, &u, &payload)
        }
    }
}

/// Long random histories. A run covers any number of commits, forward or
/// back, may stop partway, and the raw rows may move on before the next.
async fn histories(seeds: std::ops::RangeInclusive<u64>) {
    let mut set = tokio::task::JoinSet::new();
    for seed in seeds {
        set.spawn(async move {
            let mut rng = Rng(seed * 0x9E37_79B9);
            let world = World::new().await;
            let mut commits = vec![world.commit(START).await];
            let (mut checks, mut exact) = (0, 0);
            for step in 0..40 {
                for _ in 0..=rng.below(3) {
                    let changes: Vec<String> = (0..=rng.below(4))
                        .map(|_| random_change(&mut rng, seed % 2 == 0))
                        .collect();
                    let changes: Vec<&str> = changes.iter().map(String::as_str).collect();
                    commits.push(world.commit(&changes).await);
                }
                let to = match rng.below(4) {
                    0 => commits[rng.below(commits.len())].clone(),
                    _ => commits[commits.len() - 1].clone(),
                };
                let stops = rng.below(3) == 0;
                let limits = Limits {
                    units: 1 + rng.below(6),
                    stop_after: stops.then(|| rng.below(8)),
                    ..Limits::default()
                };
                if world.to(&SHIP, &to, limits).await.finished {
                    let context = format!("seed {seed}, step {step}");
                    checks += 1;
                    exact += usize::from(world.check(&SHIP, &to, &context).await);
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

#[tokio::test(flavor = "multi_thread")]
async fn histories_one_to_six_end_where_a_run_from_nothing_does() {
    histories(1..=6).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn histories_seven_to_twelve_end_where_a_run_from_nothing_does() {
    histories(7..=12).await;
}

/// The hole a cursor written at the end leaves: a run builds from a new
/// value and dies, the value goes back, and a diff from the old cursor
/// sees nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_value_put_back_after_a_stopped_run_is_not_missed() {
    let world = World::new().await;
    world.go(START).await;
    let renamed = world.commit(&[&user("u1", "Locutus")]).await;
    let stop = Limits {
        units: 1,
        stop_after: Some(1),
        ..Limits::default()
    };
    assert!(!world.to(&SHIP, &renamed, stop).await.finished);
    let back = world.commit(&[&user("u1", "Picard")]).await;
    world.to(&SHIP, &back, small()).await;
    world.check(&SHIP, &back, "put back").await;
}

/// A later build files direct messages under a node of their own: the
/// bumped version builds every chat again, no raw row having changed.
/// Going back to the older build takes the node away.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_bump_can_file_what_is_there_under_a_new_node() {
    let world = World::new().await;
    let start = world.commit(START).await;
    world.to(&SHIP, &start, small()).await;
    assert!(!world.nodes().await.contains(&"dms".to_string()));

    const NEW: Enterprise = Enterprise {
        functions: &[
            MESSAGE,
            CHAT,
            Function::new("dms", Units::One("dms")),
            TAG,
            NAME,
        ],
        version: 2,
    };
    let bumped = world.to(&NEW, &start, small()).await;
    let why = bumped.everything_because.as_deref();
    assert_eq!(why, Some("the source's functions changed"));
    let all = [
        ("message", 3),
        ("chat", 2),
        ("dms", 1),
        ("tag", 2),
        ("name", 4),
    ];
    assert_eq!(bumped.built, all);
    let parents = "SELECT uuid, parent_uuid FROM datalib_nodes \
                    WHERE uuid LIKE 'talk:%' OR uuid = 'dms' ORDER BY uuid";
    assert_eq!(
        world.rows(parents).await,
        [["dms", "null"], ["talk:c1", "null"], ["talk:c2", "dms"]]
    );

    world.to(&SHIP, &start, small()).await;
    assert!(!world.nodes().await.contains(&"dms".to_string()));
    world.check(&SHIP, &start, "the older build").await;
}

/// Which rows name the units can move with no version bumped, and what the
/// old ones named must still go.
#[tokio::test(flavor = "multi_thread")]
async fn units_named_by_other_rows_are_all_built_again() {
    let world = World::new().await;
    let start = world.commit(START).await;
    const BY_MESSAGE: Enterprise = Enterprise {
        functions: &[Function::new("listed", Units::Rows(&MESSAGES))],
        version: 1,
    };
    world.to(&BY_MESSAGE, &start, small()).await;
    const BY_CHAT: Enterprise = Enterprise {
        functions: &[Function::new("listed", Units::Values(&MESSAGES, "chat_id"))],
        version: 1,
    };
    // Stopped halfway, it is all still owed.
    let stop = Limits {
        units: 1,
        stop_after: Some(1),
        ..Limits::default()
    };
    assert!(!world.to(&BY_CHAT, &start, stop).await.finished);
    world.to(&BY_CHAT, &start, small()).await;
    assert_eq!(world.nodes().await, ["listed:c1", "listed:c2"]);
}

/// The commit a store has followed is one of the file `raw_store` names,
/// so another file is read whole, whatever commits it has.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_made_from_another_file_is_built_again() {
    let mut world = World::new().await;
    let start = world.commit(START).await;
    assert_eq!(world.to(&SHIP, &start, small()).await.units(), 12);
    assert_eq!(world.to(&SHIP, &start, small()).await.units(), 0);
    world.writer.close().await;
    let other = world.dir.path().join("other/entities.doltlite_db");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::copy(&world.raw, &other).unwrap();
    world.raw = other;
    assert_eq!(world.to(&SHIP, &start, small()).await.units(), 12);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_setting_builds_everything_again() {
    let world = World::new().await;
    let start = world.commit(START).await;
    for (params, units) in [("", 12), ("", 0), ("in UTC", 12), ("in UTC", 0)] {
        let tree = world.tree();
        let ran = world.run_into(&tree, &SHIP, params, &start, small());
        assert_eq!(ran.await.unwrap().units(), units, "{params:?}");
    }
}

/// Another build's columns: a diff across them is not to be relied on.
#[tokio::test(flavor = "multi_thread")]
async fn a_reshaped_table_is_read_again_whole() {
    let world = World::new().await;
    world.go(START).await;
    let wider = world
        .commit(&[
            "ALTER TABLE chats ADD COLUMN topic TEXT",
            "DELETE FROM chats WHERE id = 'c1'",
        ])
        .await;
    assert_eq!(world.to(&SHIP, &wider, small()).await.units(), 12);
    world.check(&SHIP, &wider, "reshaped").await;
}

/// A migration may leave a table's columns in another order, and of other
/// types, than a new store's. A row that changed with them is still seen.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_declared_in_other_words_is_the_same_table() {
    let world = World::new().await;
    world.go(START).await;
    let reworded = world
        .commit(&[
            "CREATE TABLE anew (kind BLOB, seen TEXT, name TEXT, id TEXT PRIMARY KEY)",
            "INSERT INTO anew (id, name, kind, seen) SELECT id, name, kind, seen FROM chats",
            "DROP TABLE chats",
            "ALTER TABLE anew RENAME TO chats",
            "UPDATE chats SET name = 'Ready room' WHERE id = 'c1'",
        ])
        .await;
    let ran = world.to(&SHIP, &reworded, small()).await;
    let built = [
        ("message", 0),
        ("chat", 1),
        ("tag", 0),
        ("name", 1),
        ("answered", 0),
    ];
    assert_eq!(ran.built, built);
    world.check(&SHIP, &reworded, "reworded").await;
}

static BADGES: Table = Table {
    name: "badges",
    key: "id",
    columns: &[text("says")],
};

/// Everyone's badge, in a table only some stores have.
struct Badges {
    optional: bool,
}

#[async_trait]
impl Source for Badges {
    fn id(&self) -> &str {
        "enterprise"
    }
    fn version(&self) -> u32 {
        1
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&USERS, &BADGES]
    }
    fn optional(&self) -> Vec<&'static Table> {
        Vec::from_iter(self.optional.then_some(&BADGES))
    }
    fn functions(&self) -> &'static [Function] {
        const WORN: Function = Function::new("worn", Units::Rows(&USERS));
        const BADGE: Function = Function::new("badge", Units::Rows(&BADGES));
        &[WORN, BADGE]
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        let badge = read.get(&BADGES, unit).await?;
        let says = badge.and_then(|b| b.get("says").map(str::to_string));
        let says = says.unwrap_or_else(|| "none".to_string());
        Ok(Output::nodes([place(&format!("{name}:{unit}"), &says)]))
    }
}

/// A table some stores lack holds nothing there, and is read once it is
/// there; one the source does not say may be missing stops the run.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_some_stores_lack_holds_nothing() {
    let world = World::new().await;
    let without = world.commit(&[&user("u1", "Picard")]).await;
    let source = Badges { optional: true };
    let named = "SELECT uuid, name FROM datalib_nodes ORDER BY uuid";
    world.to(&source, &without, small()).await;
    assert_eq!(world.rows(named).await, [["worn:u1", "none"]]);

    let with = world
        .commit(&[
            "CREATE TABLE badges (id TEXT PRIMARY KEY, says TEXT)",
            "INSERT INTO badges VALUES ('u1', 'captain')",
        ])
        .await;
    world.to(&source, &with, small()).await;
    let held = [["badge:u1", "captain"], ["worn:u1", "captain"]];
    assert_eq!(world.rows(named).await, held);
    let context = "a table came to be";
    world.is_the_one_from_nothing(&source, &with, context).await;

    let gone = world.commit(&["DROP TABLE badges"]).await;
    world.to(&source, &gone, small()).await;
    assert_eq!(world.rows(named).await, [["worn:u1", "none"]]);

    let strict = Badges { optional: false };
    let tree = world.tree();
    let ran = world.run_into(&tree, &strict, "", &gone, small());
    let said = format!("{:#}", ran.await.unwrap_err());
    assert!(said.contains("the raw store has no table badges"), "{said}");
}

/// Who is in each crew: keyed by both, and read by either.
static CREW: Table = Table {
    name: "crew",
    key: "ship",
    columns: &[text("officer"), blob("patch"), text("rank").optional()],
};

/// Each ship with its crew, and each officer with their ships.
struct Crews;

#[async_trait]
impl Source for Crews {
    fn id(&self) -> &str {
        "enterprise"
    }
    fn version(&self) -> u32 {
        1
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&CREW]
    }
    fn functions(&self) -> &'static [Function] {
        const SHIP: Function = Function::new("ship", Units::Rows(&CREW));
        const OFFICER: Function = Function::new("officer", Units::Values(&CREW, "officer"));
        const RANK: Function = Function::new("rank", Units::Values(&CREW, "rank"));
        &[SHIP, OFFICER, RANK]
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> Result<Output> {
        let by = match name {
            "ship" => CREW.key,
            "officer" => "officer",
            _ => "rank",
        };
        let rows = read.list(&CREW, by, unit).await?;
        let said = rows.iter().map(|r| {
            let patch = r.bytes("patch").map(|b| String::from_utf8(b).unwrap());
            let rank = r.get("rank").unwrap_or("-");
            let officer = r.get("officer").unwrap();
            format!("{} {officer} {rank} {patch:?}", r.key())
        });
        let said = said.collect::<Vec<_>>().join(", ");
        Ok(Output::nodes([place(&format!("{name}:{unit}"), &said)]))
    }
}

/// A join table is read by either side, a blob as its bytes, and a column
/// only a later version of an app has is null until it is there.
#[tokio::test(flavor = "multi_thread")]
async fn rows_that_share_a_key_and_a_column_some_stores_lack_are_read() {
    let world = World::new().await;
    let named = "SELECT uuid, name FROM datalib_nodes ORDER BY uuid";
    let before = world
        .commit(&[
            "CREATE TABLE crew (ship TEXT, officer TEXT, patch BLOB, PRIMARY KEY (ship, officer))",
            "CREATE INDEX crew_by_officer ON crew (officer)",
            "INSERT INTO crew VALUES ('d', 'riker', x'4e4343'), ('d', 'data', NULL), \
             ('titan', 'riker', x'')",
        ])
        .await;
    world.to(&Crews, &before, small()).await;
    let held = [
        ["officer:data", "d data - None"],
        [
            "officer:riker",
            "d riker - Some(\"NCC\"), titan riker - Some(\"\")",
        ],
        ["ship:d", "d data - None, d riker - Some(\"NCC\")"],
        ["ship:titan", "titan riker - Some(\"\")"],
    ];
    assert_eq!(world.rows(named).await, held);

    let patched = world
        .commit(&["UPDATE crew SET patch = x'31' WHERE ship = 'd' AND officer = 'data'"])
        .await;
    let report = world.to(&Crews, &patched, small()).await;
    assert_eq!(report.built, [("ship", 1), ("officer", 1), ("rank", 0)]);
    world
        .is_the_one_from_nothing(&Crews, &patched, "a blob moved")
        .await;

    let after = world
        .commit(&[
            "ALTER TABLE crew ADD COLUMN rank TEXT",
            "CREATE INDEX crew_by_rank ON crew (rank)",
            "UPDATE crew SET rank = 'captain' WHERE ship = 'titan'",
        ])
        .await;
    world.to(&Crews, &after, small()).await;
    let captain = world.rows("SELECT name FROM datalib_nodes WHERE uuid = 'rank:captain'");
    assert_eq!(captain.await, [["titan riker captain Some(\"\")"]]);
    world
        .is_the_one_from_nothing(&Crews, &after, "a column came to be")
        .await;
}

/// A log kept in the order it was written, whatever its entries' ids.
static LOG: Table = Table {
    name: "log",
    key: "id",
    columns: &[text("says")],
};

struct Log;

#[async_trait]
impl Source for Log {
    fn id(&self) -> &str {
        "enterprise"
    }
    fn version(&self) -> u32 {
        1
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&LOG]
    }
    fn functions(&self) -> &'static [Function] {
        const ENTRY: Function = Function::new("entry", Units::Rows(&LOG));
        &[ENTRY]
    }
    async fn build(&self, _: &str, unit: &str, read: &Reader) -> Result<Output> {
        let entry = read.get(&LOG, unit).await?;
        Ok(Output::nodes(
            entry.map(|e| place(e.key(), e.get("says").unwrap_or("Entry"))),
        ))
    }
}

/// Rows are built in the order they are stored, so that a batch reads
/// neighbours and not a page of the store for each: a log of 500,000 lines
/// took twice as long by id.
#[tokio::test(flavor = "multi_thread")]
async fn rows_are_built_in_the_order_they_are_stored() {
    let world = World::new().await;
    let at = world
        .commit(&[
            "CREATE TABLE log (id TEXT NOT NULL UNIQUE, day INTEGER, says TEXT, PRIMARY KEY (day, id))",
            "INSERT INTO log (id, day) VALUES ('a', 4), ('b', 2), ('c', 3), ('d', 1)",
        ])
        .await;
    let two = Limits {
        units: 1,
        stop_after: Some(2),
        ..Limits::default()
    };
    world.to(&Log, &at, two).await;
    assert_eq!(world.nodes().await, ["b", "d"]);
    world.to(&Log, &at, small()).await;
    assert_eq!(world.nodes().await, ["a", "b", "c", "d"]);
}

/// A batch reads the run of rows it is, and looks for those of its units
/// that the run does not reach, where others lie between them.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_need_not_be_neighbours() {
    let world = World::new().await;
    let at = world
        .commit(&[
            "CREATE TABLE log (id TEXT NOT NULL UNIQUE, day INTEGER, says TEXT, PRIMARY KEY (day, id))",
            "WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i + 1 FROM n WHERE i < 59) \
             INSERT INTO log SELECT 'e' || i, i % 7, 'Aye' FROM n",
        ])
        .await;
    let all = world.to(&Log, &at, small()).await;
    assert_eq!((all.units(), world.nodes().await.len()), (50, 50));
    let at = world
        .commit(&[
            "UPDATE log SET says = 'Belay that' WHERE id IN ('e10', 'e31', 'e52', 'e59')",
            "DELETE FROM log WHERE id IN ('e11', 'e45')",
        ])
        .await;
    let some = world.to(&Log, &at, Limits::default()).await;
    assert_eq!((some.units(), world.nodes().await.len()), (6, 48));
    let said = "SELECT count(*) FROM datalib_nodes WHERE name = 'Belay that'";
    assert_eq!(world.rows(said).await, [["4"]]);
}

/// A node may pass from one unit to another in one change, whichever is
/// built first.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_can_change_hands() {
    let world = World::new().await;
    let pin = |m: &str| sent(m, "c1", "u1", "{\"pin\":\"p\"}");
    let plain = |m: &str| sent(m, "c1", "u1", "{}");
    let one_by_one = Limits {
        units: 1,
        ..Limits::default()
    };
    world.go(START).await;
    for (has, had) in [("m1", "m3"), ("m3", "m1"), ("m1", "m3")] {
        let at = world.commit(&[&pin(has), &plain(had)]).await;
        world.to(&SHIP, &at, one_by_one).await;
        world.check(&SHIP, &at, "handed on").await;
    }
}

/// Units built together ask together: a thousand messages take a handful
/// of statements, and a new one in a long chat reads none of the others.
#[tokio::test(flavor = "multi_thread")]
async fn units_are_read_in_bulk_and_a_long_chat_is_not_read_again() {
    let world = World::new().await;
    world.commit(START).await;
    let full = world
        .commit(&[
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 1999) \
             INSERT INTO messages SELECT 'm' || i, 'c1', 'u1', '{}' FROM n",
        ])
        .await;
    let cold = world.to(&SHIP, &full, Limits::default()).await;
    assert!(cold.units() > 1000 && cold.statements < 40, "{cold:?}");
    let warm = world.go(&[&sent("m5", "c1", "u1", "{}")]).await;
    assert_eq!(
        warm.built,
        [
            ("message", 1),
            ("chat", 1),
            ("tag", 0),
            ("name", 0),
            ("answered", 0)
        ]
    );
    assert!(warm.bytes_read < 200, "{warm:?}");
}

/// What a function may not do is refused by name, not answered wrongly.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_function_may_not_do_is_refused() {
    const ONE: Units = Units::One("it");
    const REFUSED: &[(&[Function], &str, bool)] = &[
        (
            &[Function::new("unindexed", ONE)],
            "messages has no index that starts with author",
            true,
        ),
        (
            &[Function::new("unlisted", ONE)],
            "logs is read, and the source does not list it",
            true,
        ),
        (
            &[Function::new("waits", ONE)],
            "wait on something that is not the reader",
            true,
        ),
        (
            &[TAG, MESSAGE],
            "takes its units from organize_tagged, which is not finished before it",
            true,
        ),
        (
            &[Function::new("undeclared column", ONE)],
            "users declares no column email",
            false,
        ),
        (
            &[Function::new("own table", ONE).writes(&TAGGED)],
            "organize_tagged is written by this function or a later one",
            false,
        ),
    ];
    for (functions, says, stops) in REFUSED {
        let world = World::new().await;
        let at = world.commit(START).await;
        let source = Enterprise {
            functions,
            version: 1,
        };
        let tree = world.tree();
        let ran = world.run_into(&tree, &source, "", &at, small());
        let said = match (ran.await, stops) {
            (Err(e), true) => format!("{e:#}"),
            (Ok(_), false) => world.problems().await[0][2].clone(),
            (ran, _) => panic!("{says}: {ran:?}"),
        };
        assert!(said.contains(says), "{said}");
    }
}

/// Whoever has the two stores and no code gets from a node to the raw row
/// it is of: `organize_functions` says where its unit is named, and the
/// cursor which file and commit to look in.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_says_where_each_node_came_from() {
    let w = World::new().await;
    w.go(START).await;
    let cursor = w
        .rows("SELECT raw_store, raw_commit FROM organize_raw_cursor")
        .await;
    let library = w.raw.ancestors().nth(3).unwrap();
    let file = library.join(&cursor[0][0]);
    assert_eq!(file, w.raw);

    let made = w
        .rows(
            "SELECT n.uuid, n.unit, f.table_name, f.column_name FROM organize_nodes n \
               JOIN organize_functions f USING (function)",
        )
        .await;
    let raw = doltlite_raw::open_reader(&file, Some(&cursor[0][1])).await;
    let raw = raw.unwrap().unwrap();
    let mut found: BTreeMap<String, bool> = BTreeMap::new();
    for made in &made {
        let [uuid, unit, table, column] = &made[..] else {
            unreachable!()
        };
        let on = "SELECT substr(sql, instr(sql, '(')) FROM sqlite_master WHERE type = 'index' AND name = ";
        let on = rows(raw.pool(), &format!("{on}'{column}'")).await;
        let column = on.first().map_or(column, |on| &on[0]);
        let sql = format!("SELECT 1 FROM {table} WHERE {column} = '{unit}'");
        let named = match table.starts_with("organize_") {
            true => w.rows(&sql).await,
            false => rows(raw.pool(), &sql).await,
        };
        *found.entry(uuid.clone()).or_default() |= !named.is_empty();
    }
    raw.close().await;
    let nodes = w.rows("SELECT uuid FROM datalib_nodes ORDER BY uuid").await;
    let nodes: Vec<String> = nodes.into_iter().flatten().collect();
    assert_eq!(found.keys().cloned().collect::<Vec<_>>(), nodes);
    assert!(found.values().all(|found| *found), "{found:?}");
}

/// Many units may each take a part of one row, as each changed occurrence
/// does of its series' iCalendar object: it is taken apart once for them
/// all, and again when it changes. What is wrong with it each of them has
/// found, so that it stands until the last of them is rid of it.
#[tokio::test(flavor = "multi_thread")]
async fn units_that_share_a_row_take_it_apart_once() {
    let w = World::new().await;
    let parts = Enterprise {
        functions: &[PART],
        version: 1,
    };
    let mut statements = vec!["INSERT INTO chats (id, name) VALUES ('c1', 'Bridge')".to_string()];
    statements.extend((0..20).map(|n| {
        format!("INSERT INTO messages (id, chat_id, payload) VALUES ('m{n:02}', 'c1', '{{}}')")
    }));
    let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
    for (made, name, change) in [
        (1, "Bridge", statements),
        (2, "Ops", vec!["UPDATE chats SET name = 'Ops'"]),
        (3, "Ops", vec!["UPDATE chats SET kind = 'torn'"]),
    ] {
        let at = w.commit(&change).await;
        let report = w.to(&parts, &at, Limits::default()).await;
        assert_eq!(report.units(), 20);
        assert_eq!(MADE.load(Ordering::Relaxed), made);
        let named = "SELECT name, COUNT(*) FROM datalib_nodes WHERE kind = 'Test' GROUP BY name";
        assert_eq!(w.rows(named).await, [[name, "20"]]);
    }
    let finders = "SELECT COUNT(DISTINCT unit) FROM organize_problems";
    assert_eq!(w.rows(finders).await, [["20"]]);
}
