//! End-to-end test for the Facebook export provider: ingest the
//! checked-in TNG export, commit, render every feed, and read back what
//! landed — the tables, the CAS'd media, the documents.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use datalib_etl::blob_cas::CasEdgeRow as _;
use datalib_etl::progress::Progress;
use datalib_etl_facebook::ingest::schema_raw::{
    MediaBlobRow, ALBUMS_TABLE, COMMENTS_TABLE, COMMENT_EDITS_TABLE, FRIENDS_TABLE,
    MESSENGER_MESSAGES_TABLE, MESSENGER_THREADS_TABLE, NEVER_BY_FBID, POSTS_TABLE,
    POST_EDITS_TABLE, PROFILE_TABLE, REACTIONS_TABLE,
};
use datalib_etl_facebook::ingest::{self, db_path_for, FetchOptions, RawDb};
use datalib_etl_facebook_render::ids;
use datalib_etl_facebook_render::processor::{render_source, Source};
use datalib_etl_render::grid_index::RenderedDocument;
use datalib_etl_render::inputs::RawRange;
use datalib_sql::{test_sql, test_sql_id, Sql};

fn fixture() -> PathBuf {
    let rel = std::env::var("FACEBOOK_TNG_FIXTURE").expect("FACEBOOK_TNG_FIXTURE is set by BUILD");
    let p = PathBuf::from(rel);
    if p.is_dir() {
        return p;
    }
    // Under `cargo test` the cwd is the crate root.
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/facebook_tng")
}

async fn rows(db: &RawDb, table: &str) -> Vec<serde_json::Value> {
    db.load_payloads(table).await.unwrap_or_default()
}

