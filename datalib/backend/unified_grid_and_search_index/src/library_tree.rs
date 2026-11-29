//! The Library tree as text, every level opened: each source that holds
//! places, then its places under it as `GET /places` lists them, one a
//! line, indented by depth, and under each place what opening it shows:
//! the threads, documents and photos `at:<place>` finds there, held or
//! filed. A message is its thread's, so it is not listed apart; a place
//! below it is a line of its own, and a place that is also a document is
//! not listed inside itself. What a
//! person sees with the whole tree expanded, for a golden.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use datalib_core::repo::RepoError;

use crate::places::{Key, Parent, Place};
use crate::query::parse_query;
use crate::repo::IndexRepo;

/// Places read at once; a level longer than this is read a page at a time.
const PAGE: usize = 1_000;

/// What each place's line is followed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contents {
    /// Every item in it, one a line, by kind and name, for a fixture.
    Named,
    /// How many items of each kind, on its own line, for a real library,
    /// whose mailbox would otherwise be a line per thread.
    Counted,
}

pub async fn text(repo: &impl IndexRepo, contents: Contents) -> Result<String, RepoError> {
    let mut out = String::new();
    let mut sources = repo.sources_with_places().await?;
    sources.sort();
    for source in sources {
        writeln!(out, "{source}").unwrap();
        level(repo, &Parent::SourceTop(source), 1, contents, &mut out).await?;
    }
    Ok(out)
}

async fn level(
    repo: &impl IndexRepo,
    parent: &Parent,
    depth: usize,
    contents: Contents,
    out: &mut String,
) -> Result<(), RepoError> {
    let indent = "  ".repeat(depth);
    let mut after = Key::default();
    loop {
        let page = repo.places(parent, &after, PAGE).await?;
        for place in &page.places {
            let name = place.name.as_deref().unwrap_or("(no name)");
            let document = if place.markdown_uuid.is_some() {
                " · document"
            } else {
                ""
            };
            writeln!(out, "{indent}{name}  [{}]{document}", place.kind).unwrap();
            let below: BTreeSet<String> = if place.places_below {
                every_place_in(repo, &Parent::Node(place.uuid.clone())).await?
            } else {
                BTreeSet::new()
            };
            let items = items_at(repo, place, &below).await?;
            match contents {
                Contents::Named => {
                    for (kind, name) in &items {
                        writeln!(out, "{indent}  - {name}  ({kind})").unwrap();
                    }
                }
                Contents::Counted if !items.is_empty() => {
                    let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
                    for (kind, _) in &items {
                        *by_kind.entry(kind).or_default() += 1;
                    }
                    let counts: Vec<String> =
                        by_kind.iter().map(|(k, n)| format!("{n} {k}")).collect();
                    writeln!(out, "{indent}  - {}", counts.join(", ")).unwrap();
                }
                Contents::Counted => {}
            }
            if place.places_below {
                Box::pin(level(
                    repo,
                    &Parent::Node(place.uuid.clone()),
                    depth + 1,
                    contents,
                    out,
                ))
                .await?;
            }
        }
        match page.after {
            Some(next) => after = next,
            None => return Ok(()),
        }
    }
}

/// The places directly in `parent`, by uuid.
async fn every_place_in(
    repo: &impl IndexRepo,
    parent: &Parent,
) -> Result<BTreeSet<String>, RepoError> {
    let mut out = BTreeSet::new();
    let mut after = Key::default();
    loop {
        let page = repo.places(parent, &after, PAGE).await?;
        out.extend(page.places.iter().map(|p| p.uuid.clone()));
        match page.after {
            Some(next) => after = next,
            None => return Ok(out),
        }
    }
}

/// What `at:<place>` finds, one item per thread, document or photo it
/// belongs to, as `(kind, name)` in order; the place's own document and
/// the places in it (`below`) are none.
async fn items_at(
    repo: &impl IndexRepo,
    place: &Place,
    below: &BTreeSet<String>,
) -> Result<BTreeSet<(String, String)>, RepoError> {
    let found = repo
        .ordered_uuids(&parse_query(&format!("at:{}", place.uuid)), &[], &[])
        .await?
        .uuids;
    let rows = repo.rows_by_uuids(&found).await?;
    let conversations: Vec<String> = rows
        .iter()
        .map(|r| r.conversation_uuid.clone())
        .filter(|c| *c != place.uuid && !below.contains(c))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let items = repo.rows_by_uuids(&conversations).await?;
    let named: BTreeSet<String> = items.iter().map(|r| r.uuid.clone()).collect();
    let mut out: BTreeSet<(String, String)> = items
        .into_iter()
        .map(|r| {
            let name = if r.conversation_name.is_empty() {
                "(no name)".to_string()
            } else {
                r.conversation_name
            };
            (r.kind, name)
        })
        .collect();
    for missing in conversations.iter().filter(|c| !named.contains(*c)) {
        out.insert(("(no row)".to_string(), missing.clone()));
    }
    Ok(out)
}
