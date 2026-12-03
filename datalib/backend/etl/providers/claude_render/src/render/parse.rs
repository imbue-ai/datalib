//! Reads a `claude` raw store into typed rows for render: conversations,
//! Cowork tasks put into the export shape, projects and their documents.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl_chat_common::BlobsAt;
use datalib_etl_render::inputs::{Inputs, RawRange};
use serde_json::{Map, Value};
use sqlx::sqlite::SqlitePool;

use datalib_etl_claude::ingest::cowork;
use datalib_etl_claude::ingest::db::{
    self, db_path_for, LoadedConversation, LoadedCoworkSession, LoadedRaw,
};
use datalib_etl_claude::ingest::normalize::normalize_to_export_shape;
use datalib_etl_claude::ingest::schema_raw::ConversationAttachmentRow;

/// SQL projection that maps an Anthropic `file_uuid` to its CAS
/// blake3. Render reads a batch of conversations' bytes through it.
pub(crate) const ATTACHMENTS_PROJECTION_SQL: &str = "
    SELECT file_uuid AS ref_id, blake3,
           NULL AS content_type, NULL AS upstream_name
      FROM claude_attachments
     WHERE file_uuid IN ({placeholders}) AND blake3 IS NOT NULL";

#[derive(Debug, Clone)]
pub struct AccountRow {
    pub account_uuid: String,
    pub email: Option<String>,
    pub full_name: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct ProjectRow {
    /// Whoever made the project — in a Team workspace routinely not the
    /// account that downloaded it. The name is in the payload beside
    /// the UUID, which is the only place it is available: an org
    /// colleague has no `users` row here to look up.
    pub creator_uuid: String,
    pub creator_name: Option<String>,
    pub project_uuid: String,
    /// Owning Anthropic organization, same provenance as
    /// [`ConversationRow::org_uuid`] — a project lives in exactly one
    /// org and its grid rows carry that scope.
    pub org_uuid: Option<String>,
    pub org_name: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    /// The project's custom instructions ("prompt template" upstream).
    /// Only the detail endpoint returns this; absent from the listing.
    pub prompt_template: Option<String>,
    pub is_starter: Option<bool>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub raw_json: Value,
    /// This project's knowledge documents, sorted by `(created_at, uuid)`.
    pub docs: Vec<ProjectDocRow>,
    /// Every raw row this project's page reads — its row and its
    /// documents from the load, the viewer's `users` row as render
    /// looks it up.
    pub inputs: Inputs,
}

/// One knowledge document attached to a project. The text is inline
/// in `content` — there is no separate fetch and nothing in the CAS.
#[derive(Debug, Clone)]
pub struct ProjectDocRow {
    pub project_uuid: String,
    pub doc_uuid: String,
    pub file_name: Option<String>,
    pub content: Option<String>,
    pub created_at: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct ConversationRow {
    pub account_uuid: String,
    pub conversation_uuid: String,
    pub project_uuid: Option<String>,
    /// Owning Anthropic organization UUID, lifted from `_source.org_uuid`
    /// in the normalized payload. Used to disambiguate conversations
    /// that share an account but live in different orgs (e.g. personal
    /// Max plan vs. a Team-plan workspace).
    pub org_uuid: Option<String>,
    /// Human-readable org name, when available (from `_source.org_name`).
    pub org_name: Option<String>,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct MessageRow {
    pub conversation_uuid: String,
    pub message_uuid: String,
    pub parent_message_uuid: Option<String>,
    pub sender: Option<String>,
    pub text: Option<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct ContentBlockRow {
    pub message_uuid: String,
    pub block_index: usize,
    pub r#type: Option<String>,
    pub text: Option<String>,
    pub start_timestamp: Option<String>,
    pub stop_timestamp: Option<String>,
    pub raw_json: Value,
}

#[derive(Debug, Clone)]
pub struct AttachmentRow {
    pub message_uuid: String,
    pub attachment_index: usize,
    /// "attachment" or "file"
    pub kind: String,
    pub raw_json: Value,
}

/// One conversation as it sits between download and render: the upstream
/// JSON payload (full, normalized to export shape — shredded on demand
/// into messages / content blocks / attachments) paired with the
/// surfaced [`ConversationRow`]
/// metadata.
#[derive(Debug, Clone)]
pub struct ClaudeConversation {
    pub conv: ConversationRow,
    pub upstream_payload: Value,
    /// Every raw row this conversation reads — its row and attachment
    /// edges from the load, its account's `users` row and its project as
    /// render looks them up.
    pub inputs: Inputs,
}

/// Shredded form of one conversation. Built by [`shred`] only for
/// conversations that have actually changed (or are being rendered for
/// the first time).
#[derive(Debug, Clone)]
pub struct ShreddedConversation {
    pub conv: ConversationRow,
    pub messages: Vec<MessageRow>,
    pub content_blocks: Vec<ContentBlockRow>,
    pub attachments: Vec<AttachmentRow>,
}

/// Result of the dolt_diff scan. Travels alongside the parsed bag so
/// render can advance the cursor + log timing without a second
/// round-trip.
#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    /// `Some(set)` → render only the conversations and projects whose
    /// UUID is in `set`: the ones the driver found stale through their
    /// declared inputs, plus the ones the diff named. `None` → render
    /// everything. Conversation and project UUIDs share one set because
    /// they are drawn from disjoint upstream id spaces, so a membership
    /// test can't confuse them.
    pub render: Option<HashSet<String>>,
    /// Render unit keys the driver found stale whose row is gone from both
    /// entity tables — declared with nothing so their pages go.
    pub gone: Vec<String>,
    pub new_head: Option<String>,
    pub scan_elapsed: Option<Duration>,
}

/// Each project the conversations' payloads name, found by a seek past the
/// one before it in `conversations_by_project`, which reads no payload,
/// and the organization of one conversation in it.
const CONVERSATION_PROJECTS_SQL: datalib_sql::Sql = datalib_sql::sql!(
    "claude_render.list_conversation_projects",
    "WITH RECURSIVE p(id) AS (
        SELECT min(json_extract(payload, '$.project.uuid'))
          FROM conversations INDEXED BY conversations_by_project
        UNION ALL
        SELECT (SELECT min(json_extract(payload, '$.project.uuid'))
                  FROM conversations INDEXED BY conversations_by_project
                 WHERE json_extract(payload, '$.project.uuid') > p.id)
          FROM p WHERE p.id IS NOT NULL)
     SELECT id,
            (SELECT org_uuid FROM conversations INDEXED BY conversations_by_project
              WHERE json_extract(payload, '$.project.uuid') = p.id LIMIT 1)
       FROM p WHERE id IS NOT NULL"
);

/// Each organization a conversation is in, by a seek past the one before
/// it in `conversations_org`, and its name off one of its conversations.
const CONVERSATION_ORGS_SQL: datalib_sql::Sql = datalib_sql::sql!(
    "claude_render.list_conversation_orgs",
    "WITH RECURSIVE o(id) AS (
        SELECT min(org_uuid) FROM conversations INDEXED BY conversations_org
        UNION ALL
        SELECT (SELECT min(org_uuid) FROM conversations INDEXED BY conversations_org
                 WHERE org_uuid > o.id)
          FROM o WHERE o.id IS NOT NULL)
     SELECT id,
            (SELECT json_extract(payload, '$._source.org_name')
               FROM conversations INDEXED BY conversations_org
              WHERE org_uuid = o.id LIMIT 1)
       FROM o WHERE id IS NOT NULL"
);

#[derive(Clone, Default)]
pub struct ParsedExport {
    pub accounts: Vec<AccountRow>,
    /// Anthropic's UUID for the account whose login produced this
    /// mirror. Every page here belongs to it, including a project
    /// somebody else in the org created.
    pub viewer_account_uuid: Option<String>,
    /// The projects to render this pass — narrowed by the diff scan,
    /// exactly like [`Self::conversations`].
    pub projects: Vec<ProjectRow>,
    /// `project_uuid → name` over **every** stored project, not just the
    /// changed ones. Conversations put their project's human name in the
    /// `project` grid column, and a conversation can be re-rendered in a
    /// pass where its project didn't change.
    pub project_name_by_uuid: std::collections::HashMap<String, String>,
    /// Every stored project, each its own page, over every stored project
    /// as above.
    pub stored_projects: std::collections::HashSet<String>,
    /// Every project a stored conversation is in, whichever conversations
    /// this pass renders, with the organization one of them is in.
    pub conversation_projects: Vec<(String, Option<String>)>,
    /// Every organization a stored conversation or project is in, by its
    /// uuid, with its name where one of them says it.
    pub orgs: std::collections::BTreeMap<String, Option<String>>,
    pub conversations: Vec<ClaudeConversation>,
    /// Conversations whose rows would not build, by raw id, and why.
    pub failed: Vec<(String, String)>,
    pub scan: ScanResult,
    /// Where render reads the conversations' attachment bytes, a batch
    /// at a time. `None` when no store was read.
    pub blobs_at: Option<BlobsAt>,
}

impl ParsedExport {
    /// What the grid's Account column shows for one of Anthropic's user
    /// UUIDs. The email first — an account is a login, and two people in
    /// one org can share a full name — then the name, and the UUID only
    /// when the `users` table has no row at all.
    pub fn account_label(&self, uuid: &str) -> Option<String> {
        let row = self.accounts.iter().find(|a| a.account_uuid == uuid);
        datalib_etl_chat_common::account_label(
            uuid,
            row.and_then(|a| a.email.as_deref()),
            row.and_then(|a| a.full_name.as_deref()),
        )
    }

