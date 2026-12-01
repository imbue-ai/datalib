//! The images a Codex rollout line carries as `data:` URLs, moved out of
//! it into the blob store. Two places hold them, at any depth of the
//! line:
//!
//! 1. `image_url` of an `input_image` content item: a picture the person
//!    attached to a prompt, or one a tool returned (`view_image`) in a
//!    call's output list;
//! 2. the `images` list of a `user_message` event, the same pictures as
//!    the prompt's, a second time.
//!
//! Each such URL becomes `{"datalib_ref": …, "media_type": …}`, the ref
//! its edge in `record_blobs` is filed under. Everything else in the line
//! stays as written, a URL that is not `data:…;base64,` included.

use datalib_etl_agent_sessions::{MovedImages, REF_KEY};
use serde_json::{json, Value};

/// Moves every image out of `line`, the record `record_id` of the
/// thread `transcript_id`.
pub fn move_out(transcript_id: &str, record_id: &str, line: &mut Value) -> MovedImages {
    let mut moved = MovedImages::default();
    let owner = Owner {
        transcript_id,
        record_id,
    };
    walk(&owner, line, &mut moved);
    moved
}

/// Which record an image is in.
struct Owner<'a> {
    transcript_id: &'a str,
    record_id: &'a str,
}

fn walk(owner: &Owner<'_>, v: &mut Value, moved: &mut MovedImages) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(|i| walk(owner, i, moved)),
        Value::Object(o) => {
            for (key, child) in o.iter_mut() {
                match (key.as_str(), child) {
                    ("image_url", url) => take(owner, url, moved),
                    ("images", Value::Array(urls)) => {
                        urls.iter_mut().for_each(|u| take(owner, u, moved))
                    }
                    (_, child) => walk(owner, child, moved),
                }
            }
        }
        _ => {}
    }
}

/// Replaces `url`, when it is a base64 `data:` URL, with the ref its
/// decoded bytes are filed under.
fn take(owner: &Owner<'_>, url: &mut Value, moved: &mut MovedImages) {
    let Some((media_type, encoded)) = url.as_str().and_then(data_url) else {
        return;
    };
    let media_type = (!media_type.is_empty()).then(|| media_type.to_string());
    let Some(ref_id) = moved.take(
        owner.transcript_id,
        owner.record_id,
        encoded,
        media_type.as_deref(),
    ) else {
        return;
    };
    *url = json!({ REF_KEY: ref_id, "media_type": media_type });
}

/// `(media type, base64)` of a `data:<media type>;base64,<data>` URL.
fn data_url(url: &str) -> Option<(&str, &str)> {
    url.strip_prefix("data:")?.split_once(";base64,")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "data:image/png;base64,iVBORw0KGgo=";

    #[test]
    fn a_prompts_image_its_events_copy_and_a_tools_leave_their_lines() {
        let mut message = json!({"type": "response_item", "payload": {
        "type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "Is the dish aligned?"},
            {"type": "input_image", "image_url": PNG}
        ]}});
        let moved = move_out("t1", "t1#4", &mut message);
        assert_eq!(moved.blobs.len(), 1);
        assert_eq!(moved.blobs[0].bytes, b"\x89PNG\r\n\x1a\n");
        assert_eq!(moved.blobs[0].content_type.as_deref(), Some("image/png"));
        assert_eq!(
            message["payload"]["content"][1],
            json!({"type": "input_image", "image_url": {"datalib_ref": "t1#4/image0", "media_type": "image/png"}})
        );

        let mut event = json!({"type": "event_msg", "payload": {
            "type": "user_message", "message": "Is the dish aligned?", "images": [PNG, PNG]}});
        let moved = move_out("t1", "t1#5", &mut event);
        let refs: Vec<&str> = moved.blobs.iter().map(|b| b.ref_id.as_str()).collect();
        assert_eq!(refs, ["t1#5/image0", "t1#5/image1"]);
        assert!(!event.to_string().contains("iVBORw0KGgo"), "{event}");

        let mut output = json!({"type": "response_item", "payload": {
        "type": "function_call_output", "call_id": "c1", "output": [
            {"type": "input_image", "image_url": PNG}
        ]}});
        assert_eq!(move_out("t1", "t1#9", &mut output).blobs.len(), 1);
        assert_eq!(
            output["payload"]["output"][0]["image_url"]["datalib_ref"],
            "t1#9/image0"
        );
    }

    #[test]
    fn a_url_that_is_not_base64_data_stays_as_written() {
        let mut line = json!({"payload": {"content": [
            {"type": "input_image", "image_url": "https://example.com/dish.png"},
            {"type": "input_image", "image_url": "data:image/png;base64,%%%"}
        ]}});
        let before = line.clone();
        let moved = move_out("t1", "t1#4", &mut line);
        assert!(moved.blobs.is_empty());
        assert_eq!(moved.undecodable, 1);
        assert_eq!(line, before);
    }

    #[test]
    fn a_prompt_that_says_data_urls_is_untouched() {
        let mut line = json!({"payload": {"type": "message", "content": [
            {"type": "input_text", "text": PNG}
        ]}});
        let before = line.clone();
        assert!(move_out("t1", "t1#4", &mut line).blobs.is_empty());
        assert_eq!(line, before);
    }
}
