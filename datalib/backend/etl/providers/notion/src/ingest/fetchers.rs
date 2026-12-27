//! What each loop fetches and how a flush of it is stored, one
//! [`Fetcher`] per kind: in roots mode a page's object; a page that left
//! the trash; a page's body, an attachment's bytes, a page's comments
//! listed whole, a commented block, a parent in the tree, a user. Each is one request
//! per record; the loop (`datalib_etl_web::owed`) owns the stop, the
//! failure budget, the flush and what each outcome means for the
//! record's sidecar.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::blob_cas::CasInsert;
use datalib_etl_web::http::{latchkey_curl, HttpError, HttpRequest, HttpService};
use datalib_etl_web::owed::{BatchError, Fetched, Fetcher, Listed, Outcome};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};

use super::db::{
    CommentAnchorUpsert, CommentUpsert, KnownUser, PageMarkdownUpsert, PageUpsert, Placed,
    TreeUpsert,
};
use super::listing::Listing;
use super::official::NotionOfficialError;
use super::schema_raw::{split_edge_key, TreeKind};
use super::{markdown, run_over, slots, Ctx};

/// Follow-up requests for one body's holes. An `alt`-less hole is a
/// subtree the response was too large to inline, asked for as markdown,
/// and what comes back goes where the hole was. An `alt`-bearing one is a
/// block type markdown cannot express, asked for as a block, since as
/// markdown it returns a stub carrying the same id. The cap bounds the
/// pass so a single pathological page (one measured page wanted ~1,385 of
/// these) cannot dominate a run.
pub const MAX_HOLE_FOLLOWUPS: usize = 64;

/// The credential may not read comments: an integration without the
/// capability. One row for the run, and no page the worse for it.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CommentsForbidden(pub String);

/// What a request of one record came to, before the loop's outcomes: an
/// error here is the run's to decide on, not the record's.
fn outcome<T>(
    ctx: &Ctx<'_>,
    answer: Result<Outcome<T>, NotionOfficialError>,
) -> Result<Outcome<T>, BatchError> {
    match answer {
        Ok(outcome) => Ok(outcome),
        Err(e) if e.ends_the_run() => Err(BatchError::Abort(run_over(e))),
        // The transport refuses every request once a stop is asked for;
        // the record is the next run's.
        Err(e) if ctx.stop().requested() => Err(BatchError::Batch(e.into())),
        Err(e) => Ok(Outcome::Failed(e.to_string())),
    }
}

// ── roots mode: page objects ───────────────────────────────────────────

/// The objects of the pages a roots-mode run mirrors. A page Notion has
/// not got, or will not show, is gone: the store keeps what it had.
pub(crate) struct Objects<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    /// The pages the store held an object for before this loop.
    pub(crate) had: HashSet<String>,
    pub(crate) new: AtomicUsize,
    pub(crate) updated: AtomicUsize,
}