    pub fn viewer_account_label(&self) -> Option<String> {
        self.account_label(self.viewer_account_uuid.as_deref()?)
    }
}

fn str_field(v: &Map<String, Value>, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(String::from)
}

pub fn parse(path: &Path, source_id: &str, range: RawRange<'_>) -> Result<ParsedExport> {
    let db_path = db_path_for(path);
    if db_path.exists() {
        return parse_doltlite(&db_path, source_id, range);
    }
    // No store: this source has never been downloaded. That is the
    // normal state of every source in a freshly scaffolded config, not
    // an error — render nothing and succeed. A store that exists but
    // can't be read still fails above. See docs/dev/step_protocol.md,
    // "Rendering a source with no data".
    Ok(ParsedExport::default())
}

fn parse_doltlite(db_path: &Path, source_id: &str, range: RawRange<'_>) -> Result<ParsedExport> {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(async move { parse_doltlite_async(db_path, source_id, range).await })
    })
}

async fn parse_doltlite_async(
    db_path: &Path,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedExport> {
    // Opened at the driver's commit, else HEAD. No commit means nothing
    // has been committed here to render: emptiness, not a reason to read
    // the working set.
    let Some(reader) = datalib_etl::doltlite_raw::open_reader(db_path, range.pin)
        .await
        .with_context(|| format!("open claude doltlite for render {}", db_path.display()))?
    else {
        return Ok(ParsedExport::default());
    };
    let commit = reader.pin().commit().to_string();
    let parsed = parse_open(&reader, source_id, range).await;
    // Closed, not dropped: render opens this store again for the bytes.
    reader.close().await;
    let mut parsed = parsed?;
    parsed.blobs_at = Some(BlobsAt {
        db_path: db_path.to_path_buf(),
        commit,
    });
    Ok(parsed)
}

async fn parse_open(
    reader: &datalib_etl::doltlite_raw::Reader,
    source_id: &str,
    range: RawRange<'_>,
) -> Result<ParsedExport> {
    let pool = reader.pool().clone();
    let pin = reader.pin().clone();

    // Open at one commit before anything reads this store: the diff below
    // and the rows behind it have to name that commit.
    //
    // No commit means the store cannot be read, which is *not* the same as
    // the source holding nothing; reading the working set instead would be
    // worse than either. An empty parse declares no render unit, so it deletes
    // nothing.

    // These read tables the download side also reads, through the one
    // reader of each in `ingest::db` (`users` through the shared
    // `doltlite_raw` helper).
    let users = datalib_etl::doltlite_raw::load_payloads(&pool, "users").await?;
    let first_user_uuid = db::first_user_uuid_from(&pool).await?;
    let all_convs = db::load_conversations_from(&pool).await?;
    let all_cowork = db::load_cowork_sessions_from(&pool).await?;
    let all_projects = load_project_rows(&pool).await?;

    let scan = scan_diff(
        &pool,
        source_id,
        range,
        &pin,
        &all_convs,
        &all_cowork,
        &all_projects,
    )
    .await?;

    let (filtered, cowork) = match &scan.render {
        None => (all_convs, all_cowork),
        Some(changed) => {
            let kept: Vec<LoadedConversation> = all_convs
                .into_iter()
                .filter(|c| changed.contains(&c.id))
                .collect();
            let cowork: Vec<LoadedCoworkSession> = all_cowork
                .into_iter()
                .filter(|s| changed.contains(&s.id))
                .collect();
            (kept, cowork)
        }
    };

    let mut cowork = cowork;
    db::load_cowork_events_into(&pool, &mut cowork).await?;

    let raw = LoadedRaw {
        users,
        first_user_uuid,
        conversations: filtered,
    };

    let mut parsed = parse_loaded(raw);
    parse_cowork(&mut parsed, cowork);

    // Projects go through the same changed-render-unit filter as
    // conversations.
    // `project_name_by_uuid` is loaded unfiltered, though — an unchanged
    // conversation that *is* being re-rendered (because something else
    // in its render unit moved) still has to resolve its project's name.
    parsed.project_name_by_uuid = name_index(&all_projects);
    parsed.stored_projects = all_projects
        .iter()
        .map(|p| p.project_uuid.clone())
        .collect();
    parsed.conversation_projects = CONVERSATION_PROJECTS_SQL
        .query_as()
        .fetch_all(&pool)
        .await
        .context("list the projects conversations are in")?;
    let conversation_orgs: Vec<(String, Option<String>)> = CONVERSATION_ORGS_SQL
        .query_as()
        .fetch_all(&pool)
        .await
        .context("list the organizations conversations are in")?;
    let project_orgs = all_projects
        .iter()
        .filter_map(|p| Some((p.org_uuid.clone()?, p.org_name.clone())));
    for (org, name) in conversation_orgs.into_iter().chain(project_orgs) {
        let held = parsed.orgs.entry(org).or_default();
        if held.is_none() {
            *held = name;
        }
    }
    parsed.projects = match &scan.render {
        None => all_projects,
        Some(changed) => all_projects
            .into_iter()
            .filter(|p| changed.contains(&p.project_uuid))
            .collect(),
    };
    parsed.scan = scan;

    // Each conversation declares the attachment edges its
    // `chat_messages[*].files[*].file_uuid` name; render reads their
    // bytes a batch at a time.
    let refs_by_conv: Vec<Vec<String>> = parsed
        .conversations
        .iter()
        .map(|conv| collect_attachment_ref_ids(&conv.upstream_payload))
        .collect();
    for (conv, refs) in parsed.conversations.iter_mut().zip(&refs_by_conv) {
        for file_uuid in refs {
            conv.inputs.read(
                "claude_attachments",
                &ConversationAttachmentRow::pk_recipe(&conv.conv.conversation_uuid, file_uuid),
            );
        }
    }
    Ok(parsed)
}

fn collect_attachment_ref_ids(payload: &Value) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let Some(messages) = payload
        .as_object()
        .and_then(|o| o.get("chat_messages"))
        .and_then(Value::as_array)
    else {
        return out;
    };
    for msg in messages {
        let Some(files) = msg.get("files").and_then(Value::as_array) else {
            continue;
        };
        for f in files {
            if let Some(id) = f.get("file_uuid").and_then(Value::as_str) {
                if seen.insert(id.to_string()) {
                    out.push(id.to_string());
                }
            }
        }
    }
    out
}

