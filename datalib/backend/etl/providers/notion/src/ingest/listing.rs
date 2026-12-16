//! The listings. `POST /v1/search`, newest edit first, lists the
//! workspace, and the stretch of edit times a walk has read is a
//! `coverage` span. In whole-workspace mode a result is the whole page
//! object, so the listing's rows are the content. In roots mode the
//! first sync walks down from the roots instead (`walk`) and covers
//! everything up to the newest edit it began at; from then on the same
//! search places each newer edit in `tree` and lists its stamp in
//! `listed_pages`. The pages under a root are then fetched one
//! `GET /v1/pages/{id}` at a time (the objects loop in `mod.rs`, and
//! `roots_round` for a root nothing placed). Either way a page object
//! lands held at its `last_edited_time`, and that stamp is what its body
//! and its comments are owed against.
//!
//! The same search with `filter: {in_trash: true}` lists Notion's trash,
//! which the search above never shows, and says which held pages are in
//! it (`trash_pass`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use datalib_etl::doltlite_raw as dr;
use datalib_etl_web::coverage::{self, Span};
use datalib_etl_web::owed::{self, Held, Listed};
use datalib_time::IsoOffsetTimestamp;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::db::{PageUpsert, TreeUpsert};
use super::fetchers::LeftTrashPages;
use super::official::NotionOfficialError;
use super::schema_raw::PAGES;
use super::{run_over, Ctx, FetchSummary};

/// The `coverage` scope of the whole-workspace search walk. One
/// workspace per source, so one of them.
pub const SEARCH_SCOPE: &str = "search";

/// The `coverage` scope of roots mode's walk. Its own, so a store that
/// changes mode lists what the other mode never wrote.
pub const ROOTS_SCOPE: &str = "roots";

/// What a search walk stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// Every page object, as the mirror's content.
    Workspace,
    /// Where each page and database sits, and each page's stamp, for
    /// roots mode to choose from.
    Roots,
}

impl Listing {
    fn scope(self) -> &'static str {
        match self {
            Listing::Workspace => SEARCH_SCOPE,
            Listing::Roots => ROOTS_SCOPE,
        }
    }
}

/// A span's ends are Notion stamps (`2026-09-01T00:00:00.000Z`), which
/// sort as text. These sort below and above every one of them.
const START_OF_TIME: &str = "";
const END_OF_TIME: &str = "~";

/// Where a search walk stops: the first result edited before this ends
/// it, and every result edited at or after it is listed. `None` walks
/// to the end of the workspace. The point is the bottom of the lowest
/// gap in what is held, since search cannot skip what is covered to
/// reach what is not; the refresh window lowers it so a page shared
/// late, whose edit time is already covered, is listed once more.
pub fn search_stops_at(held: &[Span], full: bool, refresh_floor: Option<&str>) -> Option<String> {
    if full {
        return None;
    }
    let gaps = coverage::gaps(&Span::new(START_OF_TIME, END_OF_TIME), held);
    let lowest = gaps.first()?;
    if lowest.lo == START_OF_TIME {
        return None;
    }
    let at = lowest.lo.as_str();
    Some(match refresh_floor {
        Some(floor) if floor < at => floor.to_string(),
        _ => at.to_string(),
    })
}

/// Whether a roots run walks down from its roots before the search:
/// when what the store has covered does not reach the beginning, which
/// is a first sync, a reset, a walk that did not finish, or `full`.
/// Otherwise the search alone lists what changed.
pub fn walks_down(held: &[Span], full: bool) -> bool {
    full || coverage::gaps(&Span::new(START_OF_TIME, END_OF_TIME), held)
        .first()
        .is_some_and(|gap| gap.lo == START_OF_TIME)
}

/// `days` before the newest edit the store has looked at, as a Notion
/// stamp; `None` when nothing is held or the stamp will not parse.
pub fn refresh_floor(held: &[Span], days: u32) -> Option<String> {
    let top = coverage::merged(held.to_vec()).pop()?;
    let hi = datalib_time::parse_strict(&top.hi).ok()?.timestamp();
    let floor = hi
        .checked_sub(SignedDuration::from_hours(24 * i64::from(days)))
        .unwrap_or(Timestamp::MIN);
    Some(IsoOffsetTimestamp::from_timestamp(floor).to_rfc9557_millis())
}

