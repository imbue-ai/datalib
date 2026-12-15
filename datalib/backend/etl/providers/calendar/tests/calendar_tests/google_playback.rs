//! The Google Calendar download on fake TNG data. The reply envelope is
//! the one a live account returns; the events inside follow Google's API
//! reference for `singleEvents=false` (see `INGEST.md`).

use datalib_probe::{ProbeAsk, ProbeList};
use std::path::Path;

use datalib_etl::store_handle::RawStoreHandle;
use datalib_etl_calendar::ingest::google::{
    self, calendar_list_url, events_url, windowed_events_url,
};
use datalib_etl_calendar::ingest::{db_path_for, FetchSummary, RawDb, Window};
use datalib_etl_web::http::{HttpRequest, HttpResponse, LatchkeySettings};
use datalib_etl_web::playback;
use datalib_etl_web::synthesize::{json_response, write_fixture};
use datalib_sql::test_sql;
use serde_json::{json, Value};

pub(crate) const PRIMARY: &str = "picard@enterprise.test";
pub(crate) const AWAY: &str = "c_awayteam@group.calendar.google.com";

pub(crate) fn fixture(root: &Path, url: &str, resp: HttpResponse) {
    let req = HttpRequest::get(google::API.service, url).header("Accept", "application/json");
    write_fixture(root, &req, &resp).expect("write fixture");
}

pub(crate) fn page(items: Value, next_page: Option<&str>, next_sync: Option<&str>) -> HttpResponse {
    let mut v = json!({"kind": "calendar#events", "items": items});
    if let Some(p) = next_page {
        v["nextPageToken"] = json!(p);
    }
    if let Some(s) = next_sync {
        v["nextSyncToken"] = json!(s);
    }
    json_response(&v)
}

pub(crate) fn calendar_list(root: &Path) {
    calendar_list_of(root, true);
}

/// The account's calendars, with or without the away team's.
fn calendar_list_of(root: &Path, with_away: bool) {
    let mut items = vec![
        json!({"id": PRIMARY, "summary": PRIMARY, "primary": true, "timeZone": "America/Los_Angeles", "accessRole": "owner"}),
    ];
    if with_away {
        items.push(json!({"id": AWAY, "summary": "Away team", "timeZone": "America/Los_Angeles", "accessRole": "reader"}));
    }
    fixture(
        root,
        &calendar_list_url(None),
        json_response(&json!({"kind": "calendar#calendarList", "items": items})),
    );
}

async fn run(playback: &Path, store: &Path) -> FetchSummary {
    run_in(playback, store, None).await
}

async fn run_in(playback: &Path, store: &Path, window: Option<Window>) -> FetchSummary {
    try_run_in(playback, store, window)
        .await
        .expect("google fetch under playback")
}

async fn try_run_in(
    playback: &Path,
    store: &Path,
    window: Option<Window>,
) -> anyhow::Result<FetchSummary> {
    let db = RawDb::open(&db_path_for(store)).await.expect("open store");
    let download = google::fetch(google::FetchOptions {
        db: db.clone(),
        calendars: Vec::new(),
        window,
        latchkey: LatchkeySettings::default(),
        progress: Default::default(),
        control: Default::default(),
        sealer: None,
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    });
    let summary = playback::scope(playback, download).await;
    if summary.is_ok() {
        db.commit_all("test").await.expect("commit");
    }
    db.close().await;
    summary
}

/// A latchkey gateway whose permissions leave out `calendarList` answers
/// with its own 403. Guards against reading it as a refused credential
/// and telling the person to log in again, which cannot help.
#[tokio::test]
async fn a_request_latchkey_does_not_permit_is_not_a_refused_credential() {
    let dir = tempfile::tempdir().unwrap();
    let (tape, store) = (dir.path().join("tape"), dir.path().join("store"));
    fixture(
        &tape,
        &calendar_list_url(None),
        HttpResponse {
            status: 403,
            headers: Default::default(),
            body: br#"{"error":"Error: Request not permitted.","latchkeyError":true}"#.to_vec(),
            duration_ms: 0,
        },
    );
    let err = try_run_in(&tape, &store, None).await.unwrap_err();
    assert_eq!(
        datalib_etl::upstream::Upstream::in_chain(&err),
        Some(datalib_etl::upstream::Upstream::NotPermitted),
        "{err:#}"
    );
    assert!(!format!("{err:#}").contains("Log in"), "{err:#}");
}

