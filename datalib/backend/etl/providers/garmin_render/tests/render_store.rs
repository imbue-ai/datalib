//! What the TNG account's download comes to, and that a change to Garmin's
//! raw rows builds what a run from nothing would.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl_garmin::ingest::schema_raw::full_ddl;
use datalib_etl_garmin::ingest::{db_path_for, fetch, FetchOptions, RawDb};
use datalib_etl_garmin::synthesize::GarminSynth;
use datalib_etl_garmin_config::GarminApi;
use datalib_etl_garmin_render::daily::Family;
use datalib_etl_garmin_render::organize::Garmin;
use datalib_etl_garmin_render::pages::{
    activity_uuid, daily_log_uuid, document_uuid, listings_uuid, metric_page_uuid,
};
use datalib_etl_garmin_render::time_series;
use datalib_etl_organize_replay::{rendered, World};
use datalib_etl_time_series::{apply, EVER};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::Synthesizer;

const SOURCE: &str = "garmin";

fn garmin() -> Garmin {
    Garmin {
        source_id: SOURCE.to_string(),
    }
}

fn spec_path() -> PathBuf {
    let rel = "datalib/backend/etl/providers/garmin/tests/fixtures/garmin_tng/tng.json";
    if Path::new(rel).exists() {
        return PathBuf::from(rel);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../garmin/tests/fixtures/garmin_tng/tng.json")
}

async fn ingest(raw: &Path, playback: &Path) {
    GarminSynth::new(spec_path()).synthesize(playback).unwrap();
    let db = RawDb::open(&db_path_for(raw)).await.unwrap();
    let download = fetch(FetchOptions {
        db: db.clone(),
        latchkey: Default::default(),
        api: GarminApi {
            since: Some("2369-04-01".into()),
            ..Default::default()
        },
        today: jiff::civil::date(2369, 4, 15),
        progress: Progress::noop(),
        control: DownloadControl::default(),
        sealer: None,
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    });
    let s = playback::scope(playback, download).await.unwrap();
    assert_eq!(s.errors, 0, "{}", s.line());
    // The ingest step commits at the end of its run; do the same here so
    // the render's pin has a HEAD to read at.
    datalib_etl::doltlite_raw::commit_run(db.pool(), "test ingest")
        .await
        .unwrap();
    db.close().await;
}

/// A chart of `ids`, as a page has it.
fn chart(ids: Vec<String>) -> String {
    let chart = datalib_etl_timeseries_render::time_series::time_series_chart(&ids);
    datalib_etl_render::blocks::draw(&[chart])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tng_account_is_its_pages() {
    let td = tempfile::tempdir().unwrap();
    let raw = td.path().join(SOURCE).join("ingest");
    std::fs::create_dir_all(&raw).unwrap();
    ingest(&raw, &td.path().join("playback")).await;
    let out = rendered(&garmin(), &raw).await.unwrap();

    let documents = out.nodes.iter().filter(|n| n.is_document);
    let mut titles: Vec<&str> = documents.map(|n| n.name.as_deref().unwrap()).collect();
    titles.sort();
    assert_eq!(
        titles,
        [
            "Cycling: Deck 12 to Engineering",
            "Daily log — Jean-Luc Picard",
            "Heart rate and HRV — Jean-Luc Picard",
            "Holodeck run: Dixon Hill",
            "Records and badges — Jean-Luc Picard",
            "Sleep — Jean-Luc Picard",
            "Steps and activity — Jean-Luc Picard",
            "Stress and Body Battery — Jean-Luc Picard",
            "Weight and devices — Jean-Luc Picard",
        ],
        "the TNG account has no respiration, SpO2 or training data, so those pages are left out"
    );

    let overview = out.node("Garmin Weight", SOURCE);
    assert_eq!(overview.author.as_deref(), Some("Jean-Luc Picard"));
    assert!(overview.preview.contains("77.6 kg"), "{}", overview.preview);
    let first = overview.created_at.as_deref().unwrap();
    assert!(first.ends_with("+00:00"), "{first}");
    let md = &out.pages[&document_uuid(SOURCE)];
    assert!(
        md.contains(">Weight and devices — Jean-Luc Picard</h1>"),
        "{md}"
    );
    assert!(md.contains("**77.6 kg**"), "{md}");
    assert!(
        md.contains(&chart(time_series::weight_chart(SOURCE))),
        "{md}"
    );
    assert!(
        md.contains("| <time datetime=\"2369-04-14T"),
        "table row for the latest weigh-in:\n{md}"
    );
    assert!(md.contains("INDEX_SCALE"), "{md}");
    assert!(md.contains("### Forerunner 265"), "{md}");

    let sleep = &out.pages[&metric_page_uuid(SOURCE, Family::Sleep)];
    let on = "<time datetime=\"2369-04-14\">Mon Apr 14th, 2369</time>";
    assert!(
        sleep.contains(&format!("**{on}:** Sleep score 84 · Asleep 7 h 20 min")),
        "{sleep}"
    );
    assert!(sleep.contains(&format!("| {on} | 84 | 7:20 |")), "{sleep}");
    for name in ["sleep_score", "sleep_total"] {
        let id = time_series::time_series_id(SOURCE, name);
        assert!(
            sleep.contains(&format!("data-time-series=\"{id}")),
            "{name}"
        );
    }

    let log = &out.pages[&daily_log_uuid(SOURCE)];
    let at = |date: &str| log.find(&format!("### <time datetime=\"{date}\"")).unwrap();
    assert!(at("2369-04-14") < at("2369-04-13"), "newest first");
    let day = out.node("Garmin Day", "2369-04-14");
    assert!(
        day.preview.starts_with(
            "2369-04-14 Asleep 7 h 20 min · Sleep score 84 · Resting HR 48 bpm · \
             HRV last night 61 ms · Steps 14,872 · Avg stress 29"
        ),
        "the headline leads, so the cut-short preview shows it: {}",
        day.preview
    );

    let run = out.node("Garmin Activity", "17010413001");
    assert_eq!(
        run.uuid,
        activity_uuid(SOURCE, "17010413001", Some(12600081000000))
    );
    assert_eq!(run.created_at.as_deref(), Some("2369-04-13T06:30:00+00:00"));
    assert!(run.preview.contains("Distance 8.05 km"), "{}", run.preview);
    let run = &out.pages[&run.uuid];
    assert!(run.contains("| Pace | 5:00 /km |"), "{run}");
    assert!(run.contains("| Device | Forerunner 265 |"), "{run}");
    let of_run = chart(time_series::activity_chart(SOURCE, "17010413001"));
    assert!(run.contains(&of_run), "its FIT file is held:\n{run}");

    let records = listings_uuid(SOURCE);
    let held = out
        .nodes
        .iter()
        .filter(|n| n.document_uuid.as_ref() == Some(&records));
    let mut kinds: Vec<&str> = held.map(|n| n.kind.as_str()).collect();
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "Garmin Badge",
            "Garmin Gear",
            "Garmin Record",
            "Garmin Records",
            "Garmin Workout",
            "Part",
            "Part",
            "Part",
            "Part",
        ]
    );
    let fastest = out
        .nodes
        .iter()
        .find(|n| n.kind == "Garmin Record")
        .unwrap();
    assert_eq!(
        fastest.preview,
        "Fastest 5 km 21:30 · Running · in Holodeck run: Dixon Hill"
    );
}

