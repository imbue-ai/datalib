//! Claude Code entity ids. Every natural key is one Claude Code minted —
//! a session id, a record uuid, a tool-use id — and Claude Code mints
//! them unique across every machine, so the scope is provider-global.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::RecordStampPrecision;

pub const ID_NAMESPACE: IdNamespace = IdNamespace::ClaudeCode;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

// Entity kinds — the `entity_kind` recipe component, and the value
// stamped into `datalib_nodes.upstream_entity_kind`.
pub const KIND_PROJECT: &str = "project";
pub const KIND_SESSION: &str = "session";
pub const KIND_AGENT_TRANSCRIPT: &str = "agent_transcript";
pub const KIND_RECORD: &str = "record";
pub const KIND_THINKING: &str = "thinking_block";
pub const KIND_TOOL_USE: &str = "tool_use";
pub const KIND_TOOL_RESULT: &str = "tool_result";
pub const KIND_BLOCK: &str = "content_block";
pub const KIND_REMINDER: &str = "system_reminder";

/// `date_ms` is the item's `date_ms`, so the stamp in the id is the
/// row's; a transcript's id carries none, its row's stamp being
/// derived from its items.
const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

/// A transcript's document: the session, or one subagent's transcript
/// within it (`<session_id>#<agent_id>`, the raw store's transcript id).
pub fn transcript(source_id: &str, session_id: &str, agent_id: Option<&str>) -> Identity {
    match agent_id {
        None => IDS.mint(source_id, KIND_SESSION, session_id.to_string(), None),
        Some(a) => IDS.mint(
            source_id,
            KIND_AGENT_TRANSCRIPT,
            composite_key(&[session_id, a]),
            None,
        ),
    }
}

/// The document of a raw store's transcript id, `<session_id>` or
/// `<session_id>#<agent_id>`.
pub fn transcript_document(source_id: &str, transcript_id: &str) -> String {
    let (session_id, agent_id) = match transcript_id.split_once('#') {
        Some((s, a)) => (s, Some(a)),
        None => (transcript_id, None),
    };
    transcript(source_id, session_id, agent_id).uuid
}

/// A project, keyed by the working directory its sessions ran in.
pub fn project(source_id: &str, cwd: &str) -> Identity {
    IDS.mint(source_id, KIND_PROJECT, cwd.to_string(), None)
}

pub fn record(source_id: &str, record_uuid: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_RECORD, record_uuid.to_string(), date_ms)
}

/// The `<system-reminder>` text the harness put into a person's turn,
/// shown apart from what they typed.
pub fn reminder(source_id: &str, record_uuid: &str, date_ms: Option<i64>) -> Identity {
    IDS.mint(source_id, KIND_REMINDER, record_uuid.to_string(), date_ms)
}

pub fn thinking_block(
    source_id: &str,
    record_uuid: &str,
    block_index: usize,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_THINKING,
        composite_key(&[record_uuid, &block_index.to_string()]),
        date_ms,
    )
}

pub fn tool_use(
    source_id: &str,
    record_uuid: &str,
    tool_use_id: &str,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_TOOL_USE,
        composite_key(&[record_uuid, tool_use_id]),
        date_ms,
    )
}

pub fn tool_result(
    source_id: &str,
    record_uuid: &str,
    tool_use_id: &str,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_TOOL_RESULT,
        composite_key(&[record_uuid, tool_use_id]),
        date_ms,
    )
}

pub fn block_fallback(
    source_id: &str,
    record_uuid: &str,
    block_index: usize,
    date_ms: Option<i64>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_BLOCK,
        composite_key(&[record_uuid, &block_index.to_string()]),
        date_ms,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_and_its_subagent_get_different_ids() {
        let s = transcript("src", "s1", None);
        let a = transcript("src", "s1", Some("a9"));
        assert_ne!(s.uuid, a.uuid);
        assert_eq!(a.natural_key, "s1#a9");
        assert_eq!(s.natural_key, "s1");
    }

    #[test]
    fn a_tool_use_and_its_result_get_different_ids() {
        assert_ne!(
            tool_use("src", "r1", "t1", None).uuid,
            tool_result("src", "r2", "t1", None).uuid
        );
        assert_eq!(
            tool_use("src", "r1", "t1", None).uuid,
            tool_use("src", "r1", "t1", None).uuid
        );
    }

    #[test]
    fn an_item_carries_its_stamp_to_the_second_and_a_transcript_none() {
        use datalib_id::stamp_of;
        assert_eq!(
            stamp_of(&record("src", "r1", Some(1_700_000_000_999)).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&transcript("src", "s1", None).uuid), None);
    }
}
