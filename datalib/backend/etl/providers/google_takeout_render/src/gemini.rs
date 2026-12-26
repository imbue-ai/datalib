//! Gemini's activity: each entry is the prompt, by the account, then
//! Gemini's response. The files a prompt attached are the prompt
//! item's attachments, the images Gemini drew the response item's.

use datalib_etl_chat_common::types::{FileKey, NormalizedAttachment, NormalizedChatItem};
use datalib_etl_google_takeout::ingest::schema_raw::GeminiAttachmentRow;
use serde_json::Value;

use crate::raw::Record;
use crate::render::{attachment, html, item, list, own_item, stamp_ms, str_at, with_files, words};
use crate::{ids, kinds};

pub fn entry(source_id: &str, record: &Record) -> Vec<NormalizedChatItem> {
    let said = &record.payload;
    let mut problems = Vec::new();
    let date_ms = stamp_ms(record.when(), &mut problems);
    let id = |kind| ids::feed_item(source_id, kind, record.id(), date_ms);

    let prompt = NormalizedChatItem {
        text: words(str_at(said, "/promptText")),
        problems,
        ..own_item(id(ids::KIND_GEMINI_PROMPT), date_ms, kinds::GEMINI_PROMPT)
    };
    let attached = list(said, "attachedFiles").filter_map(|f| {
        let file = f.get("file").and_then(Value::as_str)?;
        // The name it was uploaded under.
        let name = f.get("name").and_then(Value::as_str).unwrap_or(file);
        Some(file_of(record.id(), file, name))
    });
    let mut items = vec![with_files(prompt, attached.collect())];

    let mut problems = Vec::new();
    let text = str_at(said, "/responseHtml").map(|said| html(said, &mut problems));
    let drawn = list(said, "generatedImages").filter_map(Value::as_str);
    let drawn = drawn.map(|file| file_of(record.id(), file, file));
    let id = id(ids::KIND_GEMINI_RESPONSE);
    let response = NormalizedChatItem {
        text: text.unwrap_or_default(),
        problems,
        ..item(id, "Gemini", date_ms, kinds::GEMINI_RESPONSE)
    };
    let response = with_files(response, drawn.collect());
    let is_empty = response.text.is_empty() && response.attachments.is_empty();
    if !is_empty || !response.problems.is_empty() {
        items.push(response);
    }
    items
}

fn file_of(activity_id: &str, file: &str, name: &str) -> NormalizedAttachment {
    attachment(
        GeminiAttachmentRow::edge_id(activity_id, file),
        name,
        file,
        FileKey::of::<GeminiAttachmentRow>(GeminiAttachmentRow::attachment(activity_id, file)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::GEMINI;
    use datalib_etl_chat_common::types::{AuthorKind, ItemKind};
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    fn drawn(id: &str, payload: Value) -> Vec<NormalizedChatItem> {
        let at = "2364-02-14T11:48:37-08:00".to_string();
        let row = GEMINI.row(id).set("occurred_at", at);
        entry("gt", &Record::holding(row, payload))
    }

    #[test]
    fn an_entry_is_a_prompt_then_its_response() {
        let items = drawn(
            "a1",
            json!({
                "promptText": "Tell me about the *Prime Directive*.",
                "responseHtml": "<p>It is <strong>General Order 1</strong>.</p>\n<ul>\n<li>No interference.</li>\n</ul>",
                "attachedFiles": [{"file": "Prime Directive-17.txt", "name": "Prime Directive.txt"}],
                "generatedImages": [],
            }),
        );
        let [prompt, response] = items.as_slice() else {
            panic!("{items:?}")
        };
        assert_eq!(prompt.author_display, "Me");
        assert_eq!(prompt.author_kind, AuthorKind::Account);
        assert_eq!(prompt.kind_label, Some(kinds::GEMINI_PROMPT));
        let file = &prompt.attachments[0];
        assert_eq!(file.file_name.as_deref(), Some("Prime Directive.txt"));
        let edge = GeminiAttachmentRow::edge_id("a1", "Prime Directive-17.txt");
        assert_eq!(file.ref_id, Some(edge));
        assert_eq!(
            file.key,
            Some(FileKey {
                edge: "gemini_attachments",
                file: "a1/Prime Directive-17.txt".to_string()
            }),
            "linked by its key, its activity and its name"
        );
        assert_eq!(response.author_display, "Gemini");
        let md = draw(&response.text);
        assert!(md.starts_with("It is **General Order 1**."), "{md}");
        assert!(md.contains("No interference."), "{md}");
    }

    #[test]
    fn an_image_alone_is_a_response() {
        let items = drawn(
            "a2",
            json!({
                "promptText": "Draw the Enterprise-D.",
                "responseHtml": "<p><img alt=\"\" src=\"d.jpeg\"></p>",
                "generatedImages": ["d.jpeg"],
            }),
        );
        let drawn = &items[1];
        assert!(drawn.text.is_empty(), "the image is the response");
        assert_eq!(drawn.kind, ItemKind::Attachment);
        let mime = drawn.attachments[0].mime_type.as_deref();
        assert_eq!(mime, Some("image/jpeg"));
    }

    /// The prompt is what a person typed; the profile is markdown, so
    /// the feed escapes it.
    #[test]
    fn a_prompt_in_markup_renders_escaped() {
        let items = drawn(
            "a1",
            json!({"promptText": "<script>x</script> [link](javascript:x)", "responseHtml": ""}),
        );
        assert_eq!(items.len(), 1, "no response, no response item");
        let text = draw(&items[0].text);
        assert!(!text.contains("<script>"), "{text}");
        assert!(text.contains(r"\[link\](javascript"), "not a link: {text}");
    }
}
