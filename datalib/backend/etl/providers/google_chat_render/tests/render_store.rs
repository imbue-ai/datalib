//! A TNG account downloaded for real, over the synthesizer's tapes, then
//! read back and rendered: the store reads (JSONB payloads, the diff that
//! narrows a run, what each space declared reading) are what the unit
//! tests cannot reach.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use datalib_etl::doltlite_raw::commit_run;
use datalib_etl::progress::Progress;
use datalib_etl_google_chat::ingest::{self, db_path_for, events, times, RawDb};
use datalib_etl_google_chat::synthesize::write_world;
use datalib_etl_google_chat_render::{ids, render, store};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_render::pages::PageSize;
use datalib_etl_web::playback;
use datalib_time::IsoOffsetTimestamp;
use serde_json::{json, Value};

const PICARD: &str = "users/1701";
const RIKER: &str = "users/1702";
/// Tasha Yar's account, deleted.
const YAR: &str = "users/1705";
const BRIDGE: &str = "spaces/AAAABridge";
const YAR_DM: &str = "spaces/YarDM0001";
const LOG_FILE: &str = "AAAABridge/log-txt";

fn now() -> IsoOffsetTimestamp {
    datalib_time::parse_with_assumed_utc("2364-06-01T00:00:00Z").unwrap()
}

fn later() -> IsoOffsetTimestamp {
    datalib_time::parse_with_assumed_utc("2364-06-02T00:00:00Z").unwrap()
}

fn micros(t: &IsoOffsetTimestamp) -> u64 {
    times::from_millis(t.to_unix_millis())
}

fn at(minutes: u64) -> String {
    let start = datalib_time::parse_with_assumed_utc("2364-05-01T00:00:00Z").unwrap();
    times::rfc3339(micros(&start) + minutes * 60_000_000)
}

fn member(space: &str, user: &str, name: &str, email: &str) -> Value {
    json!({"name": format!("{space}/members/{}", &user[6..]), "state": "JOINED",
           "member": {"name": user, "displayName": name, "email": email, "type": "HUMAN"}})
}

fn message(space: &str, n: u64, user: &str, name: &str, text: &str, thread: u64) -> Value {
    json!({"name": format!("{space}/messages/m{n}.m{n}"),
           "sender": {"name": user, "displayName": name, "type": "HUMAN"},
           "createTime": at(n), "text": text,
           "thread": {"name": format!("{space}/threads/t{thread}")}, "space": {"name": space}})
}

fn world(riker_is: &str) -> Value {
    let mut reply = message(BRIDGE, 2, RIKER, riker_is, "Aye, sir.", 1);
    reply["threadReply"] = json!(true);
    let mut upload = message(BRIDGE, 3, PICARD, "Jean-Luc Picard", "The log.", 3);
    upload["attachment"] = json!([{"name": "a1", "contentName": "log.txt",
        "contentType": "text/plain", "attachmentDataRef": {"resourceName": LOG_FILE},
        "source": "UPLOADED_CONTENT"}]);
    json!({
        "spaces": [
            {"name": BRIDGE, "displayName": "Bridge Officers", "spaceType": "SPACE",
             "spaceThreadingState": "THREADED_MESSAGES", "lastActiveTime": at(3)},
            {"name": YAR_DM, "type": "DM", "spaceType": "DIRECT_MESSAGE",
             "spaceThreadingState": "UNTHREADED_MESSAGES", "lastActiveTime": at(5)},
        ],
        "members": {
            (BRIDGE): [member(BRIDGE, PICARD, "Jean-Luc Picard", "picard@enterprise.starfleet"),
                       member(BRIDGE, RIKER, riker_is, "riker@enterprise.starfleet")],
        },
        "messages": {
            (BRIDGE): [message(BRIDGE, 1, PICARD, "Jean-Luc Picard", "Engage.", 1), reply, upload],
            (YAR_DM): [message(YAR_DM, 5, YAR, "Deleted User", "Security drill at 0800.", 5)],
        },
        "refused": [YAR_DM],
    })
}

