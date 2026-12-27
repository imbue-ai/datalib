//! End-to-end over the fixture corpus: scan → store.

use datalib_etl_test_support::copy_tree;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::Result;
use sqlx::Row;

use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_media::ingest::{self, RawDb};
use datalib_etl_media_config::WhenDeletedUpstream;
use datalib_sql::{test_sql, Sql};

const NOW: &str = "2364-04-13T08:45:00-07:00";
const STANZA: &str = "tng_media";

fn fixture_dir() -> PathBuf {
    let rel =
        std::env::var("MEDIA_FIXTURE_DIR").expect("MEDIA_FIXTURE_DIR must be set by the build");
    // Under `bazel test` the runfiles root is CWD; under `cargo test`
    // the env var is repo-relative from the workspace root.
    let p = PathBuf::from(&rel);
    if p.is_dir() {
        return p;
    }
    let up = PathBuf::from("../../../../..").join(&rel);
    assert!(
        up.is_dir(),
        "fixture dir not found: {rel} (cwd {:?})",
        std::env::current_dir()
    );
    up
}

struct Harness {
    _tmp: tempfile::TempDir,
    raw_dir: PathBuf,
    root: PathBuf,
    /// One handle, shared by every scan and every assertion. A second
    /// connection to the same store makes the first one's `dolt_commit`
    /// fail with "another connection committed to this branch", and a
    /// dropped pool is still open for a moment — see
    /// `datalib/backend/etl/README.md`.
    db: RawDb,
}

impl Harness {
    /// The fixture corpus, scanned where it lies.
    async fn new() -> Result<Self> {
        Self::at(tempfile::tempdir()?, fixture_dir()).await
    }

    /// A writable copy of the fixture corpus, for the tests that edit
    /// it between scans.
    async fn on_a_copy() -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("corpus");
        copy_tree(&fixture_dir(), &root);
        Self::at(tmp, root).await
    }

    async fn at(tmp: tempfile::TempDir, root: PathBuf) -> Result<Self> {
        let raw_dir = tmp.path().join("raw");
        std::fs::create_dir_all(&raw_dir)?;
        let db = RawDb::open(&ingest::db_path_for(&raw_dir)).await?;
        Ok(Self {
            root,
            raw_dir,
            db,
            _tmp: tmp,
        })
    }

    /// Have the host cache vouch for `path` as it is now, so the next
    /// scan does not open it (`FingerprintCache::restamp_for_test`).
    async fn restamp(&self, path: &Path) -> Result<()> {
        let cache = FingerprintCache::open(&self.raw_dir.join("fingerprints.sqlite")).await?;
        cache.restamp_for_test(path).await?;
        cache.pool().close().await;
        Ok(())
    }

    async fn scan(&self) -> Result<ingest::FetchSummary> {
        self.scan_with(|o| o).await
    }

    async fn scan_with<F>(&self, tweak: F) -> Result<ingest::FetchSummary>
    where
        F: FnOnce(ingest::FetchOptions) -> ingest::FetchOptions,
    {
        let db = self.db.clone();
        // A temp cache per harness: tests must never touch this host's
        // real one.
        let cache = FingerprintCache::open(&self.raw_dir.join("fingerprints.sqlite")).await?;
        ingest::fetch(tweak(ingest::FetchOptions {
            db,
            source_id: STANZA.to_string(),
            root: self.root.clone(),
            cache,
            ignore: vec![],
            max_bytes: None,
            payload_max_bytes: None,
            playlists: true,
            skip_dataless: true,
            when_deleted: WhenDeletedUpstream::DeleteLocalCopy,
            now: NOW.to_string(),
            progress: datalib_etl::progress::Progress::noop(),
        }))
        .await
    }
}

async fn files(db: &RawDb) -> Result<HashMap<String, String>> {
    let rows = test_sql!("SELECT id, blake3 FROM media_files")
        .query()
        .fetch_all(db.pool())
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<String, _>("id"), r.get::<String, _>("blake3")))
        .collect())
}

async fn items(
    db: &RawDb,
) -> Result<HashMap<String, (Option<String>, Option<String>, String, String)>> {
    let rows = test_sql!(
        "SELECT blake3, payload_blake3, payload_scheme, media_class, container FROM media_items"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| {
            (
                r.get::<String, _>("blake3"),
                (
                    r.get::<Option<String>, _>("payload_blake3"),
                    r.get::<Option<String>, _>("payload_scheme"),
                    r.get::<String, _>("media_class"),
                    r.get::<String, _>("container"),
                ),
            )
        })
        .collect())
}

async fn payload_of(db: &RawDb, path: &str) -> Result<(Option<String>, Option<String>)> {
    let row = test_sql!(
        "SELECT i.payload_blake3 AS p, i.payload_scheme AS s
           FROM media_files f JOIN media_items i ON i.blake3 = f.blake3
          WHERE f.id = ?"
    )
    .query()
    .bind(path)
    .fetch_one(db.pool())
    .await?;
    Ok((row.get("p"), row.get("s")))
}

async fn assert_metadata_only_variant(db: &RawDb, a: &str, b: &str, scheme: &str) -> Result<()> {
    let f = files(db).await?;
    let (ha, hb) = (
        f.get(a).unwrap_or_else(|| panic!("{a} not indexed")),
        f.get(b).unwrap_or_else(|| panic!("{b} not indexed")),
    );
    assert_ne!(ha, hb, "{a} and {b} should be different files");

    let (pa, sa) = payload_of(db, a).await?;
    let (pb, sb) = payload_of(db, b).await?;
    assert!(pa.is_some(), "{a} has no payload hash to compare");
    assert_eq!(pa, pb, "{a} and {b} should share a payload hash");
    assert_eq!(sa.as_deref(), Some(scheme), "{a} scheme");
    assert_eq!(sb.as_deref(), Some(scheme), "{b} scheme");
    Ok(())
}

/// Scanning an unchanged tree again, five minutes later, changes
/// nothing in the store but its own `sync_runs` row, its sidecars
/// included. Under one `now` a re-stamped sidecar would hide — the same
/// stamp is written twice — so the second scan gets a later one. Any
/// other table changed here means a stamp moved, and the store grows on
/// every sync.
#[tokio::test]
async fn a_second_scan_of_an_unchanged_tree_commits_only_its_run() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let first = datalib_etl::doltlite_raw::commit_run(h.db.pool(), "test: first scan").await?;
    h.scan_with(|o| ingest::FetchOptions {
        now: "2364-04-13T08:50:00-07:00".to_string(),
        ..o
    })
    .await?;
    let second = datalib_etl::doltlite_raw::commit_run(h.db.pool(), "test: second scan").await?;
    let changed = datalib_etl::doltlite_raw::tables_changed(
        h.db.pool(),
        &first.expect("the first scan commits"),
        &second.expect("the second scan commits its run's row"),
    )
    .await?;
    assert_eq!(
        changed,
        ["sync_runs"],
        "scanning an unchanged tree again changes nothing in the store but its run's row"
    );
    Ok(())
}

