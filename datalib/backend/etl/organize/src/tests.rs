//! The engine against a small made-up source: whatever the raw rows did
//! and wherever a run stopped, the store an incremental run leaves is the
//! one a run from nothing makes, reads and all.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{bail, Result};
use datalib_etl::doltlite_raw;
use datalib_sql::{test_sql_id, Sql};
use sqlx::{Row as _, SqlitePool};

use super::*;

static CHATS: Table = Table {
    name: "chats",
    key: "id",
    columns: &[text("name"), text("kind")],
};
static MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[text("chat_id"), text("author"), json("payload")],
};
static USERS: Table = Table {
    name: "users",
    key: "id",
    columns: &[text("name")],
};
/// A message under each tag its payload names, which no raw column does.
static TAGGED: Table = Table {
    name: "organize_tagged",
    key: "id",
    columns: &[text("tag").indexed(), text("message").indexed()],
};

const RAW_DDL: &[&str] = &[
    // `seen` is a column the source does not declare.
    "CREATE TABLE IF NOT EXISTS chats (id TEXT PRIMARY KEY, name TEXT, kind TEXT, seen TEXT)",
    "CREATE TABLE IF NOT EXISTS messages (\
     id TEXT PRIMARY KEY, chat_id TEXT NOT NULL, author TEXT, payload BLOB)",
    "CREATE INDEX IF NOT EXISTS messages_by_chat ON messages (chat_id, id)",
    "CREATE TABLE IF NOT EXISTS users (id TEXT PRIMARY KEY, name TEXT)",
];

fn node(uuid: String, kind: &'static str) -> Node {
    Node {
        upstream_id: uuid.clone(),
        uuid,
        kind: kind.to_string(),
        ..Node::default()
    }
}

struct Messages;

#[async_trait]
impl Organize for Messages {
    fn name(&self) -> &'static str {
        "messages"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&MESSAGES)]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&TAGGED]
    }
    async fn build(&self, unit: &str, read: &Reader) -> Result<Output> {
        let Some(row) = read.get(&MESSAGES, unit).await? else {
            return Ok(Output::default());
        };
        let said = row.json("payload")?.unwrap_or_default();
        let mut name = String::new();
        if let Some(author) = row.get("author") {
            let user = read.get(&USERS, author).await?;
            let shown = user.and_then(|u| u.get("name").map(str::to_string));
            name = shown.unwrap_or_else(|| format!("user {author}"));
        }
        if said["fails"] == true {
            bail!("a payload this build cannot read");
        }
        if let Some(to) = said["reply_to"].as_str() {
            let answered = read.get(&MESSAGES, to).await?;
            name += match answered {
                Some(_) => " replies",
                None => " replies to nothing held",
            };
        }
        let mut out = vec![Node {
            name: Some(name),
            parent_uuid: row.get("chat_id").map(|c| format!("chat:{c}")),
            ..node(format!("message:{unit}"), "Message")
        }
        .row()];
        for tag in said["tags"].as_array().into_iter().flatten() {
            let tag = tag.as_str().unwrap_or_default();
            out.push(
                TAGGED
                    .row(format!("{unit}|{tag}"))
                    .set("tag", tag.to_string())
                    .set("message", unit.to_string()),
            );
        }
        // A node a message can hand to another message.
        if let Some(pinned) = said["pin"].as_str() {
            out.push(node(format!("pin:{pinned}"), "Pin").row());
        }
        Ok(Output::rows(out))
    }
}

/// `dms`: as the second version of this function, which files direct
/// messages under a node of their own.
struct Chats {
    dms: bool,
}

#[async_trait]
impl Organize for Chats {
    fn name(&self) -> &'static str {
        "chats"
    }
    fn version(&self) -> u32 {
        1 + u32::from(self.dms)
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&MESSAGES, "chat_id")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> Result<Output> {
        // In this order, so that a chat whose messages are gone would read
        // another row before it could tell.
        let chat = read.get(&CHATS, unit).await?;
        let Some(ends) = read.ends(&MESSAGES, "chat_id", unit, "id").await? else {
            bail!("a chat no message names was built");
        };
        let field = |c: &str| chat.as_ref().and_then(|r| r.get(c)).map(str::to_string);
        let dm = field("kind").as_deref() == Some("dm");
        Ok(Output::rows(vec![Node {
            name: Some(field("name").unwrap_or_else(|| unit.to_string())),
            created_at: Some(format!("{}..{}", ends.first, ends.last)),
            parent_uuid: (dm && self.dms).then(|| "dms".to_string()),
            is_document: true,
            ..node(format!("chat:{unit}"), "Chat")
        }
        .row()]))
    }
}

