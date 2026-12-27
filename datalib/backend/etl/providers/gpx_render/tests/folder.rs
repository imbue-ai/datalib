//! A folder of GPX files, scanned and organized as the person changes it.
//! `Followed` checks each time that what is there is what a run from
//! nothing makes.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use datalib_etl::blob_cas::forget;
use datalib_etl::doltlite_raw::{commit_run, db_path_for};
use datalib_etl::progress::Progress;
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_etl_files::in_place::Folder;
use datalib_etl_gpx::ingest::{fetch, RawDb};
use datalib_etl_gpx_config::GpxRenderConfig;
use datalib_etl_gpx_config::WhenDeletedUpstream::{self, DeleteLocalCopy, KeepLocalCopy};
use datalib_etl_gpx_render::organize::GpxTracks;
use datalib_etl_gpx_render::processor::grain;
use datalib_etl_organize_replay::Followed;
use datalib_etl_test_support::copy_tree;
use datalib_sql::test_sql;

const AWAY_TEAM: &str = "enterprise/2364-04-13 away team.gpx";
const NOW: &str = "2370-01-01T12:00:00-08:00";

struct Ship {
    index: Followed<GpxTracks>,
    folder: PathBuf,
    raw: PathBuf,
    _tmp: tempfile::TempDir,
}

fn source(config: GpxRenderConfig) -> GpxTracks {
    GpxTracks {
        source_id: "tng".into(),
        grain: grain(&config).unwrap(),
    }
}

impl Ship {
    fn new() -> Ship {
        let tmp = tempfile::tempdir().unwrap();
        let (raw, folder) = (tmp.path().join("raw"), tmp.path().join("logs"));
        std::fs::create_dir_all(&raw).unwrap();
        let fixtures = std::env::var("GPX_FIXTURE_DIR").expect("the build sets it");
        copy_tree(Path::new(&fixtures), &folder);
        std::fs::remove_dir_all(folder.join("daily")).unwrap();
        Ship {
            index: Followed::new(source(GpxRenderConfig::default()), &raw),
            folder,
            raw,
            _tmp: tmp,
        }
    }

    fn file(&self, path: &str) -> PathBuf {
        self.folder.join(path)
    }

    fn rename(&self, from: &str, to: &str) {
        let to = self.file(to);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(self.file(from), to).unwrap();
    }

    fn edit(&self, path: &str, from: &str, to: &str) {
        let file = self.file(path);
        let gpx = std::fs::read_to_string(&file).unwrap();
        assert!(gpx.contains(from), "{path} has no {from:?}");
        std::fs::write(&file, gpx.replace(from, to)).unwrap();
    }

    async fn sync(&self, when_deleted: WhenDeletedUpstream) -> BTreeSet<String> {
        let db = RawDb::open(&db_path_for(&self.raw)).await.unwrap();
        let cache = FingerprintCache::open(&self.raw.join("fingerprints.sqlite")).await;
        let folder = Folder {
            source_id: "tng".into(),
            root: self.folder.clone(),
            ignore: vec![],
            max_bytes: None,
            when_deleted,
            cache: cache.unwrap(),
            progress: Progress::noop(),
        };
        let summary = fetch(&db, &folder, NOW).await.unwrap();
        commit_run(db.pool(), "a scan").await.unwrap();
        forget(db.cas().pool(), &summary.unneeded).await.unwrap();
        db.close().await;
        self.index.catch_up().await
    }

    /// Every node but the folders, as `uuid kind`.
    async fn nodes(&self) -> BTreeSet<String> {
        let nodes = test_sql!("SELECT uuid || ' ' || kind FROM datalib_nodes WHERE NOT is_place");
        self.index.read(nodes).await.into_iter().collect()
    }

    async fn deleted(&self) -> BTreeSet<String> {
        let marked = test_sql!(
            "SELECT kind || ' ' || name || ' ' || deleted_upstream_at_utc \
               FROM datalib_nodes WHERE deleted_upstream_at_utc IS NOT NULL"
        );
        self.index.read(marked).await.into_iter().collect()
    }
}

