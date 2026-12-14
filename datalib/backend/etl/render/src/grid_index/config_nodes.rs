//! The Library's areas that hold the config, the config's groups and
//! steps, and each source's data, as rows of the grid index, so that a walk
//! down the tree (`under:`) can start from any of them. Each sits where the
//! Library shows it: *Data* and *Manage* at the top, *Sources*,
//! *Comparisons* and *Indexes* under *Manage*, a group under its area, a
//! step under its group, a source's data under *Data* (a comparison's
//! under its group), and the source's top rows under its data
//! ([`super::nodes::under_its_source`]). All but a step are places. The index step writes them once a
//! pass, from what the runner hands it ([`ConfigEntries`]), in a seal of
//! their own.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_schema::data_nodes::{DataNodeRow, NOT_INSIDE_A_DOCUMENT};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::kinds::Kind;
use datalib_schema::providers::Provider;
use datalib_sql::{sql, Sql};
use datalib_step_protocol::ConfigEntries;
use datalib_uri::library::{group_uuid, source_data_uuid, step_uuid, Area};
use sqlx::{SqliteConnection, SqlitePool};

use super::WriteLock;
use crate::kinds::{AREA, COMPARISON, INDEX, SOURCE, SOURCE_DATA, STEP};

/// The type of a group that compares two of a source's commits.
const DIFF: &str = "diff";

/// What a group is, and so where the Library files it. `None` for a group
/// that runs no step and has no type: it only files applets.
fn kind_of(r#type: Option<&str>, runs_a_step: bool) -> Option<(Kind, Area)> {
    match r#type {
        Some(DIFF) => Some((COMPARISON, Area::Comparisons)),
        Some(_) => Some((SOURCE, Area::SourcesTable)),
        None if runs_a_step => Some((INDEX, Area::Indexes)),
        None => None,
    }
}

/// The areas, each with its name and the area it is in.
const AREAS: [(Area, &str, Option<Area>); 5] = [
    (Area::Data, "Data", None),
    (Area::Manage, "Manage", None),
    (Area::SourcesTable, "Sources", Some(Area::Manage)),
    (Area::Comparisons, "Comparisons", Some(Area::Manage)),
    (Area::Indexes, "Indexes", Some(Area::Manage)),
];

/// The rows `entries` makes: the areas, then each group's before its
/// steps'.
pub fn rows(entries: &ConfigEntries) -> Vec<DatalibNode> {
    let group_of = |step: &str| step.split_once('/').map(|(g, _)| g.to_string());
    let running: HashSet<String> = entries.steps.iter().filter_map(|s| group_of(s)).collect();
    let mut out: Vec<DatalibNode> = AREAS
        .iter()
        .map(|(area, name, under)| {
            let mut node = DataNodeRow::new(area.uuid(), "", AREA).named(Some(name.to_string()));
            node.parent_uuid = under.map(Area::uuid);
            node.place_uuid = under.map(Area::uuid);
            node.is_place = true;
            let row = super::nodes::node_row(&node, Provider::Datalib, name.to_string())
                .expect("an area makes a row");
            // An area is no source's.
            DatalibNode {
                source_id: None,
                ..row
            }
        })
        .collect();
    // Each group that has a row, by id, with what it is called.
    let mut filed: HashMap<&str, String> = HashMap::new();
    for g in &entries.groups {
        let Some((kind, area)) = kind_of(g.r#type.as_deref(), running.contains(&g.id)) else {
            continue;
        };
        let label = g
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&g.id)
            .to_string();
        let group = group_uuid(&g.id);
        out.push(row(&group, &g.id, kind, &label, &label, area.uuid(), true));
        filed.insert(&g.id, label.clone());
        if kind == INDEX {
            continue;
        }
        let data_parent = if kind == COMPARISON {
            group.clone()
        } else {
            Area::Data.uuid()
        };
        let data = source_data_uuid(&g.id);
        out.push(row(
            &data,
            &g.id,
            SOURCE_DATA,
            &label,
            &label,
            data_parent,
            true,
        ));
    }
    for step in &entries.steps {
        let Some(g) = group_of(step) else {
            continue;
        };
        let Some(label) = filed.get(g.as_str()) else {
            continue;
        };
        out.push(row(
            &step_uuid(step),
            &g,
            STEP,
            step,
            label,
            group_uuid(&g),
            false,
        ));
    }
    out
}