#[async_trait]
impl Fetcher<PageUpsert> for Objects<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<PageUpsert>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            self.ctx.bar.doing(&listed.key);
            let answer = match self.ctx.client.get_page(&listed.key).await {
                Ok(obj) => Ok(match PageUpsert::from_object(&obj) {
                    Some(row) => {
                        // Its body and comments join the queue before
                        // this object is counted done, so the queue
                        // never reads empty with them still to come.
                        self.ctx.expect_bodies_and_comments(1);
                        Outcome::Got(row)
                    }
                    None => Outcome::Failed("the page object has no id".into()),
                }),
                Err(NotionOfficialError::NotFound(_) | NotionOfficialError::Forbidden(_)) => {
                    Ok(Outcome::Gone)
                }
                Err(e) => Err(e),
            };
            out.push(Fetched {
                outcome: outcome(self.ctx, answer)?,
                listed,
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<PageUpsert>],
    ) -> Result<()> {
        let rows: Vec<PageUpsert> = batch
            .iter()
            .filter_map(|f| match &f.outcome {
                Outcome::Got(row) | Outcome::Unusable(row, ..) => Some(row.clone()),
                _ => None,
            })
            .collect();
        self.ctx
            .db
            .store_pages(tx, &rows, self.ctx.found.now())
            .await?;
        for row in &rows {
            let count = if self.had.contains(&row.id) {
                &self.updated
            } else {
                &self.new
            };
            count.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

// ── pages a complete trash listing left out ────────────────────────────

/// What asking for a page the trash listing left out came to.
pub enum LeftTrash {
    /// Its object: out of the trash, or in it at a new stamp.
    Object(PageUpsert),
    /// In the trash at the stamp the store holds: the listing has not
    /// caught up, and there is nothing to write.
    StillThere,
    /// Notion no longer shows it: deleted for good, or no longer shared.
    Unseen,
}

/// Each page the store has in the trash that a complete trash listing
/// left out. Only the page's own object can say which way it went.
pub(crate) struct LeftTrashPages<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    pub(crate) listing: Listing,
    pub(crate) restored: AtomicUsize,
}

#[async_trait]
impl Fetcher<LeftTrash> for LeftTrashPages<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<LeftTrash>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            self.ctx.bar.doing(&listed.key);
            let (held_at, answer) = match self.ctx.client.get_page(&listed.key).await {
                Ok(obj) => match PageUpsert::from_object(&obj) {
                    Some(row) if row.in_trash && row.last_edited_time == listed.version => {
                        (listed.version, Ok(Outcome::Got(LeftTrash::StillThere)))
                    }
                    // Held at the stamp the object carries, which may
                    // have moved since the store last saw the page.
                    Some(row) => (
                        row.last_edited_time.clone(),
                        Ok(Outcome::Got(LeftTrash::Object(row))),
                    ),
                    None => (
                        listed.version,
                        Ok(Outcome::Failed("the page object has no id".into())),
                    ),
                },
                Err(NotionOfficialError::NotFound(_) | NotionOfficialError::Forbidden(_)) => {
                    (listed.version, Ok(Outcome::Got(LeftTrash::Unseen)))
                }
                Err(e) => (listed.version, Err(e)),
            };
            out.push(Fetched {
                outcome: outcome(self.ctx, answer)?,
                listed: Listed {
                    key: listed.key,
                    version: held_at,
                },
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<LeftTrash>],
    ) -> Result<()> {
        let mut rows: Vec<PageUpsert> = Vec::new();
        for f in batch {
            match &f.outcome {
                Outcome::Got(LeftTrash::Object(row)) => rows.push(row.clone()),
                Outcome::Got(LeftTrash::Unseen) => {
                    self.ctx.db.no_longer_in_trash(tx, &f.listed.key).await?
                }
                _ => {}
            }
        }
        self.ctx.store_held_pages(tx, &rows, self.listing).await?;
        let restored = rows.iter().filter(|r| !r.in_trash).count();
        self.restored.fetch_add(restored, Ordering::Relaxed);
        Ok(())
    }
}

// ── bodies ─────────────────────────────────────────────────────────────

/// A page's body as `page_markdown` stores it, and what it lists.
pub struct Body {
    row: PageMarkdownUpsert,
    /// The attachment slots the body names, each an edge to list.
    slots: Vec<String>,
    /// Whether every subtree the response left out was fetched: an
    /// incomplete body may be missing links, so its old edges stand.
    complete: bool,
}

pub(crate) struct Bodies<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    /// The databases the tree places, by id, with their titles: a hole
    /// that is one of them is linked, not fetched, since Notion answers
    /// a database asked for as a page with a 400.
    pub(crate) databases: HashMap<String, Option<String>>,
}

#[async_trait]
impl Fetcher<Body> for Bodies<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<Body>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let answer = self.one(&listed.key).await;
            out.push(Fetched {
                outcome: outcome(self.ctx, answer)?,
                listed,
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Body>],
    ) -> Result<()> {
        for f in batch {
            if let Outcome::Got(body) | Outcome::Unusable(body, ..) = &f.outcome {
                self.ctx
                    .db
                    .store_body(tx, &body.row, &body.slots, body.complete)
                    .await?;
            }
        }
        Ok(())
    }

    fn weight(&self, body: &Body) -> usize {
        body.row.markdown.len()
    }
}