#[tokio::test]
async fn scan_records_every_class_and_ignores_non_media() -> Result<()> {
    let h = Harness::new().await?;
    let s = h.scan().await?;
    let db = &h.db;

    assert_eq!(s.errors, 0, "no errors expected on the fixture corpus");
    assert!(s.audio > 0 && s.images > 0 && s.videos > 0, "{s:?}");

    let f = files(db).await?;
    assert!(f.contains_key("music/ode_to_spot.mp3"));
    assert!(f.contains_key("photos/bridge.jpg"));
    assert!(f.contains_key("video/holodeck_clip.mp4"));
    // Non-media never reaches any table.
    assert!(!f.contains_key("readme.txt"), "readme.txt must be ignored");
    // Playlists are not items.
    assert!(!f.contains_key("playlists/bridge_ambience.m3u"));

    let items = items(db).await?;
    let classes: HashSet<&str> = items.values().map(|v| v.2.as_str()).collect();
    assert_eq!(
        classes,
        HashSet::from(["audio", "image", "video"]),
        "all three classes should be present"
    );
    Ok(())
}

#[tokio::test]
async fn one_item_two_paths_when_a_file_is_copied() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    let f = files(db).await?;

    let original = &f["music/ode_to_spot.mp3"];
    let copy = &f["archive/ode_to_spot_copy.mp3"];
    assert_eq!(original, copy, "byte-identical copies are one item");

    let n: i64 = test_sql!("SELECT COUNT(*) AS n FROM media_files WHERE blake3 = ?")
        .query()
        .bind(original)
        .fetch_one(db.pool())
        .await?
        .get("n");
    assert_eq!(n, 2, "both locations should be recorded");
    Ok(())
}

// ── The payload hash: one claim, one test per container ─────────────

#[tokio::test]
async fn retagging_an_mp3_leaves_the_payload_hash_alone() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "music/ode_to_spot.mp3",
        "music/ode_to_spot_retagged.mp3",
        "mp3.frames.v1",
    )
    .await?;

    // The untagged file has no ID3 block and no Xing frame at all, and
    // still lands on the same payload hash — which is what proves the
    // VBR header frame is excluded rather than merely tolerated.
    let (bare, _) = payload_of(db, "music/untagged_hum.mp3").await?;
    let (tagged, _) = payload_of(db, "music/ode_to_spot.mp3").await?;
    assert_eq!(bare, tagged);
    Ok(())
}

#[tokio::test]
async fn flac_cover_art_and_tags_are_excluded() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "music/warp_core_hum.flac",
        "music/warp_core_hum_with_art.flac",
        "flac.frames.v1",
    )
    .await
}

#[tokio::test]
async fn wav_info_chunks_are_excluded() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "music/tea_earl_grey.wav",
        "music/tea_earl_grey_untagged.wav",
        "wav.data.v1",
    )
    .await
}

#[tokio::test]
async fn rewriting_a_jpegs_exif_leaves_the_payload_hash_alone() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "photos/bridge.jpg",
        "photos/bridge_recaptioned.jpg",
        "jpeg.scan.v1",
    )
    .await?;

    // A JPEG with no EXIF block at all, same scan: also the same hash.
    let (none, _) = payload_of(db, "photos/no_exif.jpg").await?;
    let (with, _) = payload_of(db, "photos/bridge.jpg").await?;
    assert_eq!(none, with);
    Ok(())
}

#[tokio::test]
async fn png_text_chunks_are_excluded() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "photos/holodeck.png",
        "photos/holodeck_untagged.png",
        "png.idat.v1",
    )
    .await
}

/// The Lightroom case, and the reason the DNG recipe skips
/// reduced-resolution IFDs.
#[tokio::test]
async fn re_rendering_a_dng_preview_leaves_the_sensor_data_identity_intact() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    assert_metadata_only_variant(
        db,
        "photos/sensor.dng",
        "photos/sensor_edited.dng",
        "tiff.strips.v1",
    )
    .await
}

#[tokio::test]
async fn a_video_gets_per_track_sample_hashes() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    let (p, s) = payload_of(db, "video/holodeck_clip.mp4").await?;
    assert!(p.is_some(), "the clip should have a payload hash");
    assert_eq!(s.as_deref(), Some("bmff.samples.v1"));
    Ok(())
}

/// The rule that keeps `GROUP BY payload_blake3` honest.
#[tokio::test]
async fn an_unparsable_container_gets_null_rather_than_the_file_hash() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;
    let f = files(db).await?;

    for path in ["video/mystery.avi", "music/corrupt.mp3"] {
        let (p, s) = payload_of(db, path).await?;
        assert_eq!(p, None, "{path} should have no payload hash");
        assert_eq!(s, None, "{path} should have no payload scheme");
        // …and specifically must NOT have fallen back to the file hash.
        let file_hash = &f[path];
        let n: i64 = test_sql!("SELECT COUNT(*) AS n FROM media_items WHERE payload_blake3 = ?")
            .query()
            .bind(file_hash)
            .fetch_one(db.pool())
            .await?
            .get("n");
        assert_eq!(n, 0, "{path} must not use its file hash as a payload hash");
    }
    Ok(())
}

#[tokio::test]
async fn the_payload_ceiling_leaves_null_and_is_counted() -> Result<()> {
    let h = Harness::new().await?;
    // Below every fixture's size, so nothing gets a payload hash.
    let s = h
        .scan_with(|o| ingest::FetchOptions {
            payload_max_bytes: Some(16),
            ..o
        })
        .await?;
    assert_eq!(s.payload_hashed, 0);
    assert!(s.payload_skipped > 0, "the skips must be visible: {s:?}");

    let db = &h.db;
    let n: i64 =
        test_sql!("SELECT COUNT(*) AS n FROM media_items WHERE payload_blake3 IS NOT NULL")
            .query()
            .fetch_one(db.pool())
            .await?
            .get("n");
    assert_eq!(n, 0);
    Ok(())
}

// ── Metadata ────────────────────────────────────────────────────────

