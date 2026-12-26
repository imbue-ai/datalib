//! The raw rows a render reads, and the one table of Codex's own.

use anyhow::{Context, Result};
use datalib_etl_agent_sessions_render::organize::Transcript;
use datalib_etl_organize::{json, text, Row, Table};

use crate::render::Around;

pub static TRANSCRIPTS: Table = Table {
    name: "transcripts",
    key: "id",
    columns: &[text("title"), text("cwd"), text("parent_thread_id")],
};
/// Each line of each thread.
pub static RECORDS: Table = Table {
    name: "records",
    key: "id",
    columns: &[text("transcript_id"), text("line_no"), json("payload")],
};
/// What a line takes from the lines around it, for each line that can be
/// shown: so that each is built alone, and one that is added to a thread
/// builds only those whose row here it changes.
pub static LINES: Table = Table {
    name: "organize_lines",
    // The raw row it is.
    key: "line",
    columns: &[
        // When it was written, in Unix milliseconds, and later than every
        // line before it. A rollout is written in order, and several of its
        // lines can say one millisecond, or none.
        text("at"),
        // The model the last `turn_context` before it names.
        text("model"),
        // `yes` where a `user_message` event repeats it: the person typed it.
        text("typed"),
        // For a tool's output, the name of the tool it is of.
        text("tool"),
    ],
};

pub fn transcript(row: &Row) -> Transcript {
    let own = |column| row.get(column).map(String::from);
    Transcript {
        id: row.key().to_string(),
        title: own("title"),
        cwd: own("cwd"),
        ran_in: own("parent_thread_id"),
        source_url: None,
    }
}

pub fn line_no(record: &Row) -> Result<i64> {
    let n = record.get("line_no").context("no line_no")?;
    Ok(n.parse()?)
}

impl Around {
    pub fn row(self, record: &Row) -> Row {
        LINES
            .row(record.key())
            .set("at", self.at_ms.map(|ms| ms.to_string()))
            .set("model", self.model)
            .set("typed", self.typed.then(|| "yes".to_string()))
            .set("tool", self.tool)
    }

    pub fn read(row: &Row) -> Result<Self> {
        let own = |column| row.get(column).map(String::from);
        Ok(Around {
            at_ms: row.get("at").map(str::parse).transpose()?,
            model: own("model"),
            typed: row.get("typed").is_some(),
            tool: own("tool"),
        })
    }
}