#[test]
fn ingests_the_export_and_renders_every_feed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let export = tmp.path().join("export");
    copy_tree(&fixture(), &export);
    let raw_dir = tmp.path().join("raw");
    fs::create_dir_all(&raw_dir)?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    rt.block_on(async {
        // ── ingest ───────────────────────────────────────────────
        // The test owns the store: one connection for the ingest and the
        // assertions both, because the file takes one writer at a time.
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
        datalib_etl::store_handle::RawStoreHandle::commit_all(&db, "test: facebook fetch").await?;

        // 31 JSON files, seven of them Messenger conversations, two of
        // them edits, three of them groups;
        // `no-data.txt` and the HTML are not files to us.
        assert_eq!(summary.files, 31, "json files ingested");
        assert_eq!(summary.parse_errors, 0);
        // Seven PNGs (four posted, two Messenger photos and a sticker), each
        // stored once however many records point at it; the video the
        // export left out is counted, not fatal.
        assert_eq!(summary.media_stored, 7, "distinct media files stored");
        assert_eq!(summary.media_missing, 1, "the missing video");

        assert_eq!(rows(&db, POSTS_TABLE).await.len(), 4, "timeline posts");
        assert_eq!(rows(&db, ALBUMS_TABLE).await.len(), 1);
        assert_eq!(rows(&db, COMMENTS_TABLE).await.len(), 3);
        // Both reaction files land in the one table.
        assert_eq!(rows(&db, REACTIONS_TABLE).await.len(), 4);
        assert_eq!(rows(&db, FRIENDS_TABLE).await.len(), 3);
        assert_eq!(rows(&db, PROFILE_TABLE).await.len(), 1);
        // Two versions of one post share an fbid; both are kept.
        assert_eq!(rows(&db, POST_EDITS_TABLE).await.len(), 5);
        assert_eq!(rows(&db, COMMENT_EDITS_TABLE).await.len(), 2);
        // A file nothing renders is ingested all the same, under its
        // path's slug with the chunk-index rule leaving `7_days` alone.
        assert_eq!(
            rows(&db, "logged_information_search_your_search_history")
                .await
                .len(),
            1
        );
        assert_eq!(
            rows(&db, "ads_information_story_views_in_past_7_days")
                .await
                .len(),
            1
        );

        // The mojibake is undone at ingest, so the raw store holds the
        // text the person wrote.
        let posts = rows(&db, POSTS_TABLE).await;
        let texts: Vec<&str> = posts
            .iter()
            .filter_map(|p| p.pointer("/data/0/post").and_then(|v| v.as_str()))
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("Tea, Earl Grey, hot. ☕")),
            "mojibake undone in the raw payload: {texts:?}"
        );

        // A second run is a no-op on the rows: same ids, nothing pruned,
        // every media file already known.
        let again = ingest::fetch(FetchOptions {
            db: db.clone(),
            input_path: export.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await?;
        assert_eq!(again.rows, summary.rows);
        assert_eq!(again.media_stored, 0);
        assert_eq!(again.media_known, summary.media_stored + summary.media_known);
        assert_eq!(rows(&db, POSTS_TABLE).await.len(), 4);

        // ── render ───────────────────────────────────────────────
        // `render_source` opens the store itself, so hand the file over
        // first: one doltlite file takes one connection at a time.
        db.close().await;
        let source = Source {
            raw_dir: &raw_dir,
            name: "facebook",
            range: RawRange::cold(),
            // One chat's media a batch, so each loads apart.
            blob_bytes: 1,
        };
        let mut docs: Vec<RenderedDocument> = Vec::new();
        {
            let mut on_doc = |d: RenderedDocument| {
                docs.push(d);
                Ok(())
            };
            render_source(&source, &Progress::noop(), &mut on_doc).context("render")?;
        }

        // 5 posts (4 timeline + 1 on another page) + 1 album + the
        // comments + the reactions + 3 friends + 7 Messenger conversations
        // + the edit of a post deleted since + 3 group posts + a page for
        // each of 12 files.
        assert_eq!(docs.len(), 5 + 1 + 1 + 1 + 3 + 7 + 1 + 3 + 12, "documents rendered");
        let all_rows: Vec<_> = docs.iter().flat_map(|d| d.rows.iter()).collect();
        assert!(all_rows.iter().all(|r| r.provider == "facebook"));

        // The check-in post: text, the place with its page link, and the
        // ☕ that the export had mangled.
        let check_in = docs
            .iter()
            .find(|d| d.rows.iter().any(|r| r.preview.contains("Tea, Earl Grey, hot.")))
            .expect("check-in post rendered");
        let md = check_in.body();
        assert!(md.contains("Tea, Earl Grey, hot. ☕"), "{md}");
        assert!(
            md.contains("📍 [Ten Forward](https://www.facebook.com/pages/Ten-Forward/300000000000001) — Deck 10, USS Enterprise"),
            "one place line, with the page URL: {md}"
        );
        assert!(check_in.rows.iter().any(|r| r.kind == "Facebook Post"));
        assert!(check_in.rows.iter().any(|r| r.kind == "Facebook Post Message"));

        // The photo post: its two images were CAS'd at ingest, and the
        // markdown embeds them at their addresses in the blob store.
        let photo_post = docs
            .iter()
            .find(|d| d.rows.iter().any(|r| r.preview.contains("Two views of the bridge")))
            .expect("photo post rendered");
        let md = photo_post.body();
        assert_eq!(
            md.matches("](/data/").count(),
            2,
            "two images linked in the blob store: {md}"
        );
        assert!(md.contains("The bridge at dawn."), "photo caption: {md}");
        assert!(md.contains("— with Data"), "tag: {md}");

        // The album: description then two photos, one captioned.
        let album = docs
            .iter()
            .find(|d| d.rows.iter().any(|r| r.kind == "Facebook Album"))
            .expect("album rendered");
        let md = album.body();
        assert!(md.contains("Off-duty evenings on Deck 10."), "{md}");
        assert!(md.contains("Guinan behind the bar."), "{md}");
        assert_eq!(
            album.rows.iter().filter(|r| r.kind == "Facebook Photo").count(),
            2
        );

        // Comments: one document, under the feed's own uuid, the title
        // folded in, the mojibake'd 🍸 restored.
        let comments: Vec<_> = docs
            .iter()
            .filter(|d| d.rows.iter().any(|r| r.kind == "Facebook Comment"))
            .collect();
        let [comments_doc] = comments.as_slice() else {
            let uuids: Vec<_> = comments.iter().map(|d| &d.document_uuid).collect();
            panic!("two months of comments are one document: {uuids:?}")
        };
        assert!(
            comments_doc.rows.iter().all(|r| r.document_uuid.as_deref() == Some(comments_doc.document_uuid.as_str())),
            "the document is the feed's own"
        );
        let md = comments_doc.body();
        assert!(md.contains("Guinan's synthehol never disappoints. 🍸"), "{md}");
        assert!(md.contains("*Jean-Luc Picard commented on his own album.*"), "{md}");

        // Reactions: two events from four rows, each with its linkout. A
        // Messenger conversation has reactions too; this is the feed.
        let reactions: Vec<_> = docs
            .iter()
            .filter(|d| d.rows.iter().any(|r| r.kind == "Facebook Reaction"))
            .filter(|d| d.rows.iter().all(|r| r.kind != "Facebook Conversation"))
            .collect();
        assert_eq!(reactions.len(), 1, "two months of reactions, one document");
        let reaction_rows: Vec<_> = reactions
            .iter()
            .flat_map(|d| d.rows.iter())
            .filter(|r| r.kind == "Facebook Reaction")
            .collect();
        assert_eq!(reaction_rows.len(), 2, "one row per reaction, not per file");
        assert!(reaction_rows.iter().any(|r| r.source_url.as_deref()
            == Some("https://www.facebook.com/will.riker/posts/pfbid0RIKER")));

        // Friends: three contacts.
        let friends: Vec<_> = docs
            .iter()
            .filter(|d| d.rows.iter().any(|r| r.kind == "Contact"))
            .collect();
        assert_eq!(friends.len(), 3);
        // A friend is their chip, by name; the handle's spelling is not
        // in their Contents.
        for r in friends.iter().flat_map(|d| &d.rows) {
            assert!(!r.preview.contains("name/"), "{}", r.preview);
        }

        // Messenger: a conversation is a chat, its people chips by name.
        let conversation = |name: &str| {
            let d = docs
                .iter()
                .find(|d| {
                    d.rows.iter().any(|r| {
                        r.kind == "Facebook Conversation"
                            && r.name.as_deref() == Some(name)
                    })
                })
                .unwrap_or_else(|| panic!("conversation {name} rendered"));
            (d, d.markdown())
        };
        let (riker, md) = conversation("William Riker");
        assert!(
            md.contains("(datalib:handle/facebook/name/William%20Riker"),
            "Riker is a chip: {md}"
        );
        assert!(md.contains("Tea, Earl Grey, hot? ☕"), "{md}");
        assert!(md.contains("🔗 [The Picard Maneuver"), "the share: {md}");
        assert!(md.contains("Unsent"), "the unsent message: {md}");
        assert_eq!(md.matches("](/data/").count(), 3, "the photos and the sticker: {md}");
        assert!(md.find("Engage.") < md.find("Now."), "the older first: {md}");
        assert!(riker.rows.iter().any(|r| r.kind == "Facebook Reaction"));
        assert!(
            riker.rows.iter().all(|r| r.document_uuid.as_deref() == Some(riker.document_uuid.as_str())),
            "the document is the conversation's own"
        );

        // What render could not use is a problem row on the document,
        // at the message's own section, and says what it was by its
        // shape alone, never by what it said.
        let call = riker
            .problems
            .iter()
            .find(|p| p.field.as_deref() == Some("call_duration"))
            .unwrap_or_else(|| panic!("the unread field is a problem: {:?}", riker.problems));
        assert_eq!(call.scope_key, riker.document_uuid);
        assert_eq!(call.sample, "int");
        assert_eq!(call.path.as_deref(), Some("/message/call_duration"));
        let section = call.item_uuid.as_deref().expect("a message's own section");
        let call_row = riker
            .rows
            .iter()
            .find(|r| r.uuid == section)
            .expect("the section is a row of the document");
        assert!(call_row.preview.contains("started a video chat"));
        assert!(md.contains(&format!("data-section-uuid=\"{section}\"")));

        let (_, md) = conversation("Facebook user · 1000000002");
        assert!(
            md.contains("(datalib:handle/facebook/deleted/1000000002"),
            "the one deleted account is its conversation's: {md}"
        );
        let (_, md) = conversation("Facebook user · 1000000003");
        assert!(
            md.contains("(datalib:handle/facebook/deleted/1000000003"),
            "an empty name is a deleted account too: {md}"
        );
        let (ten_forward, md) = conversation("Ten Forward");
        assert_eq!(
            md.matches("Facebook user (one of 3 deleted accounts here)").count(),
            4,
            "three messages and a reaction from accounts that cannot be told apart: {md}"
        );
        assert!(!md.contains("facebook/deleted/"), "{md}");
        assert!(
            md.contains("(datalib:handle/facebook/name/Wesley%20Crusher"),
            "one who left is still named: {md}"
        );
        let parent = |d: &RenderedDocument| {
            d.nodes()
                .into_iter()
                .find(|n| n.uuid == d.document_uuid)
                .and_then(|n| n.parent_uuid.clone())
        };
        assert_eq!(parent(ten_forward), Some(ids::inbox("facebook", "inbox").uuid));
        let (requests, _) = conversation("Lwaxana Troi");
        assert_eq!(
            parent(requests),
            Some(ids::inbox("facebook", "message_requests").uuid)
        );

        // Every field render leaves unread is a problem, by its shape
        // alone, so a run over a real export says what it left out.
        let mut found: Vec<String> = docs
            .iter()
            .flat_map(|d| &d.problems)
            .map(|p| {
                format!(
                    "{} {} {} = {}",
                    p.severity.as_str(),
                    p.field.as_deref().unwrap_or("-"),
                    p.path.as_deref().unwrap_or("-"),
                    p.sample
                )
            })
            .collect();
        found.sort();
        assert_eq!(
            found,
            [
                "warning backup_uri /message/photos/0/backup_uri = string(44 chars)",
                "warning backup_uri /message/photos/1/backup_uri = string(44 chars)",
                "warning call_duration /message/call_duration = int",
                "warning group - = the post names a group the export's list of groups lacks, \
                 so it is in no group here",
            ]
        );
        // A post on another page edited after it was posted says so.
        assert!(
            docs.iter()
                .any(|d| d.markdown().contains("*Edited <time datetime=\"2369-")),
            "the edited post carries its note"
        );

        // Edits: an earlier version folds in above the text it became;
        // the version that is the text now is not shown twice.
        let page = check_in.body();
        // Past the front matter and the heading, which repeat the title.
        let md = page.split_once("</h1>").map_or(page.as_str(), |(_, body)| body);
        let original = "Evening in Ten Forward with the senior staff\n";
        assert!(md.contains("Another version"), "{md}");
        assert!(md.contains(original), "the first version: {md}");
        assert!(md.find(original) < md.find("senior staff."), "above it: {md}");
        assert_eq!(md.matches("senior staff.").count(), 1, "{md}");
        assert!(check_in
            .rows
            .iter()
            .any(|r| r.kind == "Facebook Post Version"));
        let gone = docs
            .iter()
            .find(|d| d.markdown().contains("Away team to Risa"))
            .expect("the edit of a deleted post is a post of its own");
        let md = gone.body();
        assert!(md.contains("a post the export no longer has"), "{md}");
        // A life event's words are its description: its two edit records,
        // the words it has now with and without the mention's markup, are
        // its versions and show nothing it does not.
        let life_event = docs
            .iter()
            .find(|d| d.rows.iter().any(|r| r.preview.contains("a new ship, a new crew")))
            .expect("life event rendered");
        let md = life_event.body();
        assert!(md.contains("William Riker"), "{md}");
        assert!(!md.contains("Another version"), "{md}");
        assert!(!md.contains("@["), "{md}");
        let md = comments_doc.body();
        assert!(
            md.find("Enjoy the chair, Number One.") < md.find("Enjoy the chair, Will."),
            "a comment's first version above it: {md}"
        );
        assert_eq!(md.matches("Enjoy the chair, Will.").count(), 1, "{md}");

        // Groups: a group post is a post, its group the project; a group
        // left since is not named, and says so. A group comment is a
        // comment.
        let group_of = |needle: &str| {
            docs.iter()
                .find(|d| {
                    d.rows
                        .iter()
                        .any(|r| r.kind == "Facebook Post" && r.preview.contains(needle))
                })
                .and_then(parent)
        };
        assert_eq!(
            group_of("reunion at Boothby"),
            Some(ids::group("facebook", "Starfleet Academy Alumni").uuid)
        );
        assert_eq!(
            group_of("Saurian brandy"),
            Some(ids::group("facebook", "Ten Forward Regulars").uuid)
        );
        let comments_md = comments_doc.body();
        assert!(comments_md.contains("Proud of you, Ensign."), "{comments_md}");

        // Every document declares the rows it read, so a change to any of
        // them renders it again; every one includes the profile row.
        for d in &docs {
            assert!(d.render_unit_key.is_some(), "{} has a render unit", d.document_uuid);
        }
        Ok::<(), anyhow::Error>(())
    })?;
    Ok(())
}

