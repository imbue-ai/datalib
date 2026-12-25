//! A page as a document: its title, the path above it and its body, with a
//! node for each heading; and a page this source does not mirror, above one
//! it does, as a document that says its content is not here.

use anyhow::{Context, Result};
use datalib_etl_doc_common::outline::{outline, Document, HeadingNodes};
use datalib_etl_doc_common::{drawn, Block, Inline, Marks, Table};
use datalib_etl_notion::ingest::ids;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::html::without_bidi_controls;
use datalib_etl_render::kinds::HEADING;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::{msg_class, Section, PAGE_PART};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_schema::data_nodes::DataNodeRow;
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::providers::Provider;
use serde_json::Value;

use super::tree::{self, Entry};

/// Bump when what this crate writes for a node changes, so that the nodes
/// already stored are built again.
pub const RENDER_VERSION: u32 = 34;
pub const SOURCE_LABEL: &str = "Notion";

fn notion_url(page_id: &str) -> String {
    format!("https://www.notion.so/{}", page_id.replace('-', ""))
}

pub fn notion_thread_url(page_id: &str, discussion_id: &str, block_id: Option<&str>) -> String {
    let mut url = notion_url(page_id);
    url.push_str(&format!("?d={}", discussion_id.replace('-', "")));
    if let Some(block) = block_id {
        url.push_str(&format!("#{}", block.replace('-', "")));
    }
    url
}

/// The row of `node`, in the document `document`.
pub(super) fn row(node: &DataNodeRow, document: &str) -> DatalibNodeBuilder {
    DatalibNode::builder()
        .node(node)
        .provider(Provider::Notion)
        .source_label(SOURCE_LABEL)
        .document_uuid(document.to_string())
}

/// `row`, in the document `document`, as a node that says `section`.
pub(super) fn part(
    source_id: &str,
    document: &str,
    row: DatalibNodeBuilder,
    section: Option<Section>,
) -> Result<NodeParts> {
    let mut problems = Vec::new();
    let row = row.build_or_record(source_id, document, &mut problems);
    let row = row.with_context(|| format!("a node of {document}: {problems:?}"))?;
    Ok(NodeParts {
        section,
        problems,
        ..NodeParts::of(DatalibNode {
            source_id: Some(source_id.to_string()),
            ..row
        })
    })
}

/// The page `id`, `above` it what it is under, and a node for each heading
/// of its `body`.
pub fn page(
    source_id: &str,
    id: &str,
    page: &Value,
    above: &[Entry],
    author: Option<Handle>,
    body: Vec<Block>,
) -> Result<Vec<NodeParts>> {
    let text = |key: &str| page[key].as_str().map(String::from);
    let (created, url) = (text("created_time"), text("url"));
    let title = title_of(page);
    let uuid = ids::page(source_id, id, created.as_deref()).uuid;
    let own = DataNodeRow::new(&uuid, source_id, crate::kinds::NOTION_PAGE)
        .named(title.clone())
        .upstream(ids::KIND_PAGE, id, None);
    let document = Document::new(own, &tree::below(source_id, above));

    let mut blocks: Vec<Block> = Vec::new();
    if page["in_trash"] == true {
        blocks.push(italic("This page is in Notion's trash."));
    }
    blocks.extend(breadcrumb(source_id, above));
    if body.iter().all(Block::is_empty) {
        blocks.extend(properties_table(page));
    } else {
        blocks.extend(body);
    }
    let headings = HeadingNodes::new(HEADING, outline(&blocks), source_id, &document, |h| {
        ids::heading(source_id, h.natural_key(id))
    });
    let first_heading = headings.outline.first().map_or(blocks.len(), |h| h.at);

    let front = Front::new()
        .name("name", &title)
        .plain("provider", Provider::Notion)
        .plain("document_uuid", &uuid)
        .text("page_id", id)
        .text_if("created_at", created.as_deref())
        .text_if("modified_at", page["last_edited_time"].as_str())
        .text_if("source_url", url.as_deref())
        .plain("source_label", SOURCE_LABEL);
    let row_of_page = row(&document.node, &uuid)
        .item_count(Some(1))
        .created_at(created)
        .modified_at(text("last_edited_time"))
        .author_handle(author.map(|h| h.as_str().to_string()))
        .words(title.as_str())
        .source_url(notion_url(id));
    // The page's title and its text above its first heading are the
    // page's own body; each heading's part is the heading's.
    let top = &blocks[..first_heading];
    let mut nodes = vec![document_part(
        source_id,
        &document.node,
        row_of_page,
        front,
        url.as_deref(),
        drawn(top),
    )?];
    let class = msg_class(Provider::Notion, &[PAGE_PART]);
    for (i, (node, at)) in headings.parts(blocks.len()).into_iter().enumerate() {
        let says = &blocks[at];
        let section = Section::in_box(&node.uuid, class.clone(), drawn(says));
        let section = section.at(OrderKey::position(i + 1));
        let row = row(node, &uuid).words(plain_text(says));
        nodes.push(part(source_id, &uuid, row, Some(section))?);
    }
    Ok(nodes)
}

const NOT_MIRRORED: &str =
    "This page is outside what this source mirrors, so its content is not here.";

