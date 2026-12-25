//! What `export_records` holds as documents: a page per Keep note, task
//! list, notebook, product of My Activity and Google Play list, and one
//! for the Meet calls, each record on it a node.
//!
//! A field a page has no place for is drawn as a fact beside its name
//! ([`the_rest`]), so what Google adds to a record shows as soon as it is
//! exported.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl::bulk::BulkUpsertable;
use datalib_etl_doc_common::{Block, Inline, Table};
use datalib_etl_google_takeout::ingest::export_records::ExportFeed;
use datalib_etl_google_takeout::ingest::schema_raw::{ExportRecordRow, KeepAttachmentRow};
use datalib_etl_google_takeout::ingest::{my_activity, notebooklm, RawDb};
use datalib_etl_render::blocks::{self, typed};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::{Inputs, RenderUnit};
use datalib_schema::row_images::RowImage;
use datalib_sql::sql;
use datalib_time::record_stamp_from_unix_millis_at;
use serde_json::Value;
use strum::VariantArray as _;

use crate::documents::{self, dated, linked_text, Author, Document, Node};
use crate::feeds::{self, str_at, FileRow, Row};
use crate::ids;
use crate::kinds;

/// The tables these documents are read from.
pub const TABLES: &[&str] = &[ExportRecordRow::TABLE, KeepAttachmentRow::TABLE];

/// A file of a Keep note whose bytes are held.
#[derive(Debug, sqlx::FromRow)]
pub struct Held {
    pub id: String,
    pub blake3: String,
}

pub async fn load_held(db: &RawDb) -> Result<Vec<Held>> {
    sql!(
        "google_takeout_render.list_keep_files",
        "SELECT id, blake3 FROM keep_attachments WHERE blake3 IS NOT NULL ORDER BY id"
    )
    .query_as()
    .fetch_all(db.pool())
    .await
    .context("list the files on Keep notes")
}

/// The files of Keep notes that are held, and the step that keeps them.
#[derive(Clone, Copy)]
pub struct Files<'a> {
    pub step: &'a str,
    pub held: &'a [Held],
}

impl Files<'_> {
    fn blake3_of(&self, edge_id: &str) -> Option<&str> {
        // `load_held` reads them by id.
        let at = self.held.binary_search_by(|h| h.id.as_str().cmp(edge_id));
        at.ok().map(|at| self.held[at].blake3.as_str())
    }
}

/// The documents asked for, and every product that has any.
#[derive(Default)]
pub struct Built {
    pub products: BTreeSet<&'static str>,
    pub rendered: Vec<(RenderUnit, RenderedDocument)>,
}

/// The documents `wanted` names by render unit, each with what it read.
pub fn documents(
    source_id: &str,
    rows: &[FileRow],
    files: Files<'_>,
    wanted: &dyn Fn(&RenderUnit) -> bool,
) -> Built {
    let mut pages: BTreeMap<(Page, String), Vec<&FileRow>> = BTreeMap::new();
    for row in rows {
        if let Some(page) = Page::of(row) {
            pages.entry(page).or_default().push(row);
        }
    }
    let mut out = Built::default();
    for ((page, of), rows) in pages {
        let key = format!("export:{}:{of}", page.key());
        let inputs = Inputs::default();
        for r in &rows {
            inputs.read(ExportRecordRow::TABLE, &r.row.id);
        }
        let ctx = Ctx {
            source_id,
            key: &key,
            of: &of,
            files,
            inputs: &inputs,
        };
        let document = page.build(&ctx, &rows);
        out.products.insert(page.product());
        let unit = RenderUnit {
            inputs: inputs.declared(),
            key,
        };
        if wanted(&unit) {
            let document = documents::rendered(source_id, page.product(), &unit.key, document);
            out.rendered.push((unit, document));
        }
    }
    out
}

struct Ctx<'a> {
    source_id: &'a str,
    key: &'a str,
    /// What tells the page from others of its kind: a row's id, a
    /// notebook's folder, a product.
    of: &'a str,
    files: Files<'a>,
    inputs: &'a Inputs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Page {
    KeepNote,
    TaskList,
    Activity,
    Notebook,
    PlayList,
    MeetCalls,
}