fn row(
    uuid: &str,
    source_id: &str,
    kind: Kind,
    name: &str,
    source_label: &str,
    parent: String,
    is_place: bool,
) -> DatalibNode {
    let mut node = DataNodeRow::new(uuid, source_id, kind).named(Some(name.to_string()));
    node.place_uuid = Some(parent.clone());
    node.parent_uuid = Some(parent);
    node.is_place = is_place;
    super::nodes::node_row(&node, Provider::Datalib, source_label.to_string())
        .expect("a config entry's node makes a row")
}

/// The config rows the index holds below the areas: what is directly
/// under an area (the groups, the data, the areas under *Manage*), and
/// what is under that (a group's steps, a comparison's data). Walking no
/// further keeps a source's own rows out of the read.
static HELD: std::sync::LazyLock<Sql> = std::sync::LazyLock::new(|| {
    Sql::dynamic(
        datalib_sql::sql_id!("etl.render.grid.list_config_rows"),
        // Constant text: the condition is the partial index's own.
        format!(
            "WITH top AS (SELECT uuid FROM datalib_nodes \
                 INDEXED BY nodes_outside_documents_by_parent \
                 WHERE parent_uuid IN (SELECT value FROM json_each(?1)) \
                   AND {NOT_INSIDE_A_DOCUMENT} AND provider = ?2) \
             SELECT uuid FROM top \
             UNION ALL \
             SELECT uuid FROM datalib_nodes INDEXED BY nodes_outside_documents_by_parent \
              WHERE parent_uuid IN (SELECT uuid FROM top) \
                AND {NOT_INSIDE_A_DOCUMENT} AND provider = ?2"
        ),
    )
});

async fn held(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    let tops: Vec<String> = AREAS.iter().map(|(a, _, _)| a.uuid()).collect();
    HELD.query_scalar()
        .bind(serde_json::to_string(&tops)?)
        .bind(Provider::Datalib.as_str())
        .fetch_all(&mut *conn)
        .await
        .context("list the config's rows the index holds")
}

