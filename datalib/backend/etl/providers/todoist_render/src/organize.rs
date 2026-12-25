//! A Todoist account's rows as nodes: each project as a document, and each
//! section, task and comment in it built alone.

use std::collections::BTreeSet;

use anyhow::Context as _;
use async_trait::async_trait;
use datalib_etl_chat_common::organize::{who, Who, PEOPLE};
use datalib_etl_contact_common::{directory_parts, people_node};
use datalib_etl_organize::{
    json, text, value, Column, Function, NodeParts, Output, Reader, Row, Source, Table, Units,
};
use datalib_etl_render::processor::NodeName;
use datalib_etl_todoist::ingest::schema_raw::{
    self as raw, PROJECTS_BY_PARENT, PROJECT_NOTES_BY_PROJECT,
};
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use datalib_time::record_stamp_ms;
use serde_json::Value;

use crate::ids;
use crate::render::{self, flag, str_of, uid_of, Place, Task, RENDER_VERSION, SOURCE_LABEL};

const PAYLOAD: &[Column] = &[json("payload")];

const fn record(name: &'static str, columns: &'static [Column]) -> Table {
    Table {
        name,
        key: "id",
        columns,
    }
}

static USER: Table = record(raw::USER.table, PAYLOAD);
static COLLABORATORS: Table = record(raw::COLLABORATORS.table, PAYLOAD);
static PROJECTS: Table = record(
    raw::PROJECTS.table,
    &[json("payload"), value(&PROJECTS_BY_PARENT)],
);
static SECTIONS: Table = record(raw::SECTIONS.table, PAYLOAD);
/// Tasks, open and completed, as the sync sends them.
static ITEMS: Table = record(raw::ITEMS.table, PAYLOAD);
/// Tasks as the list of completed ones has them.
static COMPLETED_ITEMS: Table = record(raw::COMPLETED_ITEMS.table, PAYLOAD);
static NOTES: Table = record(raw::NOTES.table, PAYLOAD);
static PROJECT_NOTES: Table = record(
    raw::PROJECT_NOTES.table,
    &[json("payload"), value(&PROJECT_NOTES_BY_PROJECT)],
);

/// Where each task that is shown is, apart from what it says, so that
/// editing one builds neither its subtasks nor its comments again.
static TASKS: Table = Table {
    name: "organize_tasks",
    // Todoist's id of the task.
    key: "task",
    columns: &[
        // Its node.
        text("uuid"),
        text("project_id").indexed(),
        // The section it is in, and that one's place among the project's.
        // NULL for a task in none, or in one that is gone.
        text("section_id"),
        text("section_order"),
        // The task it is under, which may be gone or in another project.
        text("parent_id"),
        text("child_order"),
        // Which completed tasks it is folded among: its project's id, a
        // space, and its section's where it is in one. NULL for an open one.
        text("completed_in").indexed(),
        // Then the last completed comes first.
        text("completed_at"),
    ],
};

static FUNCTIONS: &[Function] = &[
    Function::new("person", Units::Rows(&USER))
        .and(Units::Rows(&COLLABORATORS))
        .writes(&PEOPLE),
    Function::new("place", Units::Rows(&ITEMS))
        .and(Units::Rows(&COMPLETED_ITEMS))
        .writes(&TASKS),
    Function::new("section", Units::Rows(&SECTIONS)),
    Function::new("task", Units::Rows(&ITEMS)).and(Units::Rows(&COMPLETED_ITEMS)),
    // What the completed tasks of a section, or of none, are folded under.
    Function::new("completed", Units::Values(&TASKS, "completed_in")),
    Function::new("comment", Units::Rows(&NOTES)),
    Function::new("project_comment", Units::Rows(&PROJECT_NOTES)),
    // The heading over a project's own comments.
    Function::new(
        "project_comments",
        Units::Values(&PROJECT_NOTES, PROJECT_NOTES_BY_PROJECT.name),
    ),
    // One the sync did not send is known by its tasks or by a project in it.
    Function::new("project", Units::Rows(&PROJECTS))
        .and(Units::Values(&PROJECTS, PROJECTS_BY_PARENT.name))
        .and(Units::Values(&TASKS, "project_id")),
    // The place every card is in.
    Function::new("people", Units::One("people")),
    Function::new("card", Units::Values(&PEOPLE, "handle")),
];