#[tokio::test]
async fn audio_tags_are_hoisted_into_columns() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let row = test_sql!(
        "SELECT a.* FROM media_files f JOIN media_audio a ON a.blake3 = f.blake3
          WHERE f.id = 'music/ode_to_spot.mp3'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        row.get::<Option<String>, _>("title").as_deref(),
        Some("Ode to Spot")
    );
    assert_eq!(
        row.get::<Option<String>, _>("artist").as_deref(),
        Some("Data")
    );
    assert_eq!(
        row.get::<Option<String>, _>("album").as_deref(),
        Some("Bridge Recitals")
    );
    assert_eq!(
        row.get::<Option<String>, _>("album_artist").as_deref(),
        Some("USS Enterprise Ensemble")
    );
    assert_eq!(row.get::<Option<i64>, _>("track_no"), Some(3));
    assert_eq!(row.get::<Option<i64>, _>("track_total"), Some(9));
    assert_eq!(row.get::<Option<i64>, _>("disc_no"), Some(1));
    assert_eq!(row.get::<Option<i64>, _>("sample_rate_hz"), Some(44100));

    // Vorbis comments through the same columns.
    let flac = test_sql!(
        "SELECT a.artist AS artist, a.album AS album FROM media_files f
           JOIN media_audio a ON a.blake3 = f.blake3
          WHERE f.id = 'music/warp_core_hum.flac'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        flac.get::<Option<String>, _>("artist").as_deref(),
        Some("Geordi La Forge")
    );
    assert_eq!(
        flac.get::<Option<String>, _>("album").as_deref(),
        Some("Engineering Ambience")
    );
    Ok(())
}

#[tokio::test]
async fn exif_is_hoisted_including_the_capture_offset_and_gps() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let row = test_sql!(
        "SELECT v.* FROM media_files f JOIN media_visual v ON v.blake3 = f.blake3
          WHERE f.id = 'photos/bridge.jpg'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        row.get::<Option<String>, _>("camera_make").as_deref(),
        Some("Starfleet Optical")
    );
    assert_eq!(
        row.get::<Option<String>, _>("camera_model").as_deref(),
        Some("Tricorder Mk VII")
    );
    assert_eq!(row.get::<Option<i64>, _>("iso"), Some(400));
    // EXIF's `2364:04:13 08:45:00` plus `OffsetTimeOriginal`, rendered
    // as ISO-8601 with the offset preserved.
    assert_eq!(
        row.get::<Option<String>, _>("captured_at").as_deref(),
        Some("2364-04-13T08:45:00-07:00")
    );

    let lat: Option<f64> = row.get("gps_lat");
    let lon: Option<f64> = row.get("gps_lon");
    assert!((lat.unwrap() - 37.7749).abs() < 1e-3, "lat {lat:?}");
    // The western hemisphere: dropping `GPSLongitudeRef` would put this
    // at +122 instead.
    assert!((lon.unwrap() + 122.4194).abs() < 1e-3, "lon {lon:?}");
    Ok(())
}

#[tokio::test]
async fn dimensions_come_from_the_container_when_there_is_no_exif() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let dims = |path: &'static str| {
        let pool = db.pool().clone();
        async move {
            let row = test_sql!(
                "SELECT v.width AS w, v.height AS h FROM media_files f
                   JOIN media_visual v ON v.blake3 = f.blake3 WHERE f.id = ?"
            )
            .query()
            .bind(path)
            .fetch_one(&pool)
            .await
            .unwrap();
            (
                row.get::<Option<i64>, _>("w"),
                row.get::<Option<i64>, _>("h"),
            )
        }
    };

    // PNG: from IHDR.
    assert_eq!(dims("photos/holodeck.png").await, (Some(4), Some(3)));
    // JPEG with no EXIF: from the SOF marker.
    assert_eq!(dims("photos/no_exif.jpg").await, (Some(480), Some(320)));
    // MP4: from tkhd's 16.16 fixed-point fields.
    assert_eq!(
        dims("video/holodeck_clip.mp4").await,
        (Some(320), Some(240))
    );

    // DNG: the *photograph's* size, not the embedded preview's. The
    // fixture's preview is 64x48 and its sensor image 320x240 with a
    // DefaultCropSize of 316x236 — so a reader that stopped at the
    // primary IFD, as EXIF alone does, would report 64x48 here.
    assert_eq!(dims("photos/sensor.dng").await, (Some(316), Some(236)));
    assert_eq!(
        dims("photos/sensor_edited.dng").await,
        (Some(316), Some(236))
    );
    Ok(())
}

#[tokio::test]
async fn a_video_reports_duration_codecs_and_its_own_capture_metadata() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let row = test_sql!(
        "SELECT i.duration_ms AS d, v.video_codec AS vc, v.audio_codec AS ac,
                v.captured_at AS at, v.gps_lat AS lat, v.gps_lon AS lon
           FROM media_files f
           JOIN media_items i ON i.blake3 = f.blake3
           JOIN media_visual v ON v.blake3 = f.blake3
          WHERE f.id = 'video/holodeck_clip.mp4'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    // 900 units at timescale 600.
    assert_eq!(row.get::<Option<i64>, _>("d"), Some(1500));
    assert_eq!(row.get::<Option<String>, _>("vc").as_deref(), Some("avc1"));
    assert_eq!(row.get::<Option<String>, _>("ac").as_deref(), Some("mp4a"));
    // The `©day` tag wins over `mvhd`, because it carries a real
    // offset where mvhd claims a UTC the camera may not have used.
    assert_eq!(
        row.get::<Option<String>, _>("at").as_deref(),
        Some("2364-04-13T08:45:00-0700")
    );
    // …and `©xyz` is where an iPhone puts a video's coordinates.
    let lat: Option<f64> = row.get("lat");
    let lon: Option<f64> = row.get("lon");
    assert!((lat.unwrap() - 37.7749).abs() < 1e-6, "lat {lat:?}");
    assert!((lon.unwrap() + 122.4194).abs() < 1e-6, "lon {lon:?}");
    Ok(())
}

/// A file can carry both kinds of metadata, and an item has only one
/// class — so choosing the reader by class dropped whichever half did
/// not match. A music video lost its title; an `.m4a` lost its
/// recording date.
#[tokio::test]
async fn a_bmff_file_keeps_both_its_tags_and_its_capture_metadata() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let both = |path: &'static str| {
        let pool = db.pool().clone();
        async move {
            test_sql!(
                "SELECT a.title AS tag_title, a.artist AS artist,
                        v.captured_at AS captured_at, v.video_codec AS vc
                   FROM media_files f
                   LEFT JOIN media_audio a ON a.blake3 = f.blake3
                   LEFT JOIN media_visual v ON v.blake3 = f.blake3
                  WHERE f.id = ?"
            )
            .query()
            .bind(path)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    // A music video: `ilst` tags *and* a capture date and codec.
    let clip = both("video/holodeck_clip.mp4").await;
    assert_eq!(
        clip.get::<Option<String>, _>("tag_title").as_deref(),
        Some("Holodeck Program 9")
    );
    assert_eq!(
        clip.get::<Option<String>, _>("artist").as_deref(),
        Some("Reginald Barclay")
    );
    assert_eq!(
        clip.get::<Option<String>, _>("captured_at").as_deref(),
        Some("2364-04-13T08:45:00-0700")
    );
    assert_eq!(clip.get::<Option<String>, _>("vc").as_deref(), Some("avc1"));

    // The mirror image: an audio file with a recording date.
    let m4a = both("music/bridge_recital.m4a").await;
    assert_eq!(
        m4a.get::<Option<String>, _>("tag_title").as_deref(),
        Some("Bridge Recital")
    );
    assert_eq!(
        m4a.get::<Option<String>, _>("captured_at").as_deref(),
        Some("2364-04-13T09:15:00-0700")
    );
    // …but no video codec: an audio item's stream codec belongs on
    // `media_items`, not on a capture row.
    assert_eq!(m4a.get::<Option<String>, _>("vc"), None);

    Ok(())
}

