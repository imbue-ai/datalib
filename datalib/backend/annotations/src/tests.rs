use super::*;

const RIKER: &str = "4b1d0000-0000-4000-8000-000000000005";
const THREAD: &str = "7d000000-0000-4000-8000-000000000001";

fn riker() -> String {
    format!("datalib:contact/{RIKER}")
}

fn thread() -> String {
    format!("datalib:node/{THREAD}")
}

fn named(name: &str) -> LabelRef {
    LabelRef {
        label: Some(name.into()),
        ..Default::default()
    }
}

fn by_uuid(uuid: &str) -> LabelRef {
    LabelRef {
        label_uuid: Some(uuid.into()),
        ..Default::default()
    }
}

fn names(labels: &[Label]) -> Vec<String> {
    labels.iter().map(|l| l.path.join(" › ")).collect()
}

/// Labels are listed as a person reads them: a chapter's number as a
/// number. By string, "Chapter 19: …" came before "Chapter 1: …", since
/// `:` sorts after `9`.
#[tokio::test]
async fn labels_are_listed_with_their_numbers_in_order() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let volume = store.make_label("Volume I", None).await.unwrap().unwrap();
    for chapter in [
        "Chapter 19: Mr. Collins",
        "Chapter 2: Mr. Bennet",
        "Chapter 1: Netherfield",
        "Chapter 21: Wickham",
    ] {
        store
            .make_label(chapter, Some(&volume))
            .await
            .unwrap()
            .unwrap();
    }
    let listed = names(&store.labels().await.unwrap());
    let chapters: Vec<&str> = listed
        .iter()
        .filter_map(|n| n.strip_prefix("Volume I › "))
        .collect();
    assert_eq!(
        chapters,
        [
            "Chapter 1: Netherfield",
            "Chapter 2: Mr. Bennet",
            "Chapter 19: Mr. Collins",
            "Chapter 21: Wickham"
        ]
    );
}

/// An open makes the label of each role. Labels nest, keep their
/// names unique among siblings whatever the case, rename and move without
/// changing their uuid, never go inside themselves, and a label with
/// labels in it, or with a role, is not removed.
#[tokio::test]
async fn labels_nest_and_keep_their_uuid() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    assert_eq!(
        names(&store.labels().await.unwrap()),
        ["Bookmarks", "Muted problems", "Real"]
    );
    let work = store.make_label(" Work ", None).await.unwrap().unwrap();
    let clients = store
        .make_label("Clients", Some(&work))
        .await
        .unwrap()
        .unwrap();
    assert!(store.make_label("work", None).await.unwrap().is_err());
    assert!(store
        .make_label("clients", Some(&work))
        .await
        .unwrap()
        .is_err());
    assert!(store.make_label("Clients", None).await.unwrap().is_ok());
    assert_eq!(
        names(&store.labels().await.unwrap()),
        [
            "Bookmarks",
            "Clients",
            "Muted problems",
            "Real",
            "Work",
            "Work › Clients"
        ]
    );
    assert!(store
        .move_label(&work, Some(&clients))
        .await
        .unwrap()
        .is_err());
    store.rename_label(&work, "Day job").await.unwrap().unwrap();
    let held = store.label(&clients).await.unwrap().unwrap();
    assert_eq!(held.path, ["Day job", "Clients"]);
    assert_eq!(held.node, format!("datalib:node/{clients}"));
    assert!(store.remove_label(&work).await.unwrap().is_err());
    let labels = store.labels().await.unwrap();
    let real = labels.iter().find(|l| l.role == Some(Role::Real)).unwrap();
    assert!(store.remove_label(&real.label_uuid).await.unwrap().is_err());
    store.move_label(&clients, None).await.unwrap().unwrap_err();
    store.close().await;
}

