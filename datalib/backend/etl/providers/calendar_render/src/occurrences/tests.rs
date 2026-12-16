use datalib_etl_calendar::ingest::db::{LoadedCalendar, LoadedCalendlyEvent};
use serde_json::json;

use super::*;
use datalib_sql::test_sql;

const PICARD: &str = "picard@enterprise.test";
const LA: &str = "America/Los_Angeles";

fn window(from: &str, until: &str) -> Window {
    let p = |s: &str| {
        let midnight = datalib_time::parse_day(s)
            .unwrap()
            .to_datetime(jiff::civil::Time::midnight());
        jiff::tz::Offset::UTC.to_timestamp(midnight).unwrap()
    };
    Window {
        from: Some(p(from)),
        until: p(until),
    }
}

fn google(events: Vec<Value>) -> Parsed {
    Parsed {
        calendars: vec![LoadedCalendar {
            id: PICARD.into(),
            display_name: None,
            time_zone: Some(LA.into()),
        }],
        google: events
            .into_iter()
            .map(|event| LoadedGoogleEvent {
                id: format!("{PICARD}#{}", event["id"].as_str().unwrap()),
                calendar_id: PICARD.into(),
                event,
            })
            .collect(),
        ..Parsed::default()
    }
}

fn ids(listed: &Listed) -> Vec<&str> {
    listed.rows.iter().map(|r| r.instance_id.as_str()).collect()
}

fn row<'a>(listed: &'a Listed, instance_id: &str) -> &'a OccurrenceRow {
    listed
        .rows
        .iter()
        .find(|r| r.instance_id == instance_id)
        .unwrap_or_else(|| panic!("no {instance_id} in {:?}", ids(listed)))
}

fn at(t: &str) -> Value {
    json!({"dateTime": t, "timeZone": LA})
}

