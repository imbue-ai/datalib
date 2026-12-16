//! A `datalib_curated/` laid over a data root, and the checks that it
//! fits: the TNG fixture's stores, made afresh or frozen at a release, and
//! the live bake's share every step (README.md beside this file).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use datalib_store_dump::Keep;
use serde_json::{json, Value};

/// The curated stores, by their path under a data root.
fn stores(data_root: &Path) -> Vec<PathBuf> {
    vec![
        datalib_contacts::store_path(data_root),
        datalib_annotations::store_path(data_root),
        datalib_problem_mutes::store_path(data_root),
        datalib_home::store_path(data_root),
    ]
}

/// Tables a store may leave empty, by its app's folder under
/// `datalib_curated/`, and why: nothing the app offers writes a row there.
const MAY_BE_EMPTY: &[(&str, &str, &str)] = &[(
    "datalib_contacts",
    "labels",
    "labels are the Annotations app's; a later rung drops this table",
)];

/// Muted findings that are no problem now, with why: a release before
/// 0.64 counted what it called `info` as a row to mute, and no node is
/// filed for one. Only the frozen sets hold them.
const MUTES_OF_NO_PROBLEM: &[(&str, &str)] = &[(
    "00000000-0000-84bb-9b2e-38f5aaa4f904",
    "slack: a message holds a call block, which is not shown",
)];

/// The `_datalib_meta` keys naming the build that last opened a store,
/// which move with every build and are no change to the store.
const BUILD_KEYS: &[&str] = &["datalib_version", "git_hash", "doltlite_version"];

const REDACTED: &str = "[redacted]";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime for the curated stores")
}

/// The stores of a checked-in `datalib_curated/` into the root, where a
/// person's own is when a new build first opens their library. A store an
/// older build did not have is not there, as it would not be in theirs.
pub fn copy_in(src: &Path, data_root: &Path) {
    assert!(
        src.is_dir(),
        "no {}: the curated stores laid over this root are checked in there \
         (datalib/backend/curated_overlay/README.md)",
        src.display()
    );
    let dst = data_root.join(datalib_runtime::layout::CURATED_DIR);
    for entry in walkdir::WalkDir::new(src) {
        let entry = entry.expect("walk the checked-in curated stores");
        let rel = entry.path().strip_prefix(src).expect("under src");
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(dst.join(rel)).expect("make a curated dir");
        } else if entry.path().extension().is_some_and(|e| e == "doltlite_db") {
            std::fs::copy(entry.path(), dst.join(rel)).expect("copy a curated store");
            let mut perms = std::fs::metadata(dst.join(rel)).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(dst.join(rel), perms).expect("make the copy writable");
        }
    }
    let known = stores(data_root);
    let unknown: Vec<String> = walkdir::WalkDir::new(&dst)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file() && !known.contains(&e.path().to_path_buf()))
        .map(|e| e.path().display().to_string())
        .collect();
    assert!(
        unknown.is_empty(),
        "curated stores this crate does not know: {unknown:?}. Add each to \
         `stores`, so it is opened and checked"
    );
}

/// Every curated store the app has is in the root. What makes a root's
/// stores afresh (`curate_tng.py`) must make each, with a row in each
/// table, so the set frozen at the next release has them.
pub fn assert_every_store_is_there(data_root: &Path) {
    let missing: Vec<String> = stores(data_root)
        .into_iter()
        .filter(|p| !p.is_file())
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        missing.is_empty(),
        "no store at {missing:?}: make one through its app's routes \
         (tests/fixtures/curated/curate_tng.py)"
    );
}

/// Each store opened as its one writer opens it at launch, which runs
/// its migrations up to this build's shape: the contacts applet's and
/// the Annotations applet's `Store::open`, and the index applet's opens
/// of the mutes
/// (`applets/src/unified_grid_and_search_index/mutes.rs`) and of Home
/// (`home.rs` there).
pub fn open_as_owners(data_root: &Path) {
    runtime().block_on(async {
        let contacts = datalib_contacts::Store::open(&datalib_contacts::store_path(data_root))
            .await
            .expect("the contacts applet's open of the checked-in contacts store");
        contacts.close().await;
        let annotations = datalib_annotations::Store::open(data_root)
            .await
            .expect("the Annotations applet's open of the checked-in Annotations store");
        annotations.close().await;
        let mutes = datalib_etl::doltlite_raw::open_curated(
            &datalib_problem_mutes::store_path(data_root),
            datalib_problem_mutes::DDL,
            datalib_store_meta::StoreKind::ProblemMutes,
            datalib_problem_mutes::LADDER,
        )
        .await
        .expect("the index applet's open of the checked-in mutes store");
        mutes.close().await;
        let home = datalib_home::Store::open(&datalib_home::store_path(data_root))
            .await
            .expect("the index applet's open of the checked-in Home store");
        home.close().await;
    });
}

