//! Agents propose, a person decides: links and contacts an agent made,
//! and the links a person turned down. An agent's word waits for a person
//! to confirm it; a person's stands, and no agent may change it.
//! `docs/dev/contacts.md` §"Agents propose, a person decides". Labels on
//! people and senders are the Annotations app's (`datalib_annotations`).

use std::collections::{BTreeSet, HashMap};

use anyhow::{bail, Context, Result};
use datalib_decided_how::{settled, settled_sql};
use datalib_handle::Handle;
use datalib_time::IsoOffsetTimestamp;
use serde::{Deserialize, Serialize};
use sqlx::Row;

use crate::schema::not_linked::NotLinkedRow;
use crate::{
    any_holders, contact_subject, insert_contact, insert_handle, plan_link, DecidedHow, HandleFrom,
    LinkPlan, Maker, Store, WhenHeld,
};
use datalib_sql::sql;

/// One batch from one agent, sealed as one commit. `run` names the
/// agent's run, so its proposals can be told from another run's.
/// `handles`, a sender's own labels, is read only to refuse a batch that
/// still carries labels ([`LABELS_MOVED`]).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Proposals {
    pub agent: String,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub contacts: Vec<ProposedContact>,
    #[serde(default)]
    pub handles: Vec<serde::de::IgnoredAny>,
}

/// Why a batch that carries labels is refused whole: an agent written for
/// the contacts app before labels moved learns where they went.
pub const LABELS_MOVED: &str = "labels moved to the Annotations app: send them as filings to \
     `POST /applet/datalib_annotations/proposals` (`datalib-step help annotations-app`). Nothing \
     in this batch was written";

/// Handles that are one person: added to `contact_id`, or to a new
/// contact called `name`. `labels` is read only to refuse the batch.
/// `confidence`, 0 to 1, is how sure the agent is the handles are one
/// person: the review shows the least sure first.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProposedContact {
    #[serde(default)]
    pub contact_id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub handles: Vec<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub labels: Vec<serde::de::IgnoredAny>,
}

/// What a batch came to. Each part an agent could not have is named in
/// `skipped` with the reason, and the rest of the batch still lands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Proposed {
    pub contacts_created: usize,
    pub linked: usize,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub what: String,
    pub why: String,
}

/// A confidence, if any, between 0 and 1; anything else is the agent's
/// mistake, and the proposal carrying it is skipped.
fn check_confidence(c: Option<f64>) -> Result<Option<f64>, String> {
    match c {
        Some(c) if !(0.0..=1.0).contains(&c) => {
            Err(format!("confidence {c} is not between 0 and 1"))
        }
        c => Ok(c),
    }
}

/// The rejected grouping a new contact's handles would repeat, if any:
/// one whose every handle is among them. A grouping is the handles of an
/// agent's contact a person rejected whole; proposing fewer of them is a
/// different claim and may be made.
fn repeats_grouping<'g>(
    proposed: &BTreeSet<&str>,
    groupings: &'g [(String, BTreeSet<String>)],
) -> Option<&'g str> {
    groupings
        .iter()
        .find(|(_, g)| !g.is_empty() && g.iter().all(|h| proposed.contains(h.as_str())))
        .map(|(name, _)| name.as_str())
}

/// Every grouping a person rejected, as the name its contact had and
/// its handles.
async fn rejected_groupings(
    conn: &mut sqlx::SqliteConnection,
) -> Result<Vec<(String, BTreeSet<String>)>> {
    let rows: Vec<(String, String, String)> = sql!(
        "contacts_app.review.list_rejected_groupings",
        "SELECT contact_id, contact_name, handle FROM not_linked \
          WHERE contact_rejected = 1 ORDER BY contact_id, handle"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read the rejected groupings")?;
    let mut by_contact: Vec<(String, String, BTreeSet<String>)> = Vec::new();
    for (id, name, handle) in rows {
        match by_contact.last_mut() {
            Some((last, _, set)) if *last == id => {
                set.insert(handle);
            }
            _ => by_contact.push((id, name, BTreeSet::from([handle]))),
        }
    }
    Ok(by_contact.into_iter().map(|(_, n, s)| (n, s)).collect())
}

/// What an agent's link comes to, given who holds the handle and
/// whether a person turned this pair down.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AgentLink {
    Insert,
    Already,
    Refused(String),
}

/// An agent never shares a handle or moves one: an address on another
/// contact is the person's to decide about.
fn plan_agent_link(holders: &[String], turned_down: bool, target: &str) -> AgentLink {
    if turned_down {
        return AgentLink::Refused("a person said it is not this contact".to_string());
    }
    match plan_link(holders, target, WhenHeld::Refuse) {
        LinkPlan::Insert => AgentLink::Insert,
        LinkPlan::AlreadyLinked => AgentLink::Already,
        _ => AgentLink::Refused(format!("already belongs to {}", holders.join(" and "))),
    }
}