/// How one page of search results ended the walk, if it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// A result older than the stop was met: the stretch down to the
    /// stop is read whole.
    AtStop,
    /// The last page: the stretch down to the beginning is read whole.
    AtEnd,
    /// `max_pages`, or a page of results that would not come: only the
    /// results read are covered.
    CutShort,
}

/// What one page of search results listed.
#[derive(Debug, Default)]
struct ResultsPage {
    rows: Vec<PageUpsert>,
    /// The databases the data-source results describe.
    databases: Vec<TreeUpsert>,
    /// The stamps of every result read, pages and containers alike.
    newest: Option<String>,
    oldest: Option<String>,
    end: Option<Ended>,
}

/// Reads one page of results: the page objects at or after `stop_at`,
/// stopping at the first older one, and at `cap` listed in all.
fn read_results(
    results: &[Value],
    stop_at: Option<&str>,
    listed_so_far: usize,
    cap: Option<usize>,
) -> ResultsPage {
    let mut page = ResultsPage::default();
    for r in results {
        let edited = r.get("last_edited_time").and_then(Value::as_str);
        if let Some(e) = edited {
            page.newest.get_or_insert_with(|| e.to_string());
        }
        if let (Some(e), Some(at)) = (edited, stop_at) {
            if e < at {
                page.end = Some(Ended::AtStop);
                return page;
            }
        }
        if let Some(e) = edited {
            page.oldest = Some(e.to_string());
        }
        match r.get("object").and_then(Value::as_str) {
            Some("page") => {}
            Some("data_source") => {
                page.databases.extend(TreeUpsert::from_data_source(r));
                continue;
            }
            _ => continue,
        }
        let Some(row) = PageUpsert::from_object(r) else {
            continue;
        };
        page.rows.push(row);
        if cap.is_some_and(|m| listed_so_far + page.rows.len() >= m) {
            page.end = Some(Ended::CutShort);
            return page;
        }
    }
    page
}

/// The span a walk that has read `[oldest, newest]` covers, given how
/// its last page ended.
fn covered(newest: &str, oldest: &str, end: Ended, stop_at: Option<&str>) -> Span {
    let lo = match (end, stop_at) {
        (Ended::AtStop, Some(at)) => at,
        (Ended::AtEnd, _) => START_OF_TIME,
        _ => oldest,
    };
    Span::new(lo, newest)
}

/// What storing a page of listed objects came to.
#[derive(Debug, Default, Clone, Copy)]
pub struct Stored {
    pub new: usize,
    pub updated: usize,
    pub skipped: usize,
}

/// The rows of `page` not already held at their stamp, and the count
/// of each kind. A page held at the stamp it is listed at is not
/// written: its payload carries a signed cover URL that differs on
/// every fetch, and rewriting it would make an unchanged page differ
/// from itself.
fn not_yet_held(rows: Vec<PageUpsert>, held: &HashMap<String, Held>) -> (Vec<PageUpsert>, Stored) {
    let mut stored = Stored::default();
    let keep: Vec<PageUpsert> = rows
        .into_iter()
        .filter(|r| match held.get(&r.id) {
            Some(h) if h.satisfies(&r.last_edited_time) => {
                stored.skipped += 1;
                false
            }
            Some(h) if h.fetched => {
                stored.updated += 1;
                true
            }
            _ => {
                stored.new += 1;
                true
            }
        })
        .collect();
    (keep, stored)
}

/// The page objects a page of trash-listing results names.
fn trashed_rows(results: &[Value]) -> Vec<PageUpsert> {
    results
        .iter()
        .filter(|r| r.get("object").and_then(Value::as_str) == Some("page"))
        .filter_map(PageUpsert::from_object)
        .filter(|r| r.in_trash)
        .collect()
}

/// Of `rows`, the ones the trash pass writes: a page the store holds, and
/// either has not got in the trash or holds at another stamp. A page the
/// store never held is not mirrored for being in the trash, and one it
/// already has there at this stamp is not written again, since its
/// payload may carry a signed URL that differs on every fetch.
fn trash_rows_to_write(
    rows: Vec<PageUpsert>,
    held: &HashMap<String, Held>,
    in_trash: &HashSet<&str>,
) -> Vec<PageUpsert> {
    rows.into_iter()
        .filter(|r| {
            held.get(&r.id).is_some_and(|h| {
                h.fetched && !(in_trash.contains(r.id.as_str()) && h.satisfies(&r.last_edited_time))
            })
        })
        .collect()
}