/// The other half of reading both: a file that carries only one kind
/// must not gain an all-NULL row in the other table.
#[tokio::test]
async fn single_purpose_files_get_exactly_one_class_row() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    for (path, want_audio, want_visual) in [
        ("music/ode_to_spot.mp3", true, false),
        ("music/tea_earl_grey.wav", true, false),
        ("music/warp_core_hum.flac", true, false),
        ("photos/bridge.jpg", false, true),
        ("photos/holodeck.png", false, true),
        ("photos/sensor.dng", false, true),
    ] {
        let row = test_sql!(
            "SELECT (a.blake3 IS NOT NULL) AS has_audio,
                    (v.blake3 IS NOT NULL) AS has_visual
               FROM media_files f
               LEFT JOIN media_audio a ON a.blake3 = f.blake3
               LEFT JOIN media_visual v ON v.blake3 = f.blake3
              WHERE f.id = ?"
        )
        .query()
        .bind(path)
        .fetch_one(db.pool())
        .await?;
        assert_eq!(
            row.get::<i64, _>("has_audio") == 1,
            want_audio,
            "{path} audio"
        );
        assert_eq!(
            row.get::<i64, _>("has_visual") == 1,
            want_visual,
            "{path} visual"
        );
    }
    Ok(())
}

// ── Playlists ───────────────────────────────────────────────────────

