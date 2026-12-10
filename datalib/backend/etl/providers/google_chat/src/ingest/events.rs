//! A space's change feed (`spaceEvents`): when a run reads it, when it
//! reads the space's messages again instead, and what each event changes
//! in the store. Pure decisions over times in microseconds.

use datalib_etl_web::coverage::Span;
use datalib_etl_web::history_walk;
use serde_json::Value;

const MINUTE: u64 = 60_000_000;
const DAY: u64 = 24 * 60 * MINUTE;

/// How far back Google keeps a space's events is 28 days; a run asks for
/// no more than this, so a run that takes hours still asks within reach.
pub const REACH: u64 = 27 * DAY;

/// Where the feed cannot be read, a space's messages are read again from
/// this long before its changes were last read: an edit or a deletion
/// mostly touches a recent message, and nothing else finds one.
pub const REREAD_BEFORE: u64 = 7 * DAY;

/// Where a space's messages are read again from when its feed, last read
/// up to `from`, cannot be.
pub fn reread_start(from: u64) -> u64 {
    from.saturating_sub(REREAD_BEFORE)
}

/// How far short of the run's start the feed is read, so an event Google
/// has not yet listed is not left behind a span already covered.
pub const LAG: u64 = 5 * MINUTE;

/// What a run does about one space's changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Nothing is owed: no new message, and the feed was read recently.
    Nothing,
    /// The space has never been read: its first walk covers its changes,
    /// up to the run's start, when it stores its newest page.
    FirstRead,
    /// Read the feed after `from`.
    Read { from: u64 },
    /// The feed does not reach back to `from`: read the space's messages
    /// made since [`reread_start`] again, and what is stored and not
    /// returned was deleted.
    Reread { from: u64 },
}

/// The latest time `held` (a space's `events:` spans) reaches.
pub fn read_up_to(held: &[Span]) -> Option<u64> {
    held.iter()
        .filter_map(|s| history_walk::from_key(&s.hi))
        .max()
}

/// The plan for a space whose newest message is `tip`, whose changes are
/// read up to `read_to`, `now` and `every` (how long a quiet space's
/// changes go unread) all in microseconds.
pub fn plan(read_to: Option<u64>, tip: Option<u64>, now: u64, every: u64) -> Plan {
    let Some(from) = read_to else {
        return Plan::FirstRead;
    };
    let quiet = tip.is_none_or(|t| t <= from);
    if quiet && now.saturating_sub(from) < every {
        return Plan::Nothing;
    }
    if from < now.saturating_sub(REACH) {
        Plan::Reread { from }
    } else {
        Plan::Read { from }
    }
}

/// The top of a span of the feed read whole, for a run started at `now`.
pub fn read_to(now: u64) -> u64 {
    now.saturating_sub(LAG)
}

/// What one event changes in the store.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// A message made or edited, whole.
    Message(Value),
    /// A message deleted, by its name.
    Deleted(String),
    /// A message whose reactions changed, by its name: it is read again.
    Reacted(String),
    /// Someone joined, left or changed role: the members are listed again.
    Members,
}

fn data(event: &Value) -> Option<&Value> {
    event
        .as_object()?
        .iter()
        .find(|(k, _)| k.ends_with("EventData"))
        .map(|(_, v)| v)
}

/// Every `one` in `data`, or in each of its `many`: an event names one
/// record, a batch event a list of them, each wrapped as a single event's
/// data is.
fn records<'a>(data: &'a Value, one: &str, many: &str) -> Vec<&'a Value> {
    match (data.get(one), data.get(many).and_then(Value::as_array)) {
        (Some(r), _) => vec![r],
        (None, Some(list)) => list.iter().filter_map(|e| e.get(one)).collect(),
        (None, None) => Vec::new(),
    }
}

fn name(record: &Value) -> Option<String> {
    record.get("name")?.as_str().map(String::from)
}

