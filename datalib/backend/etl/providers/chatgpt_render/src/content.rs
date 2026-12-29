//! What a message's content reads as, and the files it carries.

use datalib_etl_chat_common::types::NormalizedAttachment;
use datalib_etl_chat_common::FileKey;
use datalib_etl_chatgpt::ingest::image_asset_file_id;
use datalib_etl_chatgpt::ingest::schema_raw::ConversationAttachmentRow;
use datalib_etl_render::blocks::{self, strong, Block};
use datalib_etl_render::sources::{sources_list, Source};
use serde_json::Value;

use crate::sentinels::clean_text;

/// `record`'s `key`, where it is a string that says something.
pub fn field<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    let said = record.get(key).and_then(Value::as_str);
    said.filter(|s| !s.is_empty())
}

fn list<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    let items = record.get(key).and_then(Value::as_array);
    items.map_or(&[], Vec::as_slice)
}

/// What a message's `content` reads as, or the type of one this has no
/// reading for.
pub fn body(content: &Value) -> Result<Vec<Block>, &str> {
    let said = |key| field(content, key).unwrap_or("");
    let prose = |text: &str| blocks::markdown(&clean_text(text));
    let blocks = match said("content_type") {
        // The images and sounds among the parts are its `files`.
        "text" | "multimodal_text" => {
            let parts = list(content, "parts").iter();
            let texts = parts.filter_map(|p| p.as_str().or_else(|| field(p, "text")));
            texts.flat_map(prose).collect()
        }
        "code" => {
            // Code the interpreter ran comes labelled `unknown`.
            let language = field(content, "language").filter(|l| *l != "unknown");
            blocks::code(language.unwrap_or(""), said("text"))
        }
        "execution_output" => blocks::code("", said("text")),
        "thoughts" => {
            let thoughts = list(content, "thoughts").iter();
            thoughts
                .flat_map(|t| thought(&both(t, "summary", "content")))
                .collect()
        }
        "reasoning_recap" => thought(&clean_text(said("content"))).into_iter().collect(),
        "tether_quote" => file_quote(field(content, "title"), &clean_text(said("text"))),
        "tether_browsing_display" => blocks::markdown(&both(content, "summary", "result")),
        "model_editable_context" => prose(said("model_set_context")),
        "" if !content.is_object() => Vec::new(),
        "" => return Err("unknown"),
        unread => return Err(unread),
    };
    Ok(blocks)
}

fn both(of: &Value, first: &str, then: &str) -> String {
    let said = [first, then].into_iter().filter_map(|key| field(of, key));
    let said = said.map(clean_text).filter(|t| !t.trim().is_empty());
    said.collect::<Vec<_>>().join("\n\n")
}

fn thought(text: &str) -> Option<Block> {
    let thought = blocks::markdown(text);
    (!thought.is_empty()).then_some(Block::Quote(thought))
}

/// The model quoting an uploaded file: the file's own words, not the
/// model's markdown.
fn file_quote(title: Option<&str>, text: &str) -> Vec<Block> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let title = title.map(|t| Block::Para(vec![strong(t)]));
    let quote = Block::Quote(blocks::typed(text));
    title.into_iter().chain([quote]).collect()
}

/// The pages a message's citations point at, listed after its text:
/// the `cite` markers in the text are dropped, and these are where
/// their urls live.
pub fn cited(message: &Value) -> Vec<Block> {
    let said = message.get("metadata").unwrap_or(&Value::Null);
    let refs = list(said, "content_references").iter();
    sources_list(refs.flat_map(cited_pages))
}

/// A reference's pages: its own url, a `grouped_webpages` group's items
/// and the sites supporting them, a `sources_footnote`'s sources.
fn cited_pages(reference: &Value) -> Vec<Source<'_>> {
    let items = list(reference, "items").iter();
    let items = items.flat_map(|i| [i].into_iter().chain(list(i, "supporting_websites")));
    let pages = [reference].into_iter().chain(items);
    let pages = pages.chain(list(reference, "sources"));
    pages.filter_map(cited_page).collect()
}

fn cited_page(page: &Value) -> Option<Source<'_>> {
    Some(Source {
        url: field(page, "url")?,
        title: field(page, "title"),
        site: field(page, "attribution"),
    })
}

