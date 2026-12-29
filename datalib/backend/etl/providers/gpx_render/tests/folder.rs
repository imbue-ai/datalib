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
use datalib_gpx::stored::{self, Read};
use datalib_gpx::{fullest_first, ids, Gpx, Holds};
use datalib_id::stamp_of;
use datalib_sql::test_sql;
use datalib_time::record_stamp_ms;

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
        self.scan(when_deleted).await;
        self.index.catch_up().await
    }

    async fn scan(&self, when_deleted: WhenDeletedUpstream) {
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
    }

    /// Every node but the folders, as `uuid kind`.
    async fn nodes(&self) -> BTreeSet<String> {
        let nodes = test_sql!("SELECT uuid || ' ' || kind FROM datalib_nodes WHERE NOT is_place");
        self.index.read(nodes).await.into_iter().collect()
    }

    /// Every node again, as the track view names what it draws from the files.
    async fn named_by_the_track_view(&self) -> BTreeSet<String> {
        let recordings =
            test_sql!("SELECT upstream_id FROM datalib_nodes WHERE kind = 'GPX File' ORDER BY 1");
        let mut named = BTreeSet::new();
        for recording in self.index.read(recordings).await {
            let files = stored::files(&self.raw, &recording).await.unwrap();
            let read = files.iter().map(|file| match &file.read {
                Read::Gpx(gpx) => (file, gpx.as_ref() as &Gpx),
                Read::Changed => panic!("{} has changed", file.path),
                Read::Failed(why) => panic!("{}: {why}", file.path),
            });
            let holds = Holds::of(&fullest_first(read.collect()));
            let own = |is, (key, nth): &(String, usize)| {
                ids::within("tng", &recording, is, key, *nth).uuid
            };
            named.insert(format!("{} GPX File", ids::file("tng", &recording).uuid));
            for w in &holds.waypoints {
                named.insert(format!("{} GPX Waypoint", own(ids::WAYPOINT, &w.own)));
            }
            for line in &holds.lines {
                let kind = match line.is {
                    ids::ROUTE => "GPX Route",
                    _ => "GPX Track",
                };
                named.insert(format!("{} {kind}", own(line.is, &line.own)));
                for s in &line.segments {
                    named.insert(format!("{} GPX Segment", own(ids::SEGMENT, &s.own)));
                }
            }
        }
        named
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
async fn a_folder_is_its_folders_its_files_and_what_is_in_them() {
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
            "GPX File Away team, Presidio < enterprise",
            "GPX File Course to Starbase 74 < routes",
            "GPX File Driving @ Bozeman < shuttlecraft",
            "GPX File Holodeck 3 hike < holodeck",
            "GPX File Shuttle Galileo survey < shuttlecraft",
            "GPX Route Course to Starbase 74 < Course to Starbase 74",
            "GPX Segment Segment 1 < Away team, Presidio",
            "GPX Segment Segment 1 < Driving @ Bozeman",
            "GPX Segment Segment 1 < Holodeck 3 hike",
            "GPX Segment Segment 1 < Shuttle Galileo survey",
            "GPX Segment Segment 2 < Driving @ Bozeman",
            "GPX Track Away team, Presidio < Away team, Presidio",
            "GPX Track Driving @ Bozeman < Driving @ Bozeman",
            "GPX Track Holodeck 3 hike < Holodeck 3 hike",
            "GPX Track Shuttle Galileo survey < Shuttle Galileo survey",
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
        "SELECT n.kind || ' ' || n.name || ' ' || sum(point_count) || ' ' \
                || (min(first_ms) IS NOT NULL) \
           FROM track_cells t JOIN datalib_nodes n ON n.uuid = t.node_uuid \
          GROUP BY n.uuid ORDER BY n.name"
    );
    assert_eq!(
        ship.index.read(cells).await,
        [
            "GPX Track Away team, Presidio 6 1",
            "GPX Route Course to Starbase 74 3 0",
            "GPX Track Driving @ Bozeman 7 1",
            "GPX Track Holodeck 3 hike 5 1",
            "GPX Track Shuttle Galileo survey 5 1",
        ]
    );
    let segments = test_sql!(
        "SELECT s.name || ' ' || s.created_at || ' ' || t.kind || ' ' || f.kind \
           FROM datalib_nodes s JOIN datalib_nodes t ON t.uuid = s.parent_uuid \
           JOIN datalib_nodes f ON f.uuid = t.parent_uuid AND f.uuid = s.document_uuid \
          WHERE f.name = 'Driving @ Bozeman' ORDER BY s.sort_key"
    );
    assert_eq!(
        ship.index.read(segments).await,
        [
            "Segment 1 2367-06-01T17:40:06+00:00 GPX Track GPX File",
            "Segment 2 2367-06-01T17:50:06+00:00 GPX Track GPX File"
        ]
    );
    let under = ship.index.filed_under("gpx_paths", "shuttlecraft/half.gpx");
    assert_eq!(under.await, "shuttlecraft");
}