// ── what a run could not read ──────────────────────────────────────

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).unwrap();
        }
    }
}

const ALBUM_1: &str = "your_facebook_activity/posts/album/1.json";

/// A private copy of the fixture export with a second album chunk, so
/// the album table is fed by two files, and a store.
struct Export {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    db: RawDb,
}

impl Export {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("export");
        copy_tree(&fixture(), &root);
        fs::write(
            root.join(ALBUM_1),
            r#"{"name": "Holodeck Three", "photos": [], "description": "Dixon Hill."}"#,
        )
        .unwrap();
        let db = RawDb::open(&db_path_for(&tmp.path().join("raw")))
            .await
            .unwrap();
        Self {
            _tmp: tmp,
            root,
            db,
        }
    }

    async fn sync(&self) -> ingest::FetchSummary {
        ingest::fetch(FetchOptions {
            db: self.db.clone(),
            input_path: self.root.clone(),
            progress: Progress::noop(),
            control: Default::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await
        .unwrap()
    }

    async fn problems(&self) -> Vec<(String, String, String, String)> {
        test_sql!("SELECT scope_key, severity, reason, sample FROM problems ORDER BY scope_key")
            .query_as()
            .fetch_all(self.db.pool())
            .await
            .unwrap()
    }
}

/// A chunk that would not read leaves the table it shares with its
/// siblings unpruned — its rows are not in this run's set, and that says
/// nothing about whether they went — and is a `listing:` row until it
/// reads again.
/// A `uri` is the export's own text. One that reaches a file through a
/// link in the export must not put that file in the store, nor may the
/// link make the run read as if everything it hid had gone.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_uri_through_a_link_in_the_export_stores_nothing() {
    const LEAK: &str = "your_facebook_activity/posts/leak/secret.png";
    let e = Export::new().await;
    let outside = e._tmp.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.png"), b"not from the export").unwrap();
    std::os::unix::fs::symlink(&outside, e.root.join("your_facebook_activity/posts/leak")).unwrap();
    assert!(e.root.join(LEAK).is_file(), "the link must really reach it");
    fs::write(
        e.root.join(ALBUM_1),
        format!(r#"{{"name": "Holodeck Three", "photos": [{{"uri": "{LEAK}"}}]}}"#),
    )
    .unwrap();

    e.sync().await;

    let edges: Vec<Option<String>> = test_sql!("SELECT blake3 FROM media_blobs WHERE name = ?")
        .query_scalar()
        .bind(LEAK)
        .fetch_all(e.db.pool())
        .await
        .unwrap();
    assert_eq!(edges, [None], "the edge says the file is not in the export");
    let problems = e.problems().await;
    assert!(
        problems
            .iter()
            .any(|p| p.0 == "listing:files" && p.3.contains("symbolic link")),
        "{problems:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chunk_that_will_not_read_keeps_its_rows_and_is_a_problem_until_it_reads() {
    let e = Export::new().await;
    e.sync().await;
    assert_eq!(rows(&e.db, ALBUMS_TABLE).await.len(), 2);

    let good = fs::read(e.root.join(ALBUM_1)).unwrap();
    fs::write(e.root.join(ALBUM_1), "{\"name\": ").unwrap();
    let s = e.sync().await;
    assert_eq!(s.parse_errors, 1);
    assert_eq!(rows(&e.db, ALBUMS_TABLE).await.len(), 2, "nothing pruned");
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(
        keys.contains(&format!("listing:file {ALBUM_1}")),
        "{keys:?}"
    );

    fs::write(e.root.join(ALBUM_1), good).unwrap();
    e.sync().await;
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(keys.iter().all(|k| !k.starts_with("listing:")), "{keys:?}");
    e.db.clone().close().await;
}

/// A walk that could not read part of the export deletes nothing: a
/// directory it failed to list looks exactly like one whose files went.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_walk_error_deletes_nothing() {
    let e = Export::new().await;
    e.sync().await;

    fs::remove_file(e.root.join(ALBUM_1)).unwrap();
    std::os::unix::fs::symlink(e.root.join("nowhere"), e.root.join("lost_album")).unwrap();
    e.sync().await;
    assert_eq!(rows(&e.db, ALBUMS_TABLE).await.len(), 2, "nothing pruned");
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(keys.contains(&"listing:files".to_string()), "{keys:?}");
    e.db.clone().close().await;
}

/// An export unpacked one folder too deep read as an export with other
/// tables, and the sync said it had succeeded.
#[tokio::test(flavor = "multi_thread")]
async fn a_folder_in_no_known_layout_is_a_problem_and_deletes_nothing() {
    const KEY: &str = "listing:the export's layout";
    let e = Export::new().await;
    e.sync().await;
    let posts = rows(&e.db, POSTS_TABLE).await.len();
    assert!(e.problems().await.iter().all(|p| p.0 != KEY));

    let good = e.root.with_file_name("good");
    fs::rename(&e.root, &good).unwrap();
    copy_tree(&good, &e.root.join("facebook-picard"));
    e.sync().await;
    let problems = e.problems().await;
    let layout = problems.iter().find(|p| p.0 == KEY).expect("a problem");
    assert_eq!(layout.1, "error");
    assert!(layout.3.starts_with("found facebook-picard"), "{layout:?}");
    assert_eq!(rows(&e.db, POSTS_TABLE).await.len(), posts);

    fs::remove_dir_all(&e.root).unwrap();
    fs::rename(&good, &e.root).unwrap();
    e.sync().await;
    assert!(e.problems().await.iter().all(|p| p.0 != KEY), "it clears");
    e.db.clone().close().await;
}

/// A media file the export left out is a warning on its edge — the
/// export is what it is, nothing failed — and says what the read said.
#[tokio::test(flavor = "multi_thread")]
async fn a_media_file_the_export_left_out_is_a_warning() {
    let e = Export::new().await;
    e.sync().await;
    let media: Vec<_> = e
        .problems()
        .await
        .into_iter()
        .filter(|r| r.0.starts_with("media_blobs:"))
        .collect();
    assert_eq!(media.len(), 1, "{media:?}");
    let (key, severity, reason, sample) = &media[0];
    assert!(
        key.ends_with("#your_facebook_activity/posts/media/videos/600000000000001.mp4"),
        "{key}"
    );
    assert_eq!(
        (severity.as_str(), reason.as_str()),
        ("warning", "not_found")
    );
    assert!(sample == "media file not in the export", "{sample}");
    e.db.clone().close().await;
}

/// The same, on the fixture's own two-file table: both reactions files
/// land in one table, and one failing to parse must not prune the rows
/// it contributed.
#[tokio::test(flavor = "multi_thread")]
async fn a_reactions_file_that_will_not_parse_keeps_its_rows() {
    let e = Export::new().await;
    e.sync().await;
    assert_eq!(rows(&e.db, REACTIONS_TABLE).await.len(), 4);

    let broken = "your_facebook_activity/comments_and_reactions/likes_and_reactions_1.json";
    fs::write(e.root.join(broken), "{ not json").unwrap();
    let s = e.sync().await;
    assert_eq!(s.parse_errors, 1);
    assert_eq!(
        rows(&e.db, REACTIONS_TABLE).await.len(),
        4,
        "nothing pruned"
    );
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(keys.contains(&format!("listing:file {broken}")), "{keys:?}");
    e.db.clone().close().await;
}

/// An export unpacked only in part, missing one chunk of a table it has
/// the rest of, must not prune that chunk's rows: the table prunes only
/// when every chunk it was last read from is there and read. A table
/// missing every chunk is left out of the export, and deletes nothing
/// either.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_missing_one_of_its_chunks_deletes_nothing() {
    let e = Export::new().await;
    e.sync().await;
    assert_eq!(rows(&e.db, ALBUMS_TABLE).await.len(), 2);

    fs::remove_file(e.root.join(ALBUM_1)).unwrap();
    e.sync().await;
    assert_eq!(
        rows(&e.db, ALBUMS_TABLE).await.len(),
        2,
        "the missing chunk's album stays"
    );
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(
        keys.contains(&format!("listing:file {ALBUM_1}")),
        "{keys:?}"
    );

    // Whole again, a chunk is the whole of its rows: what it dropped goes.
    fs::write(
        e.root.join(ALBUM_1),
        r#"{"name": "Holodeck Four", "photos": [], "description": "Sherlock."}"#,
    )
    .unwrap();
    e.sync().await;
    assert_eq!(rows(&e.db, ALBUMS_TABLE).await.len(), 2);
    let keys: Vec<String> = e.problems().await.into_iter().map(|r| r.0).collect();
    assert!(keys.iter().all(|k| !k.starts_with("listing:")), "{keys:?}");
    e.db.clone().close().await;
}