fn raw_dump(path: &Path) -> Value {
    runtime().block_on(datalib_store_dump::dump(path, |_| Keep::Rows))
}

fn rows<'a>(dump: &'a Value, table: &str) -> &'a [Value] {
    dump.get(table)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

/// A table with no row cannot show a missing rung: an open rebuilds an
/// empty table whatever shape it is in. Checks the stores the root has.
pub fn assert_every_table_has_a_row(data_root: &Path) {
    let mut empty = Vec::new();
    for path in stores(data_root).into_iter().filter(|p| p.is_file()) {
        let app = app_dir(&path);
        let dump = raw_dump(&path);
        for (table, table_rows) in dump.as_object().into_iter().flatten() {
            let allowed = MAY_BE_EMPTY.iter().any(|(a, t, _)| *a == app && t == table);
            if table_rows.as_array().is_some_and(Vec::is_empty) && !allowed {
                empty.push(format!("{}#{table}", path.display()));
            }
        }
    }
    assert!(
        empty.is_empty(),
        "curated tables with no row: {empty:?}. Make one through the app's \
         routes (tests/fixtures/curated/curate_tng.py), or say in MAY_BE_EMPTY \
         why nothing can"
    );
}

/// The folder under `datalib_curated/` a store's app keeps it in.
fn app_dir(store: &Path) -> &str {
    store
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .expect("a curated store's app dir")
}

/// The shape each store the root has is in, as its `_datalib_meta` records
/// it (the build that last opened it left out), by its app's folder.
pub fn shapes(data_root: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    stores(data_root)
        .into_iter()
        .filter(|p| p.is_file())
        .map(|p| {
            let meta = rows(&raw_dump(&p), "_datalib_meta")
                .iter()
                .filter_map(|r| Some((r["key"].as_str()?, r["value"].as_str()?)))
                .filter(|(k, _)| !BUILD_KEYS.contains(k))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            (app_dir(&p).to_string(), meta)
        })
        .collect()
}

/// A store's rows with the build that last opened it left out, keyed by
/// its path under `datalib_curated/`. The build's rows go whole, not just
/// their values: a build that names no commit (a test binary) deletes the
/// `git_hash` row that a shipped binary then writes back.
fn without_build(mut dump: Value, redact: bool) -> Value {
    if let Some(Value::Array(meta)) = dump.get_mut("_datalib_meta") {
        meta.retain(|r| !BUILD_KEYS.contains(&r["key"].as_str().unwrap_or_default()));
        for r in meta.iter_mut() {
            let Value::Object(m) = r else { continue };
            for k in ["written_at_utc", "tz_offset"] {
                match redact {
                    true => m.insert(k.into(), REDACTED.into()),
                    false => m.remove(k),
                };
            }
        }
    }
    dump
}

/// Every curated store's rows, for a snapshot and for comparing one point
/// of a run with another; the build that last opened each is redacted.
/// Stores made afresh each run take `Named::dumps` instead.
pub fn dumps(data_root: &Path) -> BTreeMap<String, Value> {
    let curated = data_root.join(datalib_runtime::layout::CURATED_DIR);
    stores(data_root)
        .iter()
        .map(|p| {
            let rel = p.strip_prefix(&curated).expect("under datalib_curated");
            (rel.display().to_string(), without_build(raw_dump(p), true))
        })
        .collect()
}