async fn ids(store: &Path) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store))
        .await
        .expect("reopen store");
    let v: Vec<String> = test_sql!("SELECT id FROM google_events ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .expect("query");
    db.close().await;
    v
}

/// A paged first listing stores the series, its moved and cancelled
/// occurrences and a one-off; the next sync's cancelled series goes with
/// the occurrences cancelled beside it; an expired token on the other
/// calendar is listed whole rather than failing the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pages_then_syncs_and_survives_an_expired_token() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    calendar_list(&one);
    calendar_list(&two);

    let away_all = page(
        json!([{
            "id": "away01", "status": "confirmed", "summary": "Away mission: Rigel VII",
            "start": {"dateTime": "2026-10-01T08:00:00-07:00"}, "end": {"dateTime": "2026-10-01T18:00:00-07:00"}
        }]),
        None,
        Some("a1"),
    );
    fixture(
        &one,
        &events_url(PRIMARY, None, None),
        page(
            json!([
                {"id": "staff01", "status": "confirmed", "summary": "Senior staff briefing",
                 "start": {"dateTime": "2026-01-05T09:00:00-08:00", "timeZone": "America/Los_Angeles"},
                 "end": {"dateTime": "2026-01-05T10:00:00-08:00", "timeZone": "America/Los_Angeles"},
                 "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO,TH"]},
                {"id": "staff01_20260312T170000Z", "status": "confirmed", "recurringEventId": "staff01",
                 "summary": "Senior staff briefing — Borg incursion",
                 "originalStartTime": {"dateTime": "2026-03-12T09:00:00-08:00", "timeZone": "America/Los_Angeles"},
                 "start": {"dateTime": "2026-03-12T11:00:00-07:00"}, "end": {"dateTime": "2026-03-12T12:30:00-07:00"}}
            ]),
            Some("p2"),
            None,
        ),
    );
    fixture(
        &one,
        &events_url(PRIMARY, None, Some("p2")),
        page(
            json!([
                {"id": "staff01_20260402T160000Z", "status": "cancelled", "recurringEventId": "staff01",
                 "originalStartTime": {"dateTime": "2026-04-02T09:00:00-07:00", "timeZone": "America/Los_Angeles"}},
                {"id": "reception01", "status": "confirmed", "summary": "Reception for the Klingon delegation",
                 "start": {"dateTime": "2026-09-18T19:00:00-07:00"}, "end": {"dateTime": "2026-09-18T22:00:00-07:00"}},
                {"id": "gone01", "status": "cancelled"},
                // A deleted series lists as cancelled, and its occurrences
                // may come on either side of it: one that is cancelled
                // goes with it, one that is confirmed stands.
                {"id": "old01_20260105T170000Z", "status": "cancelled", "recurringEventId": "old01",
                 "originalStartTime": {"dateTime": "2026-01-05T09:00:00-08:00"}},
                {"id": "old01", "status": "cancelled", "recurrence": ["RRULE:FREQ=DAILY"]},
                {"id": "old01_20260106T170000Z", "status": "confirmed", "recurringEventId": "old01",
                 "originalStartTime": {"dateTime": "2026-01-06T09:00:00-08:00"},
                 "start": {"dateTime": "2026-01-06T10:00:00-08:00"}}
            ]),
            None,
            Some("s1"),
        ),
    );
    fixture(&one, &events_url(AWAY, None, None), away_all.clone());

    fixture(
        &two,
        &events_url(PRIMARY, Some("s1"), None),
        page(
            json!([
                {"id": "staff01_20260312T170000Z", "status": "cancelled", "recurringEventId": "staff01",
                 "originalStartTime": {"dateTime": "2026-03-12T09:00:00-08:00", "timeZone": "America/Los_Angeles"}},
                {"id": "staff01", "status": "cancelled"}
            ]),
            None,
            Some("s2"),
        ),
    );
    let mut gone = json_response(
        &json!({"error": {"code": 410, "message": "Sync token is no longer valid, a full sync is required."}}),
    );
    gone.status = 410;
    fixture(&two, &events_url(AWAY, Some("a1"), None), gone);
    fixture(&two, &events_url(AWAY, None, None), away_all);

    let config: datalib_etl_calendar_config::CalendarConfig =
        serde_json::from_value(json!({"google": {}})).unwrap();
    let probe = datalib_etl_calendar::probe::probe(&config, ProbeAsk::List(ProbeList::Calendars));
    let report = playback::scope(&one, probe).await;
    let report = report.expect("probe under playback");
    assert_eq!(report.account.address.as_deref(), Some(PRIMARY));
    let items: Vec<(&str, Option<&str>)> = report
        .items
        .iter()
        .map(|i| (i.path.as_str(), i.role.as_deref()))
        .collect();
    assert_eq!(
        items,
        vec![("Away team", Some("read-only")), (PRIMARY, Some("primary"))]
    );

    let first = run(&one, &store).await;
    assert_eq!(
        (first.calendars, first.events_new, first.errors),
        (2, 6, 0),
        "{first:?}"
    );
    assert_eq!(
        ids(&store).await,
        vec![
            format!("{AWAY}#away01"),
            format!("{PRIMARY}#old01_20260106T170000Z"),
            format!("{PRIMARY}#reception01"),
            format!("{PRIMARY}#staff01"),
            format!("{PRIMARY}#staff01_20260312T170000Z"),
            format!("{PRIMARY}#staff01_20260402T160000Z"),
        ],
        "a cancelled one-off is not stored, nor a deleted series and its \
         cancelled occurrences; a cancelled occurrence of a live series is"
    );

    let second = run(&two, &store).await;
    assert_eq!((second.events_deleted, second.errors), (3, 0), "{second:?}");
    assert_eq!(
        ids(&store).await,
        vec![
            format!("{AWAY}#away01"),
            format!("{PRIMARY}#old01_20260106T170000Z"),
            format!("{PRIMARY}#reception01"),
        ],
    );
}