/// Bring the index's config rows to `entries`: write those that changed,
/// delete those the config no longer has, and raise the generation when
/// either happened. Returns how many rows it wrote or deleted.
pub async fn put(pool: &SqlitePool, entries: &ConfigEntries) -> Result<usize> {
    let write_lock = &WriteLock::for_index(pool.clone());
    let rows = rows(entries);
    write_lock
        .begin_transaction()
        .await
        .context("begin writing the config's rows")?;
    let written = async {
        let mut guard = write_lock.acquire().await?;
        let conn = guard.conn();
        let keep: HashSet<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
        let gone: Vec<String> = held(conn)
            .await?
            .into_iter()
            .filter(|uuid| !keep.contains(uuid.as_str()))
            .collect();
        let deleted: Vec<String> = sql!(
            "etl.render.grid.delete_config_rows",
            "DELETE FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
              WHERE uuid IN (SELECT value FROM json_each(?)) RETURNING uuid"
        )
        .query_scalar()
        .bind(serde_json::to_string(&gone)?)
        .fetch_all(&mut **conn)
        .await
        .context("delete the config's rows it no longer has")?;
        write_lock.note_gone(deleted);
        super::page::write_datalib_nodes(conn, write_lock, &rows).await?;
        let changed = write_lock.take_changed();
        if !changed.is_empty() {
            crate::search_terms::write_rows(conn, &changed, |_, _| {}).await?;
            super::bump_generation(conn).await?;
        }
        anyhow::Ok(changed.len())
    }
    .await;
    match written {
        Ok(n) => {
            write_lock
                .commit_transaction()
                .await
                .context("commit the config's rows")?;
            Ok(n)
        }
        Err(e) => {
            let _ = write_lock.rollback_transaction().await;
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_sql::test_sql;
    use datalib_step_protocol::ConfigGroup;

    fn group(id: &str, name: Option<&str>, r#type: Option<&str>) -> ConfigGroup {
        ConfigGroup {
            id: id.into(),
            name: name.map(str::to_string),
            r#type: r#type.map(str::to_string),
        }
    }

    /// A source, a comparison, an index and a group that only files
    /// applets, with a step of a group the config does not declare.
    fn entries() -> ConfigEntries {
        ConfigEntries {
            groups: vec![
                group("slack", Some(" Work "), Some("slack")),
                group("slack-diff", None, Some("diff")),
                group("index", None, None),
                group("apps", None, None),
            ],
            steps: vec![
                "slack/ingest".into(),
                "slack-diff/render_markdown".into(),
                "index/build".into(),
                "loose/x".into(),
            ],
        }
    }

    /// `(uuid, kind, name, parent, source label)` of each row.
    fn placed(rows: &[DatalibNode]) -> Vec<(String, String, String, String, String)> {
        rows.iter()
            .map(|r| {
                (
                    r.uuid.clone(),
                    r.kind.clone(),
                    r.name.clone().unwrap_or_default(),
                    r.parent_uuid.clone().unwrap_or_default(),
                    r.source_label.clone(),
                )
            })
            .collect()
    }

    #[test]
    fn each_entry_sits_where_the_library_shows_it() {
        let rows = rows(&entries());
        let row = |uuid: String, kind: &str, name: &str, parent: String, label: &str| {
            (uuid, kind.into(), name.into(), parent, label.into())
        };
        let mut want = vec![
            row(Area::Data.uuid(), "Area", "Data", String::new(), "Data"),
            row(
                Area::Manage.uuid(),
                "Area",
                "Manage",
                String::new(),
                "Manage",
            ),
        ];
        for (area, name) in [
            (Area::SourcesTable, "Sources"),
            (Area::Comparisons, "Comparisons"),
            (Area::Indexes, "Indexes"),
        ] {
            want.push(row(area.uuid(), "Area", name, Area::Manage.uuid(), name));
        }
        want.extend([
            row(
                group_uuid("slack"),
                "Source",
                "Work",
                Area::SourcesTable.uuid(),
                "Work",
            ),
            row(
                source_data_uuid("slack"),
                "Source Data",
                "Work",
                Area::Data.uuid(),
                "Work",
            ),
            row(
                group_uuid("slack-diff"),
                "Comparison",
                "slack-diff",
                Area::Comparisons.uuid(),
                "slack-diff",
            ),
            row(
                source_data_uuid("slack-diff"),
                "Source Data",
                "slack-diff",
                group_uuid("slack-diff"),
                "slack-diff",
            ),
            row(
                group_uuid("index"),
                "Index",
                "index",
                Area::Indexes.uuid(),
                "index",
            ),
            row(
                step_uuid("slack/ingest"),
                "Step",
                "slack/ingest",
                group_uuid("slack"),
                "Work",
            ),
            row(
                step_uuid("slack-diff/render_markdown"),
                "Step",
                "slack-diff/render_markdown",
                group_uuid("slack-diff"),
                "slack-diff",
            ),
            row(
                step_uuid("index/build"),
                "Step",
                "index/build",
                group_uuid("index"),
                "index",
            ),
        ]);
        assert_eq!(placed(&rows), want);
        assert!(rows
            .iter()
            .all(|r| r.place_uuid == r.parent_uuid && r.provider == Provider::Datalib.as_str()));
    }

    async fn held_uuids(pool: &SqlitePool) -> Vec<String> {
        test_sql!("SELECT uuid FROM datalib_nodes WHERE provider = 'datalib' ORDER BY uuid")
            .query_scalar()
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// A pass over the same config writes nothing, so the generation
    /// stays, though the sources' pass in between read none of the groups
    /// (an area belongs to no source, and a source may render nothing); a
    /// group taken out of the config takes its rows with it.
    #[tokio::test]
    async fn a_pass_writes_what_changed_and_deletes_what_went() {
        let td = tempfile::tempdir().unwrap();
        let pool = super::super::open_index(&td.path().join("db.sqlite"))
            .await
            .expect("open_index");
        let all = entries();
        assert_eq!(put(&pool, &all).await.unwrap(), rows(&all).len());
        super::super::build_grid_index_for(
            &pool,
            td.path(),
            &[],
            |_: &str| {},
            None,
            &datalib_etl::stop::StopFlag::new(),
        )
        .await
        .unwrap();
        assert_eq!(put(&pool, &all).await.unwrap(), 0);

        let mut fewer = all.clone();
        fewer.groups.retain(|g| g.id != "slack");
        fewer.steps.retain(|s| !s.starts_with("slack/"));
        assert_eq!(
            put(&pool, &fewer).await.unwrap(),
            3,
            "a group, its data and a step"
        );
        let mut want: Vec<String> = rows(&fewer).into_iter().map(|r| r.uuid).collect();
        want.sort();
        assert_eq!(held_uuids(&pool).await, want);
    }
}