/// Unlink `handle` from `contact_id` inside `tx` and write down that it
/// is not theirs. Returns whether it was linked to them.
pub(crate) async fn unlink_in(
    tx: &mut sqlx::SqliteConnection,
    handle: &str,
    contact_id: &str,
    now: &str,
    tz: &str,
) -> Result<bool> {
    let Some(r) = sql!(
        "contacts_app.review.read_link_to_undo",
        "SELECT h.agent, h.reason, c.name \
           FROM handles h LEFT JOIN contacts c USING (contact_id) \
          WHERE h.handle = ? AND h.contact_id = ?"
    )
    .query()
    .bind(handle)
    .bind(contact_id)
    .fetch_optional(&mut *tx)
    .await
    .context("read the link to undo")?
    else {
        return Ok(false);
    };
    let row = NotLinkedRow {
        handle: handle.to_string(),
        contact_name: r
            .get::<Option<String>, _>("name")
            .unwrap_or_else(|| contact_id.to_string()),
        contact_id: contact_id.to_string(),
        agent: r.get("agent"),
        reason: r.get("reason"),
        decided_at_utc: now.to_string(),
        tz_offset: tz.to_string(),
        contact_rejected: false,
    };
    sql!(
        "contacts_app.review.upsert_not_linked",
        "INSERT OR REPLACE INTO not_linked (handle, contact_id, contact_name, agent, \
           reason, decided_at_utc, tz_offset, contact_rejected) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)"
    )
    .query()
    .bind(&row.handle)
    .bind(&row.contact_id)
    .bind(&row.contact_name)
    .bind(&row.agent)
    .bind(&row.reason)
    .bind(&row.decided_at_utc)
    .bind(&row.tz_offset)
    .bind(row.contact_rejected)
    .execute(&mut *tx)
    .await
    .context("write down a turned-down link")?;
    sql!(
        "contacts_app.review.delete_unlinked_handle",
        "DELETE FROM handles WHERE handle = ? AND contact_id = ?"
    )
    .query()
    .bind(handle)
    .bind(contact_id)
    .execute(&mut *tx)
    .await
    .context("unlink a handle")?;
    Ok(true)
}

/// Drop a contact an agent made that holds no handle any more, since it
/// was only the agent's idea; `rejected` when a person turned it down
/// whole, so its handles together are not proposed again. A contact a
/// field, or a contact merged into it, keeps is left.
pub(crate) async fn drop_if_emptied(
    tx: &mut sqlx::SqliteConnection,
    contact_id: &str,
    rejected: bool,
) -> Result<()> {
    let emptied: Option<i64> = sql!(
        "contacts_app.review.is_agent_contact_empty",
        "SELECT 1 FROM contacts WHERE contact_id = ?1 AND agent IS NOT NULL \
          AND NOT EXISTS (SELECT 1 FROM handles WHERE contact_id = ?1) \
          AND NOT EXISTS (SELECT 1 FROM fields WHERE contact_id = ?1) \
          AND NOT EXISTS (SELECT 1 FROM contacts WHERE merged_into = ?1)"
    )
    .query_scalar()
    .bind(contact_id)
    .fetch_optional(&mut *tx)
    .await
    .context("read whether an agent's contact is empty")?;
    if emptied.is_none() {
        return Ok(());
    }
    if rejected {
        sql!(
            "contacts_app.review.mark_contact_rejected",
            "UPDATE not_linked SET contact_rejected = 1 WHERE contact_id = ?1"
        )
        .query()
        .bind(contact_id)
        .execute(&mut *tx)
        .await
        .context("mark an agent's contact rejected")?;
    }
    sql!(
        "contacts_app.review.delete_emptied_contact",
        "DELETE FROM contacts WHERE contact_id = ?1"
    )
    .query()
    .bind(contact_id)
    .execute(&mut *tx)
    .await
    .context("drop an emptied agent contact")?;
    Ok(())
}

/// The contact a possibly merged-away id answers as, and its name.
async fn survivor(
    conn: &mut sqlx::SqliteConnection,
    contact_id: &str,
) -> Result<Option<(String, String)>> {
    let row = sql!(
        "contacts_app.review.read_survivor",
        "SELECT c.contact_id, c.name FROM contacts c \
           JOIN contacts asked ON c.contact_id = COALESCE(asked.merged_into, asked.contact_id) \
          WHERE asked.contact_id = ?"
    )
    .query()
    .bind(contact_id)
    .fetch_optional(&mut *conn)
    .await
    .context("read a contact")?;
    Ok(row.map(|r| (r.get("contact_id"), r.get("name"))))
}

