use std::collections::BTreeSet;

use datalib_etl_calendar::ical;
use datalib_etl_calendar::ingest::schema_raw::{event_pk, full_ddl};
use datalib_etl_organize_replay::{costs_the_same_in_a_larger_store, World};
use serde_json::{json, Value};

use super::*;

const PICARD: &str = "picard@enterprise.test";

async fn world() -> World<Calendars> {
    let source_id = "tng".to_string();
    World::new(Calendars { source_id }, &full_ddl()).await
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The row that holds `payload` in one of the tables whose rows are keyed
/// by calendar and event.
fn row(table: &str, calendar: &str, id: &str, payload: &Value) -> String {
    let (extra, value) = match table {
        "ics_objects" => (", uid", quoted(id)),
        "google_events" => (", event_id", quoted(id)),
        _ => ("", String::new()),
    };
    let comma = if extra.is_empty() { "" } else { ", " };
    format!(
        "INSERT OR REPLACE INTO {table} (id, calendar_id{extra}, payload) \
         VALUES ({}, {}{comma}{value}, {})",
        quoted(&event_pk(calendar, id)),
        quoted(calendar),
        quoted(&payload.to_string()),
    )
}

fn vevent(uid: &str, title: &str) -> Value {
    let lines = [
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT",
        &format!("UID:{uid}"),
        "DTSTART:23660102T190000Z",
        &format!("SUMMARY:{title}"),
        "END:VEVENT",
        "END:VCALENDAR",
        "",
    ];
    json!({ "ics": lines.join("\r\n") })
}

fn calendars(names: &[&str]) -> Vec<String> {
    let row = |name: &&str| {
        format!(
            "INSERT INTO calendars (id, account_id, display_name, time_zone) \
             VALUES ('{name}', 'a', '{name}', 'America/Los_Angeles')"
        )
    };
    names.iter().map(row).collect()
}

fn account(method: &str) -> String {
    format!(
        "INSERT INTO accounts (id, method, login, principal_href) \
         VALUES ('a', '{method}', '{PICARD}', 'https://api.calendly.com/users/PICARD')"
    )
}

async fn after(w: &World<Calendars>, statements: &[String]) -> BTreeSet<String> {
    let statements: Vec<&str> = statements.iter().map(String::as_str).collect();
    w.after(&statements).await
}

/// The checked-in TNG `.ics` files, as the `ics` method stores them. The
/// briefing's moved occurrence is a document of its own and its cancelled
/// one is not, the lecture invitation stands alone, the reception is one
/// document on three calendars, and an empty calendar is a place too.
#[tokio::test(flavor = "multi_thread")]
async fn the_tng_calendars_are_one_document_per_event_and_changed_occurrence() {
    let w = world().await;
    let mut statements = calendars(&["Holodeck"]);
    statements.push("INSERT INTO accounts (id, method) VALUES ('a', 'ics')".into());
    let root = std::env::var("TEST_SRCDIR").expect("a test's runfiles");
    let dir = "datalib/backend/etl/providers/calendar/tests/fixtures/calendar_tng";
    for name in ["Bridge", "Engineering", "TenForward"] {
        let path = format!("{root}/_main/{dir}/{name}.ics");
        let split = ical::split_file(&std::fs::read_to_string(path).unwrap());
        statements.push(format!(
            "INSERT INTO calendars (id, account_id, display_name, time_zone) \
             VALUES ('{name}', 'a', {}, {})",
            quoted(&split.calendar_name.unwrap()),
            quoted(&split.time_zone.unwrap()),
        ));
        for e in split.events {
            statements.push(row("ics_objects", name, &e.uid, &json!({ "ics": e.ics })));
        }
    }
    let tree = after(&w, &statements).await;
    let want = [
        "Calendar Bridge",
        "Calendar Engineering",
        "Calendar Holodeck",
        "Calendar Ten Forward",
        "Changed Occurrence Senior staff briefing — Borg incursion < Bridge",
        "Changed Occurrence Starfleet Academy guest lecture: first contact protocols < Bridge",
        "Event Away team: Lord Howe Island tide survey < Bridge",
        "Event Dilithium shipment arrives < Engineering",
        "Event Reception for the Klingon delegation < Bridge",
        "Event Shore leave on Risa < Bridge",
        "Reception for the Klingon delegation @ Engineering",
        "Reception for the Klingon delegation @ Ten Forward",
        "Recurring Event Data's activation day < Engineering",
        "Recurring Event Officers' poker night < Bridge",
        "Recurring Event Senior staff briefing < Bridge",
        "Recurring Event Warp core maintenance < Engineering",
    ];
    assert_eq!(tree, want.map(String::from).into());
}

/// An event is keyed by its own id, so it outlives the calendar it was in
/// first, and an account whose login is an address is a card.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_moves_between_calendars() {
    let w = world().await;
    let mut statements = calendars(&["Duty", "Leisure"]);
    statements.push(account("caldav"));
    statements.push(row(
        "ics_objects",
        "Duty",
        "poker",
        &vevent("poker", "Poker"),
    ));
    let first = after(&w, &statements).await;
    assert!(first.contains("Event Poker < Duty"), "{first:#?}");
    let card = format!("Contact {PICARD} < People");
    assert!(first.contains(&card), "{first:#?}");

    let copy = row("ics_objects", "Leisure", "poker", &vevent("poker", "Cards"));
    let both = after(&w, &[copy]).await;
    assert!(both.contains("Poker @ Leisure"), "{both:#?}");
    let page = w.page(&ids::event("tng", "poker").uuid);
    assert!(page.contains("| Also on | Leisure, whose copy"), "{page}");

    let gone = "DELETE FROM ics_objects WHERE calendar_id = 'Duty'";
    let moved = after(&w, &[gone.into()]).await;
    assert!(moved.contains("Event Cards < Leisure"), "{moved:#?}");
    assert!(!moved.iter().any(|l| l.contains(" @ ")), "{moved:#?}");
}