/// The Library tree with every level opened, as the app opens it, by the
/// shipped binary: the sources' places with what each holds (each item
/// named, or `counted` by kind), and the folders, links and labels these
/// stores lay over them.
pub fn library_tree(applet: &Path, data_root: &Path, counted: bool) -> String {
    let mut cmd = Command::new(applet);
    cmd.arg("tree").arg(data_root);
    if counted {
        cmd.arg("--counted");
    }
    let out = cmd.output().expect("run datalib-applet tree");
    assert!(
        out.status.success(),
        "datalib-applet tree failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = String::from_utf8(out.stdout).expect("the tree is UTF-8");
    assert!(!tree.contains("(no row)"), "an item with no row:\n{tree}");
    tree
}

/// One search, as the app's search box answers it, by the shipped binary:
/// each row's uuid and source.
fn search(applet: &Path, data_root: &Path, q: &str) -> Vec<(String, String)> {
    found(applet, data_root, q)
        .iter()
        .map(|r| (text(r, "uuid"), text(r, "source_id")))
        .collect()
}

fn text(row: &Value, key: &str) -> String {
    row[key].as_str().unwrap_or_default().to_string()
}

fn found(applet: &Path, data_root: &Path, q: &str) -> Vec<Value> {
    let out = Command::new(applet)
        .arg("search")
        .arg(data_root)
        .arg(q)
        .args(["--limit", "1000000"])
        .output()
        .expect("run datalib-applet search");
    assert!(
        out.status.success(),
        "datalib-applet search {q:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let answer: Value = serde_json::from_slice(&out.stdout).expect("search answers JSON");
    assert!(
        answer.get("refused").is_none_or(Value::is_null)
            && answer["query_echo"]["search_error"].is_null(),
        "search {q:?} was not answered: {answer}"
    );
    let found = answer["rows"].as_array().expect("rows").clone();
    assert_eq!(
        Some(found.len() as u64),
        answer["total"].as_u64(),
        "search {q:?} answered one page of several"
    );
    found
}

fn uuids(found: &[(String, String)]) -> BTreeSet<&str> {
    found.iter().map(|(u, _)| u.as_str()).collect()
}

fn sources(found: &[(String, String)]) -> Value {
    let set: BTreeSet<&str> = found.iter().map(|(_, s)| s.as_str()).collect();
    json!(set)
}

/// What the curated stores come to over this root's data, as the app's
/// search answers: for each contact, the sources each of its handles and
/// the contact itself reach; for `from:me`, the same per handle of the
/// contact marked as you; for each label a person filed something under,
/// the sources `label:` reaches; for each mute, the problem it mutes; for
/// each link under *Home*, what it names.
///
/// Fails on a handle no document has, a merged-away contact that finds
/// other rows than its survivor, a group that misses a member's rows, a
/// `from:me` that misses a row from a handle of the contact marked as
/// you, a label with something filed under it that `label:` finds nothing
/// for, a mute that names no problem or that the counts still count, and
/// a link to a node, a source, a contact or a label this root does not
/// have.
pub fn overlay(applet: &Path, data_root: &Path) -> Value {
    let store = raw_dump(&datalib_contacts::store_path(data_root));
    let s = |row: &Value, k: &str| row[k].as_str().map(str::to_string);
    let names: BTreeMap<String, String> = rows(&store, "contacts")
        .iter()
        .filter_map(|c| Some((s(c, "contact_id")?, s(c, "name")?)))
        .collect();
    let handles_of = |id: &str| -> Vec<String> {
        rows(&store, "handles")
            .iter()
            .filter(|h| h["contact_id"].as_str() == Some(id))
            .filter_map(|h| s(h, "handle"))
            .collect()
    };
    let find = |q: &str| search(applet, data_root, q);

    let mut failures = Vec::new();
    let mut found_for: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut contacts = BTreeMap::new();
    for c in rows(&store, "contacts") {
        let (Some(id), Some(name)) = (s(c, "contact_id"), s(c, "name")) else {
            continue;
        };
        let label = name.clone();
        let found = find(&format!("with:contact:{id}"));
        if let Some(into) = s(c, "merged_into") {
            contacts.insert(label, json!(format!("merged into {}", names[&into])));
            found_for.insert(id, found);
            continue;
        }
        if found.is_empty() {
            failures.push(format!("{name:?} (contact:{id}) finds nothing"));
        }
        let mut entry = BTreeMap::new();
        for h in handles_of(&id) {
            assert!(
                !h.contains(char::is_whitespace),
                "{h:?}: a search term cannot hold a space"
            );
            let by_handle = find(&format!("with:{h}"));
            if !by_handle.is_empty() {
                entry.insert(h, sources(&by_handle));
                continue;
            }
            // A handle only an address book or a member list holds is on
            // no row, and still fits: the person card shows that record.
            let records = record_sources(data_root, &h);
            if records.is_empty() {
                failures.push(format!(
                    "{name:?}'s {h} is in no document and on no source's record \
                     of a person: if the data moved, link another"
                ));
            }
            entry.insert(h, json!({ "only on the records of": records }));
        }
        entry.insert(format!("contact:{name}"), sources(&found));
        contacts.insert(label, json!(entry));
        found_for.insert(id, found);
    }
    for c in rows(&store, "contacts") {
        let (Some(id), Some(into)) = (s(c, "contact_id"), s(c, "merged_into")) else {
            continue;
        };
        if uuids(&found_for[&id]) != uuids(&found_for[&into]) {
            failures.push(format!(
                "{:?}, merged into {:?}, finds other rows than it",
                names[&id], names[&into]
            ));
        }
    }
    let me = find("from:me");
    let mut from_me = BTreeMap::new();
    for m in rows(&store, "me") {
        let Some(id) = s(m, "contact_id") else {
            continue;
        };
        for h in handles_of(&id) {
            let from_h = find(&format!("from:{h}"));
            if !uuids(&from_h).is_subset(&uuids(&me)) {
                failures.push(format!("from:me misses rows that from:{h} finds"));
            }
            from_me.insert(format!("from:{h}"), sources(&from_h));
        }
    }
    from_me.insert("from:me".to_string(), sources(&me));

    let annotations = annotations_overlay(data_root, &find, &mut failures);
    let said = said_overlay(data_root, &find, &mut failures);
    let mutes = mutes_overlay(applet, data_root, &mut failures);
    let home = home_overlay(data_root, &mut failures);
    assert!(
        failures.is_empty(),
        "the curated stores do not fit this root's data:\n  {}",
        failures.join("\n  ")
    );
    json!({
        "contacts": contacts,
        "me": from_me,
        "annotations": annotations,
        "said": said,
        "mutes": mutes,
        "home": home,
    })
}

/// Each label a person filed something under finds it with `label:`, as
/// the search answers: the sources it reaches, by the label's path. A
/// label with a role (`real`) says something else, and is answered by how
/// many it files in and out.
fn annotations_overlay(
    data_root: &Path,
    find: &dyn Fn(&str) -> Vec<(String, String)>,
    failures: &mut Vec<String>,
) -> BTreeMap<String, Value> {
    let labels = runtime().block_on(async {
        let reader = datalib_annotations::read::AnnotationsReader::open(data_root)
            .await
            .expect("open the Annotations store to read")
            .expect("the Annotations store is checked in");
        let labels = reader.labels().await.expect("read the labels");
        reader.close().await;
        labels
    });
    let store = raw_dump(&datalib_annotations::store_path(data_root));
    let mut out = BTreeMap::new();
    for l in &labels {
        let path = l.path.join(" \u{203a} ");
        if l.role.is_some() {
            let count = |v: i64| {
                rows(&store, "annotations")
                    .iter()
                    .filter(|a| {
                        a["label_uuid"].as_str() == Some(l.label_uuid.as_str())
                            && a["value"].as_i64() == Some(v)
                    })
                    .count()
            };
            out.insert(path, json!({ "in": count(1), "out": count(0) }));
            continue;
        }
        if l.filed == 0 {
            continue;
        }
        let found = find(&format!("label:\"{}\"", l.name));
        if found.is_empty() {
            failures.push(format!(
                "the label {path:?} has {} filed under it, and label: finds nothing",
                l.filed
            ));
        }
        out.insert(path, sources(&found));
    }
    out
}

/// Each rating, pick and comment a person made, or said Yes to, finds
/// what it is about with the key a person types for it (`rating:5`,
/// `pick:up`, `comment:"…"`), as the search answers: the sources it
/// reaches, by that key. A reply is about a comment, which no search row
/// is, and is left out.
fn said_overlay(
    data_root: &Path,
    find: &dyn Fn(&str) -> Vec<(String, String)>,
    failures: &mut Vec<String>,
) -> BTreeMap<String, Value> {
    let store = raw_dump(&datalib_annotations::store_path(data_root));
    let keys: BTreeSet<String> = rows(&store, "annotations")
        .iter()
        .filter(|a| a["decided_how"] == "manual" || !a["reviewed_at_utc"].is_null())
        .filter(|a| {
            !a["target"]
                .as_str()
                .unwrap_or_default()
                .starts_with("datalib:annotation/")
        })
        .filter_map(|a| match (a["kind"].as_str()?, &a["value"], &a["text"]) {
            ("rating", Value::Number(n), _) => Some(format!("rating:{n}")),
            ("pick", Value::Number(n), _) => Some(format!(
                "pick:{}",
                if n.as_i64()? > 0 { "up" } else { "down" }
            )),
            ("comment", _, Value::String(t)) => Some(format!("comment:{t:?}")),
            _ => None,
        })
        .collect();
    let mut out = BTreeMap::new();
    for key in keys {
        let found = find(&key);
        if found.is_empty() {
            failures.push(format!(
                "{key} finds nothing, and a person said it of something"
            ));
        }
        out.insert(key, sources(&found));
    }
    out
}

/// The sources whose records of a person, in the grid index, hold `handle`.
fn record_sources(data_root: &Path, handle: &str) -> Vec<String> {
    let db =
        data_root.join("unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite");
    runtime().block_on(async {
        let pool = datalib_store_dump::open_readonly(&db).await;
        let found = datalib_sql::test_sql!(
            "SELECT DISTINCT r.source_id FROM contact_record_handles h \
             JOIN contact_records r USING (record_id) WHERE h.handle = ? ORDER BY 1"
        )
        .query_scalar()
        .bind(handle)
        .fetch_all(&pool)
        .await
        .expect("read the index's records of people");
        pool.close().await;
        found
    })
}

/// Each mute names a problem this root has, and no search for the ones
/// not muted, which every count is, finds it.
fn mutes_overlay(
    applet: &Path,
    data_root: &Path,
    failures: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let store = raw_dump(&datalib_problem_mutes::store_path(data_root));
    let muted: BTreeSet<String> = rows(&store, "mutes")
        .iter()
        .filter_map(|m| m["node_uuid"].as_str().map(str::to_string))
        .collect();
    let out: BTreeMap<String, String> = found(applet, data_root, "kind:Problem muted:yes")
        .iter()
        .map(|r| {
            let said = format!(
                "{} {} {}: {}",
                text(r, "source_id"),
                text(r, "severity"),
                text(r, "code"),
                text(r, "name")
            );
            (text(r, "uuid"), said)
        })
        .collect();
    for id in &muted {
        let known = MUTES_OF_NO_PROBLEM.iter().any(|(node, _)| node == id);
        if !out.contains_key(id) && !known {
            failures.push(format!(
                "the mute of {id} names no problem this root has: the data changed, \
                 or what problem_node_id mints it from moved"
            ));
        }
    }
    let counted = search(applet, data_root, "kind:Problem muted:no");
    for (id, _) in counted.iter().filter(|(id, _)| muted.contains(id)) {
        failures.push(format!(
            "`muted:no`, which every count searches, still finds {id}, which is muted"
        ));
    }
    out
}

/// Each link under *Home* names what this root has: a node (a place, a
/// document) or a photo the index holds by its uuid, a source's group (or
/// a step of one) its config has and the index holds rows of, an applet
/// its config runs, a contact the
/// contacts store holds, or a label the Annotations store holds. A handle is kept in no one place, so a
/// link to one is taken as it is.
/// A place's uuid is minted from upstream ids, so a link made on one
/// render finds the place on every later one. Answers each link by its
/// name, with what it names.
fn home_overlay(data_root: &Path, failures: &mut Vec<String>) -> BTreeMap<String, String> {
    let store = raw_dump(&datalib_home::store_path(data_root));
    let contacts = raw_dump(&datalib_contacts::store_path(data_root));
    let contact_names: BTreeMap<&str, &str> = rows(&contacts, "contacts")
        .iter()
        .filter_map(|c| Some((c["contact_id"].as_str()?, c["name"].as_str()?)))
        .collect();
    let db =
        data_root.join("unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite");
    let applets = config_ids(data_root, "applets");
    let groups = config_nodes(data_root, "groups", datalib_uri::library::group_uuid);
    let steps = config_nodes(data_root, "steps", datalib_uri::library::step_uuid);
    let mut out = BTreeMap::new();
    runtime().block_on(async {
        let labels = annotation_labels(data_root).await;
        let pool = datalib_store_dump::open_readonly(&db).await;
        for e in rows(&store, "entries") {
            let (Some(name), Some(target)) = (e["name"].as_str(), e["target"].as_str()) else {
                continue;
            };
            let source = |id: String| async {
                datalib_sql::test_sql!(
                    "SELECT 'the source ' || source_id FROM datalib_nodes WHERE source_id = ? LIMIT 1"
                )
                .query_scalar::<String>()
                .bind(id)
                .fetch_optional(&pool)
                .await
                .expect("read the index's rows")
            };
            let found = match datalib_uri::Name::parse(target) {
                None => None,
                Some(datalib_uri::Name::Applet { id }) => {
                    applets.contains(&id).then(|| format!("the applet {id}"))
                }
                Some(datalib_uri::Name::Node { id }) if groups.contains_key(&id) => {
                    source(groups[&id].clone()).await
                }
                Some(datalib_uri::Name::Node { id }) if steps.contains_key(&id) => {
                    let step = &steps[&id];
                    let group = step.split('/').next().unwrap_or_default().to_string();
                    source(group).await.map(|s| format!("{s}'s step {step}"))
                }
                Some(datalib_uri::Name::Photo { id }) => datalib_sql::test_sql!(
                    "SELECT source_id || ' ' || kind FROM datalib_nodes WHERE uuid = ?"
                )
                .query_scalar::<String>()
                .bind(&id)
                .fetch_optional(&pool)
                .await
                .expect("read the index's rows"),
                Some(datalib_uri::Name::Contact { id }) => contact_names
                    .get(id.as_str())
                    .map(|name| format!("the contact {name}")),
                Some(datalib_uri::Name::Handle(handle)) => {
                    Some(format!("the handle {}", handle.as_str()))
                }
                Some(datalib_uri::Name::Annotation { id }) => Some(format!("the annotation {id}")),
                Some(datalib_uri::Name::File { path }) => Some(format!("the file {path}")),
                Some(datalib_uri::Name::Node { id }) if labels.contains_key(&id) => {
                    Some(format!("the label {}", labels[&id]))
                }
                Some(datalib_uri::Name::Node { id }) => {
                    datalib_sql::test_sql!(
                        "SELECT source_id || ' ' || kind || ' ' || coalesce(name, '') \
                     FROM datalib_nodes WHERE uuid = ?"
                    )
                    .query_scalar::<String>()
                    .bind(&id)
                    .fetch_optional(&pool)
                    .await
                    .expect("read the index's nodes")
                }
            };
            match found {
                Some(what) => {
                    out.insert(name.to_string(), what);
                }
                None => failures.push(format!(
                    "the link {name:?} names {target}, which this root does not have: \
                     the data changed, or the uuid it was minted from moved"
                )),
            }
        }
        pool.close().await;
    });
    out
}

/// Each `[[groups]]` or `[[steps]]` entry of `data_root`'s config, by its
/// node's uuid.
fn config_nodes(
    data_root: &Path,
    table: &str,
    uuid: fn(&str) -> String,
) -> BTreeMap<String, String> {
    config_ids(data_root, table)
        .into_iter()
        .map(|id| (uuid(&id), id))
        .collect()
}

/// The ids of the entries of one table of `data_root`'s config:
/// `applets`, `groups` or `steps`.
fn config_ids(data_root: &Path, table: &str) -> BTreeSet<String> {
    let text = std::fs::read_to_string(data_root.join("config.toml")).expect("read the config");
    let config: toml::Value = toml::from_str(&text).expect("the config is TOML");
    config
        .get(table)
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|a| a.get("id").and_then(toml::Value::as_str))
        .map(str::to_string)
        .collect()
}

/// Each label the Annotations store places in the tree, by its uuid, as
/// its path.
async fn annotation_labels(data_root: &Path) -> BTreeMap<String, String> {
    let Some(reader) = datalib_annotations::read::AnnotationsReader::open(data_root)
        .await
        .expect("open the Annotations store to read")
    else {
        return BTreeMap::new();
    };
    let labels = reader.labels().await.expect("read the labels");
    reader.close().await;
    labels
        .into_iter()
        .map(|l| (l.label_uuid, l.path.join(" \u{203a} ")))
        .collect()
}

/// Each store this build changed (a migration run, a table added) or
/// made (an app's first open of a store nobody checked in), with where it is
/// checked in: `(the root's copy, the checked-in file)`.
pub fn changed_by_this_build(data_root: &Path, src: &Path) -> Vec<(PathBuf, PathBuf)> {
    let curated = data_root.join(datalib_runtime::layout::CURATED_DIR);
    stores(data_root)
        .into_iter()
        .filter(|path| path.is_file())
        .filter_map(|path| {
            let checked_in = src.join(path.strip_prefix(&curated).expect("under datalib_curated"));
            if !checked_in.exists() {
                return Some((path, checked_in));
            }
            // Read a copy: an open leaves a lock file beside the store, and
            // the checked-in one may be a link into the source tree.
            let tmp = tempfile::tempdir().expect("tempdir");
            let copy = tmp.path().join(checked_in.file_name().expect("a file"));
            std::fs::copy(&checked_in, &copy).expect("copy the checked-in store");
            let same =
                without_build(raw_dump(&path), false) == without_build(raw_dump(&copy), false);
            (!same).then_some((path, checked_in))
        })
        .collect()
}

/// What each uuid in a root's curated stores is, by name, so that every
/// one a run mints at random (a v4) is named: a contact by its name, a label by its path, a link or a
/// folder under *Home* by its path, an annotation by its kind and what it
/// is about. Stores made afresh each run differ in nothing else but the
/// times and commits they stamp, so a snapshot named through this moves
/// only when what they hold does.
pub struct Named(BTreeMap<String, String>);

const STAMP_COLUMNS: &[&str] = &["tz_offset", "commit_hash"];

impl Named {
    pub fn of(data_root: &Path) -> Self {
        let contacts = raw_dump(&datalib_contacts::store_path(data_root));
        let annotations = raw_dump(&datalib_annotations::store_path(data_root));
        let home = raw_dump(&datalib_home::store_path(data_root));
        let s = |row: &Value, k: &str| row[k].as_str().unwrap_or_default().to_string();
        let mut names = BTreeMap::new();
        for c in rows(&contacts, "contacts") {
            names.insert(s(c, "contact_id"), format!("contact {}", s(c, "name")));
        }
        let path_of = |table: &[Value], id_col: &str, parent_col: &str, mut id: String| {
            let mut path = Vec::new();
            while let Some(row) = table.iter().find(|r| r[id_col].as_str() == Some(&id)) {
                path.push(s(row, "name"));
                id = s(row, parent_col);
            }
            path.reverse();
            path.join(" \u{203a} ")
        };
        let labels = rows(&annotations, "labels");
        for l in labels {
            let id = s(l, "label_uuid");
            let path = path_of(labels, "label_uuid", "parent_uuid", id.clone());
            names.insert(id, format!("label {path}"));
        }
        let entries = rows(&home, "entries");
        for e in entries {
            let id = s(e, "uuid");
            let path = path_of(entries, "uuid", "parent_uuid", id.clone());
            names.insert(id, format!("Home {path}"));
        }
        let mut named = Named(names);
        // A reply is named after the comment it answers, so a comment is
        // named first; each pass names what it can.
        let mut left: Vec<&Value> = rows(&annotations, "annotations").iter().collect();
        while !left.is_empty() {
            let mut by_name: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
            let mut waiting = Vec::new();
            for a in left {
                let target = s(a, "target");
                if !named.unnamed(&target).is_empty() {
                    waiting.push(a);
                    continue;
                }
                let label = match a["label_uuid"].as_str() {
                    Some(l) => format!(" in {}", named.text(l)),
                    None => String::new(),
                };
                let name = format!("{}{label} on {}", s(a, "kind"), named.text(&target));
                let mut row = a.clone();
                row["annotation_uuid"] = Value::Null;
                let content = named.apply(&row).to_string();
                by_name
                    .entry(name)
                    .or_default()
                    .push((content, s(a, "annotation_uuid")));
            }
            assert!(
                by_name.values().map(Vec::len).sum::<usize>() > 0,
                "annotations about annotations that are not there: {waiting:?}"
            );
            for (name, mut same) in by_name {
                same.sort();
                let numbered = same.len() > 1;
                for (i, (_, id)) in same.into_iter().enumerate() {
                    let name = match numbered {
                        true => format!("{name} #{}", i + 1),
                        false => name.clone(),
                    };
                    named.0.insert(id, name);
                }
            }
            left = waiting;
        }
        named
    }

    /// Every v4 uuid in `s` that has no name.
    fn unnamed<'a>(&self, s: &'a str) -> Vec<&'a str> {
        uuids_in(s)
            .into_iter()
            .filter(|u| is_v4(u) && !self.0.contains_key(*u))
            .collect()
    }

    /// `s` with each uuid that has a name replaced by `[its name]`.
    pub fn text(&self, s: &str) -> String {
        let mut out = s.to_string();
        for u in uuids_in(s) {
            match self.0.get(u) {
                Some(name) => out = out.replace(u, &format!("[{name}]")),
                None => assert!(
                    !is_v4(u),
                    "{u}, in {s:?}, is a random uuid this crate cannot name: name what \
                     it belongs to in `Named::of`"
                ),
            }
        }
        out
    }

    /// `v` with each v4 uuid named and each time or commit stamped redacted.
    pub fn apply(&self, v: &Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.text(s)),
            Value::Array(a) => Value::Array(a.iter().map(|x| self.apply(x)).collect()),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, x)| {
                        let stamp = k.ends_with("_at_utc") || STAMP_COLUMNS.contains(&k.as_str());
                        let x = match stamp && !x.is_null() {
                            true => REDACTED.into(),
                            false => self.apply(x),
                        };
                        (self.text(k), x)
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// `dumps`, named, each table's rows in the order of their text.
    pub fn dumps(&self, data_root: &Path) -> BTreeMap<String, Value> {
        dumps(data_root)
            .into_iter()
            .map(|(store, dump)| {
                let Value::Object(tables) = self.apply(&dump) else {
                    panic!("a dump is an object of tables")
                };
                let tables = tables
                    .into_iter()
                    .map(|(t, mut table_rows)| {
                        if let Value::Array(r) = &mut table_rows {
                            r.sort_by_key(Value::to_string);
                        }
                        (t, table_rows)
                    })
                    .collect();
                (store, Value::Object(tables))
            })
            .collect()
    }
}

