//! `datalib_nodes` for the notion provider: one row per page, plus one
//! thread row and one comment row per discussion.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use anyhow::Result;
use datalib_etl_render::inputs::{Inputs, Lookup};
use datalib_etl_render::title::first_line_name;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::problems::ProblemRow;
use datalib_schema::providers::Provider;
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};
use serde_json::Value;

use super::parse::{parent_block_of, ParsedNotion};
use super::render::{notion_thread_url, notion_url, RENDER_VERSION};
use super::tree::{self, PageNode, Placed};
use datalib_etl_notion::ingest::db::TreeRow;
use datalib_etl_notion::ingest::ids;

fn page_title_from(page: &Value) -> String {
    let props = page.get("properties");
    if let Some(obj) = props.and_then(|v| v.as_object()) {
        for prop in obj.values() {
            if prop.get("type").and_then(|v| v.as_str()) == Some("title") {
                let rt = prop.get("title").and_then(|v| v.as_array());
                let plain: String = rt
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| s.get("plain_text").and_then(|v| v.as_str()))
                            .collect::<Vec<_>>()
                            .join("")
                    })
                    .unwrap_or_default();
                return if plain.is_empty() {
                    "(untitled)".into()
                } else {
                    plain
                };
            }
        }
    }
    "(untitled)".into()
}

fn rich_text_plain(rt: Option<&Value>) -> String {
    rt.and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("plain_text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn comment_text_plain(c: &Value) -> String {
    rich_text_plain(c.get("rich_text"))
}

fn build_page_titles(pages: &[Value]) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    for p in pages {
        if let Some(id) = p.get("id").and_then(|v| v.as_str()) {
            out.insert(id.to_string(), page_title_from(p));
        }
    }
    out
}

