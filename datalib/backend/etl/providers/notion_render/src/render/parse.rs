//! Read raw Notion payloads from the doltlite database written by
//! [`datalib_etl_notion::ingest`], narrowed to the render units this run
//! renders: a page is one render unit, a comment thread another.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use datalib_etl_notion::ingest::db::{db_path_for, CommentKey, RawDb, TreeRow};
use datalib_etl_render::inputs::{changed_rows, RawRange};
use datalib_etl_render::pages::RenderUnitPages;
use serde_json::Value;

/// Every table a page or a thread reads; the forward scan diffs each.
const TABLES: [&str; 6] = [
    "pages",
    "page_markdown",
    "comments",
    "comment_anchors",
    "users",
    "tree",
];

/// What a render reads. The lookups every page reads are whole; the
/// pages, bodies and comments are one page of render units at a time
/// ([`NotionPass::next_page`]).
#[derive(Clone, Default)]
pub struct ParsedNotion {
    /// This page's pages, and the page of every thread on it — a thread
    /// reads its page's title. `render` tells the two apart.
    pub pages: Vec<Value>,
    /// This page's page bodies as Notion rendered them, keyed by page id.
    /// Attachment URLs are already slots, not signed links.
    pub markdown_by_page: HashMap<String, String>,
    /// The comments of every thread on this page, `page_id` injected.
    pub comments: Vec<Value>,
    /// `user_id -> display name`. Notion resolves comment authors on
    /// the comment itself, so this is for the places it does not: a
    /// page's `created_by` / `last_edited_by`, and people properties.
    pub user_names: HashMap<String, String>,
    /// `user_id -> email address`, for the users Notion gave one for:
    /// what makes a comment's author a chip.
    pub user_emails: HashMap<String, String>,
    /// `block_id -> the text a comment on that block is anchored to`.
    /// A comment names its block and carries no quote, so without this
    /// a thread's anchor is an opaque uuid.
    pub anchor_text: HashMap<String, String>,
    /// Every page, database and block the store places in the tree, by
    /// id: what the path above a page is walked through.
    pub tree: HashMap<String, TreeRow>,
    /// `/users/me` as the last download had it answered.
    pub me: Option<Value>,
    /// The commit everything was read at.
    pub head: Option<String>,
    /// The render units on this page — page ids and discussion ids;
    /// `None` renders every one the fields above hold.
    pub render: Option<HashSet<String>>,
}

impl ParsedNotion {
    pub fn renders(&self, render_unit: &str) -> bool {
        self.render.as_ref().is_none_or(|r| r.contains(render_unit))
    }
}

/// One render pass over the store: the lookups, which render units it
/// renders, and the store open to read them a page at a time. Closed
/// with [`NotionPass::close`], on the error path too.
pub struct NotionPass {
    db: Option<RawDb>,
    pub parsed: ParsedNotion,
    /// The render units the diff narrowed the pass to; `None` renders
    /// every page and thread.
    pub narrowed: Option<HashSet<String>>,
    units: RenderUnitPages,
    unit_count: usize,
    /// Each thread's comments, as `(comment id, the page it was listed
    /// under)`, in id order.
    threads: HashMap<String, Vec<(String, Option<String>)>>,
}

impl NotionPass {
    /// Reads what every page looks up and decides what renders; no page,
    /// body or comment payload is read. A store with nothing committed
    /// renders nothing.
    pub async fn open(path: &Path, range: RawRange<'_>, page: usize) -> Result<Self> {
        let db_path = db_path_for(path);
        let db = if db_path.exists() {
            RawDb::open_reader(&db_path, range.pin).await?
        } else {
            None
        };
        let Some(db) = db else {
            return Ok(NotionPass {
                db: None,
                parsed: ParsedNotion::default(),
                narrowed: None,
                units: RenderUnitPages::listed(Vec::new(), page),
                unit_count: 0,
                threads: HashMap::new(),
            });
        };
        match plan(&db, range, page).await {
            Ok(mut pass) => {
                pass.db = Some(db);
                Ok(pass)
            }
            Err(e) => {
                db.close().await;
                Err(e)
            }
        }
    }

