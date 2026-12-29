//! End-to-end test for the LinkedIn export ingester.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_linkedin::ingest::{self, db_path_for, FetchOptions, RawDb};
use datalib_etl_linkedin_render::{ids, organize::Linkedin};
use datalib_etl_organize_replay::{rendered, Rendered};
use datalib_sql::test_sql;

fn build_export(root: &Path) -> Result<()> {
    // Who the export belongs to. The primary address is deliberately not
    // the first row.
    fs::write(
        root.join("Email Addresses.csv"),
        "Email Address,Confirmed,Primary,Updated On\n\
         data.soong@starfleet.gov,Yes,No,Not Available\n\
         data@enterprise.starfleet.test,Yes,Yes,Not Available\n",
    )?;

    // Connections.csv with the Notes: preamble we strip, and the real
    // column shape (URL is the natural key → uuid identity).
    fs::write(
        root.join("Connections.csv"),
        "Notes:\n\"Some preamble text about email visibility.\"\n\n\
         First Name,Last Name,URL,Email Address,Company,Position,Connected On\n\
         Jean-Luc,Picard,https://www.linkedin.com/in/jlp,,Starfleet,Captain,16 Jun 2026\n\
         Beverly,Crusher,https://www.linkedin.com/in/bev,,Starfleet,CMO,17 Jun 2026\n",
    )?;

    // Member-id-suffixed filename → canonical table `comments`. Two
    // comments: one on the user's own ugcPost (merges into its Shares
    // thread by URN), one on someone else's post (its body isn't in the
    // export → a comment-only thread).
    // The third row is the undated case, and it is real: the live
    // manual-e2e corpus contains a comment whose `Date` the export left
    // blank, on a post that isn't in Shares. Its `created_at` must be
    // null, not `1970-01-01 00:00:00 UTC` in the transcript and a
    // genuine-looking 1970 row at the top of the grid.
    // The fourth row is how the real export quotes a comment: an embedded
    // quote is `\"`, not `""`, and the message spans lines. Read as
    // RFC-4180 it splits into fragment rows, one with message text in
    // `Date`.
    // The fifth is a second comment on the first row's post. A comment
    // has no id of its own in the export, and keying the table on `Link`
    // alone would keep only the last comment per post.
    fs::write(
        root.join("Comments_17529409.csv"),
        "Date,Link,Message\n\
         2026-05-08 09:00:00,https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216,Replying to my own post thread.\n\
         2026-05-08 09:30:00,https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216,And a second reply on the same post.\n\
         2026-04-30 15:32:07,https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226567681,\"Great point, Jean-Luc!\"\n\
         ,https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226567999,The export left this comment's Date blank.\n\
         2026-06-10 18:53:49,https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226568123,\"Back when I led the \\\"tea, Earl Grey\\\" replicator team,\n\nit was hot.\"\n",
    )?;

    // The user's own posts. The first shares a URN with a comment above
    // (they merge into one thread); the second is a standalone post whose
    // commentary quotes the other way the export does it: doubled (`""`).
    fs::write(
        root.join("Shares_17529409.csv"),
        "Date,ShareLink,ShareCommentary,SharedUrl,MediaUrl,Visibility\n\
         2026-05-07 16:41:18,https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216,Excited to share our new treemap viz!,,,MEMBER_NETWORK\n\
         2026-04-01 12:00:00,https://www.linkedin.com/feed/update/urn%3Ali%3Ashare%3A7448081445065035776,\"Check out \"\"this\"\" article\",https://example.com/article,,PUBLIC\n",
    )?;

    // Primary messages feed: two conversations.
    fs::write(
        root.join("messages.csv"),
        "CONVERSATION ID,CONVERSATION TITLE,FROM,SENDER PROFILE URL,TO,DATE,CONTENT\n\
         conv-a,,Picard,https://www.linkedin.com/in/jlp,Riker,2026-01-01 10:00:00 UTC,Report.\n\
         conv-a,,Riker,https://www.linkedin.com/in/wtr,Picard,2026-01-01 10:01:00 UTC,On my way.\n\
         conv-b,,Picard,https://www.linkedin.com/in/jlp,Data,2026-02-01 08:00:00 UTC,Status?\n",
    )?;

    // A second message-shaped feed (AI coach), same schema.
    fs::write(
        root.join("guide_messages.csv"),
        "CONVERSATION ID,CONVERSATION TITLE,FROM,SENDER PROFILE URL,TO,DATE,CONTENT\n\
         guide-1,Coaching,Guide,,You,2026-03-01 09:00:00 UTC,Welcome aboard.\n",
    )?;

    fs::write(
        root.join("Skills.csv"),
        "Name\nDiplomacy\nStarship Command\n",
    )?;

    // A CSV that isn't in KNOWN_FILES — should still ingest (with a WARN).
    fs::write(root.join("Some Future Feed.csv"), "Col A,Col B\nx,y\n")?;

    // An article: Articles/Articles/<file>.html (note the nested dir,
    // mirroring the real export layout).
    let articles = root.join("Articles").join("Articles");
    fs::create_dir_all(&articles)?;
    fs::write(
        articles.join("my-post.html"),
        "<html><body><h1>Treemaps</h1></body></html>",
    )?;
    Ok(())
}