/// Load every project out of the raw store and hang its knowledge
/// documents off it. Two queries total, not one per project.
async fn load_project_rows(pool: &SqlitePool) -> Result<Vec<ProjectRow>> {
    let projects = db::load_projects_from(pool).await?;
    if projects.is_empty() {
        return Ok(Vec::new());
    }
    let mut docs_by_project: std::collections::HashMap<String, Vec<ProjectDocRow>> =
        std::collections::HashMap::new();
    for d in db::load_project_docs_from(pool).await? {
        docs_by_project
            .entry(d.project_uuid.clone())
            .or_default()
            .push(project_doc_row(d.project_uuid.clone(), d.id, d.payload));
    }

    let mut out = Vec::with_capacity(projects.len());
    for p in projects {
        let inputs = Inputs::default();
        inputs.read("projects", &p.id);
        let mut docs = docs_by_project.remove(&p.id).unwrap_or_default();
        for d in &docs {
            inputs.read("project_docs", &d.doc_uuid);
        }
        // Deterministic order: the render is a golden test, and the
        // upstream listing order is not promised to be stable.
        docs.sort_by(|a, b| {
            (a.created_at.as_deref().unwrap_or(""), a.doc_uuid.as_str())
                .cmp(&(b.created_at.as_deref().unwrap_or(""), b.doc_uuid.as_str()))
        });
        let mut row = project_row(p.id, p.org_uuid, p.org_name, p.payload, docs);
        row.inputs = inputs;
        out.push(row);
    }
    out.sort_by(|a, b| a.project_uuid.cmp(&b.project_uuid));
    Ok(out)
}