/// The Library opens a node by its uuid in the track view, which reads the
/// files and not the nodes, so both have to name each thing alike.
#[tokio::test(flavor = "multi_thread")]
async fn the_track_view_names_each_thing_as_its_node_is_named() {
    let ship = Ship::new();
    std::fs::copy(ship.file(AWAY_TEAM), ship.file("holodeck/edited.gpx")).unwrap();
    ship.edit(
        "holodeck/edited.gpx",
        r#"<wpt lat="37.80140""#,
        r#"<wpt lat="37.80350""#,
    );
    ship.sync(KeepLocalCopy).await;
    let nodes = ship.nodes().await;
    assert_eq!(ship.named_by_the_track_view().await, nodes);

    for file in [AWAY_TEAM, "holodeck/edited.gpx"] {
        std::fs::remove_file(ship.file(file)).unwrap();
    }
    ship.sync(KeepLocalCopy).await;
    assert!(!ship.deleted().await.is_empty());
    assert_eq!(
        ship.named_by_the_track_view().await,
        nodes,
        "from the kept copies"
    );
}

/// What was indexed and what is on disk are then two recordings.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_edited_since_the_sync_is_not_drawn() {
    let ship = Ship::new();
    ship.sync(DeleteLocalCopy).await;
    let recording = test_sql!("SELECT upstream_id FROM datalib_nodes WHERE kind = 'GPX File' AND name = 'Away team, Presidio'");
    let recording = ship.index.read(recording).await.remove(0);
    ship.edit(AWAY_TEAM, "Beam-up point", "Shuttle pad");
    let files = stored::files(&ship.raw, &recording).await.unwrap();
    assert!(matches!(
        files[..],
        [stored::Stored {
            read: Read::Changed,
            ..
        }]
    ));
    std::fs::remove_file(ship.file(AWAY_TEAM)).unwrap();
    let files = stored::files(&ship.raw, &recording).await.unwrap();
    assert!(matches!(
        files[..],
        [stored::Stored {
            read: Read::Failed(_),
            ..
        }]
    ));
}