/// A day is read from several rows, an activity's page and a record's line
/// from others' rows, and every title from the account's.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_node_is_read_from_builds_it_again() {
    let world = World::new(garmin(), &full_ddl()).await;
    let daily = |metric: &str, payload: &str| {
        format!(
            "INSERT INTO garmin_daily (id, metric, calendar_date, payload) \
             VALUES ('{metric}#2369-04-13', '{metric}', '2369-04-13', jsonb('{payload}'))"
        )
    };
    let tree = world
        .after(&[
            &daily("daily_summary", r#"{"totalSteps": 14872}"#),
            &daily("heart_rate", r#"{"heartRateValues": [[1, 60]]}"#),
            &daily("stress", "null"),
            "INSERT INTO garmin_activities (id, payload) VALUES ('7', \
               jsonb('{\"activityName\": \"Dixon Hill\", \"deviceId\": 9}'))",
            "INSERT INTO garmin_items (id, kind, upstream_id, payload) VALUES \
               ('personal_records#1', 'personal_records', '1', \
                jsonb('{\"typeId\": 3, \"value\": 1290, \"activityId\": 7}')), \
               ('badges#2', 'badges', '2', jsonb('{\"badgeName\": \"First Contact\"}'))",
        ])
        .await;
    assert!(
        tree.contains("Garmin Day 2369-04-13 < Daily log — garmin"),
        "{tree:?}"
    );
    assert!(
        tree.contains("Part Badges < Records and badges — garmin"),
        "{tree:?}"
    );
    assert!(
        !tree.iter().any(|n| n.starts_with("Garmin Metrics Sleep")),
        "{tree:?}"
    );
    let records = listings_uuid(SOURCE);
    assert!(world.page(&records).contains("in Dixon Hill"));
    let has_devices = |tree: &BTreeSet<String>| tree.iter().any(|n| n.starts_with("Part Devices"));
    assert!(!has_devices(&tree), "{tree:?}");
    let activity = activity_uuid(SOURCE, "7", None);
    assert!(!world.page(&activity).contains("Device"));

    let tree = world
        .after(&[
            &daily("sleep", r#"{"dailySleepDTO": {"sleepTimeSeconds": 26400}}"#),
            "INSERT INTO garmin_devices (id, product_display_name, payload) \
               VALUES ('9', 'Tricorder', jsonb('{}'))",
            "INSERT INTO garmin_account (id, payload) \
               VALUES ('social_profile', jsonb('{\"fullName\": \"Data\"}'))",
            "UPDATE garmin_activities SET payload = \
               jsonb('{\"activityName\": \"The Big Goodbye\", \"deviceId\": 9}')",
            "DELETE FROM garmin_items WHERE kind = 'badges'",
        ])
        .await;
    assert!(tree.contains("Garmin Metrics Sleep — Data"), "{tree:?}");
    assert!(!tree.iter().any(|n| n.contains("Badges <")), "{tree:?}");
    assert!(has_devices(&tree), "{tree:?}");
    assert!(world.page(&activity).contains("| Device | Tricorder |"));
    assert!(world.page(&records).contains("in The Big Goodbye"));
    let log = world.page(&daily_log_uuid(SOURCE));
    assert!(
        log.contains("Asleep 7 h 20 min") && log.contains("Steps 14,872"),
        "{log}"
    );
    assert!(world.problems().await.is_empty());

    // Passes SQLite's `json()`, and is more than a number can hold.
    let tree = world
        .after(&[
            "UPDATE garmin_daily SET payload = jsonb('{\"totalSteps\": 1e999}') \
              WHERE metric = 'daily_summary'",
            "UPDATE garmin_items SET payload = jsonb('{\"value\": 1e999}')",
        ])
        .await;
    assert!(
        tree.contains("Garmin Day 2369-04-13 < Daily log — Data"),
        "{tree:?}"
    );
    assert!(
        !tree.iter().any(|n| n.starts_with("Garmin Record personal")),
        "{tree:?}"
    );
    let problems = world.problems().await;
    assert_eq!(problems.len(), 2, "{problems:?}");
}

/// The TNG account's time series land in a time-series store, the
/// run's FIT file's among them and the ride's, which is no FIT, named
/// as unreadable; a second render of an unchanged raw store writes no
/// row and no chunk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn time_series_are_stored_then_left_alone_when_nothing_moved() {
    use datalib_time_series_schema::TimeKind;

    let td = tempfile::tempdir().unwrap();
    let root = td.path();
    let raw = root.join(SOURCE).join("ingest");
    ingest(&raw, &root.join("playback")).await;

    let read = time_series::read(&raw, SOURCE).await.unwrap();
    let unreadable: Vec<&str> = read.unreadable.iter().map(|u| u.record.as_str()).collect();
    assert_eq!(unreadable, ["17010414002"]);
    let all = read.time_series;
    let run: Vec<&datalib_time_series_schema::TimeSeries> =
        all.iter().filter(|s| s.about_uuid.is_some()).collect();
    let names: Vec<&str> = run.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "heart_rate",
            "cadence",
            "distance",
            "enhanced_speed",
            "enhanced_altitude"
        ]
    );
    assert!(run
        .iter()
        .all(|s| s.points.len() == datalib_etl_garmin::synthesize::SYNTHETIC_FIT_SECONDS as usize));
    assert!(run[0].about_name.as_deref().unwrap().contains("2369-04-13"));
    let weight = all.iter().find(|s| s.name == "weight").unwrap();
    assert_eq!(weight.time_kind, TimeKind::Instant);
    assert!(weight.points.len() > 1);
    let resting = all.iter().find(|s| s.name == "resting_hr").unwrap();
    assert_eq!(
        (resting.time_kind, resting.unit.as_str()),
        (TimeKind::Day, "{beats}/min")
    );
    assert!(!resting.points.is_empty());
    let ids: BTreeSet<&str> = all.iter().map(|s| s.time_series_id.as_str()).collect();
    assert_eq!(ids.len(), all.len());

    let store = datalib_etl_time_series::store::open(
        &datalib_etl::layout::render_time_series_db(root, SOURCE),
        datalib_etl::doltlite_raw::StoreKind::TimeSeries,
    )
    .await
    .unwrap();
    let mut conn = store.acquire().await.unwrap();
    let first = apply(&mut conn, SOURCE, None, &[EVER], &all).await.unwrap();
    assert_eq!(first.written, all.len());
    assert!(first.chunks_written >= all.len());
    let again = time_series::read(&raw, SOURCE).await.unwrap().time_series;
    let second = apply(&mut conn, SOURCE, None, &[EVER], &again)
        .await
        .unwrap();
    assert_eq!(
        (second.written, second.unchanged, second.chunks_written),
        (0, all.len(), 0)
    );
    drop(conn);
    store.close().await;
}
