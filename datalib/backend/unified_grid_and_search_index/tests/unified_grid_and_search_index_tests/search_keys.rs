//! What the keys for where a row lives find in the TNG library, as
//! `docs/dev/plans/containers_as_nodes.md` has them: `channel:` keeps
//! every row under a channel of that name, `subject:` every row under a
//! document of that name, and `under:` a node and every row
//! under it. Each case names rows it must find and rows it must not, by
//! their source's own id.

use std::collections::HashSet;

use datalib_store_dump::open_readonly;
use datalib_unified_grid_and_search_index::dolt_repo::DoltRepo;
use datalib_unified_grid_and_search_index::query::parse_query;
use datalib_unified_grid_and_search_index::repo::IndexRepo;
use sqlx::SqlitePool;

use crate::container_answers::library;
use crate::fixture_db_snapshot::fixture_db_path;
use datalib_sql::test_sql;

/// A grid row by `(source_id, kind, upstream_id)`.
type Row = (&'static str, &'static str, &'static str);

const SLACK_BRIDGE: Row = ("slack", "Slack Channel", "C_BRIDGE");
const SLACK_BRIDGE_THREAD: Row = ("slack", "Slack Thread", "C_BRIDGE#12604000400.000400");
const SLACK_BRIDGE_MESSAGE: Row = ("slack", "Slack Message", "C_BRIDGE#12604000100.000100");
const SLACK_BRIDGE_REACTION: Row = (
    "slack",
    "Slack Reaction",
    "C_BRIDGE#12604000400.000400#shield#U_PICARD",
);
const SLACK_RED_ALERT_THREAD: Row = ("slack", "Slack Thread", "C_BRIDGE#12604001200.001200");
const SLACK_RED_ALERT: Row = ("slack", "Slack Message", "C_BRIDGE#12604001200.001200");
const SLACK_ENGINEERING_MESSAGE: Row = ("slack", "Slack Message", "C_ENG#12604000450.000450");
const SLACK_TEN_FORWARD_THREAD: Row = ("slack", "Slack Thread", "C_TENFWD#12604000600.000600");

const DISCORD_ENTERPRISE_BRIDGE: Row = ("discord", "Discord Channel", "1224632665374721701");
const DISCORD_ACADEMY_BRIDGE: Row = ("discord", "Discord Channel", "1224637195223041701");
const DISCORD_BRIDGE_MESSAGE: Row = ("discord", "Discord Message", "1235153741414401701");
const DISCORD_RIFT_THREAD: Row = ("discord", "Discord Chat", "1235156257996801702");
const DISCORD_RIFT_MESSAGE: Row = ("discord", "Discord Message", "1235157767946241703");
const DISCORD_TEN_FORWARD_MESSAGE: Row = ("discord", "Discord Message", "1235304736358401701");

const GOOGLE_CHAT_SENIOR_STAFF: Row = ("google-chat", "Google Chat Space", "spaces/AAAAStaff01");
const GOOGLE_CHAT_SENIOR_STAFF_MESSAGE: Row = (
    "google-chat",
    "Google Chat Message",
    "spaces/AAAAStaff01/messages/m1.m1",
);
const GOOGLE_CHAT_SENIOR_STAFF_REACTION: Row = (
    "google-chat",
    "Google Chat Reaction",
    "spaces/AAAAStaff01/messages/m1.m1#👍",
);
const GOOGLE_CHAT_GROUP: Row = ("google-chat", "Google Chat", "spaces/AAAAGroup01");
const GOOGLE_CHAT_RIKER_DM_MESSAGE: Row = (
    "google-chat",
    "Google Chat Message",
    "spaces/AAAARikerDM/messages/m1.m1",
);
const TAKEOUT_TEN_FORWARD: Row = ("google-takeout", "Google Chat Space", "AAAATenFwd");
const TAKEOUT_TEN_FORWARD_MESSAGE: Row =
    ("google-takeout", "Google Chat Message", "AAAATenFwd/N1/N1");
const TAKEOUT_BRIDGE_DM: Row = ("google-takeout", "Google Chat", "TNG-BRIDGE");

const NOTION_HANDBOOK: Row = (
    "notion",
    "Notion Page",
    "b1d6e000-1701-4d00-8000-000000000001",
);
const NOTION_ROSTER: Row = (
    "notion",
    "Notion Page",
    "b1d6e000-1701-4d00-8000-000000000002",
);
const NOTION_GAIN_COMMENT: Row = (
    "notion",
    "Notion Comment",
    "c0000001-1701-4d00-8000-000000000001",
);
const NOTION_MAKE_IT_SO_THREAD: Row = (
    "notion",
    "Notion Comment Thread",
    "d0000001-1701-4d00-8000-000000000002",
);
const NOTION_MAKE_IT_SO: Row = (
    "notion",
    "Notion Comment",
    "c0000001-1701-4d00-8000-000000000003",
);

const SIGNAL_BRIDGE_CREW: Row = (
    "signal",
    "Signal Chat",
    "group:e5703896d7fa1a842b27e722a257a2d4",
);
const WHATSAPP_BRIDGE_CREW: Row = ("whatsapp", "WhatsApp Chat", "bridge-crew@g.us");
const CALENDAR_BRIDGE_EVENT: Row = (
    "tng_calendar",
    "Event",
    "tng-risa-shore-leave@enterprise.test",
);
const CONTACTS_BRIDGE_CARD: Row = ("tng_contacts", "Contact", "tng-riker");
const EMAIL_BRIDGE_LABEL: Row = ("tng_email", "Email Label", "mbox-5dfc09e7c0685f33299b3753");
const EMAIL_BRIEFING: Row = ("tng_email", "Email", "19b8d627a801a2b0");
const EMAIL_BRIEFING_2: Row = ("tng_email", "Email", "19b8db4e0401a2b1");

/// A query, where `{node}` stands for the uuid of `node`.
struct Case {
    query: &'static str,
    node: Option<Row>,
    finds: &'static [Row],
    misses: &'static [Row],
}

const CASES: &[Case] = &[
    // `id:` finds an email by the `Message-ID` its sender stamped on it,
    // as well as by its source's own id; the same text pasted as free
    // text does not.
    Case {
        query: "id:briefing-001@enterprise.starfleet",
        node: None,
        finds: &[EMAIL_BRIEFING],
        misses: &[EMAIL_BRIEFING_2],
    },
    Case {
        query: "id:19b8d627a801a2b0",
        node: None,
        finds: &[EMAIL_BRIEFING],
        misses: &[EMAIL_BRIEFING_2],
    },
    Case {
        query: "briefing-001@enterprise.starfleet",
        node: None,
        finds: &[],
        misses: &[EMAIL_BRIEFING],
    },
    // A channel's name is stored without Slack's and Discord's `#`, and
    // the key keeps what is under the channel, whatever its document is
    // called: Discord's threads under #bridge carry their own names.
    Case {
        query: "channel:bridge",
        node: None,
        finds: &[
            SLACK_BRIDGE,
            SLACK_BRIDGE_THREAD,
            SLACK_BRIDGE_MESSAGE,
            SLACK_BRIDGE_REACTION,
            DISCORD_ENTERPRISE_BRIDGE,
            DISCORD_ACADEMY_BRIDGE,
            DISCORD_BRIDGE_MESSAGE,
            DISCORD_RIFT_THREAD,
            DISCORD_RIFT_MESSAGE,
        ],
        misses: &[
            SLACK_ENGINEERING_MESSAGE,
            SLACK_TEN_FORWARD_THREAD,
            DISCORD_TEN_FORWARD_MESSAGE,
            SIGNAL_BRIDGE_CREW,
            WHATSAPP_BRIDGE_CREW,
        ],
    },
    // `channel:` is about channels: a calendar, an address book's group
    // and an email label of that name are other kinds of place.
    Case {
        query: "channel:Bridge",
        node: None,
        finds: &[],
        misses: &[
            CALENDAR_BRIDGE_EVENT,
            CONTACTS_BRIDGE_CARD,
            EMAIL_BRIDGE_LABEL,
        ],
    },
    // A named Google Chat space is one document, and `channel:` finds it
    // and every row in it; a group chat or a direct message is no channel.
    Case {
        query: r#"channel:"Senior Staff""#,
        node: None,
        finds: &[
            GOOGLE_CHAT_SENIOR_STAFF,
            GOOGLE_CHAT_SENIOR_STAFF_MESSAGE,
            GOOGLE_CHAT_SENIOR_STAFF_REACTION,
        ],
        misses: &[GOOGLE_CHAT_GROUP, GOOGLE_CHAT_RIKER_DM_MESSAGE],
    },
    // Takeout's copy of a named space is found the same way.
    Case {
        query: r#"channel:"Ten Forward regulars""#,
        node: None,
        finds: &[TAKEOUT_TEN_FORWARD, TAKEOUT_TEN_FORWARD_MESSAGE],
        misses: &[TAKEOUT_BRIDGE_DM],
    },
    Case {
        query: "channel:*",
        node: None,
        finds: &[GOOGLE_CHAT_SENIOR_STAFF, TAKEOUT_TEN_FORWARD],
        misses: &[GOOGLE_CHAT_GROUP, TAKEOUT_BRIDGE_DM],
    },
    // A Discord thread is a document under its channel.
    Case {
        query: r#"subject:"The temporal rift""#,
        node: None,
        finds: &[DISCORD_RIFT_THREAD, DISCORD_RIFT_MESSAGE],
        misses: &[DISCORD_BRIDGE_MESSAGE, DISCORD_ENTERPRISE_BRIDGE],
    },
    // A Slack thread is named for its first message, not its channel.
    Case {
        query: r#"subject:"Shields up. Red alert.""#,
        node: None,
        finds: &[SLACK_RED_ALERT_THREAD, SLACK_RED_ALERT],
        misses: &[SLACK_BRIDGE_MESSAGE, SLACK_BRIDGE_THREAD, SLACK_BRIDGE],
    },
    // A Notion page keeps its comments, which sit in threads under it,
    // and its subpages; a subpage keeps neither its parent nor the
    // parent's comments.
    Case {
        query: r#"subject:"Bridge Operations Handbook""#,
        node: None,
        finds: &[
            NOTION_HANDBOOK,
            NOTION_GAIN_COMMENT,
            NOTION_MAKE_IT_SO,
            NOTION_ROSTER,
        ],
        misses: &[SLACK_BRIDGE_MESSAGE],
    },
    Case {
        query: r#"subject:"Shift Roster""#,
        node: None,
        finds: &[NOTION_ROSTER],
        misses: &[NOTION_HANDBOOK, NOTION_GAIN_COMMENT],
    },
    // A Notion comment thread is named for its first comment, so a page's
    // threads are told apart.
    Case {
        query: r#"subject:"Make it so.""#,
        node: None,
        finds: &[NOTION_MAKE_IT_SO_THREAD, NOTION_MAKE_IT_SO],
        misses: &[NOTION_HANDBOOK, NOTION_GAIN_COMMENT],
    },
    // A container node and everything under it.
    Case {
        query: "under:{node}",
        node: Some(SLACK_BRIDGE),
        finds: &[
            SLACK_BRIDGE,
            SLACK_BRIDGE_THREAD,
            SLACK_BRIDGE_MESSAGE,
            SLACK_BRIDGE_REACTION,
        ],
        misses: &[SLACK_ENGINEERING_MESSAGE, SLACK_TEN_FORWARD_THREAD],
    },
    // A document node and its rows.
    Case {
        query: "under:{node}",
        node: Some(DISCORD_RIFT_THREAD),
        finds: &[DISCORD_RIFT_THREAD, DISCORD_RIFT_MESSAGE],
        misses: &[DISCORD_BRIDGE_MESSAGE, DISCORD_ENTERPRISE_BRIDGE],
    },
];

/// The uuid of `row`, which the fixture holds exactly once: a row a case
/// names that is not there would make its miss pass for nothing.
async fn uuid_of(pool: &SqlitePool, row: Row) -> String {
    let (source, kind, upstream_id) = row;
    let found: Vec<String> = test_sql!(
        "SELECT uuid FROM datalib_nodes WHERE source_id = ? AND kind = ? AND upstream_id = ?"
    )
    .query_scalar()
    .bind(source)
    .bind(kind)
    .bind(upstream_id)
    .fetch_all(pool)
    .await
    .expect("look up a row");
    assert_eq!(found.len(), 1, "{row:?} is one row of the fixture");
    found.into_iter().next().unwrap()
}

/// Every case runs and every wrong answer is listed, so one run shows how
/// far the keys are from the plan.
#[tokio::test(flavor = "multi_thread")]
async fn the_keys_for_where_a_row_lives_find_what_is_under_it() {
    let root = library(&fixture_db_path());
    let pool = open_readonly(&datalib_core::layout::grid_index_db(&root)).await;
    let repo = DoltRepo::open(root.clone()).await.expect("open the repo");
    let mut wrong = Vec::new();
    for case in CASES {
        let query = match case.node {
            Some(node) => case.query.replace("{node}", &uuid_of(&pool, node).await),
            None => case.query.to_string(),
        };
        let parsed = parse_query(&query);
        if let Some(why) = parsed.refusal() {
            wrong.push(format!("{query}: refused: {why}"));
            continue;
        }
        let found: HashSet<String> = repo
            .ordered_uuids(&parsed, &[], &[])
            .await
            .unwrap_or_else(|e| panic!("{query}: {e}"))
            .uuids
            .into_iter()
            .collect();
        for &row in case.finds {
            if !found.contains(&uuid_of(&pool, row).await) {
                wrong.push(format!("{query}: does not find {row:?}"));
            }
        }
        for &row in case.misses {
            if found.contains(&uuid_of(&pool, row).await) {
                wrong.push(format!("{query}: finds {row:?}"));
            }
        }
    }
    pool.close().await;
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}