/// "This and following" splits a Google series: the old one gains an
/// `UNTIL`, the new one is `<id>_R<its first start>`, and its
/// occurrences — and the rows that change them — are named `<id>_<the
/// original start in UTC>Z`, without the `_R…`. The weekly 10:00 stays
/// 10:00 when the clocks go back on 1 Nov; a moved occurrence stands in
/// for its date, and a cancelled one and an `EXDATE;TZID=` take theirs
/// away.
#[test]
fn a_split_google_series_lists_like_single_events() {
    let parsed = google(vec![
        json!({
            "id": "staff01", "status": "confirmed", "summary": "Senior staff",
            "start": at("2026-09-07T09:00:00-07:00"), "end": at("2026-09-07T10:00:00-07:00"),
            "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO;UNTIL=20260927T235959Z"]
        }),
        json!({
            "id": "staff01_R20260928T170000", "status": "confirmed", "summary": "Senior staff",
            "updated": "2026-09-20T12:00:00.000Z",
            "start": at("2026-09-28T10:00:00-07:00"), "end": at("2026-09-28T11:00:00-07:00"),
            "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO",
                           "EXDATE;TZID=America/Los_Angeles:20261026T100000"]
        }),
        json!({
            "id": "staff01_20261012T170000Z", "status": "confirmed",
            "recurringEventId": "staff01_R20260928T170000", "summary": "Senior staff — moved",
            "originalStartTime": at("2026-10-12T10:00:00-07:00"),
            "start": at("2026-10-13T14:00:00-07:00"), "end": at("2026-10-13T15:00:00-07:00")
        }),
        json!({
            "id": "staff01_20261019T170000Z", "status": "cancelled",
            "recurringEventId": "staff01_R20260928T170000",
            "originalStartTime": at("2026-10-19T10:00:00-07:00")
        }),
        json!({
            "id": "staff01_20261109T180000Z", "status": "confirmed",
            "recurringEventId": "staff01_R20260928T170000",
            "originalStartTime": at("2026-11-09T10:00:00-08:00"),
            "start": at("2026-11-09T10:00:00-08:00"), "end": at("2026-11-09T11:30:00-08:00")
        }),
    ]);
    let listed = list(&parsed, &window("2026-09-01", "2026-11-10"));
    assert_eq!(listed.unlisted, []);
    assert_eq!(
        ids(&listed),
        [
            "staff01_20260907T160000Z",
            "staff01_20260914T160000Z",
            "staff01_20260921T160000Z",
            "staff01_20260928T170000Z",
            "staff01_20261005T170000Z",
            "staff01_20261012T170000Z",
            "staff01_20261102T180000Z",
            "staff01_20261109T180000Z",
        ]
    );

    let moved = row(&listed, "staff01_20261012T170000Z");
    assert_eq!(moved.series_id.as_deref(), Some("staff01_R20260928T170000"));
    assert_eq!(moved.start_time, "2026-10-13T14:00:00-07:00");
    assert_eq!(
        moved.original_start_time.as_deref(),
        Some("2026-10-12T10:00:00-07:00")
    );
    assert_eq!(moved.title.as_deref(), Some("Senior staff — moved"));
    assert_eq!(
        moved.event_row,
        format!("{PICARD}#staff01_20261012T170000Z")
    );

    let winter = row(&listed, "staff01_20261102T180000Z");
    assert_eq!(winter.start_time, "2026-11-02T10:00:00-08:00");
    assert_eq!(
        winter.end_time.as_deref(),
        Some("2026-11-02T11:00:00-08:00")
    );
    assert_eq!(winter.start_utc, "2026-11-02T18:00:00Z");
    assert_eq!(
        winter.series_id.as_deref(),
        Some("staff01_R20260928T170000")
    );
    assert_eq!(winter.time_zone.as_deref(), Some(LA));
    assert!(!winter.all_day);

    // The payload is the occurrence as `singleEvents=true` returns it,
    // `updated` included.
    let payload: Value = serde_json::from_str(&winter.payload).unwrap();
    assert_eq!(payload["id"], "staff01_20261102T180000Z");
    assert_eq!(payload["recurringEventId"], "staff01_R20260928T170000");
    assert_eq!(payload["start"], at("2026-11-02T10:00:00-08:00"));
    assert_eq!(
        payload["originalStartTime"],
        at("2026-11-02T10:00:00-08:00")
    );
    assert_eq!(payload["updated"], "2026-09-20T12:00:00.000Z");
    assert!(payload.get("recurrence").is_none());

    // Made longer, with no summary of its own: it takes the series'.
    let longer = row(&listed, "staff01_20261109T180000Z");
    assert_eq!(
        longer.end_time.as_deref(),
        Some("2026-11-09T11:30:00-08:00")
    );
    assert_eq!(longer.title.as_deref(), Some("Senior staff"));
}

