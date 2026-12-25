//! The raw tables, one for each CSV of an export, and what their rows say.
//! Every row is its CSV's columns as one JSON object.

use std::sync::LazyLock;

use datalib_etl_linkedin::ingest::schema_raw::KNOWN_FILES;
use datalib_etl_organize::{json, text, Column, Table};
use datalib_handle::Handle;
use serde_json::Value;

const ROW: &[Column] = &[json("payload")];

/// A CSV of messages: those with other members, and those with each of
/// LinkedIn's assistants, which number their conversations on their own.
pub struct Feed {
    pub messages: Table,
    /// Which conversation each of its messages is in.
    pub chats: Table,
    /// The function that makes the node of each conversation.
    pub chat: &'static str,
}

macro_rules! feed {
    ($table:literal) => {
        Feed {
            messages: csv($table),
            chats: Table {
                name: concat!("organize_", $table, "_by_chat"),
                // The raw row of the message.
                key: "message",
                // Its `CONVERSATION ID`.
                columns: &[text("chat").indexed()],
            },
            chat: concat!($table, "_chat"),
        }
    };
}

pub static FEEDS: [Feed; 5] = [
    feed!("messages"),
    feed!("guide_messages"),
    feed!("learning_coach_messages"),
    feed!("learningcoachmessages"),
    feed!("learning_role_play_messages"),
];

const fn csv(name: &'static str) -> Table {
    Table {
        name,
        key: "id",
        columns: ROW,
    }
}

/// The account's addresses.
pub static EMAILS: Table = csv("email_addresses");
/// By profile URL.
pub static CONNECTIONS: Table = csv("connections");
/// The account's own posts, by link.
pub static SHARES: Table = csv("shares");
/// What the account wrote on posts, its own and others'.
pub static COMMENTS: Table = csv("comments");
/// By name.
pub static SKILLS: Table = csv("skills");

/// The tables no page shows, whose rows are only counted.
pub static NOT_SHOWN: LazyLock<Vec<Table>> = LazyLock::new(|| {
    let shown: Vec<&str> = shown().map(|t| t.name).collect();
    let rest = KNOWN_FILES.iter().filter(|f| !shown.contains(&f.table));
    rest.map(|f| Table {
        name: f.table,
        key: "id",
        columns: &[],
    })
    .collect()
});

pub fn shown() -> impl Iterator<Item = &'static Table> {
    let feeds = FEEDS.iter().map(|feed| &feed.messages);
    feeds.chain([&EMAILS, &CONNECTIONS, &SHARES, &COMMENTS, &SKILLS])
}

/// A column of a CSV row, trimmed; none where it is blank.
pub fn field<'a>(row: &'a Value, column: &str) -> Option<&'a str> {
    let said = row.get(column)?.as_str()?.trim();
    (!said.is_empty()).then_some(said)
}

/// LinkedIn's `2026-06-16 22:11:33 UTC`, or the same without the zone.
pub fn parse_date_ms(s: &str) -> Option<i64> {
    let s = s.trim().trim_end_matches(" UTC").trim();
    datalib_time::parse_custom_strftime_assumed_utc(s, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.to_unix_millis())
}

/// The primary address, else the first listed: the one thing in an export
/// that names whose it is.
pub fn owner(emails: &[Value]) -> Option<Handle> {
    let primary = |p: &&Value| field(p, "Primary").is_some_and(|v| v.eq_ignore_ascii_case("yes"));
    let row = emails.iter().find(primary).or_else(|| emails.first())?;
    Handle::email(field(row, "Email Address")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_linkedin::ingest::schema_raw::message_tables;
    use serde_json::json;

    #[test]
    fn every_message_table_is_a_feed() {
        let mut feeds: Vec<&str> = FEEDS.iter().map(|f| f.messages.name).collect();
        let mut tables = message_tables();
        feeds.sort();
        tables.sort();
        assert_eq!(feeds, tables);
    }

    /// One left out would never be read, and nothing would say so.
    #[test]
    fn every_table_of_an_export_is_shown_or_counted() {
        let all: Vec<&str> = shown().chain(&*NOT_SHOWN).map(|t| t.name).collect();
        assert_eq!(all.len(), KNOWN_FILES.len());
        assert!(KNOWN_FILES.iter().all(|f| all.contains(&f.table)));
    }

    #[test]
    fn the_owner_is_the_primary_address_else_the_first() {
        let email =
            |address: &str, primary: &str| json!({"Email Address": address, "Primary": primary});
        let both = [email("old@x.test", "No"), email("me@x.test", "Yes")];
        assert_eq!(owner(&both), Handle::email("me@x.test"));
        assert_eq!(owner(&both[..1]), Handle::email("old@x.test"));
        assert_eq!(owner(&[]), None);
    }

    /// A date that will not read is no stamp, not the epoch.
    #[test]
    fn a_date_reads_with_or_without_its_zone_or_not_at_all() {
        let want = datalib_time::parse_strict("2026-06-16T22:11:33+00:00").unwrap();
        let want = Some(want.to_unix_millis());
        assert_eq!(parse_date_ms("2026-06-16 22:11:33 UTC"), want);
        assert_eq!(parse_date_ms("2026-06-16 22:11:33"), want);
        for bad in ["", "   ", "not a date", "2026-06-16", "16/06/2026 22:11:33"] {
            assert_eq!(parse_date_ms(bad), None, "{bad:?}");
        }
    }
}