async fn write_bookmarks_store(
    root: &Path,
    entries: &[(&str, Option<&str>, &str, Option<String>)],
) {
    let pool = doltlite_raw::open_curated(
        &datalib_home::store_path(root),
        datalib_home::DDL,
        StoreKind::Home,
        datalib_home::LADDER,
    )
    .await
    .unwrap();
    for (uuid, parent, name, target) in entries {
        datalib_sql::test_sql!(
            "INSERT INTO entries (uuid, parent_uuid, name, target) VALUES (?, ?, ?, ?)"
        )
        .query()
        .bind(uuid)
        .bind(parent)
        .bind(name)
        .bind(target)
        .execute(&pool)
        .await
        .unwrap();
    }
    doltlite_raw::commit_run(&pool, "bookmarks an older build kept")
        .await
        .unwrap();
    pool.close().await;
}

/// The bookmarks store an older build kept is copied at the first open:
/// a folder is a label inside *Bookmarks* with the folder's uuid, a link
/// a filing of what it named under its folder's label. A second open
/// copies nothing, so a filing a person removed stays removed.
#[tokio::test]
async fn the_bookmarks_store_becomes_labels_and_filings() {
    const WORK: &str = "5a000000-0000-4000-8000-000000000001";
    const CLIENTS: &str = "5a000000-0000-4000-8000-000000000002";
    let root = tempfile::tempdir().unwrap();
    write_bookmarks_store(
        root.path(),
        &[
            (WORK, None, "Work", None),
            (CLIENTS, Some(WORK), "Clients", None),
            ("top-link", None, "Riker", Some(riker())),
            ("in-work", Some(WORK), "Away team", Some(thread())),
            ("in-clients", Some(CLIENTS), "Riker", Some(riker())),
        ],
    )
    .await;

    let store = Store::open(root.path()).await.unwrap();
    let labels = store.labels().await.unwrap();
    assert_eq!(
        names(&labels),
        [
            "Bookmarks",
            "Bookmarks › Work",
            "Bookmarks › Work › Clients",
            "Muted problems",
            "Real"
        ]
    );
    let bookmarks = labels
        .iter()
        .find(|l| l.role == Some(Role::Bookmarks))
        .unwrap()
        .label_uuid
        .clone();
    let filed = async |label: &str| -> Vec<(String, Option<String>)> {
        store
            .filed_under(label)
            .await
            .unwrap()
            .into_iter()
            .map(|a| (a.target, a.shown_as))
            .collect()
    };
    assert_eq!(filed(&bookmarks).await, [(riker(), Some("Riker".into()))]);
    assert_eq!(filed(WORK).await, [(thread(), Some("Away team".into()))]);
    assert_eq!(filed(CLIENTS).await, [(riker(), Some("Riker".into()))]);

    let star = LabelRef {
        role: Some(Role::Bookmarks),
        ..Default::default()
    };
    assert_eq!(
        store.file(&[riker()], &star, None, &[]).await.unwrap(),
        Ok(1)
    );
    store.close().await;
    let store = Store::open(root.path()).await.unwrap();
    assert_eq!(store.filed_under(&bookmarks).await.unwrap(), []);
    assert_eq!(store.labels().await.unwrap().len(), 5);
    store.close().await;
}