/// The files a message carries: what was attached to it, then each image
/// among its parts that is not one of those.
pub fn files(message: &Value) -> Vec<NormalizedAttachment> {
    let said = message.get("metadata").unwrap_or(&Value::Null);
    let attached = list(said, "attachments").iter().filter_map(|a| {
        let mime = field(a, "mime_type").or(field(a, "mimeType"));
        let is_image = mime.is_some_and(|m| m.starts_with("image/"));
        Some(file(field(a, "id")?, field(a, "name"), is_image))
    });
    let mut files: Vec<_> = attached.collect();
    let content = message.get("content").unwrap_or(&Value::Null);
    for id in list(content, "parts")
        .iter()
        .filter_map(image_asset_file_id)
    {
        if !files.iter().any(|f| f.ref_id.as_deref() == Some(id)) {
            files.push(file(id, None, true));
        }
    }
    files
}

fn file(id: &str, name: Option<&str>, is_image: bool) -> NormalizedAttachment {
    NormalizedAttachment {
        href: None,
        file_name: name.map(str::to_string),
        // Only `image/` is looked at, to draw it on the page.
        mime_type: is_image.then(|| "image/png".to_string()),
        byte_len: None,
        source_url: None,
        ref_id: Some(id.to_string()),
        key: Some(FileKey::of::<ConversationAttachmentRow>(id)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn md(said: Vec<Block>) -> String {
        blocks::draw(&said).trim_end().to_string()
    }

    fn read(content: Value) -> String {
        md(body(&content).unwrap())
    }

    /// Code and its output are shown as they are, whatever they contain:
    /// a fence inside cannot close ours and let the rest out as markup.
    #[test]
    fn code_and_its_output_stay_inside_their_fences() {
        let code = json!({"content_type": "code", "language": "python\n<b>",
                          "text": "print('```')\n<script>x</script>"});
        assert_eq!(
            read(code),
            "````python\nprint('```')\n<script>x</script>\n````"
        );
        let output = json!({"content_type": "execution_output",
                            "text": "```\n<script>x</script> & co"});
        assert_eq!(read(output), "````\n```\n<script>x</script> & co\n````");
    }

    #[test]
    fn code_labelled_unknown_gets_a_bare_fence() {
        let code = json!({"content_type": "code", "language": "unknown", "text": "print(1)"});
        assert_eq!(read(code), "```\nprint(1)\n```");
    }

    #[test]
    fn a_file_quote_is_a_titled_blockquote() {
        let quote = json!({
            "content_type": "tether_quote",
            "title": "Captains *Log*.pdf",
            "text": "\u{e200}filecite\u{e202}turn0file0\u{e201}\n\nStardate 41153.7\nAll is well.",
        });
        assert_eq!(
            read(quote),
            "**Captains \\*Log\\*.pdf**\n\n> Stardate 41153.7\n> All is well."
        );
    }

    /// The words sent beside an image were dropped with the image's
    /// content type, leaving only the picture on the page.
    #[test]
    fn the_words_beside_an_image_are_kept() {
        let content = json!({
            "content_type": "multimodal_text",
            "parts": [
                {"content_type": "image_asset_pointer", "asset_pointer": "sediment://file_viewscreen"},
                "What is on the viewscreen?"
            ]
        });
        let files = files(&json!({"content": content}));
        assert_eq!(files[0].ref_id.as_deref(), Some("file_viewscreen"));
        assert_eq!(read(content), "What is on the viewscreen?");
    }

    #[test]
    fn a_browsing_step_keeps_what_it_showed() {
        let step = json!({"content_type": "tether_browsing_display",
                          "result": "Memory Alpha: Risa", "summary": ""});
        assert_eq!(read(step), "Memory Alpha: Risa");
    }

    #[test]
    fn an_unknown_content_type_is_named() {
        let unread = json!({"content_type": "holo_program", "program": 47});
        assert_eq!(body(&unread), Err("holo_program"));
        assert_eq!(body(&json!({})), Err("unknown"));
        assert_eq!(body(&Value::Null), Ok(Vec::new()));
    }

    /// ChatGPT's `cite` markers are dropped from the text; the pages
    /// they point at were dropped with them.
    #[test]
    fn cited_pages_are_listed_after_the_text() {
        let message = json!({"metadata": {"content_references": [
            {"type": "grouped_webpages", "items": [{
                "url": "https://memory-alpha.example/Risa", "title": "Risa",
                "attribution": "Memory Alpha",
                "supporting_websites": [{"url": "https://example.com/risa", "title": "Visit Risa"}]
            }]},
            {"type": "sources_footnote", "sources": [
                {"url": "https://memory-alpha.example/Risa", "title": "Risa"}
            ]},
            {"type": "entity", "name": "Risa"}
        ]}});
        assert_eq!(
            md(cited(&message)),
            "**Sources**\n\n\
             1. [Risa](https://memory-alpha.example/Risa) — Memory Alpha\n\
             2. [Visit Risa](https://example.com/risa)"
        );
        assert_eq!(cited(&json!({})), Vec::new());
    }
}