/// A subject is a handle as `datalib_handle` spells it, or
/// `contact:<id>` for a contact the store holds; the survivor's for a
/// merged-away one.
async fn check_subject(conn: &mut sqlx::SqliteConnection, subject: &str) -> Result<String> {
    if let Some(id) = subject.strip_prefix("contact:") {
        return match survivor(conn, id).await? {
            Some((id, _)) => Ok(contact_subject(&id)),
            None => bail!("no contact {id}"),
        };
    }
    match Handle::parse(subject) {
        Some(h) => Ok(h.as_str().to_string()),
        None => bail!(
            "{subject:?} is not a handle or a contact: {}; a contact is contact:<id>",
            datalib_handle::SPELLING
        ),
    }
}

/// A link as the review shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewLink {
    pub handle: String,
    pub decided_how: DecidedHow,
    pub agent: Option<String>,
    pub reason: Option<String>,
    pub confidence: Option<f64>,
    pub run: Option<String>,
    pub linked_at_utc: String,
    pub reviewed_at_utc: Option<String>,
}

impl ReviewLink {
    pub fn awaiting(&self) -> bool {
        !settled(self.decided_how, self.reviewed_at_utc.is_some())
    }
}

/// One thing to review: a contact, with every link it holds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ReviewItem {
    pub subject: String,
    pub contact_id: Option<String>,
    pub name: Option<String>,
    /// The agent that made the contact, where one did.
    pub contact_agent: Option<String>,
    pub links: Vec<ReviewLink>,
}

impl ReviewItem {
    pub fn awaiting(&self) -> bool {
        self.links.iter().any(ReviewLink::awaiting)
    }

    /// The least sure the agent was of anything here that waits for a
    /// person: what the review sorts close calls first by. `None` when
    /// nothing waiting says how sure it is.
    pub fn least_sure(&self) -> Option<f64> {
        self.links
            .iter()
            .filter(|l| l.awaiting())
            .filter_map(|l| l.confidence)
            .reduce(f64::min)
    }
}

/// What an agent suggested about one contact and nobody has said Yes or
/// No to: a new contact, or handles for one of yours. Each handle here
/// waits; what the contact already has is `held`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Suggestion {
    /// What Yes and No are sent for (`POST /review/confirm`, `/reject`).
    pub subject: String,
    pub contact_id: Option<String>,
    pub name: Option<String>,
    /// The agent made the contact and none of it is the person's yet:
    /// Yes adds them to the contacts.
    pub new_contact: bool,
    /// The handles the agent says are this contact's.
    pub handles: Vec<String>,
    /// The handles the contact has already.
    pub held: Vec<String>,
    /// The agents and runs that suggested it, and their reasons, each once.
    pub agents: Vec<String>,
    pub runs: Vec<String>,
    pub reasons: Vec<String>,
    /// How sure the least sure of it is, 0 to 1.
    pub confidence: Option<f64>,
}

impl Suggestion {
    /// What `item` waits on, or `None` when nothing does.
    pub fn of(item: &ReviewItem) -> Option<Self> {
        if !item.awaiting() {
            return None;
        }
        let (waiting, held): (Vec<&ReviewLink>, Vec<&ReviewLink>) =
            item.links.iter().partition(|l| l.awaiting());
        let mut agents = Vec::new();
        let mut runs = Vec::new();
        let mut reasons = Vec::new();
        for (agent, run, reason) in waiting.iter().map(|l| (&l.agent, &l.run, &l.reason)) {
            for (v, into) in [
                (agent, &mut agents),
                (run, &mut runs),
                (reason, &mut reasons),
            ] {
                if let Some(v) = v.as_ref().filter(|v| !into.contains(*v)) {
                    into.push(v.clone());
                }
            }
        }
        Some(Self {
            subject: item.subject.clone(),
            contact_id: item.contact_id.clone(),
            name: item.name.clone(),
            new_contact: item.contact_agent.is_some() && held.is_empty() && !waiting.is_empty(),
            handles: waiting.iter().map(|l| l.handle.clone()).collect(),
            held: held.iter().map(|l| l.handle.clone()).collect(),
            agents,
            runs,
            reasons,
            confidence: item.least_sure(),
        })
    }
}

/// A link a person turned down, as agents read it before proposing.
/// `contact_rejected`: the person rejected the agent's whole contact,
/// so its handles together are a grouping not to propose again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TurnedDown {
    pub handle: String,
    pub contact_id: String,
    pub contact_name: String,
    pub agent: Option<String>,
    pub reason: Option<String>,
    pub decided_at_utc: String,
    pub contact_rejected: bool,
}

