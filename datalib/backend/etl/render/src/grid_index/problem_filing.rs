//! The problems no render store files, as nodes of the index: what an
//! `embed` step, a time-series step, the runner or a package's step found,
//! the download of a source the index has read no render of, and the index
//! step's own. The other steps keep them as `problems` rows, which
//! [`super::step_problems`] copies; this files a node for each, under what
//! it is about, and writes only those that differ from what the index holds.
//!
//! `problems_filed_here` names the ones filed here, so that reading a
//! source's render store again leaves them alone, and one whose row went is
//! known as the index's to delete.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problem_nodes::ProblemNodeRow;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_sql::{sql, Sql};
use datalib_step_problems::Kept;
use datalib_step_protocol::ConfigEntries;
use datalib_store_meta::StoreKind;
use datalib_uri::library::source_data_uuid;
use sqlx::{SqliteConnection, SqlitePool};
use strum::VariantArray;

use super::step_problems::Found;
use super::WriteLock;
use crate::kinds::PROBLEM;
use crate::problem::{candidates, filing_of_step, node_of, HeldNode, ProblemRows};

pub(super) const DDL: &str =
    "CREATE TABLE IF NOT EXISTS problems_filed_here (uuid TEXT PRIMARY KEY) WITHOUT ROWID";

/// What filing wrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Filed {
    pub written: usize,
    pub removed: usize,
}

/// The stores of a group whose problems the index files: every kind that
/// holds any, and a download's only until the index has read a render of
/// the source, which files those.
fn stores_filed_here(render_read: bool) -> impl Iterator<Item = StoreKind> {
    StoreKind::VARIANTS
        .iter()
        .copied()
        .filter(move |kind| kind.holds_problems() && (*kind != StoreKind::Raw || !render_read))
}

/// `(group, store kind)`, the keys of the rows to file.
const GROUPS: Sql = sql!(
    "etl.render.grid.list_groups_with_problems",
    "SELECT r.group_id, c.source_id IS NOT NULL \
       FROM step_problem_reads r LEFT JOIN source_cursors c ON c.source_id = r.group_id"
);

const FOUND: Sql = sql!(
    "etl.render.grid.list_problems_to_file",
    "SELECT p.* FROM json_each(?) w \
       CROSS JOIN step_problems p INDEXED BY step_problems_by_group \
         ON p.group_id = w.value ->> 0 AND p.kept_in = w.value ->> 1 \
      ORDER BY p.problem_uuid"
);

async fn found(conn: &mut SqliteConnection, steps: Option<&HashSet<&str>>) -> Result<Vec<Found>> {
    let wanted: Vec<(String, &str)> = GROUPS
        .query_as::<(String, bool)>()
        .fetch_all(&mut *conn)
        .await
        .context("list the groups whose problems the index holds")?
        .into_iter()
        .flat_map(|(group, render_read)| {
            stores_filed_here(render_read).map(move |kind| (group.clone(), kind.as_str()))
        })
        .collect();
    let rows = FOUND
        .query()
        .bind(serde_json::to_string(&wanted)?)
        .fetch_all(&mut *conn)
        .await
        .context("list the problems no render files")?;
    let mut found = rows
        .iter()
        .map(Found::from_row)
        .collect::<Result<Vec<_>>>()?;
    // A folder the config no longer names keeps its rows; its step has no
    // node to file one under.
    found.retain(|f| steps.is_none_or(|steps| steps.contains(f.step_id.as_str())));
    Ok(found)
}

pub(super) const HELD: Sql = sql!(
    "etl.render.grid.find_nodes_step_problems_name",
    "SELECT uuid, document_uuid, is_place, place_uuid FROM datalib_nodes \
     INDEXED BY sqlite_autoindex_datalib_nodes_1 \
     WHERE uuid IN (SELECT value FROM json_each(?))"
);

