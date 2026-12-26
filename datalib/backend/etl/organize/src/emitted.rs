//! The nodes functions emit, kept in step with their units. A node is one
//! unit's: where two claim a uuid, the one that comes first, by function
//! and then by name, has it, and the other's is left out with a problem
//! until it is free.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{bail, Context, Result};
use datalib_etl_render::grid_index::upsert_where_differs;
use datalib_etl_render::indexed_markdown::IndexedMarkdownStore;
use datalib_etl_render::node_parts::{Checked, NodeParts};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use datalib_sql::{sql, sql_id, values::fetch as values};
use rayon::prelude::*;
use sqlx::SqliteConnection;

use crate::reader::{Built, Read};
use crate::Source;

/// What a unit that lost a uuid is recorded to have read, so that it is
/// built again once no one holds it.
pub(crate) const NODE: (&str, &str) = ("datalib_nodes", "uuid");

/// What a batch did to the nodes.
#[derive(Default)]
pub(crate) struct Settled {
    /// What was stored.
    pub nodes: Vec<Checked>,
    pub gone: Vec<String>,
    /// The nodes some unit held and does not now, whoever has them.
    pub let_go: Vec<String>,
    pub documents_gone: usize,
    /// The documents in which a node other than their own changed.
    pub changed: BTreeSet<String>,
    /// Units, by function and name, that lost a uuid to one of these.
    pub outranked: Vec<(String, String)>,
}

/// Store what `built`, units of function `position`, emitted, and take away what they no longer do. A unit that failed, or
/// that emitted a node no store would take, keeps what it had, marked.
pub(crate) async fn settle(
    store: &IndexedMarkdownStore,
    source: &dyn Source,
    position: usize,
    built: &mut [Built],
) -> Result<Settled> {
    let name = source.functions()[position].name;
    let mut out = Settled::default();
    let sound = built.par_iter_mut().enumerate().flat_map_iter(|(i, b)| {
        let nodes = b.outcome.as_mut().map(|o| std::mem::take(&mut o.nodes));
        let own = sound(nodes.unwrap_or_default()).unwrap_or_else(|why| {
            b.outcome = Err(why);
            Vec::new()
        });
        own.into_iter().map(move |n| (i, n))
    });
    let mut emitted: Vec<(usize, Checked)> = sound.collect();
    emitted.sort_by(|(a, _), (b, _)| built[*a].unit.cmp(&built[*b].unit));

    let mut guard = store.write_lock().acquire().await?;
    let conn = guard.conn();
    let uuids: Vec<&str> = emitted.iter().map(|(_, n)| n.uuid()).collect();
    let holders = holders(conn, &uuids).await?;
    let in_batch: HashMap<String, usize> = built
        .iter()
        .enumerate()
        .map(|(i, b)| (b.unit.clone(), i))
        .collect();
    let position_of = |f: &str| source.functions().iter().position(|g| g.name == f);
    let mut taken: BTreeMap<String, usize> = BTreeMap::new();
    let mut outranked: BTreeSet<(String, String)> = BTreeSet::new();
    for (i, mut node) in emitted {
        let uuid = node.uuid().to_string();
        let holder = holders.get(&uuid).filter(|(f, unit)| {
            // One this batch built holds only what it emits again.
            let again = in_batch.get(unit).filter(|_| f == name);
            again.is_none_or(|j| built[*j].outcome.is_err())
        });
        let is_first = |(f, unit): &(String, String)| {
            position_of(f).is_some_and(|p| (p, unit.as_str()) < (position, built[i].unit.as_str()))
        };
        if taken.contains_key(&uuid) || holder.is_some_and(is_first) {
            let b = &mut built[i];
            b.problems.push(already_held(source, name, &b.unit, &uuid));
            b.reads.insert(Read {
                table: NODE.0,
                column: NODE.1,
                value: uuid,
            });
            continue;
        }
        outranked.extend(holder.cloned());
        if holders
            .get(&uuid)
            .is_some_and(|(f, unit)| (f.as_str(), unit) != (name, &built[i].unit))
        {
            out.let_go.push(uuid.clone());
        }
        built[i].problems.extend(node.take_problems());
        taken.insert(uuid, i);
        out.nodes.push(node);
    }
    out.outranked = outranked.into_iter().collect();

    let finished: Vec<&str> = built
        .iter()
        .filter(|b| b.outcome.is_ok())
        .map(|b| b.unit.as_str())
        .collect();
    let mut gone = nodes_of(conn, name, &finished).await?;
    gone.retain(|uuid| !taken.contains_key(uuid));
    let owned: Vec<(&str, &str)> = taken
        .iter()
        .map(|(uuid, i)| (uuid.as_str(), built[*i].unit.as_str()))
        .collect();
    own(conn, name, &owned, &gone).await?;
    out.documents_gone = count_documents(conn, &gone).await?;
    drop(guard);

    out.changed = store
        .put_parts(source.version(), &out.nodes, &gone)
        .with_context(|| format!("store what {name} emitted"))?;
    out.let_go.extend(gone.iter().cloned());
    out.gone = gone;
    let conn = &mut store.write_lock().acquire().await?;
    mark_failed(conn.conn(), source.id(), name, built).await?;
    Ok(out)
}

fn sound(nodes: Vec<NodeParts>) -> Result<Vec<Checked>> {
    let mut uuids: BTreeSet<String> = BTreeSet::new();
    if let Some(twice) = nodes.iter().find(|n| !uuids.insert(n.uuid().to_string())) {
        bail!("two of its nodes have the uuid {}", twice.uuid());
    }
    let nodes = nodes.into_iter().map(NodeParts::apart);
    nodes.map(NodeParts::checked).collect()
}