impl Store {
    /// Write an agent's batch: new contacts, and links to new or existing
    /// ones. A link someone holds or a person turned down is skipped and
    /// named; so are a new contact none of whose handles could be linked,
    /// and one repeating a grouping a person rejected. A batch carrying
    /// labels is refused whole ([`LABELS_MOVED`]).
    pub async fn propose(&self, p: &Proposals) -> Result<Proposed> {
        let agent = p.agent.trim();
        if agent.is_empty() {
            bail!("a proposal names its agent");
        }
        if !p.handles.is_empty() || p.contacts.iter().any(|c| !c.labels.is_empty()) {
            bail!("{LABELS_MOVED}");
        }
        let run = p.run.as_deref().map(str::trim).filter(|r| !r.is_empty());
        let (now, tz) = IsoOffsetTimestamp::now_local().to_utc_and_offset();
        let mut out = Proposed::default();
        let mut tx = self.pool.begin().await?;
        let groupings = rejected_groupings(&mut tx).await?;
        for c in &p.contacts {
            let confidence = match check_confidence(c.confidence) {
                Ok(conf) => conf,
                Err(why) => {
                    out.skipped.push(Skipped {
                        what: format!("contact {}", c.name.as_deref().unwrap_or("")),
                        why,
                    });
                    continue;
                }
            };
            let by = Maker::Agent {
                agent,
                reason: c.reason.as_deref(),
                confidence,
                run,
            };
            let mut handles = Vec::new();
            for h in &c.handles {
                match Handle::parse(h) {
                    Some(h) => handles.push(h),
                    None => out.skipped.push(Skipped {
                        what: h.clone(),
                        why: format!("not a handle: {}", datalib_handle::SPELLING),
                    }),
                }
            }
            let target = match c.contact_id.as_deref() {
                Some(id) => match survivor(&mut tx, id).await? {
                    Some((id, _)) => Some(id),
                    None => {
                        out.skipped.push(Skipped {
                            what: format!("contact {id}"),
                            why: "no such contact".to_string(),
                        });
                        continue;
                    }
                },
                None => None,
            };
            let mut plans = Vec::new();
            for h in &handles {
                let held = any_holders(&mut *tx, h).await?;
                let plan = match &target {
                    Some(id) => {
                        let refused = turned_down(&mut tx, h.as_str(), id).await?;
                        plan_agent_link(&held, refused, id)
                    }
                    None => plan_agent_link(&held, false, ""),
                };
                plans.push((h, plan));
            }
            let contact_id = match target {
                Some(id) => id,
                None => {
                    let name = c.name.as_deref().map(str::trim).unwrap_or("");
                    if name.is_empty() {
                        out.skipped.push(Skipped {
                            what: format!("a new contact with {}", c.handles.join(", ")),
                            why: "a new contact needs a name".to_string(),
                        });
                        continue;
                    }
                    let proposed: BTreeSet<&str> = handles.iter().map(Handle::as_str).collect();
                    if let Some(was) = repeats_grouping(&proposed, &groupings) {
                        out.skipped.push(Skipped {
                            what: format!("new contact {name:?}"),
                            why: format!(
                                "a person rejected these handles as one contact ({was:?})"
                            ),
                        });
                        continue;
                    }
                    if !plans.iter().any(|(_, p)| *p == AgentLink::Insert) {
                        out.skipped.push(Skipped {
                            what: format!("new contact {name:?}"),
                            why: "none of its handles could be linked".to_string(),
                        });
                        for (h, plan) in plans {
                            if let AgentLink::Refused(why) = plan {
                                out.skipped.push(Skipped {
                                    what: h.to_string(),
                                    why,
                                });
                            }
                        }
                        continue;
                    }
                    out.contacts_created += 1;
                    insert_contact(&mut tx, name, by, &now, &tz).await?
                }
            };
            for (h, plan) in plans {
                match plan {
                    AgentLink::Insert => {
                        insert_handle(
                            &mut tx,
                            h,
                            &contact_id,
                            by,
                            &HandleFrom::default(),
                            &now,
                            &tz,
                        )
                        .await?;
                        out.linked += 1;
                    }
                    AgentLink::Already => {}
                    AgentLink::Refused(why) => out.skipped.push(Skipped {
                        what: h.to_string(),
                        why,
                    }),
                }
            }
        }
        tx.commit().await?;
        if out.contacts_created + out.linked > 0 {
            let run = run.map_or(String::new(), |r| format!(" (run {r})"));
            self.seal(&format!(
                "contacts: {agent}{run} proposed {} new contacts, {} links",
                out.contacts_created, out.linked
            ))
            .await?;
        }
        Ok(out)
    }

    /// A person confirms what agents proposed for each subject: a
    /// contact's links, or a handle's link. Returns how many it confirmed.
    pub async fn confirm(&self, subjects: &[String]) -> Result<usize> {
        self.review_with(subjects, true).await
    }

    /// A person turns down what agents proposed for each subject: each
    /// link waiting for review is unlinked and written down in
    /// `not_linked`. A contact an agent made that holds no handle afterwards goes too, since it
    /// was only the agent's idea. Returns how many it turned down.
    pub async fn reject(&self, subjects: &[String]) -> Result<usize> {
        self.review_with(subjects, false).await
    }