// ── the next export of the same account ────────────────────────────

impl Export {
    /// Put `facebook_tng_v2`, the same account's next export, in place of
    /// the albums and the album's media folder. No record of it has an
    /// `fbid`, as in a newer real export.
    fn export_again(&self) {
        let posts = self.root.join("your_facebook_activity/posts");
        fs::remove_dir_all(posts.join("album")).unwrap();
        fs::remove_dir_all(posts.join("media/TenForwardNights_100000000000001")).unwrap();
        copy_tree(&fixture().with_file_name("facebook_tng_v2"), &self.root);
    }

    /// The uuid of every row of every album's document, with its kind.
    async fn album_nodes(&mut self) -> BTreeSet<(String, String)> {
        let docs = self.rendered().await;
        let albums = docs
            .iter()
            .filter(|d| d.rows.iter().any(|r| r.kind == "Facebook Album"));
        albums
            .flat_map(|d| &d.rows)
            .map(|r| (r.kind.clone(), r.uuid.clone()))
            .collect()
    }

    async fn rendered(&mut self) -> Vec<RenderedDocument> {
        datalib_etl::store_handle::RawStoreHandle::commit_all(&self.db, "test")
            .await
            .unwrap();
        // The render opens the file itself, and it takes one connection.
        self.db.clone().close().await;
        let raw_dir = self._tmp.path().join("raw");
        let source = Source {
            raw_dir: &raw_dir,
            name: "facebook",
            range: RawRange::cold(),
            blob_bytes: 1,
        };
        let mut docs = Vec::new();
        render_source(&source, &Progress::noop(), &mut |d: RenderedDocument| {
            docs.push(d);
            Ok(())
        })
        .unwrap();
        self.db = RawDb::open(&db_path_for(&raw_dir)).await.unwrap();
        docs
    }
}

