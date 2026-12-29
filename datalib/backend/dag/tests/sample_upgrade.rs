//! A sample library, synced by this build, holds what this build makes from
//! the same inputs from nothing: the prepare pass and one sync bring every
//! store an older build left to this build's shape and content. Each
//! release's sample is pinned beside this build's own
//! (docs/dev/plans/sample_library.md).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use datalib_store_diff::content::{content_drift, rows_moved, table_drift, Drift, RowsOf, StoreAt};
use datalib_store_diff::{grid_index, plain};
use serde_json::Value;

/// The tables a rung renamed: each side's name, and an expression over
/// its columns that reads the same for a row before and after.
const RENAMED: &[(RowsOf<'static>, RowsOf<'static>)] = &[
    (
        rows("me", "json(payload)"),
        rows("account", "json(payload)"),
    ),
    (
        rows("self_identity", "json(payload)"),
        rows("account", "json(payload)"),
    ),
    (
        rows("dav_resources", "json_array(id, collection, href, etag)"),
        rows(
            "listed_dav_resources",
            "json_array(id, collection, href, version)",
        ),
    ),
    (
        rows("page_comments", "id"),
        rows("page_comments_listings", "id"),
    ),
    (
        rows("listed_whole", "scope"),
        rows("messages_listings", "id"),
    ),
    (
        rows("members", "json(payload)"),
        rows("account_memberships", "json(payload)"),
    ),
];

const fn rows(table: &'static str, row: &'static str) -> RowsOf<'static> {
    RowsOf { table, row }
}

/// Whether `table`, gone from the store, was renamed with every row it
/// held saying what it said.
fn renamed(before: &StoreAt, after: &StoreAt, table: &str) -> bool {
    RENAMED.iter().any(|&(from, to)| {
        from.table == table && {
            let (held, holds) =
                block_on(rows_moved(before, after, from, to)).expect("read the rows");
            held == holds
        }
    })
}

/// Every sync runs at the corpus's own "now" (`tests/fixtures/README.md`),
/// so what a step stamps from the run's clock is the same in both
/// libraries.
const NOW: &str = "2369-04-15T00:00:00+00:00";

fn runfile(rloc: &str) -> PathBuf {
    let r = runfiles::Runfiles::create().expect("run this through bazel");
    let path = runfiles::rlocation!(r, rloc).unwrap_or_else(|| panic!("no runfile {rloc}"));
    assert!(path.exists(), "{rloc} is not in the runfiles");
    path
}

fn env(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| panic!("{var} is set by the BUILD"))
}

/// The staged binary dir (`//datalib/backend:bin`).
fn bin_dir() -> PathBuf {
    runfile(&env("BIN_RLOC"))
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a tokio runtime")
        .block_on(f)
}

/// The archive unpacked under `into`, as a person unpacks it, each file
/// last modified at its entry's time, as macOS's and Windows' unzip keep
/// it (a note's date is its file's); its one top folder is the library.
fn unpack(archive: &Path, into: &Path) -> PathBuf {
    std::fs::create_dir_all(into).expect("make the folder");
    let file = std::fs::File::open(archive).expect("open the archive");
    let mut zip =
        zip::ZipArchive::new(file).unwrap_or_else(|e| panic!("read {}: {e}", archive.display()));
    zip.extract(into)
        .unwrap_or_else(|e| panic!("unzip {}: {e}", archive.display()));
    for i in 0..zip.len() {
        let entry = zip.by_index(i).expect("an entry");
        let (Some(name), Some(at)) = (entry.enclosed_name(), entry.last_modified()) else {
            continue;
        };
        if entry.is_file() {
            std::fs::File::options()
                .write(true)
                .open(into.join(&name))
                .and_then(|f| f.set_modified(zip_time(at)))
                .unwrap_or_else(|e| panic!("set {}'s time: {e}", name.display()));
        }
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(into)
        .expect("read the folder")
        .map(|e| e.expect("an entry").path())
        .collect();
    assert_eq!(entries.len(), 1, "one top folder in {}", archive.display());
    entries.remove(0)
}

/// A zip entry's time, which names no clock, read as UTC.
fn zip_time(at: zip::DateTime) -> std::time::SystemTime {
    // Days from 1970-01-01 to the date (Howard Hinnant's `days_from_civil`).
    let (m, d) = (i64::from(at.month()), i64::from(at.day()));
    let y = i64::from(at.year()) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400
        + i64::from(at.hour()) * 3_600
        + i64::from(at.minute()) * 60
        + i64::from(at.second());
    std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs.try_into().expect("after 1970"))
}

