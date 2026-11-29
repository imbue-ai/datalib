//! The images a Claude Code record carries as base64, moved out of it
//! into the blob store. Two places hold them:
//!
//! 1. an `image` content block, `{"type":"image","source":{"type":
//!    "base64","media_type":…,"data":…}}`, at any depth of the message
//!    (a pasted picture, or one inside a `tool_result`);
//! 2. `toolUseResult.file.base64` on the record of a tool that read an
//!    image file, beside the same bytes as a content block.
//!
//! Each loses its base64 and gains `datalib_ref`, the ref its edge in
//! `record_blobs` is filed under. Everything else in the record stays
//! as written.

use base64::Engine as _;
use datalib_etl_agent_sessions::SessionBlob;
use serde_json::{Map, Value};

/// The key a moved image's ref is written under, where its base64 was.
pub const REF_KEY: &str = "datalib_ref";

#[derive(Debug, Default)]
pub struct Moved {
    pub blobs: Vec<SessionBlob>,
    /// Images left as written: their base64 did not decode.
    pub undecodable: usize,
}

/// Moves every image out of `record`, the record `record_id` of the
/// transcript `transcript_id`.
pub fn move_out(transcript_id: &str, record_id: &str, record: &mut Value) -> Moved {
    let mut moved = Moved::default();
    let owner = Owner {
        transcript_id,
        record_id,
    };
    if let Some(message) = record.get_mut("message") {
        walk(&owner, message, &mut moved);
    }
    if let Some(file) = record
        .get_mut("toolUseResult")
        .filter(|r| r.get("type").and_then(Value::as_str) == Some("image"))
        .and_then(|r| r.get_mut("file"))
        .and_then(Value::as_object_mut)
    {
        let media_type = file.get("type").and_then(Value::as_str).map(str::to_string);
        take(&owner, file, "base64", media_type, &mut moved);
    }
    moved
}

/// Which record an image is in.
struct Owner<'a> {
    transcript_id: &'a str,
    record_id: &'a str,
}

fn walk(owner: &Owner<'_>, v: &mut Value, moved: &mut Moved) {
    match v {
        Value::Array(items) => items.iter_mut().for_each(|i| walk(owner, i, moved)),
        Value::Object(o) => {
            let is_image = o.get("type").and_then(Value::as_str) == Some("image");
            let source = o
                .get_mut("source")
                .and_then(Value::as_object_mut)
                .filter(|s| is_image && s.get("type").and_then(Value::as_str) == Some("base64"));
            match source {
                Some(source) => {
                    let media_type = source
                        .get("media_type")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    take(owner, source, "data", media_type, moved);
                }
                None => o.values_mut().for_each(|c| walk(owner, c, moved)),
            }
        }
        _ => {}
    }
}

/// Replaces `holder[key]`, a base64 string, with the ref its decoded
/// bytes are filed under.
fn take(
    owner: &Owner<'_>,
    holder: &mut Map<String, Value>,
    key: &str,
    media_type: Option<String>,
    moved: &mut Moved,
) {
    let Some(Value::String(encoded)) = holder.get(key) else {
        return;
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
        moved.undecodable += 1;
        return;
    };
    let ref_id = format!("{}/image{}", owner.record_id, moved.blobs.len());
    holder.remove(key);
    holder.insert(REF_KEY.to_string(), Value::String(ref_id.clone()));
    moved.blobs.push(SessionBlob {
        transcript_id: owner.transcript_id.to_string(),
        ref_id,
        bytes,
        content_type: media_type,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PNG_SIGNATURE: &str = "iVBORw0KGgo=";

    #[test]
    fn a_pasted_image_and_one_a_tool_read_leave_their_record() {
        let mut record = json!({
            "uuid": "u1",
            "message": {"content": [
                {"type": "text", "text": "Is the dish aligned?"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": PNG_SIGNATURE}},
                {"type": "tool_result", "tool_use_id": "t1", "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": PNG_SIGNATURE}}
                ]}
            ]},
            "toolUseResult": {"type": "image", "file": {"base64": PNG_SIGNATURE, "type": "image/png"}}
        });
        let moved = move_out("picard", "u1", &mut record);
        assert_eq!(moved.undecodable, 0);
        let refs: Vec<&str> = moved.blobs.iter().map(|b| b.ref_id.as_str()).collect();
        assert_eq!(refs, ["u1/image0", "u1/image1", "u1/image2"]);
        assert!(moved.blobs.iter().all(|b| b.bytes == b"\x89PNG\r\n\x1a\n"));
        assert_eq!(moved.blobs[1].content_type.as_deref(), Some("image/jpeg"));
        assert!(!record.to_string().contains(PNG_SIGNATURE), "{record}");
        assert_eq!(
            record["message"]["content"][1]["source"],
            json!({"type": "base64", "media_type": "image/png", "datalib_ref": "u1/image0"})
        );
        assert_eq!(
            record["toolUseResult"]["file"],
            json!({"type": "image/png", "datalib_ref": "u1/image2"})
        );
    }

    #[test]
    fn base64_that_does_not_decode_stays_as_written() {
        let mut record = json!({"message": {"content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "%%%"}}
        ]}});
        let before = record.clone();
        let moved = move_out("picard", "u1", &mut record);
        assert!(moved.blobs.is_empty());
        assert_eq!(moved.undecodable, 1);
        assert_eq!(record, before);
    }

    #[test]
    fn a_record_with_no_image_is_untouched() {
        let mut record = json!({"message": {"content": [{"type": "text", "text": "data"}]},
            "toolUseResult": {"stdout": "base64"}});
        let before = record.clone();
        assert!(move_out("picard", "u1", &mut record).blobs.is_empty());
        assert_eq!(record, before);
    }
}