/// Google's `singleEvents=true` writes every `dateTime` in the calendar's
/// offset, whatever zone the event was made in (#1422): a London meeting
/// on a Vienna calendar is `15:00+01:00` once the clocks go back, not
/// `14:00+00:00`. A copied row is rewritten the same way, so a date the
/// rule gives and one somebody moved agree. The `start_time` column keeps
/// the event's own wall clock.
#[test]
fn a_google_payload_is_written_in_the_calendars_zone() {
    const VIENNA: &str = "Europe/Vienna";
    let london = |t: &str| json!({"dateTime": t, "timeZone": "Europe/London"});
    let mut parsed = google(vec![
        json!({
            "id": "tea01", "status": "confirmed", "summary": "Tea with Guinan",
            "start": london("2026-10-14T14:00:00+01:00"), "end": london("2026-10-14T15:00:00+01:00"),
            "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=WE"]
        }),
        json!({
            "id": "tea01_20261021T130000Z", "status": "confirmed",
            "recurringEventId": "tea01",
            "originalStartTime": london("2026-10-21T14:00:00+01:00"),
            "start": london("2026-10-22T09:00:00+01:00"), "end": london("2026-10-22T10:00:00+01:00")
        }),
    ]);
    parsed.calendars[0].time_zone = Some(VIENNA.into());
    let listed = list(&parsed, &window("2026-10-20", "2026-10-29"));
    assert_eq!(
        ids(&listed),
        ["tea01_20261021T130000Z", "tea01_20261028T140000Z"]
    );
    let payload = |instance_id: &str| -> Value {
        serde_json::from_str(&row(&listed, instance_id).payload).unwrap()
    };

    let generated = payload("tea01_20261028T140000Z");
    assert_eq!(generated["start"], london("2026-10-28T15:00:00+01:00"));
    assert_eq!(generated["end"], london("2026-10-28T16:00:00+01:00"));
    assert_eq!(
        generated["originalStartTime"],
        london("2026-10-28T15:00:00+01:00")
    );
    assert_eq!(
        row(&listed, "tea01_20261028T140000Z").start_time,
        "2026-10-28T14:00:00+00:00"
    );

    let moved = payload("tea01_20261021T130000Z");
    assert_eq!(moved["start"], london("2026-10-22T10:00:00+02:00"));
    assert_eq!(moved["end"], london("2026-10-22T11:00:00+02:00"));
    assert_eq!(
        moved["originalStartTime"],
        london("2026-10-21T15:00:00+02:00")
    );
    assert_eq!(
        row(&listed, "tea01_20261021T130000Z").start_time,
        "2026-10-22T09:00:00+01:00"
    );
}

/// An all-day series runs on dates; Google names each occurrence by
/// its date alone, and the window reads a date as the calendar's day.
#[test]
fn an_all_day_google_series_is_named_by_date() {
    let parsed = google(vec![json!({
        "id": "birthday01", "status": "confirmed", "summary": "Data's birthday",
        "start": {"date": "2026-11-05"}, "end": {"date": "2026-11-06"},
        "recurrence": ["RRULE:FREQ=YEARLY"]
    })]);
    let listed = list(&parsed, &window("2026-01-01", "2028-12-31"));
    assert_eq!(
        ids(&listed),
        [
            "birthday01_20261105",
            "birthday01_20271105",
            "birthday01_20281105"
        ]
    );
    let first = &listed.rows[0];
    assert!(first.all_day);
    assert_eq!(first.start_time, "2026-11-05");
    assert_eq!(first.end_time.as_deref(), Some("2026-11-06"));
    assert_eq!(first.original_start_time.as_deref(), Some("2026-11-05"));
    assert_eq!(first.start_utc, "2026-11-05T08:00:00Z");
    assert_eq!(first.time_zone.as_deref(), Some(LA));
    let payload: Value = serde_json::from_str(&first.payload).unwrap();
    assert_eq!(payload["start"], json!({"date": "2026-11-05"}));
}

/// A moved occurrence is listed where it went: one moved into the
/// window from outside it is in, and the date one moved away from is
/// empty.
#[test]
fn a_moved_occurrence_is_listed_where_it_moved_to() {
    let parsed = google(vec![
        json!({
            "id": "drill01", "status": "confirmed", "summary": "Saucer separation drill",
            "start": at("2026-10-01T15:00:00-07:00"), "end": at("2026-10-01T15:30:00-07:00"),
            "recurrence": ["RRULE:FREQ=DAILY"]
        }),
        json!({
            "id": "drill01_20261020T220000Z", "status": "confirmed",
            "recurringEventId": "drill01",
            "originalStartTime": at("2026-10-20T15:00:00-07:00"),
            "start": at("2026-10-10T08:00:00-07:00"), "end": at("2026-10-10T08:30:00-07:00")
        }),
        json!({
            "id": "drill01_20261010T220000Z", "status": "confirmed",
            "recurringEventId": "drill01",
            "originalStartTime": at("2026-10-10T15:00:00-07:00"),
            "start": at("2026-10-25T15:00:00-07:00"), "end": at("2026-10-25T15:30:00-07:00")
        }),
    ]);
    let listed = list(&parsed, &window("2026-10-10", "2026-10-11"));
    assert_eq!(
        ids(&listed),
        ["drill01_20261020T220000Z"],
        "the 20th's moved in; the 10th's moved out"
    );
    assert_eq!(listed.rows[0].start_utc, "2026-10-10T15:00:00Z");
}