impl Bodies<'_> {
    /// A page's body as Notion has it now, its holes followed and its
    /// signed URLs kept for the attachment loop. `None` for a 404.
    async fn read(
        &self,
        pid: &str,
    ) -> Result<Option<(markdown::PageBody, Holes)>, NotionOfficialError> {
        let resp = match self.ctx.client.get_page_markdown(pid).await {
            Ok(resp) => resp,
            Err(NotionOfficialError::NotFound(_)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut body = markdown::parse(&resp);
        let holes = self.fill_holes(&mut body).await?;
        let links = SignedLinks::of(&body);
        let mut signed = self.ctx.signed.lock().unwrap();
        signed.insert(pid.to_string(), links);
        Ok(Some((body, holes)))
    }

    /// One page's body, its signed URLs reduced to slots. A 404 is
    /// an empty body, held: Notion answers it for a page deleted or no
    /// longer shared, and the page is asked again only once it is edited.
    async fn one(&self, pid: &str) -> Result<Outcome<Body>, NotionOfficialError> {
        let ctx = self.ctx;
        let Some((body, holes)) = self.read(pid).await? else {
            return Ok(Outcome::Got(Body {
                row: PageMarkdownUpsert {
                    id: pid.to_string(),
                    ..Default::default()
                },
                slots: Vec::new(),
                complete: true,
            }));
        };
        if let Some((block, e)) = holes.failed.first() {
            return Ok(Outcome::Failed(format!(
                "{} hole(s) did not fetch, so the body is incomplete; \
                 first: block {block}: {e}",
                holes.failed.len()
            )));
        }
        let permanent = body.permanent_holes();
        if !permanent.is_empty() {
            tracing::debug!(
                event = "notion_unrepresentable_blocks",
                page = pid,
                count = permanent.len(),
                "page contains block types markdown cannot express"
            );
        }
        let (stable, slots) = slots::rewrite(&body.markdown);
        let unresolved: Vec<&str> = body
            .unresolved
            .iter()
            .map(|u| u.block_id.as_str())
            .collect();
        if stable.is_empty() {
            ctx.counts.empty_bodies.fetch_add(1, Ordering::Relaxed);
        }
        let fetched = Body {
            row: PageMarkdownUpsert {
                id: pid.to_string(),
                markdown: stable,
                truncated: body.truncated,
                unresolved_block_ids: (!unresolved.is_empty())
                    .then(|| serde_json::to_string(&unresolved).unwrap_or_default()),
            },
            slots,
            complete: !body.is_missing_text(),
        };
        if let Some(wanted) = holes.over_cap {
            ctx.counts
                .pages_left_incomplete
                .fetch_add(1, Ordering::Relaxed);
            return Ok(Outcome::Unusable(
                fetched,
                vec![datalib_problems::Problem::explained(
                    datalib_problems::Reason::DeliberateLoss,
                    None,
                    &format!(
                        "the body has {wanted} holes and one run follows \
                         {MAX_HOLE_FOLLOWUPS}, so the rest is missing"
                    ),
                )],
            ));
        }
        Ok(match body.what_is_lost() {
            Some(said) => Outcome::Unusable(
                fetched,
                vec![datalib_problems::Problem::explained(
                    datalib_problems::Reason::DeliberateLoss,
                    None,
                    &said,
                )],
            ),
            None => Outcome::Got(fetched),
        })
    }

    async fn fill_holes(
        &self,
        body: &mut markdown::PageBody,
    ) -> Result<Holes, NotionOfficialError> {
        let mut holes = Holes::default();
        let mut asked: HashSet<String> = HashSet::new();
        loop {
            let mut open = body
                .unresolved
                .iter()
                .filter(|u| !u.loses_nothing() && !asked.contains(&u.block_id));
            let Some(hole) = open.next().cloned() else {
                return Ok(holes);
            };
            let also_open = open.count();
            if let Some(title) = self.databases.get(&hole.block_id) {
                body.link_database(&hole.block_id, title.as_deref().unwrap_or_default());
                continue;
            }
            if asked.len() == MAX_HOLE_FOLLOWUPS {
                holes.over_cap = Some(asked.len() + 1 + also_open);
                return Ok(holes);
            }
            asked.insert(hole.block_id.clone());
            self.fill_hole(body, &hole, &mut holes).await?;
        }
    }

    /// Ask for one hole. One that answers nothing useful stays a hole, and
    /// `PageBody::what_is_lost` then says so. An error here is the body's,
    /// unless it ends the run.
    async fn fill_hole(
        &self,
        body: &mut markdown::PageBody,
        hole: &markdown::Unresolved,
        holes: &mut Holes,
    ) -> Result<(), NotionOfficialError> {
        let ctx = self.ctx;
        let id = hole.block_id.as_str();
        let answer = if hole.is_fetchable() {
            ctx.client.get_page_markdown(id).await
        } else {
            ctx.client.get_block(id).await
        };
        match answer {
            Ok(resp) if hole.is_fetchable() => {
                let part = markdown::parse(&resp);
                body.fill(id, part);
                ctx.counts.hole_followups.fetch_add(1, Ordering::Relaxed);
            }
            Ok(block) => {
                if let Some(link) = markdown::link_of_block(&block) {
                    body.link_block(id, &link);
                    ctx.counts.hole_followups.fetch_add(1, Ordering::Relaxed);
                }
            }
            // Gone since the body was read, or a block this credential
            // cannot see; Notion answers the same for both.
            Err(NotionOfficialError::NotFound(_)) => {}
            Err(e) if e.ends_the_run() || ctx.stop().requested() => return Err(e),
            Err(e) => holes.failed.push((id.to_string(), e.to_string())),
        }
        Ok(())
    }
}

/// What asking for a body's holes could not do.
#[derive(Default)]
struct Holes {
    /// `(block id, error)` for each follow-up that failed.
    failed: Vec<(String, String)>,
    /// How many follow-ups the body was seen to want, when that was more
    /// than one run follows.
    over_cap: Option<usize>,
}

/// Map each slot back to the live signed URL it came from, so the bytes
/// can still be fetched after the markdown has been rewritten.
fn signed_by_slot(raw_markdown: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = raw_markdown;
    while let Some(i) = rest.find("http") {
        let tail = &rest[i..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '<' | '>'))
            .unwrap_or(tail.len());
        let url = &tail[..end];
        if let Some(slot) = slots::slot_of(url) {
            out.entry(slot).or_insert_with(|| url.to_string());
        }
        rest = &tail[end.max(1)..];
    }
    out
}