/// A file, a track and a segment are each their first point, and a
/// waypoint its own, so neither a new name, a new folder nor an edit in between is a new thing.
#[tokio::test(flavor = "multi_thread")]
async fn nodes_outlive_a_rename_a_move_and_an_edit() {
    let ship = Ship::new();
    ship.sync(DeleteLocalCopy).await;
    let before = ship.nodes().await;

    ship.rename(AWAY_TEAM, "archive/2364/first landing.gpx");
    let tree = ship.sync(DeleteLocalCopy).await;
    assert!(
        tree.contains("GPX File Away team, Presidio < 2364"),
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
    assert!(tree.contains("GPX File First landing < 2364"), "{tree:?}");
    assert!(
        tree.contains("GPX Waypoint Strange plant < First landing"),
        "{tree:?}"
    );
    assert!(
        tree.contains("GPX Track First landing < First landing"),
        "{tree:?}"
    );
    assert_eq!(ship.nodes().await, before);
}

const POINT: &str = "<trkpt lat='1' lon='1'><time>2364-04-13T08:00:00Z</time></trkpt>";

/// A `<trkseg>` with a point at each of `minutes`.
fn segment(minutes: &[u32]) -> String {
    let points = minutes.iter().map(|m| {
        POINT
            .replace("lat='1'", &format!("lat='1.0{m:02}'"))
            .replace("08:00", &format!("08:{m:02}"))
    });
    format!("<trkseg>{}</trkseg>", points.collect::<String>())
}

/// Two tracks of one time and place are told apart by their order, one with
/// no name is called by its file's, and an empty segment is no node.
#[tokio::test(flavor = "multi_thread")]
async fn each_track_of_a_file_is_a_node_with_its_own_segments_and_cells() {
    let ship = Ship::new();
    let (early, late) = (segment(&[1, 2, 3]), segment(&[4, 5, 6]));
    let write = |tracks: &str| {
        let gpx = format!("<gpx><metadata><name>Patrol</name></metadata>{tracks}</gpx>");
        std::fs::write(ship.file("patrol.gpx"), gpx).unwrap();
    };
    let twice = format!("<trk><name>Out</name>{early}<trkseg/></trk><trk>{early}{late}</trk>");
    write(&format!("{twice}<trk>{early}</trk>"));
    ship.sync(DeleteLocalCopy).await;
    let tracks = || {
        test_sql!(
            "SELECT t.uuid || '|' || t.name || '|' \
                    || (SELECT count(*) FROM datalib_nodes s WHERE s.parent_uuid = t.uuid) || '|' \
                    || (SELECT sum(point_count) FROM track_cells c WHERE c.node_uuid = t.uuid) \
               FROM datalib_nodes t JOIN datalib_nodes f ON f.uuid = t.parent_uuid \
              WHERE f.name = 'Patrol' AND t.kind = 'GPX Track' ORDER BY t.sort_key"
        )
    };
    let before = ship.index.read(tracks()).await;
    let said = |of: &[String]| -> Vec<String> {
        let said = of.iter().map(|t| t.split_once('|').unwrap().1.to_string());
        said.collect()
    };
    assert_eq!(
        said(&before),
        ["Out|1|3", "Patrol, track 2|2|6", "Patrol, track 3|1|3"]
    );

    // A point cut from the middle of one, and another name.
    let shorter = twice.replacen(&early, &segment(&[1, 3]), 1);
    write(&format!(
        "{}<trk>{early}</trk>",
        shorter.replace("Out", "Outbound")
    ));
    ship.sync(DeleteLocalCopy).await;
    let after = ship.index.read(tracks()).await;
    assert_eq!(said(&after)[0], "Outbound|1|2");
    let uuids = |of: &[String]| -> Vec<String> {
        let uuids = of.iter().map(|t| t.split('|').next().unwrap().to_string());
        uuids.collect()
    };
    assert_eq!(uuids(&after), uuids(&before));
}

/// An app may write a day's file again and again as the day goes on, and a
/// person may trim the end or keep an earlier export beside it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_grows_keeps_every_node_it_had() {
    let ship = Ship::new();
    let write = |path: &str, last: &[u32], more: &str| {
        let waypoint = "<wpt lat='1' lon='1'><time>2364-04-13T08:00:00Z</time></wpt>";
        let tracks = format!("<trk>{}{}{more}</trk>", segment(&[1, 2]), segment(last));
        std::fs::write(ship.file(path), format!("<gpx>{waypoint}{tracks}</gpx>")).unwrap();
    };
    write("today.gpx", &[4, 5], "");
    ship.sync(DeleteLocalCopy).await;
    let morning = ship.nodes().await;

    write("today.gpx", &[4, 5, 6, 7], &segment(&[9, 10]));
    ship.sync(DeleteLocalCopy).await;
    let evening = ship.nodes().await;
    assert!(morning.is_subset(&evening), "{morning:?} {evening:?}");
    assert_eq!(evening.len(), morning.len() + 1, "only the new segment");

    // The earlier export, first by its path, does not hide what came after.
    write("earlier.gpx", &[4], "");
    ship.sync(DeleteLocalCopy).await;
    assert_eq!(ship.nodes().await, evening);
    let ended = test_sql!(
        "SELECT kind || ' ' || modified_at FROM datalib_nodes \
          WHERE modified_at LIKE '2364-04-13T08:%' AND name NOT LIKE '%Presidio%' ORDER BY 1"
    );
    let ended = ship.index.read(ended).await;
    for kind in ["GPX File", "GPX Track", "GPX Segment"] {
        let last = format!("{kind} 2364-04-13T08:10:00+00:00");
        assert!(ended.contains(&last), "{ended:?} has no {last:?}");
    }
}