#[tokio::test]
async fn a_playlist_keeps_its_order_and_its_unresolvable_entries() -> Result<()> {
    let h = Harness::new().await?;
    let s = h.scan().await?;
    let db = &h.db;

    let pl = test_sql!(
        "SELECT title, entry_count, format FROM media_playlists
          WHERE id = 'playlists/bridge_ambience.m3u'"
    )
    .query()
    .fetch_one(db.pool())
    .await?;
    assert_eq!(
        pl.get::<Option<String>, _>("title").as_deref(),
        Some("Bridge Ambience")
    );
    assert_eq!(pl.get::<i64, _>("entry_count"), 6);
    assert_eq!(pl.get::<String, _>("format"), "m3u");

    // "How much of this playlist do I still have?" is a join, not a
    // stored count — so it is always current, where a column would go
    // stale the moment a track is added without a rescan.
    let have: i64 = test_sql!(
        "SELECT COUNT(*) AS n FROM media_playlist_entries e
           JOIN media_files f ON f.id = e.resolved_path
          WHERE e.playlist_id = 'playlists/bridge_ambience.m3u'"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("n");
    assert_eq!(have, 3);

    let rows = test_sql!(
        "SELECT e.position       AS position,
                e.target_raw     AS target_raw,
                e.target_kind    AS target_kind,
                e.resolved_path  AS resolved_path,
                e.ext_title      AS ext_title,
                f.blake3         AS found
           FROM media_playlist_entries e
           LEFT JOIN media_files f ON f.id = e.resolved_path
          WHERE e.playlist_id = 'playlists/bridge_ambience.m3u'
          ORDER BY e.position"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    assert_eq!(rows.len(), 6);

    // Order is preserved exactly as written.
    assert_eq!(
        rows[0].get::<String, _>("target_raw"),
        "../music/ode_to_spot.mp3"
    );
    assert_eq!(
        rows[0].get::<Option<String>, _>("resolved_path").as_deref(),
        Some("music/ode_to_spot.mp3")
    );
    assert!(rows[0].get::<Option<String>, _>("found").is_some());
    assert_eq!(
        rows[0].get::<Option<String>, _>("ext_title").as_deref(),
        Some("Data - Ode to Spot")
    );

    // The valuable row: a track that resolves to a path holding
    // nothing. Kept, with the raw text intact and a NULL item.
    let deleted = &rows[2];
    assert_eq!(
        deleted.get::<String, _>("target_raw"),
        "../music/deleted_long_ago.mp3"
    );
    assert_eq!(
        deleted.get::<Option<String>, _>("resolved_path").as_deref(),
        Some("music/deleted_long_ago.mp3"),
        "the path it wanted is recorded even though nothing is there"
    );
    assert!(deleted.get::<Option<String>, _>("found").is_none());

    // A URL and an absolute path: recorded, classified, unresolved.
    assert_eq!(rows[3].get::<String, _>("target_kind"), "url");
    assert!(rows[3].get::<Option<String>, _>("resolved_path").is_none());
    assert_eq!(rows[4].get::<String, _>("target_kind"), "absolute");
    assert!(rows[4].get::<Option<String>, _>("resolved_path").is_none());

    // Windows separators in a relative target still resolve.
    assert_eq!(
        rows[5].get::<String, _>("target_raw"),
        "..\\music\\tea_earl_grey.wav"
    );
    assert!(rows[5].get::<Option<String>, _>("found").is_some());

    // Six entries across both playlists name a path inside the tree
    // (four here plus two in the Latin-1 one); five of those paths
    // actually hold a file — `deleted_long_ago.mp3` resolves and finds
    // nothing. The scan records the first number because it is a fact
    // about the playlist text; the second is the join above, and the
    // gap between them is the whole reason the two are not one column.
    assert_eq!(s.playlist_entries_in_tree, 6, "across both playlists");
    let have_any: i64 = test_sql!(
        "SELECT COUNT(*) AS n FROM media_playlist_entries e
           JOIN media_files f ON f.id = e.resolved_path"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("n");
    assert_eq!(have_any, 5);
    Ok(())
}

#[tokio::test]
async fn a_latin1_playlist_decodes_and_keeps_duplicate_entries() -> Result<()> {
    let h = Harness::new().await?;
    h.scan().await?;
    let db = &h.db;

    let rows = test_sql!(
        "SELECT position, target_raw, ext_title FROM media_playlist_entries
          WHERE playlist_id LIKE 'playlists/caf%' ORDER BY position"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    assert_eq!(rows.len(), 2, "the same track twice is two entries");
    assert_eq!(
        rows[0].get::<String, _>("target_raw"),
        rows[1].get::<String, _>("target_raw")
    );
    assert_eq!(
        rows[0].get::<Option<String>, _>("ext_title").as_deref(),
        Some("Café Ambience"),
        "Latin-1 bytes should decode rather than fail"
    );
    Ok(())
}

#[tokio::test]
async fn hls_manifests_are_skipped_and_counted() -> Result<()> {
    let h = Harness::new().await?;
    let s = h.scan().await?;
    let db = &h.db;

    assert_eq!(s.hls_skipped, 1, "the stream manifest should be recognized");
    let n: i64 = test_sql!("SELECT COUNT(*) AS n FROM media_playlists WHERE id LIKE '%.m3u8'")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("n");
    assert_eq!(n, 0, "an HLS manifest must not be recorded as a playlist");
    Ok(())
}

// ── Rescan ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_rescan_reuses_hashes_and_is_idempotent() -> Result<()> {
    let h = Harness::new().await?;
    let first = h.scan().await?;
    let db = &h.db;
    let files_before = files(db).await?;
    let items_before = items(db).await?;

    let second = h.scan().await?;
    // Nothing changed on disk, so the Unison cursor should carry every
    // file and no bytes should be re-read.
    assert_eq!(second.reused, first.entries_scanned);
    assert_eq!(second.hashed, 0, "no file should be rehashed: {second:?}");
    assert_eq!(second.items, 0, "no item should be re-identified");

    assert_eq!(files(db).await?, files_before, "path rows must be stable");
    assert_eq!(
        items(db).await?.len(),
        items_before.len(),
        "item rows must be stable"
    );
    // Playlists are rebuilt from scratch each scan, so they must not
    // accumulate duplicates.
    let n: i64 = test_sql!("SELECT COUNT(*) AS n FROM media_playlist_entries")
        .query()
        .fetch_one(db.pool())
        .await?
        .get("n");
    assert_eq!(n, first.playlist_entries as i64);
    Ok(())
}

/// A scan that dies partway must leave its rescan cursors behind.
#[tokio::test]
async fn a_failed_scan_leaves_the_rescan_cursors_intact() -> Result<()> {
    let h = Harness::new().await?;
    let first = h.scan().await?;
    let db = &h.db;
    let before = files(db).await?;
    assert!(!before.is_empty());

    let err = h
        .scan_with(|o| ingest::FetchOptions {
            // An unclosed character class: rejected when the override
            // set is built, which is inside the walk.
            ignore: vec!["[".to_string()],
            ..o
        })
        .await;
    assert!(err.is_err(), "the malformed pattern should fail the scan");

    // Truncating up front would have emptied this before the failure.
    assert_eq!(
        files(db).await?,
        before,
        "a failed scan must not discard the path table"
    );

    // …and the point of keeping them: the next scan reads no bytes.
    let after = h.scan().await?;
    assert_eq!(after.reused, first.entries_scanned);
    assert_eq!(
        after.hashed, 0,
        "cursors survived, so nothing should be rehashed: {after:?}"
    );
    Ok(())
}

/// The other half of the same trade: reconciliation still happens, it
/// just happens at the end.
#[tokio::test]
async fn deletions_are_reconciled_without_a_clock() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    let first = h.scan().await?;
    assert_eq!(first.removed, 0);

    std::fs::remove_file(h.root.join("music/untagged_hum.mp3"))?;
    std::fs::remove_file(h.root.join("playlists/bridge_ambience.m3u"))?;
    // Both scans use the same pinned `NOW`, deliberately: a sweep by
    // the bookkeeping stamp would delete nothing here, which is exactly
    // why reconciliation is a set difference instead.
    let second = h.scan().await?;
    assert_eq!(second.removed, 2, "one file and one playlist: {second:?}");

    let db = &h.db;
    let f = files(db).await?;
    assert!(!f.contains_key("music/untagged_hum.mp3"));
    let n: i64 = test_sql!(
        "SELECT COUNT(*) AS n FROM media_playlist_entries
          WHERE playlist_id = 'playlists/bridge_ambience.m3u'"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("n");
    assert_eq!(n, 0, "a vanished playlist takes its entries with it");
    Ok(())
}

/// Shortening a playlist must drop its tail. Entries are keyed
/// `<path>#<position>`, so an upsert alone would leave the rows for
/// positions that no longer exist.
#[tokio::test]
async fn a_shortened_playlist_loses_its_trailing_entries() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    std::fs::write(
        h.root.join("playlists/bridge_ambience.m3u"),
        "#EXTM3U\n#PLAYLIST:Bridge Ambience\n../music/ode_to_spot.mp3\n",
    )?;
    h.scan().await?;

    let db = &h.db;
    let rows = test_sql!(
        "SELECT position FROM media_playlist_entries
          WHERE playlist_id = 'playlists/bridge_ambience.m3u' ORDER BY position"
    )
    .query()
    .fetch_all(db.pool())
    .await?;
    assert_eq!(rows.len(), 1, "five stale entries should be gone");
    Ok(())
}

/// The last copy of an item gone, its `media_items` row and its class
/// row stayed for good. After a clean walk they go; a file moved within
/// the tree keeps its item and is not identified again.
#[tokio::test]
async fn an_item_no_path_names_goes_and_a_moved_one_stays() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    let db = &h.db;
    h.scan().await?;
    let hash = files(db).await?["music/untagged_hum.mp3"].clone();
    let audio_rows = || async {
        test_sql!("SELECT count(*) FROM media_audio WHERE blake3 = ?")
            .query_scalar::<i64>()
            .bind(&hash)
            .fetch_one(db.pool())
            .await
    };
    assert_eq!(audio_rows().await?, 1);

    std::fs::remove_file(h.root.join("music/untagged_hum.mp3"))?;
    std::fs::rename(
        h.root.join("photos/bridge.jpg"),
        h.root.join("archive/bridge.jpg"),
    )?;
    let s = h.scan().await?;

    assert!(!files(db).await?.contains_key("music/untagged_hum.mp3"));
    assert!(
        !items(db).await?.contains_key(&hash),
        "no path names the item any more"
    );
    assert_eq!(audio_rows().await?, 0);
    assert_eq!(s.items, 0, "the moved photo is not identified again");
    let moved = files(db).await?["archive/bridge.jpg"].clone();
    assert!(items(db).await?.contains_key(&moved));
    Ok(())
}

/// One scan, six kinds of edit, one rescan — and an exact accounting of
/// what moved.
#[tokio::test]
async fn a_rescan_after_edits_changes_exactly_what_it_should() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    let root = &h.root;
    let db = &h.db;

    // ── Scan 1: the baseline ─────────────────────────────────────────
    let first = h.scan().await?;
    let files_before = files(db).await?;
    let items_before = items(db).await?;
    let hum_payload_before = payload_of(db, "music/untagged_hum.mp3").await?.0;
    assert!(hum_payload_before.is_some());
    assert_eq!(
        first.hashed, first.entries_scanned,
        "first scan reads everything"
    );
    assert_eq!(first.removed, 0);

    // ── Six edits ────────────────────────────────────────────────────

    // (1) Retag: prepend an ID3v2 block, which is what every modern
    //     tagger does. It shifts every byte of audio in the file, so
    //     this is also the strongest form of the payload-hash claim.
    let hum = root.join("music/untagged_hum.mp3");
    let mut tagged = id3v2_with_title("Warp Core Hum (Live)");
    tagged.extend_from_slice(&std::fs::read(&hum)?);
    std::fs::write(&hum, &tagged)?;

    // (2) Touch without editing: mtime moves, bytes do not. The cursor
    //     misses, so the file is re-read — and must produce the same
    //     hash and no new item.
    let flac = root.join("music/warp_core_hum.flac");
    let f = std::fs::File::options().write(true).open(&flac)?;
    f.set_times(std::fs::FileTimes::new().set_modified(
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
    ))?;
    drop(f);

    // (3) Add a copy: a new path holding content we already know.
    std::fs::copy(
        root.join("photos/bridge.jpg"),
        root.join("photos/bridge_copy.jpg"),
    )?;

    // (4) Add something genuinely new.
    let mut fresh = std::fs::read(root.join("music/tea_earl_grey.wav"))?;
    *fresh.last_mut().unwrap() ^= 0xff; // the last byte is inside `data`
    std::fs::write(root.join("music/new_track.wav"), &fresh)?;

    // (5) Delete a file.
    std::fs::remove_file(root.join("music/corrupt.mp3"))?;

    // (6) Shorten a playlist.
    std::fs::write(
        root.join("playlists/café_deck_ten.m3u"),
        "#EXTM3U\n../music/tea_earl_grey.wav\n",
    )?;

    // ── Scan 2: the accounting ───────────────────────────────────────
    let second = h.scan().await?;
    assert_eq!(
        second.files_seen,
        first.files_seen - 1 + 2,
        "one deleted, two added"
    );
    // The whole point of the cursor: only the files whose stat changed
    // are read. Everything else is skipped without a read.
    //
    // Five, not four: the shortened playlist from (6) is a file whose
    // bytes changed like any other, so the scan hashes it.
    assert_eq!(
        second.hashed, 5,
        "retagged + touched + copied + new + the edited playlist: {second:?}"
    );
    assert_eq!(second.reused, second.entries_scanned - 5);
    // Two of those four hold content we had not seen: the retagged MP3
    // and the new WAV. The copy and the touched file do not.
    assert_eq!(second.items, 2, "{second:?}");
    assert_eq!(second.removed, 1, "the deleted file's path row");

    let files_after = files(db).await?;
    let items_after = items(db).await?;

    // (1) Retag: new file hash, SAME payload hash — a new row that is
    //     recognizably the same recording.
    assert_ne!(
        files_after["music/untagged_hum.mp3"], files_before["music/untagged_hum.mp3"],
        "the file changed"
    );
    assert_eq!(
        payload_of(db, "music/untagged_hum.mp3").await?.0,
        hum_payload_before,
        "…but the audio did not"
    );
    let title: Option<String> = test_sql!(
        "SELECT a.title AS t FROM media_files f JOIN media_audio a ON a.blake3 = f.blake3
          WHERE f.id = 'music/untagged_hum.mp3'"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("t");
    assert_eq!(title.as_deref(), Some("Warp Core Hum (Live)"));

    // (2) Touched: re-read, identical hash, no new item.
    assert_eq!(
        files_after["music/warp_core_hum.flac"], files_before["music/warp_core_hum.flac"],
        "re-reading unchanged bytes must not change the row"
    );

    // (3) Copy: a second path onto one item.
    assert_eq!(
        files_after["photos/bridge_copy.jpg"], files_after["photos/bridge.jpg"],
        "a copy is the same item"
    );

    // (4) New file: a new item with its own payload.
    assert!(files_after.contains_key("music/new_track.wav"));
    assert_ne!(
        payload_of(db, "music/new_track.wav").await?.0,
        payload_of(db, "music/tea_earl_grey.wav").await?.0,
        "a changed sample is a different recording"
    );

    // (5) Deleted: the path is gone, and the item no path names with it.
    assert!(!files_after.contains_key("music/corrupt.mp3"));
    assert!(!items_after.contains_key(&files_before["music/corrupt.mp3"]));

    // Two items added; two no path names any more go: the deleted file's
    // and the pre-retag version of the MP3.
    assert!(!items_after.contains_key(&files_before["music/untagged_hum.mp3"]));
    assert_eq!(items_after.len(), items_before.len() + 2 - 2);

    // (6) Playlist: rewritten, not merged. The old positions are gone.
    let n: i64 = test_sql!(
        "SELECT COUNT(*) AS n FROM media_playlist_entries
          WHERE playlist_id LIKE 'playlists/caf%'"
    )
    .query()
    .fetch_one(db.pool())
    .await?
    .get("n");
    assert_eq!(n, 1, "a shortened playlist loses its tail");

    // ── Scan 3: nothing changed since scan 2 ─────────────────────────
    let third = h.scan().await?;
    assert_eq!(third.hashed, 0, "nothing left to read: {third:?}");
    assert_eq!(third.items, 0);
    assert_eq!(third.removed, 0);
    assert_eq!(files(db).await?, files_after, "a settled tree is stable");
    Ok(())
}

async fn problem_keys(db: &RawDb) -> Result<Vec<String>> {
    Ok(
        test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(db.pool())
            .await?,
    )
}

fn set_mode(path: &std::path::Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// A walk that could not read part of the tree deletes nothing: a file
/// it did not see may be one it could not see. The run says so in a
/// `listing:` row, and the next clean walk deletes what is really gone.
#[tokio::test]
async fn a_walk_with_errors_deletes_nothing() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    std::fs::remove_file(h.root.join("music/untagged_hum.mp3"))?;
    std::fs::remove_file(h.root.join("playlists/bridge_ambience.m3u"))?;
    let dead = h.root.join("music/dead_air.mp3");
    std::os::unix::fs::symlink(h.root.join("nowhere.mp3"), &dead)?;

    let s = h.scan().await?;
    assert_eq!(s.removed, 0, "{s:?}");
    assert!(files(&h.db).await?.contains_key("music/untagged_hum.mp3"));
    assert_eq!(problem_keys(&h.db).await?, ["listing:files"]);

    std::fs::remove_file(&dead)?;
    let s = h.scan().await?;
    assert_eq!(s.removed, 2, "{s:?}");
    assert_eq!(problem_keys(&h.db).await?, Vec::<String>::new());
    Ok(())
}

/// A file evicted to the cloud since the last scan is not read, and not
/// taken for deleted either: its row stays as the last read left it.
#[tokio::test]
async fn a_dataless_file_keeps_its_row() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    let path = h.root.join("music/untagged_hum.mp3");
    let before = files(&h.db).await?["music/untagged_hum.mp3"].clone();

    // A sparse file: a size and no blocks, which is what an evicted one
    // looks like from a stat.
    let len = std::fs::metadata(&path)?.len().max(1 << 20);
    let f = std::fs::File::create(&path)?;
    f.set_len(len)?;
    drop(f);
    let s = h.scan().await?;
    if s.dataless_skipped == 0 {
        // A filesystem that allocates blocks for a sparse file.
        return Ok(());
    }
    assert_eq!(s.removed, 0, "{s:?}");
    assert_eq!(files(&h.db).await?["music/untagged_hum.mp3"], before);
    Ok(())
}

