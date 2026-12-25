//! What each of a Todoist project's rows says as a node, and where on the
//! project's page it goes. TRANSLATE.md says what becomes what.

use anyhow::Context as _;
use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact};
use datalib_etl_chat_common::organize::Who;
use datalib_etl_contact_common::{kinds::CONTACT, people_node, ContactDoc, ContactRenderProfile};
use datalib_etl_organize::NodeParts;
use datalib_etl_render::blocks::{em, joined, link, markdown, name, text, words, Block, Inline};
use datalib_etl_render::front_matter::Front;
use datalib_etl_render::indexed_markdown::DocumentSum;
use datalib_etl_render::message::MessageHeader;
use datalib_etl_render::node_parts::DocumentFacts;
use datalib_etl_render::order_key::OrderKey;
use datalib_etl_render::parts;
use datalib_etl_render::section::{msg_class, Fold, Section};
use datalib_etl_render::title::Title;
use datalib_handle::Handle;
use datalib_id::Identity;
use datalib_schema::data_nodes::{DataNodeRow, Lineage};
use datalib_schema::datalib_nodes::{DatalibNode, DatalibNodeBuilder};
use datalib_schema::providers::Provider;
use datalib_time::{record_stamp_ms, written_offset_secs};
use serde_json::Value;

use crate::ids;

/// Bump when what this crate writes for a project changes.
pub const RENDER_VERSION: u32 = 11;

pub const SOURCE_LABEL: &str = "Todoist";

pub fn project_url(id: &str) -> String {
    format!("https://app.todoist.com/app/project/{id}")
}

/// The form Todoist's API reference gives for a task's link.
pub fn task_url(id: &str) -> String {
    format!("https://app.todoist.com/app/task/{id}")
}

pub fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// A user id: a string in API v1, though the reference shows a
/// project comment's `posted_uid` as a number.
pub fn uid_of(v: &Value, k: &str) -> Option<String> {
    match v.get(k)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

pub fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool) == Some(true)
}

/// What to call a user no row describes.
pub fn unnamed(uid: &str) -> String {
    format!("Todoist user {uid}")
}

pub struct Task {
    pub id: String,
    /// The row that says the most about it now.
    pub says: Value,
    pub done: bool,
    /// When it was completed, from either row.
    pub completed_at: Option<String>,
}

impl Task {
    pub fn identity(&self, source_id: &str) -> Identity {
        ids::task(source_id, &self.id, str_of(&self.says, "added_at"))
    }
}

/// A section, by its place among its project's and its id.
type InSection = Option<(String, i64)>;

/// Where a task is.
pub struct Place {
    pub project: String,
    pub section: InSection,
    /// The node of the task it is under.
    pub under: Option<String>,
    /// Among the completed tasks of its section, which are folded.
    pub folded: bool,
    /// How many of the open tasks above it are drawn above it.
    pub depth: usize,
    /// Those and itself, top first, each as its place among those beside it
    /// and its id.
    pub steps: Vec<(i64, String)>,
}

/// The page's own order: the project, its comments, the tasks in no section,
/// then each section.
const TITLE: i64 = 0;
const COMMENTS: i64 = 1;
const LOOSE: i64 = 2;
const SECTIONS: i64 = 3;
/// In each of those, and in a task: what it says itself, then what is in it.
const ITSELF: i64 = 0;
const SAID: i64 = 1;
const TASKS: i64 = 2;
const COMPLETED: i64 = 3;

fn section_key(section: &InSection) -> OrderKey {
    match section {
        Some((id, order)) => key(SECTIONS).number(*order).text(id),
        None => key(LOOSE),
    }
}

fn key(n: i64) -> OrderKey {
    OrderKey::default().number(n)
}

impl Place {
    fn key(&self) -> OrderKey {
        let mut key = section_key(&self.section);
        for (order, id) in &self.steps {
            let part = if self.folded { COMPLETED } else { TASKS };
            key = key.number(part).number(*order).text(id);
        }
        key
    }
}

/// A section's place among its project's.
pub fn section_order(section: &Value) -> i64 {
    let order = section.get("section_order").and_then(Value::as_i64);
    order.unwrap_or(i64::MIN)
}