fn set<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_is_its_folders_its_recordings_and_their_waypoints() {
    let ship = Ship::new();
    std::fs::write(ship.file("shuttlecraft/half.gpx"), "<gpx><trk>").unwrap();
    let tree = ship.sync(DeleteLocalCopy).await;
    assert_eq!(
        tree,
        set([
            "Folder enterprise",
            "Folder holodeck",
            "Folder routes",
            "Folder shuttlecraft",
            "GPX Track Away team, Presidio < enterprise",
            "GPX Track Course to Starbase 74 < routes",
            "GPX Track Driving @ Bozeman < shuttlecraft",
            "GPX Track Holodeck 3 hike < holodeck",
            "GPX Track Shuttle Galileo survey < shuttlecraft",
            "GPX Waypoint Beam-up point < Away team, Presidio",
            "GPX Waypoint Tricorder reading < Away team, Presidio",
        ])
    );
    let waypoints = test_sql!(
        "SELECT preview || ' ' || created_at || ' ' || (h3 IS NOT NULL) FROM datalib_nodes \
          WHERE kind = 'GPX Waypoint' ORDER BY sort_key"
    );
    assert_eq!(
        ship.index.read(waypoints).await,
        [
            "Tricorder reading 2364-04-13T08:00:20+00:00 1",
            "Beam-up point 2364-04-13T08:00:50+00:00 1"
        ]
    );
    // An hour of one track is a row a cell; a route says no time.
    let cells = test_sql!(
        "SELECT n.name || ' ' || sum(point_count) || ' ' || (min(first_ms) IS NOT NULL) \
           FROM track_cells t JOIN datalib_nodes n ON n.uuid = t.document_uuid \
          GROUP BY n.uuid ORDER BY n.name"
    );
    assert_eq!(
        ship.index.read(cells).await,
        [
            "Away team, Presidio 6 1",
            "Course to Starbase 74 3 0",
            "Driving @ Bozeman 7 1",
            "Holodeck 3 hike 5 1",
            "Shuttle Galileo survey 5 1",
        ]
    );
    let under = ship.index.filed_under("gpx_paths", "shuttlecraft/half.gpx");
    assert_eq!(under.await, "shuttlecraft");
}

/// A recording is its first and last point, and a waypoint its own, so
/// neither a new name, a new folder nor an edit in between is a new thing.
#[tokio::test(flavor = "multi_thread")]
async fn nodes_outlive_a_rename_a_move_and_an_edit() {
    let ship = Ship::new();
    ship.sync(DeleteLocalCopy).await;
    let before = ship.nodes().await;

    ship.rename(AWAY_TEAM, "archive/2364/first landing.gpx");
    let tree = ship.sync(DeleteLocalCopy).await;
    assert!(
        tree.contains("GPX Track Away team, Presidio < 2364"),
        "{tree:?}"
    );
    assert!(!tree.contains("Folder enterprise"), "{tree:?}");
    assert_eq!(ship.nodes().await, before);

    let moved = "archive/2364/first landing.gpx";
    ship.edit(
        moved,
        "<name>Away team, Presidio</name>",
        "<name>First landing</name>",
    );
    ship.edit(moved, "Tricorder reading", "Strange plant");
    ship.edit(
        moved,
        r#"lat="37.80091" lon="-122.4695""#,
        r#"lat="37.80092" lon="-122.4695""#,
    );
    let tree = ship.sync(DeleteLocalCopy).await;
    assert!(tree.contains("GPX Track First landing < 2364"), "{tree:?}");
    assert!(
        tree.contains("GPX Waypoint Strange plant < First landing"),
        "{tree:?}"
    );
    assert_eq!(ship.nodes().await, before);
}