/// An invitation to one occurrence of someone else's series comes as
/// the changed occurrence alone, and so does one still confirmed after
/// its series was cancelled.
#[test]
fn an_invitation_to_one_occurrence_is_listed_alone() {
    let parsed = google(vec![
        json!({
            "id": "lecture01_20261005T210000Z", "status": "confirmed",
            "recurringEventId": "lecture01", "summary": "Guest lecture",
            "originalStartTime": at("2026-10-05T14:00:00-07:00"),
            "start": at("2026-10-05T14:00:00-07:00"), "end": at("2026-10-05T15:00:00-07:00")
        }),
        json!({
            "id": "poker01", "status": "cancelled",
            "start": at("2026-10-06T20:00:00-07:00"), "end": at("2026-10-06T23:00:00-07:00")
        }),
    ]);
    let listed = list(&parsed, &window("2026-10-01", "2026-10-31"));
    assert_eq!(ids(&listed), ["lecture01_20261005T210000Z"]);
    assert_eq!(listed.rows[0].series_id.as_deref(), Some("lecture01"));
}

/// A CalDAV object holds the series and its changed occurrences: an
/// `EXDATE;TZID=`, a moved occurrence that says no end and keeps the
/// series' hour, and one cancelled by an override with `STATUS`.
#[test]
fn a_caldav_series_lists_its_occurrences_with_their_changes() {
    let ics = "BEGIN:VCALENDAR\r\n\
BEGIN:VEVENT\r\nUID:away-team\r\nSUMMARY:Away team\r\n\
DTSTART;TZID=America/New_York:20261026T090000\r\nDTEND;TZID=America/New_York:20261026T100000\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=4\r\nEXDATE;TZID=America/New_York:20261109T090000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:away-team\r\nRECURRENCE-ID;TZID=America/New_York:20261102T090000\r\n\
SUMMARY:Away team (moved)\r\nDTSTART;TZID=America/New_York:20261102T110000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nUID:away-team\r\nRECURRENCE-ID:20261116T140000Z\r\nSTATUS:CANCELLED\r\n\
DTSTART;TZID=America/New_York:20261116T090000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let parsed = Parsed {
        calendars: vec![LoadedCalendar {
            id: "bridge".into(),
            display_name: None,
            time_zone: Some(LA.into()),
        }],
        ics: vec![LoadedIcsObject {
            id: "bridge#away-team".into(),
            calendar_id: "bridge".into(),
            uid: "away-team".into(),
            ics: ics.into(),
        }],
        ..Parsed::default()
    };
    let listed = list(&parsed, &window("2026-10-01", "2027-01-01"));
    assert_eq!(listed.unlisted, []);
    assert_eq!(
        ids(&listed),
        ["away-team_20261026T130000Z", "away-team_20261102T140000Z"]
    );
    let first = &listed.rows[0];
    assert_eq!(first.start_time, "2026-10-26T09:00:00-04:00");
    assert_eq!(first.series_id.as_deref(), Some("away-team"));
    assert_eq!(first.title.as_deref(), Some("Away team"));
    assert!(first.payload.contains("RRULE:FREQ=WEEKLY"));
    let moved = &listed.rows[1];
    assert_eq!(moved.start_time, "2026-11-02T11:00:00-05:00");
    assert_eq!(moved.end_time.as_deref(), Some("2026-11-02T12:00:00-05:00"));
    assert_eq!(
        moved.original_start_time.as_deref(),
        Some("2026-11-02T09:00:00-05:00")
    );
    assert_eq!(moved.title.as_deref(), Some("Away team (moved)"));
    assert_eq!(moved.status, "confirmed", "no STATUS reads as confirmed");
}

