//! A feed whose every file holds the whole of its records — a Saved list,
//! a My Maps map, a Play Books book: each changed file is read and its
//! rows replace the ones it held; a file gone takes its rows with it.

use std::collections::{BTreeSet, HashSet};

use anyhow::{Context, Result};
use datalib_etl::bulk::bulk_upsert_in_tx;
use datalib_etl::download_problems::SkippedRecord;
use datalib_etl::prune;
use datalib_etl::run_problems::{self, RunProblems};
use datalib_etl_files::{file_changes_scan, file_checkpoint};
use datalib_problems::{Problem, Reason, Severity};

use super::db::RawDb;
use super::held::{self, HasPayload};

/// One such feed: its name, its product folder, and which files of it it
/// reads.
pub struct Feed {
    pub name: &'static str,
    pub dir: &'static str,
    pub reads: fn(&str) -> bool,
    /// Each folder in `dir` is a product of its own (`My Activity/Search`),
    /// so an export may hold some and leave out others.
    pub products_inside: bool,
}

impl Feed {
    fn scope(&self) -> String {
        format!("google_takeout/{}", self.name)
    }

    /// The product folder `rel` is in.
    fn product_of<'a>(&self, rel: &'a str) -> &'a str {
        let inside = match self.products_inside {
            true => rel.get(self.dir.len() + 1..).unwrap_or_default(),
            false => "",
        };
        match inside.split_once('/') {
            Some((product, _)) => &rel[..self.dir.len() + 1 + product.len()],
            None => &rel[..self.dir.len()],
        }
    }
}

/// A row that names the file it came from, in its `file` column.
pub trait FromFile: HasPayload {
    /// The index on the table's `file`, which a re-read file prunes by.
    const BY_FILE_INDEX: &'static str;
    fn file(&self) -> &str;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Counts {
    pub written: usize,
    pub removed: usize,
}

/// Read every changed file of `feed` with `parse`. A file that will not
/// read or parse is a `skipped:<feed>` row and is left unstamped, so the
/// next run reads it again; the rest of the feed lands.
pub async fn ingest<T: FromFile>(
    db: &RawDb,
    scan: &file_changes_scan::Listing,
    feed: &Feed,
    found: &RunProblems,
    parse: impl Fn(&file_changes_scan::ScannedFile, &[u8]) -> Result<Vec<T>>,
) -> Result<Counts> {
    let scope = feed.scope();
    let prev = file_checkpoint::load_cursor(db.pool(), &scope).await?;
    let changes = scan.changes_since(&prev, |rel| {
        file_changes_scan::is_under(rel, feed.dir) && (feed.reads)(rel)
    });
    let mut rows: Vec<T> = Vec::new();
    // Each file read, and whether its rows hold all of it.
    let mut read: Vec<(file_changes_scan::ScannedFile, bool)> = Vec::new();
    let mut skipped: Vec<SkippedRecord> = Vec::new();
    for &f in changes.to_read() {
        let file = match changes.read_if_changed_by_path(f).await {
            Ok(Some(file)) => Ok(file),
            Ok(None) => continue,
            Err(e) => Err(e.context(format!("read {}", super::shape::shape_rel(&f.rel)))),
        };
        let parsed = file.and_then(|file| {
            let parsed = run_problems::catching_panics(|| parse(&file.file, &file.bytes))?;
            let held = held::by_rows(&f.rel, &file.bytes, &parsed);
            Ok((file.file, held, parsed))
        });
        match parsed {
            Ok((file, held, r)) => {
                rows.extend(r);
                read.push((file, held));
            }
            Err(e) => skipped.push(SkippedRecord {
                entry: f.rel.clone(),
                severity: Severity::Error,
                problem: Problem::record(
                    Reason::Undeserializable,
                    &format!("{}: {}", super::shape::shape_rel(&f.rel), e.root_cause()),
                ),
            }),
        }
    }

    let now = found.now();
    let mut tx = db
        .pool()
        .begin()
        .await
        .with_context(|| format!("begin {scope} tx"))?;
    bulk_upsert_in_tx(&mut tx, &rows, now).await?;
    let mut counts = Counts {
        written: rows.len(),
        removed: 0,
    };
    for (f, held) in &read {
        let keep: HashSet<String> = rows
            .iter()
            .filter(|r| r.file() == f.rel)
            .map(|r| r.id().to_string())
            .collect();
        counts.removed += prune::prune_scope_in_tx(
            &mut tx,
            T::TABLE,
            prune::Scope::by(T::BY_FILE_INDEX, &[("file", &f.rel)]),
            &keep,
        )
        .await?
        .len();
        file_checkpoint::record_file(&mut tx, &scope, f, now).await?;
        held::record(&mut tx, f, *held, now).await?;
    }
    // A file that is gone takes its rows, unless the whole product is
    // missing: then it was left out of this export, not emptied.
    let read_rels: BTreeSet<&str> = read.iter().map(|(f, _)| f.rel.as_str()).collect();
    for rel in changes.gone_by_path(&read_rels) {
        if !file_changes_scan::is_under(rel, feed.dir)
            || !(feed.reads)(rel)
            || !scan.any_under(feed.product_of(rel))
        {
            continue;
        }
        counts.removed += prune::prune_scope_in_tx(
            &mut tx,
            T::TABLE,
            prune::Scope::by(T::BY_FILE_INDEX, &[("file", rel)]),
            &HashSet::new(),
        )
        .await?
        .len();
        file_checkpoint::delete_file_stamp(&mut tx, &scope, rel).await?;
    }
    tx.commit()
        .await
        .with_context(|| format!("commit {scope} tx"))?;
    found.skipped(feed.name, skipped);
    Ok(counts)
}

/// The `n`th time `key` has come up in one file, counted from 0, so two
/// entries that say the same thing keep two ids.
#[derive(Default)]
pub struct Occurrences(std::collections::HashMap<String, usize>);

impl Occurrences {
    pub fn next(&mut self, key: &str) -> usize {
        let n = self.0.entry(key.to_string()).or_default();
        let this = *n;
        *n += 1;
        this
    }
}