fn poker_series(status: &str) -> Value {
    json!({"id": "poker01", "status": status, "summary": "Officers' poker night",
        "start": {"dateTime": "2026-10-02T20:00:00-07:00"}, "end": {"dateTime": "2026-10-02T23:00:00-07:00"},
        "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=FR;UNTIL=20261031T000000Z"]})
}

/// The poker night of `day` of October 2026, moved to nine.
fn poker_night(day: u32, status: &str) -> Value {
    json!({"id": poker_id(day), "status": status, "recurringEventId": "poker01",
        "summary": "Officers' poker night",
        "originalStartTime": {"dateTime": format!("2026-10-{day:02}T20:00:00-07:00")},
        "start": {"dateTime": format!("2026-10-{day:02}T21:00:00-07:00")},
        "end": {"dateTime": format!("2026-10-{day:02}T23:30:00-07:00")}})
}

fn poker_id(day: u32) -> String {
    format!("poker01_202610{:02}T030000Z", day + 1)
}

fn stored_id(event_id: &str) -> String {
    format!("{PRIMARY}#{event_id}")
}

/// Runs against the primary calendar alone, each given its replies to a
/// listing as `(token, page token, reply)`.
async fn run_replies(
    dir: &Path,
    store: &Path,
    replies: &[(Option<&str>, Option<&str>, HttpResponse)],
) -> FetchSummary {
    std::fs::create_dir_all(store).unwrap();
    calendar_list_of(dir, false);
    for (token, page_token, reply) in replies {
        fixture(
            dir,
            &events_url(PRIMARY, *token, *page_token),
            reply.clone(),
        );
    }
    run(dir, store).await
}

