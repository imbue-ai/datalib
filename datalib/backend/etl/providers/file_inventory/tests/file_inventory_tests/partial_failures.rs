//! What a scan could not record is a `problems` row that the next clean
//! scan clears, and one bad folder costs that folder, not the run.

use std::fs;
use std::path::{Path, PathBuf};

use datalib_etl::control::DownloadControl;
use datalib_etl::progress::Progress;
use datalib_etl_file_inventory::ingest::{self, FetchOptions, FetchSummary, RawDb};
use datalib_etl_files::fingerprint_cache::FingerprintCache;
use datalib_sql::{test_sql, test_sql_id, Sql};
use tempfile::TempDir;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    db: RawDb,
    cache: FingerprintCache,
}

impl Env {
    async fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("tree");
        fs::create_dir(&root).unwrap();
        let db = RawDb::open(&tmp.path().join("file_inventory.doltlite_db"))
            .await
            .unwrap();
        let cache = FingerprintCache::open(&tmp.path().join("fingerprints.sqlite"))
            .await
            .unwrap();
        Self {
            _tmp: tmp,
            root,
            db,
            cache,
        }
    }

    fn write(&self, rel: &str, contents: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    async fn scan(&self, stamp: bool) -> FetchSummary {
        ingest::fetch(FetchOptions {
            db: self.db.clone(),
            source_id: "enterprise".to_string(),
            root: self.root.clone(),
            target_doltlite_branch: None,
            cache: self.cache.clone(),
            no_stamp: !stamp,
            progress: Progress::noop(),
            control: DownloadControl::default(),
            now: datalib_time::IsoOffsetTimestamp::now_local(),
        })
        .await
        .unwrap()
    }

    async fn problem_keys(&self) -> Vec<String> {
        test_sql!("SELECT scope_key FROM problems ORDER BY scope_key")
            .query_scalar()
            .fetch_all(self.db.pool())
            .await
            .unwrap()
    }

    async fn ids(&self, table: &str) -> Vec<String> {
        let sql = Sql::dynamic(
            test_sql_id!(),
            match table {
                "files" => "SELECT id FROM files ORDER BY id",
                _ => "SELECT id FROM dirs ORDER BY id",
            },
        );
        sql.query_scalar().fetch_all(self.db.pool()).await.unwrap()
    }
}

/// A folder whose options file will not parse is a row on that folder,
/// and with stamping on, the folders around it are still stamped; the
/// row goes once the file parses.
#[tokio::test]
async fn a_bad_options_file_costs_its_folder_only() {
    let env = Env::new().await;
    env.write(".file_inventory.toml", "stamp_me_with_uuid = true\n");
    env.write("bridge/viewscreen.txt", "on screen");
    env.write("engineering/.file_inventory.toml", "ignore = [unclosed\n");
    env.write("engineering/warp_core.txt", "dilithium");

    let s = env.scan(true).await;
    assert_eq!(s.errors, 1, "{s:?}");
    assert_eq!(env.problem_keys().await, ["record:dirs:engineering"]);
    let stamped: Vec<String> =
        test_sql!("SELECT id FROM dirs WHERE identity_uuid IS NOT NULL ORDER BY id")
            .query_scalar()
            .fetch_all(env.db.pool())
            .await
            .unwrap();
    assert_eq!(stamped, ["", "bridge"]);

    env.write("engineering/.file_inventory.toml", "ignore = []\n");
    let s = env.scan(true).await;
    assert_eq!(s.errors, 0, "{s:?}");
    assert_eq!(env.problem_keys().await, Vec::<String>::new());
}

/// A folder that would not list is a row, and the next scan lists it
/// again even though nothing in it moved — before, its fingerprint said
/// "unchanged, no children", so it read empty with no error until
/// something in it changed.
#[tokio::test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_folder_that_would_not_list_is_listed_again() {
    let env = Env::new().await;
    env.write("holodeck/program_picard.txt", "Dixon Hill");
    let holodeck = env.root.join("holodeck");
    set_mode(&holodeck, 0o000);
    assert!(
        fs::read_dir(&holodeck).is_err(),
        "this user lists a mode-000 folder"
    );
    env.scan(false).await;
    set_mode(&holodeck, 0o755);
    assert_eq!(env.problem_keys().await, ["record:dirs:holodeck"]);
    assert_eq!(env.ids("files").await, Vec::<String>::new());

    let s = env.scan(false).await;
    assert_eq!(s.errors, 0, "{s:?}");
    assert_eq!(env.ids("files").await, ["holodeck/program_picard.txt"]);
    assert_eq!(env.problem_keys().await, Vec::<String>::new());
}

/// A folder that would not list read as a folder emptied: the scan
/// rebuilt the tables from what it saw, so every row under it went. Its
/// rows stay as the last scan wrote them until it lists again, and a
/// file that went from it meanwhile goes then.
#[tokio::test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_folder_that_would_not_list_keeps_its_rows() {
    let env = Env::new().await;
    env.write("holodeck/program_picard.txt", "Dixon Hill");
    env.write("holodeck/program_data.txt", "Sherlock Holmes");
    env.write("bridge/viewscreen.txt", "on screen");
    env.scan(false).await;
    let dirs = env.ids("dirs").await;

    // A new file moves the folder's mtime, so the scan must list it
    // rather than take its children from the cache.
    env.write("holodeck/program_worf.txt", "Klingon calisthenics");
    let holodeck = env.root.join("holodeck");
    set_mode(&holodeck, 0o000);
    assert!(
        fs::read_dir(&holodeck).is_err(),
        "this user lists a mode-000 folder"
    );
    fs::remove_file(env.root.join("bridge/viewscreen.txt")).unwrap();
    env.scan(false).await;
    set_mode(&holodeck, 0o755);
    assert_eq!(
        env.ids("files").await,
        ["holodeck/program_data.txt", "holodeck/program_picard.txt"],
        "the folder's files stay; the one that went from a folder that listed goes"
    );
    assert_eq!(env.ids("dirs").await, dirs);
    let entries: i64 = test_sql!("SELECT entries FROM dirs WHERE id = 'holodeck'")
        .query_scalar()
        .fetch_one(env.db.pool())
        .await
        .unwrap();
    assert_eq!(entries, 2, "the folder's own row is the last scan's");
    assert_eq!(env.problem_keys().await, ["record:dirs:holodeck"]);

    fs::remove_file(env.root.join("holodeck/program_data.txt")).unwrap();
    env.scan(false).await;
    assert_eq!(
        env.ids("files").await,
        ["holodeck/program_picard.txt", "holodeck/program_worf.txt"]
    );
    assert_eq!(env.problem_keys().await, Vec::<String>::new());
}

/// A changed file that would not read lost its row; it keeps the row the
/// last scan wrote until it reads.
#[tokio::test]
#[cfg_attr(
    target_os = "linux",
    ignore = "CI's Linux container runs as root, who reads through any mode: run with --ignored as another user"
)]
async fn a_file_that_would_not_read_keeps_its_row() {
    let env = Env::new().await;
    env.write("engineering/warp_core.txt", "dilithium");
    env.scan(false).await;

    env.write("engineering/warp_core.txt", "dilithium, recrystallized");
    let core = env.root.join("engineering/warp_core.txt");
    set_mode(&core, 0o000);
    assert!(fs::read(&core).is_err(), "this user reads a mode-000 file");
    env.scan(false).await;
    set_mode(&core, 0o644);
    assert_eq!(env.ids("files").await, ["engineering/warp_core.txt"]);
    assert_eq!(
        env.problem_keys().await,
        ["record:files:engineering/warp_core.txt"]
    );
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