// ── attachments ────────────────────────────────────────────────────────

/// What one edge's fetch came to.
pub enum Blob {
    /// The CAS holds the bytes already, under another page, by this hash.
    Held(String),
    /// Bytes this run fetched, and their type. The CAS names them.
    Fetched(Vec<u8>, Option<String>),
}

const FILE_TIMEOUT: Duration = Duration::from_secs(300);
/// A file that breaks this many times in a row fails alone, and stays
/// owed for the next run, rather than holding up every file after it.
const FILE_ATTEMPTS: u32 = 3;

/// How long after a body was read its signed URLs are still used. Notion
/// signs them for about an hour.
const SIGNED_URL_LASTS: Duration = Duration::from_secs(45 * 60);

/// The signed URLs one read of a page's body carried.
pub(crate) struct SignedLinks {
    /// This clock stands still while a Mac sleeps, so a URL can be older
    /// than it says; the file host's 403 catches that one.
    read_at: Instant,
    by_slot: HashMap<String, String>,
    /// Whether the read is missing a subtree, and maybe links with it.
    missing_text: bool,
}

/// What a read of a page says of one of its files.
enum Link {
    Signed(String),
    /// The page no longer links it.
    Gone,
    /// Not in what came of the body, some of which did not.
    NotSeen,
}

impl SignedLinks {
    fn of(body: &markdown::PageBody) -> Self {
        SignedLinks {
            read_at: Instant::now(),
            by_slot: signed_by_slot(&body.markdown),
            missing_text: body.is_missing_text(),
        }
    }

    fn fresh_at(&self, now: Instant) -> bool {
        now.duration_since(self.read_at) < SIGNED_URL_LASTS
    }