/// Google can cancel a series and leave some of its occurrences
/// confirmed; they still show on the calendar. Guards against dropping
/// them with the series, whether a first listing names the series
/// cancelled or a later one cancels a series the store holds, whichever
/// side of the series they are listed on, and on whichever page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_occurrence_outlives_its_cancelled_series() {
    let series = || poker_series("cancelled");
    let stands = || poker_night(9, "confirmed");
    let goes = || poker_night(16, "cancelled");
    let orders = [
        ("series first", vec![series(), stands(), goes()]),
        ("series last", vec![stands(), goes(), series()]),
        ("series between", vec![goes(), series(), stands()]),
    ];
    for (order, items) in orders {
        for split in 0..items.len() {
            for held_before in [false, true] {
                let case = format!("{order}, page break at {split}, held before: {held_before}");
                let d = tempfile::tempdir().unwrap();
                let store = d.path().join("store");
                let token = held_before.then_some("s1");
                if held_before {
                    let before = [
                        poker_series("confirmed"),
                        poker_night(9, "confirmed"),
                        poker_night(16, "confirmed"),
                        poker_night(23, "cancelled"),
                    ];
                    let reply = page(json!(before), None, Some("s1"));
                    let first =
                        run_replies(&d.path().join("one"), &store, &[(None, None, reply)]).await;
                    assert_eq!(first.events_new, 4, "{case}");
                }
                let (one, two) = items.split_at(split);
                let summary = run_replies(
                    &d.path().join("two"),
                    &store,
                    &[
                        (token, None, page(json!(one), Some("p2"), None)),
                        (token, Some("p2"), page(json!(two), None, Some("s2"))),
                    ],
                )
                .await;
                assert_eq!(ids(&store).await, [stored_id(&poker_id(9))], "{case}");
                let counts = (summary.events_new, summary.events_updated);
                let (new, deleted) = if held_before { (0, 3) } else { (1, 0) };
                assert_eq!(counts, (new, 0), "{case}: {summary:?}");
                assert_eq!(summary.events_deleted, deleted, "{case}: {summary:?}");

                // Cancelled later, on its own, the survivor goes too.
                let reply = page(json!([poker_night(9, "cancelled")]), None, Some("s3"));
                let last = run_replies(
                    &d.path().join("three"),
                    &store,
                    &[(Some("s2"), None, reply)],
                )
                .await;
                assert_eq!(last.events_deleted, 1, "{case}");
                assert!(ids(&store).await.is_empty(), "{case}");
            }
        }
    }
}

/// A listing of changes that cancels a series and says nothing of an
/// occurrence the store holds as confirmed leaves open whether it
/// stands, so the calendar is listed whole in the same run, and what
/// that names is what is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_occurrence_its_cancelled_series_says_nothing_of_is_asked_about() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let before = [
        poker_series("confirmed"),
        poker_night(9, "confirmed"),
        poker_night(16, "confirmed"),
    ];
    let reply = page(json!(before), None, Some("s1"));
    run_replies(&d.path().join("one"), &store, &[(None, None, reply)]).await;

    let alone = page(json!([poker_series("cancelled")]), None, Some("s2"));
    let whole = page(
        json!([poker_night(9, "confirmed"), poker_series("cancelled")]),
        None,
        Some("s3"),
    );
    let second = run_replies(
        &d.path().join("two"),
        &store,
        &[(Some("s1"), None, alone), (None, None, whole)],
    )
    .await;
    assert_eq!(ids(&store).await, [stored_id(&poker_id(9))]);
    assert_eq!(second.events_deleted, 2, "{second:?}");
    assert_eq!(second.requests, 3, "the calendars, the changes, the whole");

    // The next run goes on from the whole listing's token.
    let quiet = page(json!([]), None, Some("s4"));
    let third = run_replies(
        &d.path().join("three"),
        &store,
        &[(Some("s3"), None, quiet)],
    )
    .await;
    assert_eq!((third.events_deleted, third.errors), (0, 0), "{third:?}");
    assert_eq!(ids(&store).await, [stored_id(&poker_id(9))]);
}