/// `cp -Rp`, as a person copies a folder: the Finder and Explorer keep
/// each file's modification time.
fn cp_r(from: &Path, to: &Path) {
    let status = Command::new("cp")
        .arg("-Rp")
        .arg(from)
        .arg(to)
        .status()
        .expect("run cp");
    assert!(
        status.success(),
        "cp -Rp {} {}",
        from.display(),
        to.display()
    );
}

fn config(library: &Path) -> toml::Table {
    let text = std::fs::read_to_string(library.join("config.toml")).expect("read the config");
    toml::from_str(&text).expect("the config parses")
}

/// The library's config without its `embed` steps. Embedding the whole
/// library afresh would cost minutes of CPU, and the vectors are a cache
/// keyed by what they embed, which an upgrade does not carry.
fn drop_embeds(library: &Path) {
    let mut doc = config(library);
    let steps = doc["steps"].as_array_mut().expect("[[steps]]");
    steps.retain(|s| !s["id"].as_str().expect("a step id").ends_with("/embed"));
    std::fs::write(
        library.join("config.toml"),
        toml::to_string(&doc).expect("write the config"),
    )
    .expect("write the config");
}

/// The ingest steps whose raw store a library made from nothing must be
/// handed as it is: those that keep what their store holds
/// (`common.download = false`), with nothing to download from, and those
/// a diff group reads, whose `params.diff` names commits of that store's
/// history.
fn carried_ingests(library: &Path) -> BTreeSet<String> {
    let config = config(library);
    let steps = config["steps"].as_array().expect("[[steps]]");
    let id = |s: &toml::Value| s["id"].as_str().expect("a step id").to_string();
    let kept = steps.iter().filter(|s| {
        s.get("params")
            .and_then(|p| p.get("common"))
            .and_then(|c| c.get("download"))
            .and_then(toml::Value::as_bool)
            == Some(false)
    });
    let diffed = steps
        .iter()
        .filter(|s| s.get("params").and_then(|p| p.get("diff")).is_some())
        .flat_map(|s| {
            s["inputs"]
                .as_array()
                .expect("a diff step's inputs")
                .iter()
                .map(|i| i.as_str().expect("an input").to_string())
        });
    kept.map(id).chain(diffed).collect()
}

fn pipeline(cache: &Path, args: &[&str]) -> std::process::Output {
    let bin = bin_dir();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new(bin.join("datalib-pipeline"))
        .args(args)
        .env("PATH", path)
        .env("DATALIB_CACHE_DIR", cache)
        .env("DATALIB_MODELS_NO_FETCH", "1")
        .output()
        .expect("run datalib-pipeline")
}