    fn link(&self, slot: &str) -> Link {
        match self.by_slot.get(slot) {
            Some(url) => Link::Signed(url.clone()),
            None if self.missing_text => Link::NotSeen,
            None => Link::Gone,
        }
    }
}

/// Holds what reads a page's body, since a file is fetched through it.
pub(crate) struct Attachments<'a>(pub(crate) Bodies<'a>);

#[async_trait]
impl Fetcher<Blob> for Attachments<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<Blob>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let answer = self.one(&listed.key).await;
            out.push(Fetched {
                outcome: outcome(self.0.ctx, answer)?,
                listed,
            });
            self.0.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Blob>],
    ) -> Result<()> {
        let inserts: Vec<CasInsert<'_, &str>> = batch
            .iter()
            .filter_map(|f| match &f.outcome {
                Outcome::Got(Blob::Fetched(bytes, content_type))
                | Outcome::Unusable(Blob::Fetched(bytes, content_type), ..) => Some(CasInsert {
                    id: f.listed.key.as_str(),
                    bytes,
                    content_type: content_type.as_deref(),
                }),
                _ => None,
            })
            .collect();
        let db = self.0.ctx.db;
        let stored = db.cas().put_many(inserts).await?;
        for f in batch {
            match &f.outcome {
                Outcome::Got(blob) | Outcome::Unusable(blob, ..) => {
                    let blake3 = match blob {
                        Blob::Held(held) => held,
                        Blob::Fetched(..) => &stored[f.listed.key.as_str()],
                    };
                    db.store_blob(tx, &f.listed.key, blake3).await?;
                }
                Outcome::Gone => db.delete_attachment_edge(tx, &f.listed.key).await?,
                Outcome::Failed(_) | Outcome::Skipped(..) => {}
            }
        }
        Ok(())
    }

    fn weight(&self, blob: &Blob) -> usize {
        match blob {
            Blob::Fetched(bytes, _) => bytes.len(),
            Blob::Held(_) => 0,
        }
    }
}

impl Attachments<'_> {
    /// One edge's bytes, by the link the page's body gives it. A link
    /// kept from an earlier read may have expired, which the file host
    /// answers with a 403, so that one is read again and tried once more.
    async fn one(&self, key: &str) -> Result<Outcome<Blob>, NotionOfficialError> {
        let ctx = self.0.ctx;
        let Some((pid, slot)) = split_edge_key(key) else {
            return Ok(Outcome::Failed(format!("{key}: not an attachment key")));
        };
        if let Some(blake3) = ctx.db.blake3_of_slot(slot).await.map_err(store_failed)? {
            return Ok(Outcome::Got(Blob::Held(blake3)));
        }
        let mut kept = self.kept_link(pid, slot);
        let answer = loop {
            let was_kept = kept.is_some();
            let link = match kept.take() {
                Some(link) => link,
                None => self.read_link(pid, slot).await?,
            };
            let url = match link {
                Link::Signed(url) => url,
                Link::Gone => return Ok(Outcome::Gone),
                Link::NotSeen => {
                    return Ok(Outcome::Failed(
                        "part of the page's body did not come, and this file's link with it".into(),
                    ))
                }
            };
            let answer = latchkey_curl(&file_request(&url)).await;
            let refused = matches!(&answer, Ok(resp) if resp.status == 403);
            if !(refused && was_kept) {
                break answer;
            }
        };
        // The tries of a file that did not arrive count toward the retry
        // guard's limits for all of Notion. With no link kept, the next
        // file starts by asking Notion for its page, and an answer resets
        // them: several slow files in a row do not end the run.
        if !matches!(&answer, Ok(resp) if resp.status < 500) {
            ctx.signed.lock().unwrap().clear();
        }
        match answer {
            Ok(resp) if (200..300).contains(&resp.status) => {
                let content_type = resp.header("content-type").map(String::from);
                ctx.counts.new_blobs.fetch_add(1, Ordering::Relaxed);
                Ok(Outcome::Got(Blob::Fetched(resp.body, content_type)))
            }
            Ok(resp) if matches!(resp.status, 404 | 410) => Ok(Outcome::Gone),
            Ok(resp) => Ok(Outcome::Failed(format!("HTTP {}", resp.status))),
            Err(e @ HttpError::GaveUp { .. }) => Err(NotionOfficialError::GaveUp(e.to_string())),
            Err(e @ HttpError::TooLarge { .. }) => Ok(Outcome::Skipped(
                datalib_problems::Reason::OverSizeLimit,
                e.to_string(),
            )),
            Err(e) => Err(NotionOfficialError::Transport(e.to_string(), e.upstream())),
        }
    }

    /// The link from a read of the page recent enough to trust.
    fn kept_link(&self, pid: &str, slot: &str) -> Option<Link> {
        let signed = self.0.ctx.signed.lock().unwrap();
        let links = signed.get(pid)?;
        links.fresh_at(Instant::now()).then(|| links.link(slot))
    }

    async fn read_link(&self, pid: &str, slot: &str) -> Result<Link, NotionOfficialError> {
        if self.0.read(pid).await?.is_none() {
            return Ok(Link::Gone);
        }
        let signed = self.0.ctx.signed.lock().unwrap();
        Ok(signed.get(pid).map_or(Link::NotSeen, |l| l.link(slot)))
    }
}