/// A newer export writes no `fbid`, and may hold a post, a comment or a
/// friend's name in other words. Each record was keyed by its `fbid` or
/// by a hash of all of it, so all of them came back under other ids.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_export_in_the_newer_format_keeps_the_ids_of_what_it_still_holds() {
    let mut e = Export::new().await;
    e.sync().await;
    let nodes = |docs: &[RenderedDocument]| -> BTreeSet<(String, String)> {
        let rows = docs.iter().flat_map(|d| &d.rows);
        rows.map(|r| (r.kind.clone(), r.uuid.clone())).collect()
    };
    let first = nodes(&e.rendered().await);

    e.export_again();
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    let docs = e.rendered().await;
    let second = nodes(&docs);
    let gone: Vec<_> = first.difference(&second).collect();
    assert!(gone.is_empty(), "{gone:#?}");
    let new: Vec<&str> = second.difference(&first).map(|n| n.0.as_str()).collect();
    assert_eq!(
        new,
        [
            "Contact",
            "Facebook Comment Version",
            "Facebook Export Record",
            "Facebook Photo",
            "Facebook Post Version"
        ],
        "a friend made, a search and a photo added since, and what the post \
         and the comment said before their edits"
    );

    let bodies: Vec<String> = docs.iter().map(|d| d.body()).collect();
    for said in [
        "Data won at poker.",
        "Mind the armrests.",
        "📍 Main Bridge — Deck 1, USS Enterprise",
        "| barclay |",
    ] {
        assert_eq!(
            bodies.iter().filter(|b| b.contains(said)).count(),
            1,
            "{said}"
        );
    }
    let names = docs
        .iter()
        .flat_map(|d| &d.rows)
        .filter_map(|r| r.name.as_deref());
    assert!(names.clone().any(|n| n == "Beverly Howard"));
    assert!(names.clone().all(|n| n != "Beverly Crusher"));
    e.db.clone().close().await;
}

/// The ids of every record of the tables rung 3 rekeys, and the owners of
/// every media edge.
async fn dated_state(db: &RawDb) -> (Vec<(String, String)>, Vec<Edge>) {
    let mut records = Vec::new();
    for table in NEVER_BY_FBID {
        let ids: Vec<String> = Sql::dynamic(
            test_sql_id!(),
            format!("SELECT id FROM {table} ORDER BY id"),
        )
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
        records.extend(ids.into_iter().map(|id| (table.to_string(), id)));
    }
    let edges = test_sql!("SELECT id, owner_id, blake3 FROM media_blobs ORDER BY id")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
    (records, edges)
}

/// Rung 3 gives what an older build stored under an `fbid` or a hash of
/// the record the key a sync gives it now, with its media.
#[tokio::test(flavor = "multi_thread")]
async fn a_post_stored_by_its_hash_is_rekeyed_on_open() {
    use datalib_etl::store_handle::RawStoreHandle as _;

    let e = Export::new().await;
    e.sync().await;
    let synced = dated_state(&e.db).await;
    let with_media = synced.1.iter().any(|(_, owner, _)| {
        let owned = (POSTS_TABLE.to_string(), owner.clone());
        synced.0.contains(&owned)
    });
    assert!(with_media, "a post's photo is among the edges");

    let mut conn = e.db.pool().acquire().await.unwrap();
    for (nth, (table, id)) in synced.0.iter().enumerate() {
        let old = format!("0b4e2f1a-0000-5000-8000-{nth:012}");
        for sql in [
            format!("UPDATE {table} SET id = ?1 WHERE id = ?2"),
            "UPDATE media_blobs SET owner_id = ?1, id = ?1 || '#' || name WHERE owner_id = ?2"
                .into(),
            "UPDATE media_blobs_bookkeeping SET id = replace(id, ?2 || '#', ?1 || '#') \
             WHERE id LIKE ?2 || '#%'"
                .into(),
        ] {
            Sql::dynamic(test_sql_id!(), sql)
                .query()
                .bind(&old)
                .bind(id)
                .execute(&mut *conn)
                .await
                .unwrap();
        }
    }
    test_sql!("UPDATE _datalib_meta SET value = '2' WHERE key = 'schema_version'")
        .query()
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    assert_ne!(dated_state(&e.db).await, synced);
    e.db.commit_all("an earlier build").await.unwrap();
    e.db.clone().close().await;

    let db = RawDb::open(&db_path_for(&e._tmp.path().join("raw")))
        .await
        .expect("the rung carries it");
    assert_eq!(dated_state(&db).await, synced);
    db.close().await;
}

// ── a page for each file no feed draws ─────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_file_no_feed_draws_is_a_page_and_its_records_are_nodes() {
    let mut e = Export::new().await;
    e.sync().await;
    let docs = e.rendered().await;
    let page = |name: &str| {
        let page = docs.iter().find(|d| {
            let itself = &d.rows[0];
            itself.kind == "Facebook Export Page" && itself.name.as_deref() == Some(name)
        });
        let page = page.unwrap_or_else(|| panic!("no page {name}"));
        let records: Vec<(&str, Option<&str>)> = page.rows[1..]
            .iter()
            .map(|r| (r.kind.as_str(), r.name.as_deref()))
            .collect();
        (page.body(), records)
    };

    let (body, records) = page("Notifications");
    let record = "Facebook Export Record";
    assert_eq!(
        records,
        [
            (record, Some("Guinan commented on your album.")),
            (
                record,
                Some("You have a new friend suggestion: Reginald Barclay.")
            ),
        ],
        "newest first"
    );
    assert!(
        body.contains("Notifications Facebook sent to this account."),
        "{body}"
    );
    assert!(
        body.contains("`logged_information/notifications/notifications.json`"),
        "{body}"
    );
    assert!(body.contains("| Unread | yes |"), "{body}");
    assert!(body.contains("(https://www.facebook.com/guinan)"), "{body}");

    let (body, records) = page("Your activity off Meta technologies");
    assert_eq!(records, [(record, Some("risa.example"))]);
    assert!(body.contains("| PURCHASE |"), "{body}");

    let (body, _) = page("People you may know");
    assert!(
        body.contains("<summary>Friend suggestions (13)</summary>"),
        "{body}"
    );
    assert!(body.contains("Miles O'Brien"), "{body}");

    let (body, _) = page("Privacy settings");
    assert!(
        body.contains("| Who can see your hometown? | Your friends |"),
        "{body}"
    );
    assert!(
        body.contains("Fields it leaves empty are not listed."),
        "{body}"
    );

    let (_, records) = page("Places you have been tagged in");
    assert_eq!(
        records,
        [
            (record, Some("Farpoint Station")),
            (record, Some("Ten Forward"))
        ]
    );

    let (body, records) = page("Your uncategorized photos");
    assert_eq!(records, [("Facebook Photo", None)]);
    assert!(
        body.contains("![The bridge, an hour later.](/data/"),
        "{body}"
    );

    let (body, records) = page("Your videos");
    assert_eq!(records, [("Facebook Video", None)]);
    assert!(
        body.contains("600000000000001.mp4 (not in the export)"),
        "{body}"
    );

    let (body, _) = page("Profile information");
    assert!(body.contains("picard@enterprise.starfleet"), "{body}");
    e.db.clone().close().await;
}

