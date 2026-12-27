//! What `export_records` holds. A Keep note and a task list are each a page
//! of their own; a product of My Activity, a Google Play list, a notebook
//! and the Meet calls are each a page of the records on it.
//!
//! A field a page has no place for is drawn as a fact beside its name
//! ([`the_rest`]), so what Google adds to a record shows as soon as it is
//! exported.

use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::bulk::BulkUpsertable as _;
use datalib_etl_doc_common::record_page::{linked, Node};
use datalib_etl_doc_common::{Block, Inline, Table};
use datalib_etl_google_takeout::ingest::export_records::ExportFeed;
use datalib_etl_google_takeout::ingest::schema_raw::KeepAttachmentRow;
use datalib_etl_google_takeout::ingest::{my_activity, notebooklm};
use datalib_etl_organize::Known;
use datalib_etl_render::order_key::OrderKey;
use datalib_id::Identity;
use datalib_schema::kinds::Kind;
use datalib_schema::row_images::RowImage;
use serde_json::Value;
use strum::VariantArray as _;

use crate::raw::{Record, KEEP_FILES};
use crate::render::{
    dated_node, html, list, own_node, para, rfc_3339_ms, stamp, stamp_ms, str_at, typed, ACTIVITY,
    MEET_CALLS, NOTEBOOK, NOTEBOOKLM, PLAY_LIST,
};
use crate::{ids, kinds};

/// What one record comes to.
pub enum Export {
    /// A page and the things on it.
    Whole {
        product: &'static str,
        itself: Box<Node>,
        parts: Vec<Node>,
    },
    /// Things on the page `on`, where each comes on it.
    Parts {
        on: String,
        parts: Vec<(OrderKey, Node)>,
    },
}

/// None for a record of a file this does not know.
pub fn export(source: &str, record: &Record, files_in: &str, known: &Known) -> Option<Export> {
    let file = record.file();
    let feed = ExportFeed::VARIANTS.iter().find(|f| f.reads(file))?;
    let newest_first = |on: String, node: Node| Export::Parts {
        on,
        parts: vec![(newest_first(record), node)],
    };
    Some(match feed {
        ExportFeed::Keep => Export::Whole {
            product: "Google Keep",
            itself: Box::new(keep_note(source, record, files_in, known)),
            parts: Vec::new(),
        },
        ExportFeed::Tasks => {
            let (itself, parts) = task_list(source, record);
            Export::Whole {
                product: "Google Tasks",
                itself: Box::new(itself),
                parts,
            }
        }
        ExportFeed::MyActivity => {
            let product = my_activity::product_of(file)?;
            let on = format!("{ACTIVITY}{product}");
            newest_first(on, activity_entry(source, record))
        }
        ExportFeed::Notebooklm => Export::Parts {
            on: format!("{NOTEBOOK}{}", notebooklm::notebook_of(file)?),
            parts: on_notebook(source, record),
        },
        ExportFeed::PlayStore => {
            let on = format!("{PLAY_LIST}{}", file_stem(file));
            newest_first(on, play_item(source, record))
        }
        ExportFeed::GoogleMeet => newest_first(MEET_CALLS.to_string(), meet_call(source, record)),
    })
}

