//! A row of a message CSV as an item, and its conversation.

use datalib_etl_chat_common::render::RenderProfile;
use datalib_etl_chat_common::types::{
    own_stamp_ms, AuthorKind, NamedPerson, NormalizedChat, NormalizedChatItem,
};
use datalib_etl_chat_common::Layout;
use datalib_etl_render::blocks::typed;
use datalib_handle::Handle;
use datalib_schema::providers::Provider;
use serde_json::Value;

use crate::ids;
use crate::raw::{field, parse_date_ms};

/// Bump when what this crate writes changes, so that all of it is written
/// again.
pub const RENDER_VERSION: u32 = 25;

pub const SOURCE_LABEL: &str = "LinkedIn";

pub fn profile() -> RenderProfile {
    RenderProfile {
        stamp_precision: ids::STAMP_PRECISION,
        provider: Provider::Linkedin,
        source_label: SOURCE_LABEL.to_string(),
        chat_kind: crate::kinds::LINKEDIN_CHAT,
        message_kind: crate::kinds::LINKEDIN_MESSAGE,
        reaction_kind: crate::kinds::LINKEDIN_REACTION,
        chat_entity_kind: ids::KIND_CONVERSATION,
        render_version: RENDER_VERSION,
        layout: Layout::Chat,
        remote_media: None,
    }
}

/// The message in the row `id` of `table`. Its sender's name stays in it:
/// a sender need not be a connection, and only a connection has a card.
pub fn message(source_id: &str, table: &str, id: &str, row: &Value) -> NormalizedChatItem {
    let mut problems = Vec::new();
    let date_ms = own_stamp_ms(field(row, "DATE"), "DATE", parse_date_ms, &mut problems);
    let from = field(row, "FROM");
    let sender = field(row, "SENDER PROFILE URL");
    NormalizedChatItem {
        author_handle: sender.and_then(Handle::linkedin_profile_url),
        author_kind: match from {
            Some(_) => AuthorKind::Named,
            None => AuthorKind::Unknown,
        },
        author_display: from.unwrap_or("Unknown").to_string(),
        text: typed(row["CONTENT"].as_str().unwrap_or("")),
        problems,
        ..NormalizedChatItem::new(ids::message(source_id, table, id, date_ms), date_ms)
    }
}

/// The conversation `id` of `table`, called what `row`, a message of it,
/// says it is; with no title, after the people that row is from and to.
pub fn chat(source_id: &str, table: &str, id: &str, row: &Value) -> NormalizedChat {
    let id = ids::conversation(source_id, table, id);
    if let Some(title) = field(row, "CONVERSATION TITLE") {
        return NormalizedChat::new(id, title.to_string());
    }
    let people = people(row);
    let names: Vec<&str> = people.iter().map(|p| p.shown.as_str()).collect();
    let display = match names.as_slice() {
        [] => "LinkedIn conversation".to_string(),
        names => names.join(", "),
    };
    NormalizedChat {
        named_after: people,
        ..NormalizedChat::new(id, display)
    }
}

/// Who a message is from, then everyone it is to. `TO` and `RECIPIENT
/// PROFILE URLS` are lists, read as pairs only where they are as long as
/// each other: a comma can be in a name.
fn people(row: &Value) -> Vec<NamedPerson> {
    let list = |column| -> Vec<&str> { field(row, column).unwrap_or("").split(',').collect() };
    let (names, urls) = (list("TO"), list("RECIPIENT PROFILE URLS"));
    let url_of = |i: usize| (names.len() == urls.len()).then(|| urls[i]);
    let to = names.iter().enumerate().map(|(i, name)| (*name, url_of(i)));
    let from = field(row, "FROM").map(|name| (name, field(row, "SENDER PROFILE URL")));
    let people = from.into_iter().chain(to);
    people
        .map(|(name, url)| NamedPerson {
            shown: name.trim().to_string(),
            handle: url.and_then(Handle::linkedin_profile_url),
        })
        .filter(|p| !p.shown.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn named(row: Value) -> (String, Vec<(String, Option<Handle>)>) {
        let chat = chat("li", "messages", "c1", &row);
        let people = chat.named_after.into_iter().map(|p| (p.shown, p.handle));
        (chat.display, people.collect())
    }

    /// The people of an untitled conversation are the same chips their
    /// connections are.
    #[test]
    fn an_untitled_conversation_is_named_after_its_people_by_profile() {
        let mut row = json!({
            "CONVERSATION TITLE": "",
            "FROM": "Jean-Luc Picard",
            "SENDER PROFILE URL": "https://www.linkedin.com/in/jlpicard",
            "TO": "William Riker,Data",
            "RECIPIENT PROFILE URLS":
                "https://www.linkedin.com/in/wriker,https://www.linkedin.com/in/data",
        });
        let picard = ("Jean-Luc Picard".into(), Handle::linkedin("jlpicard"));
        let riker = ("William Riker".into(), Handle::linkedin("wriker"));
        let data = ("Data".into(), Handle::linkedin("data"));
        let (name, people) = named(row.clone());
        assert_eq!(name, "Jean-Luc Picard, William Riker, Data");
        assert_eq!(people, [picard.clone(), riker, data]);

        // Which address is whose is not known.
        row["TO"] = json!("Angelica Lim, Ph.D.,Data,Q");
        let (_, people) = named(row.clone());
        assert_eq!(people[0], picard);
        assert!(people[1..].iter().all(|(_, handle)| handle.is_none()));

        row["CONVERSATION TITLE"] = json!("Bridge");
        assert_eq!(named(row), ("Bridge".to_string(), Vec::new()));
        assert_eq!(named(json!({})).0, "LinkedIn conversation");
    }

    #[test]
    fn a_sender_is_named_and_is_their_profile_where_the_row_gives_it() {
        let by = |row| {
            let m = message("li", "messages", "r1", &row);
            (m.author_display, m.author_handle, m.author_kind)
        };
        let picard = json!({"FROM": "Jean-Luc Picard",
                            "SENDER PROFILE URL": "https://www.linkedin.com/in/jlpicard"});
        let handle = Handle::linkedin("jlpicard");
        let want = ("Jean-Luc Picard".to_string(), handle, AuthorKind::Named);
        assert_eq!(by(picard), want);
        let want = ("Q".to_string(), None, AuthorKind::Named);
        assert_eq!(by(json!({ "FROM": "Q" })), want);
        let want = ("Unknown".to_string(), None, AuthorKind::Unknown);
        assert_eq!(by(json!({})), want);
    }

    #[test]
    fn a_blank_date_is_no_stamp_and_one_that_will_not_read_a_problem() {
        let dated = |date| message("li", "messages", "r1", &json!({ "DATE": date }));
        let blank = dated("");
        assert_eq!((blank.date_ms, blank.problems.len()), (None, 0));
        let odd = dated("stardate 47988");
        assert_eq!((odd.date_ms, odd.problems.len()), (None, 1));
    }
}