struct Dms;

#[async_trait]
impl Organize for Dms {
    fn name(&self) -> &'static str {
        "dms"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("dms")]
    }
    async fn build(&self, _: &str, read: &Reader) -> Result<Output> {
        let chats = read.whole(&CHATS).await?;
        let any = chats.iter().any(|c| c.get("kind") == Some("dm"));
        Ok(Output::rows(any.then(|| node("dms".into(), "DMs").row())))
    }
}

struct Tags;

#[async_trait]
impl Organize for Tags {
    fn name(&self) -> &'static str {
        "tags"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&TAGGED, "tag")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> Result<Output> {
        let tagged = read.list(&TAGGED, "tag", unit).await?;
        if tagged.is_empty() {
            return Ok(Output::default());
        }
        let uuid = format!("tag:{unit}");
        let filed = tagged.iter().map(|t| {
            Filing {
                node_uuid: format!("message:{}", t.get("message").unwrap()),
                under_uuid: uuid.clone(),
            }
            .row()
        });
        let mut out: Vec<Row> = filed.collect();
        out.push(
            Node {
                name: Some(format!("{} messages", tagged.len())),
                ..node(uuid.clone(), "Tag")
            }
            .row(),
        );
        Ok(Output::rows(out))
    }
}

fn source() -> Source {
    Source {
        raw: vec![&CHATS, &MESSAGES, &USERS],
        functions: vec![
            Box::new(Messages),
            Box::new(Chats { dms: false }),
            Box::new(Tags),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of("enterprise")
    }
}

struct World {
    _dir: tempfile::TempDir,
    raw: PathBuf,
    writer: SqlitePool,
    organized: PathBuf,
    fresh: AtomicU32,
}

impl World {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("entities.doltlite_db");
        World {
            writer: doltlite_raw::open(&raw, RAW_DDL).await.unwrap(),
            organized: dir.path().join("organized.doltlite_db"),
            fresh: AtomicU32::new(0),
            _dir: dir,
            raw,
        }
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
        doltlite_raw::head_commit(&self.writer)
            .await
            .unwrap()
            .unwrap()
    }

    async fn organize(
        &self,
        source: &Source,
        store: &Path,
        commit: &str,
        limits: Limits,
    ) -> Result<Report> {
        let raw = doltlite_raw::open_reader(&self.raw, Some(commit))
            .await?
            .unwrap();
        let organized = Organized::open(store, source).await?;
        let report = run(source, &raw, &organized, limits).await;
        organized.close().await;
        raw.close().await;
        report
    }

    async fn go(&self, source: &Source, commit: &str) -> Report {
        self.organize(source, &self.organized, commit, small())
            .await
            .unwrap()
    }

    /// The incremental store is the one a run from nothing makes.
    /// Says whether it could compare every row, nothing having failed.
    async fn check(&self, source: &Source, commit: &str, context: &str) -> bool {
        let n = self.fresh.fetch_add(1, Ordering::Relaxed);
        let fresh = self._dir.path().join(format!("fresh{n}.doltlite_db"));
        self.organize(source, &fresh, commit, Limits::default())
            .await
            .unwrap();
        let (left, right) = (contents(&self.organized).await, contents(&fresh).await);
        // The rows a failed unit kept, and what later functions made of
        // them, are what a new store cannot have. That it failed is not.
        let same: &[&str] = match right["organize_failed"].is_empty() {
            true => TABLES,
            false => &["organize_failed", "organize_owed", "organize_problems"],
        };
        for table in same {
            assert_eq!(
                left[*table], right[*table],
                "{table}: {context}, at {commit}"
            );
        }
        std::fs::remove_file(&fresh).unwrap();
        let exact = same.len() == TABLES.len();
        if exact {
            let (nodes, filings) = self.expected(commit).await;
            let had = |table: &str, columns: &[usize]| -> Vec<Vec<String>> {
                let rows = left[table].iter();
                let mut rows: Vec<Vec<String>> = rows
                    .map(|r| columns.iter().map(|c| r[*c].clone()).collect())
                    .collect();
                rows.sort();
                rows
            };
            // uuid, name, parent; and node, place.
            assert_eq!(had("nodes", &[0, 4, 5]), nodes, "{context}, at {commit}");
            assert_eq!(had("filings", &[3, 4]), filings, "{context}, at {commit}");
        }
        exact
    }

    /// What `source` should make of the raw rows, worked out without the
    /// engine: a run from nothing uses it too, and one bug in it can leave
    /// both stores wrong in the same way.
    async fn expected(&self, commit: &str) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
        let raw = doltlite_raw::open_reader(&self.raw, Some(commit))
            .await
            .unwrap()
            .unwrap();
        let named = |sql: &'static str| {
            let sql = Sql::dynamic(test_sql_id!(), sql);
            let pool = raw.pool().clone();
            async move {
                let rows: Vec<(String, String)> = sql.query_as().fetch_all(&pool).await.unwrap();
                rows.into_iter().collect::<BTreeMap<_, _>>()
            }
        };
        let users = named("SELECT id, name FROM users").await;
        let chats = named("SELECT id, name FROM chats").await;
        let in_chat = named("SELECT id, chat_id FROM messages").await;
        let author = named("SELECT id, author FROM messages").await;
        let payload = named("SELECT id, json(payload) FROM messages").await;
        raw.close().await;

        let mut nodes = Vec::new();
        let mut filings = Vec::new();
        let mut tagged: BTreeMap<String, usize> = BTreeMap::new();
        for (id, chat) in &in_chat {
            let said: serde_json::Value = serde_json::from_str(&payload[id]).unwrap();
            let by = &author[id];
            let mut name = users.get(by).cloned().unwrap_or(format!("user {by}"));
            if let Some(to) = said["reply_to"].as_str() {
                name += match in_chat.contains_key(to) {
                    true => " replies",
                    false => " replies to nothing held",
                };
            }
            nodes.push(vec![format!("message:{id}"), name, format!("chat:{chat}")]);
            for tag in said["tags"].as_array().into_iter().flatten() {
                let tag = tag.as_str().unwrap();
                *tagged.entry(tag.to_string()).or_default() += 1;
                filings.push(vec![format!("message:{id}"), format!("tag:{tag}")]);
            }
            if let Some(pinned) = said["pin"].as_str() {
                nodes.push(vec![format!("pin:{pinned}"), "null".into(), "null".into()]);
            }
        }
        for chat in in_chat.values().collect::<std::collections::BTreeSet<_>>() {
            let name = chats.get(chat).unwrap_or(chat).clone();
            nodes.push(vec![format!("chat:{chat}"), name, "null".into()]);
        }
        for (tag, n) in tagged {
            nodes.push(vec![
                format!("tag:{tag}"),
                format!("{n} messages"),
                "null".into(),
            ]);
        }
        nodes.sort();
        filings.sort();
        (nodes, filings)
    }

    async fn nodes(&self) -> Vec<String> {
        contents(&self.organized).await["nodes"]
            .iter()
            .map(|r| r[0].clone())
            .collect()
    }
}

