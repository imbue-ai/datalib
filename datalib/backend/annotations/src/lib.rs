//! The Annotations app's store: what a person, or an agent waiting for
//! one, says about anything with a `datalib:` name. Labels a person makes
//! and nests, and four kinds of annotation: a thing filed under a label,
//! its stars, a thumbs up or down, and comments. Like the contacts store
//! it cannot be rebuilt from anything, so every write is a commit.
//!
//! Its one writer is the `datalib_annotations` applet; the grid applet
//! reads it (`read.rs`) to draw the Library tree and to answer `label:`,
//! `rating:`, `pick:` and `comment:` with what a person said beside what
//! a source said. `README.md` beside this file is the design.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::doltlite_raw;
use datalib_sql::sql;
use datalib_store_meta::{Migration, StoreKind};
use datalib_time::IsoOffsetTimestamp;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqlitePool;
use sqlx::Row;
use strum::{EnumString, IntoStaticStr, VariantArray};

use datalib_decision::{settled_sql, DecidedHow, Decision};

pub mod bookmarks;
pub mod read;
pub mod rules;
pub mod schema;

use rules::{AgentPlan, Held, OnNo};
use schema::annotations::AnnotationRow;
use schema::labels::LabelRow;
use schema::DDL;

pub const APP_DIR: &str = "datalib_annotations";
pub const STORE_FILE: &str = "annotations.doltlite_db";

pub fn store_path(data_root: &Path) -> PathBuf {
    datalib_runtime::layout::curated_dir(data_root)
        .join(APP_DIR)
        .join(STORE_FILE)
}

pub const LADDER: &[Migration] = &[
    Migration {
        version: 1,
        name: "every datalib:doc target names its node",
        apply: |conn| Box::pin(doc_targets_become_nodes(conn)),
    },
    Migration {
        version: 2,
        name: "every group and step target names its node",
        apply: |conn| Box::pin(config_targets_become_nodes(conn)),
    },
    Migration {
        version: 3,
        name: "a person's own annotation is reviewed when made",
        apply: |conn| Box::pin(review_manual_annotations(conn)),
    },
    Migration {
        version: 4,
        name: "the label Bookmarks has the role bookmarks",
        apply: |conn| Box::pin(bookmarks_label_gets_its_role(conn)),
    },
];

/// Rung 4: the label *Bookmarks* an older build made as an ordinary
/// label is the one the app files a bookmark under, found by its role.
/// A store whose person removed or renamed it gets a new one at the
/// next open, as for any role.
async fn bookmarks_label_gets_its_role(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    sql!(
        "annotations.migrate.give_bookmarks_its_role",
        "UPDATE labels SET role = ? \
          WHERE role IS NULL AND parent_uuid IS NULL AND name = ? \
            AND EXISTS (SELECT 1 FROM once WHERE what = ?)"
    )
    .query()
    .bind(Role::Bookmarks.as_str())
    .bind(Role::Bookmarks.first_name())
    .bind(BOOKMARKS_MADE_ONCE)
    .execute(&mut *conn)
    .await
    .context("give the label Bookmarks its role")?;
    Ok(())
}

/// Rung 1: a document and each part of it are nodes, named
/// `datalib:node/<uuid>` like any other; `rules::retarget_retired_docs`
/// says what that does to each row.
async fn doc_targets_become_nodes(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let rows = all_rows_in(&mut *conn).await?;
    let plan = rules::retarget_retired_docs(rows).map_err(anyhow::Error::msg)?;
    for uuid in &plan.drop {
        delete_row(&mut *conn, uuid).await?;
    }
    for row in &plan.write {
        upsert_row(&mut *conn, row).await?;
    }
    Ok(())
}

/// Rung 2: a group and a step of the config are nodes, named
/// `datalib:node/<uuid>`. No such node held an annotation before, so
/// each row moves as it is.
async fn config_targets_become_nodes(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    for mut row in all_rows_in(&mut *conn).await? {
        let Some(node) = datalib_uri::retired_config_as_node(&row.target) else {
            continue;
        };
        row.target = node.map_err(anyhow::Error::msg)?;
        upsert_row(&mut *conn, &row).await?;
    }
    Ok(())
}

/// Rung 3: a person's own word is reviewed as it is made, in every store
/// an agent proposes to (`datalib_decision::Decision::manual`), and the
/// table's `CHECK` holds it to that. A row an older build wrote, or one
/// copied from the contacts store's labels, may have no review: it gets
/// one before the copy, which the `CHECK` would refuse it.
async fn review_manual_annotations(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    sql!(
        "annotations.migrate.review_manual_annotations",
        "UPDATE annotations SET reviewed_at_utc = decided_at_utc \
          WHERE decided_how = ? AND reviewed_at_utc IS NULL"
    )
    .query()
    .bind(DecidedHow::Manual.as_str())
    .execute(&mut *conn)
    .await
    .context("review the annotations a person made")?;
    doltlite_raw::copy_into_declared(conn, ANNOTATIONS_HOLDING_A_PERSON_REVIEWED, "annotations")
        .await
}

/// The `annotations` table as rung 3 writes it. Frozen here rather than
/// read from `schema.rs`, so a later rung starts from the shape this one
/// left.
const ANNOTATIONS_HOLDING_A_PERSON_REVIEWED: &str = "CREATE TABLE IF NOT EXISTS annotations (
    annotation_uuid TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    shown_as TEXT,
    label_uuid TEXT,
    value INTEGER,
    text TEXT,
    decided_how TEXT NOT NULL,
    agent TEXT,
    reason TEXT,
    confidence REAL,
    run TEXT,
    decided_at_utc TEXT NOT NULL,
    reviewed_at_utc TEXT,
    edited_at_utc TEXT,
    tz_offset TEXT NOT NULL,
    PRIMARY KEY (annotation_uuid),
    CHECK (decided_how <> 'manual' OR reviewed_at_utc IS NOT NULL)
)";

/// What an annotation says.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum AnnotationKind {
    /// The thing is under a label (or, with value 0, a person said it is not).
    Filing,
    /// One to five stars.
    Rating,
    /// Thumbs up (1) or down (-1).
    Pick,
    /// Text; a reply is a comment on a comment.
    Comment,
}

impl AnnotationKind {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// Whether a thing holds at most one of this kind (from one label,
    /// for a filing).
    pub fn one_per_thing(self) -> bool {
        !matches!(self, AnnotationKind::Comment)
    }
}

/// A label the app makes and finds by what it is for, never by its name,
/// as JMAP marks its special mailboxes: a person may rename it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum Role {
    /// A person or a sender is not spam: someone the person deals with,
    /// or a machine they want. *Hide this sender* files the sender out.
    Real,
    /// A problem a person has seen: it counts toward nothing
    /// (`README.md` §"Muting a problem").
    Muted,
    /// What a person keeps to come back to: the ☆ in a pane's header
    /// files what the pane shows here (`README.md` §"Bookmarks").
    Bookmarks,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }

    /// What the app calls the label it makes for this role.
    pub fn first_name(self) -> &'static str {
        match self {
            Role::Real => "Real",
            Role::Muted => "Muted problems",
            Role::Bookmarks => "Bookmarks",
        }
    }
}

