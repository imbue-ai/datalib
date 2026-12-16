//! Who may say what, over values alone: an agent's word waits for a
//! person and never writes over a person's; a person's stands. The same
//! rules the contacts app kept for its labels, for every kind of
//! annotation. Nothing here reads or writes the store.

use datalib_decision::{DecidedHow, Decision};

use crate::schema::annotations::AnnotationRow;
use crate::AnnotationKind;

/// The longest comment, in characters.
pub const MAX_COMMENT: usize = 10_000;

/// What `value` may be for `kind`: a filing in (1) or out (0), one to
/// five stars, thumbs up (1) or down (-1). A comment has no value.
pub fn check_value(kind: AnnotationKind, value: i64) -> Result<(), String> {
    let ok = match kind {
        AnnotationKind::Filing => matches!(value, 0 | 1),
        AnnotationKind::Rating => (1..=5).contains(&value),
        AnnotationKind::Pick => matches!(value, -1 | 1),
        AnnotationKind::Comment => false,
    };
    if ok {
        return Ok(());
    }
    Err(match kind {
        AnnotationKind::Filing => format!("a filing is in (1) or out (0), not {value}"),
        AnnotationKind::Rating => format!("a rating is 1 to 5 stars, not {value}"),
        AnnotationKind::Pick => format!("a pick is 1 (thumbs up) or -1 (down), not {value}"),
        AnnotationKind::Comment => "a comment has text, not a value".to_string(),
    })
}

/// A comment as written, trimmed; `None` for one that is empty or too long.
pub fn check_comment(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= MAX_COMMENT).then(|| text.to_string())
}

/// What a thing already holds in the place an agent's annotation would
/// go: its value, and whether a person has had their say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub value: Option<i64>,
    pub settled: bool,
}

impl Held {
    pub fn of(row: &AnnotationRow) -> Self {
        Held {
            value: row.value,
            settled: row.decision.settled(),
        }
    }
}

/// What an agent's annotation comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentPlan {
    Write,
    Already,
    Refused(String),
}

/// An agent may write over nothing, or over an agent's word no person has
/// looked at; a person's word stands, a No included.
pub fn plan_agent(held: Option<Held>, value: i64) -> AgentPlan {
    match held {
        Some(h) if h.settled && h.value == Some(value) => AgentPlan::Already,
        Some(h) if h.settled => AgentPlan::Refused("a person said otherwise".to_string()),
        _ => AgentPlan::Write,
    }
}

/// A person's `value` over the stored row. Saying what an agent said
/// confirms it, and the row still says the agent made it; saying
/// something else makes the row the person's, still naming the agent.
pub fn person_says(stored: &AnnotationRow, value: i64, now: &str, tz: &str) -> AnnotationRow {
    let agrees = stored.decision.decided_how == DecidedHow::Agent && stored.value == Some(value);
    AnnotationRow {
        value: Some(value),
        decision: Decision {
            decided_how: if agrees {
                DecidedHow::Agent
            } else {
                DecidedHow::Manual
            },
            decided_at_utc: if agrees {
                stored.decision.decided_at_utc.clone()
            } else {
                now.to_string()
            },
            reviewed_at_utc: Some(now.to_string()),
            ..stored.decision.clone()
        },
        tz_offset: tz.to_string(),
        ..stored.clone()
    }
}

/// What a person's No to an agent's annotation leaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnNo {
    /// The row stays, settled, with this value: a filing flips, so a
    /// label the agent put in is out; a rating or pick keeps no value.
    Keep(Option<i64>),
    /// The row goes: a comment.
    Remove,
}

