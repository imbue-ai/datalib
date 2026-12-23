//! End-to-end test for the "SMS Backup & Restore" provider.

use datalib_etl_files::fingerprint_cache::FingerprintCache;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use datalib_etl::progress::Progress;
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::RawRange;
use datalib_etl_sms_backup_restore::ingest::{self, db_path_for, FetchOptions, RawDb};
use datalib_etl_sms_backup_restore_render::render;
use datalib_sql::{test_sql, test_sql_id, Sql};

fn fixture_root() -> PathBuf {
    // Under Bazel the fixture is staged into runfiles and pointed at by
    // `SMS_FIXTURE_DIR`; under cargo we fall back to the source tree.
    if let Ok(d) = std::env::var("SMS_FIXTURE_DIR") {
        return PathBuf::from(d);
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sms_backup_restore_tng")
}

/// The fixture as real files under `dir`, as a person's export is: the
/// tree bazel stages is all links, which the ingest does not follow.
fn fixture_copy(dir: &Path) -> Result<PathBuf> {
    let export = dir.join("export");
    fs::create_dir_all(&export)?;
    for entry in fs::read_dir(fixture_root())? {
        let from = entry?.path();
        fs::copy(&from, export.join(from.file_name().context("file name")?))?;
    }
    Ok(export)
}

#[test]
fn ingests_and_renders_the_tng_export() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = fixture_copy(tmp.path())?;
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    rt.block_on(async {
        // ── download ──────────────────────────────────────────────
        // The test owns the store: one connection for both downloads and
        // the assertions, because the file takes one writer at a time.
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let summary = ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            cache: FingerprintCache::open(&tmp.path().join("fpcache.sqlite")).await?,
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await
        .context("fetch")?;
        // Commit, the way the processor's `RawStoreSession` does in
        // production: render reads committed state only.
        datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "test: sms fetch").await?;

        assert_eq!(summary.files, 2, "2 xml files (sms + calls)");
        assert_eq!(summary.sms, 4, "4 plain SMS");
        assert_eq!(summary.mms, 3, "3 MMS");
        assert_eq!(summary.calls, 4, "4 calls");
        assert_eq!(summary.attachments, 3, "png + m4a + gif");
        assert_eq!(summary.blobs_stored, 3, "3 distinct blobs in CAS");
        assert_eq!(summary.parse_errors, 0);

        // 4 sms + 3 mms all land in one entity table.
        assert_eq!(db.load_payloads("sms_messages").await?.len(), 7);
        assert_eq!(db.load_payloads("sms_calls").await?.len(), 4);

        // CAS edge rows carry a blake3, and the bytes are in cas_objects.
        let edges: i64 = test_sql!("SELECT count(*) FROM sms_attachments WHERE blake3 IS NOT NULL")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert_eq!(edges, 3, "3 attachment edges with blake3");
        let blobs: i64 = test_sql!("SELECT count(*) FROM cas_objects")
            .query_scalar()
            .fetch_one(db.cas().pool())
            .await?;
        assert_eq!(blobs, 3, "3 blobs stored");

        // ── resume cursor ────────────────────────────────────────
        // A second pass over the unchanged files is a no-op: both
        // hash to what the cursor already stamped, so nothing
        // re-ingests — and the host cache answers without re-reading
        // a byte, because neither file's stat moved.
        let again = ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            cache: FingerprintCache::open(&tmp.path().join("fpcache.sqlite")).await?,
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await
        .context("second fetch")?;
        assert_eq!(again.files, 0, "unchanged files are skipped on re-run");
        assert_eq!(
            db.load_payloads("sms_messages").await?.len(),
            7,
            "no duplicate messages after re-ingest"
        );

        // ── render ───────────────────────────────────────────────
        // `render` opens the store itself, so hand the file over first:
        // one doltlite file takes one connection at a time.
        db.close().await;
        let mut docs: Vec<RenderedDocument> = Vec::new();
        {
            let mut on_doc = |d: RenderedDocument| {
                docs.push(d);
                Ok(())
            };
            render::render(
                &raw_dir,
                "sms_backup_restore",
                &Progress::noop(),
                &mut on_doc,
                RawRange::cold(),
                // One conversation's attachments a batch, so the MMS
                // conversations load apart.
                1,
            )
            .context("render")?;
        }

        // Five conversations: Picard (texts + mms + call merged), Worf
        // (text + mms), Deanna Troi (a call to her full number, and one
        // the phone logged without its country code), Geordi La Forge (one
        // text the account sent): one document each.
        assert_eq!(docs.len(), 5, "five conversations, got {}", docs.len());

        // A call's row names the other side by number, and a thread only
        // the account wrote in names them as its participant, so `with:`
        // that person finds both.
        let doc_of = |name: &str| {
            docs.iter()
                .find(|d| d.rows.iter().any(|r| r.name.as_deref() == Some(name)))
                .unwrap_or_else(|| panic!("no document for {name}"))
        };
        let mut troi_handles: Vec<Option<&str>> = docs
            .iter()
            .flat_map(|d| &d.rows)
            .filter(|r| r.author.as_deref() == Some("Deanna Troi"))
            .map(|r| r.author_handle.as_deref())
            .collect();
        troi_handles.sort();
        assert_eq!(
            troi_handles,
            [Some("tel:+12025550103"), Some("tel_local:2025550103")],
            "each call names Troi by the number the phone logged"
        );
        let geordi = doc_of("Geordi La Forge");
        let participants: Vec<String> = geordi
            .rows
            .iter()
            .find(|r| r.uuid == geordi.document_uuid)
            .unwrap()
            .supplied_terms()
            .unwrap()
            .into_iter()
            .filter(|t| t.kind.as_str() == "participant")
            .map(|t| t.value)
            .collect();
        assert_eq!(
            participants,
            ["tel:+12025550104"],
            "the thread only the account wrote in names Geordi by number"
        );

        let all_md: String = docs
            .iter()
            .map(|d| d.markdown())
            .collect::<Vec<_>>()
            .join("\n");

        // Texts + MMS captions render.
        assert!(all_md.contains("Make it so."), "inbound SMS body");
        assert!(all_md.contains("Aye, Captain."), "outbound SMS body");
        assert!(
            all_md.contains("The Enterprise approaches."),
            "image MMS caption"
        );
        assert!(
            all_md.contains("Captain's log, supplemental."),
            "audio MMS caption"
        );
        assert!(
            all_md.contains("Bat'leth practice at 0700."),
            "gif MMS caption"
        );

        // Attachments linked by their keys (image, audio, gif).
        assert!(
            all_md.contains("/ref/sms_attachments/"),
            "attachments linked by their keys in the blob store"
        );
        assert!(!all_md.contains("blobs/"), "nothing copied beside a page");
        assert!(
            all_md.contains("<audio"),
            "audio recording renders an inline player"
        );

        // Calls fold in as system notes of every flavor.
        assert!(all_md.contains("Incoming call"), "incoming call note");
        assert!(all_md.contains("Missed call"), "missed call note");
        assert!(all_md.contains("Outgoing call"), "outgoing call note");
        // Picard's incoming call shows its duration (95s → 1:35).
        assert!(all_md.contains("1:35"), "call duration formatted");
        assert!(
            all_md.contains("Outgoing call — [Deanna Troi](datalib:handle/tel_local/2025550103"),
            "a number with no country code is a chip"
        );

        Ok::<_, anyhow::Error>(())
    })?;

    Ok(())
}