async fn problems(db: &RawDb) -> Vec<(String, String)> {
    test_sql!("SELECT scope_key, sample FROM problems ORDER BY scope_key")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap()
}

/// What is made of the raw store under `raw_dir`.
async fn organized(raw_dir: &Path) -> Result<Rendered> {
    let source = Linkedin {
        source_id: "linkedin".to_string(),
    };
    rendered(&source, raw_dir).await
}

async fn rows(db: &RawDb, table: &str) -> Vec<serde_json::Value> {
    db.load_payloads(table).await.unwrap_or_default()
}

#[test]
fn ingests_complete_export_and_renders_all_message_feeds() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    build_export(&export)?;

    // The raw store lives alongside, mirroring `<data_root>/<name>/raw`.
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    rt.block_on(async {
        // ── download ──────────────────────────────────────────────
        // The test owns each store: one connection for the download and
        // the assertions both, because the file takes one writer at a
        // time.
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let summary = ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await
        .context("fetch")?;
        // Commit, the way the processor does in production: render reads
        // committed state only.
        datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "test: linkedin fetch").await?;

        // 8 CSVs + 1 articles batch = 9 "files".
        assert_eq!(summary.files, 9, "files (8 csv + articles)");
        assert_eq!(summary.parse_errors, 0, "no parse errors");

        // Member-id suffix stripped: table is `comments`, not
        // `comments_17529409`.
        let comments = rows(&db, "comments").await;
        assert_eq!(
            comments.len(),
            5,
            "comments rows: one per record, no fragments, two on one post"
        );
        assert!(
            rows(&db, "comments_17529409").await.is_empty(),
            "no member-id-suffixed table"
        );
        // The `\"`-quoted, multi-line comment is one row, unescaped, and
        // every `Date` is a date or blank — never a fragment of a message.
        let quoted = comments
            .iter()
            .find(|c| c["Date"] == "2026-06-10 18:53:49")
            .expect("the backslash-quoted comment landed as one row");
        assert_eq!(
            quoted["Message"],
            "Back when I led the \"tea, Earl Grey\" replicator team,\n\nit was hot."
        );
        for c in &comments {
            let date = c["Date"].as_str().unwrap_or_default();
            assert!(
                date.is_empty() || date.starts_with("2026-"),
                "a comment's Date is a date, not message text: {c}"
            );
        }
        // Shares ingested under the suffix-stripped `shares` table, and
        // the doubled-quote dialect still unescapes.
        let shares = rows(&db, "shares").await;
        assert_eq!(shares.len(), 2, "shares rows");
        assert!(
            shares
                .iter()
                .any(|s| s["ShareCommentary"] == "Check out \"this\" article"),
            "doubled quotes unescape: {shares:?}"
        );

        // Notes: preamble stripped, both connection rows landed.
        assert_eq!(rows(&db, "connections").await.len(), 2, "connections rows");

        // The unknown CSV still ingested under its slug.
        assert_eq!(
            rows(&db, "some_future_feed").await.len(),
            1,
            "unknown feed ingested"
        );

        // Articles HTML ingested, one row, payload carries the html.
        let articles = rows(&db, "articles").await;
        assert_eq!(articles.len(), 1, "one article row");
        let html = articles[0]["html"].as_str().unwrap_or_default();
        assert!(html.contains("Treemaps"), "article html captured");

        // ── render ───────────────────────────────────────────────
        // Handed over first: one doltlite file takes one connection at a
        // time.
        db.close().await;
        let Rendered { pages, nodes } = organized(&raw_dir).await?;
        let documents = |kind: &str| {
            let of = nodes.iter().filter(|n| n.kind == kind && n.is_document);
            of.collect::<Vec<_>>()
        };
        assert_eq!(
            documents("LinkedIn Chat").len(),
            3,
            "two feeds' conversations"
        );

        // Two shares (two URNs) + a comment that merges into the first +
        // a comment on an external post + the undated comment + the
        // backslash-quoted comment = 5 threads.
        assert_eq!(documents("LinkedIn Post").len(), 5, "five post threads");
        let post = |url: &str| {
            let of = documents("LinkedIn Post");
            let of = of.iter().find(|n| n.source_url.as_deref() == Some(url));
            of.unwrap_or_else(|| panic!("no post of {url}"))
                .uuid
                .clone()
        };

        // The account's own post, with its comments under it by shared URN.
        let ugc = "https://www.linkedin.com/feed/update/urn%3Ali%3AugcPost%3A7458194261025673216";
        let read = &pages[&post(ugc)];
        for said in [
            "Excited to share our new treemap viz!",
            "Replying to my own post thread.",
            "And a second reply on the same post.",
            "class=\"source-link\"",
            // Under the primary address of `Email Addresses.csv`.
            "[Me](mailto:data@enterprise.starfleet.test",
        ] {
            assert!(read.contains(said), "no {said} in {read}");
        }
        let linked = nodes.iter().filter(|n| n.kind == "LinkedIn Post Message");
        let linked = linked.filter(|n| n.source_url.as_deref() == Some(ugc));
        assert_eq!(linked.count(), 3, "each links to the post");

        // A comment on someone else's post, which the export leaves out.
        let act = "https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226567681";
        let read = &pages[&post(act)];
        assert!(read.contains("Great point, Jean-Luc!"), "{read}");
        assert!(
            read.contains("not included in the LinkedIn export"),
            "{read}"
        );

        // The undated comment: no node of its page has a stamp, never a
        // fabricated epoch, and the page says so in words.
        let undated =
            "https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226567999";
        let undated = post(undated);
        let on_it = nodes
            .iter()
            .filter(|n| n.document_uuid.as_ref() == Some(&undated));
        let stamps: Vec<_> = on_it.map(|n| n.created_at.as_deref()).collect();
        assert_eq!(
            stamps, [None; 3],
            "the page, the post left out, the comment"
        );
        let read = &pages[&undated];
        assert!(
            read.contains("(no timestamp)") && !read.contains("1970"),
            "{read}"
        );

        // The backslash-quoted comment has its quotes and both lines, and
        // nothing is minted from a fragment of it.
        let quoted =
            "https://www.linkedin.com/feed/update/urn%3Ali%3Aactivity%3A7401794121226568123";
        let read = &pages[&post(quoted)];
        assert!(
            read.contains("&quot;tea, Earl Grey&quot;") || read.contains("\"tea, Earl Grey\""),
            "{read}"
        );
        assert!(read.contains("it was hot."), "{read}");

        let page = documents("LinkedIn Skills");
        assert_eq!(page.len(), 1, "one skills page");
        let read = &pages[&page[0].uuid];
        assert!(
            read.contains("Diplomacy") && read.contains("Starship Command"),
            "{read}"
        );

        assert_eq!(documents("Contact").len(), 2, "two connections");
        let url = "https://www.linkedin.com/in/jlp";
        let row = documents("Contact");
        let row = row.iter().find(|n| n.upstream_id.as_deref() == Some(url));
        let row = row.expect("Picard, by his profile");
        assert_eq!(row.uuid, ids::connection("linkedin", url).uuid);
        assert_eq!(row.source_label, "LinkedIn");
        assert_eq!(row.source_url.as_deref(), Some(url));
        assert!(row.preview.contains("Captain"), "{}", row.preview);

        Ok::<_, anyhow::Error>(())
    })?;

    Ok(())
}