/// `(source, entity kind, id, account)` a problem names upstream, and the
/// node that carries them.
pub(super) const HELD_BY_UPSTREAM: Sql = sql!(
    "etl.render.grid.find_nodes_step_problems_name_upstream",
    "SELECT n.source_id, n.upstream_entity_kind, n.upstream_id, n.upstream_account, min(n.uuid) \
       FROM json_each(?1) w \
       CROSS JOIN datalib_nodes n INDEXED BY nodes_by_upstream_id \
         ON n.upstream_id = w.value ->> 2 AND n.source_id = w.value ->> 0 \
        AND n.upstream_entity_kind = w.value ->> 1 AND n.upstream_account IS w.value ->> 3 \
      WHERE n.kind <> ?2 \
      GROUP BY 1, 2, 3, 4"
);

type UpstreamKey = (String, String, String, Option<String>);

fn upstream_key(row: &ProblemRow) -> Option<UpstreamKey> {
    Some((
        row.source_id.clone(),
        row.upstream_entity_kind.clone()?,
        row.upstream_id.clone()?,
        row.upstream_account.clone(),
    ))
}

/// The uuids a problem may be filed under, nearest first: the node its row
/// names, its document, then the one of the upstream record.
fn names<'a>(
    row: &'a ProblemRow,
    by_upstream: &'a HashMap<UpstreamKey, String>,
) -> impl Iterator<Item = &'a str> {
    let upstream = upstream_key(row).and_then(|key| by_upstream.get(&key));
    row.item_uuid
        .as_deref()
        .into_iter()
        .chain(candidates(row))
        .chain(upstream.map(String::as_str))
}

async fn by_upstream(
    conn: &mut SqliteConnection,
    found: &[Found],
) -> Result<HashMap<UpstreamKey, String>> {
    let keys: BTreeSet<UpstreamKey> = found
        .iter()
        .filter_map(|f| upstream_key(&f.kept.row))
        .collect();
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(HELD_BY_UPSTREAM
        .query_as::<(String, String, String, Option<String>, String)>()
        .bind(serde_json::to_string(&keys)?)
        .bind(PROBLEM.label())
        .fetch_all(conn)
        .await
        .context("find the nodes the problems name by their upstream ids")?
        .into_iter()
        .map(|(source, kind, id, account, uuid)| ((source, kind, id, account), uuid))
        .collect())
}