/// #898: a backup file that is gone takes with it the records no other
/// file still holds, and only those. Snapshots overlap, so deleting an
/// older copy of the same messages deletes nothing.
#[test]
fn a_deleted_backup_takes_only_what_no_other_file_holds() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let sms = fs::read(fixture_root().join("sms-2369041512000.xml"))?;
    fs::write(input.join("sms-2369041512000.xml"), &sms)?;
    fs::write(input.join("sms-2369040112000.xml"), &sms)?;
    fs::copy(
        fixture_root().join("calls-2369041512000.xml"),
        input.join("calls-2369041512000.xml"),
    )?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let fetch = |db: &RawDb| {
            let db = db.clone();
            let input = input.clone();
            let cache = tmp.path().join("fpcache.sqlite");
            async move {
                ingest::fetch(FetchOptions {
                    db,
                    input_path: input,
                    cache: FingerprintCache::open(&cache).await?,
                    progress: Progress::noop(),
                    control: Default::default(),
                    now: datalib_time::IsoOffsetTimestamp::now_local(),
                })
                .await
            }
        };
        let count = |db: &RawDb, table: &'static str| {
            let pool = db.pool().clone();
            async move {
                Sql::dynamic(test_sql_id!(), format!("SELECT count(*) FROM {table}"))
                    .query_scalar::<i64>()
                    .fetch_one(&pool)
                    .await
            }
        };
        fetch(&db).await?;
        assert_eq!(count(&db, "sms_messages").await?, 7);
        assert_eq!(count(&db, "sms_calls").await?, 4);

        fs::remove_file(input.join("sms-2369040112000.xml"))?;
        let older_gone = fetch(&db).await?;
        assert_eq!(older_gone.files_removed, 1);
        assert_eq!(
            older_gone.removed, 0,
            "the newer backup holds every message"
        );
        assert_eq!(count(&db, "sms_messages").await?, 7);
        assert_eq!(count(&db, "sms_attachments").await?, 3);

        fs::remove_file(input.join("calls-2369041512000.xml"))?;
        let calls_gone = fetch(&db).await?;
        assert_eq!(calls_gone.removed, 4);
        assert_eq!(count(&db, "sms_calls").await?, 0);
        assert_eq!(count(&db, "sms_messages").await?, 7);

        // A backup rewritten in place is the whole of that snapshot: a
        // message the new one no longer carries was deleted.
        let path = input.join("sms-2369041512000.xml");
        let xml = fs::read_to_string(&path)?;
        let first_sms = xml.find("<sms ").expect("an <sms> element");
        let end = first_sms + xml[first_sms..].find("/>").expect("self-closing <sms>") + 2;
        fs::write(&path, format!("{}{}", &xml[..first_sms], &xml[end..]))?;
        let rewritten = fetch(&db).await?;
        assert_eq!(rewritten.removed, 1);
        assert_eq!(count(&db, "sms_messages").await?, 6);

        // Nothing is gone any more, so a quiet run reads nothing.
        let quiet = fetch(&db).await?;
        assert_eq!((quiet.files, quiet.files_removed), (0, 0));
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// A walk that could not read an entry cannot tell a deleted backup from
/// one it failed to see, so nothing is deleted.
#[cfg(unix)]
#[test]
fn a_walk_error_deletes_nothing() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    fs::copy(
        fixture_root().join("calls-2369041512000.xml"),
        input.join("calls-2369041512000.xml"),
    )?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let cache = tmp.path().join("fpcache.sqlite");
        let opts = |db: &RawDb, cache: FingerprintCache| FetchOptions {
            db: db.clone(),
            input_path: input.clone(),
            cache,
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        };
        ingest::fetch(opts(&db, FingerprintCache::open(&cache).await?)).await?;

        fs::remove_file(input.join("calls-2369041512000.xml"))?;
        std::os::unix::fs::symlink(input.join("nowhere"), input.join("sms-dangling.xml"))?;
        let s = ingest::fetch(opts(&db, FingerprintCache::open(&cache).await?)).await?;
        assert_eq!(s.removed, 0);
        let calls: i64 = test_sql!("SELECT count(*) FROM sms_calls")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert_eq!(calls, 4);
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// An export can be made by anyone. A link in it named `.xml` was
/// followed, and the file it pointed at, anywhere on the machine, was
/// read as a backup.
#[cfg(unix)]
#[test]
fn a_link_in_the_export_is_not_read() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    fs::create_dir_all(&outside)?;
    fs::copy(
        fixture_root().join("calls-2369041512000.xml"),
        input.join("calls-2369041512000.xml"),
    )?;
    fs::copy(
        fixture_root().join("sms-2369041512000.xml"),
        outside.join("sms-2369041512000.xml"),
    )?;
    std::os::unix::fs::symlink(
        outside.join("sms-2369041512000.xml"),
        input.join("sms-2369041512000.xml"),
    )?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let s = fetch_dir(&db, &input, &tmp.path().join("fpcache.sqlite")).await?;
        assert_eq!((s.sms, s.mms, s.calls), (0, 0, 4), "{s:?}");
        let messages: i64 = test_sql!("SELECT count(*) FROM sms_messages")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert_eq!(messages, 0);
        let samples: Vec<(String, String)> =
            test_sql!("SELECT scope_key, sample FROM problems ORDER BY scope_key")
                .query_as()
                .fetch_all(db.pool())
                .await?;
        assert!(
            samples
                .iter()
                .any(|(key, sample)| key == "listing:files" && sample.contains("symbolic link")),
            "{samples:?}"
        );
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

