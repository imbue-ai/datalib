//! Emit one document per Notion page and one per comment thread. A page
//! this source does not mirror, above one it does, is a document that
//! says its content is not here ([`unmirrored_pages`]); a database is a
//! node of its own (`tree::containers`).
//!
//! Notion returns a page body already rendered as its enhanced markdown,
//! and the download step stores it whole. `enhanced.rs` reads it into
//! doc-common's blocks, each attachment slot resolved to its address in
//! the source's blob store; this puts the path above the page before
//! them, under the title every document has.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::Result;
use datalib_etl::progress::Progress;
use datalib_etl_doc_common::outline::{outline, HeadingNodes};
use datalib_etl_doc_common::{drawn, Block, Inline, Marks, Table};
use datalib_etl_render::blocks;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Lookup, RenderUnit, RenderUnits};
use datalib_etl_render::kinds::HEADING;
use datalib_etl_render::message::MessageHeader;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use super::datalib_nodes::{
    comment_author_handle, gather_documents, part_row, unmirrored_page_row, PageDocument,
    ThreadDocument,
};
use super::enhanced;
use super::parse::{in_trash, ParsedNotion};
use super::tree;
use datalib_etl_notion::ingest::db::TreeRow;
use datalib_etl_notion::ingest::ids as notion_ids;
use datalib_etl_notion::ingest::schema_raw::{remote_urls, TreeKind};

/// Bump when what this crate writes for a document changes, so that the
/// documents already stored are rendered again.
pub const RENDER_VERSION: u32 = 32;
pub fn notion_url(page_id: &str) -> String {
    format!("https://www.notion.so/{}", page_id.replace('-', ""))
}

pub fn notion_thread_url(
    page_id: &str,
    discussion_id: Option<&str>,
    anchor_block_id: Option<&str>,
) -> String {
    let pg = page_id.replace('-', "");
    let mut url = format!("https://www.notion.so/{pg}");
    match (discussion_id, anchor_block_id) {
        (Some(d), Some(a)) if !d.is_empty() => {
            url.push_str(&format!("?d={}", d.replace('-', "")));
            url.push_str(&format!("#{}", a.replace('-', "")));
        }
        (Some(d), None) if !d.is_empty() => {
            url.push_str(&format!("?d={}", d.replace('-', "")));
        }
        (_, Some(a)) if !a.is_empty() => {
            url.push_str(&format!("#{}", a.replace('-', "")));
        }
        _ => {}
    }
    url
}

/// A page's front matter: its ids, its times, and the link back to Notion.
fn page_front(title: &str, document_uuid: &str, page_id: &str, page: &Value) -> Front {
    let field = |k: &str| page.get(k).and_then(|x| x.as_str());
    Front::new()
        .name("name", title)
        .plain("provider", Provider::Notion)
        .plain("document_uuid", document_uuid)
        .text("page_id", page_id)
        .text_if("created_at", field("created_time"))
        .text_if("modified_at", field("last_edited_time"))
        .text_if("source_url", field("url"))
        .plain("source_label", "Notion")
}

/// The page's title line.
fn title_line(title: &str, document_uuid: &str, page: &Value) -> blocks::Block {
    Title {
        text: title,
        document_uuid: Some(document_uuid),
        suffix: None,
        source_url: page.get("url").and_then(|x| x.as_str()),
    }
    .block()
}

/// The line above a page naming where it sits, top first: each page,
/// database and titled block above it, up to the top of what the store
/// knows. A page links its document, mirrored or not, and a database
/// links its node in the Library tree (`tree::containers`); a titled
/// block is named and links nothing. A
/// column or a toggle is walked through and not shown. Empty for a page at
/// the top of the workspace.
fn breadcrumb(
    page_id: &str,
    tree: Lookup<'_, HashMap<String, TreeRow>>,
    stanza: &str,
) -> Option<Block> {
    let mut crumbs: Vec<Vec<Inline>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut next = tree.get(page_id).and_then(parent_of);
    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            break;
        }
        let Some(row) = tree.get(&id) else {
            break;
        };
        if let Some(title) = tree::shown_title(row) {
            let page = || {
                datalib_etl_notion::ingest::ids::page(stanza, &id, row.created_time.as_deref()).uuid
            };
            let href = match row.kind {
                Some(TreeKind::Page | TreeKind::UnmirroredPage) => {
                    Some(datalib_uri::Name::node(&page()).write())
                }
                Some(TreeKind::Database) => Some(
                    datalib_uri::Name::node(
                        &datalib_etl_notion::ingest::ids::database(stanza, &id).uuid,
                    )
                    .write(),
                ),
                Some(TreeKind::Block) | None => None,
            };
            crumbs.push(vec![Inline::Text(
                datalib_etl_render::html::without_bidi_controls(title),
                Marks {
                    link: href,
                    ..Marks::default()
                },
            )]);
        }
        next = parent_of(row);
    }
    if crumbs.is_empty() {
        return None;
    }
    crumbs.reverse();
    Some(Block::Para(crumbs.join(&Inline::plain(" › "))))
}

pub(super) fn parent_of(row: &TreeRow) -> Option<String> {
    match row.parent_type.as_deref() {
        Some("workspace") | None => None,
        Some(_) => row.parent_id.clone(),
    }
}

