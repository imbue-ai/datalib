//! *Home*, a person's own part of the Library tree: folders they made and
//! links in them to anything with a `datalib:` name. One table, kept like
//! a directory: an entry is a folder or a link, in a folder or directly
//! under *Home*. The `unified_grid_and_search_index` applet is its one
//! writer. The design: `README.md` beside this file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_sql::sql;
use datalib_store_meta::StoreKind;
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

/// What a link may name: a group, a step, or a name `datalib_uri` reads
/// (a document, a node, a photo). A link to a person's folder names it
/// as a node, `datalib:node/<uuid>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Group(String),
    Step(String),
    Name(datalib_uri::Name),
}

const GROUP: &str = "datalib:group/";
const STEP: &str = "datalib:step/";

impl Target {
    /// `None` for anything else: the id goes into a route.
    pub fn parse(s: &str) -> Option<Self> {
        if let Some(id) = s.strip_prefix(GROUP) {
            return is_config_id(id).then(|| Target::Group(id.to_string()));
        }
        if let Some(id) = s.strip_prefix(STEP) {
            return (is_config_id(id) && id.contains('/')).then(|| Target::Step(id.to_string()));
        }
        datalib_uri::Name::parse(s).map(Target::Name)
    }

    pub fn write(&self) -> String {
        match self {
            Target::Group(id) => format!("{GROUP}{id}"),
            Target::Step(id) => format!("{STEP}{id}"),
            Target::Name(name) => name.write(),
        }
    }
}

/// An id as the config loader takes one: path segments of the portable
/// filename characters, none of them `.` or `..`.
fn is_config_id(id: &str) -> bool {
    !id.is_empty()
        && id.split('/').all(|seg| {
            let mut chars = seg.chars();
            seg != "."
                && seg != ".."
                && chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        })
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
        let pool = doltlite_raw::open_curated(path, DDL, StoreKind::Home, &[]).await?;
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
        let Some(target) = Target::parse(target) else {
            return Ok(Err(Refused(format!(
                "{target:?} is no name a link takes: datalib:group/<id>, \
                 datalib:step/<id>, or a datalib:doc/, node/ or photo/ name"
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
        let mut up = parent.map(str::to_string);
        while let Some(at) = up {
            if at == uuid {
                return Ok(Err(Refused(format!(
                    "{:?} cannot go into itself or a folder in it",
                    entry.name
                ))));
            }
            up = self.entry(&at).await?.and_then(|e| e.parent_uuid);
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
                 UNION ALL \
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

    #[test]
    fn a_link_takes_a_group_a_step_or_a_name() {
        let node = format!("datalib:node/{PLACE}");
        for ok in [
            "datalib:group/slack",
            "datalib:step/slack/render_markdown",
            node.as_str(),
        ] {
            assert_eq!(Target::parse(ok).map(|t| t.write()).as_deref(), Some(ok));
        }
        for refused in [
            "datalib:group/",
            "datalib:group/../config.toml",
            "datalib:step/slack",
            "datalib:node/not-a-uuid",
            "datalib:folder/x",
            "https://example.com",
        ] {
            assert_eq!(Target::parse(refused), None, "{refused}");
        }
    }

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
                .make_link(None, "datalib:group/slack", "Slack")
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
}