/// A media file or a playlist that would not open is a row, its stored
/// rows are kept, and the next scan that opens it clears the row.
#[tokio::test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_file_that_would_not_open_is_a_row_until_it_does() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    let media = h.root.join("music/untagged_hum.mp3");
    let playlist = h.root.join("playlists/bridge_ambience.m3u");
    // Delete the item's row, so the next scan must open the file again; the
    // walk itself does not, once the cache vouches for the new mode.
    let hash = files(&h.db).await?["music/untagged_hum.mp3"].clone();
    test_sql!("DELETE FROM media_items WHERE blake3 = ?")
        .query()
        .bind(&hash)
        .execute(h.db.pool())
        .await?;
    set_mode(&media, 0o000)?;
    set_mode(&playlist, 0o000)?;
    assert!(
        std::fs::read(&media).is_err(),
        "this user reads a mode-000 file"
    );
    h.restamp(&media).await?;
    h.restamp(&playlist).await?;
    let s = h.scan().await;
    set_mode(&media, 0o644)?;
    set_mode(&playlist, 0o644)?;
    let s = s?;
    assert_eq!((s.errors, s.removed), (2, 0), "{s:?}");
    assert_eq!(
        problem_keys(&h.db).await?,
        [
            "media_files:music/untagged_hum.mp3",
            "media_playlists:playlists/bridge_ambience.m3u",
        ]
    );
    let n: i64 = test_sql!(
        "SELECT COUNT(*) FROM media_playlists WHERE id = 'playlists/bridge_ambience.m3u'"
    )
    .query_scalar()
    .fetch_one(h.db.pool())
    .await?;
    assert_eq!(n, 1, "the playlist that would not read keeps its row");

    // A scan that cannot see the file at all does not try it, so its row
    // stands; the playlist, read again, clears.
    let aside = h.root.join("untagged_hum.mp3.aside");
    std::fs::rename(&media, &aside)?;
    std::os::unix::fs::symlink(h.root.join("nowhere.mp3"), &media)?;
    h.scan().await?;
    assert_eq!(
        problem_keys(&h.db).await?,
        ["listing:files", "media_files:music/untagged_hum.mp3"]
    );
    std::fs::remove_file(&media)?;
    std::fs::rename(&aside, &media)?;

    let s = h.scan().await?;
    assert_eq!((s.errors, s.items), (0, 1), "{s:?}");
    assert_eq!(problem_keys(&h.db).await?, Vec::<String>::new());
    Ok(())
}