/// A date of the series already off when the series is cancelled goes
/// with it, named again or not, and asks for no whole listing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_occurrence_goes_with_its_cancelled_series_unasked() {
    let d = tempfile::tempdir().unwrap();
    let store = d.path().join("store");
    let before = [poker_series("confirmed"), poker_night(16, "cancelled")];
    let reply = page(json!(before), None, Some("s1"));
    run_replies(&d.path().join("one"), &store, &[(None, None, reply)]).await;
    assert_eq!(ids(&store).await.len(), 2);

    let alone = page(json!([poker_series("cancelled")]), None, Some("s2"));
    let second = run_replies(&d.path().join("two"), &store, &[(Some("s1"), None, alone)]).await;
    assert_eq!((second.events_deleted, second.errors), (2, 0), "{second:?}");
    assert_eq!(second.requests, 2, "{second:?}");
    assert!(ids(&store).await.is_empty());
}

/// A windowed calendar is listed whole every run with the window's
/// bounds and no sync token, and what drops out of the window is dropped
/// from the mirror — the listing is the window as it is now.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_window_is_listed_whole_every_run_and_keeps_no_token() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    let window = Window {
        start: chrono::NaiveDate::from_ymd_opt(2026, 3, 1),
        end: chrono::NaiveDate::from_ymd_opt(2026, 4, 1),
    };
    let url = windowed_events_url(PRIMARY, &window, None);
    assert!(url.contains("timeMin=2026-03-01T00%3A00%3A00Z"), "{url}");
    assert!(url.contains("timeMax=2026-04-01T00%3A00%3A00Z"), "{url}");
    assert!(!url.contains("syncToken"), "{url}");

    let series = json!({"id": "staff01", "status": "confirmed", "summary": "Senior staff briefing",
        "start": {"dateTime": "2026-01-05T09:00:00-08:00"}, "end": {"dateTime": "2026-01-05T10:00:00-08:00"},
        "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO,TH"]});
    let moved = json!({"id": "staff01_20260312T170000Z", "status": "confirmed", "recurringEventId": "staff01",
        "originalStartTime": {"dateTime": "2026-03-12T09:00:00-08:00"},
        "start": {"dateTime": "2026-03-12T11:00:00-07:00"}, "end": {"dateTime": "2026-03-12T12:30:00-07:00"}});
    for root in [&one, &two] {
        calendar_list(root);
        fixture(
            root,
            &windowed_events_url(AWAY, &window, None),
            page(json!([]), None, Some("a1")),
        );
    }
    // Google hands back a sync token even here; it must not be kept.
    fixture(
        &one,
        &url,
        page(json!([series.clone(), moved]), None, Some("s1")),
    );
    fixture(&two, &url, page(json!([series]), None, Some("s2")));

    let first = run_in(&one, &store, Some(window)).await;
    assert_eq!((first.events_new, first.errors), (2, 0), "{first:?}");
    let second = run_in(&two, &store, Some(window)).await;
    assert_eq!((second.events_deleted, second.errors), (1, 0), "{second:?}");
    assert_eq!(ids(&store).await, vec![format!("{PRIMARY}#staff01")]);

    let db = RawDb::open(&db_path_for(&store)).await.unwrap();
    let tokens: Vec<Option<String>> = test_sql!("SELECT sync_token FROM calendars")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    assert!(tokens.iter().all(Option::is_none), "{tokens:?}");
}