fn file_request(url: &str) -> HttpRequest {
    let req = HttpRequest::get(HttpService::Notion, url)
        .timeout(FILE_TIMEOUT)
        .attempts(FILE_ATTEMPTS);
    if host_is_notion(url) {
        req
    } else {
        req.plain()
    }
}

fn store_failed(e: anyhow::Error) -> NotionOfficialError {
    NotionOfficialError::Permanent(format!("the store would not answer: {e:#}"))
}

/// True when `url`'s host is a Notion-owned domain (and so its fetch
/// should go through latchkey). Everything else — chiefly the pre-signed
/// S3 links Notion hands out for uploaded files — is fetched with plain
/// curl. Crude host extraction (no `url` crate dep).
fn host_is_notion(url: &str) -> bool {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    host == "notion.so"
        || host.ends_with(".notion.so")
        || host == "notion.com"
        || host.ends_with(".notion.com")
}

// ── comments ───────────────────────────────────────────────────────────

pub(crate) struct Comments<'a>(pub(crate) &'a Ctx<'a>);

#[async_trait]
impl Fetcher<Vec<CommentUpsert>> for Comments<'_> {
    async fn fetch(
        &self,
        batch: Vec<Listed>,
    ) -> Result<Vec<Fetched<Vec<CommentUpsert>>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let answer = match self.all_comments(&listed.key).await {
                Ok(comments) => Ok(Outcome::Got(comments)),
                Err(NotionOfficialError::NotFound(_)) => Ok(Outcome::Got(Vec::new())),
                Err(NotionOfficialError::Forbidden(d)) => {
                    return Err(BatchError::Abort(CommentsForbidden(d).into()));
                }
                Err(e) => Err(e),
            };
            out.push(Fetched {
                outcome: outcome(self.0, answer)?,
                listed,
            });
            self.0.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Vec<CommentUpsert>>],
    ) -> Result<()> {
        for f in batch {
            if let Outcome::Got(rows) | Outcome::Unusable(rows, ..) = &f.outcome {
                self.0
                    .db
                    .store_comments(tx, &f.listed.key, rows, self.0.found.now())
                    .await?;
                self.0
                    .counts
                    .comments
                    .fetch_add(rows.len(), Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

impl Comments<'_> {
    /// Every page of `GET /v1/comments?block_id=`: the page's whole
    /// discussion set, block-anchored threads included.
    async fn all_comments(&self, pid: &str) -> Result<Vec<CommentUpsert>, NotionOfficialError> {
        let mut out: Vec<CommentUpsert> = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let resp = self.0.client.get_comments(pid, cursor.as_deref()).await?;
            if let Some(arr) = resp.get("results").and_then(Value::as_array) {
                out.extend(
                    arr.iter()
                        .filter_map(|c| CommentUpsert::from_object(c, pid)),
                );
            }
            if !resp
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Ok(out);
            }
            match resp.get("next_cursor").and_then(Value::as_str) {
                Some(c) => cursor = Some(c.to_string()),
                None => {
                    return Err(NotionOfficialError::Permanent(format!(
                    "GET /comments?block_id={pid}: has_more with no cursor; the rest was not read"
                )))
                }
            }
        }
    }
}

// ── anchors and users ──────────────────────────────────────────────────

/// A commented block's type and text; both `None` for a block Notion
/// no longer has, which comments say with `original_content_deleted`.
pub struct Anchor {
    block_type: Option<String>,
    plain_text: Option<String>,
}

pub(crate) struct Anchors<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    /// The page each listed block's comment is on.
    pub(crate) page_by_block: HashMap<String, Option<String>>,
}