/// The changes `event` makes; none for a kind it does not name.
pub fn changes(event: &Value) -> Vec<Change> {
    let kind = event.get("eventType").and_then(Value::as_str).unwrap_or("");
    let Some(data) = data(event) else {
        return Vec::new();
    };
    let deleted = kind.ends_with(".deleted") || kind.ends_with(".batchDeleted");
    if kind.contains(".message.") {
        let messages = records(data, "message", "messages");
        return match deleted {
            true => messages
                .into_iter()
                .filter_map(name)
                .map(Change::Deleted)
                .collect(),
            false => messages.into_iter().cloned().map(Change::Message).collect(),
        };
    }
    if kind.contains(".reaction.") {
        return records(data, "reaction", "reactions")
            .into_iter()
            .filter_map(name)
            .filter_map(|r| Some(Change::Reacted(r.split_once("/reactions/")?.0.to_string())))
            .collect();
    }
    if kind.contains(".membership.") {
        return vec![Change::Members];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: u64 = 100 * DAY;
    const EVERY: u64 = 360 * MINUTE;

    #[test]
    fn a_space_never_read_is_read_by_its_walk() {
        assert_eq!(plan(None, Some(NOW), NOW, EVERY), Plan::FirstRead);
    }

    /// A space with no new message costs nothing until its changes are
    /// due; one with a new message has them read now.
    #[test]
    fn a_quiet_space_waits_and_a_busy_one_does_not() {
        let read = NOW - MINUTE;
        assert_eq!(
            plan(Some(read), Some(read - DAY), NOW, EVERY),
            Plan::Nothing
        );
        assert_eq!(
            plan(Some(read), Some(read + 1), NOW, EVERY),
            Plan::Read { from: read }
        );
        let long_ago = NOW - EVERY;
        assert_eq!(
            plan(Some(long_ago), None, NOW, EVERY),
            Plan::Read { from: long_ago }
        );
        assert_eq!(plan(Some(read), None, NOW, 0), Plan::Read { from: read });
    }

    /// The feed keeps 28 days: a space last read further back than the
    /// run may ask has its messages read again instead.
    #[test]
    fn a_feed_out_of_reach_is_a_reread() {
        let from = NOW - REACH - 1;
        assert_eq!(plan(Some(from), None, NOW, EVERY), Plan::Reread { from });
        let from = NOW - REACH;
        assert_eq!(plan(Some(from), None, NOW, EVERY), Plan::Read { from });
    }

    #[test]
    fn read_up_to_is_the_top_of_the_newest_span() {
        let span = |lo: u64, hi: u64| Span::new(history_walk::key(lo), history_walk::key(hi));
        assert_eq!(read_up_to(&[]), None);
        assert_eq!(read_up_to(&[span(5, 9), span(1, 3)]), Some(9));
    }

    /// The event bodies as Google documents them, one of each kind and a
    /// batch.
    #[test]
    fn each_event_says_what_it_changes() {
        let m = json!({"name": "spaces/A/messages/m1", "text": "Engage."});
        let created = json!({"eventType": "google.workspace.chat.message.v1.created",
                             "messageCreatedEventData": {"message": m}});
        assert_eq!(changes(&created), [Change::Message(m.clone())]);
        let batch = json!({"eventType": "google.workspace.chat.message.v1.batchUpdated",
                           "messageBatchUpdatedEventData": {"messages": [{"message": m}, {"message": m}]}});
        assert_eq!(changes(&batch).len(), 2);
        let deleted = json!({"eventType": "google.workspace.chat.message.v1.deleted",
                             "messageDeletedEventData": {"message": {"name": "spaces/A/messages/m1"}}});
        assert_eq!(
            changes(&deleted),
            [Change::Deleted("spaces/A/messages/m1".into())]
        );
        let reacted = json!({"eventType": "google.workspace.chat.reaction.v1.created",
                             "reactionCreatedEventData": {"reaction":
                                 {"name": "spaces/A/messages/m1/reactions/r1"}}});
        assert_eq!(
            changes(&reacted),
            [Change::Reacted("spaces/A/messages/m1".into())]
        );
        let joined = json!({"eventType": "google.workspace.chat.membership.v1.created",
                            "membershipCreatedEventData": {"membership": {"name": "spaces/A/members/1"}}});
        assert_eq!(changes(&joined), [Change::Members]);
        assert!(
            changes(&json!({"eventType": "google.workspace.chat.space.v1.updated"})).is_empty()
        );
    }
}