fn name_index(projects: &[ProjectRow]) -> std::collections::HashMap<String, String> {
    projects
        .iter()
        .filter_map(|p| Some((p.project_uuid.clone(), p.name.clone()?)))
        .collect()
}

fn project_row(
    project_uuid: String,
    org_uuid: Option<String>,
    org_name: Option<String>,
    payload: Value,
    docs: Vec<ProjectDocRow>,
) -> ProjectRow {
    let obj = payload.as_object().cloned().unwrap_or_default();
    let creator = obj
        .get("creator")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    ProjectRow {
        creator_uuid: str_field(&creator, "uuid").unwrap_or_default(),
        creator_name: str_field(&creator, "full_name").filter(|n| !n.trim().is_empty()),
        project_uuid,
        org_uuid,
        org_name,
        name: str_field(&obj, "name"),
        description: str_field(&obj, "description"),
        prompt_template: str_field(&obj, "prompt_template"),
        is_starter: obj.get("is_starter_project").and_then(Value::as_bool),
        created_at: str_field(&obj, "created_at"),
        updated_at: str_field(&obj, "updated_at"),
        raw_json: payload,
        docs,
        inputs: Inputs::default(),
    }
}

fn project_doc_row(project_uuid: String, doc_uuid: String, payload: Value) -> ProjectDocRow {
    let obj = payload.as_object().cloned().unwrap_or_default();
    ProjectDocRow {
        project_uuid,
        doc_uuid,
        file_name: str_field(&obj, "file_name"),
        content: str_field(&obj, "content"),
        created_at: str_field(&obj, "created_at"),
        raw_json: payload,
    }
}

