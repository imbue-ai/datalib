//! Claude Code's transcripts as nodes: each thing a record says, each
//! transcript, and the project over it.

use std::collections::HashMap;

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl_agent_sessions_render::organize::{Sessions, RECORD_BLOBS, SESSIONS};
use datalib_etl_agent_sessions_render::str_of;
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::organize::{CHATS, MESSAGES};
use datalib_etl_chat_common::render::layout_params;
use datalib_etl_claude_code::ids;
use datalib_etl_claude_code::ingest::parse::transcript_id;
use datalib_etl_organize::{Function, Output, Reader, Row, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;
use serde_json::Value;

use crate::raw::{transcript, RECORDS, TRANSCRIPTS};
use crate::render::{self, Record, RENDER_VERSION};

static FUNCTIONS: &[Function] = &[
    Function::new("placed", Units::Rows(&TRANSCRIPTS)).writes(&CHATS),
    Function::new("session", Units::Rows(&TRANSCRIPTS)).writes(&SESSIONS),
    // What a tool's result finds its call by.
    Function::new("called", Units::Rows(&RECORDS)).writes(&MESSAGES),
    Function::new("record", Units::Rows(&RECORDS)),
    Function::new("transcript", Units::Rows(&TRANSCRIPTS)),
    Function::new("project", Units::Values(&CHATS, "place")),
    // A session that sub-agents ran in and the raw store does not hold.
    Function::new("lost_session", Units::Values(&SESSIONS, "ran_in")),
];

pub struct ClaudeCode {
    sessions: Sessions,
    max_tool_result_bytes: usize,
}

impl ClaudeCode {
    /// `files_in` is the step whose blob store holds the images.
    pub fn new(source_id: String, files_in: String, max_tool_result_bytes: usize) -> Self {
        let sessions = Sessions {
            source_id,
            files_in,
            profile: render::profile(),
            project_kind: crate::kinds::CLAUDE_CODE_PROJECT,
            project_id: ids::project,
            document_id: ids::transcript_document,
            sub_agent: "subagent",
        };
        ClaudeCode {
            sessions,
            max_tool_result_bytes,
        }
    }
}

#[async_trait]
impl Source for ClaudeCode {
    fn id(&self) -> &str {
        &self.sessions.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn params(&self) -> String {
        let (files_in, bytes) = (&self.sessions.files_in, self.max_tool_result_bytes);
        format!("{} files in {files_in}, {bytes} bytes", layout_params())
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![&TRANSCRIPTS, &RECORDS, &RECORD_BLOBS]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let sessions = &self.sessions;
        match name {
            "placed" => Ok(sessions.place(transcript(&its(&TRANSCRIPTS, unit, read).await?))),
            "session" => Ok(sessions.session(transcript(&its(&TRANSCRIPTS, unit, read).await?))),
            "called" => self.called(unit, read).await,
            "record" => self.record(unit, read).await,
            "transcript" => self.transcript(unit, read).await,
            "project" => sessions.project(unit),
            "lost_session" => sessions.lost_session(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

/// The row a unit is.
async fn its(table: &'static Table, unit: &str, read: &Reader) -> anyhow::Result<Row> {
    let row = read.get(table, unit).await?;
    row.context("a unit is a row that is there")
}

impl ClaudeCode {
    /// The record of `row`, whose payload is `raw`. One with no stamp takes
    /// its transcript's first.
    async fn said<'a>(
        &'a self,
        row: &Row,
        raw: &'a Value,
        read: &Reader,
    ) -> anyhow::Result<Option<Record<'a>>> {
        let Some(uuid) = str_of(raw, "uuid") else {
            return Ok(None);
        };
        let mut at_ms = str_of(raw, "timestamp").and_then(iso_to_ms);
        if at_ms.is_none() {
            let file = row.get("transcript_id").context("no transcript_id")?;
            let transcript = read.get(&TRANSCRIPTS, file).await?;
            let started = transcript.as_ref().and_then(|t| t.get("started_at"));
            at_ms = started.and_then(iso_to_ms);
        }
        Ok(Some(Record {
            source_id: &self.sessions.source_id,
            uuid,
            raw,
            at_ms,
            max_bytes: self.max_tool_result_bytes,
        }))
    }

    async fn called(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = its(&RECORDS, unit, read).await?;
        let Some(raw) = read.json(&row, "payload") else {
            return Ok(Output::default());
        };
        let Some(record) = self.said(&row, &raw, read).await? else {
            return Ok(Output::default());
        };
        Ok(Output::rows(record.calls().map(|(n, call, node)| {
            let row = MESSAGES.row(format!("{unit}#{n}"));
            row.set("called", call.to_string())
                .set("node_uuid", node.uuid)
        })))
    }

    async fn record(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = its(&RECORDS, unit, read).await?;
        let Some(raw) = read.json(&row, "payload") else {
            return Ok(Output::default());
        };
        let Some(record) = self.said(&row, &raw, read).await? else {
            return Ok(Output::default());
        };
        let mut tools = HashMap::new();
        for call in record.answers() {
            if let Some(tool) = tool_called(call, read).await? {
                tools.insert(call, tool);
            }
        }
        let at_ms = record.at_ms.unwrap_or_default();
        let items = record.items(&tools).into_iter().enumerate();
        let items = items.map(|(n, item)| {
            let order = OrderKey::default().number(item.date_ms.unwrap_or_default());
            let order = order.number(at_ms).text(unit).number(n as i64);
            (order, item)
        });
        let file = row.get("transcript_id").context("no transcript_id")?;
        let transcript = transcript_of(&raw, file, read).await?;
        self.sessions
            .placed(&transcript, file, items.collect(), read)
            .await
    }

    async fn transcript(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = its(&TRANSCRIPTS, unit, read).await?;
        let mut own = transcript(&row);
        let meta = read.json(&row, "payload");
        let cloud = meta.as_ref().and_then(|m| str_of(m, "cloud_session_id"));
        own.source_url = cloud.map(|id| format!("https://claude.ai/code/{id}"));
        self.sessions.document(own, read).await
    }
}

/// The transcript a record is part of: the one it names, or the one whose
/// file it is in where the raw store does not hold that.
async fn transcript_of(raw: &Value, file: &str, read: &Reader) -> anyhow::Result<String> {
    let session = str_of(raw, "sessionId").unwrap_or_default();
    let named = transcript_id(session, str_of(raw, "agentId"));
    let held = named == file || read.get(&CHATS, &named).await?.is_some();
    Ok(if held { named } else { file.to_string() })
}

/// The name of the tool that `call` is of, which only the call says.
async fn tool_called(call: &str, read: &Reader) -> anyhow::Result<Option<String>> {
    let found = read.list(&MESSAGES, "called", call).await?;
    let Some((record, n)) = found.first().and_then(|m| m.key().rsplit_once('#')) else {
        return Ok(None);
    };
    let row = read.get(&RECORDS, record).await?;
    let raw = row.as_ref().and_then(|row| read.json(row, "payload"));
    Ok(raw.and_then(|raw| render::tool_named(&raw, n.parse().ok()?).map(String::from)))
}