/// A one-off event is listed under its own id; one whose zone or rule
/// cannot be read is said, not guessed.
#[test]
fn what_cannot_be_listed_is_said() {
    let one = |uid: &str, body: &str| LoadedIcsObject {
        id: format!("bridge#{uid}"),
        calendar_id: "bridge".into(),
        uid: uid.into(),
        ics: format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n"
        ),
    };
    let parsed = Parsed {
        ics: vec![
            one(
                "poker",
                "DTSTART:20261006T030000Z\r\nDTEND:20261006T060000Z\r\n",
            ),
            one(
                "outlook",
                "DTSTART;TZID=Customized Time Zone:20261006T090000\r\n",
            ),
            one(
                "fortnightly",
                "DTSTART:20261006T090000Z\r\nRRULE:FREQ=FORTNIGHTLY\r\n",
            ),
        ],
        ..Parsed::default()
    };
    let listed = list(&parsed, &window("2026-10-01", "2026-11-01"));
    assert_eq!(ids(&listed), ["poker"]);
    assert_eq!(listed.rows[0].series_id, None);
    assert_eq!(listed.rows[0].original_start_time, None);
    let reasons: Vec<(&str, &str)> = listed
        .unlisted
        .iter()
        .map(|u| (u.event_row.as_str(), u.reason.as_str()))
        .collect();
    assert_eq!(
        reasons,
        [
            (
                "bridge#outlook",
                "unknown time zone \"Customized Time Zone\""
            ),
            (
                "bridge#fortnightly",
                "repeat rule: cannot follow `FREQ=FORTNIGHTLY`"
            ),
        ]
    );
}

#[test]
fn only_a_split_stamp_is_taken_off_a_series_id() {
    let t = EventTime::from_ical("20261022T130000Z", None).unwrap();
    assert_eq!(
        google_instance_id("abc_R20261001T130000", &t),
        "abc_20261022T130000Z"
    );
    assert_eq!(
        google_instance_id("abc_R20261001", &t),
        "abc_20261022T130000Z"
    );
    assert_eq!(google_instance_id("abc_Rx", &t), "abc_Rx_20261022T130000Z");
    assert_eq!(
        google_instance_id("a_R2026", &t),
        "a_R2026_20261022T130000Z"
    );
}

/// `store::open` wrote `_datalib_meta` again after the shared open, with
/// the shared ladder at 0, so every later open ran its rung again.
#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_store_does_not_migrate_again() {
    let td = tempfile::tempdir().unwrap();
    let db = td.path().join("occurrences.doltlite_db");
    for _ in 0..3 {
        store::open(&db).await.unwrap().close().await;
    }
    let pool = store::open(&db).await.unwrap();
    let migrations: i64 =
        test_sql!("SELECT COUNT(*) FROM dolt_log() WHERE message LIKE 'migrate shared%'")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
    pool.close().await;
    assert_eq!(migrations, 0);
}

/// The store holds what the last pass listed and nothing older.
#[tokio::test(flavor = "multi_thread")]
async fn the_store_holds_the_last_pass_and_its_window() {
    let td = tempfile::tempdir().unwrap();
    let db = td.path().join("occurrences.doltlite_db");
    let parsed = google(vec![json!({
        "id": "drill01", "status": "confirmed",
        "start": at("2026-10-01T15:00:00-07:00"), "end": at("2026-10-01T15:30:00-07:00"),
        "recurrence": ["RRULE:FREQ=DAILY"]
    })]);
    let until = window("2026-10-01", "2026-10-04");
    for (w, want, want_from) in [
        (until, 3, Some("2026-10-01T00:00:00Z")),
        (
            window("2026-10-02", "2026-10-04"),
            2,
            Some("2026-10-02T00:00:00Z"),
        ),
        (
            Window {
                from: None,
                ..until
            },
            3,
            None,
        ),
    ] {
        let pool = store::open(&db).await.unwrap();
        store::replace(&pool, &list(&parsed, &w), &w).await.unwrap();
        doltlite_raw_commit(&pool).await;
        let n: i64 = test_sql!("SELECT count(*) FROM occurrences")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        let from_utc: Option<String> = test_sql!("SELECT from_utc FROM occurrences_window")
            .query_scalar()
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        assert_eq!(n, want);
        assert_eq!(from_utc.as_deref(), want_from);
    }
}