/// A CSV or an article that will not read is a `listing:` row naming the
/// file, the rows an earlier read stored stay, and the next read that
/// works clears the row.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_will_not_read_keeps_its_rows_and_is_a_problem_until_it_reads() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    build_export(&export)?;
    let articles = export.join("Articles").join("Articles");
    fs::write(
        articles.join("away-team.html"),
        "<html><body><h1>Away team</h1></body></html>",
    )?;
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;
    let db = RawDb::open(&db_path_for(&raw_dir)).await?;
    let fetch = || {
        ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
    };
    fetch().await?;
    assert_eq!(rows(&db, "connections").await.len(), 2);
    assert_eq!(rows(&db, "articles").await.len(), 2);

    // Not UTF-8: neither file can be read as text.
    let good_connections = fs::read(export.join("Connections.csv"))?;
    fs::write(export.join("Connections.csv"), b"First Name\n\xff\xfe\n")?;
    fs::write(articles.join("away-team.html"), b"<h1>\xff</h1>")?;
    let s = fetch().await?;
    assert_eq!(s.parse_errors, 2, "{s:?}");
    assert_eq!(
        rows(&db, "connections").await.len(),
        2,
        "the last read's rows stay"
    );
    assert_eq!(
        rows(&db, "articles").await.len(),
        2,
        "the article that would not read keeps its row, the other is still there"
    );
    let keys: Vec<String> = problems(&db).await.into_iter().map(|r| r.0).collect();
    assert_eq!(
        keys,
        [
            "listing:articles Articles/Articles/away-team.html",
            "listing:csv Connections.csv",
        ]
    );

    fs::write(export.join("Connections.csv"), good_connections)?;
    fs::write(articles.join("away-team.html"), "<h1>Away team, again</h1>")?;
    fetch().await?;
    assert_eq!(
        problems(&db).await,
        [],
        "both read, so neither is a problem"
    );
    db.close().await;
    Ok(())
}