pub fn on_no(kind: AnnotationKind, value: Option<i64>) -> OnNo {
    match kind {
        AnnotationKind::Filing => OnNo::Keep(value.map(|v| 1 - v)),
        AnnotationKind::Rating | AnnotationKind::Pick => OnNo::Keep(None),
        AnnotationKind::Comment => OnNo::Remove,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(how: DecidedHow, value: Option<i64>, reviewed: bool) -> AnnotationRow {
        AnnotationRow {
            annotation_uuid: "a".into(),
            kind: AnnotationKind::Rating,
            target: "datalib:contact/c".into(),
            shown_as: None,
            label_uuid: None,
            value,
            text: None,
            decision: Decision {
                decided_how: how,
                agent: (how == DecidedHow::Agent).then(|| "sorter".into()),
                reason: None,
                confidence: None,
                run: None,
                decided_at_utc: "2026-01-01T00:00:00Z".into(),
                reviewed_at_utc: reviewed.then(|| "2026-01-02T00:00:00Z".into()),
            },
            edited_at_utc: None,
            tz_offset: "+00:00".into(),
        }
    }

    #[test]
    fn an_agent_writes_only_where_no_person_has_said_otherwise() {
        let held = |value, settled| Some(Held { value, settled });
        assert_eq!(plan_agent(None, 4), AgentPlan::Write);
        assert_eq!(plan_agent(held(Some(4), true), 4), AgentPlan::Already);
        assert!(matches!(
            plan_agent(held(Some(2), true), 4),
            AgentPlan::Refused(_)
        ));
        assert!(
            matches!(plan_agent(held(None, true), 4), AgentPlan::Refused(_)),
            "a No stands"
        );
        assert_eq!(
            plan_agent(held(Some(2), false), 4),
            AgentPlan::Write,
            "an agent may change its mind while no person has looked"
        );
    }

    #[test]
    fn a_person_agreeing_keeps_the_agents_name_and_disagreeing_takes_the_row() {
        let agent = row(DecidedHow::Agent, Some(4), false);
        let yes = person_says(&agent, 4, "now", "+01:00");
        assert_eq!(yes.decision.decided_how, DecidedHow::Agent);
        assert_eq!(yes.decision.decided_at_utc, agent.decision.decided_at_utc);
        assert_eq!(yes.decision.reviewed_at_utc.as_deref(), Some("now"));
        let other = person_says(&agent, 2, "now", "+01:00");
        assert_eq!(other.decision.decided_how, DecidedHow::Manual);
        assert_eq!(other.decision.agent.as_deref(), Some("sorter"));
        assert_eq!(other.value, Some(2));
    }

    #[test]
    fn a_no_flips_a_filing_empties_a_rating_and_removes_a_comment() {
        assert_eq!(on_no(AnnotationKind::Filing, Some(1)), OnNo::Keep(Some(0)));
        assert_eq!(on_no(AnnotationKind::Filing, Some(0)), OnNo::Keep(Some(1)));
        assert_eq!(on_no(AnnotationKind::Rating, Some(5)), OnNo::Keep(None));
        assert_eq!(on_no(AnnotationKind::Pick, Some(-1)), OnNo::Keep(None));
        assert_eq!(on_no(AnnotationKind::Comment, None), OnNo::Remove);
    }

    #[test]
    fn values_are_checked_by_kind() {
        assert!(check_value(AnnotationKind::Filing, 1).is_ok());
        assert!(check_value(AnnotationKind::Filing, 2).is_err());
        assert!(check_value(AnnotationKind::Rating, 5).is_ok());
        assert!(check_value(AnnotationKind::Rating, 0).is_err());
        assert!(check_value(AnnotationKind::Pick, -1).is_ok());
        assert!(check_value(AnnotationKind::Pick, 0).is_err());
        assert!(check_value(AnnotationKind::Comment, 1).is_err());
        assert_eq!(check_comment("  hi "), Some("hi".into()));
        assert_eq!(check_comment("  "), None);
    }
}

/// What a store's annotations come to once each retired `datalib:doc`
/// target names its node: the rows to write with their new target, and
/// the rows to drop because their slot now holds two.
#[derive(Debug, Default, PartialEq)]
pub struct Retargeted {
    pub write: Vec<AnnotationRow>,
    pub drop: Vec<String>,
}

/// Moves every `datalib:doc` target to the node it named. A document's
/// node may already hold a rating, a pick or a filing under the same
/// label, so a slot left holding two keeps one: a person's word over an
/// agent's, then the one said last. Comments are all kept.
pub fn retarget_retired_docs(rows: Vec<AnnotationRow>) -> Result<Retargeted, String> {
    let mut moved = std::collections::BTreeSet::new();
    let mut all = Vec::with_capacity(rows.len());
    for mut row in rows {
        if let Some(node) = datalib_uri::retired_doc_as_node(&row.target) {
            row.target = node?;
            moved.insert(row.annotation_uuid.clone());
        }
        all.push(row);
    }
    let mut slots: std::collections::BTreeMap<_, Vec<&AnnotationRow>> = Default::default();
    for row in all.iter().filter(|r| r.kind.one_per_thing()) {
        slots
            .entry((&row.target, row.kind, &row.label_uuid))
            .or_default()
            .push(row);
    }
    let mut drop = std::collections::BTreeSet::new();
    for held in slots.values().filter(|held| held.len() > 1) {
        let kept = held
            .iter()
            .max_by_key(|r| standing(r))
            .map(|r| &r.annotation_uuid);
        drop.extend(
            held.iter()
                .map(|r| &r.annotation_uuid)
                .filter(|uuid| Some(*uuid) != kept)
                .cloned(),
        );
    }
    Ok(Retargeted {
        write: all
            .into_iter()
            .filter(|r| moved.contains(&r.annotation_uuid) && !drop.contains(&r.annotation_uuid))
            .collect(),
        drop: drop.into_iter().collect(),
    })
}

/// Which of two rows in one slot stands: a person's word, then the one
/// said last, then (for a tie) the larger uuid. Rung 1 runs on rows that
/// predate rung 3, where a person's own word may carry no review, so its
/// maker counts as well as its review.
fn standing(row: &AnnotationRow) -> (bool, &str, &str) {
    let said_last = [&row.edited_at_utc, &row.decision.reviewed_at_utc]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain([row.decision.decided_at_utc.as_str()])
        .max()
        .unwrap_or_default();
    let persons_word = row.decision.decided_how == DecidedHow::Manual || row.decision.settled();
    (persons_word, said_last, &row.annotation_uuid)
}