async fn doltlite_raw_commit(pool: &sqlx::SqlitePool) {
    datalib_etl::doltlite_raw::commit_run(pool, "test")
        .await
        .unwrap();
}

/// Measured live: Google stops a rule that never ends after 730
/// occurrences. A daily series begun in 2020 has none in 2026, while one
/// with its own `COUNT` or `UNTIL`, or on a CalDAV calendar, runs as
/// written.
#[test]
fn google_stops_a_rule_that_never_ends_at_730_occurrences() {
    let daily = |id: &str, rule: &str| {
        json!({
            "id": id, "status": "confirmed",
            "start": at("2020-07-21T08:00:00-07:00"), "end": at("2020-07-21T08:15:00-07:00"),
            "recurrence": [rule]
        })
    };
    let parsed = google(vec![
        daily("open01", "RRULE:FREQ=DAILY"),
        daily("until01", "RRULE:FREQ=DAILY;UNTIL=20261231T000000Z"),
    ]);
    let listed = list(&parsed, &window("2022-07-19", "2022-07-23"));
    let open: Vec<&str> = ids(&listed)
        .into_iter()
        .filter(|i| i.starts_with("open01"))
        .collect();
    assert_eq!(
        open,
        ["open01_20220719T150000Z", "open01_20220720T150000Z"],
        "the 730th is 20 July 2022"
    );
    let later = list(&parsed, &window("2026-10-01", "2026-10-03"));
    assert_eq!(
        ids(&later),
        ["until01_20261001T150000Z", "until01_20261002T150000Z"]
    );
    assert_eq!(
        google_bounded("RRULE:FREQ=WEEKLY;COUNT=3"),
        "RRULE:FREQ=WEEKLY;COUNT=3"
    );
    assert_eq!(google_bounded("FREQ=MONTHLY"), "FREQ=MONTHLY;COUNT=730");
}

/// A meeting booked on Calendly is a one-off under its Calendly uuid; a
/// cancelled one is not listed.
#[test]
fn a_calendly_meeting_is_listed_under_its_uuid() {
    let meeting = |uuid: &str, status: &str, start: &str| LoadedCalendlyEvent {
        id: format!("PICARD#{uuid}"),
        calendar_id: "PICARD".into(),
        event: json!({
            "uri": format!("https://api.calendly.com/scheduled_events/{uuid}"),
            "name": "Counseling session", "status": status,
            "start_time": start, "end_time": "2026-11-02T17:30:00.000000Z"
        }),
        invitees: Some(vec![
            json!({"email": "barclay@enterprise.test", "status": "active"}),
        ]),
    };
    let parsed = Parsed {
        calendly: vec![
            meeting("EV1", "active", "2026-11-02T17:00:00.000000Z"),
            meeting("EV2", "canceled", "2026-11-02T17:00:00.000000Z"),
        ],
        ..Parsed::default()
    };
    let listed = list(&parsed, &window("2026-11-01", "2026-11-03"));
    assert_eq!(ids(&listed), ["EV1"]);
    let r = &listed.rows[0];
    assert_eq!(r.start_time, "2026-11-02T17:00:00+00:00");
    assert_eq!(r.end_utc, "2026-11-02T17:30:00Z");
    assert_eq!(r.series_id, None);
    assert_eq!(r.title.as_deref(), Some("Counseling session"));
    let payload: Value = serde_json::from_str(&r.payload).unwrap();
    assert_eq!(payload["invitees"][0]["email"], "barclay@enterprise.test");
}
