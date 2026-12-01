//! Granola entity ids. A meeting's natural key is the UUID Granola mints
//! for its note, as the raw store keys it; a line of its transcript is
//! the meeting's id and the line's place in it.

use datalib_id::{IdNamespace, Identity, Minter};
use datalib_time::{record_stamp_ms, RecordStampPrecision};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Granola;

pub const KIND_MEETING: &str = "meeting";
pub const KIND_TRANSCRIPT_LINE: &str = "transcript_line";

const IDS: Minter = Minter::new(ID_NAMESPACE, RecordStampPrecision::Millis);

/// No stamp: a fetch problem names the meeting by its id alone, and has
/// to find the same document.
pub fn meeting(source_id: &str, meeting_id: &str) -> Identity {
    IDS.mint(source_id, KIND_MEETING, meeting_id.to_string(), None)
}

/// The `index`th line of a meeting's transcript, stamped with when it
/// was said when the transcript says.
pub fn transcript_line(
    source_id: &str,
    meeting_id: &str,
    index: usize,
    said_at: Option<&str>,
) -> Identity {
    IDS.mint(
        source_id,
        KIND_TRANSCRIPT_LINE,
        format!("{meeting_id}#{index}"),
        said_at.and_then(record_stamp_ms),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::entity_id_str;

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for got in [
            meeting("src", "m-1"),
            transcript_line("src", "m-1", 3, Some("2364-03-02T09:00:04+00:00")),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
        assert_ne!(
            transcript_line("src", "m-1", 0, None).uuid,
            transcript_line("src", "m-1", 1, None).uuid
        );
    }
}