    /// How many render units the pass renders, gone ones included.
    pub fn unit_count(&self) -> usize {
        self.unit_count
    }

    /// Reads the next page of render units into `parsed`, dropping the
    /// last; `false` once every one has been read.
    pub async fn next_page(&mut self) -> Result<bool> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let Some(keys) = self.units.next(db.pool()).await? else {
            return Ok(false);
        };
        let mut comment_ids: Vec<String> = Vec::new();
        let mut listed_under: HashMap<String, String> = HashMap::new();
        for key in &keys {
            for (id, page_id) in self.threads.get(key).into_iter().flatten() {
                comment_ids.push(id.clone());
                if let Some(page_id) = page_id {
                    listed_under.insert(id.clone(), page_id.clone());
                }
            }
        }
        let comments: Vec<Value> = db
            .load_comments_in(&comment_ids)
            .await?
            .into_iter()
            .map(|(id, mut c)| {
                if let (Some(obj), Some(pid)) = (c.as_object_mut(), listed_under.get(&id)) {
                    obj.entry("page_id").or_insert(Value::String(pid.clone()));
                }
                c
            })
            .collect();
        let mut page_ids: Vec<String> = keys.clone();
        page_ids.extend(listed_under.into_values());
        page_ids.sort();
        page_ids.dedup();
        self.parsed.pages = db.load_pages_in(&page_ids).await?;
        self.parsed.markdown_by_page = db.load_page_markdown_in(&keys).await?.into_iter().collect();
        self.parsed.comments = comments;
        self.parsed.render = Some(keys.into_iter().collect());
        Ok(true)
    }

    pub async fn close(self) {
        if let Some(db) = self.db {
            db.close().await;
        }
    }
}

pub fn parse_api_dir(path: &Path, range: RawRange<'_>) -> Result<ParsedNotion> {
    datalib_etl_render::pages::block_on(async {
        let mut pass = NotionPass::open(path, range, usize::MAX).await?;
        let read = pass.next_page().await;
        let mut parsed = std::mem::take(&mut pass.parsed);
        parsed.render = pass.narrowed.take();
        pass.close().await;
        read?;
        Ok(parsed)
    })
}

async fn plan(db: &RawDb, range: RawRange<'_>, page: usize) -> Result<NotionPass> {
    let pin = db.pin().expect("open_reader returns a pinned handle");
    let changed = changed_rows(db.pool(), range, pin, &TABLES).await?;
    let comment_keys = db.load_comment_keys().await?;
    let forward = match changed {
        Some(changed) => {
            let authored = match changed.get("users") {
                Some(users) if !users.is_empty() => {
                    let users: Vec<String> = users.iter().cloned().collect();
                    db.pages_authored_by(&users).await?
                }
                _ => Vec::new(),
            };
            Some(forward_render_units(&changed, &comment_keys, authored))
        }
        None => None,
    };
    let narrowed = range.narrow(forward.as_ref());

    let mut threads: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    for c in comment_keys {
        if let Some(d) = c.discussion_id {
            threads.entry(d).or_default().push((c.id, c.page_id));
        }
    }
    let units: Vec<String> = match &narrowed {
        Some(keys) => keys.iter().cloned().collect(),
        None => {
            let mut all = db.list_page_ids().await?;
            all.extend(threads.keys().cloned());
            all
        }
    };
    let unit_count = units.len();
    let units = RenderUnitPages::listed(units, page);
    Ok(NotionPass {
        db: None,
        parsed: ParsedNotion {
            user_names: db.load_user_names().await?,
            user_emails: db.load_user_emails().await?,
            anchor_text: db.load_comment_anchors().await?,
            tree: db.load_tree().await?,
            me: datalib_etl::account::load(db.pool())
                .await?
                .map(|(_, me)| me),
            head: Some(pin.commit().to_string()),
            ..ParsedNotion::default()
        },
        unit_count,
        narrowed,
        units,
        threads,
    })
}