/// What a person's own label, stars or comment is drawn with, so it is
/// told from a source's own: `ui/src/cards/annotations.ts` draws the same.
pub const MARK: &str = "\u{270a}";

/// What an older build recorded in `once` when it made the label
/// *Bookmarks*, which rung 4 reads.
const BOOKMARKS_MADE_ONCE: &str = "make the label Bookmarks";
const BOOKMARKS_COPIED_ONCE: &str = "copy the bookmarks store";

/// The uuid of the label for `role`, minted from its name by the one rule
/// (`docs/dev/entity_ids.md`), as the Library tree minted the contacts
/// app's labels, so the label `real` keeps the uuid links and pins to it
/// name. A label with no role gets a fresh uuid.
fn role_label_uuid(role: Role) -> String {
    datalib_id::Identity::mint(
        datalib_id::IdNamespace::Contacts,
        "datalib_contacts",
        None,
        "label",
        role.as_str().to_string(),
        None,
    )
    .uuid
}

/// What an annotation may be about, in the one spelling the store keeps:
/// any `datalib:` name or a handle's link, and a handle as Datalib stores
/// it (`email:…`), written as its link. `None` for anything else.
pub fn target_name(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if let Some(name) = datalib_uri::Name::parse(raw) {
        return Some(name.write());
    }
    datalib_handle::Handle::rebuild(raw).map(|h| datalib_uri::Name::Handle(h).write())
}

/// A label as a person or an agent may name it: trimmed, inner
/// whitespace one space, at most 64 characters, no control characters.
pub fn label_name(raw: &str) -> Option<String> {
    let label = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let ok =
        !label.is_empty() && label.chars().count() <= 64 && !label.chars().any(char::is_control);
    ok.then_some(label)
}

/// Why a change was refused: something the asker can fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// A label as the app lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Label {
    pub label_uuid: String,
    /// Its `datalib:node/<uuid>` name, what a link to it names.
    pub node: String,
    pub name: String,
    pub parent_uuid: Option<String>,
    pub role: Option<Role>,
    /// Its name and the names of the labels it is in, from the top.
    pub path: Vec<String>,
    /// How many things are filed directly under it.
    pub filed: usize,
    /// Whether labels lie inside it.
    pub has_labels: bool,
}

/// One annotation as the app answers it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Annotation {
    pub annotation_uuid: String,
    /// Its `datalib:annotation/<uuid>` name: what a reply is about.
    pub name: String,
    pub kind: AnnotationKind,
    pub target: String,
    /// What the target was called when this was said.
    pub shown_as: Option<String>,
    pub label_uuid: Option<String>,
    /// The label's path, from the top, for a filing.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub label_path: Vec<String>,
    /// What the app made the label for, for a filing under one it made
    /// (`real`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label_role: Option<Role>,
    pub value: Option<i64>,
    pub text: Option<String>,
    #[serde(flatten)]
    pub decision: Decision,
    pub edited_at_utc: Option<String>,
    /// An agent's, waiting for a person: a suggestion, which nothing else
    /// reads until Yes.
    pub awaiting: bool,
}

/// How a request names a label: by its uuid, by what the app made it
/// for, or by its name, which finds the one label called that (the one at
/// the top, where several are) and makes it at the top when there is none.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LabelRef {
    #[serde(default)]
    pub label_uuid: Option<String>,
    #[serde(default)]
    pub role: Option<Role>,
    #[serde(default)]
    pub label: Option<String>,
}

/// One agent's batch, sealed as one commit.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Proposals {
    pub agent: String,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub annotations: Vec<Proposed>,
}

/// An annotation an agent says should be there. A filing's `value` is 1
/// (in) unless the agent says a close call is out (0).
#[derive(Debug, Clone, Deserialize)]
pub struct Proposed {
    pub target: String,
    /// What the target is called, drawn for it once it is gone.
    #[serde(default)]
    pub shown_as: Option<String>,
    pub kind: AnnotationKind,
    #[serde(flatten)]
    pub label: LabelRef,
    #[serde(default)]
    pub value: Option<i64>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProposeOutcome {
    pub written: usize,
    pub already: usize,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    pub what: String,
    pub why: String,
}

/// The open store. Holds the file's writer lock for as long as it lives;
/// [`Store::close`] before dropping it.
pub struct Store {
    pool: SqlitePool,
}

impl Store {
    /// Opens the store of `data_root` as its writer. An open makes the
    /// label of each [`Role`] that has none, and the first one copies the
    /// bookmarks store an older build kept (`bookmarks.rs`).
    pub async fn open(data_root: &Path) -> Result<Self> {
        let pool =
            doltlite_raw::open_curated(&store_path(data_root), DDL, StoreKind::Annotations, LADDER)
                .await?;
        let store = Self { pool };
        if let Err(e) = store.settle_first_open(data_root).await {
            store.pool.close().await;
            return Err(e);
        }
        Ok(store)
    }

    pub async fn close(self) {
        self.pool.close().await;
    }

    async fn settle_first_open(&self, data_root: &Path) -> Result<()> {
        let (now, tz) = now();
        let mut made = Vec::new();
        for role in Role::VARIANTS {
            let labels = all_labels(&self.pool).await?;
            if labels.iter().all(|l| l.role != Some(*role)) {
                let name = free_name(&labels, role.first_name());
                insert_label(
                    &self.pool,
                    &LabelRow {
                        label_uuid: role_label_uuid(*role),
                        name: name.clone(),
                        parent_uuid: None,
                        role: Some(*role),
                        created_at_utc: now.clone(),
                        tz_offset: tz.clone(),
                    },
                )
                .await?;
                made.push(name);
            }
        }
        if !made.is_empty() {
            self.commit(&format!("annotations: make the label {}", made.join(", ")))
                .await?;
        }
        if !done_once(&self.pool, BOOKMARKS_COPIED_ONCE).await? {
            self.copy_bookmarks_store(data_root).await?;
        }
        Ok(())
    }