/// Google re-lists an event with only its `etag` and `updated` bumped:
/// the stored payload must not change, or every such touch re-renders
/// hundreds of events. Render still reads the newer `updated`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_touch_that_bumps_only_etag_and_updated_leaves_the_payload_alone() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    let event = |etag: &str, updated: &str| {
        json!([{"id": "reception01", "status": "confirmed", "etag": etag, "updated": updated,
            "summary": "Reception for the Klingon delegation",
            "start": {"dateTime": "2026-09-18T19:00:00-07:00"}, "end": {"dateTime": "2026-09-18T22:00:00-07:00"}}])
    };
    for root in [&one, &two] {
        calendar_list(root);
    }
    fixture(
        &one,
        &events_url(PRIMARY, None, None),
        page(event("\"1\"", "2026-09-01T10:00:00.000Z"), None, Some("s1")),
    );
    fixture(
        &one,
        &events_url(AWAY, None, None),
        page(json!([]), None, Some("a1")),
    );
    fixture(
        &two,
        &events_url(PRIMARY, Some("s1"), None),
        page(event("\"2\"", "2026-10-09T08:00:00.000Z"), None, Some("s2")),
    );
    fixture(
        &two,
        &events_url(AWAY, Some("a1"), None),
        page(json!([]), None, Some("a2")),
    );

    let payload = |store: std::path::PathBuf| async move {
        let db = RawDb::open(&db_path_for(&store)).await.unwrap();
        let p: String = test_sql!("SELECT json(payload) FROM google_events")
            .query_scalar()
            .fetch_one(db.pool())
            .await
            .unwrap();
        let (loaded, _) = db.load_google_events().await.unwrap();
        db.close().await;
        (p, loaded[0].event["updated"].clone())
    };
    run(&one, &store).await;
    let (before, _) = payload(store.clone()).await;
    let second = run(&two, &store).await;
    let (after, updated) = payload(store.clone()).await;
    assert_eq!(before, after, "the touch changed the stored payload");
    assert_eq!(
        (second.events_new, second.events_updated),
        (0, 0),
        "a touch is not an update"
    );
    assert_eq!(updated, json!("2026-10-09T08:00:00.000Z"));
}

/// A calendar that would not list is a row, and a run that stopped
/// before it reached any calendar leaves that row standing: it listed
/// nothing, so it cannot say the calendar answers again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopped_run_leaves_the_last_listing_rows() {
    let d = tempfile::tempdir().expect("tempdir");
    let (playback, store) = (d.path().join("playback"), d.path().join("store"));
    std::fs::create_dir_all(&store).unwrap();
    calendar_list(&playback);
    fixture(
        &playback,
        &events_url(PRIMARY, None, None),
        page(json!([]), None, Some("p1")),
    );
    // No fixture for the away team's events: that listing fails.
    run(&playback, &store).await;
    let failed = vec!["listing:calendar Away team".to_string()];
    assert_eq!(problem_keys(&store).await, failed);

    let db = RawDb::open(&db_path_for(&store)).await.expect("open store");
    let control = datalib_etl::control::DownloadControl::default();
    control.stop.request();
    let download = google::fetch(google::FetchOptions {
        db: db.clone(),
        calendars: Vec::new(),
        window: None,
        latchkey: LatchkeySettings::default(),
        progress: Default::default(),
        control,
        sealer: None,
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    });
    playback::scope(&playback, download)
        .await
        .expect("a stopped run");
    db.commit_all("test").await.expect("commit");
    db.close().await;
    assert_eq!(problem_keys(&store).await, failed);
}

async fn problem_keys(store: &Path) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let keys = test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    keys
}

async fn severities(store: &Path) -> Vec<String> {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let severities = test_sql!("SELECT severity FROM problems ORDER BY scope_key")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    db.close().await;
    severities
}

/// An event with no `id` cannot be stored. Guards against a sync moving
/// its token past one, which never requested it again, and against a
/// listing of changes not saying it had met one. A listing that meets
/// one, whole or not, says so and leaves the token where it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_event_with_no_id_is_asked_for_again() {
    let d = tempfile::tempdir().expect("tempdir");
    let store = d.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    let briefing = json!({"id": "staff01", "status": "confirmed", "summary": "Senior staff briefing",
        "start": {"dateTime": "2026-10-01T09:00:00-07:00"}, "end": {"dateTime": "2026-10-01T10:00:00-07:00"}});
    let poker = json!({"id": "poker01", "status": "confirmed", "summary": "Officers' poker night",
        "start": {"dateTime": "2026-10-02T20:00:00-07:00"}, "end": {"dateTime": "2026-10-02T23:00:00-07:00"}});
    let without_id = |event: &Value| {
        let mut event = event.clone();
        event.as_object_mut().unwrap().remove("id");
        event
    };
    // The token each run must ask with, what it is told, and whether that
    // was everything.
    let runs = [
        (None, json!([without_id(&briefing)]), "s1", false),
        (None, json!([briefing.clone()]), "s2", true),
        (Some("s2"), json!([without_id(&poker)]), "s3", false),
        (Some("s2"), json!([poker.clone()]), "s4", true),
        (Some("s4"), json!([]), "s5", true),
    ];
    let mut stored = Vec::new();
    for (n, (asked_with, items, next, whole)) in runs.into_iter().enumerate() {
        let tape = d.path().join(format!("run{n}"));
        calendar_list_of(&tape, false);
        fixture(
            &tape,
            &events_url(PRIMARY, asked_with, None),
            page(items, None, Some(next)),
        );
        run(&tape, &store).await;
        let said = problem_keys(&store).await;
        if whole {
            assert!(said.is_empty(), "run {n}: {said:?}");
        } else {
            assert_eq!(said, [format!("listing:calendar {PRIMARY}")], "run {n}");
            assert_eq!(severities(&store).await, ["error"], "run {n}");
        }
        stored.push(ids(&store).await.len());
    }
    assert_eq!(stored, [0, 1, 1, 2, 2]);
}

