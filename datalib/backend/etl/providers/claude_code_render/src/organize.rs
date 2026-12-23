//! Claude Code's transcripts as nodes. A record is its own unit, so a
//! session that grows builds the new records and its own node.

use async_trait::async_trait;
use datalib_etl_agent_sessions_render::{project_node, str_of};
use datalib_etl_chat_common::normalize::iso_to_ms;
use datalib_etl_chat_common::organize::message_nodes;
use datalib_etl_chat_common::render::name_shown;
use datalib_etl_claude_code::ids;
use datalib_etl_organize::{
    json, text, Node, Organize, Output, Reader, Source, Table, Units, FILINGS, NODES,
};
use datalib_time::record_stamp_from_unix_millis_at;

use crate::kinds::{CLAUDE_CODE_PROJECT, CLAUDE_CODE_SESSION};
use crate::render::{display_of, items_alone, profile};

static TRANSCRIPTS: Table = Table {
    name: "transcripts",
    key: "id",
    columns: &[json("payload")],
};
static RECORDS: Table = Table {
    name: "records",
    key: "id",
    columns: &[text("transcript_id"), json("payload")],
};
/// Where each transcript ran: its directory, and for a sub-agent's the
/// session that started it.
static RAN_IN: Table = Table {
    name: "organize_ran_in",
    key: "transcript",
    columns: &[text("cwd").indexed(), text("session").indexed()],
};

pub fn source(source_id: &str) -> Source {
    let id = || source_id.to_string();
    Source {
        raw: vec![&TRANSCRIPTS, &RECORDS],
        functions: vec![
            Box::new(Records { source_id: id() }),
            Box::new(Sessions { source_id: id() }),
            Box::new(Projects { source_id: id() }),
            Box::new(UnheldSessions { source_id: id() }),
        ],
        shared: vec![&NODES, &FILINGS],
        ..Source::of(source_id)
    }
}

struct Records {
    source_id: String,
}

#[async_trait]
impl Organize for Records {
    fn name(&self) -> &'static str {
        "record"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&RECORDS)]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(row) = read.get(&RECORDS, unit).await? else {
            return Ok(Output::default());
        };
        let Some(record) = row.json("payload")? else {
            return Ok(Output::default());
        };
        let transcript = row.get("transcript_id").unwrap_or_default();
        let session = ids::transcript_document(&self.source_id, transcript);
        let profile = profile();
        let raw = (RECORDS.name, unit);
        Ok(Output::rows(
            items_alone(&self.source_id, &record)
                .iter()
                .flat_map(|item| message_nodes(&profile, item, &session, raw)),
        ))
    }
}

struct Sessions {
    source_id: String,
}

#[async_trait]
impl Organize for Sessions {
    fn name(&self) -> &'static str {
        "session"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Rows(&TRANSCRIPTS)]
    }
    fn helpers(&self) -> Vec<&'static Table> {
        vec![&RAN_IN]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let row = read.get(&TRANSCRIPTS, unit).await?;
        let Some(meta) = row.map(|r| r.json("payload")).transpose()?.flatten() else {
            return Ok(Output::default());
        };
        let session = str_of(&meta, "session_id").unwrap_or(unit);
        let agent = str_of(&meta, "agent_id");
        let cwd = str_of(&meta, "cwd");
        let mut parent_title = None;
        if agent.is_some() {
            let parent = read.get(&TRANSCRIPTS, session).await?;
            let parent = parent.map(|r| r.json("payload")).transpose()?.flatten();
            parent_title = parent.and_then(|p| str_of(&p, "title").map(str::to_string));
        }
        let project = cwd.map(|cwd| ids::project(&self.source_id, cwd).uuid);
        let parent = agent.map(|_| ids::transcript(&self.source_id, session, None).uuid);
        let started = str_of(&meta, "started_at").and_then(iso_to_ms);
        let node = Node {
            name: Some(name_shown(&display_of(&meta, parent_title.as_deref()))),
            is_place: project.is_none(),
            parent_uuid: parent.or(project),
            is_document: true,
            created_at: record_stamp_from_unix_millis_at(started, None, ids::STAMP_PRECISION),
            raw: Some((TRANSCRIPTS.name, unit.to_string())),
            ..Node::new(
                &ids::transcript(&self.source_id, session, agent),
                CLAUDE_CODE_SESSION,
            )
        };
        let ran_in = RAN_IN
            .row(unit)
            .set("cwd", cwd.map(str::to_string))
            .set("session", agent.map(|_| session.to_string()));
        Ok(Output::rows(vec![node.row(), ran_in]))
    }
}

struct Projects {
    source_id: String,
}

#[async_trait]
impl Organize for Projects {
    fn name(&self) -> &'static str {
        "project"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&RAN_IN, "cwd")]
    }
    async fn build(&self, unit: &str, _: &Reader) -> anyhow::Result<Output> {
        let id = ids::project(&self.source_id, unit);
        let node = project_node(&self.source_id, CLAUDE_CODE_PROJECT, id);
        Ok(Output::rows(vec![Node::of(&node).row()]))
    }
}

/// A session with no transcript here, which a sub-agent's names: a node
/// for the sub-agent to sit in.
struct UnheldSessions {
    source_id: String,
}

#[async_trait]
impl Organize for UnheldSessions {
    fn name(&self) -> &'static str {
        "unheld_session"
    }
    fn version(&self) -> u32 {
        1
    }
    fn units(&self) -> Vec<Units> {
        vec![Units::Values(&RAN_IN, "session")]
    }
    async fn build(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        if read.get(&TRANSCRIPTS, unit).await?.is_some() {
            return Ok(Output::default());
        }
        let agents = read.list(&RAN_IN, "session", unit).await?;
        let Some(first) = agents.first() else {
            return Ok(Output::default());
        };
        let project = first
            .get("cwd")
            .map(|c| ids::project(&self.source_id, c).uuid);
        Ok(Output::rows(vec![Node {
            parent_uuid: project,
            ..Node::new(
                &ids::transcript(&self.source_id, unit, None),
                CLAUDE_CODE_SESSION,
            )
        }
        .row()]))
    }
}