pub struct Todoist {
    pub source_id: String,
}

#[async_trait]
impl Source for Todoist {
    fn id(&self) -> &str {
        &self.source_id
    }
    fn version(&self) -> u32 {
        RENDER_VERSION
    }
    fn raw(&self) -> Vec<&'static Table> {
        vec![
            &USER,
            &COLLABORATORS,
            &PROJECTS,
            &SECTIONS,
            &ITEMS,
            &COMPLETED_ITEMS,
            &NOTES,
            &PROJECT_NOTES,
        ]
    }
    fn functions(&self) -> &'static [Function] {
        FUNCTIONS
    }
    async fn build(&self, name: &str, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        match name {
            "person" => return person(unit, read).await,
            "place" => return self.place(unit, read).await,
            "card" => return self.card(unit, read).await,
            _ => {}
        }
        let node = match name {
            "section" => self.section(unit, read).await?,
            "task" => self.task(unit, read).await?,
            "completed" => self.completed(unit, read).await?,
            "comment" => self.comment(unit, read).await?,
            "project_comment" => self.project_comment(unit, read).await?,
            "project_comments" => self.project_comments(unit, read).await?,
            "project" => self.project(unit, read).await?,
            "people" => self.people(read).await?,
            other => anyhow::bail!("no function {other}"),
        };
        Ok(Output::nodes(node))
    }
    fn nodes_of_record(&self, table: &str, record: &str) -> Vec<NodeName> {
        if table != PROJECTS.name {
            return Vec::new();
        }
        vec![ids::project(&self.source_id, record).into()]
    }
}

/// What the row of `table` that `id` names says, unless Todoist deleted it.
async fn live(table: &'static Table, id: &str, read: &Reader) -> anyhow::Result<Option<Value>> {
    let row = read.get(table, id).await?;
    let says = row.and_then(|row| read.json(&row, "payload"));
    Ok(says.filter(|says| !flag(says, "is_deleted")))
}

/// The task `id` as it is now. The sync's row wins over the completed
/// list's: it is the more recent of the two, and it says whether a
/// completed task was opened again.
async fn task(id: &str, read: &Reader) -> anyhow::Result<Option<Task>> {
    let synced = read.get(&ITEMS, id).await?;
    let listed = read.get(&COMPLETED_ITEMS, id).await?;
    let listed = listed.and_then(|row| read.json(&row, "payload"));
    let says = match &synced {
        Some(row) => read.json(row, "payload"),
        None => listed.clone(),
    };
    let Some(says) = says.filter(|says| !flag(says, "is_deleted")) else {
        return Ok(None);
    };
    let at = |of: &Value| str_of(of, "completed_at").map(String::from);
    let completed_at = at(&says).or_else(|| at(listed.as_ref()?));
    Ok(Some(Task {
        id: id.to_string(),
        done: synced.is_none() || flag(&says, "checked"),
        completed_at,
        says,
    }))
}

/// Where the task of `row`, one of `organize_tasks`, is: after those it is
/// under, for as long as they are open and in its section.
async fn place_of(row: &Row, read: &Reader) -> anyhow::Result<Place> {
    let text = |row: &Row, name: &str| row.get(name).map(str::to_string);
    let project = text(row, "project_id").context("a task in no project")?;
    let section = text(row, "section_id");
    let folded = text(row, "completed_in").is_some();
    let (mut under, mut chain) = (None, vec![row.clone()]);
    let mut seen = BTreeSet::from([row.key().to_string()]);
    while let Some(id) = chain.last().and_then(|t| text(t, "parent_id")) {
        let above = read.get(&TASKS, &id).await?;
        let above = above.filter(|t| t.get("project_id") == Some(&project));
        let Some(above) = above.filter(|_| seen.insert(id)) else {
            break;
        };
        if chain.len() == 1 {
            under = text(&above, "uuid");
        }
        let together = above.get("section_id") == section.as_deref();
        if folded || !together || above.get("completed_in").is_some() {
            break;
        }
        chain.push(above);
    }
    let depth = chain.len() - 1;
    let section = match section {
        Some(id) => Some((id, row.number("section_order")?.unwrap_or(i64::MIN))),
        None => None,
    };
    let mut steps = Vec::new();
    for task in chain.iter().rev() {
        let order = match folded {
            true => -(task.get("completed_at").and_then(record_stamp_ms)).unwrap_or(0),
            false => task.number("child_order")?.unwrap_or(i64::MAX),
        };
        steps.push((order, task.key().to_string()));
    }
    Ok(Place {
        project,
        section,
        under,
        folded,
        depth,
        steps,
    })
}

