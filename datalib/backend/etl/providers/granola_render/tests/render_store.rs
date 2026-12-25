//! Whatever order a meeting's rows come, change and go in, the nodes are
//! the ones a run from nothing makes: `World` checks that after each change.

use std::collections::BTreeSet;

use datalib_etl_granola::ingest::schema_raw::full_ddl;
use datalib_etl_granola_render::{ids, organize::Granola};
use datalib_etl_organize_replay::World;
use serde_json::json;

const FARPOINT: &str = "5e1f0c0d-1701-4d00-8000-000000000001";
const PICARD: &str = "picard@enterprise.starfleet";

async fn world() -> World<Granola> {
    let source = Granola {
        source_id: "tng".into(),
        files_in: "tng/ingest".into(),
    };
    World::new(source, &full_ddl()).await
}

fn put(table: &str, id: &str, payload: serde_json::Value) -> String {
    let payload = payload.to_string().replace('\'', "''");
    format!("INSERT OR REPLACE INTO {table} (id, payload) VALUES ('{id}', jsonb('{payload}'))")
}

fn meeting(title: &str, summary: &str) -> String {
    let element = format!(
        "<meeting id=\"{FARPOINT}\" title=\"{title}\" meeting_at=\"2369-03-28T09:00:00+02:00\" \
         organizer=\"{PICARD}\">\n\
         <known_participants>\nJean-Luc Picard ({PICARD}), Data (data@enterprise.starfleet)\n\
         </known_participants>\n<private_notes status=\"empty\" />\n\
         <summary>\n{summary}\n</summary>\n</meeting>"
    );
    put("meetings", FARPOINT, json!({ "meeting": element }))
}

fn transcript(second_page: &str) -> String {
    let pages = json!({"pages": [
        {"transcript": "[09:00:04] Microphone: Mister Data, what do we know?\n\n\
                        [09:00:11] System audio (spk1): Very little, Captain."},
        {"transcript": second_page},
    ]});
    put("transcripts", FARPOINT, pages)
}

fn page(world: &World<Granola>) -> String {
    world.page(&ids::meeting("tng", FARPOINT).uuid)
}

/// Each of `parts` is on the page, after the one before it.
fn in_order(page: &str, parts: &[&str]) {
    let mut rest = page;
    for part in parts {
        let at = rest.find(part);
        let at = at.unwrap_or_else(|| panic!("no {part:?} left in:\n{page}"));
        rest = &rest[at + part.len()..];
    }
}

/// The transcript comes after the meeting did, is added to, and goes; the
/// meeting is renamed, and named by who the account is.
#[tokio::test(flavor = "multi_thread")]
async fn a_meeting_is_read_in_order_however_it_came() {
    let world = world().await;
    let account = put("account", PICARD, json!({ "email": PICARD }));
    world
        .after(&[&transcript(
            "[09:01:30] Microphone: Then we shall find out.",
        )])
        .await;
    world
        .after(&[&meeting("Farpoint briefing", "- Investigate")])
        .await;
    assert!(!page(&world).contains("## [Me](datalib:handle/me/self \"Me\")\n\nInvestigate"));
    let made = world.after(&[&account]).await;
    assert!(
        made.contains("Granola Meeting Farpoint briefing"),
        "{made:?}"
    );
    in_order(
        &page(&world),
        &[
            "Farpoint briefing",
            "Data",
            "Summary",
            "Investigate",
            "what do we know?",
            "System audio (spk1)",
            "Very little, Captain.",
            "Then we shall find out.",
        ],
    );
    let made = world
        .after(&[&meeting("Encounter at Farpoint", "- Investigate")])
        .await;
    assert!(made.contains("Granola Meeting Encounter at Farpoint"));
    world.after(&["DELETE FROM transcripts"]).await;
    assert!(!page(&world).contains("Very little"));
    assert_eq!(
        world.after(&["DELETE FROM meetings"]).await,
        BTreeSet::new()
    );
}

/// A meeting or a transcript that does not read is said, and the other is
/// still shown.
#[tokio::test(flavor = "multi_thread")]
async fn what_does_not_read_is_a_problem() {
    let world = world().await;
    world
        .after(&[
            &meeting("Farpoint briefing", "- Investigate"),
            &put("transcripts", FARPOINT, json!({"pages": 7})),
            &put("meetings", "m-2", json!({"meeting": "<meeting"})),
        ])
        .await;
    let found = [
        format!("undeserializable of transcripts:{FARPOINT}"),
        "undeserializable of meetings:m-2".to_string(),
    ];
    assert_eq!(world.problems().await, BTreeSet::from(found));
    assert!(page(&world).contains("Investigate"));
}