/// The copy's plan: folders that share a name ignoring case are numbered,
/// a name longer than a label's is cut, folders above each other still
/// become labels, two links to one thing in one folder are one filing,
/// and a link whose folder is gone is filed under *Bookmarks*.
#[test]
fn a_bookmarks_plan_keeps_every_folder_and_link() {
    use crate::bookmarks::{plan, NewFiling, NewLabel};
    let entry = |uuid: &str, parent: Option<&str>, name: &str, target: Option<String>| {
        datalib_home::Entry {
            uuid: uuid.into(),
            parent_uuid: parent.map(str::to_string),
            name: name.into(),
            target,
        }
    };
    let long = "x".repeat(100);
    let entries = [
        entry("a", None, "Work", None),
        entry("b", None, "work", None),
        entry("c", None, &long, None),
        entry("d", Some("e"), "Loop", None),
        entry("e", Some("d"), "Loop", None),
        entry("l1", Some("a"), "Riker", Some(riker())),
        entry("l2", Some("a"), "Number One", Some(riker())),
        entry("l3", Some("gone"), "Thread", Some(thread())),
    ];
    let label = |uuid: &str, name: &str, parent: &str| NewLabel {
        label_uuid: uuid.into(),
        name: name.into(),
        parent_uuid: parent.into(),
    };
    let got = plan(&entries, &[], &Default::default(), "bm").unwrap();
    assert_eq!(
        got.labels,
        [
            label("a", "Work", "bm"),
            label("b", "work 2", "bm"),
            label("c", &"x".repeat(64), "bm"),
            label("d", "Loop", "bm"),
            label("e", "Loop", "d"),
        ]
    );
    assert_eq!(
        got.filings,
        [
            NewFiling {
                target: riker(),
                label_uuid: "a".into(),
                shown_as: "Riker".into()
            },
            NewFiling {
                target: thread(),
                label_uuid: "bm".into(),
                shown_as: "Thread".into()
            },
        ]
    );

    let held = std::collections::HashSet::from([(riker(), "a".to_string())]);
    let got = plan(&entries, &[], &held, "bm").unwrap();
    assert_eq!(
        got.filings.len(),
        1,
        "a filing already held is not made again"
    );

    let bad = [entry("l", None, "Nowhere", Some("not a name".into()))];
    let why = plan(&bad, &[], &Default::default(), "bm").unwrap_err();
    assert!(
        why.contains("Nowhere") && why.contains("not a name"),
        "{why}"
    );
}

/// Rung 4: the label *Bookmarks* an older build made as an ordinary label
/// gets the role, keeping its uuid and what is filed under it, so the
/// open makes no second one.
#[tokio::test]
async fn rung_4_gives_the_label_bookmarks_its_role() {
    let root = tempfile::tempdir().unwrap();
    let path = store_path(root.path());
    let pool = doltlite_raw::open_curated(&path, DDL, StoreKind::Annotations, &LADDER[..3])
        .await
        .unwrap();
    insert_label(
        &pool,
        &LabelRow {
            label_uuid: "old-bookmarks".into(),
            name: "Bookmarks".into(),
            parent_uuid: None,
            role: None,
            created_at_utc: "2026-01-01".into(),
            tz_offset: "+00:00".into(),
        },
    )
    .await
    .unwrap();
    record_once(&pool, BOOKMARKS_MADE_ONCE, None, 1, "2026-01-01", "+00:00")
        .await
        .unwrap();
    doltlite_raw::commit_run(&pool, "annotations before rung 4")
        .await
        .unwrap();
    pool.close().await;

    let store = Store::open(root.path()).await.unwrap();
    let labels = store.labels().await.unwrap();
    store.close().await;
    assert_eq!(names(&labels), ["Bookmarks", "Muted problems", "Real"]);
    let bookmarks = labels.iter().find(|l| l.name == "Bookmarks").unwrap();
    assert_eq!(
        (bookmarks.label_uuid.as_str(), bookmarks.role),
        ("old-bookmarks", Some(Role::Bookmarks))
    );
}