/// Upstream's order among siblings as a key that sorts as text.
fn sort_key(order: i64) -> String {
    format!("{:020}", (order as i128 - i64::MIN as i128) as u64)
}

/// A project: a document and a place, or a place alone where it is only
/// known for those in it.
pub fn project_node(source_id: &str, id: &str, says: Option<&Value>) -> DataNodeRow {
    let node = |id: &str| {
        let uuid = ids::project(source_id, id).uuid;
        DataNodeRow::new(uuid, source_id, crate::kinds::TODOIST_PROJECT).place()
    };
    let parent = says.and_then(|p| str_of(p, "parent_id"));
    let above = parent.map(|id| Lineage::top().below(&node(id)));
    node(id)
        .named(says.and_then(|p| str_of(p, "name")).map(String::from))
        .upstream(ids::KIND_PROJECT, id, None)
        .under(&above.unwrap_or_default())
}

/// Directly in the project `id`.
fn in_project(source_id: &str, id: &str) -> Lineage {
    let uuid = ids::project(source_id, id).uuid;
    Lineage {
        parent_uuid: Some(uuid.clone()),
        place_uuid: Some(uuid),
    }
}

/// `row` as a node in the project `project`, saying `section`.
fn part(
    source_id: &str,
    project: &str,
    row: DatalibNodeBuilder,
    section: Section,
) -> anyhow::Result<NodeParts> {
    let document = ids::project(source_id, project).uuid;
    let mut problems = Vec::new();
    let row = row
        .provider(Provider::Todoist)
        .source_label(SOURCE_LABEL)
        .document_uuid(Some(document.clone()))
        .build_or_record(source_id, &document, &mut problems);
    let row = row.with_context(|| format!("project {project}: {problems:?}"))?;
    Ok(NodeParts {
        section: Some(section),
        problems,
        ..NodeParts::of(DatalibNode {
            source_id: Some(source_id.to_string()),
            ..row
        })
    })
}

/// The project's own node; `says` is none for one the sync did not send.
pub fn project(
    source_id: &str,
    id: &str,
    says: Option<&Value>,
    sum: DocumentSum,
) -> anyhow::Result<NodeParts> {
    let of = |key: &str| says.and_then(|p| str_of(p, key));
    let title = of("name").map_or_else(|| format!("Project {id}"), String::from);
    let node = project_node(source_id, id, says).named(title.clone());
    let url = project_url(id);
    let front = Front::new()
        .name("name", &title)
        .plain("provider", Provider::Todoist)
        .text("source_label", SOURCE_LABEL)
        .plain("document_uuid", &node.uuid)
        .text("project_id", id)
        .text_if("created_at", of("created_at"))
        .text_if("modified_at", of("updated_at"))
        .text("source_url", &url);
    let described = markdown(of("description").unwrap_or(""));
    let mut body = title.clone();
    if !described.is_empty() {
        body = format!("{body}\n{}", words(&described).text);
    }
    let ends = |own: Option<&str>, tasks: Option<String>| {
        let both = own.map(String::from).into_iter().chain(tasks);
        both.filter_map(|at| Some((record_stamp_ms(&at)?, at)))
    };
    let created = ends(of("created_at"), sum.first).min();
    let modified = ends(of("updated_at"), sum.last).max();
    let row = DatalibNode::builder()
        .node(&node)
        .is_document(true)
        .item_count(Some(sum.item_count))
        .created_at(created.map(|(_, at)| at))
        .modified_at(modified.map(|(_, at)| at))
        .words(body)
        .source_url(Some(url.clone()));

    let head = Title {
        text: &title,
        suffix: None,
        document_uuid: Some(&node.uuid),
        source_url: Some(&url),
    };
    let note = |said: &str| Block::Para(vec![em(said)]);
    let mut on_page = vec![head.block()];
    if says.is_none() {
        on_page.push(note(
            "Todoist's sync did not send this project, so only its tasks are known; it may be \
             archived.",
        ));
    }
    let archived = says.is_some_and(|p| flag(p, "is_archived"));
    on_page.extend(archived.then(|| note("Archived.")));
    on_page.extend(described);
    let section = Section::says(Some(&node.uuid), on_page).at(key(TITLE));
    let facts = DocumentFacts {
        front,
        ..DocumentFacts::default()
    };
    Ok(NodeParts {
        document: Some(facts),
        ..part(source_id, id, row, section)?
    })
}