/// Google keeps each changed occurrence in a row of its own, so the
/// series' page follows rows that are not its own, and an occurrence its
/// series' title.
#[tokio::test(flavor = "multi_thread")]
async fn a_google_series_follows_its_occurrences_and_they_it() {
    let w = world().await;
    let at = |t: &str| json!({"dateTime": t, "timeZone": "America/Los_Angeles"});
    let series = |title: &str| {
        json!({"id": "staff", "status": "confirmed", "summary": title,
            "updated": "2366-01-04T00:00:00Z", "recurrence": ["RRULE:FREQ=WEEKLY;BYDAY=MO"],
            "start": at("2366-01-05T09:00:00-08:00"), "end": at("2366-01-05T10:00:00-08:00")})
    };
    let occurrence = |status: &str| {
        json!({"id": "staff_1", "status": status, "recurringEventId": "staff",
            "originalStartTime": at("2366-01-12T09:00:00-08:00"),
            "start": at("2366-01-12T11:00:00-08:00"), "end": at("2366-01-12T12:00:00-08:00")})
    };
    let google = |id: &str, v: Value| row("google_events", "Bridge", id, &v);
    let mut statements = calendars(&["Bridge"]);
    statements.push(account("google"));
    statements.push(google("staff", series("Briefing")));
    let alone = after(&w, &statements).await;
    assert!(alone.contains("Recurring Event Briefing < Bridge"));

    let moved = after(&w, &[google("staff_1", occurrence("confirmed"))]).await;
    let line = "Changed Occurrence Briefing < Bridge";
    assert!(
        moved.contains(line),
        "it has no title of its own: {moved:#?}"
    );
    let page = || w.page(&ids::event("tng", "staff").uuid);
    assert!(page().contains("Changed:"), "{}", page());
    assert!(!page().contains("Last changed"), "a stamp nobody follows");

    let renamed = after(&w, &[google("staff", series("Senior staff"))]).await;
    let line = "Changed Occurrence Senior staff < Bridge";
    assert!(renamed.contains(line), "{renamed:#?}");

    let cancelled = after(&w, &[google("staff_1", occurrence("cancelled"))]).await;
    let any = |tree: &BTreeSet<String>, what: &str| tree.iter().any(|l| l.contains(what));
    assert!(!any(&cancelled, "Changed Occurrence"), "{cancelled:#?}");
    assert!(page().contains("Cancelled:") && !page().contains("Changed:"));

    let orphan = [
        google("staff_1", occurrence("confirmed")),
        "DELETE FROM google_events WHERE event_id = 'staff'".into(),
    ];
    let orphan = after(&w, &orphan).await;
    let line = "Changed Occurrence (untitled event) < Bridge";
    assert!(orphan.contains(line), "{orphan:#?}");
    let page = w.page(&ids::occurrence("tng", "staff_1").uuid);
    assert!(
        page.contains("a series that is not on this calendar"),
        "{page}"
    );
}