/// An id begins with when the thing it names was recorded, and with nothing
/// where the file does not say.
#[tokio::test(flavor = "multi_thread")]
async fn ids_sort_by_when_things_were_recorded() {
    let ship = Ship::new();
    let at = |time: &str| format!("lat='1' lon='1'><time>2364-04-13T{time}</time>");
    // The later one first, on another clock, and with part of a second.
    let gpx = format!(
        "<gpx><wpt {}</wpt><wpt lat='2' lon='2'/><trk><trkseg><trkpt {}</trkpt></trkseg>\
         <trkseg><trkpt {}</trkpt><trkpt {}</trkpt></trkseg></trk></gpx>",
        at("08:30:00.900Z"),
        at("12:00:00.250+02:00"),
        at("09:00:00.750Z"),
        at("09:30:00Z"),
    );
    std::fs::write(ship.file("clocks.gpx"), gpx).unwrap();
    ship.sync(DeleteLocalCopy).await;

    let dated = test_sql!(
        "SELECT uuid || ' ' || created_at FROM datalib_nodes \
          WHERE created_at IS NOT NULL ORDER BY uuid"
    );
    let dated = ship.index.read(dated).await;
    let mut times = Vec::new();
    for node in &dated {
        let (uuid, created_at) = node.split_once(' ').unwrap();
        if stamp_of(uuid).is_some() {
            assert_eq!(stamp_of(uuid), record_stamp_ms(created_at), "{node}");
            times.push(record_stamp_ms(created_at));
        }
    }
    assert!(times.is_sorted(), "{dated:?}");
    assert!(times.len() > 10, "{dated:?}");
    for (hour, nodes) in [("08:30:00", 1), ("09:00:00", 3), ("12:00:00", 1)] {
        let at = format!("2364-04-13T{hour}+");
        let there = dated.iter().filter(|node| node.contains(&at)).count();
        assert_eq!(there, nodes, "at {hour}: {dated:?}");
    }

    let undated = test_sql!("SELECT uuid FROM datalib_nodes WHERE created_at IS NULL");
    let undated = ship.index.read(undated).await;
    assert!(undated.len() > 1);
    assert!(undated.iter().all(|uuid| stamp_of(uuid).is_none()));
}

/// An app may be writing to the file between the scan and the read of it.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_cannot_be_read_just_now_keeps_its_id_and_its_date() {
    let ship = Ship::new();
    let write = |last: &[u32]| {
        let gpx = format!("<gpx><trk>{}</trk></gpx>", segment(last));
        std::fs::write(ship.file("today.gpx"), gpx).unwrap();
    };
    let file = || async {
        let file = test_sql!(
            "SELECT uuid || ' ' || created_at FROM datalib_nodes \
              WHERE kind = 'GPX File' AND name = 'today.gpx'"
        );
        ship.index.read(file).await
    };
    write(&[1, 2]);
    ship.sync(DeleteLocalCopy).await;
    let before = file().await;
    assert_eq!(before.len(), 1);

    write(&[1, 2, 3]);
    ship.scan(DeleteLocalCopy).await;
    write(&[1, 2, 3, 4]);
    ship.index.catch_up().await;
    let segments = test_sql!(
        "SELECT s.uuid FROM datalib_nodes s JOIN datalib_nodes f ON f.uuid = s.document_uuid \
          WHERE s.kind = 'GPX Segment' AND f.name = 'today.gpx'"
    );
    assert!(ship.index.read(segments).await.is_empty(), "it was read");
    assert_eq!(file().await, before);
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
    ship.edit(edited, r#"<wpt lat="37.80140""#, r#"<wpt lat="37.80350""#);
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
        "GPX File Away team, Presidio 2370-01-01T20:00:00.000000+00:00",
        "GPX Segment Segment 1 2370-01-01T20:00:00.000000+00:00",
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
        n.ends_with("GPX File") && ship.index.page(uuid).contains("Away team")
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
        tree.contains("GPX File Away team, Presidio < holodeck"),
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