/// Page properties, for a page whose body is empty.
///
/// A database row's content usually *is* its properties — 71% of pages
/// in a measured workspace have no body at all — so emitting nothing
/// for them would leave most of a workspace's documents empty.
fn properties_table(page: &Value) -> Option<Block> {
    let props = page.get("properties").and_then(|v| v.as_object())?;
    let mut rows: Vec<(String, String)> = Vec::new();
    for (name, prop) in props {
        let rendered = render_property(prop);
        if !rendered.is_empty() {
            rows.push((name.clone(), rendered));
        }
    }
    if rows.is_empty() {
        return None;
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    let cell = |s: &str| vec![Block::Para(vec![Inline::plain(s)])];
    Some(Block::Table(Table {
        header: Some(vec![cell("Property"), cell("Value")]),
        rows: rows.iter().map(|(k, v)| vec![cell(k), cell(v)]).collect(),
    }))
}

fn italic(s: &str) -> Block {
    Block::Para(vec![Inline::Text(
        s.to_string(),
        Marks {
            italic: true,
            ..Marks::default()
        },
    )])
}

/// A comment's `rich_text` as runs: its text with Notion's bold, italic,
/// strikethrough, code and link. A blank line in it starts a paragraph.
fn rich_text_blocks(rt: Option<&Value>) -> Vec<Block> {
    let mut paras: Vec<Vec<Inline>> = vec![Vec::new()];
    for span in rt.and_then(|v| v.as_array()).into_iter().flatten() {
        let text = span
            .get("plain_text")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let on = |k: &str| {
            span.get("annotations")
                .and_then(|a| a.get(k))
                .and_then(|v| v.as_bool())
                == Some(true)
        };
        let marks = Marks {
            bold: on("bold"),
            italic: on("italic"),
            strike: on("strikethrough"),
            code: on("code"),
            link: span
                .get("href")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            ..Marks::default()
        };
        for (n, part) in text.split("\n\n").enumerate() {
            if n > 0 {
                paras.push(Vec::new());
            }
            if !part.is_empty() {
                let last = paras.last_mut().expect("one paragraph at least");
                last.push(Inline::Text(part.to_string(), marks.clone()));
            }
        }
    }
    paras
        .into_iter()
        .map(Block::Para)
        .filter(|p| !p.is_empty())
        .collect()
}

fn plain(rt: Option<&Value>) -> String {
    rt.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.get("plain_text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default()
}

fn render_property(prop: &Value) -> String {
    match prop.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "title" => plain(prop.get("title")),
        "rich_text" => plain(prop.get("rich_text")),
        "url" => prop
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "email" => prop
            .get("email")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "phone_number" => prop
            .get("phone_number")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "number" => prop
            .get("number")
            .and_then(|v| v.as_f64())
            .map(|n| n.to_string())
            .unwrap_or_default(),
        "checkbox" => match prop.get("checkbox").and_then(|v| v.as_bool()) {
            Some(true) => "yes".into(),
            Some(false) => "no".into(),
            None => String::new(),
        },
        "select" => prop
            .get("select")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "status" => prop
            .get("status")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "multi_select" => names_of(prop.get("multi_select")),
        "people" => names_of(prop.get("people")),
        "date" => {
            let d = prop.get("date");
            let start = d
                .and_then(|v| v.get("start"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let end = d
                .and_then(|v| v.get("end"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if end.is_empty() {
                start.into()
            } else {
                format!("{start} → {end}")
            }
        }
        "created_time" => prop
            .get("created_time")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        "last_edited_time" => prop
            .get("last_edited_time")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .into(),
        _ => String::new(),
    }
}

fn names_of(v: Option<&Value>) -> String {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.get("name").and_then(|n| n.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// A thread's front matter, and its sections: the head, the body of
/// the node `opening` where there is any, then one per comment.
fn thread_sections(
    stanza: &str,
    name: &str,
    opening: &str,
    members: &[&Value],
    anchor: Option<&str>,
    author_of: &dyn Fn(&Value) -> Option<Handle>,
) -> (Front, Vec<Section>) {
    let front = Front::new()
        .name("name", name)
        .plain("source_label", "Notion");
    let mut head = Vec::new();
    // A comment names the block it hangs off and carries no quote of
    // it, so without this the thread opens with no indication of what
    // it is about.
    if let Some(a) = anchor.filter(|a| !a.trim().is_empty()) {
        head.push(Block::Quote(vec![Block::Para(vec![Inline::plain(a)])]));
    }
    if members
        .iter()
        .any(|c| c.get("original_content_deleted").and_then(|v| v.as_bool()) == Some(true))
    {
        head.push(italic(
            "The commented-on content has been deleted upstream.",
        ));
    }
    let mut sections = Vec::new();
    if !head.is_empty() {
        sections.push(Section::says(Some(opening), drawn(&head)));
    }
    for c in members {
        let uuid = datalib_etl_notion::ingest::ids::comment(
            stanza,
            c.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            c.get("created_time").and_then(|v| v.as_str()),
        )
        .uuid;
        let author = c
            .get("display_name")
            .and_then(|d| d.get("resolved_name"))
            .and_then(|v| v.as_str())
            .unwrap_or("(unknown)");
        let when = c.get("created_time").and_then(|v| v.as_str()).unwrap_or("");
        let handle = author_of(c);
        let header = MessageHeader {
            author,
            handle: handle.as_ref(),
            stamp: Some(when),
            ..Default::default()
        };
        let mut says = vec![header.block()];
        says.extend(drawn(&rich_text_blocks(c.get("rich_text"))));
        sections.push(Section::in_box(&uuid, "msg msg--notion".to_string(), says));
    }
    (front, sections)
}

/// What `blocks` say, a line a block, for a node's search words.
fn plain_text(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(Block::text)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub const NOT_MIRRORED: &str =
    "This page is outside what this source mirrors, so its content is not here.";

/// A document for each page this source does not mirror that a mirrored
/// page is under: its title, where it sits, and that its content is not
/// here. All of them are one render unit's, `tree::RENDER_UNIT`.
pub fn unmirrored_pages(stanza: &str, tree: &HashMap<String, TreeRow>) -> Vec<RenderedDocument> {
    let inputs = datalib_etl_render::inputs::Inputs::default();
    let lookup = inputs.lookup("tree", tree);
    tree::unmirrored_pages(stanza, tree)
        .into_iter()
        .filter_map(|node| {
            let page_id = node.upstream_id.clone()?;
            let row = tree.get(&page_id)?;
            let title = node.name.clone().unwrap_or_default();
            let url = notion_url(&page_id);
            let mut problems = Vec::new();
            let rows: Vec<_> = unmirrored_page_row(stanza, row, &node, &page_id, &mut problems)
                .into_iter()
                .collect();
            let front = Front::new()
                .name("name", &title)
                .plain("provider", Provider::Notion)
                .plain("document_uuid", &node.uuid)
                .text("page_id", &page_id)
                .text_if("created_at", row.created_time.as_deref())
                .text("source_url", &url)
                .plain("source_label", "Notion");
            let title = Title {
                text: &title,
                document_uuid: Some(&node.uuid),
                suffix: None,
                source_url: Some(&url),
            };
            let mut says = vec![title.block()];
            says.extend(drawn(&Vec::from_iter(breadcrumb(&page_id, lookup, stanza))));
            says.push(blocks::note(NOT_MIRRORED));
            let sections = vec![Section::says(Some(&node.uuid), says)];
            Some(RenderedDocument {
                heading: None,
                text_hash_blake3: None,
                document_uuid: node.uuid.clone(),
                source_id: stanza.to_string(),
                render_unit_key: Some(tree::RENDER_UNIT.to_string()),
                render_version: RENDER_VERSION,
                rows,
                front,
                sections,
                edges: Vec::new(),
                contact: None,
                filings: Vec::new(),
                photos: Vec::new(),
                images: Vec::new(),
                problems,
            })
        })
        .collect()
}

/// Renders `parsed`. `blob_step` is the step whose blob store holds the
/// pages' uploads, the one whose raw store they were read from
/// ([`datalib_etl::blob_cas::step_of_tree`]).
pub fn render_notion(
    parsed: &ParsedNotion,
    stanza: &str,
    blob_step: &str,
    progress: &Progress,
    on_doc_complete: &mut dyn FnMut(RenderedDocument) -> Result<()>,
) -> Result<RenderSummary> {
    let mut summary = RenderSummary::default();
    if parsed.pages.is_empty() && parsed.comments.is_empty() {
        return Ok(summary);
    }

    let docs = gather_documents(parsed, stanza)?;
    let pages_by_id: HashMap<&str, &Value> = parsed
        .pages
        .iter()
        .filter_map(|p| p.get("id").and_then(|v| v.as_str()).map(|id| (id, p)))
        .collect();

    for doc in &docs.pages {
        let PageDocument {
            page_uuid,
            document_uuid,
            page_title,
            inputs,
            inside,
            ..
        } = doc;
        let Some(page) = pages_by_id.get(page_uuid.as_str()) else {
            continue;
        };
        let src = inputs
            .lookup("page_markdown", &parsed.markdown_by_page)
            .get(page_uuid);
        let remote = src.map(|src| remote_urls(src)).unwrap_or_default();
        let cx = enhanced::Context {
            stanza,
            blob_step,
            remote: &remote,
            tree: inputs.lookup("tree", &parsed.tree),
            users: inputs.lookup("users", &parsed.user_names),
            emails: inputs.lookup("users", &parsed.user_emails),
        };
        let body = src.map(|m| enhanced::to_blocks(m, &cx)).unwrap_or_default();
        let mut blocks: Vec<Block> = Vec::new();
        if in_trash(page) {
            blocks.push(italic("This page is in Notion's trash."));
        }
        blocks.extend(breadcrumb(
            page_uuid,
            inputs.lookup("tree", &parsed.tree),
            stanza,
        ));
        if body.iter().all(Block::is_empty) {
            blocks.extend(properties_table(page));
        } else {
            blocks.extend(body);
        }
        let headings = HeadingNodes::new(HEADING, outline(&blocks), stanza, inside, |h| {
            datalib_etl_notion::ingest::ids::heading(stanza, h.natural_key(page_uuid))
        });
        let front = page_front(page_title, document_uuid, page_uuid, page);
        let first_heading = headings.outline.first().map_or(blocks.len(), |h| h.at);
        let mut top = vec![title_line(page_title, document_uuid, page)];
        top.extend(drawn(&blocks[..first_heading]));
        let mut rows = doc.rows.clone();
        let mut problems = doc.problems.clone();
        // The page's title and its text above its first heading are the
        // opening's body, a node of its own; each heading's part is the
        // heading's. Every page has one, so its id holds still when the
        // first heading comes or goes.
        let opening = parts::opening(
            notion_ids::opening(stanza, notion_ids::KIND_PAGE, page_uuid),
            stanza,
            inside,
        );
        let opening_text = std::iter::once(page_title.clone())
            .chain(std::iter::once(plain_text(&blocks[..first_heading])))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let mut sections = vec![Section::says(Some(&opening.uuid), top)];
        rows.extend(part_row(
            stanza,
            page_uuid,
            document_uuid,
            &opening,
            opening_text,
            &mut problems,
        ));
        let class = msg_class(Provider::Notion, &[PAGE_PART]);
        for (node, part) in headings.parts(blocks.len()) {
            let part = &blocks[part];
            sections.push(Section::in_box(&node.uuid, class.clone(), drawn(part)));
            rows.extend(part_row(
                stanza,
                page_uuid,
                document_uuid,
                node,
                plain_text(part),
                &mut problems,
            ));
        }

        on_doc_complete(RenderedDocument {
            heading: None,
            text_hash_blake3: None,
            document_uuid: document_uuid.clone(),
            source_id: stanza.to_string(),
            render_unit_key: Some(page_uuid.clone()),
            render_version: RENDER_VERSION,
            rows,
            front,
            sections,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems,
        })?;
        summary.render_units.push(RenderUnit {
            key: page_uuid.clone(),
            inputs: inputs.declared(),
        });
        summary.rendered += 1;
        progress.inc(1);
    }

    let mut by_disc: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for c in &parsed.comments {
        if let Some(d) = c.get("discussion_id").and_then(|v| v.as_str()) {
            if !d.is_empty() {
                by_disc.entry(d).or_default().push(c);
            }
        }
    }
    for doc in &docs.threads {
        let ThreadDocument {
            discussion_uuid,
            document_uuid,
            name,
            inputs,
            ..
        } = doc;
        let Some(members) = by_disc.get(discussion_uuid.as_str()) else {
            continue;
        };
        let anchors = inputs.lookup("comment_anchors", &parsed.anchor_text);
        let anchor = doc
            .anchor_block_uuid
            .as_deref()
            .and_then(|b| anchors.get(b))
            .map(String::as_str);
        let emails = inputs.lookup("users", &parsed.user_emails);
        let author_of = |c: &Value| comment_author_handle(c, emails);
        let opening = parts::opening(
            notion_ids::opening(stanza, notion_ids::KIND_DISCUSSION, discussion_uuid),
            stanza,
            &doc.inside,
        );
        let (front, sections) =
            thread_sections(stanza, name, &opening.uuid, members, anchor, &author_of);
        let mut rows = doc.rows.clone();
        let mut problems = doc.problems.clone();
        if sections
            .iter()
            .any(|s| s.uuid.as_deref() == Some(opening.uuid.as_str()))
        {
            rows.extend(part_row(
                stanza,
                discussion_uuid,
                document_uuid,
                &opening,
                anchor.unwrap_or_default().to_string(),
                &mut problems,
            ));
        }
        on_doc_complete(RenderedDocument {
            heading: None,
            text_hash_blake3: None,
            document_uuid: document_uuid.clone(),
            source_id: stanza.to_string(),
            render_unit_key: Some(discussion_uuid.clone()),
            render_version: RENDER_VERSION,
            rows,
            front,
            sections,
            edges: Vec::new(),
            contact: None,
            filings: Vec::new(),
            photos: Vec::new(),
            images: Vec::new(),
            problems,
        })?;
        summary.render_units.push(RenderUnit {
            key: discussion_uuid.clone(),
            inputs: inputs.declared(),
        });
        summary.rendered += 1;
        progress.inc(1);
    }
    Ok(summary)
}

#[derive(Debug, Default, Clone)]
pub struct RenderSummary {
    pub rendered: usize,
    /// Every render unit rendered, with what it read — page ids and
    /// discussion ids, for the caller to declare.
    pub render_units: RenderUnits,
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_notion::ingest::db::RawDb;
    use datalib_etl_render::section::join;
    use serde_json::json;
    use tempfile::tempdir;

    fn crumbs(page_id: &str, tree: Lookup<'_, HashMap<String, TreeRow>>) -> String {
        breadcrumb(page_id, tree, "notion")
            .map(|b| {
                datalib_etl_render::blocks::draw(&drawn(&[b]))
                    .trim_end()
                    .to_string()
            })
            .unwrap_or_default()
    }

    fn props(page: &Value) -> String {
        properties_table(page)
            .map(|b| {
                datalib_etl_render::blocks::draw(&drawn(&[b]))
                    .trim_end()
                    .to_string()
            })
            .unwrap_or_default()
    }

    fn thread_markdown(
        stanza: &str,
        name: &str,
        members: &[&Value],
        anchor: Option<&str>,
        author_of: &dyn Fn(&Value) -> Option<Handle>,
    ) -> String {
        join(&thread_sections(stanza, name, "opening", members, anchor, author_of).1)
    }

    /// A page links an upload by its key, and the key resolves to the bytes
    /// the store holds; the page never names the upstream slot.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stored_upload_is_linked_by_its_key_which_resolves() {
        use datalib_etl::blob_cas::{
            cas_path_for, edges_of, step_of_store, sync_refs, BlobCas, Since,
        };
        use datalib_etl_notion::ingest::db::{PageMarkdownUpsert, PageUpsert};
        const SLOT: &str =
            "https://prod-files-secure.s3.us-west-2.amazonaws.com/ws/9c/viewscreen.png";
        let dir = tempdir().unwrap();
        let db_file = dir.path().join("notion-api.doltlite_db");
        let db = RawDb::open(&db_file).await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_pages(
            &mut tx,
            &[PageUpsert {
                id: "p1".into(),
                payload: json!({"id": "p1", "object": "page",
                "properties": {"title": {"type": "title", "title": [{"plain_text": "Bridge"}]}}})
                .to_string(),
                ..Default::default()
            }],
            &datalib_time::IsoOffsetTimestamp::now_local(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        // Stored as the fetcher stores it: the body with its link already
        // the unsigned slot, and the slot listed as an attachment.
        let mut tx = db.pool().begin().await.unwrap();
        db.store_body(
            &mut tx,
            &PageMarkdownUpsert {
                id: "p1".into(),
                markdown: format!("![main viewer]({SLOT})\n"),
                ..Default::default()
            },
            &[SLOT.to_string()],
            true,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let edges = db.load_attachments().await.unwrap();
        assert_eq!(edges.len(), 1, "the body names one attachment");
        let blake3 = db
            .cas()
            .put(b"\x89PNG\r\n\x1a\nviewscreen", Some("image/png"))
            .await
            .unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        db.store_blob(&mut tx, &edges[0].id, &blake3).await.unwrap();
        tx.commit().await.unwrap();
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test fixture")
            .await
            .unwrap();
        db.close().await;

        let parsed = super::super::parse::parse_api_dir(
            &db_file,
            datalib_etl_render::inputs::RawRange::cold(),
        )
        .unwrap();
        let step = step_of_store(&db_file);
        let mut pages = Vec::new();
        render_notion(
            &parsed,
            "notion",
            &step,
            &Progress::noop(),
            &mut |md: RenderedDocument| {
                if md.rows.iter().any(|r| r.kind == crate::kinds::NOTION_PAGE) {
                    pages.push(join(&md.sections));
                }
                Ok(())
            },
        )
        .unwrap();
        let md = pages.first().expect("the page rendered");
        let key = datalib_blob_store::ref_address(&step, "notion_attachments", SLOT);
        assert!(
            md.contains(&format!("![main viewer]({key})")),
            "linked by its key: {md}"
        );
        assert!(!md.contains(SLOT), "not at the upstream slot: {md}");

        // This fixture commits without a seal, so it fills the keys as the
        // next `--prepare` would.
        let raw = datalib_etl::doltlite_raw::open_bare(&db_file)
            .await
            .unwrap();
        let cas = BlobCas::open(&cas_path_for(&db_file)).await.unwrap();
        let edges = edges_of(&raw).await.unwrap();
        sync_refs(&raw, cas.pool(), &edges, Since::Everything)
            .await
            .unwrap();
        cas.close().await;
        raw.close().await;
        let held =
            datalib_blob_store::read_ref(&cas_path_for(&db_file), "notion_attachments", SLOT, None)
                .await
                .unwrap()
                .expect("the key resolves");
        assert_eq!(datalib_etl::blob_cas::blake3_hex(&held.bytes), blake3);
    }

    fn node(kind: TreeKind, title: Option<&str>, parent: (&str, &str)) -> TreeRow {
        TreeRow {
            kind: Some(kind),
            title: title.map(String::from),
            parent_type: Some(parent.0.into()),
            parent_id: Some(parent.1.into()),
            created_time: None,
        }
    }

    /// A row's path climbs its database to the page above, through a
    /// column that shows nothing, and declares every `tree` row it read,
    /// so a rename anywhere above re-renders the row.
    #[test]
    fn the_path_above_a_row_names_its_database_and_pages() {
        let tree: HashMap<String, TreeRow> = [
            (
                "row",
                node(TreeKind::Page, Some("Picard"), ("data_source_id", "db")),
            ),
            (
                "db",
                node(
                    TreeKind::Database,
                    Some("Crew [manifest]"),
                    ("block_id", "col"),
                ),
            ),
            ("col", node(TreeKind::Block, None, ("page_id", "bridge"))),
            (
                "bridge",
                node(TreeKind::Page, Some("Bridge"), ("workspace", "workspace")),
            ),
        ]
        .into_iter()
        .map(|(id, row)| (id.to_string(), row))
        .collect();
        let inputs = datalib_etl_render::inputs::Inputs::default();
        let line = crumbs("row", inputs.lookup("tree", &tree));
        let bridge = datalib_etl_notion::ingest::ids::page("notion", "bridge", None).uuid;
        let db = datalib_etl_notion::ingest::ids::database("notion", "db").uuid;
        assert_eq!(
            line,
            format!("[Bridge](datalib:node/{bridge}) › [Crew \\[manifest\\]](datalib:node/{db})")
        );
        let read: Vec<String> = inputs.declared().into_iter().map(|i| i.id).collect();
        assert_eq!(read, ["bridge", "col", "db", "row"]);
    }

    /// A page above a root that roots mode placed but does not mirror is
    /// a document that says its content is not here, and its crumb links
    /// it; a titled block is named and links nothing.
    #[test]
    fn a_page_this_source_does_not_mirror_is_a_document_that_says_so() {
        let tree: HashMap<String, TreeRow> = [
            (
                "debrief",
                node(TreeKind::Page, Some("Debrief"), ("block_id", "toggle")),
            ),
            (
                "toggle",
                node(TreeKind::Block, Some("Agenda"), ("page_id", "wiki")),
            ),
            (
                "wiki",
                node(
                    TreeKind::UnmirroredPage,
                    Some("Wiki"),
                    ("workspace", "workspace"),
                ),
            ),
        ]
        .into_iter()
        .map(|(id, row)| (id.to_string(), row))
        .collect();
        let inputs = datalib_etl_render::inputs::Inputs::default();
        let wiki = datalib_etl_notion::ingest::ids::page("notion", "wiki", None).uuid;
        assert_eq!(
            crumbs("debrief", inputs.lookup("tree", &tree)),
            format!("[Wiki](datalib:node/{wiki}) › Agenda")
        );
        assert_eq!(tree::containers("notion", &tree), []);
        let [doc] = &unmirrored_pages("notion", &tree)[..] else {
            panic!("one document, the wiki's")
        };
        assert_eq!(doc.document_uuid, wiki);
        assert_eq!(doc.render_unit_key.as_deref(), Some(tree::RENDER_UNIT));
        let [row] = &doc.rows[..] else {
            panic!("its own row alone: {:?}", doc.rows)
        };
        assert_eq!(
            (row.uuid.as_str(), row.is_document, row.is_place),
            (wiki.as_str(), true, true)
        );
        assert_eq!(row.document_uuid.as_deref(), Some(wiki.as_str()));
        assert_eq!(row.name.as_deref(), Some("Wiki"));
        let md: String = doc.sections.iter().map(|s| s.md()).collect();
        assert!(md.contains(NOT_MIRRORED), "{md}");
        assert!(doc.problems.is_empty(), "{:?}", doc.problems);
    }

    fn top_page(title: &str) -> Value {
        json!({
            "id": title,
            "object": "page",
            "properties": {"title": {"type": "title", "title": [{"plain_text": title}]}},
        })
    }

    fn top_row(title: &str) -> (String, TreeRow) {
        (
            title.to_string(),
            node(TreeKind::Page, Some(title), ("workspace", "workspace")),
        )
    }

    fn render(parsed: &ParsedNotion) -> (Vec<RenderedDocument>, RenderSummary) {
        let mut emitted: Vec<RenderedDocument> = Vec::new();
        let mut on_doc = |md: RenderedDocument| {
            emitted.push(md);
            Ok(())
        };
        let summary = render_notion(
            parsed,
            "notion",
            "notion/ingest",
            &Progress::noop(),
            &mut on_doc,
        )
        .unwrap();
        (emitted, summary)
    }

    /// A page's title and text are the body of its opening, a node of
    /// its own under the page's, even with no heading after them.
    #[test]
    fn a_pages_text_is_its_openings_body() {
        let parsed = ParsedNotion {
            pages: vec![top_page("Bridge")],
            tree: [top_row("Bridge")].into_iter().collect(),
            ..Default::default()
        };
        let (emitted, _) = render(&parsed);
        let [page] = &emitted[..] else {
            panic!("the page alone: {emitted:?}")
        };
        let own = page.rows.iter().find(|r| r.is_document).expect("its row");
        let opening = page
            .rows
            .iter()
            .find(|r| r.kind == "Opening")
            .expect("its opening");
        assert_eq!(opening.parent_uuid, Some(own.uuid.clone()));
        assert_eq!(opening.document_uuid, Some(page.document_uuid.clone()));
        let shape: Vec<Option<&str>> = page.sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(shape, [Some(opening.uuid.as_str())]);
        assert!(
            page.sections[0].md().contains("Bridge"),
            "the title and text"
        );
    }

    /// A heading is a row under the heading above it, and its part of the
    /// page, up to the next heading, is a block boxed under that row; the
    /// text above the first heading is the opening's.
    #[test]
    fn a_heading_is_a_row_and_its_part_a_block_of_its_own() {
        let body = "Intro\n# Mission\nOrders\n## Day 1\nArrival\n# Crew\nWorf";
        let parsed = ParsedNotion {
            pages: vec![top_page("Bridge")],
            tree: [top_row("Bridge")].into_iter().collect(),
            markdown_by_page: [("Bridge".to_string(), body.to_string())].into(),
            ..Default::default()
        };
        let (emitted, _) = render(&parsed);
        let [page] = &emitted[..] else {
            panic!("the page alone: {emitted:?}")
        };
        let row = |name: &str| {
            page.rows
                .iter()
                .find(|r| r.kind == "Heading" && r.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("no heading {name}: {:?}", page.rows))
        };
        let own = page.rows.iter().find(|r| r.is_document).expect("its row");
        let (mission, day, crew) = (row("Mission"), row("Day 1"), row("Crew"));
        assert_eq!(mission.parent_uuid, Some(own.uuid.clone()));
        assert_eq!(day.parent_uuid, Some(mission.uuid.clone()));
        assert_eq!(crew.parent_uuid, Some(own.uuid.clone()));
        assert_eq!(day.document_uuid, Some(page.document_uuid.clone()));
        let shape: Vec<(Option<&str>, String)> = page
            .sections
            .iter()
            .map(|s| (s.uuid.as_deref(), s.md().trim_end().to_string()))
            .collect();
        let opening = page.rows.iter().find(|r| r.kind == "Opening");
        assert_eq!(shape[0].0, opening.map(|r| r.uuid.as_str()));
        assert!(shape[0].1.ends_with("Intro"), "{shape:?}");
        assert_eq!(
            shape[1..],
            [
                (Some(mission.uuid.as_str()), "# Mission\n\nOrders"),
                (Some(day.uuid.as_str()), "## Day 1\n\nArrival"),
                (Some(crew.uuid.as_str()), "# Crew\n\nWorf"),
            ]
            .map(|(uuid, md)| (uuid, md.to_string()))
        );
    }

    /// A run that names a page writes that page alone.
    #[test]
    fn a_run_that_names_a_page_writes_it_alone() {
        let parsed = ParsedNotion {
            pages: vec![top_page("Bridge")],
            tree: [top_row("Bridge")].into_iter().collect(),
            render: Some(["Bridge".to_string()].into_iter().collect()),
            ..Default::default()
        };
        let (emitted, _) = render(&parsed);
        let keys: Vec<_> = emitted
            .iter()
            .map(|d| d.render_unit_key.as_deref())
            .collect();
        assert_eq!(keys, [Some("Bridge")]);
    }

    /// A trashed page stays in the mirror, so its document has to say
    /// Notion no longer shows it. A page not in the trash says nothing.
    #[test]
    fn a_trashed_page_says_so_under_its_title() {
        let mut gone = top_page("Gone");
        gone["in_trash"] = json!(true);
        let parsed = ParsedNotion {
            pages: vec![gone, top_page("Kept")],
            ..Default::default()
        };
        let (emitted, _) = render(&parsed);
        let body = |key: &str| {
            let doc = emitted
                .iter()
                .find(|d| d.render_unit_key.as_deref() == Some(key))
                .unwrap();
            join(&doc.sections)
        };
        const NOTE: &str = "*This page is in Notion's trash.*";
        assert!(body("Gone").contains(NOTE), "{}", body("Gone"));
        assert!(!body("Kept").contains(NOTE), "{}", body("Kept"));
    }

    /// A page at the top has no path, and one whose parent this
    /// credential cannot see stops there rather than at a blank crumb.
    #[test]
    fn the_path_stops_at_the_top_of_what_is_known() {
        let tree: HashMap<String, TreeRow> = [
            (
                "top",
                node(TreeKind::Page, Some("Bridge"), ("workspace", "workspace")),
            ),
            (
                "shared",
                node(TreeKind::Page, Some("Away team"), ("page_id", "hidden")),
            ),
            (
                "hidden",
                TreeRow {
                    kind: Some(TreeKind::Block),
                    title: None,
                    parent_type: None,
                    parent_id: None,
                    created_time: None,
                },
            ),
        ]
        .into_iter()
        .map(|(id, row)| (id.to_string(), row))
        .collect();
        let inputs = datalib_etl_render::inputs::Inputs::default();
        assert_eq!(crumbs("top", inputs.lookup("tree", &tree)), "");
        assert_eq!(crumbs("shared", inputs.lookup("tree", &tree)), "");
    }

    /// A database row's properties are its content. Rendering nothing
    /// for a body-less page would drop most of a real workspace.
    #[test]
    fn a_body_less_page_renders_its_properties() {
        let page = json!({"id":"p1","properties":{
            "Name":{"type":"title","title":[{"plain_text":"Standup Notes"}]},
            "Status":{"type":"select","select":{"name":"Active"}},
            "Empty":{"type":"rich_text","rich_text":[]}
        }});
        let t = props(&page);
        assert!(t.contains("| Name | Standup Notes |"), "{t}");
        assert!(t.contains("| Status | Active |"), "{t}");
        assert!(!t.contains("Empty"), "empty properties are omitted: {t}");
    }

    /// Every row of a page and of a thread names the document it rides
    /// on. The row and the writer once named a thread's document apart,
    /// and a user saw a 404 preview.
    #[test]
    fn every_row_names_the_document_it_rides_on() {
        let page = "b1d6e000-1701-4d00-8000-000000000001";
        let disc = "d0000001-1701-4d00-8000-000000000001";
        let parsed = ParsedNotion {
            pages: vec![json!({
                "id": page,
                "object": "page",
                "properties": {"title": {"type": "title", "title": [{"plain_text": "Handbook"}]}},
            })],
            comments: vec![json!({
                "id": "c1",
                "page_id": page,
                "discussion_id": disc,
                "created_time": "2369-04-15T01:00:00.000Z",
                "display_name": {"resolved_name": "Data"},
                "rich_text": [{"plain_text": "hi"}],
                "parent": {"type": "block_id", "block_id": "b1"},
            })],
            ..Default::default()
        };
        let mut emitted: Vec<RenderedDocument> = Vec::new();
        let mut on_doc = |md: RenderedDocument| {
            emitted.push(md);
            Ok(())
        };
        render_notion(
            &parsed,
            "notion",
            "notion/ingest",
            &Progress::noop(),
            &mut on_doc,
        )
        .unwrap();
        assert_eq!(emitted.len(), 2, "a page and a thread");
        for md in &emitted {
            for r in &md.rows {
                assert_eq!(
                    r.document_uuid.as_deref(),
                    Some(md.document_uuid.as_str()),
                    "row {}",
                    r.uuid
                );
            }
        }
    }

    /// What a thread shows above its first comment is the body of its
    /// opening, a node under the thread's; a thread with nothing there
    /// has no opening, and each comment is its own node's body.
    #[test]
    fn a_threads_head_is_its_openings_body() {
        let page = "b1d6e000-1701-4d00-8000-000000000001";
        let comment = |disc: &str, deleted: bool| {
            json!({
                "id": format!("c-{disc}"),
                "page_id": page,
                "discussion_id": disc,
                "created_time": "2369-04-15T01:00:00.000Z",
                "original_content_deleted": deleted,
                "display_name": {"resolved_name": "Data"},
                "rich_text": [{"plain_text": "hi"}],
            })
        };
        let parsed = ParsedNotion {
            pages: vec![json!({
                "id": page,
                "object": "page",
                "properties": {"title": {"type": "title", "title": [{"plain_text": "Handbook"}]}},
            })],
            comments: vec![comment("d-gone", true), comment("d-plain", false)],
            ..Default::default()
        };
        let (emitted, _) = render(&parsed);
        let thread = |disc: &str| {
            emitted
                .iter()
                .find(|md| md.render_unit_key.as_deref() == Some(disc))
                .unwrap_or_else(|| panic!("no thread {disc}"))
        };
        let shape = |md: &RenderedDocument| -> Vec<(String, Option<String>)> {
            md.sections
                .iter()
                .map(|s| {
                    let row = md
                        .rows
                        .iter()
                        .find(|r| Some(r.uuid.as_str()) == s.uuid.as_deref())
                        .unwrap_or_else(|| panic!("{:?} has no row", s.uuid));
                    (row.kind.to_string(), row.parent_uuid.clone())
                })
                .collect()
        };
        let gone = thread("d-gone");
        let own = gone.rows[0].uuid.clone();
        assert_eq!(
            shape(gone),
            [
                ("Opening".to_string(), Some(own.clone())),
                ("Notion Comment".to_string(), Some(own)),
            ]
        );
        assert!(gone.sections[0].md().contains("deleted upstream"));
        let plain = thread("d-plain");
        assert_eq!(
            shape(plain),
            [(
                "Notion Comment".to_string(),
                Some(plain.rows[0].uuid.clone())
            )]
        );
    }

    /// The quoted block leads the thread file, so a reader sees what
    /// the discussion is about before the first reply.
    #[test]
    fn a_thread_file_opens_with_the_quoted_block() {
        let c = json!({"id": "c1", "created_time": "2369-04-15T01:00:00.000Z",
                       "display_name": {"resolved_name": "Data"},
                       "rich_text": [{"plain_text": "Recommend recalibration"}]});
        let md = thread_markdown(
            "notion",
            "Handbook",
            &[&c],
            Some("Warp core alignment"),
            &|_| Handle::email("data@enterprise.test"),
        );
        assert!(md.contains("> Warp core alignment"), "{md}");
        assert!(md.find("> Warp core alignment") < md.find("Recommend recalibration"));
        assert!(
            md.contains(
                "## [Data](mailto:data@enterprise.test \"Data <data@enterprise.test>\") <time"
            ),
            "an author with an address is a chip: {md}"
        );
    }

    /// A comment, its author, the block it hangs off and a property are
    /// text in Notion's API, so none of it may open a tag.
    #[test]
    fn a_thread_and_properties_in_markup_render_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let escaped = "&lt;script&gt;x&lt;/script&gt; &amp; co";
        let c = json!({"id": "c1", "created_time": "2369-04-15T01:00:00.000Z",
                       "display_name": {"resolved_name": MARKUP},
                       "rich_text": [{"plain_text": MARKUP}]});
        let md = thread_markdown("notion", "Handbook", &[&c], Some(MARKUP), &|_| None);
        let body = md.as_str();
        assert!(!body.contains("<script>"), "{md}");
        assert!(body.starts_with(&format!("> {escaped}\n")), "{md}");
        assert!(
            body.contains(&format!(
                "## <span class=\"msg-author\">{escaped}</span> <time"
            )),
            "{md}"
        );
        assert!(body.contains(&format!("\n{escaped}\n")), "{md}");

        let page = json!({"id":"p1","properties":{
            MARKUP: {"type":"rich_text","rich_text":[{"plain_text": "a | b\n<b>c</b>"}]}
        }});
        let t = props(&page);
        assert!(
            t.contains(&format!("| {escaped} | a \\| b<br>&lt;b&gt;c&lt;/b&gt; |")),
            "{t}"
        );
    }

    /// `original_content_deleted` is a real upstream signal: the thing
    /// the comment was about is gone. Say so rather than rendering a
    /// thread that appears to be about nothing.
    #[test]
    fn a_thread_whose_anchor_was_deleted_says_so() {
        let c = json!({"id": "c1", "created_time": "2369-04-15T01:00:00.000Z",
                       "original_content_deleted": true,
                       "display_name": {"resolved_name": "Data"},
                       "rich_text": [{"plain_text": "hi"}]});
        let md = thread_markdown("notion", "Handbook", &[&c], None, &|_| None);
        assert!(md.contains("deleted upstream"), "{md}");
    }

    /// A comment's `rich_text` is runs with Notion's annotations; it was
    /// read as plain text, which dropped its bold, code and links.
    #[test]
    fn a_comment_keeps_its_bold_code_and_links_and_its_paragraphs() {
        let run = |text: &str, bold: bool, code: bool, href: Option<&str>| {
            json!({"type": "text", "plain_text": text, "href": href,
                   "annotations": {"bold": bold, "italic": false,
                                   "strikethrough": false, "code": code}})
        };
        let c = json!({"id": "c1", "created_time": "2369-04-15T01:00:00.000Z",
        "display_name": {"resolved_name": "Riker"},
        "rich_text": [
            run("Recommend we ", false, false, None),
            run("lower sensor gain", true, false, None),
            run(" in ", false, false, None),
            run("warp.db", false, true, None),
            run(".\n\nSee ", false, false, None),
            run("the log", false, false, Some("https://example.test/log")),
        ]});
        let md = thread_markdown("notion", "Handbook", &[&c], None, &|_| None);
        assert!(
            md.contains(
                "\nRecommend we **lower sensor gain** in `warp.db`.\n\n\
                 See [the log](https://example.test/log)\n"
            ),
            "{md}"
        );
    }
}