/// An edit kept beside its original is one recording in two folders, with
/// the waypoints of both.
#[tokio::test(flavor = "multi_thread")]
async fn two_files_of_one_recording_are_one_document() {
    let ship = Ship::new();
    ship.sync(DeleteLocalCopy).await;
    let before = ship.nodes().await;
    let copy = ship.file("holodeck/away team, edited.gpx");
    std::fs::copy(ship.file(AWAY_TEAM), copy).unwrap();
    let edited = "holodeck/away team, edited.gpx";
    ship.edit(edited, r#"<wpt lat="37.80140""#, r#"<wpt lat="37.80150""#);
    ship.edit(edited, "Beam-up point", "Shuttle pad");
    let tree = ship.sync(DeleteLocalCopy).await;
    assert!(tree.contains("Away team, Presidio @ holodeck"), "{tree:?}");
    for waypoint in ["Beam-up point", "Shuttle pad", "Tricorder reading"] {
        let there = format!("GPX Waypoint {waypoint} < Away team, Presidio");
        assert!(tree.contains(&there), "{tree:?}");
    }
    assert_eq!(ship.nodes().await.len(), before.len() + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_file_is_marked_or_gone_as_the_config_says() {
    let ship = Ship::new();
    let whole = ship.sync(KeepLocalCopy).await;
    assert!(ship.deleted().await.is_empty());
    let nodes = ship.nodes().await;

    std::fs::remove_file(ship.file(AWAY_TEAM)).unwrap();
    let marked = set([
        "GPX Track Away team, Presidio 2370-01-01T20:00:00.000000+00:00",
        "GPX Waypoint Beam-up point 2370-01-01T20:00:00.000000+00:00",
        "GPX Waypoint Tricorder reading 2370-01-01T20:00:00.000000+00:00",
    ]);
    // Its folder is there too, and none of it goes at the next sync.
    for _ in 0..2 {
        assert_eq!(ship.sync(KeepLocalCopy).await, whole);
        assert_eq!(ship.nodes().await, nodes);
        assert_eq!(ship.deleted().await, marked);
    }
    let page = nodes.iter().find(|n| {
        let uuid = n.split(' ').next().unwrap();
        n.ends_with("GPX Track") && ship.index.page(uuid).contains("Away team")
    });
    let page = ship.index.page(page.unwrap().split(' ').next().unwrap());
    assert!(page.contains("was deleted from its folder"), "{page}");

    let tree = ship.sync(DeleteLocalCopy).await;
    assert!(!tree.iter().any(|n| n.contains("Away team")), "{tree:?}");
    assert!(!tree.contains("Folder enterprise"), "{tree:?}");
    assert!(ship.deleted().await.is_empty());
}

/// A file cleaned up beside another copy of its recording deletes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_recording_is_deleted_only_with_its_last_file() {
    let ship = Ship::new();
    let edited = "holodeck/edited.gpx";
    std::fs::copy(ship.file(AWAY_TEAM), ship.file(edited)).unwrap();
    ship.edit(edited, "Tricorder reading", "Strange plant");
    ship.sync(KeepLocalCopy).await;
    std::fs::remove_file(ship.file(AWAY_TEAM)).unwrap();
    let tree = ship.sync(KeepLocalCopy).await;
    assert!(
        tree.contains("GPX Track Away team, Presidio < holodeck"),
        "{tree:?}"
    );
    assert!(ship.deleted().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finer_grain_in_the_config_is_more_rows() {
    let ship = Ship::new();
    ship.sync(DeleteLocalCopy).await;
    let count = || test_sql!("SELECT count(*) || '' FROM track_cells");
    let coarse = ship.index.read(count()).await;
    let config = GpxRenderConfig {
        h3_resolution: 12,
        time_bucket_minutes: 1,
        ..GpxRenderConfig::default()
    };
    let fine = Followed::new(source(config), &ship.raw);
    fine.catch_up().await;
    let fine = fine.read(count()).await;
    let number = |found: &[String]| found[0].parse::<i64>().unwrap();
    assert!(number(&fine) > number(&coarse), "{fine:?} {coarse:?}");
}