/// `device_login_cookies.json` holds a browser's whole cookie, which signs
/// in to the account: no page is made of it, and a field like it in another
/// file is named and not shown.
#[tokio::test(flavor = "multi_thread")]
async fn a_browsers_cookie_reaches_no_page() {
    const TABLE: &str = "security_and_login_information_device_login_cookies";
    let mut e = Export::new().await;
    e.sync().await;
    assert_eq!(rows(&e.db, TABLE).await.len(), 1, "stored as it came");
    let docs = e.rendered().await;
    for d in &docs {
        let said = d.markdown();
        assert!(!said.contains("tng-browser-cookie"), "{said}");
        assert!(!said.contains("tngc****"), "{said}");
        assert_ne!(d.rows[0].name.as_deref(), Some("Device login cookies"));
    }
    let activity = docs
        .iter()
        .find(|d| d.rows[0].name.as_deref() == Some("Account activity"));
    let body = activity
        .expect("the other files of the folder have pages")
        .body();
    assert!(
        body.contains("| Datr cookie | kept in the raw store, not shown here |"),
        "{body}"
    );
    e.db.clone().close().await;
}

/// An album was keyed by a hash of its whole record, so one more photo,
/// a caption, an edited description or a new name deleted the album and
/// every photo in it and added them again under other ids. The next
/// export has all four, and an album with no photos whose description
/// and modified time moved.
#[tokio::test(flavor = "multi_thread")]
async fn a_later_export_keeps_the_ids_of_albums_and_their_photos() {
    let mut e = Export::new().await;
    e.sync().await;
    let first = e.album_nodes().await;
    assert_eq!(first.len(), 6, "two albums, their descriptions, two photos");

    e.export_again();
    let s = e.sync().await;
    assert_eq!(s.removed, 0, "{s:?}");
    let second = e.album_nodes().await;
    let gone: Vec<_> = first.difference(&second).collect();
    assert!(gone.is_empty(), "{gone:#?}");
    let new: Vec<&str> = second.difference(&first).map(|n| n.0.as_str()).collect();
    assert_eq!(new, ["Facebook Photo"], "the photo added since");
    e.db.clone().close().await;
}

type Edge = (String, String, Option<String>);

/// The album rows' ids, every media edge, its sidecar's ids, and every
/// problem with its own id.
async fn album_state(db: &RawDb) -> (Vec<String>, Vec<Edge>, Vec<String>, Vec<(String, String)>) {
    let albums = Sql::dynamic(
        test_sql_id!(),
        format!("SELECT id FROM {ALBUMS_TABLE} ORDER BY id"),
    )
    .query_scalar()
    .fetch_all(db.pool())
    .await
    .unwrap();
    let edges = test_sql!("SELECT id, owner_id, blake3 FROM media_blobs ORDER BY id")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
    let stamps = test_sql!("SELECT id FROM media_blobs_bookkeeping ORDER BY id")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    let problems = test_sql!("SELECT scope_key, problem_uuid FROM problems ORDER BY scope_key")
        .query_as()
        .fetch_all(db.pool())
        .await
        .unwrap();
    (albums, edges, stamps, problems)
}

/// Rung 2 of the ladder gives an album stored under a hash of its record
/// the key a sync of the same export gives it, and brings its photos'
/// edges and the problem of the one the export left out.
#[tokio::test(flavor = "multi_thread")]
async fn an_album_stored_by_its_hash_is_rekeyed_on_open() {
    use datalib_etl::doltlite_raw as dr;
    use datalib_etl::store_handle::RawStoreHandle as _;

    const OLD_ID: &str = "0b4e2f1a-0000-5000-8000-000000000002";
    const NEW_ID: &str = "100000000000001";
    const LEFT_OUT: &str = "TenForwardNights_100000000000001/200000000000002.png";
    let e = Export::new().await;
    let media = e.root.join("your_facebook_activity/posts/media");
    fs::remove_file(media.join(LEFT_OUT)).unwrap();
    e.sync().await;
    let synced = album_state(&e.db).await;
    assert!(synced.0.contains(&NEW_ID.to_string()), "{:?}", synced.0);
    assert!(
        synced.3.iter().any(|(key, _)| {
            key.starts_with(&format!("media_blobs:{NEW_ID}#")) && key.ends_with(LEFT_OUT)
        }),
        "{:?}",
        synced.3
    );

    // The store as an older build left it: the album under its hash.
    let mut conn = e.db.pool().acquire().await.unwrap();
    for sql in [
        format!("UPDATE {ALBUMS_TABLE} SET id = ?1 WHERE id = ?2"),
        "UPDATE media_blobs SET owner_id = ?1, id = ?1 || '#' || name WHERE owner_id = ?2".into(),
        "UPDATE media_blobs_bookkeeping SET id = replace(id, ?2 || '#', ?1 || '#') \
         WHERE id LIKE ?2 || '#%'"
            .into(),
    ] {
        Sql::dynamic(test_sql_id!(), sql)
            .query()
            .bind(OLD_ID)
            .bind(NEW_ID)
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    dr::rekey_problems_of(&mut conn, "media_blobs", |edge| {
        let uri = edge.strip_prefix(NEW_ID)?;
        Some(datalib_etl::download_problems::ProblemKey::record(
            "media_blobs",
            &format!("{OLD_ID}{uri}"),
        ))
    })
    .await
    .unwrap();
    test_sql!("UPDATE _datalib_meta SET value = '1' WHERE key = 'schema_version'")
        .query()
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    let older = album_state(&e.db).await;
    assert!(older.0.contains(&OLD_ID.to_string()), "{:?}", older.0);
    e.db.commit_all("an earlier build").await.unwrap();
    e.db.clone().close().await;

    let db = RawDb::open(&db_path_for(&e._tmp.path().join("raw")))
        .await
        .expect("the rung carries it");
    assert_eq!(album_state(&db).await, synced);
    db.close().await;
}

// ── media edges follow their records ───────────────────────────────

const POSTS_FILE: &str =
    "your_facebook_activity/posts/your_posts__check_ins__photos_and_videos_1.json";
const A_POSTED_PHOTO: &str = "your_facebook_activity/posts/media/your_posts/200000000000003.png";

impl Export {
    async fn edge_owners(&self) -> Vec<String> {
        test_sql!("SELECT owner_id FROM media_blobs ORDER BY owner_id")
            .query_scalar()
            .fetch_all(self.db.pool())
            .await
            .unwrap()
    }

    /// The id of every record, whichever table it landed in.
    async fn record_ids(&self) -> std::collections::HashSet<String> {
        let tables: Vec<String> = test_sql!("SELECT name FROM sqlite_master WHERE type = 'table'")
            .query_scalar()
            .fetch_all(self.db.pool())
            .await
            .unwrap();
        let mut ids = std::collections::HashSet::new();
        for table in tables.iter().filter(|t| {
            !t.starts_with("media_blobs") && !t.ends_with("_bookkeeping") && *t != "ingested_files"
        }) {
            // Audited: a table name the store itself lists, quoted.
            let found: Result<Vec<String>, _> =
                Sql::dynamic(test_sql_id!(), format!("SELECT id FROM \"{table}\""))
                    .query_scalar()
                    .fetch_all(self.db.pool())
                    .await;
            ids.extend(found.unwrap_or_default());
        }
        ids
    }
}

/// A post a newer export no longer holds is deleted, and the edge to its
/// photo goes with it: no edge is left owned by a record that is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_post_takes_its_media_edges_and_no_edge_is_left_owned_by_a_gone_record() {
    let e = Export::new().await;
    e.sync().await;
    let before = e.edge_owners().await.len();

    // Post 1 carries two photos no other record names.
    let path = e.root.join(POSTS_FILE);
    let mut posts: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let dropped = posts.as_array_mut().unwrap().remove(1);
    assert!(dropped.to_string().contains(A_POSTED_PHOTO));
    fs::write(&path, serde_json::to_vec(&posts).unwrap()).unwrap();
    e.sync().await;

    assert_eq!(rows(&e.db, POSTS_TABLE).await.len(), 3);
    let owners = e.edge_owners().await;
    let records = e.record_ids().await;
    for owner in &owners {
        assert!(
            records.contains(owner),
            "edge owned by a gone record: {owner}"
        );
    }
    assert_eq!(owners.len(), before - 2);
    e.db.clone().close().await;
}