#[async_trait]
impl Fetcher<Anchor> for Anchors<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<Anchor>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let answer = match self.ctx.client.get_block(&listed.key).await {
                Ok(b) => Ok(Outcome::Got(Anchor {
                    block_type: b.get("type").and_then(Value::as_str).map(String::from),
                    plain_text: block_plain_text(&b),
                })),
                Err(NotionOfficialError::NotFound(_)) => Ok(Outcome::Got(Anchor {
                    block_type: None,
                    plain_text: None,
                })),
                Err(e) => Err(e),
            };
            out.push(Fetched {
                outcome: outcome(self.ctx, answer)?,
                listed,
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Anchor>],
    ) -> Result<()> {
        for f in batch {
            if let Outcome::Got(anchor) | Outcome::Unusable(anchor, ..) = &f.outcome {
                self.ctx
                    .db
                    .store_anchor(
                        tx,
                        &CommentAnchorUpsert {
                            id: f.listed.key.clone(),
                            page_id: self.page_by_block.get(&f.listed.key).cloned().flatten(),
                            block_type: anchor.block_type.clone(),
                            plain_text: anchor.plain_text.clone(),
                        },
                    )
                    .await?;
                self.ctx
                    .counts
                    .anchors_resolved
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

/// Plain text of a block, whatever its type carries rich text under.
fn block_plain_text(block: &Value) -> Option<String> {
    let t = block.get("type")?.as_str()?;
    let rt = block.get(t)?.get("rich_text")?.as_array()?;
    let s: String = rt
        .iter()
        .filter_map(|x| x.get("plain_text").and_then(Value::as_str))
        .collect();
    (!s.trim().is_empty()).then_some(s)
}

/// A parent a page sits under: a database, or a block (a column, a
/// toggle, a page this credential cannot list). One Notion will not
/// show is kept as an id with nothing known of it, so it is asked once.
pub(crate) struct Ancestors<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    pub(crate) databases: HashSet<String>,
}

#[async_trait]
impl Fetcher<Placed> for Ancestors<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<Placed>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let id = listed.key.as_str();
            let answer = if self.databases.contains(id) {
                self.ctx
                    .client
                    .get_database(id)
                    .await
                    .map(|db| Placed::Other(TreeUpsert::from_database(id, &db)))
                    .or_else(|e| unseen(e, id, TreeKind::Database))
            } else {
                self.ctx
                    .client
                    .get_block(id)
                    .await
                    .map(|b| Placed::from_block(id, &b))
                    .or_else(|e| unseen(e, id, TreeKind::Block))
            };
            out.push(Fetched {
                outcome: outcome(self.ctx, answer.map(Outcome::Got))?,
                listed,
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<Placed>],
    ) -> Result<()> {
        let rows: Vec<Placed> = batch
            .iter()
            .filter_map(|f| match &f.outcome {
                Outcome::Got(row) | Outcome::Unusable(row, ..) => Some(row.clone()),
                _ => None,
            })
            .collect();
        self.ctx
            .db
            .store_placed(tx, &rows, self.ctx.found.now())
            .await?;
        self.ctx
            .counts
            .ancestors_resolved
            .fetch_add(rows.len(), Ordering::Relaxed);
        Ok(())
    }
}

/// A parent this credential may not see is the top of what it can: a
/// page shared on its own has a parent that answers 404 or 403.
fn unseen(e: NotionOfficialError, id: &str, kind: TreeKind) -> Result<Placed, NotionOfficialError> {
    match e {
        NotionOfficialError::NotFound(_) | NotionOfficialError::Forbidden(_) => {
            Ok(Placed::Other(TreeUpsert::unknown(id, kind)))
        }
        e => Err(e),
    }
}

/// A user as Notion describes one, or as much as the store knows of one
/// Notion will not show.
pub struct User {
    name: Option<String>,
    payload: Option<String>,
}

pub(crate) struct Users<'a> {
    pub(crate) ctx: &'a Ctx<'a>,
    /// What the stored pages and comments already say of each user.
    pub(crate) known: HashMap<String, KnownUser>,
}

