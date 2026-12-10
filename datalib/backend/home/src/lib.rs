//! *Home*, a person's own part of the Library tree: folders they made and
//! links in them to anything with a `datalib:` name. One table, kept like
//! a directory: an entry is a folder or a link, in a folder or directly
//! under *Home*. The `unified_grid_and_search_index` applet is its one
//! writer. The design: `README.md` beside this file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_sql::sql;
use datalib_store_meta::{Migration, StoreKind};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;

pub const APP_DIR: &str = "datalib_home";
pub const STORE_FILE: &str = "home.doltlite_db";

pub fn store_path(data_root: &Path) -> PathBuf {
    datalib_runtime::layout::curated_dir(data_root)
        .join(APP_DIR)
        .join(STORE_FILE)
}

pub mod schema {
    use datalib_etl_macros::PortableTable;

    /// A folder (no `target`) or a link (a `target`), in the folder
    /// `parent_uuid` names, or directly under *Home* when it is null.
    /// A link's `name` is what its target was called when it was made,
    /// shown once the target is gone.
    #[derive(Debug, Clone, PartialEq, Eq, PortableTable)]
    #[portable_table(
        table = "entries",
        primary_key = "uuid",
        index = "entries_by_parent:parent_uuid"
    )]
    pub struct EntryRow {
        #[col(sql = "TEXT")]
        pub uuid: String,
        #[col(sql = "TEXT")]
        pub parent_uuid: Option<String>,
        #[col(sql = "TEXT")]
        pub name: String,
        #[col(sql = "TEXT")]
        pub target: Option<String>,
    }
}

pub use schema::EntryRow;

/// The table, then its index: what the store is opened with.
pub const DDL: &[&str] = &[schema::DDL[0].1, schema::INDEXES[0].1];

pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "every datalib:doc link names its node",
        apply: |conn| Box::pin(doc_links_become_nodes(conn)),
    },
    Migration {
        version: 2,
        name: "every group and step link names its node",
        apply: |conn| Box::pin(config_links_become_nodes(conn)),
    },
];