fn comments_node(source_id: &str, project: &str) -> DataNodeRow {
    let id = ids::part(source_id, project, "comments");
    let at = in_project(source_id, project);
    parts::named(id, source_id, &at, "Comments on the project", "0 comments")
}

/// The heading over the project's own comments.
pub fn project_comments(source_id: &str, project: &str) -> anyhow::Result<NodeParts> {
    let node = comments_node(source_id, project);
    let title = node.name.clone().unwrap_or_default();
    let heading = vec![Block::Heading(2, vec![text(&title)])];
    let section = Section::says(Some(&node.uuid), heading).at(key(COMMENTS).number(ITSELF));
    let row = DatalibNode::builder().node(&node).words(title);
    part(source_id, project, row, section)
}

/// The section `id` of `project`: its heading.
pub fn section(
    source_id: &str,
    project: &str,
    id: &str,
    says: &Value,
    account: Option<&str>,
) -> anyhow::Result<NodeParts> {
    let title = str_of(says, "name");
    let order = says.get("section_order").and_then(Value::as_i64);
    let uuid = ids::section(source_id, id).uuid;
    let node = DataNodeRow::new(&uuid, source_id, crate::kinds::TODOIST_SECTION)
        .named(title.map(String::from))
        .upstream(ids::KIND_SECTION, id, account.map(String::from))
        .sort_key(order.map(sort_key))
        .under(&in_project(source_id, project));
    let archived = match flag(says, "is_archived") {
        true => " (archived)",
        false => "",
    };
    let heading = vec![name(title.unwrap_or("(untitled section)")), text(archived)];
    let at = section_key(&Some((id.to_string(), section_order(says)))).number(ITSELF);
    let section = Section::says(Some(&uuid), vec![Block::Heading(2, heading)]).at(at);
    let row = DatalibNode::builder().node(&node);
    let row = row.words(title.unwrap_or_default());
    part(source_id, project, row, section)
}

/// What the completed tasks of `section`, or of none, are folded under.
pub fn completed(source_id: &str, project: &str, section: InSection) -> anyhow::Result<NodeParts> {
    let what = match &section {
        Some((id, _)) => format!("completed {id}"),
        None => "completed".to_string(),
    };
    let at = match &section {
        Some((id, _)) => Lineage {
            parent_uuid: Some(ids::section(source_id, id).uuid),
            ..in_project(source_id, project)
        },
        None => in_project(source_id, project),
    };
    let title = "Completed";
    let id = ids::part(source_id, project, &what);
    let node = parts::named(id, source_id, &at, title, "completed");
    let section = Section {
        fold: Some(Fold::First {
            class: "todoist-completed".to_string(),
            summary: format!("✓ {title}"),
        }),
        ..Section::says(Some(&node.uuid), Vec::new())
            .at(section_key(&section).number(COMPLETED).number(i64::MIN))
    };
    let row = DatalibNode::builder().node(&node).words(title);
    part(source_id, project, row, section)
}

fn handle_of(who: Option<&Who>) -> Option<String> {
    Some(who?.handle()?.as_str().to_string())
}

/// Shown for one with no card, whose name is on it.
fn name_of(who: Option<&Who>) -> Option<String> {
    match who? {
        Who::Named(name) => Some(name.clone()),
        Who::Account | Who::Handle(_) => None,
    }
}