/// Who holds each of `uuids` that someone does: a function and a unit.
async fn holders(
    conn: &mut SqliteConnection,
    uuids: &[&str],
) -> Result<HashMap<String, (String, String)>> {
    let held: Vec<(String, String, String)> = sql!(
        "etl.organize.read_who_holds",
        "SELECT uuid, function, unit \
           FROM organize_nodes INDEXED BY sqlite_autoindex_organize_nodes_1 \
          WHERE uuid IN (SELECT value FROM json_each(?))"
    )
    .query_as()
    .bind(serde_json::to_string(uuids)?)
    .fetch_all(conn)
    .await?;
    Ok(held.into_iter().map(|(u, f, n)| (u, (f, n))).collect())
}

async fn nodes_of(
    conn: &mut SqliteConnection,
    function: &str,
    units: &[&str],
) -> Result<Vec<String>> {
    Ok(sql!(
        "etl.organize.list_nodes_of_units",
        "SELECT uuid FROM organize_nodes INDEXED BY organize_nodes_by_unit \
          WHERE function = ? AND unit IN (SELECT value FROM json_each(?))"
    )
    .query_scalar()
    .bind(function)
    .bind(serde_json::to_string(units)?)
    .fetch_all(conn)
    .await?)
}

/// How many of `nodes` the store holds as documents.
pub(crate) async fn count_documents(
    conn: &mut SqliteConnection,
    nodes: &[String],
) -> Result<usize> {
    let documents: i64 = sql!(
        "etl.organize.count_documents_among_nodes",
        "SELECT count(*) FROM datalib_nodes INDEXED BY sqlite_autoindex_datalib_nodes_1 \
          WHERE uuid IN (SELECT value FROM json_each(?)) AND is_document = 1"
    )
    .query_scalar()
    .bind(serde_json::to_string(nodes)?)
    .fetch_one(conn)
    .await?;
    Ok(documents as usize)
}

/// Record that units of `function` hold `owned`, `(uuid, unit)`, and that
/// no one holds `gone`.
async fn own(
    conn: &mut SqliteConnection,
    function: &str,
    owned: &[(&str, &str)],
    gone: &[String],
) -> Result<()> {
    if !gone.is_empty() {
        sql!(
            "etl.organize.delete_nodes_held",
            "DELETE FROM organize_nodes INDEXED BY sqlite_autoindex_organize_nodes_1 \
              WHERE uuid IN (SELECT value FROM json_each(?))"
        )
        .query()
        .bind(serde_json::to_string(gone)?)
        .execute(&mut *conn)
        .await?;
    }
    let (head, tail) =
        upsert_where_differs("organize_nodes", &["uuid"], &["uuid", "function", "unit"]);
    let id = sql_id!("etl.organize.upsert_nodes_held");
    values(conn, id, &head, 3, &tail, owned, |q, (uuid, unit)| {
        q.bind(*uuid).bind(function).bind(*unit)
    })
    .await?;
    Ok(())
}

/// Give each unit that failed a problem saying why: on the topmost node it
/// still holds in a document, else on the unit.
async fn mark_failed(
    conn: &mut SqliteConnection,
    source_id: &str,
    function: &str,
    built: &mut [Built],
) -> Result<()> {
    let failed: Vec<&str> = built
        .iter()
        .filter(|b| b.outcome.is_err())
        .map(|b| b.unit.as_str())
        .collect();
    if failed.is_empty() {
        return Ok(());
    }
    let held: Vec<(String, String, String)> = sql!(
        "etl.organize.list_top_nodes_of_units",
        "SELECT o.unit, n.uuid, n.document_uuid \
           FROM organize_nodes o INDEXED BY organize_nodes_by_unit \
           JOIN datalib_nodes n ON n.uuid = o.uuid \
           LEFT JOIN organize_nodes p \
             ON p.uuid = n.parent_uuid AND p.function = o.function AND p.unit = o.unit \
          WHERE o.function = ? AND o.unit IN (SELECT value FROM json_each(?)) \
            AND n.document_uuid IS NOT NULL AND p.uuid IS NULL \
          ORDER BY n.uuid DESC"
    )
    .query_as()
    .bind(function)
    .bind(serde_json::to_string(&failed)?)
    .fetch_all(conn)
    .await?;
    let top: HashMap<String, (String, String)> = held
        .into_iter()
        .map(|(unit, node, document)| (unit, (node, document)))
        .collect();
    for b in built {
        let Err(why) = &b.outcome else { continue };
        let problem = Problem::record(Reason::RenderFailed, &format!("{why:#}"));
        b.problems.push(match top.get(&b.unit) {
            Some((node, document)) => ProblemRow::new(
                source_id,
                Stage::Render,
                Scope::Markdown(document),
                Some(node),
                Severity::Error,
                problem,
            ),
            None => about_unit(source_id, function, &b.unit, problem),
        });
    }
    Ok(())
}

fn about_unit(source_id: &str, function: &str, unit: &str, problem: Problem) -> ProblemRow {
    ProblemRow::new(
        source_id,
        Stage::Render,
        Scope::Entity(&format!("{function}:{unit}")),
        None,
        Severity::Error,
        problem,
    )
}

fn already_held(source: &dyn Source, function: &str, unit: &str, uuid: &str) -> ProblemRow {
    let what = format!("{uuid} is left out: the id is already another record's");
    // Not filed under the node that has the id, which may go while this
    // stands.
    let problem = Problem::explained(Reason::Ignored, None, &what).about(uuid);
    about_unit(source.id(), function, unit, problem)
}