/// Calendly's invitees are fetched after the event they are of.
#[tokio::test(flavor = "multi_thread")]
async fn invitees_reach_the_meeting_they_come_after() {
    let w = world().await;
    let meeting = json!({"uri": "https://api.calendly.com/scheduled_events/EV1",
        "name": "Counseling session", "status": "active",
        "start_time": "2366-11-02T17:00:00.000000Z", "end_time": "2366-11-02T17:30:00.000000Z"});
    let mut statements = calendars(&["PICARD"]);
    statements.push(account("calendly"));
    statements.push(row("calendly_events", "PICARD", "EV1", &meeting));
    let tree = after(&w, &statements).await;
    let line = "Event Counseling session < PICARD";
    assert!(tree.contains(line), "{tree:#?}");
    let page = || w.page(&ids::event("tng", "EV1").uuid);
    assert!(!page().contains("Barclay"));

    let invitees = json!({"invitees": [{"name": "Reginald Barclay", "status": "active"}]});
    let insert = format!(
        "INSERT INTO calendly_invitees (id, payload) VALUES ('PICARD#EV1', {})",
        quoted(&invitees.to_string())
    );
    after(&w, &[insert]).await;
    assert!(page().contains("Reginald Barclay"), "{}", page());
}

/// A row that will not parse is left out and reported, like any source's:
/// an event goes, and a meeting whose guests are unreadable stays without
/// them.
#[tokio::test(flavor = "multi_thread")]
async fn an_unreadable_row_is_left_out_and_reported() {
    let w = world().await;
    let meeting = json!({"uri": "https://api.calendly.com/scheduled_events/EV1",
        "name": "Counseling session", "status": "active",
        "start_time": "2366-11-02T17:00:00.000000Z", "end_time": "2366-11-02T17:30:00.000000Z"});
    let poker = json!({"id": "poker", "status": "confirmed", "summary": "Poker",
        "start": {"date": "2366-01-05"}, "end": {"date": "2366-01-06"}});
    let guests = |payload: &str| {
        format!("INSERT OR REPLACE INTO calendly_invitees (id, payload) VALUES ('Bridge#EV1', '{payload}')")
    };
    let mut statements = calendars(&["Bridge"]);
    statements.push(account("google"));
    statements.push(row("google_events", "Bridge", "poker", &poker));
    statements.push(row(
        "ics_objects",
        "Bridge",
        "tea",
        &vevent("tea", "Tea with Beverly"),
    ));
    statements.push(row("calendly_events", "Bridge", "EV1", &meeting));
    statements.push(guests(
        r#"{"invitees": [{"name": "Reginald Barclay", "status": "active"}]}"#,
    ));
    let events = |tree: BTreeSet<String>| -> Vec<String> {
        let events = tree.into_iter().filter(|l| l.starts_with("Event "));
        events.collect()
    };
    assert_eq!(events(after(&w, &statements).await).len(), 3);
    assert!(w.problems().await.is_empty());

    let garbled = [
        "UPDATE google_events SET payload = '{'".to_string(),
        "UPDATE ics_objects SET payload = '{'".to_string(),
        guests("{"),
    ];
    let left = events(after(&w, &garbled).await);
    assert_eq!(left, ["Event Counseling session < Bridge"]);
    let page = w.page(&ids::event("tng", "EV1").uuid);
    assert!(!page.contains("Barclay"), "{page}");
    let want = [
        "undeserializable of calendly_invitees:Bridge#EV1",
        "undeserializable of google_events:Bridge#poker",
        "undeserializable of ics_objects:Bridge#tea",
    ];
    assert_eq!(w.problems().await, want.map(String::from).into());
}

/// A login that is an address is the account's card; a username, a folder
/// of `.ics` files or no account row names no one.
#[test]
fn the_account_is_its_login_when_that_is_an_address() {
    let named = |login: Option<&str>| {
        let row = ACCOUNTS.row("a").set("login", login.map(String::from));
        owner(Some(&row)).map(|a| a.handle.as_str().to_string())
    };
    assert_eq!(named(Some(PICARD)), Some(format!("email:{PICARD}")));
    assert_eq!(named(Some("jlpicard")), None);
    assert_eq!(named(None), None);
    assert!(owner(None).is_none());
}

/// One event costs what it costs, however many its calendar holds.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_costs_the_same_in_a_larger_calendar() {
    let event = |id: &str| row("ics_objects", "Duty", id, &vevent(id, "Poker night"));
    let held = |i: usize| {
        let first = calendars(&["Duty"]).into_iter().chain([account("caldav")]);
        let first = first.filter(|_| i == 0);
        first.chain([event(&format!("e{i}"))]).collect()
    };
    let worlds = [world().await, world().await];
    costs_the_same_in_a_larger_store(worlds, held, &[event("e-new")], &[]).await;
}
