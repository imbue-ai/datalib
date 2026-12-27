//! A comment, and the thread it is in: a document of its own, inside the
//! page it is on.

use anyhow::Result;
use datalib_etl_doc_common::{drawn, Block, Inline, Marks};
use datalib_etl_notion::ingest::ids;
use datalib_etl_organize::NodeParts;
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::item::Item;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::section::Section;
use datalib_etl_render::title::first_line_name;
use datalib_handle::Handle;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::search_terms::{SearchTerm, SearchTermKind};
use datalib_schema::sections::ItemForm;
use serde_json::Value;

use super::render::{italic, part, plain, row, SOURCE_LABEL};

/// What Notion calls a comment's author, on the comment.
pub fn called(said: &Value) -> Option<&str> {
    said.pointer("/display_name/resolved_name")?.as_str()
}

fn as_text(handle: Option<Handle>) -> Option<String> {
    handle.map(|h| h.as_str().to_string())
}

/// The comment `id`, which says `said`, on the page `page`, in the thread
/// of `discussion`.
pub fn comment(
    source_id: &str,
    id: &str,
    said: &Value,
    discussion: &str,
    page: &str,
    (handle, name): (Option<Handle>, Option<String>),
    url: String,
) -> Result<NodeParts> {
    let text = |key: &str| said[key].as_str().map(String::from);
    let (created, edited) = (text("created_time"), text("last_edited_time"));
    let sent = created.as_deref().and_then(datalib_time::record_stamp_ms);
    // Notion's stamps are whole minutes.
    let order = OrderKey::position(1).number(sent.unwrap_or(0)).text(id);
    let id = ids::comment(source_id, id, created.as_deref());
    let thread = ids::discussion(source_id, discussion).uuid;
    let node = DataNodeRow::new(&id.uuid, source_id, crate::kinds::NOTION_COMMENT)
        .upstream(id.entity_kind, id.natural_key, None)
        .under(&Lineage {
            parent_uuid: Some(thread.clone()),
            place_uuid: Some(page.to_string()),
        });
    let item = Item {
        author: name.clone(),
        author_handle: as_text(handle),
        at: created.clone(),
        ..Item::new(
            ItemForm::Message,
            drawn(&rich_text_blocks(&said["rich_text"])),
        )
    };
    let row = row(&node, &thread)
        .item_count(Some(1))
        .modified_at(edited.filter(|t| Some(t) != created.as_ref()))
        .created_at(created)
        .author(name)
        .author_handle(item.author_handle.clone())
        .words(plain(&said["rich_text"]))
        .source_url(url);
    let section = Section::item(&id.uuid, "msg msg--notion".to_string(), item);
    let mut own = part(source_id, &thread, row, Some(section.at(order)))?;
    on_page(&mut own, page);
    Ok(own)
}

/// Pasting a page's id finds the threads on it too, which are documents of
/// their own.
fn on_page(node: &mut NodeParts, page: &str) {
    let term = SearchTerm::new(SearchTermKind::Container, page);
    node.row.set_supplied_terms([term]);
}

/// What a thread says of itself.
pub struct Thread<'a> {
    pub discussion: &'a str,
    /// The uuid of the page it is on.
    pub page: &'a str,
    /// Its comments, oldest first.
    pub said: &'a [Value],
    /// The text it hangs off.
    pub quotes: Option<&'a str>,
    /// When a comment of it was last written or edited.
    pub edited: Option<String>,
    /// Whoever wrote the first comment.
    pub author: (Option<Handle>, Option<String>),
    pub url: String,
}