async fn fetch_dir(
    db: &RawDb,
    input: &std::path::Path,
    cache: &std::path::Path,
) -> Result<ingest::FetchSummary> {
    ingest::fetch(FetchOptions {
        db: db.clone(),
        input_path: input.to_path_buf(),
        cache: FingerprintCache::open(cache).await?,
        progress: Progress::noop(),
        control: Default::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    })
    .await
}

async fn problems(db: &RawDb) -> Result<Vec<(String, String)>> {
    Ok(
        test_sql!("SELECT scope_key, severity FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(db.pool())
            .await?,
    )
}

/// A backup file that would not parse was a log line and a count; the
/// rest of the export landed with nothing naming the file it lacked. Its
/// row stands, without the file being read again, until it changes.
#[test]
fn a_file_that_will_not_parse_is_a_problem_until_it_does() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    fs::copy(
        fixture_root().join("calls-2369041512000.xml"),
        input.join("calls-2369041512000.xml"),
    )?;
    let broken = input.join("sms-2369040112000.xml");
    fs::write(
        &broken,
        r#"<smses count="1"><sms address=+17015550101 /></smses>"#,
    )?;
    let cache = tmp.path().join("fpcache.sqlite");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let unparsed = vec![(
            "ingested_files:sms_backup_restore/xml:sms-2369040112000.xml".to_string(),
            "error".to_string(),
        )];
        fetch_dir(&db, &input, &cache).await?;
        assert_eq!(problems(&db).await?, unparsed);

        let quiet = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(
            (quiet.files, quiet.parse_errors),
            (0, 0),
            "a file that will not parse is not read again until it changes"
        );
        assert_eq!(problems(&db).await?, unparsed);

        fs::copy(fixture_root().join("sms-2369041512000.xml"), &broken)?;
        fetch_dir(&db, &input, &cache).await?;
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// An XML file that is not an export was stamped as done with a log
/// line, so nothing ever said it was there and not read.
#[test]
fn an_xml_file_that_is_no_export_is_a_problem() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    fs::copy(
        fixture_root().join("calls-2369041512000.xml"),
        input.join("calls-2369041512000.xml"),
    )?;
    fs::write(
        input.join("sms-2369040112000.xml"),
        r#"<captains_log stardate="41153.7">Our destination is Deneb IV.</captains_log>"#,
    )?;
    let cache = tmp.path().join("fpcache.sqlite");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let foreign = vec![(
            "ingested_files:sms_backup_restore/xml:sms-2369040112000.xml".to_string(),
            "warning".to_string(),
        )];
        let first = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(first.files, 1, "the calls export beside it reads");
        assert!(first.calls > 0);
        assert_eq!(problems(&db).await?, foreign);

        let quiet = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(quiet.files, 0, "it is not read again until it changes");
        assert_eq!(problems(&db).await?, foreign);
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// An MMS part whose base64 would not decode vanished from the message,
/// with only a log line to say it had been there.
#[test]
fn an_mms_part_that_will_not_decode_is_a_problem_until_it_does() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let mms = |data: &str| {
        format!(
            r#"<smses count="1">
  <mms date="2369041512000" msg_box="1" address="+17015550101" m_id="NCC-1701-D">
    <parts>
      <part seq="0" ct="image/gif" cl="image000001.gif" data="{data}" />
      <part seq="0" ct="text/plain" text="Shields up" />
    </parts>
  </mms>
</smses>"#
        )
    };
    let path = input.join("sms-2369041512000.xml");
    fs::write(&path, mms("%%% not base64 %%%"))?;
    let cache = tmp.path().join("fpcache.sqlite");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        let rows = problems(&db).await?;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(
            rows[0].0.starts_with("sms_attachments:") && rows[0].0.ends_with("/image000001.gif"),
            "{rows:?}"
        );
        assert_eq!(rows[0].1, "error");

        let gif = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
        fs::write(&path, mms(gif))?;
        fetch_dir(&db, &input, &cache).await?;
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// A backup taken without media holds MMS parts with nothing in them. They
/// went without a word. It is one row a file, whatever the count, and it goes
/// when the file holds them.
#[test]
fn mms_parts_with_no_data_are_one_row_a_file() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let mms = |parts: &str| {
        format!(
            r#"<smses count="1">
  <mms date="2369041512000" msg_box="1" address="+17015550101" m_id="NCC-1701-D">
    <parts>{parts}<part seq="0" ct="text/plain" text="Shields up" /></parts>
  </mms>
</smses>"#
        )
    };
    let path = input.join("sms-2369041512000.xml");
    fs::write(
        &path,
        mms(
            r#"<part seq="0" ct="image/gif" cl="a.gif" /><part seq="0" ct="video/mp4" cl="b.mp4" />"#,
        ),
    )?;
    let cache = tmp.path().join("fpcache.sqlite");
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        let rows = problems(&db).await?;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1, "warning");
        let said: String = test_sql!("SELECT sample FROM problems")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert!(said.starts_with("2 MMS part(s) "), "{said}");

        fs::write(&path, mms(""))?;
        fetch_dir(&db, &input, &cache).await?;
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// A run that deletes nothing because a file would not parse must not
/// stamp the rewritten file. If it did, the next run would see nothing
/// rewritten, read only the new file, delete nothing and drop the
/// `listing:removed_records` row: what left the rewritten file would
/// never be deleted.
#[test]
fn deletions_held_back_are_made_once_every_file_reads() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let sms = input.join("sms-2369041512000.xml");
    fs::copy(fixture_root().join("sms-2369041512000.xml"), &sms)?;
    let cache = tmp.path().join("fpcache.sqlite");
    let messages = |db: &RawDb| {
        let pool = db.pool().clone();
        async move {
            test_sql!("SELECT count(*) FROM sms_messages")
                .query_scalar::<i64>()
                .fetch_one(&pool)
                .await
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        assert_eq!(messages(&db).await?, 7);

        // One message leaves the backup, and a new file will not parse.
        let xml = fs::read_to_string(&sms)?;
        let first = xml.find("<sms ").expect("an <sms> element");
        let end = first + xml[first..].find("/>").expect("self-closing <sms>") + 2;
        fs::write(&sms, format!("{}{}", &xml[..first], &xml[end..]))?;
        let broken = input.join("sms-2369040112000.xml");
        fs::write(&broken, r#"<smses count="1"><sms address=+1701 /></smses>"#)?;
        let held = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(held.removed, 0);
        assert!(problems(&db)
            .await?
            .iter()
            .any(|(k, _)| k == "listing:removed_records"));

        fs::write(&broken, r#"<smses count="0"></smses>"#)?;
        let caught_up = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(caught_up.removed, 1);
        assert_eq!(messages(&db).await?, 6);
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// A backup rewritten to nothing (0 bytes, bytes that are not XML, or a
/// copy cut off before its end) read as a clean archive holding fewer
/// messages, and the prune deleted every message only it held. Each is a
/// problem on the file and deletes nothing.
#[test]
fn a_backup_that_is_recognizably_nothing_deletes_nothing() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let sms = input.join("sms-2369041512000.xml");
    fs::copy(fixture_root().join("sms-2369041512000.xml"), &sms)?;
    let whole = fs::read_to_string(&sms)?;
    let cut_off = whole[..whole.rfind("<sms ").expect("an <sms> element")].to_string();
    let cache = tmp.path().join("fpcache.sqlite");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let messages = |db: &RawDb| {
            let pool = db.pool().clone();
            async move {
                test_sql!("SELECT count(*) FROM sms_messages")
                    .query_scalar::<i64>()
                    .fetch_one(&pool)
                    .await
            }
        };
        fetch_dir(&db, &input, &cache).await?;
        assert_eq!(messages(&db).await?, 7);

        for (what, bytes) in [
            ("an empty file", String::new()),
            (
                "bytes that are not XML",
                "\u{1}\u{2} not a backup".to_string(),
            ),
            ("a copy cut off before its end", cut_off),
        ] {
            fs::write(&sms, &bytes)?;
            let s = fetch_dir(&db, &input, &cache).await?;
            assert_eq!(s.removed, 0, "{what} deleted messages");
            assert_eq!(messages(&db).await?, 7, "{what} deleted messages");
            assert!(
                problems(&db).await?.iter().any(
                    |(k, _)| k == "ingested_files:sms_backup_restore/xml:sms-2369041512000.xml"
                ),
                "{what} is a problem on the file"
            );
        }

        // An empty backup that says so is a backup of nothing.
        fs::write(&sms, r#"<?xml version='1.0' ?><smses count="0"></smses>"#)?;
        let emptied = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(emptied.removed, 7);
        assert_eq!(messages(&db).await?, 0);
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// The files read were stamped in one transaction and the records no file
/// held were pruned in a later one. A run that failed between the two left
/// the rewritten file stamped as read, so no later run read every file
/// again and the record it dropped was never deleted.
#[test]
fn a_run_that_fails_before_its_prune_prunes_on_the_next() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let sms = input.join("sms-2369041512000.xml");
    fs::copy(fixture_root().join("sms-2369041512000.xml"), &sms)?;
    let cache = tmp.path().join("fpcache.sqlite");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;

        let xml = fs::read_to_string(&sms)?;
        let first = xml.find("<sms ").expect("an <sms> element");
        let end = first + xml[first..].find("/>").expect("self-closing <sms>") + 2;
        fs::write(&sms, format!("{}{}", &xml[..first], &xml[end..]))?;

        // The run fails at its prune, the way a crash there would end it.
        test_sql!(
            "CREATE TRIGGER refuse_prune BEFORE DELETE ON sms_messages \
             BEGIN SELECT RAISE(ABORT, 'crash at the prune'); END"
        )
        .query()
        .execute(db.pool())
        .await?;
        assert!(fetch_dir(&db, &input, &cache).await.is_err());
        test_sql!("DROP TRIGGER refuse_prune")
            .query()
            .execute(db.pool())
            .await?;

        fetch_dir(&db, &input, &cache).await?;
        let messages: i64 = test_sql!("SELECT count(*) FROM sms_messages")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert_eq!(messages, 6, "the message the backup dropped is deleted");
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

/// Reading an unchanged export again must leave the store as it was but
/// for the run's own `sync_runs` row: a re-stamped sidecar is a bigger
/// store on every sync.
#[test]
fn reading_an_unchanged_export_again_commits_only_its_run() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = fixture_copy(tmp.path())?;
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;
    let cache = tmp.path().join("fpcache.sqlite");
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let mut commits = Vec::new();
        for _ in 0..2 {
            fetch_dir(&db, &export, &cache).await?;
            commits.push(datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?);
        }
        let changed = datalib_etl::doltlite_raw::tables_changed(
            db.pool(),
            commits[0].as_deref().expect("the first read commits"),
            commits[1]
                .as_deref()
                .expect("the second commits its run's row"),
        )
        .await?;
        db.close().await;
        assert_eq!(
            changed,
            ["sync_runs"],
            "reading an unchanged export again changes nothing in the store but its run's row"
        );
        Ok(())
    })
}

/// An MMS keeps the addresses it went between, the account's own sender
/// among them; a store whose MMS were kept without them reads its
/// unchanged export once more, and then no more.
#[test]
fn a_store_from_before_addrs_reads_its_export_once_more() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = fixture_copy(tmp.path())?;
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;
    let cache = tmp.path().join("fpcache.sqlite");
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let sent_from = test_sql!(
            "SELECT json_extract(a.value, '$.address') FROM sms_messages, \
                         json_each(json_extract(payload, '$.addrs')) a \
                         WHERE kind = 'mms' AND box_kind = 'sent' \
                         AND json_extract(a.value, '$.type') = 137"
        );
        let without = test_sql!(
            "SELECT count(*) FROM sms_messages \
                       WHERE kind = 'mms' AND json_extract(payload, '$.addrs') IS NULL"
        );

        fetch_dir(&db, &export, &cache).await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "first").await?;
        let senders: Vec<String> = sent_from.query_scalar().fetch_all(db.pool()).await?;
        assert_eq!(senders, ["+12025550100"]);

        test_sql!("UPDATE sms_messages SET payload = jsonb_remove(payload, '$.addrs')")
            .query()
            .execute(db.pool())
            .await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "a store from before").await?;
        let lacking: i64 = without.query_scalar().fetch_one(db.pool()).await?;
        assert!(lacking > 0);

        let again = fetch_dir(&db, &export, &cache).await?;
        assert!(
            again.mms > 0,
            "the unchanged export is read again: {again:?}"
        );
        datalib_etl::doltlite_raw::commit_run(db.pool(), "again").await?;
        let lacking: i64 = without.query_scalar().fetch_one(db.pool()).await?;
        assert_eq!(lacking, 0);

        let then = fetch_dir(&db, &export, &cache).await?;
        assert_eq!(then.mms, 0, "and then it is not: {then:?}");
        db.close().await;
        Ok(())
    })
}