fn id3v2_with_title(title: &str) -> Vec<u8> {
    fn syncsafe(n: u32) -> [u8; 4] {
        [
            ((n >> 21) & 0x7f) as u8,
            ((n >> 14) & 0x7f) as u8,
            ((n >> 7) & 0x7f) as u8,
            (n & 0x7f) as u8,
        ]
    }
    let text = {
        let mut t = vec![0x03u8]; // UTF-8
        t.extend_from_slice(title.as_bytes());
        t
    };
    let mut frame = b"TIT2".to_vec();
    frame.extend_from_slice(&syncsafe(text.len() as u32));
    frame.extend_from_slice(&[0x00, 0x00]); // flags
    frame.extend_from_slice(&text);

    let mut tag = b"ID3\x04\x00\x00".to_vec();
    tag.extend_from_slice(&syncsafe(frame.len() as u32));
    tag.extend_from_slice(&frame);
    tag
}

/// A path the scan did not read is not a path that is gone. A file now over `max_bytes`, a file evicted to the
/// cloud (a size and no blocks, which the scan must not read), and a
/// removed file seen through a walk that reported an error each used to
/// lose its row.
#[tokio::test]
async fn a_path_the_scan_passed_over_keeps_its_row() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    let before = files(&h.db).await?;

    let over = h
        .scan_with(|o| ingest::FetchOptions {
            max_bytes: Some(1),
            ..o
        })
        .await?;
    assert_eq!(over.removed, 0, "{over:?}");
    assert_eq!(
        files(&h.db).await?,
        before,
        "every file is over max_bytes, none is gone"
    );
    let warned: Vec<String> = test_sql!(
        "SELECT scope_key FROM problems WHERE reason = 'over_size_limit' AND severity = 'warning'"
    )
    .query_scalar()
    .fetch_all(h.db.pool())
    .await?;
    assert!(warned.contains(&"files:music/ode_to_spot.mp3".to_string()));

    let evicted = h.root.join("music/ode_to_spot.mp3");
    let size = std::fs::metadata(&evicted)?.len();
    std::fs::remove_file(&evicted)?;
    std::fs::File::create(&evicted)?.set_len(size)?;
    let dataless = h.scan().await?;
    assert_eq!(dataless.dataless_skipped, 1, "{dataless:?}");
    assert_eq!(dataless.removed, 0, "{dataless:?}");
    assert_eq!(
        files(&h.db).await?,
        before,
        "the evicted file is still there"
    );

    std::fs::remove_file(h.root.join("music/untagged_hum.mp3"))?;
    std::os::unix::fs::symlink(h.root.join("nowhere"), h.root.join("music/dangling.mp3"))?;
    let walked = h.scan().await?;
    assert_eq!(walked.removed, 0, "{walked:?}");
    assert!(files(&h.db).await?.contains_key("music/untagged_hum.mp3"));
    let problems: Vec<String> =
        test_sql!("SELECT scope_key FROM problems WHERE scope_key NOT LIKE 'skipped:%'")
            .query_scalar()
            .fetch_all(h.db.pool())
            .await?;
    assert_eq!(problems, vec!["listing:files".to_string()]);
    Ok(())
}