/// The end of a run's event stream, less its metrics.
fn tail(s: &str) -> String {
    let lines: Vec<&str> = s
        .lines()
        .filter(|l| !l.contains(r#""event":"metric""#))
        .collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

/// One sync of every step, and what each step came to.
fn sync(library: &Path, cache: &Path) -> BTreeMap<String, String> {
    let lib = library.to_str().expect("a UTF-8 path");
    let out = pipeline(
        cache,
        &["sync", lib, "--by", "sample_upgrade_test", "--now", NOW],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "sync of {lib} exited {}:\n{stdout}\n{}",
        out.status,
        tail(&String::from_utf8_lossy(&out.stderr))
    );
    stdout
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(step, outcome)| (step.to_string(), outcome.trim().to_string()))
        .collect()
}

/// Every store a sync wrote under the library, by its path there: the
/// doltlite stores and the plain SQLite files beside them. The curated
/// stores are a person's, which no step writes and `tng_overlay_test`
/// checks; the inference cache is the `embed` steps' ([`drop_embeds`]).
fn stores(library: &Path) -> BTreeSet<String> {
    walkdir::WalkDir::new(library)
        .into_iter()
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !(e.depth() == 1 && ["inputs", "system", "datalib_curated"].contains(&&*name))
        })
        .map(|e| e.expect("walk the library"))
        .filter(|e| e.file_type().is_file())
        .map(|e| {
            e.path()
                .strip_prefix(library)
                .expect("under it")
                .to_path_buf()
        })
        .filter(|p| {
            let name = p.to_string_lossy();
            (name.ends_with(".doltlite_db") || name.ends_with(".sqlite")) && name != INFERENCE_CACHE
        })
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// How many rungs of its own ladder the store at `rel` has climbed.
fn ladder_height(library: &Path, rel: &str) -> u32 {
    block_on(datalib_store_meta::guard::read_at(&library.join(rel)))
        .unwrap_or_else(|e| panic!("read {rel}'s _datalib_meta: {e:#}"))
        .map_or(0, |meta| meta.schema_version)
}

fn head(library: &Path, rel: &str) -> StoreAt {
    block_on(StoreAt::head(rel, &library.join(rel))).unwrap_or_else(|e| panic!("{rel}: {e:#}"))
}

/// The grid index, plain SQLite, which numbers what it holds in load order.
const GRID_INDEX: &str = "unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite";

/// The search's vectors, which the `embed` steps fill and this test leaves
/// out of both libraries ([`drop_embeds`]).
const INFERENCE_CACHE: &str = "unified_grid_and_search_index/search_index/inference_cache.sqlite";

/// The wall-clock stamps of a problem row: when this run found it, when
/// what it says last changed, and the offset of the clock that read them.
const PROBLEM_STAMPS: &[&str] = &["first_seen_at_utc", "changed_at_utc", "tz_offset"];

/// Takes out what only an `embed` writes in the grid index: neither library
/// runs one ([`drop_embeds`]), and the sample was made by a sync that did.
fn drop_marks_of_embeds(view: &mut Value) {
    for (table, columns) in [
        ("search_nodes", &["embedded"][..]),
        ("node_counts", &["own_unembedded", "unembedded"][..]),
    ] {
        let rows = view[table].as_array_mut().expect("a table's rows");
        for row in rows.iter_mut() {
            let row = row.as_object_mut().expect("a row");
            for column in columns {
                row.remove(*column).expect("an embed's column");
            }
        }
        // The view sorted them by every column.
        rows.sort_by_cached_key(Value::to_string);
    }
}

/// How the store at `rel` differs between the upgraded library and the
/// fresh one. A carried raw store is the same file in both and is not
/// compared here.
fn compare(upgraded: &Path, fresh: &Path, rel: &str, carried: &BTreeSet<String>) -> Vec<String> {
    if carried.iter().any(|k| rel.starts_with(&format!("{k}/"))) {
        return Vec::new();
    }
    if rel == GRID_INDEX {
        let view = |root: &Path| {
            let mut view = block_on(grid_index::view(&root.join(rel)))
                .unwrap_or_else(|e| panic!("read {rel}: {e:#}"));
            drop_marks_of_embeds(&mut view);
            view
        };
        return plain::differences(rel, &view(upgraded), &view(fresh));
    }
    if rel.ends_with("/blobs.sqlite") {
        let view = |root: &Path| block_on(plain::view(&root.join(rel)));
        return blobs_missing(rel, &view(upgraded), &view(fresh));
    }
    if rel.ends_with(".sqlite") {
        let view = |root: &Path| block_on(plain::view(&root.join(rel)));
        return plain::differences(rel, &view(upgraded), &view(fresh));
    }
    let (a, b) = (head(upgraded, rel), head(fresh, rel));
    let mut found: Vec<String> = block_on(content_drift(&a, &b))
        .unwrap_or_else(|e| panic!("diff {rel}: {e:#}"))
        .iter()
        .map(ToString::to_string)
        .collect();
    if a.tables.iter().any(|t| t == "problems") {
        let problems = block_on(table_drift(&a, &b, "problems", PROBLEM_STAMPS))
            .unwrap_or_else(|e| panic!("diff {rel}#problems: {e:#}"));
        found.extend(problems.map(|d| d.to_string()));
    }
    found
}

/// The blobs the fresh library holds and the upgraded one does not. It may
/// hold more: the bytes of a file since replaced stay, because the store's
/// history still names them.
fn blobs_missing(rel: &str, upgraded: &Value, fresh: &Value) -> Vec<String> {
    let held = |v: &Value| -> BTreeSet<String> {
        let blobs = v["cas_objects"].as_array().expect("a blob store's blobs");
        blobs.iter().map(ToString::to_string).collect()
    };
    held(fresh)
        .difference(&held(upgraded))
        .map(|blob| format!("{rel}: the upgraded library lacks {blob}"))
        .collect()
}

/// Each sample the BUILD names, as `<what it is>=<runfiles path>`.
fn samples() -> Vec<(String, PathBuf)> {
    let all: Vec<(String, PathBuf)> = env("SAMPLES")
        .split_whitespace()
        .map(|s| {
            let (name, rloc) = s.split_once('=').expect("<name>=<rloc>");
            (name.to_string(), runfile(rloc))
        })
        .collect();
    assert!(!all.is_empty(), "no sample library to upgrade");
    all
}

/// The sample's notes are last modified at the zip's earliest time
/// (`VAULT_MTIME` in `tests/fixtures/run_sync_pipeline.py`); an unpack
/// that read it otherwise would date every note differently from the
/// library it came from.
#[test]
fn a_zip_entry_time_is_read_as_utc() {
    let at = |y, mo, d, h, mi, s| {
        let t = zip::DateTime::from_date_and_time(y, mo, d, h, mi, s).expect("a zip time");
        zip_time(t)
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_secs()
    };
    assert_eq!(at(1980, 1, 1, 0, 0, 0), 315_532_800);
    assert_eq!(at(2000, 2, 29, 23, 59, 58), 951_868_798);
}

#[test]
fn an_upgraded_blob_store_may_hold_more_and_never_less() {
    let both = serde_json::json!({"cas_objects": [{"blake3": "a"}, {"blake3": "b"}]});
    let one = serde_json::json!({"cas_objects": [{"blake3": "a"}]});
    assert!(blobs_missing("x", &both, &one).is_empty());
    assert_eq!(blobs_missing("x", &one, &both).len(), 1);
}

/// Guards an upgrade that changes what a library holds: a rung that
/// rewrites a value otherwise than a fresh build writes it, a render store
/// climbed in place that differs from one rendered anew, a source's
/// files not read again when this build reads them otherwise, a kept
/// source losing rows; and a library a release published that this build
/// cannot open and sync.
#[test]
fn every_sample_library_upgrades_to_what_this_build_makes_afresh() {
    let mut findings = Vec::new();
    for (sample, archive) in samples() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let upgraded = unpack(&archive, &dir.path().join("upgraded"));
        let up_cache = dir.path().join("upgraded_cache");
        drop_embeds(&upgraded);
        let kept = carried_ingests(&upgraded);
        assert!(!kept.is_empty(), "{sample}: no source keeps its store");
        let kept_before: Vec<(StoreAt, u32)> = kept
            .iter()
            .map(|step| {
                let rel = format!("{step}/entities.doltlite_db");
                (head(&upgraded, &rel), ladder_height(&upgraded, &rel))
            })
            .collect();

        let first = sync(&upgraded, &up_cache);
        let failed: BTreeMap<&String, &String> = first
            .iter()
            .filter(|(_, o)| !o.starts_with("succeeded") && *o != "skipped_up_to_date")
            .collect();
        assert!(failed.is_empty(), "{sample}: the sync failed: {failed:#?}");
        // The second sync downloads again, and redoes nothing.
        let redone: BTreeMap<String, String> = sync(&upgraded, &up_cache)
            .into_iter()
            .filter(|(step, o)| {
                o != "skipped_up_to_date"
                    && !(step.ends_with("/ingest") && o == "succeeded, output unchanged")
            })
            .collect();
        assert!(
            redone.is_empty(),
            "{sample}: the second sync redid {redone:#?}"
        );

        // What a carried store held, it still holds. A rung of its ladder
        // may rename keys, which removes as many rows as it adds; what the
        // renamed rows mean is the rung's own test's to check. A rung may
        // rename a table, which holds every payload it held.
        for (before, height) in &kept_before {
            let after = head(&upgraded, &before.name);
            let climbed = ladder_height(&upgraded, &before.name) > *height;
            for drift in block_on(content_drift(before, &after)).expect("diff a kept store") {
                match drift {
                    Drift::Rows { removed: 0, .. } | Drift::New { .. } => {}
                    Drift::Rows {
                        added,
                        removed,
                        modified: 0,
                        ..
                    } if climbed && added == removed => {}
                    Drift::Gone { ref table, .. } if climbed && renamed(before, &after, table) => {}
                    lost => findings.push(format!("{sample}: the upgrade lost rows: {lost}")),
                }
            }
        }

        // The same library made from nothing by this build: a new folder
        // holding only the config, the inputs and the carried raw stores.
        let fresh = dir.path().join("fresh");
        std::fs::create_dir_all(&fresh).expect("make the fresh library");
        std::fs::copy(upgraded.join("config.toml"), fresh.join("config.toml"))
            .expect("copy the config");
        cp_r(&upgraded.join("inputs"), &fresh.join("inputs"));
        for step in &kept {
            std::fs::create_dir_all(fresh.join(step).parent().expect("a group"))
                .expect("make the group's folder");
            cp_r(&upgraded.join(step), &fresh.join(step));
        }
        let fresh_cache = dir.path().join("fresh_cache");
        let made = sync(&fresh, &fresh_cache);
        let failed: BTreeMap<&String, &String> = made
            .iter()
            .filter(|(_, o)| !o.starts_with("succeeded"))
            .collect();
        assert!(
            failed.is_empty(),
            "{sample}: the fresh sync failed: {failed:#?}"
        );

        let (ours, theirs) = (stores(&upgraded), stores(&fresh));
        for rel in ours.symmetric_difference(&theirs) {
            findings.push(format!("{sample}: {rel} is in only one of the two"));
        }
        for rel in ours.intersection(&theirs) {
            findings.extend(
                compare(&upgraded, &fresh, rel, &kept)
                    .into_iter()
                    .map(|f| format!("{sample}: {f}")),
            );
        }
    }
    assert!(
        findings.is_empty(),
        "an upgraded library differs from one this build makes afresh:\n{}",
        findings.join("\n")
    );
}