/// A backup that will not open may hold any message, so a run that reads
/// every other file deletes nothing while it is unread. Otherwise the
/// prune would take every record only that file holds.
#[cfg(unix)]
#[test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
fn a_backup_that_will_not_open_holds_deletions_back() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let raw_dir = tmp.path().join("raw");
    let input = tmp.path().join("input");
    fs::create_dir_all(&raw_dir)?;
    fs::create_dir_all(&input)?;
    let sms = input.join("sms-2369041512000.xml");
    let calls = input.join("calls-2369041512000.xml");
    fs::copy(fixture_root().join("sms-2369041512000.xml"), &sms)?;
    fs::copy(fixture_root().join("calls-2369041512000.xml"), &calls)?;
    let cache = tmp.path().join("fpcache.sqlite");
    let count = |db: &RawDb, table: &'static str| {
        let pool = db.pool().clone();
        async move {
            Sql::dynamic(
                test_sql_id!(),
                format!(
                    // Audited: `table` is a literal at every call below.
                    "SELECT count(*) FROM {table}"
                ),
            )
            .query_scalar::<i64>()
            .fetch_one(&pool)
            .await
        }
    };
    let set_mode = |mode| fs::set_permissions(&calls, fs::Permissions::from_mode(mode));

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        let (messages, calls_held) = (
            count(&db, "sms_messages").await?,
            count(&db, "sms_calls").await?,
        );
        assert!(calls_held > 0);

        // One message leaves the backup, and the calls backup will not open.
        let xml = fs::read_to_string(&sms)?;
        let first = xml.find("<sms ").expect("an <sms> element");
        let end = first + xml[first..].find("/>").expect("self-closing <sms>") + 2;
        fs::write(&sms, format!("{}{}", &xml[..first], &xml[end..]))?;
        set_mode(0o000)?;
        assert!(fs::read(&calls).is_err(), "this user reads a mode-000 file");
        let held = fetch_dir(&db, &input, &cache).await;
        set_mode(0o644)?;
        assert_eq!(held?.removed, 0);
        assert_eq!(count(&db, "sms_calls").await?, calls_held);
        let keys: Vec<String> = problems(&db).await?.into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            keys,
            ["files:calls-2369041512000.xml", "listing:removed_records"]
        );

        let caught_up = fetch_dir(&db, &input, &cache).await?;
        assert_eq!(caught_up.removed, 1);
        assert_eq!(count(&db, "sms_messages").await?, messages - 1);
        assert_eq!(count(&db, "sms_calls").await?, calls_held);
        assert!(problems(&db).await?.is_empty());
        db.close().await;
        Ok::<_, anyhow::Error>(())
    })
}