/// The thread's own node, `sum` being what its comments add up to.
pub fn thread(source_id: &str, thread: Thread<'_>, sum: DocumentSum) -> Result<NodeParts> {
    let id = ids::discussion(source_id, thread.discussion);
    let name = first_line_name(&plain(&thread.said[0]["rich_text"]));
    let name = name.unwrap_or_else(|| "(empty thread)".to_string());
    let node = DataNodeRow::new(&id.uuid, source_id, crate::kinds::NOTION_COMMENT_THREAD)
        .named(name.clone())
        .upstream(id.entity_kind, id.natural_key, None)
        .under(&Lineage {
            parent_uuid: Some(thread.page.to_string()),
            place_uuid: Some(thread.page.to_string()),
        });
    let quotes = thread.quotes.filter(|q| !q.trim().is_empty());
    let mut head = Vec::new();
    // Notion puts a comment and what it is about in different places and
    // never joins them.
    head.extend(quotes.map(|q| Block::Quote(vec![Block::Para(vec![Inline::plain(q)])])));
    let deleted = |c: &Value| c["original_content_deleted"] == true;
    if thread.said.iter().any(deleted) {
        head.push(italic(
            "The commented-on content has been deleted upstream.",
        ));
    }
    let head = (!head.is_empty())
        .then(|| Section::says(Some(&id.uuid), drawn(&head)).at(OrderKey::position(0)));
    let (handle, author) = thread.author;
    let words: Vec<&str> = quotes.into_iter().chain([sum.words.as_str()]).collect();
    let row = row(&node, &id.uuid)
        .is_document(true)
        .item_count(Some(sum.item_count))
        .created_at(sum.first)
        .modified_at(thread.edited)
        .author(author)
        .author_handle(as_text(handle))
        .words(words.join("\n"))
        .source_url(thread.url);
    let mut own = part(source_id, &id.uuid, row, head)?;
    own.document = Some(DocumentFacts {
        front: Front::new()
            .name("name", name)
            .plain("source_label", SOURCE_LABEL),
        ..DocumentFacts::default()
    });
    on_page(&mut own, thread.page);
    Ok(own)
}

/// A comment's `rich_text` as runs: its text with Notion's bold, italic,
/// strikethrough, code and link. A blank line in it starts a paragraph.
fn rich_text_blocks(rich_text: &Value) -> Vec<Block> {
    let mut paras: Vec<Vec<Inline>> = vec![Vec::new()];
    for span in rich_text.as_array().into_iter().flatten() {
        let on = |k: &str| span["annotations"][k] == true;
        let marks = Marks {
            bold: on("bold"),
            italic: on("italic"),
            strike: on("strikethrough"),
            code: on("code"),
            link: span["href"].as_str().map(str::to_string),
            ..Marks::default()
        };
        let text = span["plain_text"].as_str().unwrap_or_default();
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
    let paras = paras.into_iter().map(Block::Para);
    paras.filter(|p| !p.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn drawn_comment(said: Value, name: &str) -> String {
        let by = (None, Some(name.to_string()));
        let node = comment("notion", "c1", &said, "d1", "page", by, String::new()).unwrap();
        node.section.unwrap().md()
    }

    /// A comment and its author are text in Notion's API, so neither may
    /// open a tag.
    #[test]
    fn a_comment_in_markup_is_escaped() {
        const MARKUP: &str = "<script>x</script> & co";
        let escaped = "&lt;script&gt;x&lt;/script&gt; &amp; co";
        let said = json!({"created_time": "2369-04-15T01:00:00.000Z",
                          "rich_text": [{"plain_text": MARKUP}]});
        let md = drawn_comment(said, MARKUP);
        assert!(!md.contains("<script>"), "{md}");
        let header = format!("## <span class=\"msg-author\">{escaped}</span> <time");
        assert!(md.contains(&header), "{md}");
        assert!(md.contains(&format!("\n{escaped}\n")), "{md}");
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
        let said = json!({"created_time": "2369-04-15T01:00:00.000Z", "rich_text": [
            run("Recommend we ", false, false, None),
            run("lower sensor gain", true, false, None),
            run(" in ", false, false, None),
            run("warp.db", false, true, None),
            run(".\n\nSee ", false, false, None),
            run("the log", false, false, Some("https://example.test/log")),
        ]});
        let md = drawn_comment(said, "Riker");
        assert!(
            md.contains(
                "\nRecommend we **lower sensor gain** in `warp.db`.\n\n\
                 See [the log](https://example.test/log)\n"
            ),
            "{md}"
        );
    }
}