/// A person files in, out and unknown again; one rating and one pick a
/// thing; comments as many as are written, a reply on a comment; and
/// what is filed under a label counts only what is in.
#[tokio::test]
async fn a_person_files_rates_picks_and_comments() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let away = named("Away team");
    assert_eq!(
        store
            .file(&[riker()], &away, Some(true), &[])
            .await
            .unwrap(),
        Ok(1)
    );
    assert_eq!(
        store
            .file(&[riker()], &away, Some(true), &[])
            .await
            .unwrap(),
        Ok(0),
        "saying it again changes nothing"
    );
    let label = store
        .labels()
        .await
        .unwrap()
        .into_iter()
        .find(|l| l.name == "Away team")
        .unwrap();
    assert_eq!(label.filed, 1);
    assert_eq!(
        store
            .file(&[thread()], &by_uuid(&label.label_uuid), Some(false), &[])
            .await
            .unwrap(),
        Ok(1)
    );
    let under = store.filed_under(&label.label_uuid).await.unwrap();
    assert_eq!(
        under.iter().map(|a| a.target.as_str()).collect::<Vec<_>>(),
        [riker().as_str()],
        "an out filing is in no listing"
    );

    assert_eq!(store.rate(&[thread()], Some(4), &[]).await.unwrap(), Ok(1));
    assert_eq!(store.rate(&[thread()], Some(5), &[]).await.unwrap(), Ok(1));
    assert!(store
        .rate(&[thread()], Some(6), &[])
        .await
        .unwrap()
        .is_err());
    assert_eq!(store.pick(&[thread()], Some(-1), &[]).await.unwrap(), Ok(1));
    let first = store
        .comment(&thread(), "  Make it so ", None)
        .await
        .unwrap()
        .unwrap();
    let reply = store
        .comment(&format!("datalib:annotation/{first}"), "Aye", None)
        .await
        .unwrap()
        .unwrap();
    store
        .comment(&thread(), "Engage", None)
        .await
        .unwrap()
        .unwrap();
    assert!(store
        .comment("not a name", "x", None)
        .await
        .unwrap()
        .is_err());

    let said = store.about(&[thread()]).await.unwrap();
    let kinds: Vec<(AnnotationKind, Option<i64>, Option<&str>)> = said
        .iter()
        .map(|a| (a.kind, a.value, a.text.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        [
            (AnnotationKind::Filing, Some(0), None),
            (AnnotationKind::Rating, Some(5), None),
            (AnnotationKind::Pick, Some(-1), None),
            (AnnotationKind::Comment, None, Some("Make it so")),
            (AnnotationKind::Comment, None, Some("Engage")),
        ]
    );
    assert_eq!(said[0].label_path, ["Away team"]);
    store
        .edit_comment(&reply, "Aye, sir")
        .await
        .unwrap()
        .unwrap();
    let replies = store
        .about(&[format!("datalib:annotation/{first}")])
        .await
        .unwrap();
    assert_eq!(replies[0].text.as_deref(), Some("Aye, sir"));
    assert!(replies[0].edited_at_utc.is_some());

    assert_eq!(store.rate(&[thread()], None, &[]).await.unwrap(), Ok(1));
    assert_eq!(
        store
            .file(&[thread()], &by_uuid(&label.label_uuid), None, &[])
            .await
            .unwrap(),
        Ok(1)
    );
    store.remove(&first).await.unwrap().unwrap();
    let left: Vec<AnnotationKind> = store
        .about(&[thread()])
        .await
        .unwrap()
        .iter()
        .map(|a| a.kind)
        .collect();
    assert_eq!(left, [AnnotationKind::Pick, AnnotationKind::Comment]);
    store.close().await;
}