/// Each of `found` as a node, under what the index holds of what it is
/// about.
async fn wanted(
    conn: &mut SqliteConnection,
    found: &[Found],
    entries: Option<&ConfigEntries>,
) -> Result<HashMap<String, ProblemRows>> {
    let by_upstream = by_upstream(conn, found).await?;
    let data: HashMap<&str, String> = found
        .iter()
        .map(|f| f.kept.row.source_id.as_str())
        .map(|source| (source, source_data_uuid(source)))
        .collect();
    let asked: BTreeSet<&str> = found
        .iter()
        .flat_map(|f| names(&f.kept.row, &by_upstream))
        .chain(data.values().map(String::as_str))
        .collect();
    let held: HashMap<String, HeldNode> = HELD
        .query_as::<HeldNode>()
        .bind(serde_json::to_string(&asked)?)
        .fetch_all(conn)
        .await
        .context("find the nodes the problems name")?
        .into_iter()
        .map(|n| (n.uuid.clone(), n))
        .collect();
    let provider_of: HashMap<&str, Provider> = entries
        .into_iter()
        .flat_map(|e| &e.groups)
        .filter_map(|g| Some((g.id.as_str(), Provider::parse(g.r#type.as_deref()?)?)))
        .collect();
    found
        .iter()
        .filter_map(|f| {
            let row = &f.kept.row;
            let source = row.source_id.as_str();
            let named: Vec<&HeldNode> = names(row, &by_upstream)
                .filter_map(|uuid| held.get(uuid))
                .collect();
            let filing = filing_of_step(row, &f.step_id, &named, held.get(&data[source]));
            let node = node_of(row, &f.step_id, filing)?;
            let provider = provider_of
                .get(source)
                .copied()
                .unwrap_or(Provider::Datalib);
            Some(
                node.rows(provider, provider.label())
                    .map(|rows| (rows.own.uuid.clone(), rows))
                    .with_context(|| format!("make a node of {source}'s problem {}", node.uuid)),
            )
        })
        .collect()
}

const FILED_HERE: Sql = sql!(
    "etl.render.grid.list_problems_filed_here",
    "SELECT uuid FROM problems_filed_here"
);
const NODES_FILED_HERE: Sql = sql!(
    "etl.render.grid.read_nodes_of_problems_filed_here",
    "SELECT n.* FROM problems_filed_here f \
       CROSS JOIN datalib_nodes n INDEXED BY sqlite_autoindex_datalib_nodes_1 ON n.uuid = f.uuid"
);
const OWN_FILED_HERE: Sql = sql!(
    "etl.render.grid.read_problem_nodes_filed_here",
    "SELECT p.* FROM problems_filed_here f \
       CROSS JOIN problem_nodes p INDEXED BY sqlite_autoindex_problem_nodes_1 ON p.uuid = f.uuid"
);

/// What removes a set of problems the index filed.
const DELETE: &[Sql] = &[
    sql!(
        "etl.render.grid.delete_nodes_of_problems_filed_here",
        "DELETE FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
          WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
    sql!(
        "etl.render.grid.delete_problem_nodes_filed_here",
        "DELETE FROM problem_nodes WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
    sql!(
        "etl.render.grid.delete_problems_filed_here",
        "DELETE FROM problems_filed_here WHERE uuid IN (SELECT value FROM json_each(?))"
    ),
];

/// Take out those of `rows`, which a render store files, that the index
/// filed before there was one. Before the store's documents are loaded: a
/// problem may be a row of one now, and a node in no document cannot
/// become that.
pub(super) async fn give_to_the_render(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    rows: &[ProblemNodeRow],
) -> Result<()> {
    let uuids: Vec<&str> = rows.iter().map(|r| r.uuid.as_str()).collect();
    let ours: Vec<String> = sql!(
        "etl.render.grid.list_problems_filed_here_of",
        "SELECT uuid FROM problems_filed_here WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(serde_json::to_string(&uuids)?)
    .fetch_all(&mut *conn)
    .await
    .context("find a render's problems among those the index filed")?;
    delete(conn, write_lock, ours).await
}

async fn delete(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    uuids: Vec<String>,
) -> Result<()> {
    if uuids.is_empty() {
        return Ok(());
    }
    let set = serde_json::to_string(&uuids)?;
    for delete in DELETE {
        delete
            .query()
            .bind(&set)
            .execute(&mut *conn)
            .await
            .context("delete problems the index filed")?;
    }
    write_lock.note_gone(uuids);
    Ok(())
}

/// Make the problems the index files be what the steps' rows say now, in
/// one transaction that raises the generation when one changed. `entries`
/// is the config, whose rows ([`super::config_nodes::write`]) are there
/// already; without it every step's are filed. `own` is what this pass of
/// the index found itself ([`super::unread_stores`]), which nothing else
/// keeps: one the next pass does not find goes.
pub async fn file(
    pool: &SqlitePool,
    entries: Option<&ConfigEntries>,
    own: Vec<ProblemRow>,
    now: Option<&str>,
) -> Result<Filed> {
    let now = super::run_stamp(now);
    let index = super::step();
    let write_lock = &WriteLock::for_index(pool.clone());
    write_lock
        .begin_transaction()
        .await
        .context("begin filing the steps' problems")?;
    let done = async {
        let mut guard = write_lock.acquire().await?;
        let conn = guard.conn();
        let steps = entries.map(|e| e.steps.iter().map(String::as_str).collect());
        let mut found = found(conn, steps.as_ref()).await?;
        found.extend(own.into_iter().map(|row| Found {
            step_id: index.clone(),
            kept: Kept {
                store: StoreKind::GridIndex,
                row: row.stamped(None, &now.utc, now.tz_offset.as_deref()),
            },
        }));
        let mut wanted = wanted(conn, &found, entries).await?;
        let filed_before: Vec<String> = FILED_HERE
            .query_scalar()
            .fetch_all(&mut **conn)
            .await
            .context("list the problems the index filed")?;
        let mut nodes: HashMap<String, DatalibNode> = NODES_FILED_HERE
            .query_as::<DatalibNode>()
            .fetch_all(&mut **conn)
            .await
            .context("read the problems the index filed")?
            .into_iter()
            .map(|n| (n.uuid.clone(), n))
            .collect();
        let held: HashMap<String, ProblemRows> = OWN_FILED_HERE
            .query_as::<ProblemNodeRow>()
            .fetch_all(&mut **conn)
            .await
            .context("read what only the problems the index filed have")?
            .into_iter()
            .filter_map(|own| {
                let node = nodes.remove(&own.uuid)?;
                Some((own.uuid.clone(), ProblemRows { node, own }))
            })
            .collect();
        for (uuid, rows) in wanted.iter_mut().filter(|(_, r)| r.own.step_id == index) {
            let before = held.get(uuid);
            if before.is_none_or(|b| !rows.says_what(b)) {
                // A fan-in comes here once per producer checkpoint, for as
                // long as the store stays this way; the problem says so
                // meanwhile.
                tracing::warn!(
                    source = %rows.own.source_id,
                    why = %rows.node.name.as_deref().unwrap_or_default(),
                    "this source's render store cannot be indexed; indexing the others \
                     and leaving it as it was until that changes"
                );
            }
            *rows = rows.clone().stamped(before);
        }
        let gone: Vec<&str> = filed_before
            .iter()
            .map(String::as_str)
            .filter(|uuid| !wanted.contains_key(*uuid))
            .collect();
        let mut differing: Vec<&ProblemRows> = wanted
            .values()
            .filter(|p| held.get(&p.own.uuid) != Some(p))
            .collect();
        differing.sort_by(|a, b| a.own.uuid.cmp(&b.own.uuid));
        let filed = Filed {
            written: differing.len(),
            removed: gone.len(),
        };
        if filed == Filed::default() {
            return anyhow::Ok(filed);
        }
        replace(conn, write_lock, &gone, &differing).await?;
        super::follow_changes(conn, write_lock, |_, _| {}).await?;
        super::bump_generation(conn).await?;
        Ok(filed)
    }
    .await;
    match done {
        Ok(filed) => {
            write_lock
                .commit_transaction()
                .await
                .context("commit the steps' problems' nodes")?;
            Ok(filed)
        }
        Err(e) => {
            let _ = write_lock.rollback_transaction().await;
            Err(e)
        }
    }
}

async fn replace(
    conn: &mut SqliteConnection,
    write_lock: &WriteLock,
    gone: &[&str],
    wanted: &[&ProblemRows],
) -> Result<()> {
    // One that moved to another document is no longer the old one's row,
    // so it is deleted and written again.
    let deleted: Vec<String> = gone
        .iter()
        .copied()
        .chain(wanted.iter().map(|p| p.own.uuid.as_str()))
        .map(str::to_string)
        .collect();
    delete(conn, write_lock, deleted).await?;
    let nodes: Vec<DatalibNode> = wanted.iter().map(|p| p.node.clone()).collect();
    super::page::write_datalib_nodes(conn, write_lock, &nodes).await?;
    let own: Vec<ProblemNodeRow> = wanted.iter().map(|p| p.own.clone()).collect();
    super::page::insert_problem_nodes(conn, &own).await?;
    sql!(
        "etl.render.grid.insert_problems_filed_here",
        "INSERT INTO problems_filed_here (uuid) SELECT value FROM json_each(?)"
    )
    .query()
    .bind(serde_json::to_string(
        &own.iter().map(|p| p.uuid.as_str()).collect::<Vec<_>>(),
    )?)
    .execute(conn)
    .await
    .context("record which problems the index filed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use datalib_etl::stop::StopFlag;
    use datalib_schema::problems::{Outcome, Problem, Reason, Scope, Stage};
    use datalib_sql::{test_sql, test_sql_id};
    use datalib_step_problems::{Ended, StepFile};
    use datalib_step_protocol::{ConfigGroup, Covered};
    use datalib_uri::library::step_uuid;
    use sqlx::Row;

    use super::super::source_cursor_tests::{doc, index_pool, render, rendered_root};
    use super::*;
    use crate::indexed_markdown::IndexedMarkdownStore;

    const NOW: &str = "2364-02-11T09:00:00+01:00";
    const EMBED: &str = "enterprise/embed";
    const DOWNLOAD: &str = "riker/ingest";

    fn entries(steps: &[&str]) -> ConfigEntries {
        let group = |id: &str, r#type: Option<&str>| ConfigGroup {
            id: id.into(),
            name: None,
            r#type: r#type.map(str::to_string),
        };
        ConfigEntries {
            groups: vec![
                group("enterprise", Some("slack")),
                group("riker", Some("pdf")),
                group("search", None),
            ],
            steps: steps.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn all() -> ConfigEntries {
        entries(&[EMBED, DOWNLOAD, "riker/render_markdown", "search/index"])
    }

    fn problem(source: &str, stage: Stage, scope: Scope<'_>) -> ProblemRow {
        ProblemRow::new(
            source,
            stage,
            scope,
            None,
            Outcome::Dropped,
            Problem::record(Reason::FetchFailed, "404"),
            None,
        )
        .stamped(None, "2364-02-11T08:00:00.000000+00:00", Some("+01:00"))
    }

    async fn record(root: &Path, step: &str, rows: &[ProblemRow]) {
        let mut file = StepFile::open(root, step, datalib_time::split_stamp(NOW))
            .await
            .unwrap();
        file.record(rows.to_vec()).await.unwrap();
        file.finish(&[Covered::All], Ended::Succeeded)
            .await
            .unwrap();
    }

    async fn download(root: &Path, step: &str, rows: &[ProblemRow]) {
        let path = root.join(step).join("entities.doltlite_db");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pool = datalib_etl::doltlite_raw::open(&path, &[]).await.unwrap();
        datalib_step_problems::replace(&pool, rows.to_vec(), &datalib_time::split_stamp(NOW))
            .await
            .unwrap();
        datalib_etl::doltlite_raw::commit_run(&pool, "seal")
            .await
            .unwrap();
        pool.close().await;
    }

    async fn read_renders(pool: &SqlitePool, root: &Path) {
        super::super::build_grid_index_for(
            pool,
            root,
            &["enterprise".to_string(), "riker".to_string()],
            |_: &str| {},
            None,
            &StopFlag::new(),
        )
        .await
        .unwrap();
    }

    /// What the index step does.
    async fn pass(pool: &SqlitePool, root: &Path, entries: &ConfigEntries) -> Filed {
        super::super::config_nodes::write(pool, entries, &|_: &str| {})
            .await
            .unwrap();
        read_renders(pool, root).await;
        super::super::config_nodes::drop_gone(pool, entries)
            .await
            .unwrap();
        file(pool, Some(entries), Vec::new(), None).await.unwrap()
    }

    /// Each problem's `scope_key`, the node it is under and its document.
    async fn filed(pool: &SqlitePool) -> Vec<(String, String, Option<String>)> {
        test_sql!(
            "SELECT p.scope_key, n.parent_uuid, n.document_uuid FROM problem_nodes p \
               JOIN datalib_nodes n ON n.uuid = p.uuid ORDER BY p.scope_key"
        )
        .query_as()
        .fetch_all(pool)
        .await
        .unwrap()
    }

    async fn generation(pool: &SqlitePool) -> i64 {
        test_sql!("SELECT generation FROM store_generation WHERE id = 1")
            .query_scalar()
            .fetch_one(pool)
            .await
            .unwrap()
    }

    fn at(scope: &str, parent: &str, document: Option<&str>) -> (String, String, Option<String>) {
        (
            scope.to_string(),
            parent.to_string(),
            document.map(str::to_string),
        )
    }

    /// Each is under the nearest node to what it is about, whichever way
    /// its step names that: a document, the node itself, or the upstream
    /// record; and what is no record is under the step.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_steps_problem_is_under_what_it_is_about() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let pool = index_pool(root).await;
        let mut log = doc("enterprise", "log-1", "Engage.");
        log.rows[0].upstream_entity_kind = Some("message".into());
        log.rows[0].upstream_id = Some("C01/17".into());
        render(root, "enterprise", &[log]);
        let step = |scope| problem("enterprise", Stage::Embed, scope);
        record(
            root,
            EMBED,
            &[
                step(Scope::Markdown("log-1")),
                step(Scope::Entity("listing:pictures")),
                ProblemRow {
                    item_uuid: Some("log-1".into()),
                    ..step(Scope::Entity("ride-17"))
                },
                ProblemRow {
                    upstream_entity_kind: Some("message".into()),
                    upstream_id: Some("C01/17".into()),
                    ..step(Scope::Entity("messages:C01/17"))
                },
                ProblemRow {
                    upstream_entity_kind: Some("message".into()),
                    upstream_id: Some("C01/18".into()),
                    ..step(Scope::Entity("messages:C01/18"))
                },
            ],
        )
        .await;
        record(
            root,
            "search/index",
            &[problem("search", Stage::Run, Scope::Entity("shard-1"))],
        )
        .await;

        assert_eq!(pass(&pool, root, &all()).await.written, 6);
        let step = step_uuid(EMBED);
        let data = source_data_uuid("enterprise");
        let index = step_uuid("search/index");
        assert_eq!(
            filed(&pool).await,
            [
                at("listing:pictures", &step, None),
                at("log-1", "log-1", Some("log-1")),
                at("messages:C01/17", "log-1", Some("log-1")),
                at("messages:C01/18", &data, None),
                at("ride-17", "log-1", Some("log-1")),
                at("shard-1", &index, None),
            ]
        );
        let sealed = generation(&pool).await;
        assert_eq!(pass(&pool, root, &all()).await, Filed::default());
        assert_eq!(
            generation(&pool).await,
            sealed,
            "a pass with nothing new leaves the index as it was"
        );
        super::super::close_index(pool).await.unwrap();
    }

    /// A problem the index filed in a document is there at every commit
    /// while its document is rendered again and while the source's render
    /// store is read whole, neither of which knows of it; and goes when the
    /// step clears it or the config drops the step.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_problem_stays_until_its_step_says_otherwise() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let pool = index_pool(root).await;
        render(root, "enterprise", &[doc("enterprise", "log-1", "Engage.")]);
        let found = [
            problem("enterprise", Stage::Embed, Scope::Markdown("log-1")),
            problem("enterprise", Stage::Embed, Scope::Entity("photos:9")),
        ];
        record(root, EMBED, &found).await;
        pass(&pool, root, &all()).await;
        let before = filed(&pool).await;
        assert_eq!(before.len(), 2);

        render(
            root,
            "enterprise",
            &[doc("enterprise", "log-1", "Make it so.")],
        );
        read_renders(&pool, root).await;
        assert_eq!(filed(&pool).await, before, "before the index files again");
        assert_eq!(pass(&pool, root, &all()).await, Filed::default());

        test_sql!("DELETE FROM source_cursors")
            .query()
            .execute(&pool)
            .await
            .unwrap();
        read_renders(&pool, root).await;
        assert_eq!(filed(&pool).await, before, "a whole read of a render store");
        assert_eq!(pass(&pool, root, &all()).await, Filed::default());

        record(root, EMBED, &found[..1]).await;
        assert_eq!(
            pass(&pool, root, &all()).await,
            Filed {
                written: 0,
                removed: 1
            }
        );
        assert_eq!(filed(&pool).await, before[..1]);

        let dropped = entries(&[DOWNLOAD, "search/index"]);
        assert_eq!(pass(&pool, root, &dropped).await.removed, 1);
        assert_eq!(filed(&pool).await, []);
        super::super::close_index(pool).await.unwrap();
    }

    /// A download's problems are the index's while it has read no render of
    /// the source, and the render's from then on: one node each throughout.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_downloads_problem_is_the_indexs_until_there_is_a_render() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let pool = index_pool(root).await;
        let found = [
            problem("riker", Stage::Fetch, Scope::Entity("files:a.pdf")),
            problem("riker", Stage::Fetch, Scope::Entity("phase:login")),
        ];
        download(root, DOWNLOAD, &found).await;
        assert_eq!(pass(&pool, root, &all()).await.written, 2);
        let login = at("phase:login", &step_uuid(DOWNLOAD), None);
        assert_eq!(
            filed(&pool).await,
            [
                at("files:a.pdf", &source_data_uuid("riker"), None),
                login.clone()
            ]
        );

        let store = IndexedMarkdownStore::open(&rendered_root(root, "riker"), Provider::Test);
        let store = store.unwrap();
        store.put_document(&doc("riker", "a", "Riker.")).unwrap();
        store
            .file_download_problems(DOWNLOAD, &found, |_, _| {
                vec![crate::problem::NodeName::Uuid("a".into())]
            })
            .unwrap();
        store.commit("render").unwrap();
        store.close();
        pass(&pool, root, &all()).await;
        assert_eq!(
            filed(&pool).await,
            [at("files:a.pdf", "a", Some("a")), login]
        );
        let ours: i64 = test_sql!("SELECT count(*) FROM problems_filed_here")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(ours, 0);
        super::super::close_index(pool).await.unwrap();
    }

    /// What the index found itself is under the source's data, filed by the
    /// index's own step: one node while it stays, with the stamps of the pass
    /// that first found it, and gone on the pass that does not find it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_the_index_cannot_read_is_a_problem_until_it_can() {
        let td = tempfile::tempdir().unwrap();
        let pool = index_pool(td.path()).await;
        let entries = entries(&[
            EMBED,
            DOWNLOAD,
            "unified_grid_and_search_index/unified_grid_and_search_index",
        ]);
        super::super::config_nodes::write(&pool, &entries, &|_: &str| {})
            .await
            .unwrap();
        let unread = |failed: &[&str]| {
            super::super::unread_stores(&super::super::GridIndexSummary {
                sources_failed: failed
                    .iter()
                    .map(|why| ("riker".to_string(), why.to_string()))
                    .collect(),
                ..Default::default()
            })
        };
        let at = |day: &str| format!("2364-02-{day}T09:00:00+00:00");
        let stamps = || async {
            test_sql!(
                "SELECT n.parent_uuid, p.step_id, p.severity, substr(n.created_at, 9, 2), \
                        substr(n.modified_at, 9, 2) \
                   FROM problem_nodes p JOIN datalib_nodes n ON n.uuid = p.uuid"
            )
            .query_as::<(String, String, String, String, String)>()
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let one = |first: &str, changed: &str| {
            vec![(
                source_data_uuid("riker"),
                super::super::step(),
                "error".to_string(),
                first.to_string(),
                changed.to_string(),
            )]
        };
        for (day, failed, changed, wanted) in [
            ("11", &["it will not open"][..], 1, one("11", "11")),
            ("12", &["it will not open"], 0, one("11", "11")),
            ("13", &["it is locked"], 1, one("11", "13")),
            ("14", &[], 1, Vec::new()),
        ] {
            let now = at(day);
            let filed = file(&pool, Some(&entries), unread(failed), Some(&now))
                .await
                .unwrap();
            assert_eq!(filed.written + filed.removed, changed, "{day}: {filed:?}");
            assert_eq!(stamps().await, wanted, "{day}");
        }
        super::super::close_index(pool).await.unwrap();
    }

    /// Every pass asks these, so none may walk a table that grows with the
    /// library.
    #[tokio::test]
    async fn no_lookup_scans_the_nodes() {
        let td = tempfile::tempdir().unwrap();
        let pool = index_pool(td.path()).await;
        for sql in [
            FOUND,
            HELD,
            HELD_BY_UPSTREAM,
            NODES_FILED_HERE,
            OWN_FILED_HERE,
        ] {
            let plan: Vec<String> =
                Sql::dynamic(test_sql_id!(), format!("EXPLAIN QUERY PLAN {sql}"))
                    .query()
                    .fetch_all(&pool)
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.get("detail"))
                    .collect();
            let plan = plan.join("\n");
            for table in ["SCAN n", "SCAN p", "SCAN datalib_nodes"] {
                assert!(!plan.contains(table), "{plan}");
            }
        }
        super::super::close_index(pool).await.unwrap();
    }
}
