//! The bookmarks store an older build kept: folders a person made and
//! links in them, one table kept like a directory. Nothing writes it any
//! more. The Annotations app reads it once and keeps what it held as
//! labels and filings (`annotations/README.md` §"Bookmarks"); this crate
//! is that read, and the ladder that brings an old file to the shape read.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_sql::sql;
use datalib_store_meta::{Migration, StoreKind};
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
    /// `parent_uuid` names, or directly under *Bookmarks* when it is null.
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

/// One entry: a folder (no `target`) or a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub uuid: String,
    /// The folder it is in; `None` directly under *Bookmarks*.
    pub parent_uuid: Option<String>,
    pub name: String,
    /// What a link names; `None` for a folder.
    pub target: Option<String>,
}

/// Every entry of the store at `path`, by uuid. The open brings an older
/// file up the ladder first, so it is a writer's open; the caller is the
/// only program that opens this file.
pub async fn read_all(path: &Path) -> Result<Vec<Entry>> {
    let pool = doltlite_raw::open_curated(path, DDL, StoreKind::Home, LADDER).await?;
    let rows = sql!(
        "home.list_all",
        "SELECT uuid, parent_uuid, name, target FROM entries ORDER BY uuid"
    )
    .query()
    .fetch_all(&pool)
    .await
    .context("read the bookmarks store");
    pool.close().await;
    rows?
        .iter()
        .map(|r| {
            Ok(Entry {
                uuid: r.try_get("uuid")?,
                parent_uuid: r.try_get("parent_uuid")?,
                name: r.try_get("name")?,
                target: r.try_get("target")?,
            })
        })
        .collect()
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

            let targets: Vec<(String, Option<String>)> = read_all(&path)
                .await
                .unwrap()
                .into_iter()
                .map(|e| (e.uuid, e.target))
                .collect();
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