    async fn copy_bookmarks_store(&self, data_root: &Path) -> Result<()> {
        let path = datalib_home::store_path(data_root);
        let entries = match path.exists() {
            true => datalib_home::read_all(&path).await?,
            false => Vec::new(),
        };
        let labels = all_labels(&self.pool).await?;
        let bookmarks = labels
            .iter()
            .find(|l| l.role == Some(Role::Bookmarks))
            .context("the label with the role bookmarks, which this open made")?
            .label_uuid
            .clone();
        let filed = all_rows_in(&self.pool)
            .await?
            .into_iter()
            .filter(|r| r.kind == AnnotationKind::Filing)
            .filter_map(|r| Some((r.target, r.label_uuid?)))
            .collect();
        let plan = bookmarks::plan(&entries, &labels, &filed, &bookmarks)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("copy {}", path.display()))?;
        let (now, tz) = now();
        let mut tx = self.pool.begin().await?;
        for l in &plan.labels {
            insert_label(
                &mut *tx,
                &LabelRow {
                    label_uuid: l.label_uuid.clone(),
                    name: l.name.clone(),
                    parent_uuid: Some(l.parent_uuid.clone()),
                    role: None,
                    created_at_utc: now.clone(),
                    tz_offset: tz.clone(),
                },
            )
            .await?;
        }
        for f in &plan.filings {
            let slot = Slot::filing(&f.target, &f.label_uuid).shown(Some(&f.shown_as));
            upsert_row(&mut *tx, &slot.new_row(Some(1), None, &now, &tz)).await?;
        }
        let rows = plan.labels.len() + plan.filings.len();
        record_once(&mut *tx, BOOKMARKS_COPIED_ONCE, None, rows, &now, &tz).await?;
        tx.commit().await?;
        self.commit(&format!(
            "annotations: copy the bookmarks store, {} folders and {} links",
            plan.labels.len(),
            plan.filings.len()
        ))
        .await
    }

    async fn commit(&self, msg: &str) -> Result<()> {
        doltlite_raw::commit_run(&self.pool, msg).await?;
        Ok(())
    }

    // --- Labels ----------------------------------------------------------

    /// Every label, each with its path and how much is filed under it.
    pub async fn labels(&self) -> Result<Vec<Label>> {
        labels_in(&self.pool).await
    }

    pub async fn label(&self, label_uuid: &str) -> Result<Option<Label>> {
        Ok(self
            .labels()
            .await?
            .into_iter()
            .find(|l| l.label_uuid == label_uuid))
    }