/// A whole listing may delete what it does not name only if it named
/// everything it listed. Guards against skipping an event it could not
/// identify (no `id`) and deleting the stored copy, and against reading
/// a reply with no `items` as an empty calendar. Google sends `items`
/// on every reply, `[]` when empty — measured live across 7 calendars,
/// incremental replies included — so its absence is not a listing.
/// Either deletes nothing and says why on the calendar's row; the next
/// listing that names everything deletes as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_listing_it_cannot_fully_read_deletes_nothing() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, three, four, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("three"),
        d.path().join("four"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    let window = Window {
        start: chrono::NaiveDate::from_ymd_opt(2026, 3, 1),
        end: chrono::NaiveDate::from_ymd_opt(2026, 4, 1),
    };
    let url = windowed_events_url(PRIMARY, &window, None);
    let series = json!({"id": "staff01", "status": "confirmed", "summary": "Senior staff briefing",
        "start": {"dateTime": "2026-01-05T09:00:00-08:00"}, "end": {"dateTime": "2026-01-05T10:00:00-08:00"},
        "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO,TH"]});
    let moved = json!({"id": "staff01_20260312T170000Z", "status": "confirmed", "recurringEventId": "staff01",
        "originalStartTime": {"dateTime": "2026-03-12T09:00:00-08:00"},
        "start": {"dateTime": "2026-03-12T11:00:00-07:00"}, "end": {"dateTime": "2026-03-12T12:30:00-07:00"}});
    let mut moved_without_id = moved.clone();
    moved_without_id.as_object_mut().unwrap().remove("id");
    for root in [&one, &two, &three, &four] {
        calendar_list(root);
        fixture(
            root,
            &windowed_events_url(AWAY, &window, None),
            page(json!([]), None, Some("a1")),
        );
    }
    fixture(&one, &url, page(json!([series.clone(), moved]), None, None));
    fixture(
        &two,
        &url,
        page(json!([series.clone(), moved_without_id]), None, None),
    );
    fixture(&three, &url, page(json!([series]), None, None));
    fixture(
        &four,
        &url,
        json_response(&json!({"kind": "calendar#events", "nextSyncToken": "s4"})),
    );

    run_in(&one, &store, Some(window)).await;
    let stored = ids(&store).await;
    assert_eq!(stored.len(), 2, "{stored:?}");
    let listing = format!("listing:calendar {PRIMARY}");

    let second = run_in(&two, &store, Some(window)).await;
    assert_eq!(second.events_deleted, 0, "{second:?}");
    assert_eq!(ids(&store).await, stored);
    assert_eq!(problem_keys(&store).await, vec![listing.clone()]);
    assert_eq!(severities(&store).await, ["error"]);

    let third = run_in(&three, &store, Some(window)).await;
    assert_eq!(third.events_deleted, 1, "{third:?}");
    assert_eq!(ids(&store).await, vec![format!("{PRIMARY}#staff01")]);
    assert_eq!(problem_keys(&store).await, Vec::<String>::new());

    let fourth = run_in(&four, &store, Some(window)).await;
    assert_eq!(fourth.events_deleted, 0, "{fourth:?}");
    assert_eq!(ids(&store).await, vec![format!("{PRIMARY}#staff01")]);
    assert_eq!(problem_keys(&store).await, vec![listing]);
}