pub fn task(
    source_id: &str,
    task: &Task,
    place: &Place,
    added_by: Option<Who>,
    assigned: Option<Who>,
) -> anyhow::Result<NodeParts> {
    let of = |key: &str| str_of(&task.says, key);
    let id = task.identity(source_id);
    let content = of("content").unwrap_or("(no text)");
    let check = if task.done { "☑" } else { "☐" };
    let level = "#".repeat((3 + place.depth).min(6));
    // The task's own words are markdown, so the line is.
    let line = content.replace(['\r', '\n'], " ");
    let mut says = markdown(&format!("{level} {check} {line}"));
    let meta = meta(task, assigned.as_ref());
    if !meta.is_empty() {
        says.push(Block::Para(joined(meta, text(" · "))));
    }
    let described = markdown(of("description").unwrap_or(""));
    says.extend(described.clone());
    let class = msg_class(Provider::Todoist, &["todoist-task"]);
    let section = Section {
        fold: place.folded.then_some(Fold::Rest),
        ..Section::in_box(&id.uuid, class, says).at(place.key().number(ITSELF))
    };

    let mut body = words(&markdown(content)).text;
    if !described.is_empty() {
        body = format!("{body}\n{}", words(&described).text);
    }
    let labels = labelled(&task.says);
    if !labels.is_empty() {
        body = format!("{body}\n{labels}");
    }
    // In its parent task where upstream names one in this project, else in
    // its section, else in the project.
    let in_project = in_project(source_id, &place.project);
    let section_uuid = |(id, _): &(String, i64)| ids::section(source_id, id).uuid;
    let parent = place.under.clone();
    let parent = parent.or_else(|| place.section.as_ref().map(section_uuid));
    let at = Lineage {
        parent_uuid: parent.or(in_project.parent_uuid),
        ..in_project
    };
    let added = of("added_at").map(String::from);
    let modified = of("updated_at").map(String::from);
    let order = task.says.get("child_order").and_then(Value::as_i64);
    let row = DatalibNode::builder()
        .uuid(id.uuid)
        .kind(crate::kinds::TODOIST_TASK)
        .item_count(Some(1))
        .modified_at(modified.filter(|m| Some(m) != added.as_ref()))
        .created_at(added)
        .author(name_of(added_by.as_ref()))
        .author_handle(handle_of(added_by.as_ref()))
        .words(body)
        .source_url(Some(task_url(&task.id)))
        .upstream_id(Some(id.natural_key))
        .upstream_entity_kind(Some(id.entity_kind.to_string()))
        .lineage(&at)
        .sort_key(order.map(sort_key));
    part(source_id, &place.project, row, section)
}

/// The line under a task's text: its priority, dates, labels, who
/// is to do it, and when it was done.
fn meta(t: &Task, assigned: Option<&Who>) -> Vec<Vec<Inline>> {
    let row = &t.says;
    let dated = |said: &str, at: &str| vec![text(said), Inline::Time(at.to_string())];
    let mut out = Vec::new();
    // The API counts priority up (4 is most urgent); the app shows
    // it down (p1).
    if let Some(p @ 2..=4) = row.get("priority").and_then(Value::as_i64) {
        out.push(vec![text(format!("p{}", 5 - p))]);
    }
    if let Some(due) = row.get("due").filter(|d| d.is_object()) {
        if let Some(date) = str_of(due, "date") {
            let mut s = dated("due ", date);
            let said = str_of(due, "string").filter(|_| flag(due, "is_recurring"));
            s.extend(said.map(|said| text(format!(" ({said})"))));
            out.push(s);
        }
    }
    if let Some(date) = row.get("deadline").and_then(|d| str_of(d, "date")) {
        out.push(dated("deadline ", date));
    }
    if let Some(d) = row.get("duration").filter(|d| d.is_object()) {
        if let (Some(n), Some(unit)) = (d.get("amount").and_then(Value::as_i64), str_of(d, "unit"))
        {
            let s = if n == 1 { "" } else { "s" };
            out.push(vec![text(format!("takes {n} {unit}{s}"))]);
        }
    }
    let labels = labelled(row);
    if !labels.is_empty() {
        out.push(vec![name(labels)]);
    }
    if let Some(who) = assigned {
        out.push(vec![text("assigned to "), who.drawn()]);
    }
    if t.done {
        out.push(match &t.completed_at {
            Some(at) => dated("completed ", at),
            None => vec![text("completed")],
        });
    }
    out
}

/// A comment on the task whose node and place `on` is.
pub fn comment(
    source_id: &str,
    id: &str,
    says: &Value,
    (task, on): (&str, &Place),
    by: Option<Who>,
) -> anyhow::Result<NodeParts> {
    let posted = str_of(says, "posted_at");
    let at = Lineage {
        parent_uuid: Some(task.to_string()),
        ..in_project(source_id, &on.project)
    };
    let (row, section) = said(says, ids::comment(source_id, id, posted), by);
    let url = str_of(says, "item_id").map(task_url);
    let key = on.key().number(SAID);
    let section = Section {
        fold: on.folded.then_some(Fold::Rest),
        ..section.at(key.text(posted.unwrap_or_default()).text(id))
    };
    let row = row.source_url(url).lineage(&at);
    part(source_id, &on.project, row, section)
}