/// Each stored Cowork task as the conversation its log reads as
/// (`ingest::cowork::to_export_shape`), beside the chats.
pub fn parse_cowork(parsed: &mut ParsedExport, sessions: Vec<LoadedCoworkSession>) {
    for s in sessions {
        let origin = cowork::Origin {
            account_uuid: parsed.viewer_account_uuid.as_deref(),
            org_uuid: s.org_uuid.as_deref().unwrap_or(""),
            org_name: s.org_name.as_deref(),
        };
        let conv = cowork::to_export_shape(&s.session, &s.events, &origin);
        let inputs = Inputs::default();
        inputs.read("cowork_sessions", &s.id);
        match build_conv_row(&conv) {
            Ok(Some(row)) => parsed.conversations.push(ClaudeConversation {
                conv: row,
                upstream_payload: conv,
                inputs,
            }),
            Ok(None) => {}
            Err(e) => parsed.failed.push((s.id, format!("{e:#}"))),
        }
    }
}

/// Phase 1: union over `dolt_diff_conversations`,
/// `dolt_diff_claude_attachments`, `dolt_diff_project_docs`,
/// `dolt_diff_projects` and the two Cowork tables to project the
/// changed render unit keys — conversation UUIDs from the first two, project
/// UUIDs from the next two, Cowork task ids from the last two. A user or
/// project rename reaches a conversation through the inputs it declared,
/// so nothing fans out.
async fn scan_diff(
    pool: &SqlitePool,
    source_id: &str,
    range: RawRange<'_>,
    pin: &datalib_etl::pin::Pin,
    conversations: &[LoadedConversation],
    cowork: &[LoadedCoworkSession],
    projects: &[ProjectRow],
) -> Result<ScanResult> {
    let scan = datalib_etl::doltlite_raw::scan_render_units(
        pool,
        range.cursor,
        pin,
        &datalib_etl::doltlite_raw::DiffScanSpec {
            fanout_query: None,
            render_unit_query: "
                SELECT DISTINCT render_unit_uuid FROM (
                    SELECT coalesce(to_id, from_id) AS render_unit_uuid
                      FROM dolt_diff_conversations
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_conversation_uuid, from_conversation_uuid)
                      FROM dolt_diff_claude_attachments
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_project_uuid, from_project_uuid)
                      FROM dolt_diff_project_docs
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_id, from_id)
                      FROM dolt_diff_projects
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_id, from_id)
                      FROM dolt_diff_cowork_sessions
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                    UNION
                    SELECT coalesce(to_session_id, from_session_id)
                      FROM dolt_diff_cowork_events
                     WHERE from_ref = ?1 AND to_ref = ?2 AND diff_type != 'unchanged'
                )
                WHERE render_unit_uuid IS NOT NULL
            ",
        },
    )
    .await?;
    // The driver names render units by the minted page uuid; the load wants
    // the upstream uuid.
    let by_key: std::collections::HashMap<String, &str> = conversations
        .iter()
        .map(|c| {
            (
                datalib_etl_claude::ids::conversation(source_id, &c.id).uuid,
                c.id.as_str(),
            )
        })
        .chain(cowork.iter().map(|s| {
            (
                datalib_etl_claude::ids::conversation(source_id, &s.id).uuid,
                s.id.as_str(),
            )
        }))
        .chain(projects.iter().map(|p| {
            (
                datalib_etl_claude::ids::project(source_id, &p.project_uuid).uuid,
                p.project_uuid.as_str(),
            )
        }))
        .collect();
    let narrowed = range.narrow_by(scan.render.as_ref(), |key| {
        by_key.get(key).map(|id| id.to_string())
    });
    Ok(ScanResult {
        render: narrowed.render,
        gone: narrowed.gone,
        new_head: scan.new_head,
        scan_elapsed: scan.scan_elapsed,
    })
}