/// An agent's word waits for a person and is in no listing until Yes; a
/// person's word stands against a later batch; a No flips a filing, keeps
/// a rating with no value so it is not suggested again, and removes a
/// comment.
#[tokio::test]
async fn an_agent_suggests_and_a_person_decides() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let batch = |annotations: serde_json::Value| -> Proposals {
        serde_json::from_value(serde_json::json!({
            "agent": "sorter", "run": "r1", "annotations": annotations,
        }))
        .unwrap()
    };
    let got = store
        .propose(&batch(serde_json::json!([
            {"target": "email:riker@enterprise.org", "kind": "filing", "role": "real",
             "reason": "wrote back", "confidence": 0.9},
            {"target": riker(), "kind": "filing", "label": "Bridge crew"},
            {"target": thread(), "kind": "rating", "value": 3},
            {"target": thread(), "kind": "comment", "text": "Looks like a distress call"},
            {"target": thread(), "kind": "pick"},
            {"target": "nowhere", "kind": "pick", "value": 1},
        ])))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.written, 4);
    assert_eq!(got.skipped.len(), 2, "{:?}", got.skipped);
    let waiting = store.suggestions().await.unwrap();
    assert_eq!(waiting.len(), 4);
    assert!(waiting.iter().all(|a| a.awaiting));
    assert_eq!(waiting[0].target, "mailto:riker@enterprise.org");
    let crew = store
        .labels()
        .await
        .unwrap()
        .into_iter()
        .find(|l| l.name == "Bridge crew")
        .unwrap();
    assert_eq!(crew.filed, 0, "a suggestion is filed nowhere until Yes");

    let uuid_of = |kind| {
        waiting
            .iter()
            .find(|a| a.kind == kind && a.target != "mailto:riker@enterprise.org")
            .unwrap()
            .annotation_uuid
            .clone()
    };
    let filing = uuid_of(AnnotationKind::Filing);
    let rating = uuid_of(AnnotationKind::Rating);
    let comment = uuid_of(AnnotationKind::Comment);
    assert_eq!(
        store
            .review(std::slice::from_ref(&filing), true)
            .await
            .unwrap(),
        Ok(1)
    );
    assert_eq!(
        store
            .review(&[rating.clone(), comment.clone()], false)
            .await
            .unwrap(),
        Ok(2)
    );
    let crew = store.label(&crew.label_uuid).await.unwrap().unwrap();
    assert_eq!(crew.filed, 1);
    let about = store.about(&[thread()]).await.unwrap();
    assert_eq!(about.len(), 1, "the comment went: {about:?}");
    assert_eq!(
        (about[0].kind, about[0].value),
        (AnnotationKind::Rating, None)
    );

    let again = store
        .propose(&batch(serde_json::json!([
            {"target": thread(), "kind": "rating", "value": 3},
            {"target": riker(), "kind": "filing", "label": "bridge CREW"},
        ])))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.written, 0);
    assert_eq!(again.already, 1);
    assert_eq!(again.skipped.len(), 1, "a No stands: {:?}", again.skipped);
    store.close().await;
}

#[test]
fn a_label_is_a_word_or_phrase_as_typed() {
    assert_eq!(label_name("  Bridge \t Crew "), Some("Bridge Crew".into()));
    assert_eq!(label_name("senior-staff"), Some("senior-staff".into()));
    assert_eq!(label_name("  "), None);
    assert_eq!(label_name(&"x".repeat(65)), None);
}

/// What a search reads: a filing answers to its label and every label it
/// is inside; a rating to its stars; a pick to up or down; a comment to
/// its text. Out filings and suggestions answer to nothing.
#[tokio::test]
async fn what_a_person_said_reads_as_search_terms() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    let work = store.make_label("Work", None).await.unwrap().unwrap();
    let clients = store
        .make_label("Clients", Some(&work))
        .await
        .unwrap()
        .unwrap();
    store
        .file(&[thread()], &by_uuid(&clients), Some(true), &[])
        .await
        .unwrap()
        .unwrap();
    store
        .file(&[riker()], &by_uuid(&clients), Some(false), &[])
        .await
        .unwrap()
        .unwrap();
    store.rate(&[riker()], Some(5), &[]).await.unwrap().unwrap();
    store
        .pick(&[thread()], Some(1), &[])
        .await
        .unwrap()
        .unwrap();
    store
        .comment(&thread(), "Red alert", None)
        .await
        .unwrap()
        .unwrap();
    store
        .propose(&Proposals {
            agent: "sorter".into(),
            run: None,
            annotations: vec![Proposed {
                target: riker(),
                shown_as: None,
                kind: AnnotationKind::Pick,
                label: LabelRef::default(),
                value: Some(-1),
                text: None,
                reason: None,
                confidence: None,
            }],
        })
        .await
        .unwrap()
        .unwrap();
    store.close().await;

    let reader = read::AnnotationsReader::open(root.path())
        .await
        .unwrap()
        .unwrap();
    let terms: Vec<(String, AnnotationKind, String)> = reader
        .said()
        .await
        .unwrap()
        .terms()
        .into_iter()
        .map(|t| (t.target, t.kind, t.value))
        .collect();
    reader.close().await;
    let t = thread();
    let r = riker();
    assert_eq!(
        terms,
        [
            (r.clone(), AnnotationKind::Rating, "5".to_string()),
            (t.clone(), AnnotationKind::Filing, "Clients".to_string()),
            (t.clone(), AnnotationKind::Filing, "Work".to_string()),
            (t.clone(), AnnotationKind::Pick, "up".to_string()),
            (t.clone(), AnnotationKind::Comment, "Red alert".to_string()),
        ]
    );
}

