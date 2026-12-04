//! TNG meetings written into a real raw store the way the download
//! writes them, then read back a page at a time and built into chats: the
//! store reads (JSONB payloads, one query per page, the diff that narrows
//! a run to the meetings that changed) are what the unit tests cannot
//! reach.

use std::collections::HashSet;
use std::path::Path;

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl_granola::ingest::db::{self, Stamp};
use datalib_etl_granola::ingest::schema_raw::{AccountT, MeetingsT, TranscriptsT, ACCOUNT_ROW};
use datalib_etl_granola::ingest::RawDb;
use datalib_etl_granola_render::render::build_chat;
use datalib_etl_granola_render::store::{self, Held, Store};
use datalib_etl_render::inputs::RawRange;
use datalib_time::IsoOffsetTimestamp;
use serde_json::{json, Value};

const FARPOINT: &str = "5e1f0c0d-1701-4d00-8000-000000000001";
const ENGINEERING: &str = "5e1f0c0d-1701-4d00-8000-000000000002";
const PICARD: &str = "picard@enterprise.starfleet";

fn meeting(id: &str, title: &str, summary: &str) -> (String, Value) {
    (
        id.to_string(),
        json!({"meeting": format!(
            "<meeting id=\"{id}\" title=\"{title}\" meeting_at=\"2369-03-28T09:00:00+02:00\" \
             updated_at=\"2369-03-28T09:44:21.152+02:00\" organizer=\"{PICARD}\">\n\
             <known_participants>\nJean-Luc Picard ({PICARD})\n</known_participants>\n\
             <private_notes status=\"empty\" />\n<transcript available=\"true\">read it</transcript>\n\
             <summary>\n{summary}\n</summary>\n</meeting>"
        )}),
    )
}

async fn put(db: &RawDb, meetings: Vec<(String, Value)>, transcripts: Vec<(String, Value)>) {
    let now = IsoOffsetTimestamp::now_local();
    let mut tx = db.pool().begin().await.unwrap();
    let account = json!({"email": PICARD, "mcp_plan": "paid"});
    db::write::<AccountT>(
        &mut tx,
        &[(ACCOUNT_ROW.into(), account)],
        Stamp::FirstSeen,
        &now,
    )
    .await
    .unwrap();
    db::write::<MeetingsT>(&mut tx, &meetings, Stamp::Fetched, &now)
        .await
        .unwrap();
    db::write::<TranscriptsT>(&mut tx, &transcripts, Stamp::Fetched, &now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

fn farpoint_transcript() -> (String, Value) {
    (
        FARPOINT.to_string(),
        json!({"pages": [
            {"transcript": "[09:00:04] Microphone: Mister Data, what do we know of Farpoint?\n\n[09:00:11] System audio (spk1): Very little, Captain.", "truncated": true, "next_offset": 120},
            {"transcript": "[09:01:30] Microphone: Then we shall find out.", "offset": 120, "truncated": false}
        ]}),
    )
}

/// The raw store's directory and the store file in it.
fn store_paths(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let tree = dir.join("ingest");
    std::fs::create_dir_all(&tree).unwrap();
    let db = tree.join("entities.doltlite_db");
    (tree, db)
}

/// Every meeting the store hands out, page after page, two to a page.
fn every_page(s: &Store) -> Vec<Vec<Held>> {
    let mut pages = s.pages(2);
    let mut out = Vec::new();
    while let Some(page) = s.next_page(&mut pages).unwrap() {
        assert!(page.unparsed.is_empty());
        out.push(page.conversations);
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_meeting_becomes_a_chat_with_every_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, path) = store_paths(dir.path());
    let db = RawDb::open(&path).await.unwrap();
    put(
        &db,
        vec![
            meeting(
                FARPOINT,
                "Farpoint briefing",
                "### Farpoint\n\n- Investigate the station",
            ),
            meeting(
                ENGINEERING,
                "Engineering status",
                "- Dilithium matrix realigned",
            ),
        ],
        vec![farpoint_transcript()],
    )
    .await;
    commit_run(db.pool(), "test fixture").await.unwrap();
    db.close().await;

    let s = store::open(&tree, "granola", RawRange::cold())
        .unwrap()
        .expect("committed");
    assert_eq!(s.render, None, "a cold run renders everything");
    assert_eq!(s.account.as_deref(), Some(PICARD));
    let pages = every_page(&s);
    s.close();
    assert_eq!(pages.len(), 1, "two meetings fit one page of two");
    let held = &pages[0];
    let ids: Vec<&str> = held.iter().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, [FARPOINT, ENGINEERING]);
    assert!(held[1].transcript.is_none());

    let mut unparsed = Vec::new();
    let chat = build_chat("granola", Some(PICARD), &held[0], &mut unparsed).unwrap();
    assert!(unparsed.is_empty());
    let items = &chat.render_units[0].items;
    let said: Vec<(&str, &str)> = items
        .iter()
        .map(|i| (i.author_display.as_str(), i.text.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        said,
        [
            ("Me", ""),
            ("Summary", "### Farpoint\n\n- Investigate the station"),
            ("Me", "Mister Data, what do we know of Farpoint?"),
            ("System audio (spk1)", "Very little, Captain."),
            ("Me", "Then we shall find out."),
        ]
    );
    assert!(chat.account_handles.iter().any(|h| h.value() == PICARD));
}

/// A new transcript for one meeting names that meeting, and only it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_render_narrows_to_the_meetings_whose_rows_moved() {
    let dir = tempfile::tempdir().unwrap();
    let (tree, path) = store_paths(dir.path());
    let db = RawDb::open(&path).await.unwrap();
    let both = vec![
        meeting(FARPOINT, "Farpoint briefing", "- Investigate"),
        meeting(ENGINEERING, "Engineering status", "- Realigned"),
    ];
    put(&db, both.clone(), Vec::new()).await;
    let first = commit_run(db.pool(), "first")
        .await
        .unwrap()
        .expect("a commit");
    put(&db, both, vec![farpoint_transcript()]).await;
    commit_run(db.pool(), "second").await.unwrap();
    db.close().await;

    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&first),
        pin: None,
        stale: Some(&stale),
    };
    let s = store::open(&tree, "granola", range)
        .unwrap()
        .expect("committed");
    assert_eq!(s.render, Some(HashSet::from([FARPOINT.to_string()])));
    let pages = every_page(&s);
    s.close();
    let ids: Vec<&str> = pages.iter().flatten().map(|h| h.id.as_str()).collect();
    assert_eq!(ids, [FARPOINT], "only the changed meeting is read");
}