/// A file evicted to the cloud that no scan had read left only a count in
/// a summary string. Every one in the tree shares a warning with the count,
/// which goes when none is left.
#[tokio::test]
async fn cloud_placeholders_are_one_warning_with_a_count() -> Result<()> {
    const SAID: Sql = test_sql!(
        "SELECT sample FROM problems WHERE scope_key LIKE 'skipped:cloud_placeholders:%'"
    );
    let h = Harness::on_a_copy().await?;
    let mut evicted = Vec::new();
    for rel in ["music/ode_to_spot.mp3", "music/untagged_hum.mp3"] {
        let path = h.root.join(rel);
        let bytes = std::fs::read(&path)?;
        std::fs::remove_file(&path)?;
        std::fs::File::create(&path)?.set_len(bytes.len() as u64)?;
        evicted.push((path, bytes));
    }
    let s = h.scan().await?;
    assert_eq!(s.dataless_skipped, 2, "{s:?}");
    let said: Vec<String> = SAID.query_scalar().fetch_all(h.db.pool()).await?;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].starts_with("2 files "), "{}", said[0]);
    assert!(said[0].ends_with("music/ode_to_spot.mp3"), "{}", said[0]);

    for (path, bytes) in evicted {
        std::fs::write(path, bytes)?;
    }
    h.scan().await?;
    let said: Vec<String> = SAID.query_scalar().fetch_all(h.db.pool()).await?;
    assert_eq!(said, Vec::<String>::new());
    Ok(())
}

/// A playlist past the size the scan will read lost its stored row, as if
/// it were gone, and said nothing. It keeps the row and says so.
#[tokio::test]
async fn a_playlist_too_large_to_read_keeps_its_row_and_says_so() -> Result<()> {
    const KEY: &str = "media_playlists:playlists/bridge_ambience.m3u";
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    let stored = test_sql!(
        "SELECT COUNT(*) FROM media_playlists WHERE id = 'playlists/bridge_ambience.m3u'"
    );
    let row: i64 = stored.query_scalar().fetch_one(h.db.pool()).await?;
    assert_eq!(row, 1);

    let path = h.root.join("playlists/bridge_ambience.m3u");
    let small = std::fs::read(&path)?;
    std::fs::write(&path, vec![b'#'; 17 * 1024 * 1024])?;
    h.scan().await?;
    let row: i64 = stored.query_scalar().fetch_one(h.db.pool()).await?;
    assert_eq!(row, 1);
    let said: Vec<(String, String)> =
        test_sql!("SELECT severity, reason FROM problems WHERE scope_key = ?")
            .query_as()
            .bind(KEY)
            .fetch_all(h.db.pool())
            .await?;
    assert_eq!(
        said,
        [("warning".to_string(), "over_size_limit".to_string())]
    );

    std::fs::write(&path, small)?;
    h.scan().await?;
    let keys: Vec<String> = test_sql!("SELECT scope_key FROM problems")
        .query_scalar()
        .fetch_all(h.db.pool())
        .await?;
    assert!(!keys.contains(&KEY.to_string()), "{keys:?}");
    Ok(())
}

/// A file that will not open was a walk error, so one unreadable file
/// held back every deletion under the root. It is a row of its own now:
/// its stored rows stay, a file deleted beside it goes, and the row
/// clears once the file opens.
#[tokio::test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_file_that_will_not_open_is_its_own_row_and_deletes_go_on() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    h.scan().await?;
    let locked = h.root.join("music/untagged_hum.mp3");
    std::fs::remove_file(h.root.join("playlists/bridge_ambience.m3u"))?;
    set_mode(&locked, 0o000)?;
    assert!(
        std::fs::read(&locked).is_err(),
        "this user reads a mode-000 file"
    );
    let s = h.scan().await;
    set_mode(&locked, 0o644)?;
    let s = s?;
    assert_eq!(s.removed, 1, "the deleted playlist goes: {s:?}");
    assert!(files(&h.db).await?.contains_key("music/untagged_hum.mp3"));
    assert_eq!(problem_keys(&h.db).await?, ["files:music/untagged_hum.mp3"]);

    h.scan().await?;
    assert_eq!(problem_keys(&h.db).await?, Vec::<String>::new());
    Ok(())
}

/// What was recorded of a file that is gone stays, marked, when the person
/// asked for that, and goes when they ask for it no longer.
#[tokio::test]
async fn a_deleted_file_is_marked_or_gone_as_the_config_says() -> Result<()> {
    let h = Harness::on_a_copy().await?;
    let keep = |o| ingest::FetchOptions {
        when_deleted: WhenDeletedUpstream::KeepLocalCopy,
        ..o
    };
    let marked = || async {
        test_sql!("SELECT id FROM media_deleted_files ORDER BY id")
            .query_scalar::<String>()
            .fetch_all(h.db.pool())
            .await
    };
    h.scan_with(keep).await?;
    let (hum, list) = ("music/untagged_hum.mp3", "playlists/bridge_ambience.m3u");
    let hash = files(&h.db).await?[hum].clone();
    let bytes = std::fs::read(h.root.join(hum))?;
    std::fs::remove_file(h.root.join(hum))?;
    std::fs::remove_file(h.root.join(list))?;
    std::fs::rename(
        h.root.join("photos/bridge.jpg"),
        h.root.join("archive/bridge.jpg"),
    )?;

    let s = h.scan_with(keep).await?;
    assert_eq!((s.removed, s.kept_deleted), (1, 2), "{s:?}");
    assert_eq!(marked().await?, [hum, list]);
    assert!(!files(&h.db).await?.contains_key("photos/bridge.jpg"));
    assert!(items(&h.db).await?.contains_key(&hash));

    // Leaving playlists out deletes those in the folder, and is no reason to
    // call one deleted from it.
    let without = |o| ingest::FetchOptions {
        playlists: false,
        ..keep(o)
    };
    h.scan_with(without).await?;
    assert_eq!(marked().await?, [hum, list]);
    let left = test_sql!("SELECT id FROM media_playlists").query_scalar::<String>();
    assert_eq!(left.fetch_all(h.db.pool()).await?, [list]);

    std::fs::write(h.root.join(hum), bytes)?;
    h.scan_with(keep).await?;
    assert_eq!(marked().await?, [list], "the file is back");

    std::fs::remove_file(h.root.join(hum))?;
    h.scan_with(keep).await?;
    let s = h.scan().await?;
    assert_eq!((s.removed, s.kept_deleted), (2, 0), "{s:?}");
    assert!(marked().await?.is_empty());
    assert!(!items(&h.db).await?.contains_key(&hash));
    Ok(())
}