/// A library from before the role `muted` gets its label at the next
/// open, under another name where a person's own label has that one, and
/// what is in the person's label is not muted.
#[tokio::test]
async fn an_older_library_gets_the_label_of_a_new_role() {
    let root = tempfile::tempdir().unwrap();
    let store = Store::open(root.path()).await.unwrap();
    datalib_sql::test_sql!("DELETE FROM labels WHERE role = 'muted'")
        .query()
        .execute(&store.pool)
        .await
        .unwrap();
    let own = named("Muted problems");
    let filed = store.file(&[thread()], &own, Some(true), &[]).await;
    assert_eq!(filed.unwrap().unwrap(), 1);
    store.close().await;

    let store = Store::open(root.path()).await.unwrap();
    let labels = store.labels().await.unwrap();
    let muted = labels
        .iter()
        .find(|l| l.role == Some(Role::Muted))
        .expect("the label was made again");
    assert_eq!(muted.path, ["Muted problems 2"]);
    let by = LabelRef {
        role: Some(Role::Muted),
        ..Default::default()
    };
    let called = [Some("a missing photo")];
    let filed = store.file(&[riker()], &by, Some(true), &called).await;
    assert_eq!(filed.unwrap().unwrap(), 1);
    store.close().await;

    let reader = read::AnnotationsReader::open(root.path())
        .await
        .unwrap()
        .unwrap();
    let held = reader.filed_in(Role::Muted).await.unwrap();
    reader.close().await;
    let held: Vec<_> = held
        .iter()
        .map(|a| (a.target.clone(), a.shown_as.as_deref()))
        .collect();
    assert_eq!(
        held,
        [(target_name(&riker()).unwrap(), Some("a missing photo"))]
    );
}

/// strum and serde spell every kind and role alike.
#[test]
fn strum_and_serde_agree() {
    for k in AnnotationKind::VARIANTS {
        assert_eq!(
            serde_json::to_value(k).unwrap(),
            serde_json::Value::from(k.as_str())
        );
        assert_eq!(AnnotationKind::parse(k.as_str()), Some(*k));
    }
    for r in Role::VARIANTS {
        assert_eq!(
            serde_json::to_value(r).unwrap(),
            serde_json::Value::from(r.as_str())
        );
        assert_eq!(Role::parse(r.as_str()), Some(*r));
    }
}

/// A target is kept in one spelling: a name as `datalib_uri` writes it,
/// a stored handle as its link.
#[test]
fn a_target_is_kept_in_one_spelling() {
    assert_eq!(
        target_name("email:Riker@Enterprise.org").as_deref(),
        Some("mailto:riker@enterprise.org")
    );
    assert_eq!(target_name(&riker()), Some(riker()));
    assert_eq!(target_name("datalib:contact/riker"), None);
    assert_eq!(target_name("riker"), None);
}