    async fn review_with(&self, subjects: &[String], agree: bool) -> Result<usize> {
        let (now, tz) = IsoOffsetTimestamp::now_local().to_utc_and_offset();
        let mut tx = self.pool.begin().await?;
        let mut done = 0;
        for s in subjects {
            let subject = check_subject(&mut tx, s).await?;
            let pending: Vec<(String, String)> = match subject.strip_prefix("contact:") {
                Some(id) => sql!(
                    "contacts_app.review.list_agent_links_of_contact",
                    concat!(
                        "SELECT handle, contact_id FROM handles WHERE contact_id = ? AND NOT ",
                        settled_sql!()
                    )
                )
                .query_as()
                .bind(id),
                None => sql!(
                    "contacts_app.review.list_agent_link_of_handle",
                    concat!(
                        "SELECT handle, contact_id FROM handles WHERE handle = ? AND NOT ",
                        settled_sql!()
                    )
                )
                .query_as()
                .bind(&subject),
            }
            .fetch_all(&mut *tx)
            .await
            .context("read the links waiting for review")?;
            for (h, contact_id) in &pending {
                if agree {
                    sql!(
                        "contacts_app.review.mark_link_reviewed",
                        "UPDATE handles SET reviewed_at_utc = ?, tz_offset = ? \
                          WHERE handle = ? AND contact_id = ?"
                    )
                    .query()
                    .bind(&now)
                    .bind(&tz)
                    .bind(h)
                    .bind(contact_id)
                    .execute(&mut *tx)
                    .await
                    .context("confirm an agent's link")?;
                    done += 1;
                } else if unlink_in(&mut tx, h, contact_id, &now, &tz).await? {
                    done += 1;
                }
            }
            if let Some(id) = subject.strip_prefix("contact:").filter(|_| !agree) {
                drop_if_emptied(&mut tx, id, true).await?;
            }
        }
        tx.commit().await?;
        if done > 0 {
            let what = if agree { "confirmed" } else { "turned down" };
            self.seal(&format!("contacts: {what} {done} of an agent's links"))
                .await?;
        }
        Ok(done)
    }

    /// Every contact with a link an agent made, or made by an agent
    /// itself: what the review lists, by name.
    pub async fn review(&self) -> Result<Vec<ReviewItem>> {
        let mut links: HashMap<String, Vec<ReviewLink>> = HashMap::new();
        for r in sql!("contacts_app.review.list_all_links", "SELECT handle, contact_id, decided_how, agent, reason, confidence, run, linked_at_utc, \
                    reviewed_at_utc FROM handles ORDER BY contact_id, handle").query()
        .fetch_all(&self.pool)
        .await
        .context("read the links")?
        {
            let how: String = r.get("decided_how");
            let handle: String = r.get("handle");
            let contact_id: String = r.get("contact_id");
            links.entry(contact_id).or_default().push(ReviewLink {
                handle,
                decided_how: DecidedHow::parse(&how).unwrap_or(DecidedHow::Agent),
                agent: r.get("agent"),
                reason: r.get("reason"),
                confidence: r.get("confidence"),
                run: r.get("run"),
                linked_at_utc: r.get("linked_at_utc"),
                reviewed_at_utc: r.get("reviewed_at_utc"),
            });
        }
        let contacts = sql!(
            "contacts_app.review.list_contacts_with_agent",
            "SELECT contact_id, name, agent FROM contacts WHERE merged_into IS NULL \
              ORDER BY name COLLATE NOCASE, contact_id"
        )
        .query()
        .fetch_all(&self.pool)
        .await
        .context("read the contacts")?;
        let mut out = Vec::new();
        for r in &contacts {
            let id: String = r.get("contact_id");
            let name: String = r.get("name");
            let agent: Option<String> = r.get("agent");
            let held = links.remove(&id).unwrap_or_default();
            let by_agent = held.iter().any(|l| l.decided_how == DecidedHow::Agent);
            if agent.is_none() && !by_agent {
                continue;
            }
            out.push(ReviewItem {
                subject: contact_subject(&id),
                contact_id: Some(id),
                name: Some(name),
                contact_agent: agent,
                links: held,
            });
        }
        Ok(out)
    }

