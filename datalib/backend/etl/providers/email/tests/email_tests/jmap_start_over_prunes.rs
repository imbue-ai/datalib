//! A Fastmail (JMAP) state the server can no longer replay from lists
//! the account again, and that is the one moment the mirror can see what
//! was destroyed while no state was replaying: a mailbox the full
//! `Mailbox/get` does not name comes off every email and goes, and an
//! email the finished, unfiltered `Email/query` does not name goes.

use datalib_etl_email::ingest::{FetchOptions, FetchSummary, RawDb};

use crate::jmap_interrupt::contents;
use crate::jmap_tape::{email_get_args, filing_get_args, Account, Tape, ACCOUNT, HOST};
use crate::support::Mirror;
use datalib_sql::test_sql;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_over_drops_what_upstream_destroyed() {
    let m = Mirror::new();
    let tape = Tape::new(&m.playback);
    tape.serve(&Account::new(
        &[("MB1", "Inbox"), ("MB2", "Work")],
        &[("M1", &["MB1", "MB2"]), ("M2", &["MB2"])],
    ));
    let first = run(&m).await;
    assert_eq!(first.emails_upserted, 2, "{first:?}");

    // `Work` was destroyed, and `M2` with it; `M1` is only in the Inbox.
    tape.serve_aged_out(&Account::new(&[("MB1", "Inbox")], &[("M1", &["MB1"])]));
    let second = run(&m).await;
    assert_eq!(second.mailboxes_destroyed, 1, "{second:?}");
    assert_eq!(second.emails_destroyed, 1, "{second:?}");

    let (mailboxes, emails, joins) = m
        .read(|db: RawDb| async move {
            let mailboxes: Vec<String> = db
                .mailbox_names(ACCOUNT)
                .await
                .unwrap()
                .into_keys()
                .collect();
            let emails: Vec<String> = test_sql!("SELECT id FROM emails ORDER BY id")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .unwrap();
            let joins = db.load_email_joins().await.unwrap().mailboxes;
            (mailboxes, emails, joins)
        })
        .await;
    assert_eq!(mailboxes, vec!["MB1"]);
    assert_eq!(emails, vec!["M1"]);
    assert_eq!(joins["M1"], vec!["MB1"]);
}

/// Listing the account again once fetched every envelope again, 14
/// properties of 277,000 emails, though only an email's mailboxes and
/// keywords ever change. Held emails are asked for those alone, and the
/// store comes out as a download into an empty one leaves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_over_asks_held_emails_only_for_what_can_have_changed() {
    let mailboxes = [("MB1", "Inbox"), ("MB2", "Work")];
    let m = Mirror::new();
    let tape = Tape::new(&m.playback);
    let held: &[(&str, &[&str])] = &[
        ("M1", &["MB1"]),
        ("M2", &["MB1"]),
        ("M3", &["MB1"]),
        ("M4", &["MB1"]),
    ];
    tape.serve(&Account::new(&mailboxes, held));
    run(&m).await;

    // `M1` was moved, `M2` flagged, `M3` marked unread, and `M5` arrived.
    let mut a = Account::new(&mailboxes, held);
    a.emails.get_mut("M1").unwrap().mailboxes = vec!["MB2".into()];
    a.emails.get_mut("M2").unwrap().flagged = true;
    a.emails.get_mut("M3").unwrap().seen = false;
    let mut new = a.emails["M4"].clone();
    new.thread = "TM5".into();
    new.preview = "Preview of log M5".into();
    a.emails.insert("M5".into(), new);
    tape.serve_aged_out(&a);
    tape.gets(&a, &["M5"]);
    tape.gets(&a, &["M1", "M2", "M3", "M4"]);
    let whole = |ids: &[&str]| tape.refuse("Email/get", email_get_args(ids), 400);
    whole(&["M1", "M2", "M3", "M4"]);
    whole(&["M1", "M2", "M3", "M4", "M5"]);
    let second = run(&m).await;
    assert_eq!(second.emails_rechecked, 4, "{second:?}");
    assert_eq!(second.emails_upserted, 4, "all but M4: {second:?}");

    let fresh = Mirror::new();
    Tape::new(&fresh.playback).serve(&a);
    run(&fresh).await;
    assert_eq!(stored(&m).await, stored(&fresh).await);
}

async fn stored(m: &Mirror) -> String {
    m.read(|db: RawDb| async move { contents(&db).await.unwrap() })
        .await
}

/// Each `Email/get` names as many emails as the server's
/// `maxObjectsInGet` allows. At a fixed 50, listing a 277k-email Fastmail
/// account again took an hour of requests. The one request naming all
/// three emails is refused, so a run that ignores the limit fetches
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_over_asks_as_many_emails_at_once_as_the_server_allows() {
    let m = Mirror::new();
    let tape = Tape::with_max_objects_in_get(&m.playback, 2);
    let a = Account::new(
        &[("MB1", "Inbox")],
        &[("M1", &["MB1"]), ("M2", &["MB1"]), ("M3", &["MB1"])],
    );
    let in_batches_of_two = |tape: &Tape| {
        let all = ["M1", "M2", "M3"];
        tape.refuse("Email/get", email_get_args(&all), 400);
        tape.refuse("Email/get", filing_get_args(&all), 400);
        tape.gets(&a, &["M1", "M2"]);
        tape.gets(&a, &["M3"]);
    };
    tape.serve(&a);
    in_batches_of_two(&tape);
    let first = run(&m).await;
    assert_eq!(first.emails_upserted, 3, "{first:?}");

    tape.serve_aged_out(&a);
    in_batches_of_two(&tape);
    let second = run(&m).await;
    assert_eq!(second.emails_rechecked, 3, "{second:?}");
    assert_eq!(second.emails_upserted, 0, "nothing changed: {second:?}");
}

async fn run(m: &Mirror) -> FetchSummary {
    m.run(|db| {
        let mut opts = FetchOptions::new(db);
        opts.hostname = HOST.to_string();
        datalib_etl_email::ingest::fetch(opts)
    })
    .await
    .expect("jmap fetch under playback")
}