#[async_trait]
impl Fetcher<User> for Users<'_> {
    async fn fetch(&self, batch: Vec<Listed>) -> Result<Vec<Fetched<User>>, BatchError> {
        let mut out = Vec::with_capacity(batch.len());
        for listed in batch {
            let answer = self.one(&listed.key).await;
            out.push(Fetched {
                outcome: outcome(self.ctx, answer)?,
                listed,
            });
            self.ctx.bar.did(1);
        }
        Ok(out)
    }

    async fn store(
        &self,
        tx: &mut Transaction<'static, Sqlite>,
        batch: &[Fetched<User>],
    ) -> Result<()> {
        for f in batch {
            if let Outcome::Got(user) | Outcome::Unusable(user, ..) = &f.outcome {
                self.ctx
                    .db
                    .store_user(
                        tx,
                        &f.listed.key,
                        user.name.as_deref(),
                        user.payload.as_deref(),
                    )
                    .await?;
                self.ctx
                    .counts
                    .users_resolved
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
        Ok(())
    }
}

impl Users<'_> {
    /// One user. A people property already carries the whole user
    /// object, so one named there costs no request. Otherwise Notion is
    /// asked; a personal access token may read only its own user, so a
    /// 403 is the usual answer, and like a 404 it keeps what the store
    /// knows — a comment's name for its author, or the id alone — so
    /// the user is asked for once.
    async fn one(&self, id: &str) -> Result<Outcome<User>, NotionOfficialError> {
        let known = self.known.get(id);
        if let Some(KnownUser {
            name,
            payload: Some(payload),
        }) = known
        {
            return Ok(Outcome::Got(User {
                name: Some(name.clone()),
                payload: Some(payload.clone()),
            }));
        }
        match self.ctx.client.get_user(id).await {
            Ok(u) => Ok(Outcome::Got(User {
                name: u.get("name").and_then(Value::as_str).map(String::from),
                payload: Some(u.to_string()),
            })),
            Err(NotionOfficialError::NotFound(_) | NotionOfficialError::Forbidden(_)) => {
                Ok(Outcome::Got(User {
                    name: known.map(|k| k.name.clone()),
                    payload: None,
                }))
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notion_hosts_go_through_latchkey_and_s3_does_not() {
        assert!(host_is_notion("https://www.notion.so/image/x.png"));
        assert!(host_is_notion("https://api.notion.com/v1/pages/x"));
        assert!(!host_is_notion(
            "https://prod-files-secure.s3.us-west-2.amazonaws.com/x.png?X-Amz-Signature=a"
        ));
    }

    #[test]
    fn a_signed_url_is_found_by_its_slot() {
        let signed =
            "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/a.png?X-Amz-Signature=abc";
        let md = format!("![a]({signed}) and [doc](https://docs.example.test/x?gid=1)");
        let by_slot = signed_by_slot(&md);
        assert_eq!(
            by_slot
                .get("https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/a.png")
                .map(String::as_str),
            Some(signed)
        );
        assert_eq!(by_slot.len(), 1);
    }

    /// The links of a body read hours ago were used as if just read.
    #[test]
    fn links_read_most_of_an_hour_ago_are_not_used() {
        let links = SignedLinks::of(&markdown::PageBody::default());
        let after = |minutes: u64| links.read_at + Duration::from_secs(minutes * 60);
        assert!(links.fresh_at(after(10)));
        assert!(!links.fresh_at(after(55)));
    }
}
