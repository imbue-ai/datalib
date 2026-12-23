//! What functions emit, documents and nodes in none, kept in step with
//! their units. A uuid belongs to one unit: where two claim it, the one
//! that comes first, by function and then by name, has it, and the other's
//! document is left out with a problem until it is free.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Mutex;

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_etl_render::emitted_page::EmittedPage;
use datalib_etl_render::grid_index::WriteLock;
use datalib_etl_render::indexed_markdown::{is_sound, IndexedMarkdownStore};
use datalib_etl_render::processor::{document_failed, Emitted};
use datalib_schema::problems::{Problem, ProblemRow, Reason, Scope, Severity, Stage};
use sqlx::SqlitePool;

use crate::reader::{Built, Read};
use crate::Source;

/// What a unit that lost a uuid is recorded to have read, so that it is
/// built again once no one holds it.
pub(crate) const NODE: (&str, &str) = ("#node", "uuid");

/// What holds a node: its document, or itself where it is in none, and the
/// unit that emitted that.
#[derive(Debug, Clone)]
pub(crate) struct Holder {
    pub document: String,
    pub key: String,
}

/// Where what is emitted goes.
pub(crate) enum Kept<'a> {
    /// Nowhere: it is handed on, and only who holds what is remembered.
    Alone {
        pool: SqlitePool,
        lock: Box<WriteLock>,
        holders: Mutex<BTreeMap<String, Holder>>,
    },
    Beside(&'a IndexedMarkdownStore),
}

impl Kept<'_> {
    pub fn lock(&self) -> &WriteLock {
        match self {
            Kept::Alone { lock, .. } => lock,
            Kept::Beside(store) => store.write_lock(),
        }
    }

    pub async fn commit(&self, summary: &str) -> Result<()> {
        match self {
            Kept::Alone { pool, .. } => doltlite_raw::commit_run(pool, summary).await.map(drop),
            Kept::Beside(store) => store.commit(summary).map(drop),
        }
    }

    pub fn holders(&self, uuids: &[&str]) -> Result<HashMap<String, Holder>> {
        match self {
            Kept::Alone { holders, .. } => {
                let held = holders.lock().expect("holders");
                let of = |u: &&str| Some((u.to_string(), held.get(*u)?.clone()));
                Ok(uuids.iter().filter_map(of).collect())
            }
            Kept::Beside(store) => {
                let held = store.holders_of(uuids)?.into_iter();
                Ok(held
                    .map(|(uuid, document, key)| (uuid, Holder { document, key }))
                    .collect())
            }
        }
    }

    /// Every document and node held, by the key of the unit that emitted it.
    pub fn everything(&self) -> Result<Vec<(String, String)>> {
        match self {
            Kept::Alone { holders, .. } => {
                let held = holders.lock().expect("holders");
                let named: BTreeSet<_> = held
                    .values()
                    .map(|h| (h.document.clone(), h.key.clone()))
                    .collect();
                Ok(named.into_iter().collect())
            }
            Kept::Beside(store) => store.every_render_unit(),
        }
    }

    /// `(unit's key, document)` for all that the units `keys` hold.
    fn held_by(&self, keys: &[&str]) -> Result<Vec<(String, String)>> {
        match self {
            Kept::Alone { .. } => {
                let keys: HashSet<&str> = keys.iter().copied().collect();
                let held = self.everything()?.into_iter();
                Ok(held
                    .filter(|(_, key)| keys.contains(key.as_str()))
                    .map(|(document, key)| (key, document))
                    .collect())
            }
            Kept::Beside(store) => store.documents_for_render_units(keys),
        }
    }

    pub fn remove(&self, documents: &[String]) -> Result<()> {
        match self {
            Kept::Alone { holders, .. } => {
                let gone: HashSet<&String> = documents.iter().collect();
                let mut held = holders.lock().expect("holders");
                held.retain(|_, h| !gone.contains(&h.document));
                Ok(())
            }
            Kept::Beside(store) => store.remove_documents(documents),
        }
    }

    /// Store `emitted`, or, where there is no store, hand it back.
    fn put(&self, emitted: Vec<Emitted>) -> Result<Vec<Emitted>> {
        match self {
            Kept::Alone { holders, .. } => {
                let mut held = holders.lock().expect("holders");
                for e in &emitted {
                    let holder = Holder {
                        document: e.owner().to_string(),
                        key: e.render_unit_key().unwrap_or_default().to_string(),
                    };
                    held.extend(claimed(e).map(|u| (u.to_string(), holder.clone())));
                }
                Ok(emitted)
            }
            Kept::Beside(store) => {
                let mut page = EmittedPage::default();
                for e in emitted {
                    page.push(store, e)?;
                }
                page.write(store)?;
                Ok(Vec::new())
            }
        }
    }
}

/// What a unit's documents are stored under.
pub(crate) fn key(function: &str, unit: &str) -> String {
    format!("{function} {unit}")
}

/// The function of `source`, by position, and the unit that `key` names;
/// none for the key of anything else, such as an earlier build's.
pub(crate) fn of_key<'k>(source: &Source, key: &'k str) -> Option<(usize, &'k str)> {
    let (name, unit) = key.split_once(' ')?;
    let position = source.functions.iter().position(|f| f.name() == name)?;
    Some((position, unit))
}

/// The uuid of every node `e` is or holds.
fn claimed(e: &Emitted) -> impl Iterator<Item = &str> {
    let rows = match e {
        Emitted::Document(md) => md.rows.as_slice(),
        Emitted::Node(_) => &[],
    };
    let within = rows
        .iter()
        .map(|r| r.uuid.as_str())
        .filter(|u| *u != e.owner());
    std::iter::once(e.owner()).chain(within)
}