// ── read marks ───────────────────────────────────────────────────────

const PICARD_ORDER: &str =
    r#"body="Make it so. 🚀" toa="null" sc_toa="null" service_center="null" read="1""#;
const WORF_SAYING: &str =
    r#"body="Today is a good day to die." toa="null" sc_toa="null" service_center="null" read="1""#;

/// The fixture's texts with Picard's order marked `read="{picard_read}"`
/// and Worf's saying nothing of whether it was read.
fn backup_xml(picard_read: &str) -> Result<String> {
    let xml = fs::read_to_string(fixture_root().join("sms-2369041512000.xml"))?;
    assert!(xml.contains(PICARD_ORDER) && xml.contains(WORF_SAYING));
    Ok(xml
        .replace(
            PICARD_ORDER,
            &PICARD_ORDER.replace(r#"read="1""#, &format!(r#"read="{picard_read}""#)),
        )
        .replace(WORF_SAYING, WORF_SAYING.trim_end_matches(r#" read="1""#)))
}

fn write_backup(dir: &std::path::Path, at: &str, xml: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::write(dir.join(format!("sms-{at}.xml")), xml)?;
    Ok(())
}

/// Every mark, as `(the message's text, read)`.
async fn marks(db: &RawDb) -> Result<Vec<(String, i64)>> {
    Ok(test_sql!(
        "SELECT coalesce(json_extract(s.payload, '$.body'), json_extract(s.payload, '$.text')), \
                m.read \
           FROM read_marks m JOIN sms_messages s ON s.id = m.id \
          WHERE m.read_through IS NULL ORDER BY 1"
    )
    .query_as()
    .fetch_all(db.pool())
    .await?)
}

async fn payloads(db: &RawDb) -> Result<Vec<(String, String)>> {
    Ok(
        test_sql!("SELECT id, hex(payload) FROM sms_messages ORDER BY id")
            .query_as()
            .fetch_all(db.pool())
            .await?,
    )
}

/// Render the store, from `cursor` when given. The driver is taken to
/// have found nothing stale through the declared inputs, so what renders
/// is what the provider's own scan names.
fn render_from(
    rt: &tokio::runtime::Runtime,
    raw_dir: &std::path::Path,
    cursor: Option<&str>,
) -> Result<(Vec<RenderedDocument>, Option<String>)> {
    let nothing_stale = std::collections::HashSet::<String>::new();
    let range = RawRange {
        cursor,
        pin: None,
        stale: cursor.map(|_| &nothing_stale),
    };
    let mut docs = Vec::new();
    // Render blocks in place, which takes a multi-threaded runtime.
    let outcome = rt.block_on(async {
        render::render(
            raw_dir,
            "sms_backup_restore",
            &Progress::noop(),
            &mut |d: RenderedDocument| {
                docs.push(d);
                Ok(())
            },
            range,
            u64::MAX,
        )
    })?;
    Ok((docs, outcome.new_head))
}

/// The messages a document draws unread, by their wrappers.
fn unread_in(doc: &RenderedDocument) -> Vec<String> {
    let md = doc.markdown();
    md.split(r#"<div id="m-"#)
        .skip(1)
        .filter(|s| s.split('>').next().unwrap().contains(" unread"))
        .map(str::to_string)
        .collect()
}

fn conversation_of(doc: &RenderedDocument) -> &str {
    doc.rows
        .iter()
        .find_map(|r| r.name.as_deref())
        .unwrap_or_default()
}

/// A message's read flag in its payload would make a read rewrite the
/// whole message, so it is a row of its own in `read_marks` and the
/// payload keeps none; a backup that says nothing leaves no mark, and a message
/// that goes takes its mark with it. Only a message someone else sent
/// that the backup says is unread draws unread.
#[test]
fn a_messages_read_flag_is_a_mark_of_its_own() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (input, raw_dir) = (tmp.path().join("in"), tmp.path().join("raw"));
    let cache = tmp.path().join("fp.sqlite");
    let xml = backup_xml("0")?;
    write_backup(&input, "2369041512000", &xml)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?;
        let flagged: i64 = test_sql!(
            "SELECT count(*) FROM sms_messages WHERE json_type(payload, '$.read') IS NOT NULL"
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await?;
        assert_eq!(flagged, 0, "no payload keeps a read flag");
        let held = marks(&db).await?;
        assert_eq!(
            held.len(),
            3,
            "every message received, but Worf's: {held:?}"
        );
        assert_eq!(
            held.iter()
                .filter(|(_, read)| *read == 0)
                .collect::<Vec<_>>(),
            [&("Make it so. 🚀".to_string(), 0)]
        );
        db.close().await;
        anyhow::Ok(())
    })?;

    let (docs, _) = render_from(&rt, &raw_dir, None)?;
    let unread: Vec<String> = docs.iter().flat_map(unread_in).collect();
    assert_eq!(unread.len(), 1, "{unread:?}");
    assert!(unread[0].contains("Make it so."), "{}", unread[0]);

    // Picard's order leaves the backup: its mark goes with it.
    let start = xml.find(r#"body="Make it so. 🚀""#).unwrap();
    let start = xml[..start].rfind("<sms ").unwrap();
    let end = start + xml[start..].find("/>").unwrap() + 2;
    write_backup(
        &input,
        "2369041512000",
        &format!("{}{}", &xml[..start], &xml[end..]),
    )?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        assert_eq!(fetch_dir(&db, &input, &cache).await?.removed, 1);
        let held = marks(&db).await?;
        let orphans: i64 = test_sql!(
            "SELECT count(*) FROM read_marks WHERE id NOT IN (SELECT id FROM sms_messages)"
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await?;
        db.close().await;
        assert_eq!(held.len(), 2);
        assert!(held.iter().all(|(_, read)| *read == 1), "{held:?}");
        assert_eq!(orphans, 0);
        anyhow::Ok(())
    })
}

/// A newer backup that says only that Picard's order was read changes
/// no message. The mark alone still moves the store's version, so the
/// next render redraws Picard's conversation, now read, and no other.
#[test]
fn a_read_alone_moves_the_version_and_redraws_its_conversation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (input, raw_dir) = (tmp.path().join("in"), tmp.path().join("raw"));
    let cache = tmp.path().join("fp.sqlite");
    write_backup(&input, "2369041512000", &backup_xml("0")?)?;
    let rt = tokio::runtime::Runtime::new()?;
    let version = || -> Result<Option<String>> {
        rt.block_on(datalib_etl::doltlite_raw::content_commit_at_path(
            &db_path_for(&raw_dir),
        ))
    };
    let fetch = || -> Result<Option<String>> {
        rt.block_on(async {
            let db = RawDb::open(&db_path_for(&raw_dir)).await?;
            fetch_dir(&db, &input, &cache).await?;
            let head = datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?;
            db.close().await;
            Ok(head)
        })
    };
    fetch()?;
    let before = version()?;
    let (_, cursor) = render_from(&rt, &raw_dir, None)?;
    let cursor = cursor.expect("a rendered commit");

    write_backup(&input, "2369041612000", &backup_xml("1")?)?;
    fetch()?;
    assert_ne!(version()?, before, "the read moved the store's version");
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        let moved: i64 = test_sql!(
            "SELECT count(*) FROM dolt_diff_sms_messages(?, 'HEAD') WHERE diff_type != 'unchanged'"
        )
        .query_scalar()
        .bind(&cursor)
        .fetch_one(db.pool())
        .await?;
        db.close().await;
        assert_eq!(moved, 0, "no message changed");
        anyhow::Ok(())
    })?;

    let (docs, _) = render_from(&rt, &raw_dir, Some(&cursor))?;
    let redrawn: Vec<&str> = docs.iter().map(conversation_of).collect();
    assert_eq!(redrawn, ["Jean-Luc Picard"]);
    assert!(
        unread_in(&docs[0]).is_empty(),
        "the order now reads as read"
    );
    Ok(())
}