pub fn parse_loaded(raw: datalib_etl_claude::ingest::db::LoadedRaw) -> ParsedExport {
    let mut out = ParsedExport::default();
    for u in &raw.users {
        let Some(obj) = u.as_object() else { continue };
        let Some(uuid) = str_field(obj, "uuid") else {
            continue;
        };
        out.accounts.push(AccountRow {
            account_uuid: uuid,
            email: str_field(obj, "email_address"),
            full_name: str_field(obj, "full_name"),
            raw_json: u.clone(),
        });
    }
    out.viewer_account_uuid = raw.first_user_uuid.clone();
    let account_uuid = raw.first_user_uuid.as_deref();
    for LoadedConversation {
        id,
        org_uuid,
        org_name,
        payload,
    } in raw.conversations
    {
        let normalized = match &org_uuid {
            Some(org) => normalize_to_export_shape(payload, account_uuid, org, org_name.as_deref()),
            None => payload,
        };
        let inputs = Inputs::default();
        inputs.read("conversations", &id);
        match build_conv_row(&normalized) {
            // The org is the stored column's, which the org listing reads
            // too: an export made from our own mirror keeps a `_source.org_uuid`
            // in its payload but stores none, and its org is emitted nowhere.
            Ok(Some(conv)) => out.conversations.push(ClaudeConversation {
                conv: ConversationRow { org_uuid, ..conv },
                upstream_payload: normalized,
                inputs,
            }),
            Ok(None) => {}
            Err(e) => out.failed.push((id, format!("{e:#}"))),
        }
    }
    out
}