/// Version 4, the random kind.
fn is_v4(uuid: &str) -> bool {
    uuid.as_bytes()[14] == b'4'
}

/// Every uuid in `s`, written with dashes.
fn uuids_in(s: &str) -> Vec<&str> {
    const DASHES: [usize; 4] = [8, 13, 18, 23];
    let b = s.as_bytes();
    let is_uuid = |w: &[u8]| {
        w.iter()
            .enumerate()
            .all(|(i, c)| match DASHES.contains(&i) {
                true => *c == b'-',
                false => c.is_ascii_hexdigit(),
            })
    };
    let mut found = Vec::new();
    let mut i = 0;
    while i + 36 <= b.len() {
        if is_uuid(&b[i..i + 36]) {
            found.push(&s[i..i + 36]);
            i += 36;
        } else {
            i += 1;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Annotations app made its store on its first open, from the
    /// contacts store's labels, and the bake panicked on the checked-in
    /// copy it does not have instead of writing the new store back.
    #[test]
    fn a_store_this_build_made_is_written_back_beside_the_others() {
        let (root, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let made = datalib_annotations::store_path(root.path());
        std::fs::create_dir_all(made.parent().unwrap()).unwrap();
        std::fs::write(&made, b"a store").unwrap();

        let curated = root.path().join(datalib_runtime::layout::CURATED_DIR);
        assert_eq!(
            changed_by_this_build(root.path(), src.path()),
            [(
                made.clone(),
                src.path().join(made.strip_prefix(&curated).unwrap())
            )],
            "the new store, and none of those the root does not have"
        );
    }
}