/// A store an older build wrote keyed each message by a recipe that
/// hashed its text with sha256. Rung 2 forgets the file stamps, so the
/// next sync reads every backup, writes each message under this build's
/// id with its attachments and read mark, and deletes it under the old.
#[test]
fn rung_2_rekeys_every_message_by_reading_every_backup_again() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (input, raw_dir) = (tmp.path().join("in"), tmp.path().join("raw"));
    let cache = tmp.path().join("fp.sqlite");
    write_backup(&input, "2369041512000", &backup_xml("0")?)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?;
        let ids = |db: RawDb| async move {
            let ids: Vec<String> = test_sql!("SELECT id FROM sms_messages ORDER BY id")
                .query_scalar()
                .fetch_all(db.pool())
                .await
                .unwrap();
            ids
        };
        let fresh = ids(db.clone()).await;
        let held = marks(&db).await?;
        assert!(!fresh.is_empty());

        // An older build's ids: the same rows under other keys.
        for sql in [
            test_sql!("UPDATE sms_messages SET id = 'old-' || id"),
            test_sql!("UPDATE read_marks SET id = 'old-' || id"),
            test_sql!("UPDATE sms_attachments SET owner_id = 'old-' || owner_id"),
            test_sql!("UPDATE _datalib_meta SET value = '1' WHERE key = 'schema_version'"),
        ] {
            sql.query().execute(db.pool()).await?;
        }
        datalib_etl::doltlite_raw::commit_run(db.pool(), "an older build's ids").await?;
        db.close().await;

        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &cache).await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?;
        assert_eq!(
            ids(db.clone()).await,
            fresh,
            "every message under this build's id"
        );
        assert_eq!(marks(&db).await?, held);
        let stale: i64 = test_sql!(
            "SELECT (SELECT count(*) FROM read_marks WHERE id LIKE 'old-%') \
                  + (SELECT count(*) FROM sms_attachments WHERE owner_id LIKE 'old-%')"
        )
        .query_scalar()
        .fetch_one(db.pool())
        .await?;
        assert_eq!(stale, 0, "nothing is left under an old id");
        db.close().await;
        anyhow::Ok(())
    })
}