fn feed(space: &str, events: Vec<Value>) -> Value {
    json!({"space": space, "from": times::rfc3339(events::read_to(micros(&now()))),
           "to": times::rfc3339(events::read_to(micros(&later()))), "events": events})
}

async fn download(root: &Path, name: &str, world: &Value, now: IsoOffsetTimestamp) -> String {
    let tape = root.join(name);
    let files = BTreeMap::from([(LOG_FILE.to_string(), b"Stardate.".to_vec())]);
    write_world(world, &files, &tape).unwrap();
    let db = RawDb::open(&db_path_for(&root.join("chat/ingest")))
        .await
        .unwrap();
    // Picard signed in by browser, so latchkey names his account by his
    // address; a replayed download runs no latchkey to ask.
    let opts = ingest::FetchOptions {
        latchkey: datalib_etl_web::http::LatchkeySettings {
            account: Some("picard@enterprise.starfleet".into()),
        },
        ..ingest::FetchOptions::new(db.clone(), now)
    };
    let s = playback::scope(&tape, ingest::fetch(opts)).await.unwrap();
    assert_eq!(s.spaces, 2, "{s:?}");
    let problems: i64 = datalib_sql::test_sql!("SELECT COUNT(*) FROM problems")
        .query_scalar()
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(problems, 0, "every request answered");
    let head = commit_run(db.pool(), name)
        .await
        .unwrap()
        .expect("a commit");
    db.close().await;
    head
}

struct Rendered {
    docs: BTreeMap<String, RenderedDocument>,
    /// Each space's declared inputs, as `table id`.
    inputs: BTreeMap<String, BTreeSet<String>>,
    render: Option<HashSet<String>>,
    people: Vec<Vec<String>>,
    /// The names of the card marked as the account.
    account: Vec<Vec<String>>,
}

fn render_now(root: &Path, range: RawRange<'_>) -> Rendered {
    let s = store::open(&root.join("chat/ingest"), range)
        .unwrap()
        .expect("a store");
    assert!(s.unparsed.is_empty());
    let mut docs = BTreeMap::new();
    let mut inputs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    render::render_store(
        &s,
        "chat",
        PageSize::DEFAULT,
        &Progress::noop(),
        &mut |md| {
            docs.insert(md.document_uuid.clone(), md);
            Ok(())
        },
        &mut |page| {
            for unit in page.render_units {
                let declared = unit
                    .inputs
                    .iter()
                    .map(|i| format!("{} {}", i.table, i.id))
                    .collect();
                inputs.insert(unit.key, declared);
            }
            Ok(())
        },
    )
    .unwrap();
    let render = s.render.clone();
    let (_, cards) = render::directory("chat", &s.shared);
    let account = cards
        .iter()
        .filter(|c| c.contact.account)
        .map(|c| c.contact.names.clone())
        .collect();
    let people = cards.into_iter().map(|c| c.contact.names).collect();
    s.close();
    Rendered {
        docs,
        inputs,
        render,
        people,
        account,
    }
}

fn text(md: &RenderedDocument) -> String {
    md.sections.iter().map(|s| s.md.as_str()).collect()
}