impl Page {
    /// The page `row` is on, and which of that kind.
    fn of(row: &FileRow) -> Option<(Self, String)> {
        let feed = ExportFeed::VARIANTS.iter().find(|f| f.reads(&row.file))?;
        let id = || row.row.id.clone();
        Some(match feed {
            ExportFeed::Keep => (Self::KeepNote, id()),
            ExportFeed::Tasks => (Self::TaskList, id()),
            ExportFeed::MyActivity => {
                let product = my_activity::product_of(&row.file)?;
                (Self::Activity, product.to_string())
            }
            ExportFeed::Notebooklm => {
                let folder = notebooklm::notebook_of(&row.file)?;
                (Self::Notebook, folder.to_string())
            }
            ExportFeed::PlayStore => (Self::PlayList, file_stem(&row.file).to_string()),
            ExportFeed::GoogleMeet => (Self::MeetCalls, String::new()),
        })
    }

    fn key(self) -> &'static str {
        match self {
            Self::KeepNote => "keep_note",
            Self::TaskList => "task_list",
            Self::Activity => "my_activity",
            Self::Notebook => "notebook",
            Self::PlayList => "play_list",
            Self::MeetCalls => "meet_calls",
        }
    }

    fn product(self) -> &'static str {
        match self {
            Self::KeepNote => "Google Keep",
            Self::TaskList => "Google Tasks",
            Self::Activity => "My Activity",
            Self::Notebook => NOTEBOOKLM,
            Self::PlayList => "Google Play",
            Self::MeetCalls => "Google Meet",
        }
    }

    fn build(self, ctx: &Ctx<'_>, rows: &[&FileRow]) -> Document {
        match self {
            Self::KeepNote => keep_note(ctx, &rows[0].row),
            Self::TaskList => task_list(ctx, &rows[0].row),
            Self::Activity => activity(ctx, rows),
            Self::Notebook => notebook(ctx, rows),
            Self::PlayList => play_list(ctx, rows),
            Self::MeetCalls => meet_calls(ctx, rows),
        }
    }
}

const NOTEBOOKLM: &str = "NotebookLM";