    /// Everything an agent suggested that waits for a person, least sure
    /// first, then as the review lists them.
    pub async fn suggestions(&self) -> Result<Vec<Suggestion>> {
        let mut out: Vec<Suggestion> = self
            .review()
            .await?
            .iter()
            .filter_map(Suggestion::of)
            .collect();
        out.sort_by(|a, b| match (a.confidence, b.confidence) {
            (Some(a), Some(b)) => a.total_cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        Ok(out)
    }

    /// Every link a person turned down, newest first: what an agent
    /// reads before it proposes.
    pub async fn turned_down(&self) -> Result<Vec<TurnedDown>> {
        let rows = sql!(
            "contacts_app.review.list_turned_down_links",
            "SELECT handle, contact_id, contact_name, agent, reason, decided_at_utc, \
                    contact_rejected FROM not_linked ORDER BY decided_at_utc DESC, handle"
        )
        .query()
        .fetch_all(&self.pool)
        .await
        .context("read the turned-down links")?;
        Ok(rows
            .iter()
            .map(|r| TurnedDown {
                handle: r.get("handle"),
                contact_id: r.get("contact_id"),
                contact_name: r.get("contact_name"),
                agent: r.get("agent"),
                reason: r.get("reason"),
                decided_at_utc: r.get("decided_at_utc"),
                contact_rejected: r.get("contact_rejected"),
            })
            .collect())
    }
}

async fn turned_down(
    conn: &mut sqlx::SqliteConnection,
    handle: &str,
    contact_id: &str,
) -> Result<bool> {
    let hit: Option<i64> = sql!(
        "contacts_app.review.is_link_turned_down",
        "SELECT 1 FROM not_linked WHERE handle = ? AND contact_id = ?"
    )
    .query_scalar()
    .bind(handle)
    .bind(contact_id)
    .fetch_optional(&mut *conn)
    .await
    .context("read whether a person turned a link down")?;
    Ok(hit.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{store_path, WhenHeld};

    fn email(s: &str) -> String {
        Handle::email(s).unwrap().as_str().to_string()
    }

    #[test]
    fn an_agent_never_takes_a_handle_or_repeats_what_a_person_refused() {
        let held = |ids: &[&str]| -> Vec<String> { ids.iter().map(|s| s.to_string()).collect() };
        assert_eq!(plan_agent_link(&[], false, "a"), AgentLink::Insert);
        assert_eq!(
            plan_agent_link(&held(&["a"]), false, "a"),
            AgentLink::Already
        );
        assert!(matches!(
            plan_agent_link(&held(&["b"]), false, "a"),
            AgentLink::Refused(_)
        ));
        assert!(matches!(
            plan_agent_link(&[], true, "a"),
            AgentLink::Refused(_)
        ));
    }

    #[test]
    fn a_rejected_grouping_is_refused_whole_or_with_more_but_not_in_part() {
        let groupings = vec![(
            "Will Riker".to_string(),
            BTreeSet::from(["email:riker@e.org".to_string(), "slack:T/U".to_string()]),
        )];
        let set = |v: &[&'static str]| -> BTreeSet<&'static str> { v.iter().copied().collect() };
        assert_eq!(
            repeats_grouping(&set(&["email:riker@e.org", "slack:T/U"]), &groupings),
            Some("Will Riker")
        );
        assert_eq!(
            repeats_grouping(
                &set(&["email:riker@e.org", "slack:T/U", "tel:+1"]),
                &groupings
            ),
            Some("Will Riker")
        );
        assert_eq!(
            repeats_grouping(&set(&["email:riker@e.org"]), &groupings),
            None
        );
    }

    #[test]
    fn a_confidence_is_between_0_and_1() {
        assert_eq!(check_confidence(None), Ok(None));
        assert_eq!(check_confidence(Some(0.0)), Ok(Some(0.0)));
        assert_eq!(check_confidence(Some(1.0)), Ok(Some(1.0)));
        assert!(check_confidence(Some(1.5)).is_err());
        assert!(check_confidence(Some(f64::NAN)).is_err());
    }

    /// The whole loop on a real file: an agent proposes, a person
    /// confirms one contact and turns another down; a second pass by the
    /// agent leaves each as the person left it.
    #[tokio::test]
    async fn an_agent_proposes_and_a_person_has_the_last_word() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(dir.path())).await.unwrap();
        let picard = store
            .create(
                "Jean-Luc Picard",
                &[Handle::parse(&email("picard@enterprise.org")).unwrap()],
            )
            .await
            .unwrap();
        let batch = Proposals {
            agent: "claude-test".into(),
            run: Some("run-1".into()),
            contacts: vec![
                ProposedContact {
                    contact_id: Some(picard.clone()),
                    handles: vec!["slack:T01/U_PICARD".into(), email("picard@enterprise.org")],
                    reason: Some("Slack profile lists picard@enterprise.org".into()),
                    ..Default::default()
                },
                ProposedContact {
                    name: Some("Will Riker".into()),
                    handles: vec![email("riker@enterprise.org"), "slack:T01/U_RIKER".into()],
                    reason: Some("same name".into()),
                    confidence: Some(0.55),
                    ..Default::default()
                },
                ProposedContact {
                    name: Some("Nobody".into()),
                    handles: vec![email("picard@enterprise.org"), "not a handle".into()],
                    ..Default::default()
                },
            ],
            handles: vec![],
        };
        let got = store.propose(&batch).await.unwrap();
        assert_eq!((got.contacts_created, got.linked), (1, 3));
        let skipped: Vec<&str> = got.skipped.iter().map(|s| s.what.as_str()).collect();
        assert_eq!(
            skipped,
            [
                "not a handle",
                "new contact \"Nobody\"",
                "email:picard@enterprise.org",
            ],
            "a contact with nothing to link is not made, and the rest of the batch lands"
        );

        let items = store.review().await.unwrap();
        let riker = items[1].subject.clone();
        let subjects: Vec<&str> = items.iter().map(|i| i.subject.as_str()).collect();
        assert_eq!(
            subjects,
            [contact_subject(&picard).as_str(), riker.as_str()]
        );
        assert!(items.iter().all(ReviewItem::awaiting));
        assert!(
            !items[0].links[0].awaiting(),
            "the person's own link waits for nobody"
        );
        assert_eq!(items[1].contact_agent.as_deref(), Some("claude-test"));
        assert_eq!(
            items[1].least_sure(),
            Some(0.55),
            "the join is the close call"
        );
        assert_eq!(items[1].links[0].run.as_deref(), Some("run-1"));

        assert_eq!(store.confirm(&[contact_subject(&picard)]).await.unwrap(), 1);
        assert_eq!(store.reject(std::slice::from_ref(&riker)).await.unwrap(), 2);
        assert!(
            store
                .contact(riker.trim_start_matches("contact:"))
                .await
                .unwrap()
                .is_none(),
            "a contact only the agent wanted goes with its links"
        );

        let turned: Vec<(String, String)> = store
            .turned_down()
            .await
            .unwrap()
            .into_iter()
            .map(|t| (t.handle, t.contact_name))
            .collect();
        assert_eq!(
            turned,
            [
                (
                    "email:riker@enterprise.org".to_string(),
                    "Will Riker".to_string()
                ),
                ("slack:T01/U_RIKER".to_string(), "Will Riker".to_string()),
            ]
        );

        let again = store.propose(&batch).await.unwrap();
        assert_eq!(
            (again.contacts_created, again.linked),
            (0, 0),
            "nothing: the person has had their say on every part of the batch"
        );
        let why: Vec<(&str, &str)> = again
            .skipped
            .iter()
            .map(|s| (s.what.as_str(), s.why.as_str()))
            .collect();
        assert!(
            why.contains(&(
                "new contact \"Will Riker\"",
                "a person rejected these handles as one contact (\"Will Riker\")"
            )),
            "the rejected grouping is not proposed again: {why:?}"
        );
        store.close().await;
    }

    /// A batch written for the contacts app before labels moved, labels
    /// on a contact or a sender's own, is refused whole, naming where
    /// they go now, and writes nothing.
    #[tokio::test]
    async fn a_batch_carrying_labels_is_refused_whole() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(dir.path())).await.unwrap();
        let with_labels: Proposals = serde_json::from_value(serde_json::json!({
            "agent": "claude-test",
            "contacts": [{"name": "Will Riker", "handles": [email("riker@enterprise.org")],
                          "labels": [{"label": "real"}]}],
        }))
        .unwrap();
        let senders: Proposals = serde_json::from_value(serde_json::json!({
            "agent": "claude-test",
            "handles": [{"handle": email("offers@ferengi.test"), "labels": []}],
        }))
        .unwrap();
        for batch in [with_labels, senders] {
            let err = store.propose(&batch).await.unwrap_err();
            assert!(
                format!("{err:#}").contains("/applet/datalib_annotations/proposals"),
                "{err:#}"
            );
        }
        assert!(store.review().await.unwrap().is_empty(), "nothing written");
        store.close().await;
    }

