//! Codex's rollouts as nodes: each line that says something, each thread,
//! and the project over it.

use anyhow::Context;
use async_trait::async_trait;
use datalib_etl_agent_sessions_render::organize::{Sessions, Transcript, RECORD_BLOBS, SESSIONS};
use datalib_etl_chat_common::organize::CHATS;
use datalib_etl_chat_common::render::layout_params;
use datalib_etl_codex::ids;
use datalib_etl_organize::{Function, Output, Reader, Source, Table, Units};
use datalib_etl_render::order_key::OrderKey;

use crate::raw::{line_no, transcript, LINES, RECORDS, TRANSCRIPTS};
use crate::render::{self, Around, Line, RENDER_VERSION};

static FUNCTIONS: &[Function] = &[
    Function::new("placed", Units::Rows(&TRANSCRIPTS)).writes(&CHATS),
    Function::new("session", Units::Rows(&TRANSCRIPTS)).writes(&SESSIONS),
    // What each line of a thread takes from the others.
    Function::new("around", Units::Values(&RECORDS, "transcript_id")).writes(&LINES),
    Function::new("line", Units::Rows(&RECORDS)),
    Function::new("thread", Units::Rows(&TRANSCRIPTS)),
    Function::new("project", Units::Values(&CHATS, "place")),
    // A thread that others were spawned from and the raw store does not hold.
    Function::new("lost_thread", Units::Values(&SESSIONS, "ran_in")),
];

pub struct Codex {
    sessions: Sessions,
    max_tool_result_bytes: usize,
}

impl Codex {
    /// `files_in` is the step whose blob store holds the images.
    pub fn new(source_id: String, files_in: String, max_tool_result_bytes: usize) -> Self {
        let sessions = Sessions {
            source_id,
            files_in,
            profile: render::profile(),
            project_kind: crate::kinds::CODEX_PROJECT,
            project_id: ids::project,
            document_id: ids::thread,
            sub_agent: "sub-agent",
        };
        Codex {
            sessions,
            max_tool_result_bytes,
        }
    }
}

#[async_trait]
impl Source for Codex {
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
            "placed" => Ok(sessions.place(thread(unit, read).await?)),
            "session" => Ok(sessions.session(thread(unit, read).await?)),
            "around" => around(unit, read).await,
            "line" => self.line(unit, read).await,
            "thread" => sessions.document(thread(unit, read).await?, read).await,
            "project" => sessions.project(unit),
            "lost_thread" => sessions.lost_session(unit, read).await,
            other => anyhow::bail!("no function {other}"),
        }
    }
}

async fn thread(unit: &str, read: &Reader) -> anyhow::Result<Transcript> {
    let row = read.get(&TRANSCRIPTS, unit).await?;
    Ok(transcript(&row.context("a unit is a row that is there")?))
}

/// Reads the whole thread, which nothing else does.
async fn around(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let mut records = read.list(&RECORDS, "transcript_id", unit).await?;
    records.sort_by_cached_key(|r| line_no(r).ok());
    let lines: Vec<_> = records
        .iter()
        .filter_map(|r| Some((r, read.json(r, "payload")?)))
        .collect();
    let around = render::around(lines.iter().map(|(_, line)| line));
    let rows = lines.iter().zip(around);
    Ok(Output::rows(rows.filter_map(|((r, _), a)| Some(a?.row(r)))))
}

impl Codex {
    async fn line(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(around) = read.get(&LINES, unit).await? else {
            return Ok(Output::default());
        };
        let row = read.get(&RECORDS, unit).await?;
        let row = row.context("a unit is a row that is there")?;
        let Some(raw) = read.json(&row, "payload") else {
            return Ok(Output::default());
        };
        let thread = row.get("transcript_id").context("no transcript_id")?;
        let line_no = line_no(&row)?;
        let line = Line {
            source_id: &self.sessions.source_id,
            thread,
            line_no,
            around: Around::read(&around)?,
            max_bytes: self.max_tool_result_bytes,
        };
        let order = OrderKey::default().number(line_no);
        let items = line.item(&raw).map(|item| (order, item));
        let items = items.into_iter().collect();
        self.sessions.placed(thread, thread, items, read).await
    }
}