/// Rung 1: a store holding `datalib:doc` targets opens with each moved to
/// its node. Where the node already held a rating or a filing under the
/// same label, one stays: a person's over an agent's, then the newer.
/// Comments are all kept.
#[tokio::test]
async fn doc_targets_become_their_nodes_and_a_slot_keeps_one() {
    const PART: &str = "7d000000-0000-4000-8000-000000000002";
    let root = tempfile::tempdir().unwrap();
    let doc = format!("datalib:doc/{THREAD}");
    let part = format!("datalib:doc/{THREAD}#{PART}");
    let bookmarks = "b0000000-0000-4000-8000-000000000001";
    let row = |uuid: &str, kind, target: &str, value, how, at: &str| AnnotationRow {
        annotation_uuid: uuid.to_string(),
        kind,
        target: target.to_string(),
        shown_as: None,
        label_uuid: (kind == AnnotationKind::Filing).then(|| bookmarks.to_string()),
        value,
        text: (kind == AnnotationKind::Comment).then(|| format!("said at {at}")),
        decision: Decision {
            decided_how: how,
            agent: (how == DecidedHow::Agent).then(|| "test".to_string()),
            reason: None,
            confidence: None,
            run: None,
            decided_at_utc: at.to_string(),
            reviewed_at_utc: None,
        },
        edited_at_utc: None,
        tz_offset: "+00:00".to_string(),
    };
    use AnnotationKind::{Comment, Filing, Pick, Rating};
    use DecidedHow::{Agent, Manual};
    let before = [
        row("r-doc", Rating, &doc, Some(4), Manual, "2026-01-01"),
        row("r-node", Rating, &thread(), Some(2), Agent, "2026-02-01"),
        row("f-doc", Filing, &doc, Some(1), Manual, "2026-01-01"),
        row("f-node", Filing, &thread(), Some(0), Manual, "2026-03-01"),
        row("p-part", Pick, &part, Some(1), Manual, "2026-01-01"),
        row("c-doc", Comment, &doc, None, Manual, "2026-01-01"),
        row("c-node", Comment, &thread(), None, Manual, "2026-02-01"),
    ];
    let path = store_path(root.path());
    let pool =
        doltlite_raw::open_curated(&path, &BEFORE_RUNG_3, StoreKind::Annotations, &LADDER[..0])
            .await
            .unwrap();
    for r in &before {
        upsert_row(&pool, r).await.unwrap();
    }
    doltlite_raw::commit_run(&pool, "annotations before rung 1")
        .await
        .unwrap();
    pool.close().await;

    let store = Store::open(root.path()).await.unwrap();
    let mut after: Vec<(String, String, Option<i64>)> = all_rows_in(&store.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.annotation_uuid, r.target, r.value))
        .collect();
    after.sort();
    store.close().await;
    let node = |id: &str| format!("datalib:node/{id}");
    assert_eq!(
        after,
        [
            ("c-doc".to_string(), node(THREAD), None),
            ("c-node".to_string(), node(THREAD), None),
            ("f-node".to_string(), node(THREAD), Some(0)),
            ("p-part".to_string(), node(PART), Some(1)),
            ("r-doc".to_string(), node(THREAD), Some(4)),
        ]
    );
}

/// Rung 2: a store holding annotations on a group or a step by its
/// retired name opens with each on the group's or the step's node.
#[tokio::test]
async fn group_and_step_targets_become_their_nodes() {
    use datalib_uri::library::{group_name, step_name};
    let root = tempfile::tempdir().unwrap();
    let row = |uuid: &str, target: &str| AnnotationRow {
        annotation_uuid: uuid.to_string(),
        kind: AnnotationKind::Comment,
        target: target.to_string(),
        shown_as: None,
        label_uuid: None,
        value: None,
        text: Some("noted".to_string()),
        decision: Decision {
            reviewed_at_utc: None,
            ..Decision::manual("2026-01-01")
        },
        edited_at_utc: None,
        tz_offset: "+00:00".to_string(),
    };
    let path = store_path(root.path());
    let pool =
        doltlite_raw::open_curated(&path, &BEFORE_RUNG_3, StoreKind::Annotations, &LADDER[..1])
            .await
            .unwrap();
    for r in [
        row("on-group", "datalib:group/slack"),
        row("on-step", "datalib:step/slack/ingest"),
        row("on-node", &thread()),
    ] {
        upsert_row(&pool, &r).await.unwrap();
    }
    doltlite_raw::commit_run(&pool, "annotations before rung 2")
        .await
        .unwrap();
    pool.close().await;

    let store = Store::open(root.path()).await.unwrap();
    let mut after: Vec<(String, String)> = all_rows_in(&store.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.annotation_uuid, r.target))
        .collect();
    after.sort();
    store.close().await;
    assert_eq!(
        after,
        [
            ("on-group".to_string(), group_name("slack")),
            ("on-node".to_string(), thread()),
            ("on-step".to_string(), step_name("slack/ingest")),
        ]
    );
}