fn file_stem(rel: &str) -> &str {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// As Google lists them; one with no date is last.
fn newest_first(record: &Record) -> OrderKey {
    let at = stamp_ms(record.when(), &mut Vec::new());
    let at = at.map_or(i64::MAX, |ms| -ms);
    OrderKey::default().number(at).text(record.id())
}

fn record_node(source_id: &str, record: &Record, kind: Kind) -> Node {
    dated_node(source_id, ids::KIND_EXPORT_RECORD, record, kind)
}

/// The page of the records `of` names: a product, a list of Google Play's,
/// or nothing for the Meet calls.
pub fn records_page(id: Identity, on: &str, of: &str) -> Node {
    let (kind, name, says) = match (on, of) {
        (ACTIVITY, product) => (
            kinds::GOOGLE_ACTIVITY,
            format!("{product} activity"),
            "What Google logged this account doing, newest first.",
        ),
        (MEET_CALLS, _) => (
            kinds::GOOGLE_MEET_HISTORY,
            "Google Meet calls".to_string(),
            "The calls this account was on, newest first.",
        ),
        (_, list) => {
            let (name, says) = match list {
                "Installs" => ("Apps installed", "Every app installed from Google Play."),
                "Library" => (
                    "Google Play library",
                    "What this account owns on Google Play.",
                ),
                "Purchase History" => ("Google Play purchases", "What was bought on Google Play."),
                other => (other, "From Google Play."),
            };
            (kinds::GOOGLE_PLAY_LIST, name.to_string(), says)
        }
    };
    Node {
        name: Some(name),
        says: vec![para(says)],
        ..own_node(id, kind)
    }
}

// ── Keep ────────────────────────────────────────────────────────────

/// A note with the files on it that are held, which are in `files_in`.
fn keep_note(source_id: &str, record: &Record, files_in: &str, known: &Known) -> Node {
    let note = &record.payload;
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
    says.extend(typed(str_at(note, "/textContent")));
    says.extend(checklist(&note["listContent"]));

    let mut node = record_node(source_id, record, kinds::GOOGLE_KEEP_NOTE);
    for file in list(note, "attachments") {
        says.extend(keep_file(record, file, files_in, known, &mut node));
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
    node.modified_at = stamp(edited.map(|usec| usec.div_euclid(1000)));
    node.name = Some(note_name(note));
    node.says = says;
    node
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
fn keep_file(
    record: &Record,
    file: &Value,
    files_in: &str,
    known: &Known,
    node: &mut Node,
) -> Option<Block> {
    let name = str_at(file, "/filePath")?;
    let held = known.get(
        &KEEP_FILES,
        &KeepAttachmentRow::pk_recipe(record.id(), name),
    );
    let blake3 = held.and_then(|held| held.get("blake3"));
    let src =
        blake3.map(|_| datalib_blob_store::ref_address(files_in, KeepAttachmentRow::TABLE, name));
    let is_image = str_at(file, "/mimetype").is_some_and(|m| m.starts_with("image/"));
    let drawn = match (is_image, src) {
        (false, Some(src)) => linked(name, &src),
        (false, None) => Inline::plain(&format!("{name} (not in the export)")),
        (true, src) => {
            node.images.extend(blake3.map(|blake3| RowImage {
                row_uuid: node.id.uuid.clone(),
                blake3: blake3.to_string(),
                blob_step: files_in.to_string(),
                part_of: None,
            }));
            let alt = name.to_string();
            Inline::Image { alt, src }
        }
    };
    Some(Block::Para(vec![drawn]))
}

// ── Tasks ───────────────────────────────────────────────────────────

/// A list, and its tasks in its order.
fn task_list(source_id: &str, record: &Record) -> (Node, Vec<Node>) {
    let listed = || list(&record.payload, "items");
    let tasks: Vec<Node> = listed()
        .enumerate()
        .map(|(nth, task)| self::task(source_id, record, nth, task))
        .collect();
    let done = listed().filter(|t| is_done(t)).count();
    let title = str_at(&record.payload, "/title").unwrap_or("Tasks");
    let s = if tasks.len() == 1 { "" } else { "s" };
    let itself = Node {
        name: Some(title.to_string()),
        modified_at: written_stamp(str_at(&record.payload, "/updated")),
        says: vec![para(format!("{done} of {} task{s} done", tasks.len()))],
        ..record_node(source_id, record, kinds::GOOGLE_TASK_LIST)
    };
    (itself, tasks)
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

fn task(source_id: &str, record: &Record, nth: usize, task: &Value) -> Node {
    let position = nth.to_string();
    let part = str_at(task, "/id").unwrap_or(&position);
    let title = str_at(task, "/title").unwrap_or("Untitled task");
    let mut says = vec![Block::Para(vec![
        Inline::Check(is_done(task)),
        Inline::plain(if is_done(task) { " Done" } else { " To do" }),
    ])];
    says.extend(typed(str_at(task, "/notes")));
    says.extend(table(the_rest(task, TASK_DRAWN)));
    Node {
        name: Some(title.to_string()),
        modified_at: written_stamp(str_at(task, "/updated")),
        says,
        ..own_node(
            ids::export_record_part(source_id, record.id(), part),
            kinds::GOOGLE_TASK,
        )
    }
}

// ── My Activity ─────────────────────────────────────────────────────

/// The captions that say nothing of the entry: its product, which is the
/// page's, and why Google keeps it.
const SAME_ON_EVERY_ENTRY: &[&str] = &["Products", "Why is this here?"];

fn activity_entry(source_id: &str, record: &Record) -> Node {
    let mut node = record_node(source_id, record, kinds::GOOGLE_ACTIVITY_ENTRY);
    let mut lines: Vec<Vec<Inline>> = list(&record.payload, "lines").map(runs).collect();
    if let Some(at) = &node.created_at {
        let when = [Inline::plain(" · "), Inline::Time(at.clone())];
        match lines.first_mut() {
            Some(first) => first.extend(when),
            None => lines.push(when.into()),
        }
    }
    node.url = first_link(&record.payload).map(str::to_string);
    node.says = lines.into_iter().map(Block::Para).collect();
    let captions = list(&record.payload, "caption").filter_map(|c| {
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
                Some(href) => linked(text, href),
                None => Inline::plain(text),
            })
        })
        .collect()
}

// ── NotebookLM ──────────────────────────────────────────────────────

/// The folder of the notebook `record` is the record of.
pub fn notebook_described(record: &Record) -> Option<&str> {
    let file = record.file();
    let is_its = notebooklm::File::of(file) == Some(notebooklm::File::Notebook);
    is_its.then(|| notebooklm::notebook_of(file))?
}

/// The node of the notebook `record` describes.
pub fn notebook_id(source_id: &str, record: &Record) -> Identity {
    record_node(source_id, record, kinds::NOTEBOOKLM_NOTEBOOK).id
}

/// What a file of a notebook puts on its page: its sources by when they were
/// added, then its searches for more, then its chats.
fn on_notebook(source_id: &str, record: &Record) -> Vec<(OrderKey, Node)> {
    let at = |group: i64| OrderKey::default().number(group);
    match notebooklm::File::of(record.file()) {
        None | Some(notebooklm::File::Notebook) => Vec::new(),
        Some(notebooklm::File::Source) => {
            let added = record.when().and_then(rfc_3339_ms).unwrap_or(i64::MIN);
            let order = at(0).number(added).text(record.id());
            vec![(order, notebook_source(source_id, record))]
        }
        Some(notebooklm::File::SourceSearch) => {
            let order = at(1).text(record.id());
            vec![(order, source_search(source_id, record))]
        }
        Some(notebooklm::File::Chat) => {
            let turns = list(&record.payload, "turns").enumerate();
            let turn = |(nth, turn)| {
                let order = at(2).text(record.id()).number(nth as i64);
                (order, chat_turn(source_id, record, nth, turn))
            };
            turns.map(turn).collect()
        }
    }
}

/// The notebook in `folder`, `about` being its own record, where the export
/// has one.
pub fn notebook(id: Identity, folder: &str, about: Option<&Record>) -> Node {
    let node = own_node(id, kinds::NOTEBOOKLM_NOTEBOOK);
    let Some(record) = about else {
        return Node {
            name: Some(folder.to_string()),
            ..node
        };
    };
    let about = &record.payload;
    let title = str_at(about, "/title").unwrap_or(folder);
    let name = str_at(about, "/emoji").into_iter().chain([title]);
    let mut problems = Vec::new();
    Node {
        name: Some(name.collect::<Vec<_>>().join(" ")),
        url: str_at(about, "/id").map(|id| format!("https://notebooklm.google.com/notebook/{id}")),
        says: table(described(about, &["title", "emoji", "id"]))
            .into_iter()
            .collect(),
        created_at: stamp(stamp_ms(record.when(), &mut problems)),
        problems,
        ..node
    }
}

/// [`the_rest`] of a record that keeps most of its fields in `metadata`.
fn described(record: &Value, drawn: &[&str]) -> Vec<Fact> {
    let mut facts = the_rest(&record["metadata"], &[]);
    facts.extend(the_rest(record, &[drawn, &["metadata"]].concat()));
    facts
}

fn notebook_source(source_id: &str, record: &Record) -> Node {
    let title = str_at(&record.payload, "/title").unwrap_or("Untitled source");
    let mut says = vec![para("A source of this notebook.")];
    says.extend(table(described(&record.payload, &["title"])));
    Node {
        name: Some(title.to_string()),
        says,
        ..record_node(source_id, record, kinds::NOTEBOOKLM_SOURCE)
    }
}

/// A search of the web for sources: what was asked, and each page found.
fn source_search(source_id: &str, record: &Record) -> Node {
    let job = &record.payload["discoverSourcesJob"];
    let results = &job["discoverSourcesResults"];
    let mut says = typed(str_at(results, "/overview"));
    let found: Vec<Vec<Block>> = list(results, "discoveredSources")
        .map(|page| {
            let url = str_at(page, "/sourceUrl").unwrap_or_default();
            let title = str_at(page, "/title").unwrap_or(url);
            let mut line = vec![match url {
                "" => Inline::plain(title),
                url => linked(title, url),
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
    let mut facts = the_rest(&record.payload, &["discoverSourcesJob", "createdAt"]);
    facts.extend(the_rest(
        job,
        &["projectId", "query", "discoverSourcesResults"],
    ));
    facts.extend(the_rest(results, &["overview", "discoveredSources"]));
    says.extend(table(facts));
    let query = str_at(job, "/query").unwrap_or("sources");
    let name = start_of(query);
    if name != query {
        says.splice(0..0, typed(Some(query)));
    }
    Node {
        name: Some(format!("Searched the web for: {name}")),
        says,
        ..record_node(source_id, record, kinds::NOTEBOOKLM_SOURCE_SEARCH)
    }
}

fn chat_turn(source_id: &str, record: &Record, nth: usize, turn: &Value) -> Node {
    let id = ids::export_record_part(source_id, record.id(), &nth.to_string());
    let (node, who) = match str_at(turn, "/speaker") {
        Some("USER") => (own_node(id, kinds::NOTEBOOKLM_QUESTION), "You asked"),
        _ => {
            let by = Some((NOTEBOOKLM.to_string(), None));
            let answer = Node::new(id, kinds::NOTEBOOKLM_ANSWER);
            (Node { by, ..answer }, "NotebookLM answered")
        }
    };
    let mut problems = Vec::new();
    let mut says = vec![Block::Heading {
        level: 3,
        content: vec![Inline::plain(who)],
        id: None,
    }];
    let said = html(str_at(turn, "/html").unwrap_or_default(), &mut problems);
    says.extend(said.into_iter().map(Block::Page));
    Node {
        says,
        problems,
        ..node
    }
}

// ── Google Play ─────────────────────────────────────────────────────

fn play_item(source_id: &str, record: &Record) -> Node {
    // An entry is one object under the name of its list.
    let entry = record.payload.as_object().and_then(|o| o.values().next());
    let entry = entry.unwrap_or(&Value::Null);
    let mut facts = the_rest(&entry["doc"], &["title"]);
    facts.extend(the_rest(entry, &["doc"]));
    Node {
        name: str_at(entry, "/doc/title").map(str::to_string),
        says: table(facts).into_iter().collect(),
        ..record_node(source_id, record, kinds::GOOGLE_PLAY_ITEM)
    }
}

// ── Google Meet ─────────────────────────────────────────────────────

/// What [`meet_call`] draws, or names nothing a reader can look up.
const CALL_DRAWN: &[&str] = &[
    "Meeting Code",
    "Owner Gaia Id",
    "Item Id",
    "Conference Id",
    "Thread Id",
    "Inbox Id",
];

fn meet_call(source_id: &str, record: &Record) -> Node {
    let call = &record.payload;
    let code = str_at(call, "/Meeting Code");
    Node {
        name: Some(code.map_or("Call".to_string(), |code| format!("Meeting {code}"))),
        says: table(the_rest(call, CALL_DRAWN)).into_iter().collect(),
        ..record_node(source_id, record, kinds::GOOGLE_MEET_CALL)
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
            let said = if let Some(at) = written_stamp(Some(s)) {
                Inline::Time(at)
            } else if s.starts_with("https://") || s.starts_with("http://") {
                linked(s, s)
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

fn written_stamp(written: Option<&str>) -> Option<String> {
    stamp(Some(rfc_3339_ms(written?)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::EXPORTS;
    use datalib_etl_doc_common::drawn;
    use datalib_etl_render::blocks::draw;
    use serde_json::json;

    const STEP: &str = "gt/ingest";

    fn record(file: &str, when: Option<&str>, payload: Value) -> Record {
        let row = EXPORTS.row("n1").set("file", file.to_string());
        Record::holding(row.set("occurred_at", when.map(String::from)), payload)
    }

    fn parts(record: &Record) -> (String, Vec<(OrderKey, Node)>) {
        match export("gt", record, STEP, &Known::default()) {
            Some(Export::Parts { on, parts }) => (on, parts),
            _ => panic!("no part of a page: {record:?}"),
        }
    }

    fn said(node: &Node) -> String {
        draw(&drawn(&node.says))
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
        let note = record("Keep/x.json", None, note);
        let edge = KeepAttachmentRow::pk_recipe("n1", "a.jpg");
        let held = KEEP_FILES.row(edge).set("blake3", "b3".to_string());
        let with = keep_note("gt", &note, STEP, &Known::holding([held]));
        assert!(said(&with).contains("/keep_attachments/a.jpg"));
        assert_eq!(with.images.len(), 1);
        let without = keep_note("gt", &note, STEP, &Known::default());
        assert!(without.images.is_empty());
    }

    #[test]
    fn a_products_activity_is_newest_first() {
        let entry = |when: Option<&str>| {
            let said = json!({"product": "Search", "lines": [[{"text": "risa"}]], "whenStr": "",
                   "caption": [{"label": "Details", "lines": [[{"text": "From an ad"}]]},
                               {"label": "Products", "lines": [[{"text": "Search"}]]}]});
            parts(&record("My Activity/Search/MyActivity.html", when, said))
        };
        let (on, early) = entry(Some("2026-06-05T21:00:00-07:00"));
        assert_eq!(on, "export:my_activity:Search");
        let (_, late) = entry(Some("2026-06-06T09:15:00-07:00"));
        let (_, undated) = entry(None);
        assert!(late[0].0 < early[0].0 && early[0].0 < undated[0].0);
        let said = said(&early[0].1);
        assert!(said.contains("From an ad") && !said.contains("Products"));
    }

    #[test]
    fn a_notebook_holds_its_sources_searches_and_chat() {
        let of = |name: &str, payload: Value| {
            let file = format!("NotebookLM/Warp theory/{name}");
            record(&file, Some("2026-04-10T08:00:01.100001Z"), payload)
        };
        let about = of(
            "Warp theory metadata.json",
            json!({"title": "Warp theory", "metadata": {"isShared": false}}),
        );
        assert_eq!(notebook_described(&about), Some("Warp theory"));
        let source = of(
            "Sources/a.pdf metadata.json",
            json!({"title": "a.pdf", "metadata": {}}),
        );
        assert_eq!(notebook_described(&source), None);
        let search = of("Discovered Sources/1.json", json!({"createdAt": "x"}));
        let chat = of(
            "Chat History/Chat Session - 1.html",
            json!({"turns": [{"speaker": "USER", "html": "<p>Why?</p>"},
                             {"speaker": "MODEL", "html": "<p>Because.</p>"}]}),
        );
        let mut all = Vec::new();
        for record in [about, source, search, chat] {
            let (on, parts) = parts(&record);
            assert_eq!(on, "export:notebook:Warp theory");
            all.extend(parts);
        }
        assert!(all.is_sorted_by_key(|(order, _)| order.clone()));
        let kinds: Vec<Kind> = all.iter().map(|(_, node)| node.kind).collect();
        assert_eq!(
            kinds,
            [
                kinds::NOTEBOOKLM_SOURCE,
                kinds::NOTEBOOKLM_SOURCE_SEARCH,
                kinds::NOTEBOOKLM_QUESTION,
                kinds::NOTEBOOKLM_ANSWER,
            ]
        );
    }
}