/// Of the pages the store had in the trash, the ones a complete listing
/// of the trash did not name. The listing is not enough to say what
/// became of them: a page restored and a page deleted for good both
/// leave it.
fn left_the_trash(in_trash: Vec<Listed>, listed: &HashSet<String>) -> Vec<Listed> {
    in_trash
        .into_iter()
        .filter(|l| !listed.contains(&l.key))
        .collect()
}

/// What the end of one page of a listing says to do next.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Page(String),
    End,
    /// `has_more` with no cursor, or no `has_more` at all: the listing
    /// cannot be called complete.
    Lost,
}

fn next_of(resp: &Value) -> Next {
    let cursor = resp.get("next_cursor").and_then(Value::as_str);
    match (resp.get("has_more").and_then(Value::as_bool), cursor) {
        (Some(false), _) => Next::End,
        (Some(true), Some(c)) => Next::Page(c.to_string()),
        _ => Next::Lost,
    }
}

impl Ctx<'_> {
    /// Writes page objects the store already holds, and in roots mode the
    /// stamps they were read at, so the page is not owed against the stamp
    /// `listed_pages` had before.
    pub(crate) async fn store_held_pages(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        rows: &[PageUpsert],
        listing: Listing,
    ) -> Result<()> {
        self.db.store_pages(tx, rows, self.found.now()).await?;
        if listing == Listing::Roots {
            self.db
                .store_listed_pages(tx, rows, self.found.now())
                .await?;
        }
        Ok(())
    }

    /// Reads Notion's whole trash and brings `pages.in_trash` into line
    /// with it (INGEST.md, "The trash"). It keeps no position: a page
    /// edited years ago can go into the trash today, so no stretch of edit
    /// times can be skipped. Only a listing read whole clears a flag.
    pub async fn trash_pass(&self, listing: Listing, s: &mut FetchSummary) -> Result<()> {
        let in_trash = self.db.pages_in_trash().await?;
        let expected: HashSet<&str> = in_trash.iter().map(|l| l.key.as_str()).collect();
        let mut listed: HashSet<String> = HashSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let resp = match self.client.search(cursor.as_deref(), true).await {
                Ok(resp) => resp,
                Err(_) if self.stop().requested() => return Ok(()),
                Err(e) if e.ends_the_run() => return Err(run_over(e)),
                Err(e) => {
                    self.found.listing(
                        "trash",
                        format!(
                            "the trash listing stopped after {} pages, so what the rest of the \
                             trash holds was not looked at: {e}",
                            listed.len()
                        ),
                    );
                    return Ok(());
                }
            };
            let results = resp.get("results").and_then(Value::as_array);
            let rows = trashed_rows(results.map_or(&[], Vec::as_slice));
            listed.extend(rows.iter().map(|r| r.id.clone()));
            let held =
                owed::held_versions(self.db.pool(), PAGES, rows.iter().map(|r| r.id.as_str()))
                    .await?;
            let rows = trash_rows_to_write(rows, &held, &expected);
            if !rows.is_empty() {
                let mut tx = self.db.pool().begin().await?;
                self.store_held_pages(&mut tx, &rows, listing).await?;
                tx.commit().await?;
                self.wrote(rows.len() as u64).await;
                s.trashed_pages += rows.len();
            }
            match next_of(&resp) {
                Next::Page(c) if results.is_some() => cursor = Some(c),
                Next::End if results.is_some() => break,
                _ => {
                    self.found.listing(
                        "trash",
                        format!(
                            "the trash listing stopped after {} pages on an answer it could not \
                             follow, so what the rest of the trash holds was not looked at",
                            listed.len()
                        ),
                    );
                    return Ok(());
                }
            }
        }
        let left = left_the_trash(in_trash, &listed);
        if left.is_empty() {
            return Ok(());
        }
        let f = LeftTrashPages {
            ctx: self,
            listing,
            restored: AtomicUsize::new(0),
        };
        self.drain(PAGES, left, &f, 50, 0).await?;
        s.restored_pages += f.restored.load(Ordering::Relaxed);
        Ok(())
    }

    /// Stores the objects of `rows` not held at their stamp, and the
    /// `databases` the same results described, with `span` covered, in
    /// one transaction.
    async fn store_listed(
        &self,
        rows: Vec<PageUpsert>,
        databases: &[TreeUpsert],
        span: Option<Span>,
    ) -> Result<Stored> {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let held = owed::held_versions(self.db.pool(), PAGES, ids).await?;
        let (rows, stored) = not_yet_held(rows, &held);
        let mut tx = self.db.pool().begin().await?;
        self.db
            .store_pages(&mut tx, &rows, self.found.now())
            .await?;
        self.db
            .store_tree(&mut tx, databases, self.found.now())
            .await?;
        if let Some(span) = span {
            coverage::cover(&mut tx, SEARCH_SCOPE, span).await?;
        }
        tx.commit().await?;
        self.wrote(rows.len() as u64).await;
        self.expect_bodies_and_comments(rows.len() as u64);
        Ok(stored)
    }

    /// Places the pages and `databases` of one page of results in the
    /// tree and lists each page's stamp, with `span` covered, in one
    /// transaction.
    async fn store_placed(
        &self,
        rows: &[PageUpsert],
        databases: &[TreeUpsert],
        span: Option<Span>,
    ) -> Result<()> {
        let mut tx = self.db.pool().begin().await?;
        self.db
            .store_listed_pages(&mut tx, rows, self.found.now())
            .await?;
        self.db
            .store_tree(&mut tx, databases, self.found.now())
            .await?;
        if let Some(span) = span {
            coverage::cover(&mut tx, ROOTS_SCOPE, span).await?;
        }
        tx.commit().await?;
        self.wrote((rows.len() + databases.len()) as u64).await;
        Ok(())
    }

    /// The newest edit in the workspace, by Notion's clock: the first
    /// result of the search. Read before a walk down, every edit after
    /// it is the search's to list. `None` for an empty workspace. Fails
    /// as the first page of a search walk does.
    pub async fn newest_edit(&self) -> Result<Option<String>> {
        let resp = match self.client.search(None, false).await {
            Ok(resp) => resp,
            Err(e) if e.ends_the_run() => return Err(run_over(e)),
            Err(e) => return Err(anyhow::Error::new(e).context("notion search")),
        };
        Ok(resp
            .get("results")
            .and_then(Value::as_array)
            .and_then(|r| r.first())
            .and_then(|r| r.get("last_edited_time"))
            .and_then(Value::as_str)
            .map(String::from))
    }

    /// A walk down that listed everything under the roots has seen every
    /// page under them edited at or before `top`.
    pub async fn cover_walked(&self, top: &str) -> Result<()> {
        let mut tx = self.db.pool().begin().await?;
        coverage::cover(&mut tx, ROOTS_SCOPE, Span::new(START_OF_TIME, top)).await?;
        tx.commit().await?;
        self.wrote(1).await;
        Ok(())
    }

    /// Walks the search newest-first down to where what `listing` holds
    /// begins, storing each page of results as it comes. Fails only when
    /// the first page of results does; a later page that fails ends the
    /// walk with what it read, as a `listing:search` row.
    pub async fn search_walk(&self, listing: Listing, s: &mut FetchSummary) -> Result<()> {
        let held = coverage::held(self.db.pool(), listing.scope()).await?;
        let floor = match self.opts.refresh_window_days {
            0 => None,
            days => refresh_floor(&held, days),
        };
        // In roots mode a full sync is a walk down from the roots again,
        // which covers what the search would have re-read.
        let full = self.opts.full_sync && listing == Listing::Workspace;
        let stop_at = search_stops_at(&held, full, floor.as_deref());
        let cap = match listing {
            Listing::Workspace => self.opts.max_pages,
            Listing::Roots => None,
        };
        tracing::info!(
            event = "notion_search_pass",
            listing = ?listing,
            stops_at = stop_at.as_deref().unwrap_or("(the end of the workspace)"),
            "one pass of the search"
        );
        let mut cursor: Option<String> = None;
        let mut newest: Option<String> = None;
        let mut oldest: Option<String> = None;
        loop {
            let resp = match self.client.search(cursor.as_deref(), false).await {
                Ok(resp) => resp,
                Err(_) if self.stop().requested() => return Ok(()),
                Err(e) if e.ends_the_run() => return Err(run_over(e)),
                Err(e) if cursor.is_none() => {
                    return Err(anyhow::Error::new(e).context("notion search"))
                }
                Err(e) => {
                    self.found.listing(
                        "search",
                        format!(
                            "the search stopped after {} pages of the workspace, so older \
                             edits were not looked at: {e}",
                            s.listed
                        ),
                    );
                    return Ok(());
                }
            };
            let results = resp
                .get("results")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut page = read_results(&results, stop_at.as_deref(), s.listed, cap);
            let has_more = resp
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let next = resp
                .get("next_cursor")
                .and_then(Value::as_str)
                .map(String::from);
            if page.end.is_none() && (!has_more || next.is_none()) {
                page.end = Some(Ended::AtEnd);
            }
            if newest.is_none() {
                newest = page.newest.clone();
            }
            if page.oldest.is_some() {
                oldest = page.oldest.clone();
            }
            let span = match (&newest, &oldest, page.end) {
                (Some(hi), Some(lo), Some(end)) => Some(covered(hi, lo, end, stop_at.as_deref())),
                (Some(hi), Some(lo), None) => Some(Span::new(lo.as_str(), hi.as_str())),
                _ => None,
            };
            match listing {
                Listing::Workspace => {
                    s.listed += page.rows.len();
                    self.bar
                        .doing(&format!("search: {} pages listed", s.listed));
                    let stored = self.store_listed(page.rows, &page.databases, span).await?;
                    s.new_pages += stored.new;
                    s.upd_pages += stored.updated;
                    s.skipped_pages += stored.skipped;
                }
                Listing::Roots => {
                    s.placed += page.rows.len();
                    self.bar
                        .doing(&format!("search: {} pages placed", s.placed));
                    self.store_placed(&page.rows, &page.databases, span).await?;
                }
            }
            match page.end {
                Some(Ended::CutShort) => {
                    self.found.listing_cut_off(
                        "search",
                        format!(
                            "the search stopped at max_pages after {} pages, so older edits \
                             were not looked at; the next run lists them",
                            s.listed
                        ),
                    );
                    return Ok(());
                }
                Some(_) => return Ok(()),
                None => cursor = next,
            }
        }
    }

    /// One round of the roots walk: `GET /v1/pages/{id}` for each page
    /// of `frontier`, stored held at its stamp. Returns the ids whose
    /// object came, in frontier order; their stored bodies name the next
    /// round's frontier.
    pub async fn roots_round(
        &self,
        frontier: &[String],
        s: &mut FetchSummary,
    ) -> Result<Vec<String>> {
        let mut listed: Vec<String> = Vec::new();
        self.bar.expect(frontier.len() as u64);
        for (walked, pid) in frontier.iter().enumerate() {
            if self.stop().requested() {
                break;
            }
            if self.opts.max_pages.is_some_and(|m| s.listed >= m) {
                self.found.listing_cut_off(
                    "roots",
                    format!(
                        "the walk stopped at max_pages after {} pages, so the rest of the \
                         tree was not looked at",
                        s.listed
                    ),
                );
                // No run walks past the cap, so the rest is not owed.
                self.bar.forgo((frontier.len() - walked) as u64);
                break;
            }
            self.bar.doing(pid);
            let answer = self.client.get_page(pid).await;
            self.bar.did(1);
            match answer {
                Ok(obj) => {
                    let Some(row) = PageUpsert::from_object(&obj) else {
                        continue;
                    };
                    s.listed += 1;
                    let stored = self.store_listed(vec![row], &[], None).await?;
                    s.new_pages += stored.new;
                    s.upd_pages += stored.updated;
                    s.skipped_pages += stored.skipped;
                    listed.push(pid.clone());
                }
                Err(_) if self.stop().requested() => break,
                Err(e) if e.ends_the_run() => return Err(run_over(e)),
                // Deleted, or never shared with this credential: not
                // listed, and not failed.
                Err(e @ (NotionOfficialError::NotFound(_) | NotionOfficialError::Forbidden(_))) => {
                    self.unreadable.lock().unwrap().insert(pid.clone(), e);
                }
                Err(e) => {
                    let mut tx = self.db.pool().begin().await?;
                    dr::record_object_error(&mut tx, PAGES, pid, &e.to_string(), self.found.now())
                        .await?;
                    tx.commit().await?;
                    s.failed_pages += 1;
                }
            }
        }
        Ok(listed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(lo: &str, hi: &str) -> Span {
        Span::new(lo, hi)
    }

    const T1: &str = "2026-09-01T00:00:00.000Z";
    const T2: &str = "2026-09-02T00:00:00.000Z";
    const T3: &str = "2026-09-03T00:00:00.000Z";

    /// A first sync, and one whose first walk never reached the end,
    /// walk to the end; a complete one stops where what is held begins.
    #[test]
    fn the_walk_stops_at_the_bottom_of_the_lowest_gap() {
        assert_eq!(search_stops_at(&[], false, None), None);
        assert_eq!(search_stops_at(&[s(T2, T3)], false, None), None);
        assert_eq!(search_stops_at(&[s("", T2)], false, None), Some(T2.into()));
        assert_eq!(
            search_stops_at(&[s("", T1), s(T2, T3)], false, None),
            Some(T1.into()),
            "a walk cut short above left a gap below it"
        );
        assert_eq!(search_stops_at(&[s("", T2)], true, None), None);
    }

    /// A roots store walks down until a walk has covered the stretch
    /// from the beginning; after that the search alone keeps it current.
    #[test]
    fn a_roots_run_walks_down_until_the_beginning_is_covered() {
        assert!(walks_down(&[], false), "a first sync");
        assert!(
            walks_down(&[s(T2, T3)], false),
            "a walk that did not finish"
        );
        assert!(!walks_down(&[s("", T2)], false));
        assert!(!walks_down(&[s("", T1), s(T2, T3)], false));
        assert!(walks_down(&[s("", T2)], true), "full_sync walks again");
    }

    /// The refresh window reaches below what is held, never above it.
    #[test]
    fn the_refresh_window_lowers_the_stop() {
        assert_eq!(
            search_stops_at(&[s("", T2)], false, Some(T1)),
            Some(T1.into())
        );
        assert_eq!(
            search_stops_at(&[s("", T2)], false, Some(T3)),
            Some(T2.into())
        );
        assert_eq!(
            refresh_floor(&[s("", T3)], 2).as_deref(),
            Some(T1),
            "in Notion's own spelling"
        );
        assert_eq!(refresh_floor(&[], 2), None);
        // A window longer than the calendar reaches panicked in the
        // subtraction; its floor is below every stamp.
        let floor = refresh_floor(&[s("", T3)], u32::MAX).unwrap();
        assert!(floor.as_str() < T1, "{floor}");
    }

    fn page(id: &str, edited: &str) -> Value {
        serde_json::json!({"object": "page", "id": id, "last_edited_time": edited})
    }

    /// A result at the stop is listed; the first one below it ends the
    /// page. Notion stamps to the minute, so an equal stamp is a page
    /// edited in the same minute as the newest one the last run saw.
    #[test]
    fn a_result_at_the_stop_is_listed_and_one_below_it_ends_the_walk() {
        let results = [page("a", T3), page("b", T2), page("c", T1)];
        let read = read_results(&results, Some(T2), 0, None);
        let ids: Vec<&str> = read.rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(read.end, Some(Ended::AtStop));
        assert_eq!(
            covered(T3, T2, Ended::AtStop, Some(T2)),
            s(T2, T3),
            "down to the stop, which was already held"
        );
    }

    /// A data source in the results is read for its stamp and for its
    /// database's place in the tree, and is not listed as a page.
    #[test]
    fn a_data_source_places_its_database_and_is_not_listed() {
        let ds = serde_json::json!({
            "object": "data_source", "id": "d", "last_edited_time": T3,
            "title": [{"plain_text": "Crew "}, {"plain_text": "manifest"}],
            "parent": {"type": "database_id", "database_id": "db"},
            "database_parent": {"type": "page_id", "page_id": "bridge"},
        });
        let read = read_results(&[ds, page("a", T2)], None, 0, None);
        assert_eq!(read.rows.len(), 1);
        assert_eq!(read.newest.as_deref(), Some(T3));
        assert_eq!(read.oldest.as_deref(), Some(T2));
        assert_eq!(
            read.databases,
            [TreeUpsert {
                id: "db".into(),
                kind: crate::ingest::schema_raw::TreeKind::Database,
                title: Some("Crew manifest".into()),
                parent_type: Some("page_id".into()),
                parent_id: Some("bridge".into()),
            }]
        );
    }

    /// `max_pages` bounds what one run lists, and the span covers only
    /// what it read.
    #[test]
    fn max_pages_cuts_the_page_and_covers_what_was_read() {
        let results = [page("a", T3), page("b", T2), page("c", T1)];
        let read = read_results(&results, None, 0, Some(2));
        assert_eq!(read.rows.len(), 2);
        assert_eq!(read.end, Some(Ended::CutShort));
        assert_eq!(covered(T3, T2, Ended::CutShort, None), s(T2, T3));
        assert_eq!(covered(T3, T1, Ended::AtEnd, None), s("", T3));
    }

    fn trashed(id: &str, edited: &str) -> Value {
        let mut p = page(id, edited);
        p["in_trash"] = serde_json::json!(true);
        p
    }

    fn held_at(version: &str) -> Held {
        Held {
            fetched: true,
            version: Some(version.into()),
        }
    }

    /// The trash pass writes a held page new to the trash, or there at a
    /// new stamp. It leaves one already there alone, and does not mirror
    /// a page for being in the trash.
    #[test]
    fn the_trash_pass_writes_only_what_it_changes() {
        let rows = trashed_rows(&[
            trashed("newly", T1),
            trashed("moved", T2),
            trashed("known", T1),
            trashed("stranger", T1),
            trashed("stub", T1),
        ]);
        let held: HashMap<String, Held> = [
            ("newly".to_string(), held_at(T1)),
            ("moved".to_string(), held_at(T1)),
            ("known".to_string(), held_at(T1)),
            (
                "stub".to_string(),
                Held {
                    fetched: false,
                    version: None,
                },
            ),
        ]
        .into();
        let in_trash: HashSet<&str> = ["moved", "known"].into();
        let ids: Vec<String> = trash_rows_to_write(rows, &held, &in_trash)
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["newly", "moved"]);
    }

    /// A data source sits in the trash too, and a result that says it is
    /// not in the trash is no evidence that it is.
    #[test]
    fn the_trash_listing_reads_only_pages_in_the_trash() {
        let ds = serde_json::json!({"object": "data_source", "id": "d", "in_trash": true});
        let rows = trashed_rows(&[ds, page("live", T1), trashed("gone", T1)]);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["gone"]);
    }

    #[test]
    fn a_page_left_the_trash_when_a_complete_listing_does_not_name_it() {
        let in_trash = vec![Listed::new("a", Some(T1)), Listed::new("b", Some(T2))];
        let listed: HashSet<String> = ["a".to_string(), "c".to_string()].into();
        assert_eq!(
            left_the_trash(in_trash, &listed),
            [Listed::new("b", Some(T2))]
        );
    }

    /// A listing is complete only when Notion says `has_more: false`: a
    /// response with no cursor to follow must not read as the end, or a
    /// flag is asked about for nothing.
    #[test]
    fn only_has_more_false_ends_a_listing() {
        let next = |v: Value| next_of(&v);
        assert_eq!(
            next(serde_json::json!({"has_more": false, "next_cursor": null})),
            Next::End
        );
        assert_eq!(
            next(serde_json::json!({"has_more": true, "next_cursor": "c"})),
            Next::Page("c".into())
        );
        assert_eq!(
            next(serde_json::json!({"has_more": true, "next_cursor": null})),
            Next::Lost
        );
        assert_eq!(next(serde_json::json!({})), Next::Lost);
    }

    #[test]
    fn a_page_held_at_its_stamp_is_not_written_again() {
        let rows = vec![
            PageUpsert::from_object(&page("a", T3)).unwrap(),
            PageUpsert::from_object(&page("b", T2)).unwrap(),
            PageUpsert::from_object(&page("c", T1)).unwrap(),
        ];
        let held: HashMap<String, Held> = [
            (
                "a".to_string(),
                Held {
                    fetched: true,
                    version: Some(T3.into()),
                },
            ),
            (
                "b".to_string(),
                Held {
                    fetched: true,
                    version: Some(T1.into()),
                },
            ),
        ]
        .into();
        let (keep, stored) = not_yet_held(rows, &held);
        let ids: Vec<&str> = keep.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!((stored.new, stored.updated, stored.skipped), (1, 1, 1));
    }
}