/// Batches small enough that a run takes several.
fn small() -> Limits {
    Limits {
        units: 3,
        commit_every: 4,
        ..Limits::default()
    }
}

type Contents = BTreeMap<String, Vec<Vec<String>>>;

const TABLES: &[&str] = &[
    "nodes",
    "filings",
    "organize_tagged",
    "organize_reads",
    "organize_failed",
    "organize_owed",
    "organize_problems",
];

/// Every row of every table that says what the source holds.
async fn contents(store: &Path) -> Contents {
    let reader = doltlite_raw::open_reader(store, None)
        .await
        .unwrap()
        .unwrap();
    let mut out = Contents::new();
    for table in TABLES {
        let rows = Sql::dynamic(test_sql_id!(), format!("SELECT * FROM {table}"))
            .query()
            .fetch_all(reader.pool())
            .await
            .unwrap();
        let mut rows: Vec<Vec<String>> = rows
            .iter()
            .map(|r| {
                (0..r.columns().len())
                    .map(|i| {
                        r.try_get::<Option<String>, _>(i)
                            .map(|v| v.unwrap_or_else(|| "null".into()))
                            .unwrap_or_else(|_| r.get::<i64, _>(i).to_string())
                    })
                    .collect()
            })
            .collect();
        rows.sort();
        out.insert(table.to_string(), rows);
    }
    reader.close().await;
    out
}