/// A calendar the account's list no longer names goes with its events:
/// the list is whole by nature, so absence from it is deletion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_calendar_the_list_no_longer_names_goes_with_its_events() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    calendar_list(&one);
    let away = json!({"id": "away01", "status": "confirmed", "summary": "Away mission: Rigel VII",
        "start": {"dateTime": "2026-10-01T08:00:00-07:00"}, "end": {"dateTime": "2026-10-01T18:00:00-07:00"}});
    fixture(
        &one,
        &events_url(PRIMARY, None, None),
        page(json!([]), None, Some("s1")),
    );
    fixture(
        &one,
        &events_url(AWAY, None, None),
        page(json!([away]), None, Some("a1")),
    );
    calendar_list_of(&two, false);
    fixture(
        &two,
        &events_url(PRIMARY, Some("s1"), None),
        page(json!([]), None, Some("s1")),
    );

    let first = run(&one, &store).await;
    assert_eq!(first.events_new, 1, "{first:?}");
    let second = run(&two, &store).await;
    assert_eq!(
        (second.calendars, second.events_deleted),
        (1, 1),
        "{second:?}"
    );
    assert!(ids(&store).await.is_empty());
}

async fn calendar_count(store: &Path) -> i64 {
    let db = RawDb::open(&db_path_for(store)).await.unwrap();
    let n = test_sql!("SELECT count(*) FROM calendars")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    db.close().await;
    n
}

/// The account's list may delete a calendar it does not name only if it
/// could read every entry. Guards against #991, where a reply with no
/// `items` read as an account with no calendars, and an entry with no
/// `id` was skipped; either way every calendar it did not name went with
/// its events. A reply with no `items` fails the run, and an entry with
/// no `id` keeps every calendar; neither deletes anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_calendar_list_it_cannot_fully_read_deletes_no_calendar() {
    let d = tempfile::tempdir().expect("tempdir");
    let (one, two, three, store) = (
        d.path().join("one"),
        d.path().join("two"),
        d.path().join("three"),
        d.path().join("store"),
    );
    std::fs::create_dir_all(&store).unwrap();
    calendar_list(&one);
    let away = json!({"id": "away01", "status": "confirmed", "summary": "Away mission: Rigel VII",
        "start": {"dateTime": "2026-10-01T08:00:00-07:00"}, "end": {"dateTime": "2026-10-01T18:00:00-07:00"}});
    fixture(
        &one,
        &events_url(PRIMARY, None, None),
        page(json!([]), None, Some("s1")),
    );
    fixture(
        &one,
        &events_url(AWAY, None, None),
        page(json!([away]), None, Some("a1")),
    );
    fixture(
        &two,
        &calendar_list_url(None),
        json_response(&json!({"kind": "calendar#calendarList"})),
    );
    fixture(
        &three,
        &calendar_list_url(None),
        json_response(&json!({"kind": "calendar#calendarList", "items": [
            {"id": PRIMARY, "summary": PRIMARY, "primary": true, "accessRole": "owner"},
            {"summary": "Away team", "accessRole": "reader"}
        ]})),
    );
    fixture(
        &three,
        &events_url(PRIMARY, Some("s1"), None),
        page(json!([]), None, Some("s1")),
    );

    run(&one, &store).await;
    let stored = ids(&store).await;
    assert_eq!(stored, vec![format!("{AWAY}#away01")]);
    assert_eq!(calendar_count(&store).await, 2);

    let second = try_run_in(&two, &store, None).await;
    assert!(second.is_err(), "{second:?}");
    assert_eq!(calendar_count(&store).await, 2);
    assert_eq!(ids(&store).await, stored);

    let third = run(&three, &store).await;
    assert_eq!(third.events_deleted, 0, "{third:?}");
    assert_eq!(calendar_count(&store).await, 2);
    assert_eq!(ids(&store).await, stored);
    assert_eq!(problem_keys(&store).await, vec!["listing:calendars"]);
    assert_eq!(severities(&store).await, ["error"]);
}