/// What names each person: their address, else what to show.
async fn person(unit: &str, read: &Reader) -> anyhow::Result<Output> {
    let Some(says) = profile(unit, read).await? else {
        return Ok(Output::default());
    };
    let row = PEOPLE.row(unit);
    let name = str_of(&says, "full_name").map(String::from);
    let row = match str_of(&says, "email").and_then(Handle::email) {
        Some(handle) => row.set("handle", handle.as_str().to_string()),
        None => row.set("name", name.unwrap_or_else(|| render::unnamed(unit))),
    };
    Ok(Output::rows([row]))
}

/// What the account's own row, else its collaborators', says of `uid`.
async fn profile(uid: &str, read: &Reader) -> anyhow::Result<Option<Value>> {
    let row = match read.get(&USER, uid).await? {
        Some(row) => Some(row),
        None => read.get(&COLLABORATORS, uid).await?,
    };
    Ok(row.and_then(|row| read.json(&row, "payload")))
}

async fn person_named(uid: Option<String>, read: &Reader) -> anyhow::Result<Option<Who>> {
    let Some(uid) = uid else { return Ok(None) };
    let found = who(&uid, read).await?;
    Ok(found.or_else(|| Some(Who::Named(render::unnamed(&uid)))))
}

/// Whether a project that is a document is under `id`, however deep.
async fn is_above_a_document(id: &str, read: &Reader) -> anyhow::Result<bool> {
    let mut seen = BTreeSet::from([id.to_string()]);
    let mut next = vec![id.to_string()];
    while let Some(id) = next.pop() {
        for below in read.list(&PROJECTS, PROJECTS_BY_PARENT.name, &id).await? {
            let says = read.json(&below, "payload");
            if says.is_some_and(|says| !flag(&says, "is_deleted")) {
                return Ok(true);
            }
            if seen.insert(below.key().to_string()) {
                next.push(below.key().to_string());
            }
        }
    }
    Ok(false)
}

impl Todoist {
    async fn place(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let Some(task) = task(unit, read).await? else {
            return Ok(Output::default());
        };
        let own = |key: &str| str_of(&task.says, key).map(String::from);
        let Some(project_id) = own("project_id") else {
            return Ok(Output::default());
        };
        let project = read.get(&PROJECTS, &project_id).await?;
        let mut section = None;
        if let Some(row) = project {
            let says = read.json(&row, "payload");
            if says.is_none_or(|p| flag(&p, "is_deleted")) {
                return Ok(Output::default());
            }
            if let Some(id) = own("section_id") {
                let says = live(&SECTIONS, &id, read).await?;
                let says = says.filter(|s| str_of(s, "project_id") == Some(&project_id));
                section = says.map(|s| (id, render::section_order(&s)));
            }
        }
        let (section_id, section_order) = section.unzip();
        let folded_in = section_id.as_deref().unwrap_or_default();
        let folded_in = format!("{project_id} {folded_in}");
        let child_order = task.says.get("child_order").and_then(Value::as_i64);
        let row = TASKS
            .row(unit)
            .set("uuid", task.identity(&self.source_id).uuid)
            .set("project_id", project_id)
            .set("section_id", section_id)
            .set("section_order", section_order.map(|n| n.to_string()))
            .set("parent_id", own("parent_id"))
            .set("child_order", child_order.map(|n| n.to_string()))
            .set("completed_in", task.done.then_some(folded_in))
            .set("completed_at", task.completed_at);
        Ok(Output::rows([row]))
    }

    async fn section(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        let Some(section) = live(&SECTIONS, unit, read).await? else {
            return Ok(None);
        };
        let Some(project) = str_of(&section, "project_id") else {
            return Ok(None);
        };
        if live(&PROJECTS, project, read).await?.is_none() {
            return Ok(None);
        }
        let account = read.whole(&USER).await?;
        let account = account.first().and_then(|row| read.json(row, "payload"));
        let account = account.as_ref().and_then(|a| str_of(a, "email"));
        render::section(&self.source_id, project, unit, &section, account).map(Some)
    }