fn file_stem(rel: &str) -> &str {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// A row as the node it is.
fn record(ctx: &Ctx<'_>, row: &Row, kind: datalib_schema::kinds::Kind) -> Node {
    let mut problems = Vec::new();
    let (id, created_at) = dated(ctx.source_id, ids::KIND_EXPORT_RECORD, row, &mut problems);
    Node {
        created_at,
        problems,
        ..Node::new(id, kind)
    }
}

/// A page the export has no record of, for the records of `rows`, newest
/// first as Google lists them.
fn page_of(
    ctx: &Ctx<'_>,
    name: String,
    kind: datalib_schema::kinds::Kind,
    says: &str,
    mut parts: Vec<Node>,
) -> Document {
    parts.sort_by(|a, b| {
        let at = |n: &Node| {
            n.created_at
                .as_deref()
                .and_then(datalib_time::record_stamp_ms)
        };
        at(b).cmp(&at(a))
    });
    for (nth, part) in parts.iter_mut().enumerate() {
        part.position = Some(nth);
    }
    let dates = || parts.iter().filter_map(|p| p.created_at.clone());
    let itself = Node {
        name: Some(name),
        created_at: dates().next_back(),
        modified_at: dates().next(),
        says: vec![para(says)],
        ..Node::new(ids::feed(ctx.source_id, ctx.key), kind)
    };
    Document { itself, parts }
}

// ── Keep ────────────────────────────────────────────────────────────

fn keep_note(ctx: &Ctx<'_>, row: &Row) -> Document {
    let note = &row.payload;
    let mut says: Vec<Block> = Vec::new();
    let state: Vec<&str> = [
        ("isPinned", "Pinned"),
        ("isArchived", "Archived"),
        ("isTrashed", "In the trash"),
    ]
    .into_iter()
    .filter(|(key, _)| note[*key].as_bool() == Some(true))
    .map(|(_, said)| said)
    .collect();
    if !state.is_empty() {
        says.push(para(state.join(" · ")));
    }
    says.extend(words(str_at(note, "/textContent")));
    says.extend(checklist(&note["listContent"]));

    let mut node = record(ctx, row, kinds::GOOGLE_KEEP_NOTE);
    for file in note["attachments"].as_array().into_iter().flatten() {
        says.extend(keep_file(ctx, row, file, &mut node));
    }
    let mut facts = Vec::new();
    let labels: Vec<&str> = list(note, "labels")
        .filter_map(|l| str_at(l, "/name"))
        .collect();
    if !labels.is_empty() {
        facts.push((
            "Labels".to_string(),
            vec![Inline::plain(&labels.join(", "))],
        ));
    }
    if let Some(color) = str_at(note, "/color").filter(|c| *c != "DEFAULT") {
        facts.push(("Color".to_string(), vec![Inline::plain(color)]));
    }
    facts.extend(the_rest(note, KEEP_DRAWN));
    says.extend(table(facts));

    let edited = note["userEditedTimestampUsec"].as_i64();
    node.modified_at = record_stamp_from_unix_millis_at(
        edited.map(|usec| usec.div_euclid(1000)),
        None,
        ids::STAMP_PRECISION,
    );
    node.name = Some(note_name(note));
    node.says = says;
    Document {
        itself: node,
        parts: Vec::new(),
    }
}

/// What [`keep_note`] draws; `…Html` is the same text again.
const KEEP_DRAWN: &[&str] = &[
    "title",
    "textContent",
    "textContentHtml",
    "listContent",
    "attachments",
    "labels",
    "color",
    "isPinned",
    "isArchived",
    "isTrashed",
    "createdTimestampUsec",
    "userEditedTimestampUsec",
];

/// Its title, else how it starts.
fn note_name(note: &Value) -> String {
    let first_item = || list(note, "listContent").find_map(|i| str_at(i, "/text"));
    let named = str_at(note, "/title")
        .or_else(|| str_at(note, "/textContent"))
        .or_else(first_item);
    named.map_or("Untitled note".to_string(), start_of)
}

/// Its first line, as short as a name is.
fn start_of(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default();
    let mut name: String = line.chars().take(NAME_CHARS).collect();
    if name.len() < line.len() {
        name.push('…');
    }
    name
}

const NAME_CHARS: usize = 80;

fn checklist(items: &Value) -> Option<Block> {
    let items: Vec<Vec<Block>> = items
        .as_array()?
        .iter()
        .map(|item| {
            let done = item["isChecked"].as_bool().unwrap_or(false);
            let said = str_at(item, "/text").unwrap_or_default();
            vec![Block::Para(vec![
                Inline::Check(done),
                Inline::plain(&format!(" {said}")),
            ])]
        })
        .collect();
    (!items.is_empty()).then_some(Block::List {
        ordered: false,
        items,
    })
}

/// A picture on the note, or a link to a recording.
fn keep_file(ctx: &Ctx<'_>, row: &Row, file: &Value, node: &mut Node) -> Option<Block> {
    let name = str_at(file, "/filePath")?;
    let edge_id = KeepAttachmentRow::pk_recipe(&row.id, name);
    ctx.inputs.read(KeepAttachmentRow::TABLE, &edge_id);
    let blake3 = ctx.files.blake3_of(&edge_id);
    let src = blake3
        .map(|_| datalib_blob_store::ref_address(ctx.files.step, KeepAttachmentRow::TABLE, name));
    let is_image = str_at(file, "/mimetype").is_some_and(|m| m.starts_with("image/"));
    let drawn = match (is_image, src) {
        (false, Some(src)) => linked_text(name, &src),
        (false, None) => Inline::plain(&format!("{name} (not in the export)")),
        (true, src) => {
            node.images.extend(blake3.map(|blake3| RowImage {
                row_uuid: node.id.uuid.clone(),
                blake3: blake3.to_string(),
                blob_step: ctx.files.step.to_string(),
                part_of: None,
            }));
            let alt = name.to_string();
            Inline::Image { alt, src }
        }
    };
    Some(Block::Para(vec![drawn]))
}

// ── Tasks ───────────────────────────────────────────────────────────

fn task_list(ctx: &Ctx<'_>, row: &Row) -> Document {
    let tasks: Vec<Node> = list(&row.payload, "items")
        .enumerate()
        .map(|(nth, task)| self::task(ctx, row, nth, task))
        .collect();
    let node = record(ctx, row, kinds::GOOGLE_TASK_LIST);
    let done = list(&row.payload, "items").filter(|t| is_done(t)).count();
    let itself = Node {
        name: Some(
            str_at(&row.payload, "/title")
                .unwrap_or("Tasks")
                .to_string(),
        ),
        modified_at: stamp(str_at(&row.payload, "/updated")),
        says: vec![para(format!(
            "{done} of {} done",
            counted(tasks.len(), "task")
        ))],
        ..node
    };
    Document {
        itself,
        parts: tasks,
    }
}

fn is_done(task: &Value) -> bool {
    str_at(task, "/status") == Some("completed")
}

/// What [`task`] draws, or says nothing to a reader.
const TASK_DRAWN: &[&str] = &[
    "kind",
    "id",
    "title",
    "notes",
    "status",
    "updated",
    "selfLink",
    "task_type",
];

fn task(ctx: &Ctx<'_>, row: &Row, nth: usize, task: &Value) -> Node {
    let position = nth.to_string();
    let part = str_at(task, "/id").unwrap_or(&position);
    let title = str_at(task, "/title").unwrap_or("Untitled task");
    let mut says = vec![Block::Para(vec![
        Inline::Check(is_done(task)),
        Inline::plain(if is_done(task) { " Done" } else { " To do" }),
    ])];
    says.extend(words(str_at(task, "/notes")));
    says.extend(table(the_rest(task, TASK_DRAWN)));
    Node {
        name: Some(title.to_string()),
        modified_at: stamp(str_at(task, "/updated")),
        position: Some(nth),
        says,
        ..Node::new(
            ids::export_record_part(ctx.source_id, &row.id, part),
            kinds::GOOGLE_TASK,
        )
    }
}

// ── My Activity ─────────────────────────────────────────────────────

fn activity(ctx: &Ctx<'_>, rows: &[&FileRow]) -> Document {
    let entries = rows.iter().map(|r| activity_entry(ctx, &r.row)).collect();
    page_of(
        ctx,
        format!("{} activity", ctx.of),
        kinds::GOOGLE_ACTIVITY,
        "What Google logged this account doing, newest first.",
        entries,
    )
}

/// The captions that say nothing of the entry: its product, which is the
/// page's, and why Google keeps it.
const SAME_ON_EVERY_ENTRY: &[&str] = &["Products", "Why is this here?"];

fn activity_entry(ctx: &Ctx<'_>, row: &Row) -> Node {
    let mut node = record(ctx, row, kinds::GOOGLE_ACTIVITY_ENTRY);
    let mut lines: Vec<Vec<Inline>> = list(&row.payload, "lines").map(runs).collect();
    if let Some(at) = &node.created_at {
        let when = [Inline::plain(" · "), Inline::Time(at.clone())];
        match lines.first_mut() {
            Some(first) => first.extend(when),
            None => lines.push(when.into()),
        }
    }
    node.url = first_link(&row.payload).map(str::to_string);
    node.says = lines.into_iter().map(Block::Para).collect();
    let captions = list(&row.payload, "caption").filter_map(|c| {
        let label = str_at(c, "/label").filter(|l| !SAME_ON_EVERY_ENTRY.contains(l))?;
        let mut said: Vec<Inline> = Vec::new();
        for line in list(c, "lines") {
            if !said.is_empty() {
                said.push(Inline::plain("\n"));
            }
            said.extend(runs(line));
        }
        Some((label.to_string(), said))
    });
    node.says.extend(table(captions.collect()));
    node
}

/// The first link in an activity entry's lines.
pub fn first_link(payload: &Value) -> Option<&str> {
    list(payload, "lines")
        .flat_map(|line| line.as_array().into_iter().flatten())
        .find_map(|run| str_at(run, "/href"))
}

/// A line the ingest kept as runs of text and links.
fn runs(line: &Value) -> Vec<Inline> {
    line.as_array()
        .into_iter()
        .flatten()
        .filter_map(|run| {
            let text = run["text"].as_str()?;
            Some(match str_at(run, "/href") {
                Some(href) => linked_text(text, href),
                None => Inline::plain(text),
            })
        })
        .collect()
}

// ── NotebookLM ──────────────────────────────────────────────────────

fn notebook(ctx: &Ctx<'_>, rows: &[&FileRow]) -> Document {
    let of = |file: notebooklm::File| {
        rows.iter()
            .filter(move |r| notebooklm::File::of(&r.file) == Some(file))
            .map(|r| &r.row)
    };
    let about = of(notebooklm::File::Notebook).next();
    let mut parts: Vec<Node> = Vec::new();
    let mut sources: Vec<Node> = of(notebooklm::File::Source)
        .map(|row| notebook_source(ctx, row))
        .collect();
    sources.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    parts.extend(sources);
    parts.extend(of(notebooklm::File::SourceSearch).map(|row| source_search(ctx, row)));
    for row in of(notebooklm::File::Chat) {
        parts.extend(
            list(&row.payload, "turns")
                .enumerate()
                .map(|(nth, turn)| chat_turn(ctx, row, nth, turn)),
        );
    }
    for (nth, part) in parts.iter_mut().enumerate() {
        part.position = Some(nth);
    }

    let node = match about {
        Some(row) => record(ctx, row, kinds::NOTEBOOKLM_NOTEBOOK),
        None => Node::new(
            ids::feed(ctx.source_id, ctx.key),
            kinds::NOTEBOOKLM_NOTEBOOK,
        ),
    };
    let about = about.map_or(&Value::Null, |row| &row.payload);
    let name = [
        str_at(about, "/emoji"),
        str_at(about, "/title").or(Some(ctx.of)),
    ];
    let itself = Node {
        name: Some(name.into_iter().flatten().collect::<Vec<_>>().join(" ")),
        url: str_at(about, "/id").map(|id| format!("https://notebooklm.google.com/notebook/{id}")),
        says: table(described(about, &["title", "emoji", "id"]))
            .into_iter()
            .collect(),
        ..node
    };
    Document { itself, parts }
}

/// [`the_rest`] of a record that keeps most of its fields in `metadata`.
fn described(record: &Value, drawn: &[&str]) -> Vec<Fact> {
    let mut facts = the_rest(&record["metadata"], &[]);
    facts.extend(the_rest(record, &[drawn, &["metadata"]].concat()));
    facts
}

fn notebook_source(ctx: &Ctx<'_>, row: &Row) -> Node {
    let title = str_at(&row.payload, "/title").unwrap_or("Untitled source");
    let mut says = vec![para("A source of this notebook.")];
    says.extend(table(described(&row.payload, &["title"])));
    Node {
        name: Some(title.to_string()),
        says,
        ..record(ctx, row, kinds::NOTEBOOKLM_SOURCE)
    }
}

/// A search of the web for sources: what was asked, and each page found.
fn source_search(ctx: &Ctx<'_>, row: &Row) -> Node {
    let job = &row.payload["discoverSourcesJob"];
    let results = &job["discoverSourcesResults"];
    let mut says = words(str_at(results, "/overview"));
    let found: Vec<Vec<Block>> = list(results, "discoveredSources")
        .map(|page| {
            let url = str_at(page, "/sourceUrl").unwrap_or_default();
            let title = str_at(page, "/title").unwrap_or(url);
            let mut line = vec![match url {
                "" => Inline::plain(title),
                url => linked_text(title, url),
            }];
            if page["isImported"].as_bool() == Some(true) {
                line.push(Inline::plain(" (added to the notebook)"));
            }
            if let Some(why) = str_at(page, "/explanation") {
                line.push(Inline::plain(&format!(": {why}")));
            }
            vec![Block::Para(line)]
        })
        .collect();
    if !found.is_empty() {
        says.push(Block::List {
            ordered: false,
            items: found,
        });
    }
    let mut facts = the_rest(&row.payload, &["discoverSourcesJob", "createdAt"]);
    facts.extend(the_rest(
        job,
        &["projectId", "query", "discoverSourcesResults"],
    ));
    facts.extend(the_rest(results, &["overview", "discoveredSources"]));
    says.extend(table(facts));
    let query = str_at(job, "/query").unwrap_or("sources");
    let name = start_of(query);
    if name != query {
        says.splice(0..0, words(Some(query)));
    }
    Node {
        name: Some(format!("Searched the web for: {name}")),
        says,
        ..record(ctx, row, kinds::NOTEBOOKLM_SOURCE_SEARCH)
    }
}

fn chat_turn(ctx: &Ctx<'_>, row: &Row, nth: usize, turn: &Value) -> Node {
    let id = ids::export_record_part(ctx.source_id, &row.id, &nth.to_string());
    let (kind, by, who) = match str_at(turn, "/speaker") {
        Some("USER") => (kinds::NOTEBOOKLM_QUESTION, Author::Me, "You asked"),
        _ => (
            kinds::NOTEBOOKLM_ANSWER,
            Author::Model(NOTEBOOKLM),
            "NotebookLM answered",
        ),
    };
    let mut problems = Vec::new();
    let mut says = vec![Block::Heading {
        level: 3,
        content: vec![Inline::plain(who)],
        id: None,
    }];
    let said = feeds::html(str_at(turn, "/html").unwrap_or_default(), &mut problems);
    says.extend(said.into_iter().map(Block::Page));
    Node {
        by,
        says,
        problems,
        ..Node::new(id, kind)
    }
}

// ── Google Play ─────────────────────────────────────────────────────

fn play_list(ctx: &Ctx<'_>, rows: &[&FileRow]) -> Document {
    let (name, says) = match ctx.of {
        "Installs" => ("Apps installed", "Every app installed from Google Play."),
        "Library" => (
            "Google Play library",
            "What this account owns on Google Play.",
        ),
        "Purchase History" => ("Google Play purchases", "What was bought on Google Play."),
        other => (other, "From Google Play."),
    };
    let items = rows.iter().map(|r| play_item(ctx, &r.row)).collect();
    page_of(ctx, name.to_string(), kinds::GOOGLE_PLAY_LIST, says, items)
}

fn play_item(ctx: &Ctx<'_>, row: &Row) -> Node {
    // An entry is one object under the name of its list.
    let entry = row.payload.as_object().and_then(|o| o.values().next());
    let entry = entry.unwrap_or(&Value::Null);
    let mut facts = the_rest(&entry["doc"], &["title"]);
    facts.extend(the_rest(entry, &["doc"]));
    Node {
        name: str_at(entry, "/doc/title").map(str::to_string),
        says: table(facts).into_iter().collect(),
        ..record(ctx, row, kinds::GOOGLE_PLAY_ITEM)
    }
}

// ── Google Meet ─────────────────────────────────────────────────────

fn meet_calls(ctx: &Ctx<'_>, rows: &[&FileRow]) -> Document {
    let calls = rows.iter().map(|r| meet_call(ctx, &r.row)).collect();
    page_of(
        ctx,
        "Google Meet calls".to_string(),
        kinds::GOOGLE_MEET_HISTORY,
        "The calls this account was on, newest first.",
        calls,
    )
}

/// What [`meet_call`] draws, or names nothing a reader can look up.
const CALL_DRAWN: &[&str] = &[
    "Meeting Code",
    "Owner Gaia Id",
    "Item Id",
    "Conference Id",
    "Thread Id",
    "Inbox Id",
];

fn meet_call(ctx: &Ctx<'_>, row: &Row) -> Node {
    let call = &row.payload;
    let code = str_at(call, "/Meeting Code");
    Node {
        name: Some(code.map_or("Call".to_string(), |code| format!("Meeting {code}"))),
        says: table(the_rest(call, CALL_DRAWN)).into_iter().collect(),
        ..record(ctx, row, kinds::GOOGLE_MEET_CALL)
    }
}

// ── Facts ───────────────────────────────────────────────────────────

type Fact = (String, Vec<Inline>);

/// Every field of `record` but those `drawn` elsewhere, each beside its
/// name in words; one nested in another under both names. An empty one
/// says nothing.
fn the_rest(record: &Value, drawn: &[&str]) -> Vec<Fact> {
    let mut out = Vec::new();
    for (key, value) in record.as_object().into_iter().flatten() {
        if !drawn.contains(&key.as_str()) {
            facts_of(&in_words(key), value, &mut out);
        }
    }
    out
}

fn facts_of(name: &str, value: &Value, out: &mut Vec<Fact>) {
    match value {
        Value::Null => {}
        Value::Object(fields) => {
            for (key, value) in fields {
                let inner = in_words(key).to_lowercase();
                facts_of(&format!("{name}: {inner}"), value, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                facts_of(name, item, out);
            }
        }
        Value::Bool(b) => out.push((
            name.to_string(),
            vec![Inline::plain(if *b { "yes" } else { "no" })],
        )),
        Value::Number(n) => out.push((name.to_string(), vec![Inline::plain(&n.to_string())])),
        Value::String(s) if s.trim().is_empty() => {}
        Value::String(s) => {
            let said = if let Some(at) = stamp(Some(s)) {
                Inline::Time(at)
            } else if s.starts_with("https://") || s.starts_with("http://") {
                linked_text(s, s)
            } else {
                Inline::plain(s)
            };
            out.push((name.to_string(), vec![said]));
        }
    }
}

/// `firstInstallationTime`, `task_type` and `Start Time` as words.
fn in_words(key: &str) -> String {
    let mut out = String::new();
    let mut before = ' ';
    for c in key.chars() {
        match c {
            '_' => out.push(' '),
            c if c.is_uppercase() && before.is_lowercase() => {
                out.push(' ');
                out.extend(c.to_lowercase());
            }
            c if out.is_empty() => out.extend(c.to_uppercase()),
            c => out.push(c),
        }
        before = c;
    }
    out
}

fn table(facts: Vec<Fact>) -> Option<Block> {
    let cell = |said: Vec<Inline>| vec![Block::Para(said)];
    let rows: Vec<_> = facts
        .into_iter()
        .map(|(name, said)| vec![cell(vec![Inline::plain(&name)]), cell(said)])
        .collect();
    (!rows.is_empty()).then_some(Block::Table(Table { header: None, rows }))
}

fn stamp(written: Option<&str>) -> Option<String> {
    let ms = datalib_time::parse_strict(written?).ok()?.to_unix_millis();
    record_stamp_from_unix_millis_at(Some(ms), None, ids::STAMP_PRECISION)
}

fn para(s: impl AsRef<str>) -> Block {
    Block::Para(vec![Inline::plain(s.as_ref())])
}

/// Text as a person typed it, or nothing.
fn words(value: Option<&str>) -> Vec<Block> {
    let said: Vec<blocks::Block> = value.map(typed).unwrap_or_default();
    said.into_iter().map(Block::Page).collect()
}

fn counted(n: usize, what: &str) -> String {
    let s = if n == 1 { "" } else { "s" };
    format!("{n} {what}{s}")
}

pub fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const STEP: &str = "gt/ingest";

    fn row(file: &str, id: &str, when: Option<&str>, payload: Value) -> FileRow {
        FileRow {
            file: file.to_string(),
            row: Row {
                id: id.to_string(),
                payload,
                when: when.map(str::to_string),
            },
        }
    }

    fn built(rows: &[FileRow], held: &[Held]) -> Vec<(RenderUnit, RenderedDocument)> {
        documents("gt", rows, Files { step: STEP, held }, &|_| true).rendered
    }

    fn kinds_of(d: &RenderedDocument) -> Vec<&str> {
        d.rows.iter().map(|r| r.kind.as_str()).collect()
    }

    fn said(d: &RenderedDocument) -> String {
        d.markdown()
    }

    #[test]
    fn a_field_with_no_place_on_the_page_is_a_fact_under_its_name_in_words() {
        let facts = the_rest(
            &json!({
                "title": "drawn elsewhere",
                "firstInstallationTime": "2026-05-02T08:00:01.100001Z",
                "deviceAttribute": {"carrier": "", "deviceDisplayName": "PADD"},
                "task_type": "PERSONAL_TASK",
                "starred": true,
                "gone": null,
            }),
            &["title"],
        );
        let names: Vec<&str> = facts.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "Device attribute: device display name",
                "First installation time",
                "Starred",
                "Task type",
            ],
            "an empty field says nothing"
        );
    }

    #[test]
    fn a_keep_note_is_named_by_its_title_or_how_it_starts() {
        let name = |note: Value| note_name(&note);
        assert_eq!(name(json!({"title": "Crew", "textContent": "x"})), "Crew");
        assert_eq!(
            name(json!({"title": "", "textContent": "Tea\nEarl Grey"})),
            "Tea"
        );
        assert_eq!(name(json!({"listContent": [{"text": "Phaser"}]})), "Phaser");
        assert_eq!(name(json!({})), "Untitled note");
        let long = "Make it so. ".repeat(20);
        assert_eq!(name(json!({"textContent": long})).chars().count(), 81);
    }

    #[test]
    fn a_keep_picture_is_drawn_and_filed_only_where_its_bytes_are_held() {
        let note = json!({"attachments": [{"filePath": "a.jpg", "mimetype": "image/jpeg"}]});
        let rows = [row("Keep/x.json", "n1", None, note)];
        let edge = KeepAttachmentRow::pk_recipe("n1", "a.jpg");
        let held = [Held {
            id: edge.clone(),
            blake3: "b3".to_string(),
        }];
        let with = built(&rows, &held);
        assert!(said(&with[0].1).contains("/keep_attachments/a.jpg"));
        assert_eq!(with[0].1.images.len(), 1);
        let without = built(&rows, &[]);
        assert!(without[0].1.images.is_empty());
        let reads = |unit: &RenderUnit| unit.inputs.iter().any(|i| i.id == edge);
        assert!(
            reads(&with[0].0) && reads(&without[0].0),
            "so it is drawn once it lands"
        );
    }

    #[test]
    fn a_products_activity_is_one_page_newest_first() {
        let entry = |text: &str| {
            json!({"product": "Search", "lines": [[{"text": text}]], "whenStr": "",
                   "caption": [{"label": "Details", "lines": [[{"text": "From an ad"}]]},
                               {"label": "Products", "lines": [[{"text": "Search"}]]}]})
        };
        let file = "My Activity/Search/MyActivity.html";
        let rows = [
            row(file, "1", Some("2026-06-05T21:00:00-07:00"), entry("risa")),
            row(
                file,
                "2",
                Some("2026-06-06T09:15:00-07:00"),
                entry("mutara"),
            ),
            row(
                "My Activity/Drive/MyActivity.html",
                "3",
                None,
                entry("roster"),
            ),
        ];
        let pages = built(&rows, &[]);
        assert_eq!(pages.len(), 2);
        let search = said(&pages[1].1);
        assert!(search.find("mutara") < search.find("risa"), "{search}");
        assert!(search.contains("From an ad") && !search.contains("Products"));
    }

    #[test]
    fn a_notebook_holds_its_sources_searches_and_chat() {
        let of = "NotebookLM/Warp theory/";
        let at = Some("2026-04-10T08:00:01.100001Z");
        let rows = [
            row(
                &format!("{of}Warp theory metadata.json"),
                "n",
                at,
                json!({"title": "Warp theory", "metadata": {"isShared": false}}),
            ),
            row(
                &format!("{of}Sources/a.pdf metadata.json"),
                "s",
                at,
                json!({"title": "a.pdf", "metadata": {}}),
            ),
            row(
                &format!("{of}Chat History/Chat Session - 1.html"),
                "c",
                None,
                json!({"turns": [{"speaker": "USER", "html": "<p>Why?</p>"},
                                 {"speaker": "MODEL", "html": "<p>Because.</p>"}]}),
            ),
        ];
        let pages = built(&rows, &[]);
        assert_eq!(pages.len(), 1);
        assert_eq!(
            kinds_of(&pages[0].1),
            [
                "NotebookLM Notebook",
                "NotebookLM Source",
                "NotebookLM Question",
                "NotebookLM Answer",
            ]
        );
    }

    #[test]
    fn a_page_nobody_asked_for_still_keeps_its_product() {
        let rows = [row(
            "Tasks/Tasks.json",
            "l",
            None,
            json!({"title": "Duties", "items": []}),
        )];
        let files = Files {
            step: STEP,
            held: &[],
        };
        let none = documents("gt", &rows, files, &|_| false);
        assert!(none.rendered.is_empty());
        assert_eq!(
            none.products.into_iter().collect::<Vec<_>>(),
            ["Google Tasks"]
        );
    }
}