/// A comment's author name.
///
/// Notion resolves this for us: every comment carries
/// `display_name.resolved_name`. A comment without one shows its
/// author's id prefix.
fn comment_author(c: &Value) -> Option<String> {
    let name = c
        .get("display_name")
        .and_then(|d| d.get("resolved_name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !name.is_empty() {
        return Some(name.to_string());
    }
    let uid = c
        .get("created_by")
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    short_id_author(uid)
}

/// Who wrote a comment, as a handle: their address where Notion gave
/// one, else their Notion user id.
pub(crate) fn comment_author_handle(
    c: &Value,
    emails: Lookup<'_, HashMap<String, String>>,
) -> Option<Handle> {
    let uid = c.get("created_by")?.get("id")?.as_str()?;
    user_handle(uid, emails)
}

/// A Notion user as a handle: their address where Notion gave one, else
/// their id. An address that will not read as one is not an address.
pub(crate) fn user_handle(
    uid: &str,
    emails: Lookup<'_, HashMap<String, String>>,
) -> Option<Handle> {
    emails
        .get(uid)
        .and_then(|e| Handle::email(e))
        .or_else(|| Handle::notion_user(uid))
}

fn handle_str(h: Option<Handle>) -> Option<String> {
    h.map(|h| h.as_str().to_string())
}

/// A page author. Unlike a comment, a page object carries only
/// `created_by.id`, so this needs the `users` table the download side
/// fills one id at a time.
fn resolved_author(uid: &str, users: Lookup<'_, HashMap<String, String>>) -> Option<String> {
    match users.get(uid) {
        Some(n) if !n.is_empty() => Some(n.clone()),
        _ => short_id_author(uid),
    }
}

/// Last resort when nothing named the user: the id's leading octet.
fn short_id_author(uid: &str) -> Option<String> {
    let s: String = uid.chars().take(8).collect();
    (!s.is_empty()).then_some(s)
}

fn page_row(
    page: &Value,
    title: &str,
    stanza: &str,
    node: &DataNodeRow,
    users: Lookup<'_, HashMap<String, String>>,
    emails: Lookup<'_, HashMap<String, String>>,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    let pid = page
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let stamp = |key: &str| page.get(key).and_then(|v| v.as_str()).map(str::to_string);
    let created_at = stamp("created_time");
    let modified_at = stamp("last_edited_time");
    let author_id = page
        .get("last_edited_by")
        .or_else(|| page.get("created_by"))
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let id = ids::page(stanza, &pid, created_at.as_deref());
    DatalibNode::builder()
        .node(node)
        .provider(Provider::Notion)
        .source_label("Notion")
        .is_document(true)
        .item_count(Some(1))
        .created_at(created_at)
        .modified_at(modified_at)
        .author(resolved_author(author_id, users))
        .author_handle(handle_str(user_handle(author_id, emails)))
        .words(title.to_string())
        .source_url(Some(notion_url(&pid)))
        .document_uuid(Some(id.uuid))
        .build_or_record(stanza, &pid, RENDER_VERSION, problems)
}

/// The row of a part of the document `document_uuid`, a heading's or
/// the opening's: its node, and the text of its part. `record_id` is
/// the page or discussion a problem is filed against.
pub(super) fn part_row(
    stanza: &str,
    record_id: &str,
    document_uuid: &str,
    node: &DataNodeRow,
    text: String,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    DatalibNode::builder()
        .node(node)
        .provider(Provider::Notion)
        .source_label("Notion")
        .words(text)
        .document_uuid(Some(document_uuid.to_string()))
        .build_or_record(stanza, record_id, RENDER_VERSION, problems)
}

/// The row of a page this source does not mirror: what `tree` says of
/// it, and nothing of its content.
pub(super) fn unmirrored_page_row(
    stanza: &str,
    row: &TreeRow,
    node: &DataNodeRow,
    page_id: &str,
    problems: &mut Vec<ProblemRow>,
) -> Option<DatalibNode> {
    DatalibNode::builder()
        .node(node)
        .provider(Provider::Notion)
        .source_label("Notion")
        .is_document(true)
        .item_count(Some(0))
        .created_at(row.created_time.clone())
        .words(node.name.clone().unwrap_or_default())
        .source_url(Some(notion_url(page_id)))
        .document_uuid(Some(node.uuid.clone()))
        .build_or_record(stanza, page_id, RENDER_VERSION, problems)
}

#[allow(clippy::too_many_arguments)]
fn thread_rows(
    disc_id: &str,
    members_sorted: &[Value],
    page_id: &str,
    page_uuid: &str,
    stanza: &str,
    at: &Placed,
    thread_node: &DataNodeRow,
    parent_block_id: Option<&str>,
    anchor: Option<&str>,
    emails: Lookup<'_, HashMap<String, String>>,
    problems: &mut Vec<ProblemRow>,
) -> Vec<DatalibNode> {
    if members_sorted.is_empty() {
        return Vec::new();
    }
    let thread_url = notion_thread_url(page_id, Some(disc_id), parent_block_id);
    let thread = ids::discussion(stanza, disc_id);
    let in_thread = at.inside.below(thread_node);
    let mut rows: Vec<DatalibNode> = Vec::new();
    let first = &members_sorted[0];
    let mut aggregated_text: String = members_sorted
        .iter()
        .map(comment_text_plain)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    // The quoted text leads the thread's searchable body: a comment
    // means little without what it is about, and Notion does not put
    // the two together anywhere.
    if let Some(a) = anchor.filter(|a| !a.is_empty()) {
        aggregated_text = format!("{a}\n{aggregated_text}");
    }
    rows.extend(
        DatalibNode::builder()
            .node(thread_node)
            .provider(Provider::Notion)
            .source_label("Notion")
            .is_document(true)
            .item_count(Some(members_sorted.len() as i64))
            .created_at(
                first
                    .get("created_time")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            )
            // The thread last changed when its latest comment was
            // written or edited, whichever `last_edited_time` is latest.
            .modified_at(
                members_sorted
                    .iter()
                    .filter_map(|c| {
                        c.get("last_edited_time")
                            .or_else(|| c.get("created_time"))
                            .and_then(|v| v.as_str())
                    })
                    .max()
                    .map(str::to_string),
            )
            .author(comment_author(first))
            .author_handle(handle_str(comment_author_handle(first, emails)))
            .words(aggregated_text)
            .source_url(Some(thread_url.clone()))
            .document_uuid(Some(thread.uuid.clone()))
            .build_or_record(stanza, disc_id, RENDER_VERSION, problems),
    );
    for (idx, c) in members_sorted.iter().enumerate() {
        let created_time = c.get("created_time").and_then(|v| v.as_str());
        let id = ids::comment(
            stanza,
            c.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            created_time,
        );
        rows.extend(
            DatalibNode::builder()
                .uuid(id.uuid)
                .provider(Provider::Notion)
                .kind(crate::kinds::NOTION_COMMENT)
                .source_label("Notion")
                .item_count(Some(1))
                .created_at(created_time.map(str::to_string))
                .modified_at(
                    c.get("last_edited_time")
                        .and_then(|v| v.as_str())
                        .filter(|t| Some(*t) != c.get("created_time").and_then(|v| v.as_str()))
                        .map(str::to_string),
                )
                .author(comment_author(c))
                .author_handle(handle_str(comment_author_handle(c, emails)))
                .message_index(Some(idx as i64))
                .words(comment_text_plain(c))
                .source_url(Some(thread_url.clone()))
                .upstream_id(Some(id.natural_key))
                .upstream_entity_kind(Some(id.entity_kind.to_string()))
                .document_uuid(Some(thread.uuid.clone()))
                .lineage(&in_thread)
                .build_or_record(stanza, disc_id, RENDER_VERSION, problems),
        );
    }
    // A pasted page id finds its discussions too, which are documents of
    // their own and so do not answer to the page's id through it.
    for row in &mut rows {
        row.set_supplied_terms([SearchTerm::new(SearchTermKind::Container, page_uuid)]);
    }
    rows
}

/// Result of gathering per-document row sets from a parsed Notion tree.
pub struct DocumentRows {
    /// One per page.
    pub pages: Vec<PageDocument>,
    /// One per discussion.
    pub threads: Vec<ThreadDocument>,
}

pub struct PageDocument {
    /// Notion's page id: the render unit key.
    pub page_uuid: String,
    /// The id datalib minted for it: the document's `document_uuid`.
    pub document_uuid: String,
    pub page_title: String,
    /// Every raw row this document read; render adds its own reads and
    /// declares the render unit with the total.
    pub inputs: Inputs,
    /// Its row is the page's node.
    pub rows: Vec<DatalibNode>,
    /// Where the rows inside the page sit: its headings'.
    pub inside: Lineage,
    /// What this document lost on the way here; travels with the rows
    /// so both commit together.
    pub problems: Vec<ProblemRow>,
}

pub struct ThreadDocument {
    /// Notion's discussion id: the render unit key.
    pub discussion_uuid: String,
    /// The id datalib minted for it: the document's `document_uuid`.
    pub document_uuid: String,
    pub page_uuid: String,
    /// The thread's name, as its row has it.
    pub name: String,
    /// The block this thread hangs off, when it hangs off one. Render
    /// resolves it to the quoted text via `ParsedNotion::anchor_text`.
    pub anchor_block_uuid: Option<String>,
    /// See [`PageDocument::inputs`].
    pub inputs: Inputs,
    /// Its first row is the thread's node.
    pub rows: Vec<DatalibNode>,
    /// Where the rows inside the thread sit.
    pub inside: Lineage,
    /// See [`PageDocument::problems`].
    pub problems: Vec<ProblemRow>,
}

pub fn gather_documents(parsed: &ParsedNotion, stanza: &str) -> Result<DocumentRows> {
    let t0 = Instant::now();
    let page_titles = build_page_titles(&parsed.pages);

    let mut comments_by_discussion: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    for c in &parsed.comments {
        if let Some(did) = c.get("discussion_id").and_then(|v| v.as_str()) {
            if !did.is_empty() {
                comments_by_discussion
                    .entry(did.to_string())
                    .or_default()
                    .push(c);
            }
        }
    }
    let by_created = |a: &&Value, b: &&Value| {
        let k = |v: &Value| {
            v.get("created_time")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string()
        };
        k(a).cmp(&k(b))
    };
    for v in comments_by_discussion.values_mut() {
        v.sort_by(by_created);
    }

    // ── page documents ───────────────────────────────────────────────
    let mut pages: Vec<PageDocument> = Vec::with_capacity(parsed.pages.len());
    for page in &parsed.pages {
        let Some(pid) = page.get("id").and_then(|v| v.as_str()).map(String::from) else {
            continue;
        };
        // A page loaded only because one of its threads renders.
        if !parsed.renders(&pid) {
            continue;
        }
        let title = page_titles.get(&pid).cloned().unwrap_or_default();
        let inputs = Inputs::default();
        inputs.read("pages", &pid);
        let mut problems: Vec<ProblemRow> = Vec::new();
        let mut rows: Vec<DatalibNode> = Vec::new();
        let users = inputs.lookup("users", &parsed.user_names);
        let emails = inputs.lookup("users", &parsed.user_emails);
        let created_time = page.get("created_time").and_then(|v| v.as_str());
        let document_uuid = ids::page(stanza, &pid, created_time).uuid;
        let at = tree::page(
            stanza,
            &PageNode {
                id: &pid,
                created_time,
                title: &title,
            },
            inputs.lookup("tree", &parsed.tree),
        );
        if let Some(r) = page_row(page, &title, stanza, &at.own, users, emails, &mut problems) {
            rows.push(r);
        }
        pages.push(PageDocument {
            inside: at.inside,
            document_uuid,
            page_uuid: pid,
            page_title: title,
            inputs,
            rows,
            problems,
        });
    }

    // ── thread documents ─────────────────────────────────────────────
    let page_created: HashMap<&str, Option<&str>> = parsed
        .pages
        .iter()
        .filter_map(|p| {
            let id = p.get("id").and_then(Value::as_str)?;
            Some((id, p.get("created_time").and_then(Value::as_str)))
        })
        .collect();
    let mut threads: Vec<ThreadDocument> = Vec::new();
    for (disc_id, members) in &comments_by_discussion {
        let first = members[0];
        let Some(page_id) = first
            .get("page_id")
            .and_then(|v| v.as_str())
            .map(String::from)
        else {
            continue;
        };
        let inputs = Inputs::default();
        inputs.read("pages", &page_id);
        // Comment rows outlive their page, and nothing prunes them: a
        // thread whose page Notion no longer has is not a document.
        let Some(title) = page_titles.get(&page_id) else {
            continue;
        };
        let title = if title.is_empty() {
            "(untitled)".to_string()
        } else {
            title.clone()
        };
        let parent_block_id = parent_block_of(first).map(String::from);
        let owned: Vec<Value> = members.iter().map(|v| (*v).clone()).collect();
        inputs.read_all(
            "comments",
            owned
                .iter()
                .filter_map(|c| c.get("id").and_then(Value::as_str)),
        );
        let mut problems: Vec<ProblemRow> = Vec::new();
        let anchors = inputs.lookup("comment_anchors", &parsed.anchor_text);
        let anchor = parent_block_id
            .as_deref()
            .and_then(|b| anchors.get(b))
            .map(String::as_str);
        let document_uuid = ids::discussion(stanza, disc_id).uuid;
        let created_time = page_created.get(page_id.as_str()).copied().flatten();
        let page_uuid = ids::page(stanza, &page_id, created_time).uuid;
        let at = tree::page(
            stanza,
            &PageNode {
                id: &page_id,
                created_time,
                title: &title,
            },
            inputs.lookup("tree", &parsed.tree),
        );
        let name = first_line_name(&comment_text_plain(first))
            .unwrap_or_else(|| "(empty thread)".to_string());
        let thread_node = tree::thread(stanza, disc_id, &name, &at);
        let rows = thread_rows(
            disc_id,
            &owned,
            &page_id,
            &page_uuid,
            stanza,
            &at,
            &thread_node,
            parent_block_id.as_deref(),
            anchor,
            inputs.lookup("users", &parsed.user_emails),
            &mut problems,
        );
        threads.push(ThreadDocument {
            inside: at.inside.below(&thread_node),
            document_uuid,
            discussion_uuid: disc_id.clone(),
            page_uuid: page_id,
            name,
            anchor_block_uuid: parent_block_id.clone(),
            inputs,
            rows,
            problems,
        });
    }

    tracing::debug!(
        event = "notion_gather_documents",
        pages = pages.len(),
        threads = threads.len(),
        elapsed_ms = t0.elapsed().as_millis() as u64,
        "gathered the documents to render"
    );
    Ok(DocumentRows { pages, threads })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(id: &str, title: &str) -> Value {
        json!({
            "id": id,
            "object": "page",
            "last_edited_time": "2026-01-01T00:00:00.000Z",
            "properties": {"title": {"type": "title", "title": [{"plain_text": title}]}},
        })
    }

    fn comment(id: &str, page_id: &str, disc: &str, who: &str, when: &str) -> Value {
        json!({
            "id": id,
            "object": "comment",
            "page_id": page_id,
            "discussion_id": disc,
            "created_time": when,
            "created_by": {"id": "47b71049-b1e7-4fc2-9d1e-4528dd803a62"},
            "display_name": {"type": "user", "resolved_name": who},
            "rich_text": [{"plain_text": "hello"}],
            "parent": {"type": "block_id", "block_id": "b-1"},
        })
    }

    /// A comment carries its owning page id, so grouping needs no block
    /// walk.
    #[test]
    fn comments_group_into_threads_by_their_recorded_page() {
        let parsed = ParsedNotion {
            pages: vec![page("p1", "Standup Notes")],
            markdown_by_page: [("p1".to_string(), "# Notes\n".to_string())]
                .into_iter()
                .collect(),
            comments: vec![
                comment(
                    "c2",
                    "p1",
                    "d1",
                    "Beverly Crusher",
                    "2026-01-02T00:00:00.000Z",
                ),
                comment(
                    "c1",
                    "p1",
                    "d1",
                    "Beverly Crusher",
                    "2026-01-01T00:00:00.000Z",
                ),
            ],
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        assert_eq!(docs.pages.len(), 1);
        assert_eq!(docs.threads.len(), 1);
        let t = &docs.threads[0];
        assert_eq!(t.page_uuid, "p1");
        assert_eq!(t.rows[0].name.as_ref(), Some(&t.name));
        // thread row + one row per comment, oldest first
        assert_eq!(t.rows.len(), 3);
        assert_eq!(t.rows[0].uuid, t.document_uuid);
        assert_eq!(t.rows[1].upstream_id.as_deref(), Some("c1"));
        assert_eq!(t.rows[2].upstream_id.as_deref(), Some("c2"));
        // A comment's id carries its `created_time`, so the two sort in
        // time order as text; the thread's carries none.
        assert!(t.rows[1].uuid < t.rows[2].uuid);
        assert_eq!(datalib_id::stamp_of(&t.rows[0].uuid), None);
        assert_eq!(
            datalib_id::stamp_of(&t.rows[1].uuid),
            datalib_time::record_stamp_ms("2026-01-01T00:00:00.000Z")
        );
        // A thread's rows answer to the page's datalib id.
        let page = docs.pages[0].document_uuid.as_str();
        for row in &t.rows {
            assert_eq!(
                row.supplied_terms().unwrap(),
                [SearchTerm::new(SearchTermKind::Container, page)]
            );
        }
    }

    /// A thread is a document inside its page, and each comment
    /// inside the thread. The page's uuid carries its `created_time`, so
    /// a thread must mint it from the page's stamp to name the page's
    /// document rather than an id no document has.
    #[test]
    fn a_thread_sits_inside_its_page_and_its_comments_inside_the_thread() {
        let mut p = page("p1", "Standup Notes");
        p["created_time"] = json!("2364-02-01T00:00:00.000Z");
        let parsed = ParsedNotion {
            pages: vec![p],
            comments: vec![comment(
                "c1",
                "p1",
                "d1",
                "Data",
                "2364-02-02T00:00:00.000Z",
            )],
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        let page_doc = &docs.pages[0];
        let page_uuid = page_doc.document_uuid.as_str();
        assert_eq!(page_doc.rows[0].document_uuid.as_deref(), Some(page_uuid));
        assert_eq!(page_doc.rows[0].parent_uuid, None, "a top page");
        let t = &docs.threads[0];
        let thread_node = &t.rows[0];
        assert_eq!(thread_node.uuid, t.document_uuid);
        assert_eq!(thread_node.document_uuid.as_ref(), Some(&t.document_uuid));
        assert_eq!(thread_node.parent_uuid.as_deref(), Some(page_uuid));
        assert_eq!(t.rows[0].parent_uuid.as_deref(), Some(page_uuid));
        assert_eq!(
            t.rows[1].parent_uuid.as_deref(),
            Some(t.document_uuid.as_str())
        );
        assert_eq!(
            t.rows[1].document_uuid.as_deref(),
            Some(t.document_uuid.as_str())
        );
    }

    /// A page object carries only `created_by.id`, so a page author
    /// needs the `users` table. Without it every Notion page in the grid
    /// shows a truncated uuid as its author.
    #[test]
    fn page_authors_use_the_resolved_user_name() {
        let mut p = page("p1", "Handbook");
        p["created_by"] = json!({"object": "user", "id": "47b71049-b1e7-4fc2-9d1e-4528dd803a62"});
        let names: HashMap<String, String> = [(
            "47b71049-b1e7-4fc2-9d1e-4528dd803a62".to_string(),
            "Deanna Troi".to_string(),
        )]
        .into_iter()
        .collect();
        let parsed = ParsedNotion {
            pages: vec![p],
            user_names: names,
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        assert_eq!(docs.pages[0].rows[0].author.as_deref(), Some("Deanna Troi"));
    }

    /// An unresolved id still has to render something, and must not
    /// block the page.
    #[test]
    fn an_unresolved_page_author_falls_back_to_an_id_prefix() {
        let mut p = page("p1", "Handbook");
        p["created_by"] = json!({"id": "47b71049-b1e7-4fc2-9d1e-4528dd803a62"});
        let parsed = ParsedNotion {
            pages: vec![p],
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        assert_eq!(docs.pages[0].rows[0].author.as_deref(), Some("47b71049"));
    }

    /// A thread's searchable text has to include what the comment is
    /// about. Notion puts the comment and the commented-on block in
    /// different places and never joins them.
    #[test]
    fn a_thread_row_carries_its_anchor_text() {
        let parsed = ParsedNotion {
            pages: vec![page("p1", "Handbook")],
            comments: vec![comment(
                "c1",
                "p1",
                "d1",
                "Data",
                "2026-01-01T00:00:00.000Z",
            )],
            anchor_text: [("b-1".to_string(), "Warp core alignment".to_string())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        let thread = &docs.threads[0];
        assert_eq!(thread.anchor_block_uuid.as_deref(), Some("b-1"));
        assert!(
            thread.rows[0].preview.contains("Warp core alignment"),
            "thread text should lead with the anchor: {:?}",
            thread.rows[0].preview
        );
    }

    /// Notion resolves comment authors for us via
    /// `display_name.resolved_name`. The regression this guards: a name
    /// map that was never filled, so every author rendered as a
    /// truncated uuid.
    #[test]
    fn comment_authors_use_the_name_notion_resolved() {
        let c = comment(
            "c1",
            "p1",
            "d1",
            "Beverly Crusher",
            "2026-01-01T00:00:00.000Z",
        );
        assert_eq!(comment_author(&c).as_deref(), Some("Beverly Crusher"));
        let mut anon = c.clone();
        anon["display_name"] = json!({"type": "user"});
        assert_eq!(comment_author(&anon).as_deref(), Some("47b71049"));
    }

    /// A comment's row carries its author's handle: their address where
    /// Notion gave one, else their Notion user id.
    #[test]
    fn a_comment_row_carries_its_author_by_address_else_by_id() {
        let author = "47b71049-b1e7-4fc2-9d1e-4528dd803a62";
        let parsed = |emails: HashMap<String, String>| ParsedNotion {
            pages: vec![page("p1", "Standup Notes")],
            comments: vec![comment(
                "c1",
                "p1",
                "d1",
                "Data",
                "2369-04-15T01:00:00.000Z",
            )],
            user_emails: emails,
            ..Default::default()
        };
        let handles = |parsed: &ParsedNotion| -> Vec<Option<String>> {
            let docs = gather_documents(parsed, "notion").unwrap();
            docs.threads[0]
                .rows
                .iter()
                .map(|r| r.author_handle.clone())
                .collect()
        };
        let by_address = parsed([(author.to_string(), "Data@Enterprise.test".to_string())].into());
        assert_eq!(
            handles(&by_address),
            vec![Some("email:data@enterprise.test".to_string()); 2],
            "the thread's row and the comment's"
        );
        assert_eq!(
            handles(&parsed(HashMap::new())),
            vec![Some(format!("notion:{author}")); 2]
        );
    }

    /// A database row has no body. It still needs a page document, or
    /// most of a real workspace never reaches the grid.
    #[test]
    fn a_body_less_page_still_produces_a_document() {
        let parsed = ParsedNotion {
            pages: vec![page("row1", "A row")],
            ..Default::default()
        };
        let docs = gather_documents(&parsed, "notion").unwrap();
        assert_eq!(docs.pages.len(), 1);
        assert_eq!(docs.pages[0].rows.len(), 1);
    }
}