/// Build the [`ConversationRow`] metadata for one fully-normalized
/// conversation payload. Returns `Ok(None)` if `c` isn't a JSON object.
/// The conversation's `chat_messages` (containing every message +
/// content block + attachment) is *not* walked here — that work is
/// deferred to [`shred`] so unchanged conversations never pay it.
pub fn build_conv_row(c: &Value) -> Result<Option<ConversationRow>> {
    let Some(c_obj) = c.as_object() else {
        return Ok(None);
    };
    let account_uuid = c_obj
        .get("account")
        .and_then(Value::as_object)
        .and_then(|a| a.get("uuid"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let conv_uuid = str_field(c_obj, "uuid").ok_or_else(|| anyhow!("conversation missing uuid"))?;
    let project_uuid = c_obj
        .get("project")
        .and_then(Value::as_object)
        .and_then(|p| p.get("uuid"))
        .and_then(Value::as_str)
        .map(String::from);

    let source = c_obj.get("_source").and_then(Value::as_object);
    let org_uuid = source
        .and_then(|s| s.get("org_uuid"))
        .and_then(Value::as_str)
        .map(String::from);
    let org_name = source
        .and_then(|s| s.get("org_name"))
        .and_then(Value::as_str)
        .map(String::from);

    let mut conv_raw = c_obj.clone();
    conv_raw.remove("chat_messages");
    Ok(Some(ConversationRow {
        account_uuid,
        conversation_uuid: conv_uuid,
        project_uuid,
        org_uuid,
        org_name,
        name: str_field(c_obj, "name"),
        summary: str_field(c_obj, "summary"),
        created_at: str_field(c_obj, "created_at"),
        updated_at: str_field(c_obj, "updated_at"),
        raw_json: Value::Object(conv_raw),
    }))
}

/// Walk a conversation's `chat_messages` array and emit its messages,
/// content blocks, and attachments. Only called for conversations the
/// renderer is actually going to re-render — an unchanged conversation
/// never reaches render, so its array is never visited.
pub fn shred(c: &ClaudeConversation) -> ShreddedConversation {
    let mut messages = Vec::new();
    let mut content_blocks = Vec::new();
    let mut attachments = Vec::new();
    let cid = c.conv.conversation_uuid.as_str();

    if let Some(msgs) = c
        .upstream_payload
        .as_object()
        .and_then(|o| o.get("chat_messages"))
        .and_then(Value::as_array)
    {
        for m in msgs {
            let Some(m_obj) = m.as_object() else { continue };
            let Some(mid) = str_field(m_obj, "uuid") else {
                // Missing uuid — skip rather than panic; build_conv_row
                // succeeded so the rest of the chat still renders.
                continue;
            };
            let mut msg_raw = m_obj.clone();
            msg_raw.remove("content");
            msg_raw.remove("attachments");
            msg_raw.remove("files");
            messages.push(MessageRow {
                conversation_uuid: cid.to_string(),
                message_uuid: mid.clone(),
                parent_message_uuid: str_field(m_obj, "parent_message_uuid"),
                sender: str_field(m_obj, "sender"),
                text: str_field(m_obj, "text"),
                created_at: str_field(m_obj, "created_at"),
                updated_at: str_field(m_obj, "updated_at"),
                raw_json: Value::Object(msg_raw),
            });

            if let Some(content) = m_obj.get("content").and_then(Value::as_array) {
                for (i, blk) in content.iter().enumerate() {
                    let blk_obj = blk.as_object();
                    content_blocks.push(ContentBlockRow {
                        message_uuid: mid.clone(),
                        block_index: i,
                        r#type: blk_obj.and_then(|o| str_field(o, "type")),
                        text: blk_obj.and_then(|o| str_field(o, "text")),
                        start_timestamp: blk_obj.and_then(|o| str_field(o, "start_timestamp")),
                        stop_timestamp: blk_obj.and_then(|o| str_field(o, "stop_timestamp")),
                        raw_json: blk.clone(),
                    });
                }
            }
            let mut atch_idx = 0usize;
            if let Some(atch) = m_obj.get("attachments").and_then(Value::as_array) {
                for a in atch {
                    attachments.push(AttachmentRow {
                        message_uuid: mid.clone(),
                        attachment_index: atch_idx,
                        kind: "attachment".into(),
                        raw_json: a.clone(),
                    });
                    atch_idx += 1;
                }
            }
            if let Some(files) = m_obj.get("files").and_then(Value::as_array) {
                for f in files {
                    attachments.push(AttachmentRow {
                        message_uuid: mid.clone(),
                        attachment_index: atch_idx,
                        kind: "file".into(),
                        raw_json: f.clone(),
                    });
                    atch_idx += 1;
                }
            }
        }
    }

    ShreddedConversation {
        conv: c.conv.clone(),
        messages,
        content_blocks,
        attachments,
    }
}

#[cfg(test)]
mod failed_tests {
    use super::*;
    use datalib_etl_claude::ingest::db::{LoadedConversation, LoadedRaw};

    /// A conversation that will not build is named with why, not
    /// dropped with only a log line.
    #[test]
    fn a_conversation_that_will_not_build_is_named() {
        let parsed = parse_loaded(LoadedRaw {
            conversations: vec![LoadedConversation {
                id: "c1".into(),
                org_uuid: None,
                org_name: None,
                payload: serde_json::json!({"name": "Holodeck"}),
            }],
            ..LoadedRaw::default()
        });
        assert!(parsed.conversations.is_empty());
        assert_eq!(
            parsed.failed,
            vec![("c1".to_string(), "conversation missing uuid".to_string())]
        );
    }

    /// An export made from our own mirror stores no org for a
    /// conversation but keeps one in its payload. The org listing reads
    /// what is stored, so a conversation that took the payload's sat under
    /// an org node nothing emitted.
    #[test]
    fn a_conversations_org_is_the_stored_one() {
        let parsed = parse_loaded(LoadedRaw {
            conversations: vec![LoadedConversation {
                id: "c1".into(),
                org_uuid: None,
                org_name: None,
                payload: serde_json::json!({
                    "uuid": "c1",
                    "_source": {"org_uuid": "org-1701", "org_name": "Starfleet"},
                }),
            }],
            ..LoadedRaw::default()
        });
        assert_eq!(parsed.conversations.len(), 1);
        assert_eq!(parsed.conversations[0].conv.org_uuid, None);
    }
}

#[cfg(test)]
mod no_data_tests {
    use super::*;

    /// A source that has never been downloaded renders as empty, not
    /// as a failure: that is the normal state of every source in a
    /// freshly scaffolded config. See docs/dev/step_protocol.md,
    /// "Rendering a source with no data".
    #[test]
    fn parse_missing_source_returns_empty_silently() {
        let parsed = parse(Path::new("/this/does/not/exist"), "src", RawRange::cold()).unwrap();
        assert!(parsed.conversations.is_empty());
        assert!(parsed.accounts.is_empty());
        assert!(parsed.projects.is_empty());
    }
}

#[cfg(test)]
mod account_label_tests {
    use super::*;

    fn parsed(accounts: &[(&str, Option<&str>, Option<&str>)]) -> ParsedExport {
        ParsedExport {
            accounts: accounts
                .iter()
                .map(|(uuid, email, full_name)| AccountRow {
                    account_uuid: (*uuid).to_string(),
                    email: email.map(str::to_string),
                    full_name: full_name.map(str::to_string),
                    raw_json: Value::Null,
                })
                .collect(),
            ..ParsedExport::default()
        }
    }

    #[test]
    fn prefers_email_then_name() {
        let p = parsed(&[
            ("u1", Some("jlp@x.test"), Some("Picard")),
            ("u2", None, Some("Crusher")),
            ("u3", Some("  "), Some("Data")),
        ]);
        assert_eq!(p.account_label("u1").as_deref(), Some("jlp@x.test"));
        assert_eq!(p.account_label("u2").as_deref(), Some("Crusher"));
        assert_eq!(p.account_label("u3").as_deref(), Some("Data"));
    }

    /// The `users` table holds only the account that did the
    /// downloading, so a conversation belonging to somebody else has no
    /// row to resolve against. Show the UUID rather than dropping the
    /// value — a blank Account cell would hide that the rows came from
    /// two different accounts.
    #[test]
    fn falls_back_to_the_uuid_for_an_account_with_no_users_row() {
        let p = parsed(&[("u1", Some("jlp@x.test"), None)]);
        assert_eq!(p.account_label("u9").as_deref(), Some("u9"));
    }

    #[test]
    fn no_account_at_all_stays_none() {
        let p = parsed(&[("u1", Some("jlp@x.test"), None)]);
        assert_eq!(p.account_label(""), None);
        assert_eq!(p.viewer_account_label(), None, "no viewer uuid recorded");
    }

    #[test]
    fn the_viewer_is_the_first_user_of_the_store() {
        let mut p = parsed(&[("u1", Some("jlp@x.test"), None)]);
        p.viewer_account_uuid = Some("u1".into());
        assert_eq!(p.viewer_account_label().as_deref(), Some("jlp@x.test"));
    }
}
