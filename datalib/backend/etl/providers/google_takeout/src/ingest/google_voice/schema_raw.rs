//! Raw-store schema for the Google Voice feed.

use datalib_etl::doltlite_raw::{WirePayload, WirePayloadRow};
use datalib_etl_macros::{CasEdgeRow, WirePayloadRow};
use uuid::Uuid;

fn voice_ns() -> Uuid {
    Uuid::new_v5(&Uuid::NAMESPACE_DNS, b"google-voice.datalib")
}

pub fn ns_id(recipe: &str) -> String {
    Uuid::new_v5(&voice_ns(), recipe.as_bytes())
        .as_hyphenated()
        .to_string()
}

/// The first 8 hex characters of the blake3 of `s`: what tells apart two
/// records a recipe's other parts leave alike.
pub fn hash8(s: &str) -> String {
    blake3::hash(s.as_bytes()).to_hex()[..8].to_string()
}

/// `voice_messages` — one row per text message OR call/voicemail event.
/// Promoted columns drive the render-side grouping/sorting without
/// cracking the JSON.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "voice_messages")]
pub struct VoiceMessageRow {
    pub id_and_payload: WirePayload,
    /// Channel key, from `derive_channel`: the other party's number,
    /// `label:<name>` when the file names no number, `group:<hash>` for
    /// several numbers, or `unknown`.
    pub conversation_key: Option<String>,
    /// RFC3339 (millis) event time, for sorting + month bucketing.
    pub occurred_at: Option<String>,
    /// `text|voicemail|missed|placed|received|recorded`.
    pub kind: Option<String>,
    /// `calls|spam` — which folder it came from.
    pub folder: Option<String>,
}

/// `voice_bills` — one row per `Bills.html` table row.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "voice_bills")]
pub struct VoiceBillRow {
    pub id_and_payload: WirePayload,
}

/// `voice_greetings` — one row per voicemail greeting; `blake3` is the
/// CAS key of the audio bytes.
#[derive(Debug, Clone, WirePayloadRow)]
#[wire_payload_row(table = "voice_greetings")]
pub struct VoiceGreetingRow {
    pub id_and_payload: WirePayload,
    pub blake3: Option<String>,
}

/// `voice_attachments` — per-provider CAS edge for blobs referenced by
/// voice messages (MMS images, voicemail/recording audio). `owner_id` is
/// the message's id and `name` the attachment's filename.
#[derive(Debug, Clone, CasEdgeRow)]
#[cas_edge_row(table = "voice_attachments")]
pub struct VoiceAttachmentRow {
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub blake3: Option<String>,
}

pub fn voice_table_ddl() -> Vec<String> {
    use datalib_etl::blob_cas::CasEdgeRow as _;
    let mut out = vec![
        VoiceMessageRow::ddl(),
        VoiceBillRow::ddl(),
        VoiceGreetingRow::ddl(),
    ];
    out.extend(VoiceAttachmentRow::all_ddl());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ns_id_is_stable_and_distinct() {
        let a = ns_id("voice:msg:calls:+1:2024-01-01T00:00:00.000Z:Me:abcd1234");
        assert_eq!(
            a,
            ns_id("voice:msg:calls:+1:2024-01-01T00:00:00.000Z:Me:abcd1234")
        );
        assert_eq!(a.len(), 36);
        assert_ne!(
            a,
            ns_id("voice:msg:calls:+1:2024-01-01T00:00:01.000Z:Me:abcd1234")
        );
    }

    #[test]
    fn hash8_is_the_first_8_hex_of_blake3() {
        assert_eq!(hash8(""), "af1349b9");
    }
}