    async fn task(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        let Some(place) = read.get(&TASKS, unit).await? else {
            return Ok(None);
        };
        let place = place_of(&place, read).await?;
        let task = task(unit, read).await?;
        let task = task.context("a task that has a place is there")?;
        let added_by = uid_of(&task.says, "added_by_uid").or_else(|| uid_of(&task.says, "user_id"));
        let added_by = person_named(added_by, read).await?;
        let assigned = person_named(uid_of(&task.says, "responsible_uid"), read).await?;
        render::task(&self.source_id, &task, &place, added_by, assigned).map(Some)
    }

    async fn completed(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        let (project, section) = unit.split_once(' ').context("no space in the unit")?;
        let says = live(&SECTIONS, section, read).await?;
        let section = says.map(|s| (section.to_string(), render::section_order(&s)));
        render::completed(&self.source_id, project, section).map(Some)
    }

    async fn comment(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        let Some(says) = live(&NOTES, unit, read).await? else {
            return Ok(None);
        };
        let Some(task) = str_of(&says, "item_id") else {
            return Ok(None);
        };
        let Some(row) = read.get(&TASKS, task).await? else {
            return Ok(None);
        };
        let place = place_of(&row, read).await?;
        let uuid = row.get("uuid").context("a task with no node")?;
        let by = person_named(uid_of(&says, "posted_uid"), read).await?;
        render::comment(&self.source_id, unit, &says, (uuid, &place), by).map(Some)
    }

    async fn project_comment(
        &self,
        unit: &str,
        read: &Reader,
    ) -> anyhow::Result<Option<NodeParts>> {
        let Some(says) = live(&PROJECT_NOTES, unit, read).await? else {
            return Ok(None);
        };
        let Some(project) = str_of(&says, "project_id") else {
            return Ok(None);
        };
        if live(&PROJECTS, project, read).await?.is_none() {
            return Ok(None);
        }
        let by = person_named(uid_of(&says, "posted_uid"), read).await?;
        render::project_comment(&self.source_id, unit, &says, project, by).map(Some)
    }

    async fn project_comments(
        &self,
        unit: &str,
        read: &Reader,
    ) -> anyhow::Result<Option<NodeParts>> {
        let project = live(&PROJECTS, unit, read).await?;
        let heading = project.map(|_| render::project_comments(&self.source_id, unit));
        heading.transpose()
    }

    async fn project(&self, unit: &str, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        let row = read.get(&PROJECTS, unit).await?;
        let held = row.is_some();
        let says = row.and_then(|row| read.json(&row, "payload"));
        let uuid = ids::project(&self.source_id, unit).uuid;
        let sum = read.adds_up(&uuid).await?;
        let is_document = match &says {
            Some(says) => !flag(says, "is_deleted"),
            None => !held && sum.item_count > 0,
        };
        if is_document {
            return render::project(&self.source_id, unit, says.as_ref(), sum).map(Some);
        }
        if !is_above_a_document(unit, read).await? {
            return Ok(None);
        }
        let node = render::project_node(&self.source_id, unit, says.as_ref());
        NodeParts::place(&node, Provider::Todoist, SOURCE_LABEL).map(Some)
    }

    async fn people(&self, read: &Reader) -> anyhow::Result<Option<NodeParts>> {
        if read.whole(&USER).await?.is_empty() {
            return Ok(None);
        }
        let place = people_node(&self.source_id, ids::people(&self.source_id).uuid);
        NodeParts::place(&place, Provider::Todoist, SOURCE_LABEL).map(Some)
    }

    async fn card(&self, unit: &str, read: &Reader) -> anyhow::Result<Output> {
        let handle = Handle::rebuild(unit).context("a handle this build does not make")?;
        let (mut names, mut is_account) = (BTreeSet::new(), false);
        for person in read.list(&PEOPLE, "handle", unit).await? {
            is_account |= read.get(&USER, person.key()).await?.is_some();
            let says = profile(person.key(), read).await?;
            let name = says.as_ref().and_then(|p| str_of(p, "full_name"));
            names.extend(name.map(String::from));
        }
        let names = names.into_iter().collect();
        let card = render::card(&self.source_id, handle, names, is_account);
        let profile = render::people_profile();
        let nodes = directory_parts(&profile, &[], &[card], &self.source_id)?;
        Ok(Output::nodes(nodes))
    }
}
