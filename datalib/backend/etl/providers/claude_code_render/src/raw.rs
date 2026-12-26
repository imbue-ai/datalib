//! The raw rows a render reads.

use datalib_etl_agent_sessions_render::organize::Transcript;
use datalib_etl_organize::{json, text, Row, Table};

pub static TRANSCRIPTS: Table = Table {
    name: "transcripts",
    key: "id",
    columns: &[
        text("session_id"),
        text("agent_id"),
        text("title"),
        text("cwd"),
        text("started_at"),
        json("payload"),
    ],
};
/// Each line of a transcript that says something. `transcript_id` is the
/// file it is in, which a few records name another session than.
pub static RECORDS: Table = Table {
    name: "records",
    key: "id",
    columns: &[text("transcript_id"), json("payload")],
};

/// What the row says without its payload, which holds the link.
pub fn transcript(row: &Row) -> Transcript {
    let own = |column| row.get(column).map(String::from);
    Transcript {
        id: row.key().to_string(),
        title: own("title"),
        cwd: own("cwd"),
        ran_in: own("agent_id").and_then(|_| own("session_id")),
        source_url: None,
    }
}
