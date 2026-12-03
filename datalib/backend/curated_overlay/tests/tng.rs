//! The TNG fixture's curated stores laid over the TNG root and checked to
//! fit: the ones this build's routes make (`//tests/fixtures/curated:tng`),
//! and each set a release left, frozen under `tests/fixtures/curated/shapes/`,
//! brought to this build's shape.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

fn runfile(rloc: &str) -> PathBuf {
    let r = runfiles::Runfiles::create().expect("runfiles");
    runfiles::rlocation!(r, rloc).unwrap_or_else(|| panic!("no runfile {rloc}"))
}

fn env(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| panic!("{var} is set by the BUILD"))
}

/// The TNG root under `dir`, with the contacts and Annotations apps, which
/// the shared TNG library runs neither of, so the e2e suite can show a
/// library without them; the Annotations app places its labels in the
/// Library tree.
fn tng_root(dir: &Path) -> PathBuf {
    let root = dir.join("data");
    let made = Command::new(runfile(&env("MATERIALIZE_RLOC")))
        .arg(&root)
        .output()
        .expect("run materialize_tng_root");
    assert!(
        made.status.success(),
        "materialize_tng_root failed: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let mut config = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join("config.toml"))
        .expect("open the TNG config");
    std::io::Write::write_all(
        &mut config,
        b"\n[[applets]]\nid = \"datalib_contacts\"\ncommand = \"datalib-applet datalib_contacts\"\n\
          \n[[applets]]\nid = \"datalib_annotations\"\ncommand = \"datalib-applet datalib_annotations\"\n",
    )
    .expect("add the contacts and Annotations apps to the TNG config");
    root
}

fn applet() -> PathBuf {
    runfile(&env("APPLET_RLOC"))
}

/// The stores this build's routes make, unpacked into `root`.
fn lay_made(root: &Path) {
    let unpacked = Command::new("tar")
        .arg("-xf")
        .arg(runfile(&env("CURATED_TAR_RLOC")))
        .arg("-C")
        .arg(root)
        .status()
        .expect("run tar");
    assert!(unpacked.success(), "unpack the curated stores");
}

/// Each frozen set's `datalib_curated/`, by the release that left it,
/// oldest first.
fn frozen() -> BTreeMap<Version, PathBuf> {
    let mut sets = BTreeMap::new();
    for rloc in env("SHAPES_RLOCS").split_whitespace() {
        let (_, rest) = rloc
            .split_once("/shapes/")
            .unwrap_or_else(|| panic!("{rloc} is not under shapes/"));
        let release = rest.split('/').next().expect("a release folder");
        let file = runfile(rloc);
        let dir = file
            .ancestors()
            .find(|a| a.file_name().is_some_and(|n| n == "datalib_curated"))
            .expect("under datalib_curated/")
            .to_path_buf();
        sets.insert(Version::parse(release), dir);
    }
    assert!(!sets.is_empty(), "no frozen shapes in the runfiles");
    sets
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Version(Vec<u32>, String);

impl Version {
    fn parse(s: &str) -> Self {
        let parts = s
            .split('.')
            .map(|p| p.parse().ok())
            .collect::<Option<Vec<u32>>>();
        Version(
            parts.unwrap_or_else(|| panic!("shapes/{s}: name a set by its release, X.Y.Z")),
            s.to_string(),
        )
    }
}

/// Guards what `curate_tng.py` makes through this build's routes: every
/// store and table it should write, a link to a handle the corpus does not
/// have, a label, a star, a thumb or a comment the search does not find,
/// a mute of a problem the corpus does not have, a link under Home to
/// nothing.
#[test]
fn the_curated_stores_this_build_makes_fit_the_tng_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tng_root(tmp.path());
    lay_made(&root);
    datalib_curated_overlay::assert_every_store_is_there(&root);
    datalib_curated_overlay::open_as_owners(&root);
    datalib_curated_overlay::assert_every_table_has_a_row(&root);
    let named = datalib_curated_overlay::Named::of(&root);
    let overlay = datalib_curated_overlay::overlay(&applet(), &root);
    for (store, dump) in named.dumps(&root) {
        let name = Path::new(&store)
            .parent()
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .expect("a curated store's app dir")
            .to_string();
        insta::with_settings!({ description => store.as_str() }, {
            insta::assert_json_snapshot!(name, dump);
        });
    }
    insta::assert_json_snapshot!("overlay", named.apply(&overlay));
    // The TNG library's tree, every item named: the live bake writes the
    // same tree for a real library, counted.
    let tree = datalib_curated_overlay::library_tree(&applet(), &root, false);
    insta::assert_snapshot!("library_tree", named.text(&tree));
}

/// Guards each set of stores a release left against a build that cannot
/// bring it to this build's shape, or brings it to another shape than the
/// stores this build makes, and against what it held no longer fitting
/// the corpus once upgraded.
#[test]
fn every_frozen_set_upgrades_to_the_shape_this_build_makes() {
    let made = {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tng_root(tmp.path());
        lay_made(&root);
        datalib_curated_overlay::open_as_owners(&root);
        datalib_curated_overlay::shapes(&root)
    };
    let mut before_open = Vec::new();
    for (release, src) in frozen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tng_root(tmp.path());
        datalib_curated_overlay::copy_in(&src, &root);
        datalib_curated_overlay::assert_every_table_has_a_row(&root);
        before_open.push((release.1.clone(), datalib_curated_overlay::shapes(&root)));
        datalib_curated_overlay::open_as_owners(&root);
        assert_eq!(
            datalib_curated_overlay::shapes(&root),
            made,
            "the stores frozen at {}, upgraded, are in another shape than those this \
             build makes: a store's migration ladder is missing a rung",
            release.1
        );
        let named = datalib_curated_overlay::Named::of(&root);
        let overlay = datalib_curated_overlay::overlay(&applet(), &root);
        insta::assert_json_snapshot!(format!("frozen_{}", release.1), named.apply(&overlay));
    }
    for pair in before_open.windows(2) {
        assert_ne!(
            pair[0].1, pair[1].1,
            "shapes/{} holds the stores in the shape shapes/{} does: a release that \
             changed no store's shape needs no set; delete it",
            pair[1].0, pair[0].0
        );
    }
}