fn message(id: &str, chat: &str, author: &str, payload: &str) -> String {
    format!(
        "INSERT OR REPLACE INTO messages VALUES ('{id}', '{chat}', '{author}', jsonb('{payload}'))"
    )
}

const START: &[&str] = &[
    "INSERT INTO users VALUES ('u1', 'Picard'), ('u2', 'Riker')",
    "INSERT INTO chats VALUES ('c1', 'Bridge', 'channel', ''), ('c2', 'Riker', 'dm', '')",
    "INSERT INTO messages VALUES \
     ('m1', 'c1', 'u1', jsonb('{\"tags\":[\"warp\"]}')), \
     ('m2', 'c1', 'u2', jsonb('{\"reply_to\":\"m1\"}')), \
     ('m3', 'c2', 'u1', jsonb('{\"tags\":[\"warp\",\"tea\"]}'))",
];

/// One-statement changes that between them reach every kind of read, and
/// each other: applied in any order they delete what was made, make what
/// was missing, and put values back.
const CHANGES: &[&str] = &[
    "UPDATE users SET name = 'Captain Picard' WHERE id = 'u1'",
    "UPDATE users SET name = 'Picard' WHERE id = 'u1'",
    "DELETE FROM users WHERE id = 'u1'",
    "INSERT OR REPLACE INTO users VALUES ('u3', 'Data')",
    "INSERT OR REPLACE INTO messages VALUES ('m4', 'c1', 'u3', jsonb('{\"reply_to\":\"m9\",\"tags\":[\"tea\"]}'))",
    "INSERT OR REPLACE INTO messages VALUES ('m9', 'c3', 'u2', jsonb('{}'))",
    "DELETE FROM messages WHERE id = 'm1'",
    "UPDATE messages SET chat_id = 'c2' WHERE id = 'm1'",
    "UPDATE messages SET payload = jsonb('{\"tags\":[\"tea\"]}') WHERE id = 'm1'",
    "UPDATE messages SET payload = jsonb('{\"tags\":[\"warp\"]}') WHERE id = 'm1'",
    "UPDATE messages SET payload = jsonb('{\"fails\":true}') WHERE id = 'm3'",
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
            let (source, world) = (source(), World::new().await);
            let start = world.commit(START).await;
            world.go(&source, &start).await;
            for (j, second) in CHANGES.iter().enumerate() {
                let one = world.commit(&[first]).await;
                let two = world.commit(&[second]).await;
                let stop = Limits {
                    units: 1,
                    commit_every: 1,
                    stop_after: Some((i + j) % 5),
                    ..Limits::default()
                };
                world
                    .organize(&source, &world.organized, &one, stop)
                    .await
                    .unwrap();
                world.go(&source, &two).await;
                let context = format!("{first:?} then {second:?}, stopped");
                world.check(&source, &two, &context).await;
                // Back to where every pair starts: the changes in reverse.
                let mut back = vec![
                    "DELETE FROM users",
                    "DELETE FROM chats",
                    "DELETE FROM messages",
                ];
                back.extend(START);
                let again = world.commit(&back).await;
                world.go(&source, &again).await;
            }
            world.check(&source, &start, "back at the start").await;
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

fn random_change(rng: &mut Rng) -> String {
    let (m, c, u) = (rng.below(12), rng.below(4), rng.below(4));
    match rng.below(9) {
        0 => format!("DELETE FROM messages WHERE id = 'm{m}'"),
        1 => format!("DELETE FROM chats WHERE id = 'c{c}'"),
        2 => format!("DELETE FROM users WHERE id = 'u{u}'"),
        3 => format!(
            "INSERT OR REPLACE INTO users VALUES ('u{u}', 'Ensign {}')",
            rng.below(3)
        ),
        4 => format!(
            "INSERT OR REPLACE INTO chats VALUES ('c{c}', 'Deck {}', '{}', '')",
            rng.below(3),
            ["dm", "channel"][rng.below(2)]
        ),
        5 => format!("UPDATE messages SET chat_id = 'c{c}' WHERE id = 'm{m}'"),
        _ => {
            let payload = match rng.below(60) {
                0 => "{\"fails\":true}".to_string(),
                1..=20 => format!("{{\"reply_to\":\"m{}\"}}", rng.below(12)),
                _ => format!("{{\"tags\":[\"t{}\"]}}", rng.below(3)),
            };
            message(
                &format!("m{m}"),
                &format!("c{c}"),
                &format!("u{u}"),
                &payload,
            )
        }
    }
}

/// Long random histories. A run covers any number of commits, forward or
/// back, may stop partway, and the raw rows may move on before the next.
#[tokio::test(flavor = "multi_thread")]
async fn random_histories_end_where_a_run_from_nothing_does() {
    let mut set = tokio::task::JoinSet::new();
    for seed in 1..=12 {
        set.spawn(async move {
            let mut rng = Rng(seed * 0x9E37_79B9);
            let source = source();
            let world = World::new().await;
            let mut commits = vec![world.commit(START).await];
            let (mut checks, mut exact) = (0, 0);
            for step in 0..60 {
                for _ in 0..=rng.below(3) {
                    let changes: Vec<String> = (0..=rng.below(4))
                        .map(|_| random_change(&mut rng))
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
                    commit_every: 1 + rng.below(4),
                    stop_after: stops.then(|| rng.below(8)),
                    ..Limits::default()
                };
                let ran = world
                    .organize(&source, &world.organized, &to, limits)
                    .await
                    .unwrap();
                if ran.finished {
                    let context = format!("seed {seed}, step {step}");
                    checks += 1;
                    exact += usize::from(world.check(&source, &to, &context).await);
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

/// The hole a cursor written at the end leaves: a run builds from a new
/// value and dies, the value goes back, and a diff from the old cursor
/// sees nothing.
#[tokio::test]
async fn a_value_put_back_after_a_stopped_run_is_not_missed() {
    let (source, world) = (source(), World::new().await);
    let start = world.commit(START).await;
    world.go(&source, &start).await;
    let renamed = world
        .commit(&["UPDATE users SET name = 'Locutus' WHERE id = 'u1'"])
        .await;
    let stop = Limits {
        units: 1,
        commit_every: 1,
        stop_after: Some(1),
        ..Limits::default()
    };
    let stopped = world
        .organize(&source, &world.organized, &renamed, stop)
        .await
        .unwrap();
    assert!(!stopped.finished);
    let back = world
        .commit(&["UPDATE users SET name = 'Picard' WHERE id = 'u1'"])
        .await;
    world.go(&source, &back).await;
    world.check(&source, &back, "put back").await;
}

/// A later build files direct messages under a node of their own: the
/// bumped version builds every chat again, no raw row having changed.
/// Going back to the older build takes the node away.
#[tokio::test]
async fn a_version_bump_can_file_what_is_there_under_a_new_node() {
    let world = World::new().await;
    let start = world.commit(START).await;
    let old = source();
    world.go(&old, &start).await;
    assert!(!world.nodes().await.contains(&"dms".to_string()));

    let new = Source {
        functions: vec![
            Box::new(Messages),
            Box::new(Chats { dms: true }),
            Box::new(Dms),
            Box::new(Tags),
        ],
        ..source()
    };
    let bumped = world.go(&new, &start).await;
    assert_eq!(
        bumped.built,
        [("messages", 0), ("chats", 2), ("dms", 1), ("tags", 0)]
    );
    let held = contents(&world.organized).await;
    let parent = |uuid: &str| {
        let row = held["nodes"].iter().find(|r| r[0] == uuid).unwrap();
        row[5].clone()
    };
    assert_eq!(parent("chat:c2"), "dms");
    assert_eq!(parent("chat:c1"), "null");
    assert!(world.nodes().await.contains(&"dms".to_string()));

    world.go(&old, &start).await;
    assert!(!world.nodes().await.contains(&"dms".to_string()));
    world.check(&old, &start, "the older build").await;
}

struct Listed(Units);

#[async_trait]
impl Organize for Listed {
    fn name(&self) -> &'static str {
        "listed"
    }
    fn version(&self) -> u32 {
        1
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&TAGGED]
    }
    fn units(&self) -> Vec<Units> {
        vec![self.0]
    }
    async fn build(&self, unit: &str, _: &Reader) -> Result<Output> {
        Ok(Output::rows([
            node(format!("listed:{unit}"), "Listed").row()
        ]))
    }
}

/// Which rows name the units can move with no version bumped, and what the
/// old ones named must still go.
#[tokio::test]
async fn units_named_by_other_rows_are_all_built_again() {
    let world = World::new().await;
    let start = world.commit(START).await;
    let from = |units| Source {
        functions: vec![Box::new(Listed(units))],
        ..source()
    };
    world.go(&from(Units::Rows(&MESSAGES)), &start).await;
    let by_chat = from(Units::Values(&MESSAGES, "chat_id"));
    world.go(&by_chat, &start).await;
    assert_eq!(world.nodes().await, ["listed:c1", "listed:c2"]);
}

#[tokio::test]
async fn a_changed_setting_builds_everything_again() {
    let world = World::new().await;
    let start = world.commit(START).await;
    world.go(&source(), &start).await;
    let set = Source {
        params: "time_zone=UTC".into(),
        ..source()
    };
    assert_eq!(world.go(&set, &start).await.units(), 7);
    assert_eq!(world.go(&set, &start).await.units(), 0);
}

/// A column no function declares costs nothing when it moves.
#[tokio::test]
async fn an_undeclared_column_owes_nothing() {
    let (source, world) = (source(), World::new().await);
    let start = world.commit(START).await;
    world.go(&source, &start).await;
    let seen = world.commit(&["UPDATE chats SET seen = 'today'"]).await;
    let report = world.go(&source, &seen).await;
    assert_eq!((report.raw_changes, report.units()), (0, 0));
}

/// A table that gains a column is read again whole.
#[tokio::test]
async fn a_reshaped_table_owes_everyone_who_reads_it() {
    let (source, world) = (source(), World::new().await);
    let start = world.commit(START).await;
    world.go(&source, &start).await;
    let wider = world
        .commit(&[
            "ALTER TABLE chats ADD COLUMN topic TEXT",
            "DELETE FROM chats WHERE id = 'c1'",
        ])
        .await;
    let report = world.go(&source, &wider).await;
    assert_eq!(report.built, [("messages", 0), ("chats", 2), ("tags", 0)]);
    world.check(&source, &wider, "reshaped").await;
}

/// A unit that cannot be built keeps what it had and says why, and is
/// tried again when what it read changes, not before.
#[tokio::test]
async fn a_failed_unit_keeps_its_rows_until_it_builds() {
    let (source, world) = (source(), World::new().await);
    let start = world.commit(START).await;
    world.go(&source, &start).await;
    let broken = world
        .commit(&["UPDATE messages SET payload = jsonb('{\"fails\":true}') WHERE id = 'm1'"])
        .await;
    assert_eq!(world.go(&source, &broken).await.failed, 1);
    assert!(world.nodes().await.contains(&"message:m1".to_string()));
    let failed = contents(&world.organized).await["organize_failed"].clone();
    assert_eq!(
        failed,
        [["messages", "m1", "a payload this build cannot read"]]
    );
    let other = world
        .commit(&["UPDATE users SET name = 'Q' WHERE id = 'u2'"])
        .await;
    assert_eq!(world.go(&source, &other).await.failed, 0);
    let gone = world
        .commit(&["DELETE FROM messages WHERE id = 'm1'"])
        .await;
    world.go(&source, &gone).await;
    assert!(!world.nodes().await.contains(&"message:m1".to_string()));
    world.check(&source, &gone, "gone").await;
}

/// A node may pass from one unit to another in one change, whichever is
/// built first, and two units may not both write it.
#[tokio::test]
async fn a_node_has_one_owner_and_can_change_hands() {
    let (source, world) = (source(), World::new().await);
    let pin = |m: &str| message(m, "c1", "u1", "{\"pin\":\"p\"}");
    let plain = |m: &str| message(m, "c1", "u1", "{}");
    let one_by_one = Limits {
        units: 1,
        ..Limits::default()
    };
    let mut at = world.commit(START).await;
    world.go(&source, &at).await;
    for (has, had) in [("m1", "m3"), ("m3", "m1"), ("m1", "m3")] {
        at = world.commit(&[&pin(has), &plain(had)]).await;
        world
            .organize(&source, &world.organized, &at, one_by_one)
            .await
            .unwrap();
        world.check(&source, &at, "handed on").await;
    }
    let both = world.commit(&[&pin("m1"), &pin("m3")]).await;
    for limits in [one_by_one, Limits::default()] {
        let error = world
            .organize(&source, &world.organized, &both, limits)
            .await
            .unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("two units write pin:p") && error.contains("m1") && error.contains("m3"),
            "{error}"
        );
    }
}

/// Units built together ask together: a thousand messages take a handful
/// of statements, and a new one in a long chat reads none of the others.
#[tokio::test]
async fn units_are_read_in_bulk_and_a_long_chat_is_not_read_again() {
    let (source, world) = (source(), World::new().await);
    world.commit(START).await;
    let full = world
        .commit(&[
            "WITH RECURSIVE n(i) AS (SELECT 1000 UNION ALL SELECT i + 1 FROM n WHERE i < 1999) \
             INSERT INTO messages SELECT 'm' || i, 'c1', 'u1', jsonb('{}') FROM n",
        ])
        .await;
    let cold = world
        .organize(&source, &world.organized, &full, Limits::default())
        .await
        .unwrap();
    assert!(cold.units() > 1000 && cold.statements < 20, "{cold:?}");
    let one = world.commit(&[&message("m5", "c1", "u1", "{}")]).await;
    let warm = world.go(&source, &one).await;
    assert_eq!(warm.built, [("messages", 1), ("chats", 1), ("tags", 0)]);
    assert!(warm.bytes_read < 200, "{warm:?}");
}

struct Wrong(&'static str);

#[async_trait]
impl Organize for Wrong {
    fn name(&self) -> &'static str {
        "wrong"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::One("it")]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&TAGGED]
    }
    async fn build(&self, _: &str, read: &Reader) -> Result<Output> {
        match self.0 {
            "unindexed" => drop(read.list(&MESSAGES, "author", "u1").await?),
            "undeclared column" => drop(read.list(&USERS, "email", "x").await?),
            "own table" => drop(read.whole(&TAGGED).await?),
            "unlisted" => drop(read.whole(&CHATS).await?),
            "waits" => std::future::pending::<()>().await,
            other => unreachable!("{other}"),
        }
        Ok(Output::default())
    }
}

/// What a function may not do is refused by name, not answered wrongly.
#[tokio::test]
async fn what_a_function_may_not_do_is_refused() {
    let world = World::new().await;
    let at = world.commit(START).await;
    for (wrong, says, stops) in [
        (
            "unindexed",
            "messages has no index that starts with author",
            true,
        ),
        (
            "unlisted",
            "chats is read, and the source does not list it",
            true,
        ),
        ("waits", "wait on something that is not the reader", true),
        ("undeclared column", "users declares no column email", false),
        (
            "own table",
            "organize_tagged is written by this function or a later one",
            false,
        ),
    ] {
        let source = Source {
            raw: vec![&MESSAGES, &USERS],
            functions: vec![Box::new(Wrong(wrong))],
            shared: vec![&NODES, &FILINGS],
            ..Source::of("enterprise")
        };
        let store = world
            ._dir
            .path()
            .join(format!("{}.doltlite_db", wrong.replace(' ', "_")));
        let ran = world.organize(&source, &store, &at, small()).await;
        let said = if stops {
            format!("{:#}", ran.unwrap_err())
        } else {
            contents(&store).await["organize_failed"][0][2].clone()
        };
        assert!(said.contains(says), "{wrong}: {said}");
    }
}

/// A run with nothing new writes nothing, so it makes no commit.
#[tokio::test]
async fn a_run_with_nothing_new_writes_nothing() {
    let (source, world) = (source(), World::new().await);
    let at = world.commit(START).await;
    world.go(&source, &at).await;
    let head = |store: PathBuf| async move {
        let r = doltlite_raw::open_reader(&store, None)
            .await
            .unwrap()
            .unwrap();
        let commit = r.pin().commit().to_string();
        r.close().await;
        commit
    };
    let before = head(world.organized.clone()).await;
    let again = world.go(&source, &at).await;
    assert_eq!((again.units(), again.rows_written), (0, 0));
    assert_eq!(head(world.organized.clone()).await, before);
}
