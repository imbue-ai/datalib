//! A download cut off at any request, then run again, ends with the
//! store an uninterrupted run leaves (`datalib_etl_test_support::interrupt`).
//! The tape is the TNG account widened until every kind of work has
//! something to do: several days of three metrics, an activity listing
//! of more than one page, details and FIT files, an activity with no
//! file, and wellness days with and without a bundle.

use std::path::{Path, PathBuf};

use anyhow::Result;
use async_trait::async_trait;
use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl::stop::StopFlag;
use datalib_etl_garmin::ingest::{db_path_for, fetch, FetchOptions, RawDb, ACTIVITY_PAGE};
use datalib_etl_garmin_config::GarminApi;
use datalib_etl_test_support::interrupt::{
    cuts_resume, dump_held, dump_tables, every_cut_resumes, run_whole, Rig,
};
use datalib_etl_web::playback;
use datalib_etl_web::retry::{self, RetryGuard};
use serde_json::json;

use crate::prune_gate::{Account, TODAY};

/// Every table the download fills. The `_bookkeeping` sidecars and
/// `problems` are left out: a run that was cut off has more attempts
/// than one that was not. What the sidecars hold is compared on its
/// own ([`HELD`]): the next run decides what to fetch from it.
const TABLES: &[&str] = &[
    "garmin_account",
    "garmin_devices",
    "garmin_daily",
    "garmin_weigh_ins",
    "garmin_activities",
    "garmin_activity_details",
    "garmin_activity_files",
    "garmin_wellness_files",
    "garmin_items",
    "coverage",
];

/// The tables whose sidecar says what version each row is held at.
const HELD: &[&str] = &[
    "garmin_daily",
    "garmin_activity_details",
    "garmin_activity_files",
    "garmin_wellness_files",
];

struct Garmin {
    playback: PathBuf,
    api: GarminApi,
    /// A store an earlier run left, which every run of this rig starts
    /// from in place of an empty one.
    earlier: Option<PathBuf>,
}

#[async_trait]
impl Rig for Garmin {
    type Store = RawDb;

    fn earlier(&self) -> Option<&Path> {
        self.earlier.as_deref()
    }

    async fn open(&self, dir: &Path) -> Result<RawDb> {
        RawDb::open(&db_path_for(dir)).await
    }

    async fn download(&self, db: &RawDb, stop: StopFlag) -> Result<()> {
        let fast = std::time::Duration::from_millis(1);
        let guard = RetryGuard::new(
            std::time::Duration::from_secs(3600),
            100,
            fast,
            fast,
            stop.clone(),
        );
        let download = retry::scope(
            guard,
            fetch(FetchOptions {
                db: db.clone(),
                latchkey: Default::default(),
                api: self.api.clone(),
                today: TODAY,
                progress: Progress::noop(),
                control: DownloadControl {
                    stop,
                    ..Default::default()
                },
                sealer: None,
                now: datalib_time::IsoOffsetTimestamp::now_local(),
            }),
        );
        playback::scope(&self.playback, download).await.map(|_| ())
    }

    async fn contents(&self, db: &RawDb) -> Result<String> {
        let tables = dump_tables(db.pool(), TABLES).await?;
        Ok(tables + &dump_held(db.pool(), HELD).await?)
    }
}

/// The TNG account with enough in it that the activity listing runs to
/// a second page, one activity has no file, and the wellness walk meets
/// both a bundle and a day without one.
pub(crate) fn busy_account() -> Account {
    let mut a = Account::tng();
    a.api.metrics = Some(vec!["daily_summary".into(), "sleep".into(), "hrv".into()]);
    a.api.wellness_files = Some(true);
    let activities = a.spec["activities"].as_array_mut().unwrap();
    for i in 0..ACTIVITY_PAGE {
        let id = 17_010_500_000_i64 + i as i64;
        let start = format!("2369-04-{:02} {:02}:15:00", 2 + i % 12, 6 + i % 9);
        activities.push(json!({
            "listing": {
                "activityId": id,
                "activityName": format!("Phaser drill {i}"),
                "startTimeGMT": start,
                "activityType": {"typeId": 13, "typeKey": "strength_training"},
            },
            "detail": {"activityId": id, "summaryDTO": {"duration": 600.0 + i as f64}},
            "no_file": i == 7,
        }));
    }
    a.spec["wellness"] = json!({
        "2369-04-03": "wellness bundle of 2369-04-03",
        "2369-04-14": "wellness bundle of 2369-04-14",
        "2369-04-15": "wellness bundle of 2369-04-15, so far",
    });
    a.resynthesize();
    a
}

/// The first and last twenty requests, and every seventh between: the
/// account and the first days, the items and the last files, and a walk
/// through each phase in the middle.
fn some(n: u64) -> Vec<u64> {
    (1..=n)
        .filter(|k| *k <= 20 || *k > n.saturating_sub(20) || k % 7 == 0)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_download_cut_off_at_any_request_resumes_to_the_same_store() {
    let a = busy_account();
    let rig = Garmin {
        playback: a.playback.clone(),
        api: a.api.clone(),
        earlier: None,
    };
    cuts_resume(&rig, a.dir.path(), some).await.unwrap();
}

/// A store an earlier run filled, and an upstream that has moved since:
/// an activity was renamed, so its detail is owed again; the day's
/// wellness bundle grew. From an empty store nothing is ever *changed*,
/// and a download that remembers "changed" only while it runs passes the
/// test above and fails this one at the changed activity's detail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_download_cut_off_at_any_request_resumes_to_the_same_store() {
    let before = busy_account();
    let first = Garmin {
        playback: before.playback.clone(),
        api: before.api.clone(),
        earlier: None,
    };
    let earlier = before.dir.path().join("earlier");
    run_whole(&first, &earlier).await.unwrap();

    let mut after = busy_account();
    after.spec["activities"][0]["listing"]["activityName"] =
        "Holodeck run: Dixon Hill, again".into();
    after.spec["activities"][0]["detail"]["activityName"] =
        "Holodeck run: Dixon Hill, again".into();
    after.spec["wellness"]["2369-04-15"] = "wellness bundle of 2369-04-15, by evening".into();
    after.resynthesize();
    let rig = Garmin {
        playback: after.playback.clone(),
        api: after.api.clone(),
        earlier: Some(earlier),
    };
    every_cut_resumes(&rig, after.dir.path()).await.unwrap();
}