    /// Makes a label called `name` inside `parent` (`None`: at the top),
    /// and returns its uuid.
    pub async fn make_label(
        &self,
        name: &str,
        parent: Option<&str>,
    ) -> Result<Result<String, Refused>> {
        let rows = all_labels(&self.pool).await?;
        let name = match checked_place(&rows, None, name, parent) {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let uuid = uuid::Uuid::new_v4().to_string();
        let (now, tz) = now();
        insert_label(
            &self.pool,
            &LabelRow {
                label_uuid: uuid.clone(),
                name: name.clone(),
                parent_uuid: parent.map(str::to_string),
                role: None,
                created_at_utc: now,
                tz_offset: tz,
            },
        )
        .await?;
        self.commit(&format!("annotations: make the label {name:?}"))
            .await?;
        Ok(Ok(uuid))
    }

    /// Renames a label; its uuid, and so every link, filing and pin
    /// naming it, stays.
    pub async fn rename_label(&self, uuid: &str, name: &str) -> Result<Result<(), Refused>> {
        let rows = all_labels(&self.pool).await?;
        let Some(held) = rows.iter().find(|r| r.label_uuid == uuid) else {
            return Ok(Err(no_label(uuid)));
        };
        let name = match checked_place(&rows, Some(uuid), name, held.parent_uuid.as_deref()) {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        sql!(
            "annotations.rename_label",
            "UPDATE labels SET name = ? WHERE label_uuid = ?"
        )
        .query()
        .bind(&name)
        .bind(uuid)
        .execute(&self.pool)
        .await
        .context("rename a label")?;
        self.commit(&format!(
            "annotations: rename the label {:?} to {name:?}",
            held.name
        ))
        .await?;
        Ok(Ok(()))
    }

    /// Moves a label inside `parent` (`None`: to the top). A label cannot
    /// go inside itself or a label inside it.
    pub async fn move_label(
        &self,
        uuid: &str,
        parent: Option<&str>,
    ) -> Result<Result<(), Refused>> {
        let rows = all_labels(&self.pool).await?;
        let Some(held) = rows.iter().find(|r| r.label_uuid == uuid) else {
            return Ok(Err(no_label(uuid)));
        };
        if let Err(why) = checked_place(&rows, Some(uuid), &held.name, parent) {
            return Ok(Err(why));
        }
        sql!(
            "annotations.move_label",
            "UPDATE labels SET parent_uuid = ? WHERE label_uuid = ?"
        )
        .query()
        .bind(parent)
        .bind(uuid)
        .execute(&self.pool)
        .await
        .context("move a label")?;
        self.commit(&format!("annotations: move the label {:?}", held.name))
            .await?;
        Ok(Ok(()))
    }

    /// Removes a label and every filing under it, never what was filed.
    /// A label the app made for a role stays, and so does one with labels
    /// inside it: move or remove those first.
    pub async fn remove_label(&self, uuid: &str) -> Result<Result<usize, Refused>> {
        let rows = all_labels(&self.pool).await?;
        let Some(held) = rows.iter().find(|r| r.label_uuid == uuid) else {
            return Ok(Err(no_label(uuid)));
        };
        if held.role.is_some() {
            return Ok(Err(Refused(format!(
                "{:?} is a label the app keeps; rename it if you like",
                held.name
            ))));
        }
        if rows.iter().any(|r| r.parent_uuid.as_deref() == Some(uuid)) {
            return Ok(Err(Refused(format!(
                "{:?} has labels inside it: move or remove those first",
                held.name
            ))));
        }
        let mut tx = self.pool.begin().await?;
        let gone = sql!(
            "annotations.remove_filings_under_label",
            "DELETE FROM annotations WHERE label_uuid = ?"
        )
        .query()
        .bind(uuid)
        .execute(&mut *tx)
        .await
        .context("remove a label's filings")?
        .rows_affected();
        sql!(
            "annotations.remove_label",
            "DELETE FROM labels WHERE label_uuid = ?"
        )
        .query()
        .bind(uuid)
        .execute(&mut *tx)
        .await
        .context("remove a label")?;
        tx.commit().await?;
        self.commit(&format!("annotations: remove the label {:?}", held.name))
            .await?;
        Ok(Ok(gone as usize))
    }

    /// The label a request names, and whether it was made now: at the
    /// top, when the request names one by a name no label has. One made
    /// now is in the next commit, whatever else the call writes.
    async fn resolve_label(&self, by: &LabelRef) -> Result<Result<(LabelRow, bool), Refused>> {
        let rows = all_labels(&self.pool).await?;
        match pick_label(&rows, by) {
            Picked::Found(row) => Ok(Ok((row, false))),
            Picked::Refused(why) => Ok(Err(why)),
            Picked::Make(name) => {
                let (now, tz) = now();
                let row = LabelRow {
                    label_uuid: uuid::Uuid::new_v4().to_string(),
                    name,
                    parent_uuid: None,
                    role: None,
                    created_at_utc: now,
                    tz_offset: tz,
                };
                insert_label(&self.pool, &row).await?;
                Ok(Ok((row, true)))
            }
        }
    }

    // --- A person's word -------------------------------------------------

    /// Files each target under the label in (`Some(true)`), out
    /// (`Some(false)`), or neither again (`None`, which removes the
    /// filing, an agent's included). `shown_as` is what each target is
    /// called, in their order, or empty. Returns how many changed.
    pub async fn file(
        &self,
        targets: &[String],
        label: &LabelRef,
        applies: Option<bool>,
        shown_as: &[Option<&str>],
    ) -> Result<Result<usize, Refused>> {
        let targets = match checked_targets(targets) {
            Ok(t) => t,
            Err(why) => return Ok(Err(why)),
        };
        let (label, made) = match self.resolve_label(label).await? {
            Ok(l) => l,
            Err(why) => return Ok(Err(why)),
        };
        let value = applies.map(i64::from);
        let mut changed = 0;
        for (i, t) in targets.iter().enumerate() {
            let shown_as = shown_as.get(i).copied().flatten();
            let slot = Slot::filing(t, &label.label_uuid).shown(shown_as);
            if self.person_sets(&slot, value).await? {
                changed += 1;
            }
        }
        if changed > 0 || made {
            let what = match applies {
                Some(true) => "file",
                Some(false) => "file out",
                None => "unfile",
            };
            self.commit(&format!(
                "annotations: {what} {changed} under {:?}",
                label.name
            ))
            .await?;
        }
        Ok(Ok(changed))
    }

    /// Gives each target `stars` (1 to 5), or takes its rating off (`None`).
    pub async fn rate(
        &self,
        targets: &[String],
        stars: Option<i64>,
        shown_as: &[Option<&str>],
    ) -> Result<Result<usize, Refused>> {
        self.set_one(targets, AnnotationKind::Rating, stars, shown_as)
            .await
    }

    /// Gives each target thumbs up (1) or down (-1), or takes it off (`None`).
    pub async fn pick(
        &self,
        targets: &[String],
        pick: Option<i64>,
        shown_as: &[Option<&str>],
    ) -> Result<Result<usize, Refused>> {
        self.set_one(targets, AnnotationKind::Pick, pick, shown_as)
            .await
    }

    async fn set_one(
        &self,
        targets: &[String],
        kind: AnnotationKind,
        value: Option<i64>,
        shown_as: &[Option<&str>],
    ) -> Result<Result<usize, Refused>> {
        if let Some(v) = value {
            if let Err(why) = rules::check_value(kind, v) {
                return Ok(Err(Refused(why)));
            }
        }
        let targets = match checked_targets(targets) {
            Ok(t) => t,
            Err(why) => return Ok(Err(why)),
        };
        let mut changed = 0;
        for (i, t) in targets.iter().enumerate() {
            let slot = Slot::one(t, kind).shown(shown_as.get(i).copied().flatten());
            if self.person_sets(&slot, value).await? {
                changed += 1;
            }
        }
        if changed > 0 {
            let said = value.map_or("nothing".to_string(), |v| v.to_string());
            self.commit(&format!(
                "annotations: {} {changed} as {said}",
                kind.as_str()
            ))
            .await?;
        }
        Ok(Ok(changed))
    }

    /// A person's value in one slot; `None` removes what is there.
    async fn person_sets(&self, slot: &Slot<'_>, value: Option<i64>) -> Result<bool> {
        let stored = slot_row(&self.pool, slot).await?;
        let (now, tz) = now();
        match (stored, value) {
            (None, None) => Ok(false),
            (Some(row), None) => {
                delete_row(&self.pool, &row.annotation_uuid).await?;
                Ok(true)
            }
            (Some(row), Some(v)) => {
                if Held::of(&row).settled && row.value == Some(v) {
                    return Ok(false);
                }
                let after = AnnotationRow {
                    shown_as: slot.shown_as.map(str::to_string).or(row.shown_as.clone()),
                    ..rules::person_says(&row, v, &now, &tz)
                };
                upsert_row(&self.pool, &after).await?;
                Ok(true)
            }
            (None, Some(v)) => {
                upsert_row(&self.pool, &slot.new_row(Some(v), None, &now, &tz)).await?;
                Ok(true)
            }
        }
    }

    /// A person's comment on `target` (a reply, when the target is an
    /// annotation's name), and its uuid.
    pub async fn comment(
        &self,
        target: &str,
        text: &str,
        shown_as: Option<&str>,
    ) -> Result<Result<String, Refused>> {
        let Some(target) = target_name(target) else {
            return Ok(Err(not_a_target(target)));
        };
        let Some(text) = rules::check_comment(text) else {
            return Ok(Err(Refused(format!(
                "a comment is some text, at most {} characters",
                rules::MAX_COMMENT
            ))));
        };
        let (now, tz) = now();
        let row = Slot::one(&target, AnnotationKind::Comment)
            .shown(shown_as)
            .new_row(None, Some(text), &now, &tz);
        upsert_row(&self.pool, &row).await?;
        self.commit(&format!("annotations: comment on {target}"))
            .await?;
        Ok(Ok(row.annotation_uuid))
    }

    /// Changes a comment's text. An agent's comment a person edits is the
    /// person's.
    pub async fn edit_comment(&self, uuid: &str, text: &str) -> Result<Result<(), Refused>> {
        let Some(row) = row_by_uuid(&self.pool, uuid).await? else {
            return Ok(Err(no_annotation(uuid)));
        };
        if row.kind != AnnotationKind::Comment {
            return Ok(Err(Refused(format!(
                "{uuid} is a {}, not a comment",
                row.kind.as_str()
            ))));
        }
        let Some(text) = rules::check_comment(text) else {
            return Ok(Err(Refused("a comment is some text".to_string())));
        };
        let (now, tz) = now();
        let after = AnnotationRow {
            text: Some(text),
            decision: Decision {
                decided_how: DecidedHow::Manual,
                reviewed_at_utc: Some(now.clone()),
                ..row.decision
            },
            edited_at_utc: Some(now),
            tz_offset: tz,
            ..row
        };
        upsert_row(&self.pool, &after).await?;
        self.commit(&format!("annotations: edit a comment on {}", after.target))
            .await?;
        Ok(Ok(()))
    }

    /// Removes one annotation, whoever made it.
    pub async fn remove(&self, uuid: &str) -> Result<Result<(), Refused>> {
        let Some(row) = row_by_uuid(&self.pool, uuid).await? else {
            return Ok(Err(no_annotation(uuid)));
        };
        delete_row(&self.pool, uuid).await?;
        self.commit(&format!(
            "annotations: remove a {} on {}",
            row.kind.as_str(),
            row.target
        ))
        .await?;
        Ok(Ok(()))
    }

    // --- Agents ----------------------------------------------------------

    /// An agent's batch, one commit. Each annotation is written if the
    /// rules (`rules::plan_agent`) let it, and skipped, saying why, if not.
    pub async fn propose(&self, p: &Proposals) -> Result<Result<ProposeOutcome, Refused>> {
        let agent = p.agent.trim();
        if agent.is_empty() {
            return Ok(Err(Refused("an agent names itself in `agent`".into())));
        }
        let mut out = ProposeOutcome::default();
        let mut made_labels = false;
        let (now, tz) = now();
        for a in &p.annotations {
            let what = format!("{} on {}", a.kind.as_str(), a.target);
            let skip = |why: String| Skipped {
                what: what.clone(),
                why,
            };
            let Some(target) = target_name(&a.target) else {
                out.skipped.push(skip(not_a_target(&a.target).0));
                continue;
            };
            if let Some(c) = a.confidence.filter(|c| !(0.0..=1.0).contains(c)) {
                out.skipped
                    .push(skip(format!("a confidence is 0 to 1, not {c}")));
                continue;
            }
            let (slot_label, value, text) = match a.kind {
                AnnotationKind::Comment => match a.text.as_deref().and_then(rules::check_comment) {
                    Some(text) => (None, None, Some(text)),
                    None => {
                        out.skipped.push(skip("a comment needs `text`".into()));
                        continue;
                    }
                },
                kind => {
                    let value = match (kind, a.value) {
                        (AnnotationKind::Filing, None) => 1,
                        (_, Some(v)) => v,
                        (_, None) => {
                            out.skipped.push(skip("give a `value`".into()));
                            continue;
                        }
                    };
                    if let Err(why) = rules::check_value(kind, value) {
                        out.skipped.push(skip(why));
                        continue;
                    }
                    let label = if kind == AnnotationKind::Filing {
                        match self.resolve_label(&a.label).await? {
                            Ok((l, made)) => {
                                made_labels |= made;
                                Some(l.label_uuid)
                            }
                            Err(why) => {
                                out.skipped.push(skip(why.0));
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    (label, Some(value), None)
                }
            };
            let slot = Slot {
                target: &target,
                kind: a.kind,
                label_uuid: slot_label.as_deref(),
                shown_as: a.shown_as.as_deref(),
            };
            let stored = if a.kind.one_per_thing() {
                slot_row(&self.pool, &slot).await?
            } else {
                None
            };
            let plan = match value {
                Some(v) => rules::plan_agent(stored.as_ref().map(Held::of), v),
                None => AgentPlan::Write,
            };
            match plan {
                AgentPlan::Already => out.already += 1,
                AgentPlan::Refused(why) => out.skipped.push(skip(why)),
                AgentPlan::Write => {
                    let fresh = slot.new_row(value, text, &now, &tz);
                    let row = AnnotationRow {
                        annotation_uuid: stored
                            .map(|s| s.annotation_uuid)
                            .unwrap_or(fresh.annotation_uuid),
                        decision: Decision {
                            decided_how: DecidedHow::Agent,
                            agent: Some(agent.to_string()),
                            reason: a.reason.clone(),
                            confidence: a.confidence,
                            run: p.run.clone(),
                            reviewed_at_utc: None,
                            ..fresh.decision
                        },
                        ..fresh
                    };
                    upsert_row(&self.pool, &row).await?;
                    out.written += 1;
                }
            }
        }
        if out.written > 0 || made_labels {
            let run = p
                .run
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            self.commit(&format!(
                "annotations: {agent}{run} suggested {}",
                out.written
            ))
            .await?;
        }
        Ok(Ok(out))
    }

    /// A person says Yes to each of an agent's annotations (`agree`), or
    /// No. Returns how many it settled.
    pub async fn review(&self, uuids: &[String], agree: bool) -> Result<Result<usize, Refused>> {
        let (now, tz) = now();
        let mut done = 0;
        for uuid in uuids {
            let Some(row) = row_by_uuid(&self.pool, uuid).await? else {
                return Ok(Err(no_annotation(uuid)));
            };
            if !row.awaiting() {
                continue;
            }
            if agree {
                upsert_row(
                    &self.pool,
                    &AnnotationRow {
                        decision: Decision {
                            reviewed_at_utc: Some(now.clone()),
                            ..row.decision
                        },
                        ..row
                    },
                )
                .await?;
            } else {
                match rules::on_no(row.kind, row.value) {
                    OnNo::Remove => delete_row(&self.pool, uuid).await?,
                    OnNo::Keep(value) => {
                        upsert_row(
                            &self.pool,
                            &AnnotationRow {
                                value,
                                decision: Decision {
                                    decided_how: DecidedHow::Manual,
                                    decided_at_utc: now.clone(),
                                    reviewed_at_utc: Some(now.clone()),
                                    ..row.decision
                                },
                                tz_offset: tz.clone(),
                                ..row
                            },
                        )
                        .await?
                    }
                }
            }
            done += 1;
        }
        if done > 0 {
            let what = if agree { "confirm" } else { "turn down" };
            self.commit(&format!("annotations: {what} {done} of an agent's"))
                .await?;
        }
        Ok(Ok(done))
    }

    // --- Reads -----------------------------------------------------------

    /// Everything said about each target, settled or waiting.
    pub async fn about(&self, targets: &[String]) -> Result<Vec<Annotation>> {
        about_in(&self.pool, targets).await
    }

    /// What is filed directly under a label, in, settled.
    pub async fn filed_under(&self, label_uuid: &str) -> Result<Vec<Annotation>> {
        filed_under_in(&self.pool, label_uuid).await
    }

    /// Every agent's annotation waiting for a person, least sure first.
    pub async fn suggestions(&self) -> Result<Vec<Annotation>> {
        suggestions_in(&self.pool).await
    }

    /// Everything a person has said, or said Yes to.
    pub async fn said(&self) -> Result<read::Said> {
        Ok(read::Said {
            rows: all_rows_in(&self.pool)
                .await?
                .into_iter()
                .filter(|r| !r.awaiting())
                .collect(),
            labels: all_labels(&self.pool).await?,
        })
    }

    /// The newest annotations, settled, newest first.
    pub async fn recent(&self, limit: u32) -> Result<Vec<Annotation>> {
        recent_in(&self.pool, limit).await
    }
}

/// Where one annotation goes: a thing holds one filing per label, one
/// rating and one pick; comments as many as are written.
pub(crate) struct Slot<'a> {
    pub target: &'a str,
    pub kind: AnnotationKind,
    pub label_uuid: Option<&'a str>,
    /// What the target is called, for a row this writes.
    pub shown_as: Option<&'a str>,
}

impl<'a> Slot<'a> {
    fn filing(target: &'a str, label_uuid: &'a str) -> Self {
        Slot {
            target,
            kind: AnnotationKind::Filing,
            label_uuid: Some(label_uuid),
            shown_as: None,
        }
    }

    fn one(target: &'a str, kind: AnnotationKind) -> Self {
        Slot {
            target,
            kind,
            label_uuid: None,
            shown_as: None,
        }
    }

    fn shown(self, shown_as: Option<&'a str>) -> Self {
        Slot { shown_as, ..self }
    }

    /// A person's new row in this slot.
    pub(crate) fn new_row(
        &self,
        value: Option<i64>,
        text: Option<String>,
        now: &str,
        tz: &str,
    ) -> AnnotationRow {
        AnnotationRow {
            annotation_uuid: uuid::Uuid::new_v4().to_string(),
            kind: self.kind,
            target: self.target.to_string(),
            shown_as: self.shown_as.map(str::to_string),
            label_uuid: self.label_uuid.map(str::to_string),
            value,
            text,
            decision: Decision::manual(now),
            edited_at_utc: None,
            tz_offset: tz.to_string(),
        }
    }
}

impl AnnotationRow {
    fn awaiting(&self) -> bool {
        self.decision.awaiting()
    }
}

fn now() -> (String, String) {
    IsoOffsetTimestamp::now_local().to_utc_and_offset()
}

fn no_label(uuid: &str) -> Refused {
    Refused(format!("the Annotations app has no label {uuid}"))
}

fn no_annotation(uuid: &str) -> Refused {
    Refused(format!("the Annotations app has no annotation {uuid}"))
}

fn not_a_target(raw: &str) -> Refused {
    Refused(format!(
        "{raw:?} names nothing an annotation can be about: give a `datalib:` name \
         (datalib:contact/<uuid>, datalib:node/<uuid>, …), a handle's link (mailto:…) or a \
         handle as Datalib writes it (email:…)"
    ))
}

/// `first`, or `first 2`, … where a person's own label at the top is
/// called that already.
fn free_name(rows: &[LabelRow], first: &str) -> String {
    std::iter::once(first.to_string())
        .chain((2..).map(|n| format!("{first} {n}")))
        .find(|name| checked_place(rows, None, name, None).is_ok())
        .expect("one of endlessly many names is free")
}

fn checked_targets(raw: &[String]) -> Result<Vec<String>, Refused> {
    if raw.is_empty() {
        return Err(Refused("name at least one target".into()));
    }
    raw.iter()
        .map(|t| target_name(t).ok_or_else(|| not_a_target(t)))
        .collect()
}

/// `name` normalized, once `parent` is a label (or the top), no sibling
/// there is called it whatever the case, and, for a label that is
/// already there (`moving`), `parent` is not it or inside it.
fn checked_place(
    rows: &[LabelRow],
    moving: Option<&str>,
    name: &str,
    parent: Option<&str>,
) -> Result<String, Refused> {
    let Some(name) = label_name(name) else {
        return Err(Refused(format!(
            "{name:?} is not a label: give a word or a short phrase, at most 64 characters"
        )));
    };
    if let Some(parent) = parent {
        if !rows.iter().any(|r| r.label_uuid == parent) {
            return Err(no_label(parent));
        }
        let mut up = Some(parent.to_string());
        while let Some(at) = up {
            if Some(at.as_str()) == moving {
                return Err(Refused(format!(
                    "{name:?} cannot go inside itself or a label inside it"
                )));
            }
            up = rows
                .iter()
                .find(|r| r.label_uuid == at)
                .and_then(|r| r.parent_uuid.clone());
        }
    }
    let taken = rows.iter().any(|r| {
        r.parent_uuid.as_deref() == parent
            && Some(r.label_uuid.as_str()) != moving
            && r.name.to_lowercase() == name.to_lowercase()
    });
    if taken {
        return Err(Refused(format!("a label there is already called {name:?}")));
    }
    Ok(name)
}

enum Picked {
    Found(LabelRow),
    Make(String),
    Refused(Refused),
}

fn pick_label(rows: &[LabelRow], by: &LabelRef) -> Picked {
    if let Some(uuid) = &by.label_uuid {
        return match rows.iter().find(|r| &r.label_uuid == uuid) {
            Some(r) => Picked::Found(r.clone()),
            None => Picked::Refused(no_label(uuid)),
        };
    }
    if let Some(role) = by.role {
        return match rows.iter().find(|r| r.role == Some(role)) {
            Some(r) => Picked::Found(r.clone()),
            None => Picked::Refused(Refused(format!("no label has the role {}", role.as_str()))),
        };
    }
    let Some(raw) = &by.label else {
        return Picked::Refused(Refused(
            "name the label: `label_uuid`, `role` or `label`".into(),
        ));
    };
    let Some(name) = label_name(raw) else {
        return Picked::Refused(Refused(format!("{raw:?} is not a label")));
    };
    let called: Vec<&LabelRow> = rows
        .iter()
        .filter(|r| r.name.to_lowercase() == name.to_lowercase())
        .collect();
    match called.as_slice() {
        [] => Picked::Make(name),
        [one] => Picked::Found((*one).clone()),
        several => match several.iter().find(|r| r.parent_uuid.is_none()) {
            Some(top) => Picked::Found((*top).clone()),
            None => Picked::Refused(Refused(format!(
                "{name:?} names several labels; give its `label_uuid`"
            ))),
        },
    }
}

// --- SQL, over any open of the store --------------------------------------

pub(crate) async fn all_labels(pool: &SqlitePool) -> Result<Vec<LabelRow>> {
    let rows = sql!(
        "annotations.list_labels",
        "SELECT label_uuid, name, parent_uuid, role, created_at_utc, tz_offset FROM labels"
    )
    .query()
    .fetch_all(pool)
    .await
    .context("read the labels")?;
    rows.iter()
        .map(|r| {
            let role: Option<String> = r.try_get("role")?;
            Ok(LabelRow {
                label_uuid: r.try_get("label_uuid")?,
                name: r.try_get("name")?,
                parent_uuid: r.try_get("parent_uuid")?,
                role: role.as_deref().and_then(Role::parse),
                created_at_utc: r.try_get("created_at_utc")?,
                tz_offset: r.try_get("tz_offset")?,
            })
        })
        .collect()
}

/// Whether the first open did `what` already (`schema::once`).
pub(crate) async fn done_once(pool: &SqlitePool, what: &str) -> Result<bool> {
    let done: Option<String> = sql!(
        "annotations.find_once",
        "SELECT what FROM once WHERE what = ?"
    )
    .query_scalar()
    .bind(what)
    .fetch_optional(pool)
    .await
    .context("read what the store did once")?;
    Ok(done.is_some())
}

pub(crate) async fn record_once(
    conn: impl sqlx::SqliteExecutor<'_>,
    what: &str,
    commit: Option<&str>,
    rows: usize,
    now: &str,
    tz: &str,
) -> Result<()> {
    sql!(
        "annotations.record_once",
        "INSERT INTO once (what, commit_hash, rows, done_at_utc, tz_offset) VALUES (?, ?, ?, ?, ?)"
    )
    .query()
    .bind(what)
    .bind(commit)
    .bind(rows as i64)
    .bind(now)
    .bind(tz)
    .execute(conn)
    .await
    .context("record what the store did once")?;
    Ok(())
}

pub(crate) async fn insert_label(
    conn: impl sqlx::SqliteExecutor<'_>,
    row: &LabelRow,
) -> Result<()> {
    sql!(
        "annotations.insert_label",
        "INSERT INTO labels (label_uuid, name, parent_uuid, role, created_at_utc, tz_offset) \
         VALUES (?, ?, ?, ?, ?, ?)"
    )
    .query()
    .bind(&row.label_uuid)
    .bind(&row.name)
    .bind(&row.parent_uuid)
    .bind(row.role.map(Role::as_str))
    .bind(&row.created_at_utc)
    .bind(&row.tz_offset)
    .execute(conn)
    .await
    .context("add a label")?;
    Ok(())
}

/// Each label's path from the top, by uuid.
fn paths(rows: &[LabelRow]) -> HashMap<String, Vec<String>> {
    let by_uuid: HashMap<&str, &LabelRow> =
        rows.iter().map(|r| (r.label_uuid.as_str(), r)).collect();
    rows.iter()
        .map(|r| {
            let mut path = vec![r.name.clone()];
            let mut seen = vec![r.label_uuid.as_str()];
            let mut up = r.parent_uuid.as_deref();
            while let Some(p) = up.filter(|p| !seen.contains(p)) {
                let Some(parent) = by_uuid.get(p) else { break };
                path.push(parent.name.clone());
                seen.push(p);
                up = parent.parent_uuid.as_deref();
            }
            path.reverse();
            (r.label_uuid.clone(), path)
        })
        .collect()
}

pub(crate) async fn labels_in(pool: &SqlitePool) -> Result<Vec<Label>> {
    let rows = all_labels(pool).await?;
    let counts: HashMap<String, i64> = sql!(
        "annotations.count_filings_by_label",
        concat!(
            "SELECT label_uuid, COUNT(*) FROM annotations INDEXED BY annotations_by_label \
              WHERE label_uuid IS NOT NULL AND value = 1 AND ",
            settled_sql!(),
            " GROUP BY label_uuid"
        )
    )
    .query_as::<(String, i64)>()
    .fetch_all(pool)
    .await
    .context("count the filings")?
    .into_iter()
    .collect();
    let paths = paths(&rows);
    let mut out: Vec<Label> = rows
        .iter()
        .map(|r| Label {
            label_uuid: r.label_uuid.clone(),
            node: datalib_uri::Name::node(&r.label_uuid).write(),
            name: r.name.clone(),
            parent_uuid: r.parent_uuid.clone(),
            role: r.role,
            path: paths.get(&r.label_uuid).cloned().unwrap_or_default(),
            filed: counts.get(&r.label_uuid).copied().unwrap_or(0) as usize,
            has_labels: rows
                .iter()
                .any(|c| c.parent_uuid.as_deref() == Some(r.label_uuid.as_str())),
        })
        .collect();
    out.sort_by(|a, b| by_path(&a.path, &b.path));
    Ok(out)
}

fn by_path(a: &[String], b: &[String]) -> std::cmp::Ordering {
    let low = |p: &[String]| p.iter().map(|s| s.to_lowercase()).collect::<Vec<_>>();
    low(a).cmp(&low(b)).then_with(|| a.cmp(b))
}

fn row_of(r: &sqlx::sqlite::SqliteRow) -> Result<AnnotationRow> {
    let kind: String = r.try_get("kind")?;
    Ok(AnnotationRow {
        annotation_uuid: r.try_get("annotation_uuid")?,
        kind: AnnotationKind::parse(&kind)
            .with_context(|| format!("an annotation of a kind this build does not know: {kind}"))?,
        target: r.try_get("target")?,
        shown_as: r.try_get("shown_as")?,
        label_uuid: r.try_get("label_uuid")?,
        value: r.try_get("value")?,
        text: r.try_get("text")?,
        decision: Decision::read(r)?,
        edited_at_utc: r.try_get("edited_at_utc")?,
        tz_offset: r.try_get("tz_offset")?,
    })
}

async fn row_by_uuid(pool: &SqlitePool, uuid: &str) -> Result<Option<AnnotationRow>> {
    sql!(
        "annotations.read_annotation",
        "SELECT annotation_uuid, kind, target, shown_as, label_uuid, value, text, decided_how, agent, \
                reason, confidence, run, decided_at_utc, reviewed_at_utc, edited_at_utc, \
                tz_offset \
           FROM annotations WHERE annotation_uuid = ?"
    )
    .query()
    .bind(uuid)
    .fetch_optional(pool)
    .await
    .context("read an annotation")?
    .as_ref()
    .map(row_of)
    .transpose()
}

async fn slot_row(pool: &SqlitePool, slot: &Slot<'_>) -> Result<Option<AnnotationRow>> {
    let rows = sql!(
        "annotations.list_annotations_of_target_and_kind",
        "SELECT annotation_uuid, kind, target, shown_as, label_uuid, value, text, decided_how, agent, \
                reason, confidence, run, decided_at_utc, reviewed_at_utc, edited_at_utc, \
                tz_offset \
           FROM annotations INDEXED BY annotations_by_target WHERE target = ? AND kind = ?"
    )
    .query()
    .bind(slot.target)
    .bind(slot.kind.as_str())
    .fetch_all(pool)
    .await
    .context("read what a thing holds")?;
    for r in &rows {
        let row = row_of(r)?;
        if row.label_uuid.as_deref() == slot.label_uuid {
            return Ok(Some(row));
        }
    }
    Ok(None)
}

pub(crate) async fn upsert_row(
    conn: impl sqlx::SqliteExecutor<'_>,
    row: &AnnotationRow,
) -> Result<()> {
    sql!(
        "annotations.upsert_annotation",
        "INSERT OR REPLACE INTO annotations (annotation_uuid, kind, target, shown_as, label_uuid, \
              value, text, decided_how, agent, reason, confidence, run, decided_at_utc, \
              reviewed_at_utc, edited_at_utc, tz_offset) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .query()
    .bind(&row.annotation_uuid)
    .bind(row.kind.as_str())
    .bind(&row.target)
    .bind(&row.shown_as)
    .bind(&row.label_uuid)
    .bind(row.value)
    .bind(&row.text)
    .bind(row.decision.decided_how.as_str())
    .bind(&row.decision.agent)
    .bind(&row.decision.reason)
    .bind(row.decision.confidence)
    .bind(&row.decision.run)
    .bind(&row.decision.decided_at_utc)
    .bind(&row.decision.reviewed_at_utc)
    .bind(&row.edited_at_utc)
    .bind(&row.tz_offset)
    .execute(conn)
    .await
    .context("write an annotation")?;
    Ok(())
}

async fn delete_row(conn: impl sqlx::SqliteExecutor<'_>, uuid: &str) -> Result<()> {
    sql!(
        "annotations.remove_annotation",
        "DELETE FROM annotations WHERE annotation_uuid = ?"
    )
    .query()
    .bind(uuid)
    .execute(conn)
    .await
    .context("remove an annotation")?;
    Ok(())
}

/// Stored rows as the app answers them, with each filing's label path.
fn answered(rows: Vec<AnnotationRow>, labels: &[LabelRow]) -> Vec<Annotation> {
    let paths = paths(labels);
    let roles: HashMap<&str, Role> = labels
        .iter()
        .filter_map(|l| Some((l.label_uuid.as_str(), l.role?)))
        .collect();
    rows.into_iter()
        .map(|r| {
            let awaiting = r.awaiting();
            Annotation {
                name: datalib_uri::Name::Annotation {
                    id: r.annotation_uuid.clone(),
                }
                .write(),
                label_path: r
                    .label_uuid
                    .as_ref()
                    .and_then(|l| paths.get(l).cloned())
                    .unwrap_or_default(),
                label_role: r.label_uuid.as_deref().and_then(|l| roles.get(l).copied()),
                annotation_uuid: r.annotation_uuid,
                kind: r.kind,
                target: r.target,
                shown_as: r.shown_as,
                label_uuid: r.label_uuid,
                value: r.value,
                text: r.text,
                decision: r.decision,
                edited_at_utc: r.edited_at_utc,
                awaiting,
            }
        })
        .collect()
}

fn rows_of(rows: Vec<sqlx::sqlite::SqliteRow>) -> Result<Vec<AnnotationRow>> {
    rows.iter().map(row_of).collect()
}

pub(crate) async fn about_in(pool: &SqlitePool, targets: &[String]) -> Result<Vec<Annotation>> {
    let wanted: Vec<String> = targets.iter().filter_map(|t| target_name(t)).collect();
    let rows = sql!(
        "annotations.list_annotations_of_targets",
        "SELECT annotation_uuid, kind, target, shown_as, label_uuid, value, text, decided_how, agent, \
                reason, confidence, run, decided_at_utc, reviewed_at_utc, edited_at_utc, \
                tz_offset \
           FROM annotations INDEXED BY annotations_by_target \
          WHERE target IN (SELECT value FROM json_each(?)) \
          ORDER BY decided_at_utc, annotation_uuid"
    )
    .query()
    .bind(serde_json::Value::from(wanted).to_string())
    .fetch_all(pool)
    .await
    .context("read what is said about things")?;
    let mut rows = rows_of(rows)?;
    rows.sort_by(|a, b| {
        (&a.target, a.kind, &a.decision.decided_at_utc).cmp(&(
            &b.target,
            b.kind,
            &b.decision.decided_at_utc,
        ))
    });
    Ok(answered(rows, &all_labels(pool).await?))
}

pub(crate) async fn filed_under_in(pool: &SqlitePool, label_uuid: &str) -> Result<Vec<Annotation>> {
    let rows = filings_under_in(pool, label_uuid).await?;
    Ok(answered(rows, &all_labels(pool).await?))
}

/// The settled filings directly under a label, in.
pub(crate) async fn filings_under_in(
    pool: &SqlitePool,
    label_uuid: &str,
) -> Result<Vec<AnnotationRow>> {
    let rows = sql!(
        "annotations.list_filings_under_label",
        "SELECT annotation_uuid, kind, target, shown_as, label_uuid, value, text, decided_how, agent, \
                reason, confidence, run, decided_at_utc, reviewed_at_utc, edited_at_utc, \
                tz_offset \
           FROM annotations INDEXED BY annotations_by_label \
          WHERE label_uuid = ? AND value = 1 \
          ORDER BY target"
    )
    .query()
    .bind(label_uuid)
    .fetch_all(pool)
    .await
    .context("list what is filed under a label")?;
    Ok(rows_of(rows)?
        .into_iter()
        .filter(|r| !r.awaiting())
        .collect())
}

/// Every row, as stored: what a search reads beside the index, and what
/// the suggestions and the newest are cut from. A person's annotations
/// are thousands, not millions.
pub(crate) async fn all_rows_in(conn: impl sqlx::SqliteExecutor<'_>) -> Result<Vec<AnnotationRow>> {
    let rows = sql!(
        "annotations.list_all_annotations",
        "SELECT annotation_uuid, kind, target, shown_as, label_uuid, value, text, decided_how, agent, \
                reason, confidence, run, decided_at_utc, reviewed_at_utc, edited_at_utc, \
                tz_offset \
           FROM annotations"
    )
    .query()
    .fetch_all(conn)
    .await
    .context("read the annotations")?;
    rows_of(rows)
}

pub(crate) async fn suggestions_in(pool: &SqlitePool) -> Result<Vec<Annotation>> {
    let mut rows: Vec<AnnotationRow> = all_rows_in(pool)
        .await?
        .into_iter()
        .filter(AnnotationRow::awaiting)
        .collect();
    rows.sort_by(
        |a, b| match (a.decision.confidence, b.decision.confidence) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.target.cmp(&b.target),
        },
    );
    Ok(answered(rows, &all_labels(pool).await?))
}

pub(crate) async fn recent_in(pool: &SqlitePool, limit: u32) -> Result<Vec<Annotation>> {
    let mut rows: Vec<AnnotationRow> = all_rows_in(pool)
        .await?
        .into_iter()
        .filter(|r| !r.awaiting())
        .collect();
    rows.sort_by(|a, b| {
        let at = |r: &AnnotationRow| {
            r.edited_at_utc
                .clone()
                .unwrap_or(r.decision.decided_at_utc.clone())
        };
        at(b).cmp(&at(a))
    });
    rows.truncate(limit as usize);
    Ok(answered(rows, &all_labels(pool).await?))
}

/// Settled filings by label: what each label holds, in or out.
pub(crate) fn filings_by_label(rows: &[AnnotationRow]) -> BTreeMap<&str, Vec<&AnnotationRow>> {
    let mut out: BTreeMap<&str, Vec<&AnnotationRow>> = BTreeMap::new();
    for r in rows
        .iter()
        .filter(|r| r.kind == AnnotationKind::Filing && !r.awaiting())
    {
        if let Some(l) = &r.label_uuid {
            out.entry(l.as_str()).or_default().push(r);
        }
    }
    out
}

#[cfg(test)]
mod tests;