/// A table not pruned (a chunk missing) deletes no record, so its records
/// keep their media edges too.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_table_keeps_its_records_media_edges() {
    let e = Export::new().await;
    fs::write(
        e.root.join(ALBUM_1),
        format!(
            r#"{{"name": "Holodeck Three", "photos": [{{"uri": "{A_POSTED_PHOTO}"}}], "description": "Dixon Hill."}}"#
        ),
    )
    .unwrap();
    e.sync().await;
    let before = e.edge_owners().await;

    fs::remove_file(e.root.join(ALBUM_1)).unwrap();
    e.sync().await;
    assert_eq!(e.edge_owners().await, before);
    e.db.clone().close().await;
}

/// Every run reads the whole export, so reading an unchanged one again
/// must leave the store as it was but for the run's own `sync_runs` row:
/// a re-stamped sidecar is a bigger store on every sync. The video the
/// fixture leaves out stays out: a problem recorded again unchanged
/// changes nothing either.
#[tokio::test(flavor = "multi_thread")]
async fn reading_an_unchanged_export_again_commits_only_its_run() {
    let ex = Export::new().await;
    let mut commits = Vec::new();
    for _ in 0..2 {
        ex.sync().await;
        commits.push(
            datalib_etl::doltlite_raw::commit_run(ex.db.pool(), "test")
                .await
                .unwrap(),
        );
    }
    let changed = datalib_etl::doltlite_raw::tables_changed(
        ex.db.pool(),
        commits[0].as_deref().expect("the first read commits"),
        commits[1]
            .as_deref()
            .expect("the second commits its run's row"),
    )
    .await
    .unwrap();
    assert_eq!(
        changed,
        ["sync_runs"],
        "reading an unchanged export again changes nothing in the store but its run's row"
    );
}

/// A file named again after a mid-run flush takes the key that flush
/// stored its bytes under, without a second read. The fixture's media is
/// a few hundred bytes, so the flush threshold was never crossed and this
/// path never ran; a 33 MiB photo on the comment that names it first
/// crosses it before the post that names it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_named_again_after_a_flush_takes_the_key_its_bytes_went_in_under() {
    const SHARED: &str = "your_facebook_activity/posts/media/your_posts/200000000000004.png";
    let e = Export::new().await;
    let big: Vec<u8> = (0..33 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    fs::write(e.root.join(SHARED), &big).unwrap();

    let s = e.sync().await;
    assert_eq!(
        s.media_stored, 7,
        "read once, not again after the flush: {s:?}"
    );
    let edges: Vec<(String, Option<String>)> =
        test_sql!("SELECT owner_id, blake3 FROM media_blobs WHERE name = ? ORDER BY owner_id")
            .query_as()
            .bind(SHARED)
            .fetch_all(e.db.pool())
            .await
            .unwrap();
    assert!(edges.len() >= 2, "{edges:?}");
    let key = datalib_etl::blob_cas::blake3_hex(&big);
    for (owner, blake3) in &edges {
        assert_eq!(blake3.as_deref(), Some(key.as_str()), "{owner}");
    }
}

// ── Messenger ──────────────────────────────────────────────────────

const RIKER_PHOTO: &str =
    "your_facebook_activity/messages/inbox/williamriker_1000000001/photos/300000000000001.png";

async fn message(db: &RawDb, id: &str) -> serde_json::Value {
    let payload: String = test_sql!("SELECT json(payload) FROM messenger_messages WHERE id = ?")
        .query_scalar()
        .bind(id)
        .fetch_one(db.pool())
        .await
        .unwrap_or_else(|e| panic!("no message {id}: {e}"));
    serde_json::from_str(&payload).unwrap()
}