    fn lore_to_data(data: &str, lore: &Handle) -> Proposals {
        Proposals {
            agent: "claude-test".into(),
            run: None,
            contacts: vec![ProposedContact {
                contact_id: Some(data.to_string()),
                handles: vec![lore.as_str().to_string()],
                ..Default::default()
            }],
            handles: vec![],
        }
    }

    /// Taking a handle off a contact is written down, whoever put it
    /// there; the person linking it again deletes its `not_linked` row.
    #[tokio::test]
    async fn unlinking_writes_it_down_until_a_person_relinks_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(dir.path())).await.unwrap();
        let data = store.create("Data", &[]).await.unwrap();
        let lore = Handle::parse(&email("lore@enterprise.org")).unwrap();
        store.propose(&lore_to_data(&data, &lore)).await.unwrap();
        assert!(store.unlink(&lore, &data).await.unwrap());
        assert_eq!(store.turned_down().await.unwrap().len(), 1);
        store
            .link(&lore, &data, WhenHeld::Refuse, &HandleFrom::default())
            .await
            .unwrap();
        assert!(store.turned_down().await.unwrap().is_empty());
        assert!(store.unlink(&lore, &data).await.unwrap());
        let down = store.turned_down().await.unwrap();
        assert_eq!(down.len(), 1, "a person's own link is written down too");
        assert_eq!(down[0].agent, None);
        let again = store.propose(&lore_to_data(&data, &lore)).await.unwrap();
        assert_eq!(again.linked, 0, "{:?}", again.skipped);
        store.close().await;
    }

    /// A merge carries the merged-away contact's turn-downs to the
    /// survivor; a delete keeps the record of what was turned down.
    #[tokio::test]
    async fn turn_downs_follow_a_merge() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(dir.path())).await.unwrap();
        let keep = store.create("Worf", &[]).await.unwrap();
        let dup = store.create("Worf", &[]).await.unwrap();
        store
            .propose(&Proposals {
                agent: "claude-test".into(),
                run: None,
                contacts: vec![ProposedContact {
                    contact_id: Some(dup.clone()),
                    handles: vec![email("alexander@enterprise.org")],
                    ..Default::default()
                }],
                handles: vec![],
            })
            .await
            .unwrap();
        store.reject(&[contact_subject(&dup)]).await.unwrap();
        store.merge(&dup, &keep).await.unwrap();
        assert_eq!(store.turned_down().await.unwrap()[0].contact_id, keep);

        store.delete(&keep).await.unwrap();
        assert!(store.review().await.unwrap().is_empty());
        assert_eq!(
            store.turned_down().await.unwrap().len(),
            1,
            "the record stays"
        );
        store.close().await;
    }

    /// What an agent suggests is no one's until a person says Yes: not in
    /// the list or the search's `contact:`, on no chip, and holding no
    /// handle a person adds elsewhere. A person adding a handle withdraws
    /// it from everyone else's suggestion, and confirms it where it was
    /// suggested for the very contact.
    #[tokio::test]
    async fn a_suggestion_is_no_ones_until_yes_and_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&store_path(dir.path())).await.unwrap();
        let riker = Handle::email("riker@enterprise.org").unwrap();
        let slack = Handle::slack("T1", "U1RIKER").unwrap();
        let number = Handle::tel("+12025550101").unwrap();
        let troi = store.create("Deanna Troi", &[]).await.unwrap();
        store
            .propose(&Proposals {
                agent: "claude-test".into(),
                run: Some("run-1".into()),
                contacts: vec![
                    ProposedContact {
                        name: Some("Will Riker".into()),
                        handles: vec![riker.to_string(), slack.to_string()],
                        reason: Some("signs as Will".into()),
                        confidence: Some(0.6),
                        ..Default::default()
                    },
                    ProposedContact {
                        contact_id: Some(troi.clone()),
                        handles: vec![number.to_string()],
                        reason: Some("her number".into()),
                        confidence: Some(0.9),
                        ..Default::default()
                    },
                ],
                handles: vec![],
            })
            .await
            .unwrap();

        let listed: Vec<String> = store
            .list()
            .await
            .unwrap()
            .iter()
            .filter_map(|c| c.name().map(String::from))
            .collect();
        assert_eq!(listed, ["Deanna Troi"], "Will Riker is only suggested");
        let both = [riker.clone(), slack.clone(), number.clone()];
        assert!(
            store.resolve(&both).await.unwrap().is_empty(),
            "no chip is anyone's"
        );
        assert!(store
            .contact(&troi)
            .await
            .unwrap()
            .unwrap()
            .handles
            .is_empty());

        let waiting = store.suggestions().await.unwrap();
        let shown: Vec<String> = waiting
            .iter()
            .map(|s| {
                let name = s.name.as_deref().unwrap_or("");
                let new = if s.new_contact { "new" } else { "add to" };
                format!(
                    "{new} {name}: {} ({})",
                    s.handles.join(", "),
                    s.reasons.join("; ")
                )
            })
            .collect();
        assert_eq!(
            shown,
            [
                format!("new Will Riker: {riker}, {slack} (signs as Will)"),
                format!("add to Deanna Troi: {number} (her number)"),
            ],
            "the least sure first"
        );
        let will = waiting[0].contact_id.clone().unwrap();
        let reader = crate::read::ContactsReader::open(dir.path())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reader.handles(&will).await.unwrap(), Some(BTreeSet::new()));
        reader.close().await;

        store
            .link(&slack, &troi, WhenHeld::Refuse, &HandleFrom::default())
            .await
            .expect("a suggestion holds nothing, so nothing is asked");
        store
            .link(&number, &troi, WhenHeld::Refuse, &HandleFrom::default())
            .await
            .unwrap();
        let troi_now = store.contact(&troi).await.unwrap().unwrap();
        let held: Vec<&str> = troi_now
            .handles
            .iter()
            .filter_map(|h| h.handle.as_ref().map(Handle::as_str))
            .collect();
        assert_eq!(held, [slack.as_str(), number.as_str()]);
        let waiting = store.suggestions().await.unwrap();
        assert_eq!(waiting.len(), 1, "linking her number said Yes to it");
        assert_eq!(
            waiting[0].handles,
            [riker.to_string()],
            "Slack left Riker's"
        );
        let down = store.turned_down().await.unwrap();
        assert!(down
            .iter()
            .any(|d| d.handle == slack.as_str() && d.contact_id == will));

        store.confirm(&[contact_subject(&will)]).await.unwrap();
        let listed = store.list().await.unwrap().len();
        assert_eq!(listed, 2, "Yes makes him a contact");
        assert_eq!(store.resolve(&[riker]).await.unwrap().len(), 1);
        assert!(store.suggestions().await.unwrap().is_empty());
        store.close().await;
    }
}