/// What a batch did to the documents.
#[derive(Default)]
pub(crate) struct Settled {
    pub documents: usize,
    pub nodes: usize,
    pub removed: usize,
    /// What was emitted, where no store keeps it.
    pub emitted: Vec<Emitted>,
    /// Units, by function and name, that lost a uuid to one of these.
    pub outranked: Vec<(usize, String)>,
}

/// Store what `built`, units of function `position` in order of name,
/// emitted, and take away what they no longer do. A unit that failed, or
/// that emitted a document no store would take, keeps what it had, marked.
pub(crate) fn settle(
    kept: &Kept<'_>,
    source: &Source,
    position: usize,
    built: &mut [Built],
) -> Result<Settled> {
    let name = source.functions[position].name();
    let mut out = Settled::default();
    let mut emitted: Vec<(usize, Emitted)> = Vec::new();
    for (i, b) in built.iter_mut().enumerate() {
        let Ok(output) = &mut b.outcome else { continue };
        let mut own = std::mem::take(&mut output.emitted);
        let unsound = own.iter().find_map(|e| match e {
            Emitted::Document(md) => is_sound(md).err(),
            Emitted::Node(_) => None,
        });
        if let Some(why) = unsound {
            b.outcome = Err(why);
            continue;
        }
        for e in &mut own {
            match e {
                Emitted::Document(md) => md.render_unit_key = Some(key(name, &b.unit)),
                Emitted::Node(n) => n.render_unit_key = key(name, &b.unit),
            }
        }
        emitted.extend(own.into_iter().map(|e| (i, e)));
    }

    let in_batch: HashMap<String, usize> = built
        .iter()
        .enumerate()
        .map(|(i, b)| (key(name, &b.unit), i))
        .collect();
    let uuids: BTreeSet<&str> = emitted.iter().flat_map(|(_, e)| claimed(e)).collect();
    let holders = kept.holders(&uuids.into_iter().collect::<Vec<_>>())?;
    let comes_first =
        |h: &Holder, unit: &str| of_key(source, &h.key).is_some_and(|held| held < (position, unit));
    let mut taken: HashSet<String> = HashSet::new();
    let mut accepted: Vec<Emitted> = Vec::new();
    let mut gone: BTreeSet<String> = BTreeSet::new();
    let mut outranked: BTreeSet<(usize, String)> = BTreeSet::new();
    for (i, e) in emitted {
        let unit = built[i].unit.clone();
        let lost: Vec<String> = claimed(&e)
            .filter(|u| {
                taken.contains(*u)
                    || holders.get(*u).is_some_and(|h| match in_batch.get(&h.key) {
                        Some(j) => built[*j].outcome.is_err() && comes_first(h, &unit),
                        None => comes_first(h, &unit),
                    })
            })
            .map(str::to_string)
            .collect();
        if !lost.is_empty() {
            for uuid in lost {
                built[i]
                    .problems
                    .push(already_held(&source.source_id, name, &unit, &e, &uuid));
                built[i].reads.insert(Read {
                    table: NODE.0,
                    column: NODE.1,
                    value: uuid,
                });
            }
            continue;
        }
        for uuid in claimed(&e) {
            taken.insert(uuid.to_string());
            let Some(h) = holders.get(uuid) else { continue };
            if h.document != e.owner() {
                gone.insert(h.document.clone());
            }
            if !in_batch.contains_key(&h.key) {
                let loser = of_key(source, &h.key);
                outranked.extend(loser.map(|(p, unit)| (p, unit.to_string())));
            }
        }
        accepted.push(e);
    }

    let kept_owners: HashSet<&str> = accepted.iter().map(Emitted::owner).collect();
    let keys: Vec<&str> = in_batch.keys().map(String::as_str).collect();
    let mut failed_holding: BTreeSet<usize> = BTreeSet::new();
    let mut marks: Vec<ProblemRow> = Vec::new();
    for (key, document) in kept.held_by(&keys)? {
        let i = in_batch[&key];
        match &built[i].outcome {
            Ok(_) if !kept_owners.contains(document.as_str()) => {
                out.removed += 1;
                gone.insert(document);
            }
            Ok(_) => {}
            Err(_) if gone.contains(&document) || kept_owners.contains(document.as_str()) => {}
            Err(why) => {
                failed_holding.insert(i);
                let why = format!("{why:#}");
                marks.push(document_failed(&source.source_id, &document, &why));
            }
        }
    }
    for (i, b) in built.iter_mut().enumerate() {
        if let Err(why) = &b.outcome {
            if !failed_holding.contains(&i) {
                let problem = Problem::record(Reason::RenderFailed, &format!("{why:#}"));
                b.problems
                    .push(about_unit(&source.source_id, name, &b.unit, problem));
            }
        }
    }

    kept.remove(&gone.into_iter().collect::<Vec<_>>())?;
    out.documents = accepted
        .iter()
        .filter(|e| matches!(e, Emitted::Document(_)))
        .count();
    out.nodes = accepted.len() - out.documents;
    out.emitted = kept
        .put(accepted)
        .with_context(|| format!("store what {name} emitted"))?;
    if let (Kept::Beside(store), false) = (kept, marks.is_empty()) {
        store
            .keep_documents(&marks)
            .context("say why failed units kept their documents")?;
    }
    out.outranked = outranked.into_iter().collect();
    Ok(out)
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

fn already_held(
    source_id: &str,
    function: &str,
    unit: &str,
    e: &Emitted,
    uuid: &str,
) -> ProblemRow {
    let what = format!(
        "{} is left out: its id {uuid} is already another record's",
        e.owner()
    );
    // Not filed under the node that has the id, which may go while this
    // stands.
    let problem = Problem::explained(Reason::Ignored, None, &what).about(uuid);
    about_unit(source_id, function, unit, problem)
}
