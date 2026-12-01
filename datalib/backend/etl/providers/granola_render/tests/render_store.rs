//! TNG meetings written into a real raw store the way the download
//! writes them, then read back and rendered: the store reads (JSONB
//! payloads, the diff that narrows a run to the meetings that changed)
//! are what the unit tests cannot reach.

use std::collections::HashSet;

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl_granola::ingest::db::{self, Stamp};
use datalib_etl_granola::ingest::schema_raw::{AccountT, MeetingsT, TranscriptsT, ACCOUNT_ROW};
use datalib_etl_granola::ingest::RawDb;
use datalib_etl_granola_render::meeting::{lines, Meeting};
use datalib_etl_granola_render::render::build;
use datalib_etl_granola_render::store;
use datalib_etl_render::inputs::{Inputs, RawRange};
use datalib_time::IsoOffsetTimestamp;
use serde_json::{json, Value};

const FARPOINT: &str = "5e1f0c0d-0000-4000-8000-000000000001";
const ENGINEERING: &str = "5e1f0c0d-0000-4000-8000-000000000002";

fn meeting(id: &str, title: &str, summary: &str) -> (String, Value) {
    (
        id.to_string(),
        json!({"meeting": format!(
            "<meeting id=\"{id}\" title=\"{title}\" meeting_at=\"2026-09-28T09:00:00+02:00\" \
             updated_at=\"2026-09-28T09:44:21.152+02:00\" organizer=\"picard@enterprise.test\">\n\
             <known_participants>\nJean-Luc Picard (picard@enterprise.test)\n</known_participants>\n\
             <private_notes status=\"empty\" />\n<transcript available=\"true\">read it</transcript>\n\
             <summary>\n{summary}\n</summary>\n</meeting>"
        )}),
    )
}

async fn put(db: &RawDb, meetings: Vec<(String, Value)>, transcripts: Vec<(String, Value)>) {
    let now = IsoOffsetTimestamp::now_local();
    let mut tx = db.pool().begin().await.unwrap();
    let account = json!({"email": "picard@enterprise.test", "mcp_plan": "paid"});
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_meeting_renders_its_summary_and_every_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ingest").join("entities.doltlite_db");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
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

    let db = RawDb::open_reader(&path, None)
        .await
        .unwrap()
        .expect("committed");
    let s = store::load(&db, RawRange::cold()).await.unwrap();
    assert_eq!(s.render, None, "a cold run renders everything");
    assert_eq!(s.account_email(), Some("picard@enterprise.test"));
    let transcript = store::transcript(&db, FARPOINT).await.unwrap().unwrap();
    assert!(store::transcript(&db, ENGINEERING).await.unwrap().is_none());
    db.close().await;

    let m = Meeting::from_payload(&s.meetings[FARPOINT]).unwrap();
    let turns = lines(&transcript).unwrap();
    let doc = build(
        "granola",
        &m,
        Some(&turns),
        s.account_email(),
        &Inputs::default(),
    );
    let md: String = doc.sections.iter().map(|x| x.md.as_str()).collect();
    let at = |needle: &str| {
        md.find(needle)
            .unwrap_or_else(|| panic!("no {needle:?} in:\n{md}"))
    };
    assert!(at("## Summary") < at("Investigate the station"));
    assert!(at("Investigate the station") < at("## Transcript"));
    assert!(at("Mister Data") < at("Very little") && at("Very little") < at("Then we shall"));
    assert_eq!(doc.rows.len(), 4, "the meeting and its three turns");
    assert_eq!(
        doc.rows[0].account.as_deref(),
        Some("picard@enterprise.test")
    );
}

/// A new transcript page for one meeting names that meeting, and only it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_render_narrows_to_the_meetings_whose_rows_moved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ingest").join("entities.doltlite_db");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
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

    let db = RawDb::open_reader(&path, None)
        .await
        .unwrap()
        .expect("committed");
    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&first),
        pin: None,
        stale: Some(&stale),
    };
    let s = store::load(&db, range).await.unwrap();
    db.close().await;
    assert_eq!(s.render, Some(HashSet::from([FARPOINT.to_string()])));
}