fn doc<'a>(r: &'a Rendered, space: &str) -> &'a RenderedDocument {
    &r.docs[&ids::space("chat", space).uuid]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_space_is_a_document_and_declares_what_it_read() {
    let d = tempfile::tempdir().unwrap();
    download(d.path(), "first", &world("William Riker"), now()).await;
    let r = render_now(d.path(), RawRange::cold());
    assert_eq!((r.docs.len(), &r.render), (2, &None));

    let bridge = doc(&r, BRIDGE);
    let md = text(bridge);
    for wanted in [
        "Engage.",
        "In the thread Jean-Luc Picard started",
        "/data/chat/ingest/ref/google_chat_attachments/",
        "mailto:riker@enterprise.starfleet",
    ] {
        assert!(md.contains(wanted), "no {wanted:?} in:\n{md}");
    }
    let top = bridge.rows.iter().find(|r| r.is_document).unwrap();
    assert_eq!(top.name.as_deref(), Some("Bridge Officers"));
    assert_eq!(top.item_count, Some(3));
    assert!(bridge.problems.is_empty(), "{:?}", bridge.problems);

    // The deleted account's direct message reads, named as Google names
    // the account and known by its id, the one handle it has.
    let dm = doc(&r, YAR_DM);
    let md = text(dm);
    assert!(md.contains("Security drill at 0800."), "{md}");
    assert!(md.contains("Deleted User"), "{md}");
    assert!(!md.contains("mailto:"), "{md}");
    assert!(md.contains("datalib:handle/google/id/"), "{md}");
    let top = dm.rows.iter().find(|r| r.is_document).unwrap();
    assert_eq!(top.name.as_deref(), Some("Deleted User"));

    assert!(r.inputs[BRIDGE].contains(&format!("users {RIKER}")));
    assert!(r.inputs[BRIDGE]
        .iter()
        .any(|i| i.starts_with("google_chat_attachments ")));
    assert_eq!(
        r.people,
        [
            vec!["Jean-Luc Picard".to_string()],
            vec!["William Riker".into()],
            vec!["Deleted User".into()]
        ],
        "a card for each member, and for the deleted account"
    );
    assert_eq!(r.account, [vec!["Jean-Luc Picard".to_string()]]);
}

/// A day on: a new message in the bridge and Riker's new name there
/// render the bridge alone; the refused direct message, read again and
/// unchanged, is not rendered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_renders_its_space_alone() {
    let d = tempfile::tempdir().unwrap();
    let first = download(d.path(), "first", &world("William Riker"), now()).await;
    let mut w = world("William T. Riker");
    let new = message(
        BRIDGE,
        31 * 24 * 60,
        PICARD,
        "Jean-Luc Picard",
        "Make it so.",
        9,
    );
    w["messages"][BRIDGE]
        .as_array_mut()
        .unwrap()
        .push(new.clone());
    w["spaces"][0]["lastActiveTime"] = new["createTime"].clone();
    let created = json!({"name": "spaces/x/spaceEvents/e", "eventTime": at(0),
        "eventType": "google.workspace.chat.message.v1.created",
        "messageCreatedEventData": {"message": new}});
    w["feeds"] = json!([feed(BRIDGE, vec![created]), feed(YAR_DM, vec![])]);
    download(d.path(), "second", &w, later()).await;

    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&first),
        pin: None,
        stale: Some(&stale),
    };
    let r = render_now(d.path(), range);
    assert_eq!(r.render, Some(HashSet::from([BRIDGE.to_string()])));
    let md = text(doc(&r, BRIDGE));
    assert!(md.contains("Make it so."), "{md}");
    assert!(md.contains("William T. Riker"), "{md}");
}

/// A new name, listed a day on, moves no message: the members' diff
/// names the space.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_members_new_name_renders_the_space() {
    let d = tempfile::tempdir().unwrap();
    let first = download(d.path(), "first", &world("William Riker"), now()).await;
    let mut w = world("William T. Riker");
    w["feeds"] = json!([feed(BRIDGE, vec![]), feed(YAR_DM, vec![])]);
    download(d.path(), "second", &w, later()).await;
    let stale = HashSet::new();
    let range = RawRange {
        cursor: Some(&first),
        pin: None,
        stale: Some(&stale),
    };
    let r = render_now(d.path(), range);
    assert_eq!(r.render, Some(HashSet::from([BRIDGE.to_string()])));
    assert!(text(doc(&r, BRIDGE)).contains("William T. Riker"));
}