/// A page this source does not mirror, under what is `above` it.
pub fn unmirrored_page(source_id: &str, page: &Entry, above: &[Entry]) -> Result<NodeParts> {
    let node = page.node(source_id).context("it is no page")?;
    let node = Document::new(node, &tree::below(source_id, above)).node;
    let title = node.name.clone().unwrap_or_default();
    let url = notion_url(&page.id);
    let front = Front::new()
        .name("name", &title)
        .plain("provider", Provider::Notion)
        .plain("document_uuid", &node.uuid)
        .text("page_id", &page.id)
        .text_if("created_at", page.created_time.as_deref())
        .text("source_url", &url)
        .plain("source_label", SOURCE_LABEL);
    let mut says = drawn(&Vec::from_iter(breadcrumb(source_id, above)));
    says.push(blocks::note(NOT_MIRRORED));
    let row = row(&node, &node.uuid)
        .item_count(Some(0))
        .created_at(page.created_time.clone())
        .words(title)
        .source_url(url.clone());
    document_part(source_id, &node, row, front, Some(&url), says)
}

/// The page `node` as its own document, saying its title and then `says`.
fn document_part(
    source_id: &str,
    node: &DataNodeRow,
    row: DatalibNodeBuilder,
    front: Front,
    url: Option<&str>,
    says: Vec<blocks::Block>,
) -> Result<NodeParts> {
    let title = Title {
        text: node.name.as_deref().unwrap_or_default(),
        document_uuid: Some(&node.uuid),
        suffix: None,
        source_url: url,
    };
    let section = Section::says(Some(&node.uuid), vec![title.block()]).then(says);
    let section = section.at(OrderKey::position(0));
    let document = Some(DocumentFacts {
        front,
        ..DocumentFacts::default()
    });
    Ok(NodeParts {
        document,
        ..part(source_id, &node.uuid, row.is_document(true), Some(section))?
    })
}

/// The line above a page naming where it sits, top first: each page,
/// database and titled block above it. A page and a database link their
/// node; a titled block is named and links nothing. `None` for a page at
/// the top of the workspace.
fn breadcrumb(source_id: &str, above: &[Entry]) -> Option<Block> {
    let crumbs = above.iter().filter_map(|e| {
        let marks = Marks {
            link: e.link(source_id),
            ..Marks::default()
        };
        Some(vec![Inline::Text(without_bidi_controls(e.shown()?), marks)])
    });
    let crumbs: Vec<Vec<Inline>> = crumbs.collect();
    (!crumbs.is_empty()).then(|| Block::Para(crumbs.join(&Inline::plain(" › "))))
}

fn title_of(page: &Value) -> String {
    let props = page["properties"].as_object();
    let title = props.and_then(|props| props.values().find(|p| p["type"] == "title"));
    let title = title.map(|p| plain(&p["title"])).unwrap_or_default();
    if title.is_empty() {
        "(untitled)".to_string()
    } else {
        title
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

pub(super) fn italic(s: &str) -> Block {
    Block::Para(vec![Inline::Text(
        s.to_string(),
        Marks {
            italic: true,
            ..Marks::default()
        },
    )])
}

/// A rich text's plain text.
pub(super) fn plain(rich_text: &Value) -> String {
    let spans = rich_text.as_array().into_iter().flatten();
    spans.filter_map(|s| s["plain_text"].as_str()).collect()
}

fn render_property(prop: &Value) -> String {
    let kind = prop["type"].as_str().unwrap_or("");
    let value = &prop[kind];
    let text = |v: &Value| v.as_str().unwrap_or("").to_string();
    match kind {
        "title" | "rich_text" => plain(value),
        "url" | "email" | "phone_number" | "created_time" | "last_edited_time" => text(value),
        "number" => value.as_f64().map(|n| n.to_string()).unwrap_or_default(),
        "checkbox" => match value.as_bool() {
            Some(true) => "yes".into(),
            Some(false) => "no".into(),
            None => String::new(),
        },
        "select" | "status" => text(&value["name"]),
        "multi_select" | "people" => {
            let named = value.as_array().into_iter().flatten();
            let names: Vec<&str> = named.filter_map(|x| x["name"].as_str()).collect();
            names.join(", ")
        }
        "date" => match value["end"].as_str().filter(|end| !end.is_empty()) {
            Some(end) => format!("{} → {end}", text(&value["start"])),
            None => text(&value["start"]),
        },
        _ => String::new(),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn props(page: &Value) -> String {
        let table = properties_table(page).expect("a table");
        blocks::draw(&drawn(&[table])).trim_end().to_string()
    }

    /// A database row's properties are its content. Rendering nothing
    /// for a body-less page would drop most of a real workspace.
    #[test]
    fn a_body_less_page_renders_its_properties() {
        let page = json!({"properties":{
            "Name":{"type":"title","title":[{"plain_text":"Standup Notes"}]},
            "Status":{"type":"select","select":{"name":"Active"}},
            "Shift":{"type":"date","date":{"start":"2369-04-15","end":"2369-04-16"}},
            "Crew":{"type":"people","people":[{"name":"Data"},{"name":"Worf"}]},
            "Empty":{"type":"rich_text","rich_text":[]}
        }});
        let t = props(&page);
        assert!(t.contains("| Name | Standup Notes |"), "{t}");
        assert!(t.contains("| Status | Active |"), "{t}");
        assert!(t.contains("| Shift | 2369-04-15 → 2369-04-16 |"), "{t}");
        assert!(t.contains("| Crew | Data, Worf |"), "{t}");
        assert!(!t.contains("Empty"), "empty properties are omitted: {t}");
    }

    /// A property is text in Notion's API, so none of it may open a tag.
    #[test]
    fn a_property_in_markup_is_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let page = json!({"properties":{
            MARKUP: {"type":"rich_text","rich_text":[{"plain_text": "a | b\n<b>c</b>"}]}
        }});
        let t = props(&page);
        let row = "| &lt;script&gt;x&lt;/script&gt; &amp; co | a \\| b<br>&lt;b&gt;c&lt;/b&gt; |";
        assert!(t.contains(row), "{t}");
    }
}