/// An export path with nothing at it is not an empty export: the run
/// fails rather than reporting success with nothing read.
#[tokio::test(flavor = "multi_thread")]
async fn an_export_path_that_is_not_there_fails_the_run() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = RawDb::open(&db_path_for(tmp.path())).await?;
    let got = ingest::fetch(FetchOptions {
        db: db.clone(),
        input_path: tmp.path().join("not-unpacked-yet"),
        progress: Progress::noop(),
        control: Default::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    })
    .await;
    assert!(got.is_err(), "{got:?}");
    db.close().await;
    Ok(())
}

/// An article directory the walk could not read deletes no article.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_walk_error_deletes_no_article() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    build_export(&export)?;
    let db = RawDb::open(&db_path_for(tmp.path())).await?;
    let fetch = || {
        ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
    };
    fetch().await?;
    assert_eq!(rows(&db, "articles").await.len(), 1);

    fs::create_dir_all(export.join("Articles/Drafts"))?;
    fs::write(
        export.join("Articles/Drafts/log.html"),
        "<h1>Captain's log</h1>",
    )?;
    fs::remove_file(export.join("Articles/Articles/my-post.html"))?;
    std::os::unix::fs::symlink(
        export.join("nowhere"),
        export.join("Articles/Articles/lost"),
    )?;
    fetch().await?;
    assert_eq!(
        rows(&db, "articles").await.len(),
        2,
        "the new one lands and the one the walk did not see stays"
    );
    let keys: Vec<String> = problems(&db).await.into_iter().map(|r| r.0).collect();
    assert_eq!(keys, ["listing:files"]);
    db.close().await;
    Ok(())
}