/// Rung 1: a document and each part of it are nodes, named
/// `datalib:node/<uuid>` like any other, so a link to a part of a
/// document now names the part.
async fn doc_links_become_nodes(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let links: Vec<(String, String)> = sql!(
        "home.migrate.list_doc_links",
        "SELECT uuid, target FROM entries WHERE target LIKE 'datalib:doc/%'"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read Home's links to documents")?;
    for (uuid, target) in links {
        let Some(node) = datalib_uri::retired_doc_as_node(&target) else {
            continue;
        };
        sql!(
            "home.migrate.set_link_target",
            "UPDATE entries SET target = ? WHERE uuid = ?"
        )
        .query()
        .bind(node.map_err(anyhow::Error::msg)?)
        .bind(&uuid)
        .execute(&mut *conn)
        .await
        .context("name a link's node")?;
    }
    Ok(())
}

/// Rung 2: a group and a step of the config are nodes, named
/// `datalib:node/<uuid>`; `datalib:group/` and `datalib:step/` are gone.
async fn config_links_become_nodes(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let links: Vec<(String, String)> = sql!(
        "home.migrate.list_config_links",
        "SELECT uuid, target FROM entries \
          WHERE target LIKE 'datalib:group/%' OR target LIKE 'datalib:step/%'"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read Home's links to groups and steps")?;
    for (uuid, target) in links {
        let Some(node) = datalib_uri::retired_config_as_node(&target) else {
            continue;
        };
        sql!(
            "home.migrate.set_config_link_target",
            "UPDATE entries SET target = ? WHERE uuid = ?"
        )
        .query()
        .bind(node.map_err(anyhow::Error::msg)?)
        .bind(&uuid)
        .execute(&mut *conn)
        .await
        .context("name a link's group or step node")?;
    }
    Ok(())
}

/// One entry as a folder lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub uuid: String,
    pub parent_uuid: Option<String>,
    pub name: String,
    /// What a link names; `None` for a folder.
    pub target: Option<String>,
    /// Whether a folder holds anything; false for a link.
    pub holds: bool,
}

impl Entry {
    pub fn is_folder(&self) -> bool {
        self.target.is_none()
    }
}

/// Why a change was refused: something the asker can fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

/// The store, opened as its one writer opens it.
pub struct Store {
    pool: SqlitePool,
}

/// The longest name a folder takes, in characters.
pub const MAX_NAME: usize = 200;

impl Store {
    pub async fn open(path: &Path) -> Result<Self> {
        let pool = doltlite_raw::open_curated(path, DDL, StoreKind::Home, LADDER).await?;
        Ok(Self { pool })
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    pub async fn entry(&self, uuid: &str) -> Result<Option<Entry>> {
        let row = sql!(
            "home.read_entry",
            "SELECT uuid, parent_uuid, name, target, \
                 EXISTS (SELECT 1 FROM entries c INDEXED BY entries_by_parent \
                         WHERE c.parent_uuid = e.uuid) AS holds \
             FROM entries e WHERE uuid = ?"
        )
        .query()
        .bind(uuid)
        .fetch_optional(&self.pool)
        .await
        .context("read an entry of Home")?;
        row.map(|r| entry_of(&r)).transpose()
    }

    /// What lies directly in `parent` (`None`: *Home* itself), folders
    /// first, then links, each by name as a person reads a list.
    pub async fn children(&self, parent: Option<&str>) -> Result<Vec<Entry>> {
        let rows = match parent {
            Some(parent) => {
                sql!(
                    "home.list_folder",
                    "SELECT uuid, parent_uuid, name, target, \
                     EXISTS (SELECT 1 FROM entries c INDEXED BY entries_by_parent \
                             WHERE c.parent_uuid = e.uuid) AS holds \
                 FROM entries e INDEXED BY entries_by_parent WHERE e.parent_uuid = ?"
                )
                .query()
                .bind(parent)
                .fetch_all(&self.pool)
                .await
            }
            None => {
                sql!(
                    "home.list_top",
                    "SELECT uuid, parent_uuid, name, target, \
                     EXISTS (SELECT 1 FROM entries c INDEXED BY entries_by_parent \
                             WHERE c.parent_uuid = e.uuid) AS holds \
                 FROM entries e INDEXED BY entries_by_parent WHERE e.parent_uuid IS NULL"
                )
                .query()
                .fetch_all(&self.pool)
                .await
            }
        }
        .context("list a folder of Home")?;
        let mut out = rows.iter().map(entry_of).collect::<Result<Vec<_>>>()?;
        out.sort_by(|a, b| {
            b.is_folder()
                .cmp(&a.is_folder())
                .then_with(|| by_name(&a.name, &b.name))
                .then_with(|| a.uuid.cmp(&b.uuid))
        });
        Ok(out)
    }

    /// Makes a folder called `name` in `parent`, and returns its uuid.
    pub async fn make_folder(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<Result<String, Refused>> {
        let name = match self.checked(parent, name).await? {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let uuid = uuid::Uuid::new_v4().to_string();
        self.insert(&uuid, parent, &name, None).await?;
        self.commit(&format!("make the folder {name:?}")).await?;
        Ok(Ok(uuid))
    }

    /// Puts a link to `target` in `parent`, named `name` until the target
    /// says what it is called, and returns its uuid.
    pub async fn make_link(
        &self,
        parent: Option<&str>,
        target: &str,
        name: &str,
    ) -> Result<Result<String, Refused>> {
        let Some(target) = datalib_uri::Name::parse(target) else {
            return Ok(Err(Refused(format!(
                "{target:?} is no name a link takes: a `datalib:` name, such as \
                 datalib:node/<uuid>, or a handle's link, such as \
                 mailto:<address>"
            ))));
        };
        let name = match self.checked(parent, name).await? {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let uuid = uuid::Uuid::new_v4().to_string();
        let target = target.write();
        self.insert(&uuid, parent, &name, Some(&target)).await?;
        self.commit(&format!("link {target} as {name:?}")).await?;
        Ok(Ok(uuid))
    }

    pub async fn rename(&self, uuid: &str, name: &str) -> Result<Result<(), Refused>> {
        let Some(entry) = self.entry(uuid).await? else {
            return Ok(Err(no_entry(uuid)));
        };
        let name = match checked_name(name) {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        sql!(
            "home.rename_entry",
            "UPDATE entries SET name = ? WHERE uuid = ?"
        )
        .query()
        .bind(&name)
        .bind(uuid)
        .execute(&self.pool)
        .await
        .context("rename an entry of Home")?;
        self.commit(&format!("rename {:?} to {name:?}", entry.name))
            .await?;
        Ok(Ok(()))
    }

    /// Moves an entry into `parent`. A folder cannot go into itself or a
    /// folder under it.
    pub async fn move_to(&self, uuid: &str, parent: Option<&str>) -> Result<Result<(), Refused>> {
        let Some(entry) = self.entry(uuid).await? else {
            return Ok(Err(no_entry(uuid)));
        };
        if let Err(why) = self.parent_ok(parent).await? {
            return Ok(Err(why));
        }
        if let Some(parent) = parent {
            if parent == uuid || self.folders_above(parent).await?.iter().any(|a| a == uuid) {
                return Ok(Err(Refused(format!(
                    "{:?} cannot go into itself or a folder in it",
                    entry.name
                ))));
            }
        }
        sql!(
            "home.move_entry",
            "UPDATE entries SET parent_uuid = ? WHERE uuid = ?"
        )
        .query()
        .bind(parent)
        .bind(uuid)
        .execute(&self.pool)
        .await
        .context("move an entry of Home")?;
        self.commit(&format!("move {:?}", entry.name)).await?;
        Ok(Ok(()))
    }

    /// Removes an entry and, for a folder, everything in it; never what a
    /// link names. Returns how many entries went.
    pub async fn remove(&self, uuid: &str) -> Result<Result<u64, Refused>> {
        let Some(entry) = self.entry(uuid).await? else {
            return Ok(Err(no_entry(uuid)));
        };
        let gone = sql!(
            "home.remove_entries",
            "WITH RECURSIVE under(uuid) AS ( \
                 SELECT ?1 \
                 UNION \
                 SELECT c.uuid FROM entries c INDEXED BY entries_by_parent \
                 JOIN under u ON c.parent_uuid = u.uuid) \
             DELETE FROM entries WHERE uuid IN (SELECT uuid FROM under)"
        )
        .query()
        .bind(uuid)
        .execute(&self.pool)
        .await
        .context("remove an entry of Home")?
        .rows_affected();
        self.commit(&format!("remove {:?}", entry.name)).await?;
        Ok(Ok(gone))
    }

    /// The folders above `uuid`, nearest first, up to *Home*. A folder
    /// above itself is an error, never a walk that does not end.
    pub async fn folders_above(&self, uuid: &str) -> Result<Vec<String>> {
        let mut above: Vec<String> = Vec::new();
        let mut up = self.entry(uuid).await?.and_then(|e| e.parent_uuid);
        while let Some(at) = up {
            if at == uuid || above.contains(&at) {
                anyhow::bail!("Home's folders loop: {at} is above itself");
            }
            up = self.entry(&at).await?.and_then(|e| e.parent_uuid);
            above.push(at);
        }
        Ok(above)
    }

    /// `name` trimmed, once `parent` is a folder (or *Home*) and the name
    /// will do.
    async fn checked(&self, parent: Option<&str>, name: &str) -> Result<Result<String, Refused>> {
        if let Err(why) = self.parent_ok(parent).await? {
            return Ok(Err(why));
        }
        Ok(checked_name(name))
    }

    async fn parent_ok(&self, parent: Option<&str>) -> Result<Result<(), Refused>> {
        let Some(parent) = parent else {
            return Ok(Ok(()));
        };
        Ok(match self.entry(parent).await? {
            None => Err(no_entry(parent)),
            Some(e) if !e.is_folder() => Err(Refused(format!(
                "{:?} is a link; only a folder holds entries",
                e.name
            ))),
            Some(_) => Ok(()),
        })
    }

    async fn insert(
        &self,
        uuid: &str,
        parent: Option<&str>,
        name: &str,
        target: Option<&str>,
    ) -> Result<()> {
        sql!(
            "home.insert_entry",
            "INSERT INTO entries (uuid, parent_uuid, name, target) VALUES (?, ?, ?, ?)"
        )
        .query()
        .bind(uuid)
        .bind(parent)
        .bind(name)
        .bind(target)
        .execute(&self.pool)
        .await
        .context("add an entry to Home")?;
        Ok(())
    }

    async fn commit(&self, msg: &str) -> Result<()> {
        doltlite_raw::commit_run(&self.pool, msg).await?;
        Ok(())
    }
}

fn no_entry(uuid: &str) -> Refused {
    Refused(format!("Home has no folder or link {uuid}"))
}

fn checked_name(name: &str) -> Result<String, Refused> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Refused("a name cannot be empty".into()));
    }
    if name.chars().count() > MAX_NAME {
        return Err(Refused(format!(
            "a name takes at most {MAX_NAME} characters"
        )));
    }
    Ok(name.to_string())
}

fn entry_of(r: &sqlx::sqlite::SqliteRow) -> Result<Entry> {
    Ok(Entry {
        uuid: r.try_get("uuid")?,
        parent_uuid: r.try_get("parent_uuid")?,
        name: r.try_get("name")?,
        target: r.try_get("target")?,
        holds: r.try_get("holds")?,
    })
}

/// Names as a person reads a list: letters alike whatever their case.
fn by_name(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: &str = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b10";

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// Folders before links, each by name; a folder says whether it holds
    /// anything; a folder never goes into itself or a folder under it;
    /// removing a folder removes what is in it and nothing else.
    #[test]
    fn home_is_kept_like_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        rt().block_on(async {
            let store = Store::open(&store_path(tmp.path())).await.unwrap();
            let work = store.make_folder(None, " Work ").await.unwrap().unwrap();
            let away = store.make_folder(None, "away team").await.unwrap().unwrap();
            let slack = store
                .make_link(None, &datalib_uri::library::group_name("slack"), "Slack")
                .await
                .unwrap()
                .unwrap();
            let names =
                |level: &[Entry]| -> Vec<String> { level.iter().map(|e| e.name.clone()).collect() };
            let top = store.children(None).await.unwrap();
            assert_eq!(names(&top), ["away team", "Work", "Slack"]);
            assert!(!top[0].holds);

            let bridge = store
                .make_link(Some(&work), &format!("datalib:node/{PLACE}"), "#bridge")
                .await
                .unwrap()
                .unwrap();
            let inner = store
                .make_folder(Some(&work), "Ops")
                .await
                .unwrap()
                .unwrap();
            assert!(store.entry(&work).await.unwrap().unwrap().holds);
            assert_eq!(
                names(&store.children(Some(&work)).await.unwrap()),
                ["Ops", "#bridge"]
            );

            assert!(store.make_folder(Some(&slack), "x").await.unwrap().is_err());
            assert!(store.make_folder(None, "  ").await.unwrap().is_err());
            assert!(store
                .make_link(None, "datalib:folder/x", "x")
                .await
                .unwrap()
                .is_err());
            assert!(store.move_to(&work, Some(&inner)).await.unwrap().is_err());
            assert!(store.move_to(&work, Some(&work)).await.unwrap().is_err());

            store.move_to(&work, Some(&away)).await.unwrap().unwrap();
            store.rename(&away, "Away team").await.unwrap().unwrap();
            assert_eq!(
                names(&store.children(None).await.unwrap()),
                ["Away team", "Slack"]
            );

            assert_eq!(store.remove(&away).await.unwrap(), Ok(4));
            assert_eq!(names(&store.children(None).await.unwrap()), ["Slack"]);
            assert_eq!(store.entry(&bridge).await.unwrap(), None);
            store.close().await;
        });
    }

    /// A store whose folders loop, each above the other, which nothing the
    /// store does can make but a bug or a hand edit can leave: moving a
    /// folder into the loop fails with an error naming it, and removing a
    /// folder in it removes the loop. Without the checks, each walks the
    /// loop forever.
    #[test]
    fn a_loop_of_folders_hangs_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        rt().block_on(async {
            let store = Store::open(&store_path(tmp.path())).await.unwrap();
            let a = store.make_folder(None, "A").await.unwrap().unwrap();
            let b = store.make_folder(Some(&a), "B").await.unwrap().unwrap();
            let c = store.make_folder(None, "C").await.unwrap().unwrap();
            assert_eq!(store.folders_above(&b).await.unwrap(), [a.as_str()]);
            datalib_sql::test_sql!("UPDATE entries SET parent_uuid = ? WHERE uuid = ?")
                .query()
                .bind(&b)
                .bind(&a)
                .execute(&store.pool)
                .await
                .unwrap();

            let deadline = std::time::Duration::from_secs(10);
            let moved = tokio::time::timeout(deadline, store.move_to(&c, Some(&a)))
                .await
                .expect("moving a folder into a loop of folders never finished");
            let why = moved
                .expect_err("a loop of folders is an error")
                .to_string();
            assert!(why.contains("loop"), "{why}");

            let removed = tokio::time::timeout(deadline, store.remove(&a))
                .await
                .expect("removing a folder in a loop of folders never finished");
            assert_eq!(removed.unwrap(), Ok(2));
            assert_eq!(names_of(&store.children(None).await.unwrap()), ["C"]);
            store.close().await;
        });
    }

    fn names_of(level: &[Entry]) -> Vec<String> {
        level.iter().map(|e| e.name.clone()).collect()
    }

    /// Rungs 1 and 2: a Home kept before documents, groups and steps were
    /// nodes opens with each link naming its node: a `datalib:doc` link a
    /// part's when it named one, a group's or a step's its own.
    #[test]
    fn links_kept_before_nodes_become_their_nodes() {
        use datalib_uri::library::{group_name, step_name};
        let node = |uuid: &str| datalib_uri::Name::node(uuid).write();
        const PART: &str = "0b9f5a52-3e0f-4c5e-9d3a-1f6c1f6a7b11";
        let tmp = tempfile::tempdir().unwrap();
        let path = store_path(tmp.path());
        rt().block_on(async {
            let pool = doltlite_raw::open_curated(&path, DDL, StoreKind::Home, &LADDER[..0])
                .await
                .unwrap();
            for (uuid, target) in [
                ("page", format!("datalib:doc/{PLACE}")),
                ("part", format!("datalib:doc/{PLACE}#{PART}")),
                ("group", "datalib:group/slack".to_string()),
                ("step", "datalib:step/slack/ingest".to_string()),
            ] {
                datalib_sql::test_sql!(
                    "INSERT INTO entries (uuid, parent_uuid, name, target) VALUES (?, NULL, ?, ?)"
                )
                .query()
                .bind(uuid)
                .bind(uuid)
                .bind(target)
                .execute(&pool)
                .await
                .unwrap();
            }
            doltlite_raw::commit_run(&pool, "home before rung 1")
                .await
                .unwrap();
            pool.close().await;

            let store = Store::open(&path).await.unwrap();
            let targets: Vec<(String, Option<String>)> = store
                .children(None)
                .await
                .unwrap()
                .into_iter()
                .map(|e| (e.uuid, e.target))
                .collect();
            store.close().await;
            assert_eq!(
                targets,
                [
                    ("group".to_string(), Some(group_name("slack"))),
                    ("page".to_string(), Some(node(PLACE))),
                    ("part".to_string(), Some(node(PART))),
                    ("step".to_string(), Some(step_name("slack/ingest"))),
                ]
            );
        });
    }
}