/// A store from before `read_marks` kept each message's flag in its
/// payload, `null` where the backup said nothing. Opening it moves every
/// flag to a mark, leaves each payload byte for byte as this build's
/// ingest writes it, so the next read of the same backup changes
/// nothing, and keeps the file cursors.
#[test]
fn a_store_from_before_read_marks_moves_its_flags_on_open() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (input, raw_dir) = (tmp.path().join("in"), tmp.path().join("raw"));
    write_backup(&input, "2369041512000", &backup_xml("0")?)?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async {
        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        fetch_dir(&db, &input, &tmp.path().join("fp.sqlite")).await?;
        datalib_etl::doltlite_raw::commit_run(db.pool(), "test").await?;
        let written = payloads(&db).await?;
        let held = marks(&db).await?;
        let files: i64 = test_sql!("SELECT count(*) FROM ingested_files")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;

        // The shape the build before wrote: `read` in the payload, keys
        // in serde_json's order, and no `read_marks`.
        let rows: Vec<(String, String, Option<i64>)> = test_sql!(
            "SELECT s.id, json(s.payload), m.read FROM sms_messages s \
               LEFT JOIN read_marks m ON m.id = s.id"
        )
        .query_as()
        .fetch_all(db.pool())
        .await?;
        for (id, payload, read) in rows {
            let mut v: serde_json::Value = serde_json::from_str(&payload)?;
            v["read"] = read.map(|r| r != 0).into();
            test_sql!("UPDATE sms_messages SET payload = jsonb(?) WHERE id = ?")
                .query()
                .bind(v.to_string())
                .bind(&id)
                .execute(db.pool())
                .await?;
        }
        for sql in [
            test_sql!("DROP TABLE read_marks"),
            test_sql!("UPDATE _datalib_meta SET value = '0' WHERE key = 'schema_version'"),
        ] {
            sql.query().execute(db.pool()).await?;
        }
        let old = datalib_etl::doltlite_raw::commit_run(db.pool(), "a store from before")
            .await?
            .expect("a commit");
        assert_ne!(payloads(&db).await?, written);
        db.close().await;

        let db = RawDb::open(&db_path_for(&raw_dir)).await?;
        assert_eq!(
            payloads(&db).await?,
            written,
            "each payload as ingest writes it"
        );
        assert_eq!(marks(&db).await?, held);
        let files_now: i64 = test_sql!("SELECT count(*) FROM ingested_files")
            .query_scalar()
            .fetch_one(db.pool())
            .await?;
        assert!(files > 0);
        assert_eq!(
            files_now, 0,
            "rung 2, which runs after this one, forgets every file stamp"
        );
        let changed: Vec<String> = test_sql!(
            "SELECT DISTINCT coalesce(nullif(to_table_name, ''), from_table_name) \
               FROM dolt_diff_summary WHERE from_ref = ? AND to_ref = 'HEAD' \
                AND to_table_name != '_datalib_meta' ORDER BY 1"
        )
        .query_scalar()
        .bind(&old)
        .fetch_all(db.pool())
        .await?;
        assert_eq!(changed, ["ingested_files", "read_marks", "sms_messages"]);
        let log: Vec<String> = test_sql!("SELECT message FROM dolt_log()")
            .query_scalar()
            .fetch_all(db.pool())
            .await?;
        assert!(
            log.iter()
                .any(|m| m.starts_with("migrate v1: a message's read flag moves to read_marks")),
            "{log:?}"
        );
        db.close().await;
        anyhow::Ok(())
    })
}