/// Rung 3: a person's annotation stored with no review is reviewed when
/// it was made; one already reviewed, and an agent's waiting, keep theirs.
#[tokio::test]
async fn rung_3_reviews_what_a_person_said() {
    let root = tempfile::tempdir().unwrap();
    let row = |uuid: &str, how, reviewed: Option<&str>| AnnotationRow {
        annotation_uuid: uuid.to_string(),
        kind: AnnotationKind::Comment,
        target: thread(),
        shown_as: None,
        label_uuid: None,
        value: None,
        text: Some("noted".to_string()),
        decision: Decision {
            decided_how: how,
            agent: (how == DecidedHow::Agent).then(|| "sorter".to_string()),
            reason: None,
            confidence: None,
            run: None,
            decided_at_utc: "2026-01-01".to_string(),
            reviewed_at_utc: reviewed.map(str::to_string),
        },
        edited_at_utc: None,
        tz_offset: "+00:00".to_string(),
    };
    let path = store_path(root.path());
    let pool =
        doltlite_raw::open_curated(&path, &BEFORE_RUNG_3, StoreKind::Annotations, &LADDER[..2])
            .await
            .unwrap();
    for r in [
        row("unreviewed", DecidedHow::Manual, None),
        row("reviewed", DecidedHow::Manual, Some("2026-02-01")),
        row("waiting", DecidedHow::Agent, None),
    ] {
        upsert_row(&pool, &r).await.unwrap();
    }
    doltlite_raw::commit_run(&pool, "annotations before rung 3")
        .await
        .unwrap();
    pool.close().await;

    let store = Store::open(root.path()).await.unwrap();
    let mut after: Vec<(String, Option<String>)> = all_rows_in(&store.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.annotation_uuid, r.decision.reviewed_at_utc))
        .collect();
    after.sort();
    store.close().await;
    assert_eq!(
        after,
        [
            ("reviewed".to_string(), Some("2026-02-01".to_string())),
            ("unreviewed".to_string(), Some("2026-01-01".to_string())),
            ("waiting".to_string(), None),
        ]
    );

    let store = Store::open(root.path()).await.unwrap();
    let refused = upsert_row(&store.pool, &row("said-again", DecidedHow::Manual, None))
        .await
        .unwrap_err();
    store.close().await;
    assert!(
        format!("{refused:#}").contains("CHECK constraint failed"),
        "{refused:#}"
    );
}

/// The store before rung 3, whose `annotations` has no `CHECK` on a
/// person's review: the rows a rung below it reads may have none.
const BEFORE_RUNG_3: [&str; 3] = [
    crate::schema::labels::DDL[0].1,
    ANNOTATIONS_BEFORE_RUNG_3,
    crate::schema::once::DDL[0].1,
];
const ANNOTATIONS_BEFORE_RUNG_3: &str = "CREATE TABLE IF NOT EXISTS annotations (
    annotation_uuid TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    shown_as TEXT,
    label_uuid TEXT,
    value INTEGER,
    text TEXT,
    decided_how TEXT NOT NULL,
    agent TEXT,
    reason TEXT,
    confidence REAL,
    run TEXT,
    decided_at_utc TEXT NOT NULL,
    reviewed_at_utc TEXT,
    edited_at_utc TEXT,
    tz_offset TEXT NOT NULL,
    PRIMARY KEY (annotation_uuid)
)";
