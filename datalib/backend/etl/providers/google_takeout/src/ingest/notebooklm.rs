//! `NotebookLM/<notebook>/`: a notebook's own record, its sources', the
//! sources it searched the web for, and its chats, a row a file. The
//! text of a source (`Sources/<source>.html`) is left out.
//!
//! A chat is a page of `USER: ` and `MODEL: ` turns, the newest first and
//! with no dates. It is kept as those turns, oldest first.
//!
//! A notebook and a search are keyed by when they were made: their
//! folder and file are named by a title and a number, both of which can
//! change, and an export older than late 2026 gives a notebook no `id`.

use anyhow::{Context, Result};
use datalib_time::record_stamp_ms;
use serde_json::{json, Value};

use super::export_records::{str_of, Record};
use super::per_file::Feed;

const DIR: &str = "NotebookLM";

pub const FEED: Feed = Feed {
    name: "notebooklm",
    dir: DIR,
    reads: |rel| File::of(rel).is_some(),
    products_inside: false,
};

/// What a file of a notebook's folder is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum File {
    Notebook,
    Source,
    SourceSearch,
    Chat,
}

impl File {
    pub fn of(rel: &str) -> Option<Self> {
        let parts: Vec<&str> = rel.split('/').collect();
        match parts.as_slice() {
            [DIR, _, f] if f.ends_with(" metadata.json") => Some(Self::Notebook),
            [DIR, _, "Sources", f] if f.ends_with(" metadata.json") => Some(Self::Source),
            [DIR, _, "Discovered Sources", f] if f.ends_with(".json") => Some(Self::SourceSearch),
            [DIR, _, "Chat History", f] if f.ends_with(".html") => Some(Self::Chat),
            _ => None,
        }
    }
}

/// The folder of the notebook `rel` is of.
pub fn notebook_of(rel: &str) -> Option<&str> {
    rel.split('/').nth(1)
}

/// Whether `rel` is the text of a source.
pub fn is_source_text(rel: &str) -> bool {
    rel.split('/').nth(2) == Some("Sources") && File::of(rel).is_none()
}

pub fn parse(rel: &str, bytes: &[u8]) -> Result<Vec<Record>> {
    let file = File::of(rel).with_context(|| format!("{rel} is not one this feed reads"))?;
    let (kind, date_at) = match file {
        File::Notebook => ("notebook", "/metadata/createTime"),
        File::Source => ("source", "/metadata/sourceAddedTimestamp"),
        File::SourceSearch => ("search", "/createdAt"),
        File::Chat => return Ok(vec![chat(rel, bytes)?]),
    };
    let payload: Value = serde_json::from_slice(bytes).context("parse the file's JSON")?;
    let occurred_at = str_of(&payload, date_at);
    let made = occurred_at.as_deref().and_then(record_stamp_ms);
    let key = match (file, made) {
        (File::Source, _) => rel.to_string(),
        (_, Some(made)) => format!("{kind}:{made}"),
        (_, None) => {
            let shape = super::shape::shape_rel(rel);
            return Err(super::unknown_layout(
                &shape,
                "does not say when it was made",
            ));
        }
    };
    Ok(vec![Record {
        key,
        occurred_at,
        payload,
    }])
}

fn chat(rel: &str, bytes: &[u8]) -> Result<Record> {
    let html = std::str::from_utf8(bytes).context("the chat is not UTF-8")?;
    let turns = turns(html);
    if turns.is_empty() {
        let shape = super::shape::shape_rel(rel);
        return Err(super::unknown_layout(
            &shape,
            "holds no `USER:` or `MODEL:` turn",
        ));
    }
    Ok(Record {
        // `Chat Session - <uuid>.html`.
        key: rel.rsplit('/').next().unwrap_or(rel).to_string(),
        occurred_at: None,
        payload: json!({ "turns": turns }),
    })
}

const SPEAKERS: [&str; 2] = ["USER", "MODEL"];

/// The turns of a chat's page, oldest first.
fn turns(html: &str) -> Vec<Value> {
    let mut out: Vec<(&str, String)> = Vec::new();
    for line in html.lines() {
        let opens = SPEAKERS.iter().find_map(|who| {
            let said = line.strip_prefix(who)?.strip_prefix(": ")?;
            Some((*who, said))
        });
        match (opens, out.last_mut()) {
            (Some((who, said)), _) => out.push((who, said.to_string())),
            (None, Some((_, html))) => {
                html.push('\n');
                html.push_str(line);
            }
            (None, None) => {}
        }
    }
    out.iter()
        .rev()
        .map(|(who, html)| json!({"speaker": who, "html": html.trim()}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_reads_oldest_turn_first() {
        let html = "MODEL: <p>Warp core stable.</p>\n<p>All decks report.</p>\n\
                    USER: <p>Status?</p>\n";
        assert_eq!(
            turns(html),
            [
                json!({"speaker": "USER", "html": "<p>Status?</p>"}),
                json!({"speaker": "MODEL", "html": "<p>Warp core stable.</p>\n<p>All decks report.</p>"}),
            ]
        );
    }

    #[test]
    fn a_source_is_read_and_its_text_is_not() {
        let text = "NotebookLM/Warp theory/Sources/Cochrane.html";
        assert_eq!(File::of(text), None);
        assert!(is_source_text(text));
        let source = "NotebookLM/Warp theory/Sources/Cochrane metadata.json";
        assert_eq!(File::of(source), Some(File::Source));
        assert!(!is_source_text(source));
    }
}