/// Every conversation, from every folder Facebook files one under, lands
/// in the two Messenger tables — not a table per conversation — keyed by
/// the conversation's id and each message's time.
#[tokio::test(flavor = "multi_thread")]
async fn messenger_conversations_land_as_threads_and_messages() {
    let e = Export::new().await;
    e.sync().await;

    let threads = rows(&e.db, MESSENGER_THREADS_TABLE).await;
    let mut folders: Vec<(String, String)> = threads
        .iter()
        .map(|t| {
            (
                t["thread_id"].as_str().unwrap().to_string(),
                t["folder"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    folders.sort();
    assert_eq!(
        folders,
        [
            ("1000000001", "inbox"),
            ("1000000002", "inbox"),
            ("1000000003", "inbox"),
            ("1000000004", "inbox"),
            ("1000000005", "filtered_threads"),
            ("1000000006", "message_requests"),
            ("1000000007", "e2ee_cutover"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert!(
        threads
            .iter()
            .all(|t| t["thread"].get("messages").is_none()),
        "a thread row holds the conversation, not its messages"
    );
    assert_eq!(rows(&e.db, MESSENGER_MESSAGES_TABLE).await.len(), 25);

    let tables: Vec<String> = test_sql!(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE '%messages_inbox%'"
    )
    .query_scalar()
    .fetch_all(e.db.pool())
    .await
    .unwrap();
    assert!(tables.is_empty(), "no table per conversation: {tables:?}");

    // Two in one millisecond: the older is 0, as the file lists it last.
    let engage = message(&e.db, "1000000001:12600000360000:0").await;
    assert_eq!(engage["message"]["content"], "Engage.");
    assert_eq!(
        message(&e.db, "1000000001:12600000360000:1").await["message"]["content"],
        "Now."
    );
    // Mojibake undone, in the text and in a reaction.
    let tea = message(&e.db, "1000000001:12600000300000:0").await;
    assert_eq!(tea["message"]["content"], "Tea, Earl Grey, hot? ☕");
    assert_eq!(tea["message"]["reactions"][0]["reaction"], "❤");
    // An unsent message is kept, flag and all.
    assert_eq!(
        message(&e.db, "1000000001:12600000420000:0").await["message"]["is_unsent"],
        true
    );
    // A deleted account with no name at all, in a directory that is its id.
    assert_eq!(
        message(&e.db, "1000000003:12600002000000:0").await["message"]["sender_name"],
        ""
    );

    // The photo's edge is owned by the message that sent it.
    let owners: Vec<String> = test_sql!("SELECT owner_id FROM media_blobs WHERE name = ?")
        .query_scalar()
        .bind(RIKER_PHOTO)
        .fetch_all(e.db.pool())
        .await
        .unwrap();
    assert_eq!(owners, ["1000000001:12600000120000:0"]);
    e.db.clone().close().await;
}

/// A store written before the Messenger tables held each conversation
/// file as one row of a table named for its path. Rung 1 of the ladder
/// splits it into the two tables, moves the photo's edge (and the bytes
/// it names) to the message that sent it, and drops the old table; the
/// next sync then finds nothing new to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_from_before_the_messenger_tables_is_migrated_on_open() {
    use datalib_etl::doltlite_raw as dr;

    const OLD_TABLE: &str = "your_facebook_activity_messages_inbox_williamriker_1000000001_message";
    const OLD_ID: &str = "0b4e2f1a-0000-5000-8000-000000000001";
    const KEPT_BLAKE3: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("export");
    copy_tree(&fixture(), &root);
    let path = db_path_for(&tmp.path().join("raw"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file: serde_json::Value =
        serde_json::from_slice(
            &fs::read(root.join(
                "your_facebook_activity/messages/inbox/williamriker_1000000001/message_1.json",
            ))
            .unwrap(),
        )
        .unwrap();
    {
        let pool = dr::open(&path, &[]).await.unwrap();
        for ddl in [
            dr::wire_payload_table_ddl(OLD_TABLE, &[]),
            MediaBlobRow::ddl(),
            dr::bookkeeping_ddl_for("media_blobs"),
            datalib_etl_files::file_checkpoint::INGESTED_FILES_DDL.to_string(),
        ] {
            Sql::dynamic(test_sql_id!(), ddl)
                .query()
                .execute(&pool)
                .await
                .unwrap();
        }
        let old_edge = format!("{OLD_ID}#{RIKER_PHOTO}");
        Sql::dynamic(
            test_sql_id!(),
            format!("INSERT INTO {OLD_TABLE} (id, payload) VALUES (?, jsonb(?))"),
        )
        .query()
        .bind(OLD_ID)
        .bind(file.to_string())
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("INSERT INTO media_blobs (id, owner_id, name, blake3) VALUES (?, ?, ?, ?)")
            .query()
            .bind(&old_edge)
            .bind(OLD_ID)
            .bind(RIKER_PHOTO)
            .bind(KEPT_BLAKE3)
            .execute(&pool)
            .await
            .unwrap();
        test_sql!(
            "INSERT INTO media_blobs_bookkeeping (id, fetched_at_utc, attempt_count) \
             VALUES (?, '2369-01-01T00:00:00Z', 1)"
        )
        .query()
        .bind(&old_edge)
        .execute(&pool)
        .await
        .unwrap();
        test_sql!("INSERT INTO ingested_files (scope, rel_path, blake3, size_bytes, last_finished_at_utc) \
             VALUES (?, 'x', 'y', 1, '2369-01-01T00:00:00Z')").query()
        .bind(format!("facebook/{OLD_TABLE}"))
        .execute(&pool)
        .await
        .unwrap();
        dr::commit_run(&pool, "an earlier build").await.unwrap();
        pool.close().await;
    }

    let db = RawDb::open(&path).await.expect("the rung carries it");
    let names: Vec<String> =
        test_sql!("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
            .query_scalar()
            .bind(OLD_TABLE)
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert!(names.is_empty(), "the old table is gone");
    assert_eq!(rows(&db, MESSENGER_THREADS_TABLE).await.len(), 1);
    assert_eq!(rows(&db, MESSENGER_MESSAGES_TABLE).await.len(), 10);
    let sender = "1000000001:12600000120000:0";
    let edges: Vec<(String, String, Option<String>)> =
        test_sql!("SELECT id, owner_id, blake3 FROM media_blobs")
            .query_as()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        edges,
        [(
            format!("{sender}#{RIKER_PHOTO}"),
            sender.to_string(),
            Some(KEPT_BLAKE3.to_string())
        )]
    );
    let stamped: Vec<String> =
        test_sql!("SELECT id FROM media_blobs_bookkeeping WHERE fetched_at_utc IS NOT NULL")
            .query_scalar()
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(stamped, [format!("{sender}#{RIKER_PHOTO}")]);
    let scopes: Vec<String> = test_sql!("SELECT scope FROM ingested_files")
        .query_scalar()
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert!(scopes.is_empty(), "{scopes:?}");

    // The next sync keys the same rows the rung wrote, and takes the
    // photo's bytes from the edge it moved rather than reading it again.
    let summary = ingest::fetch(FetchOptions {
        db: db.clone(),
        input_path: root.clone(),
        progress: Progress::noop(),
        control: Default::default(),
        now: datalib_time::IsoOffsetTimestamp::now_local(),
    })
    .await
    .unwrap();
    assert_eq!(rows(&db, MESSENGER_MESSAGES_TABLE).await.len(), 25);
    let photo_edges: Vec<Option<String>> =
        test_sql!("SELECT blake3 FROM media_blobs WHERE name = ?")
            .query_scalar()
            .bind(RIKER_PHOTO)
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(photo_edges, [Some(KEPT_BLAKE3.to_string())]);
    assert_eq!(
        summary.media_stored, 6,
        "every PNG but the one already held"
    );
    db.close().await;
}