/// The render units the changed rows name, through the rows still there: a
/// row that went names nothing here, and the render unit that read it is
/// the driver's to find. A page names its threads too, which read its
/// title; a changed user names the pages it created or last edited
/// (`authored`). A `tree` row names the render unit the databases and
/// unmirrored pages are emitted under, which has read nothing yet if the
/// store held no page when it last rendered.
fn forward_render_units(
    changed: &HashMap<String, HashSet<String>>,
    comments: &[CommentKey],
    authored: Vec<String>,
) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    let of = |table: &str| changed.get(table);
    for table in ["pages", "page_markdown"] {
        if let Some(ids) = of(table) {
            out.extend(ids.iter().cloned());
        }
    }
    for c in comments {
        let Some(discussion) = c.discussion_id.as_deref() else {
            continue;
        };
        let on_changed_page = of("pages")
            .zip(c.page_id.as_deref())
            .is_some_and(|(ids, pid)| ids.contains(pid));
        let changed_itself = of("comments").is_some_and(|ids| ids.contains(&c.id));
        let anchor_moved = of("comment_anchors")
            .zip(c.parent_block.as_deref())
            .is_some_and(|(ids, block)| ids.contains(block));
        if on_changed_page || changed_itself || anchor_moved {
            out.insert(discussion.to_string());
        }
    }
    out.extend(authored);
    if of("tree").is_some_and(|ids| !ids.is_empty()) {
        out.insert(super::tree::RENDER_UNIT.to_string());
    }
    out
}

/// Whether the page was in Notion's trash when last fetched.
pub fn in_trash(page: &Value) -> bool {
    page.get("in_trash").and_then(Value::as_bool) == Some(true)
}

/// The block a comment hangs off, when it hangs off one.
pub fn parent_block_of(c: &Value) -> Option<&str> {
    c.get("parent")
        .filter(|p| p.get("type").and_then(Value::as_str) == Some("block_id"))
        .and_then(|p| p.get("block_id"))
        .and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_notion::ingest::db::{PageMarkdownUpsert, PageUpsert};
    use datalib_etl_notion::ingest::RawDb;
    use serde_json::json;

    /// Seals the fixture before render reads it, exactly as the download
    /// step does: render pins HEAD, so an uncommitted row is invisible to
    /// it, and a test that skipped this would assert against the working
    /// set. Closed, not dropped: `parse_api_dir` reopens the store.
    async fn seal_and_close(db: RawDb) {
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test fixture")
            .await
            .unwrap();
        db.close().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn parse_round_trips_pages_and_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let db_file = dir.path().join("notion-api.doltlite_db");
        let db = RawDb::open(&db_file).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[PageUpsert {
                id: "p1".into(),
                last_edited_time: Some("2026-05-21T19:37:00Z".into()),
                payload: json!({"id": "p1", "object": "page"}).to_string(),
                ..Default::default()
            }],
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(
            &mut tx,
            &PageMarkdownUpsert {
                id: "p1".into(),
                markdown: "# Hello\n".into(),
                ..Default::default()
            },
            &[],
            true,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        seal_and_close(db).await;

        let parsed = parse_api_dir(&db_file, RawRange::cold()).unwrap();
        assert_eq!(parsed.pages.len(), 1);
        assert_eq!(parsed.pages[0]["id"], "p1");
        assert_eq!(parsed.markdown_by_page.get("p1").unwrap(), "# Hello\n");
    }

    /// A database row usually has no body at all — 71% of pages in a
    /// measured workspace. That must round-trip as a page with no
    /// markdown, not as a missing page.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_with_no_body_still_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let db_file = dir.path().join("notion-api.doltlite_db");
        let db = RawDb::open(&db_file).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[PageUpsert {
                id: "row1".into(),
                parent_type: Some("data_source_id".into()),
                payload: json!({"id": "row1"}).to_string(),
                ..Default::default()
            }],
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        seal_and_close(db).await;
        let parsed = parse_api_dir(&db_file, RawRange::cold()).unwrap();
        assert_eq!(parsed.pages.len(), 1);
        assert!(parsed.markdown_by_page.is_empty());
    }
}