/// A CSV that is nothing (0 bytes, or the Notes preamble and no header)
/// must not read as one listing no rows and empty its table. A CSV the export
/// left out keeps its table: the export form offers a subset. Only a
/// well-formed CSV with a header and no rows empties it.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_well_formed_csv_empties_its_table() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    build_export(&export)?;
    let db = RawDb::open(&db_path_for(tmp.path())).await?;
    let fetch = || {
        ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
    };
    fetch().await?;
    assert_eq!(rows(&db, "connections").await.len(), 2);
    assert_eq!(rows(&db, "messages").await.len(), 3);
    assert_eq!(rows(&db, "email_addresses").await.len(), 2);

    fs::write(export.join("Connections.csv"), b"")?;
    fs::write(
        export.join("Email Addresses.csv"),
        "Notes:\n\"Some preamble text about email visibility.\"\n",
    )?;
    fs::remove_file(export.join("messages.csv"))?;
    let s = fetch().await?;
    assert_eq!(
        rows(&db, "connections").await.len(),
        2,
        "a 0-byte Connections.csv is not an empty network"
    );
    assert_eq!(rows(&db, "email_addresses").await.len(), 2);
    assert_eq!(
        rows(&db, "messages").await.len(),
        3,
        "left out, not emptied"
    );
    assert_eq!(s.parse_errors, 2, "{s:?}");
    let keys: Vec<String> = problems(&db).await.into_iter().map(|r| r.0).collect();
    assert_eq!(
        keys,
        [
            "listing:csv Connections.csv",
            "listing:csv Email Addresses.csv"
        ]
    );

    fs::write(
        export.join("Connections.csv"),
        "First Name,Last Name,URL,Email Address,Company,Position,Connected On\n",
    )?;
    fetch().await?;
    assert!(rows(&db, "connections").await.is_empty());
    db.close().await;
    Ok(())
}

/// A message was keyed by a hash of its whole row, so archiving the
/// conversation, naming it, or a person changing their name or profile
/// link deleted every message of it and added it again under another id.
/// The next export has all four, one message more, and another order.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_export_keeps_the_ids_of_its_messages() -> Result<()> {
    let first_export = PathBuf::from(std::env::var("LINKEDIN_TNG_FIXTURE")?);
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    let sync = async |from: &Path| -> Result<BTreeSet<String>> {
        fs::write(
            export.join("messages.csv"),
            fs::read(from.join("messages.csv"))?,
        )?;
        let db = RawDb::open(&db_path_for(tmp.path())).await?;
        ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await?;
        datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "test").await?;
        db.close().await;
        let made = organized(tmp.path()).await?;
        Ok(made.nodes.into_iter().map(|n| n.uuid).collect())
    };
    let first = sync(&first_export).await?;
    assert_eq!(first.len(), 4, "a conversation and three messages");
    let second = sync(&first_export.with_file_name("linkedin_tng_v2")).await?;
    let gone: Vec<&String> = first.difference(&second).collect();
    assert!(gone.is_empty(), "{gone:#?}");
    assert_eq!(second.len(), 5, "and the message since");
    Ok(())
}

/// A store from before the message keys holds each message under a hash
/// of its whole row. The first rung of the ladder gives each the key a
/// sync of the same export would, with no export to read.
#[tokio::test(flavor = "multi_thread")]
async fn messages_stored_by_their_hash_are_rekeyed_on_open() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    fs::create_dir_all(&export)?;
    build_export(&export)?;
    let path = db_path_for(tmp.path());
    let db = RawDb::open(&path).await?;
    ingest::fetch(FetchOptions {
        db: db.clone(),
        input_path: export,
        progress: Progress::noop(),
        control: Default::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    })
    .await?;
    let stored = async |db: &RawDb| -> Result<Vec<(String, String)>> {
        Ok(test_sql!(
            "SELECT id, json(payload) FROM messages \
             UNION ALL SELECT id, json(payload) FROM guide_messages \
             UNION ALL SELECT id, json(payload) FROM comments ORDER BY id"
        )
        .query_as()
        .fetch_all(db.pool())
        .await?)
    };
    let synced = stored(&db).await?;
    for older in [
        test_sql!("UPDATE messages SET id = 'hash of ' || id"),
        test_sql!("UPDATE guide_messages SET id = 'hash of ' || id"),
        test_sql!("UPDATE _datalib_meta SET value = '0' WHERE key = 'schema_version'"),
    ] {
        older.query().execute(db.pool()).await?;
    }
    assert_ne!(stored(&db).await?, synced);
    datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "an earlier build").await?;
    db.close().await;

    let db = RawDb::open(&path).await?;
    assert_eq!(stored(&db).await?, synced);
    db.close().await;
    Ok(())
}