pub fn project_comment(
    source_id: &str,
    id: &str,
    says: &Value,
    project: &str,
    by: Option<Who>,
) -> anyhow::Result<NodeParts> {
    let posted = str_of(says, "posted_at");
    let at = in_project(source_id, project).below(&comments_node(source_id, project));
    let (row, section) = said(says, ids::project_comment(source_id, id, posted), by);
    let key = key(COMMENTS)
        .number(SAID)
        .text(posted.unwrap_or_default())
        .text(id);
    let row = row.source_url(Some(project_url(project))).lineage(&at);
    part(source_id, project, row, section.at(key))
}

/// A comment, wherever it is.
fn said(says: &Value, id: Identity, by: Option<Who>) -> (DatalibNodeBuilder, Section) {
    let posted = str_of(says, "posted_at");
    let shown = name_of(by.as_ref()).unwrap_or_default();
    let header = MessageHeader {
        author: &shown,
        handle: by.as_ref().and_then(Who::handle),
        date_ms: posted.and_then(record_stamp_ms),
        offset_secs: posted.and_then(written_offset_secs),
        ..Default::default()
    };
    let content = markdown(str_of(says, "content").unwrap_or(""));
    let mut body = words(&content).text;
    let mut on_page = vec![header.block()];
    on_page.extend(content);
    if let Some(file) = says.get("file_attachment").filter(|a| a.is_object()) {
        let called = str_of(file, "file_name");
        let shown = name(called.unwrap_or("attachment"));
        let shown = match str_of(file, "file_url") {
            Some(url) => link(url, vec![shown]),
            None => shown,
        };
        on_page.push(Block::Para(vec![text("📎 "), shown]));
        body.extend(called.map(|called| format!("\n{called}")));
    }
    let class = msg_class(Provider::Todoist, &["todoist-comment"]);
    let section = Section::in_box(&id.uuid, class, on_page);
    let row = DatalibNode::builder()
        .uuid(id.uuid)
        .kind(crate::kinds::TODOIST_COMMENT)
        .item_count(Some(1))
        .created_at(posted.map(String::from))
        .author(name_of(by.as_ref()))
        .author_handle(handle_of(by.as_ref()))
        .words(body)
        .upstream_id(Some(id.natural_key))
        .upstream_entity_kind(Some(id.entity_kind.to_string()));
    (row, section)
}

/// The card of whoever `handle` is, which is what their tasks and comments
/// name them by.
pub fn card(source_id: &str, handle: Handle, names: Vec<String>, is_account: bool) -> ContactDoc {
    let mut contact = NormalizedContact::new(source_id, handle.as_str(), ContactKind::Person);
    contact.names = names;
    contact.account = is_account;
    let doc_uuid = ids::user(source_id, handle.as_str()).uuid;
    contact.handles = vec![ContactHandle::of(handle)];
    ContactDoc {
        differs_in: Vec::new(),
        doc_uuid,
        contact,
        group_label: "People".to_string(),
        address_book: Some(people_node(source_id, ids::people(source_id).uuid)),
        groups: Vec::new(),
        member_handles: Vec::new(),
        upstream_account: None,
        inputs: Vec::new(),
        problems: Vec::new(),
    }
}

pub fn people_profile() -> ContactRenderProfile {
    ContactRenderProfile {
        provider: Provider::Todoist,
        source_label: SOURCE_LABEL.to_string(),
        contact_kind: CONTACT,
        contact_entity_kind: ids::KIND_USER,
        render_version: RENDER_VERSION,
    }
}

/// A task's labels as Todoist shows them.
fn labelled(row: &Value) -> String {
    let labels = row.get("labels").and_then(Value::as_array);
    let labels = labels.into_iter().flatten().filter_map(Value::as_str);
    let labels: Vec<String> = labels.map(|l| format!("@{l}")).collect();
    labels.join(" ")
}
