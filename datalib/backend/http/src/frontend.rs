//! The frontend store: every custom component the app can render, each
//! kept as `<blake3>.js` in its namespace. [`rekey_by_blake3`] renames the
//! components builds before it named by sha256.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub fn frontend_dir(data_root: &Path) -> PathBuf {
    datalib_core::layout::system_dir(data_root).join("frontend")
}

/// The namespace holding components the app itself never regenerates.
/// A refresh deletes the *other* namespace directories no configured
/// applet names, so this name is
/// refused to applets at config load
/// ([`datalib_dag::config::RESERVED_APPLET_ID`]).
pub const USER_NAMESPACE: &str = "user";

// On-disk metadata

/// What a `<name>.json` says.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Meta {
    Component {
        title: String,
        #[serde(default)]
        description: String,
        /// blake3 of the component's bytes — the `<hash>.js` in this
        /// same namespace, and the last segment of its
        /// `/modules/<hash>` URL.
        component_hash: String,
        /// Arguments the gallery entry passes. Serialized as JSON
        /// literals into the constructed call, so
        /// `["slack_work"]` yields `comp.<ns>.<name>("slack_work")`.
        #[serde(default)]
        component_args: Vec<serde_json::Value>,
        /// What the UI draws beside the card's title: a glyph name from
        /// the UI's set (`ui/src/cards/icons.ts`), a mark in
        /// `ui/src/assets/`, or an image as a `data:image/…` URL. Absent
        /// draws the generic component glyph.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        /// A tool for working on the library or on datalib itself,
        /// rather than a view of the data: the new-card gallery lists it
        /// under "Developer tools". Absent means it is not.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        dev_tool: bool,
        /// The kinds of `datalib:` name this applet answers for, such as
        /// `photo`: the UI draws such a name from this namespace's
        /// applet. Absent answers for none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        serves: Vec<String>,
    },
    /// This name no longer holds a component; it moved, within this
    /// same namespace. The UI follows the chain to repoint cards.
    Renamed { renamed_to: String },
}

// What the UI is told

/// One namespace as `GET /api/frontend` reports it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct NamespaceView {
    /// `<name>` → its metadata, for every well-formed `<name>.json`.
    pub entries: BTreeMap<String, Meta>,
    /// Files this namespace could not use, each with why. Surfaced
    /// rather than dropped: a component that silently fails to appear
    /// looks identical to one that was never written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

/// The whole store: namespaces plus the content map behind
/// `/modules/<hash>`.
#[derive(Debug, Default)]
pub struct FrontendStore {
    pub namespaces: BTreeMap<String, NamespaceView>,
    /// hash → the file holding those bytes. Built across *all*
    /// namespaces, so identical code in two of them is one entry and
    /// therefore one URL.
    content: BTreeMap<String, PathBuf>,
}

/// A cheap fingerprint of the frontend tree, for deciding whether a
/// rescan is needed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StoreStamp(Vec<(String, u64, Option<std::time::SystemTime>)>);

impl StoreStamp {
    pub fn of(data_root: &Path) -> Self {
        let root = frontend_dir(data_root);
        let mut out: Vec<(String, u64, Option<std::time::SystemTime>)> = Vec::new();
        let Ok(rd) = std::fs::read_dir(&root) else {
            return Self(out);
        };
        for ent in rd.flatten() {
            let dir = ent.path();
            if !dir.is_dir() {
                continue;
            }
            let Some(ns) = dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let md = std::fs::metadata(&dir).ok();
            out.push((
                ns.to_string(),
                md.as_ref().map(|m| m.len()).unwrap_or(0),
                md.and_then(|m| m.modified().ok()),
            ));
            let Ok(inner) = std::fs::read_dir(&dir) else {
                continue;
            };
            for f in inner.flatten() {
                let path = f.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !name.ends_with(".json") {
                    continue;
                }
                let md = f.metadata().ok();
                out.push((
                    format!("{ns}/{name}"),
                    md.as_ref().map(|m| m.len()).unwrap_or(0),
                    md.and_then(|m| m.modified().ok()),
                ));
            }
        }
        out.sort();
        Self(out)
    }
}

impl FrontendStore {
    /// Scan `<root>/system/frontend`. Never fails: an unreadable
    /// namespace becomes an empty one with a problem recorded, because
    /// the app has to keep serving whatever else is well-formed.
    pub fn scan(data_root: &Path) -> Self {
        let root = frontend_dir(data_root);
        let mut store = Self::default();
        let Ok(rd) = std::fs::read_dir(&root) else {
            // No store yet is the normal state of a fresh data root.
            return store;
        };
        for ent in rd.flatten() {
            let path = ent.path();
            if !path.is_dir() {
                continue;
            }
            let Some(ns) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let view = store.scan_namespace(ns, &path);
            store.namespaces.insert(ns.to_string(), view);
        }
        store
    }

    fn scan_namespace(&mut self, ns: &str, dir: &Path) -> NamespaceView {
        let mut view = NamespaceView::default();
        let mut metas: Vec<(String, PathBuf)> = Vec::new();

        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) => {
                view.problems.push(format!("{}: {e}", dir.display()));
                return view;
            }
        };
        for ent in rd.flatten() {
            let path = ent.path();
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if let Some(stem) = fname.strip_suffix(".js") {
                // The filename is a claim about the bytes. Check it:
                // an unvalidated claim would let a stale build serve
                // old code forever from a URL that promises to be
                // immutable, and nothing downstream could detect it.
                if !is_component_hash(stem) {
                    view.problems
                        .push(format!("{fname}: not named by a blake3 digest, skipped"));
                    continue;
                }
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        view.problems.push(format!("{fname}: {e}"));
                        continue;
                    }
                };
                let actual = component_hash(&bytes);
                if actual != stem {
                    view.problems
                        .push(format!("{fname}: contents hash to {actual}, skipped"));
                    continue;
                }
                // Same bytes in two namespaces is one entry, hence one
                // URL, hence one evaluated module in the browser.
                self.content.insert(actual, path);
            } else if let Some(stem) = fname.strip_suffix(".json") {
                metas.push((stem.to_string(), path));
            }
        }

        // Metadata is resolved after the whole directory is scanned, so
        // a `<name>.json` may name a component regardless of the order
        // `read_dir` happened to return them in.
        for (name, path) in metas {
            if !valid_name(&name) {
                view.problems
                    .push(format!("{name}.json: not a valid identifier, skipped"));
                continue;
            }
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    view.problems.push(format!("{name}.json: {e}"));
                    continue;
                }
            };
            let meta: Meta = match serde_json::from_str(&text) {
                Ok(m) => m,
                Err(e) => {
                    view.problems.push(format!("{name}.json: {e}"));
                    continue;
                }
            };
            if let Meta::Component { component_hash, .. } = &meta {
                if !self.content.contains_key(component_hash) {
                    view.problems.push(format!(
                        "{name}.json: names component {component_hash}, \
                         which is not in namespace {ns}"
                    ));
                    continue;
                }
            }
            view.entries.insert(name, meta);
        }
        view
    }

    /// Read a component's bytes by hash. The shape is checked before
    /// the value is used as a key, so a request path can never reach
    /// outside the store.
    pub fn read_component(&self, hash: &str) -> Option<Vec<u8>> {
        if !is_component_hash(hash) {
            return None;
        }
        std::fs::read(self.content.get(hash)?).ok()
    }

    pub fn view(&self) -> &BTreeMap<String, NamespaceView> {
        &self.namespaces
    }
}

/// The name a component's bytes are kept under: their blake3, in
/// lowercase hex.
pub fn component_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Guard before a hash is used as a key or a path segment. Lowercase
/// hex only, so a request path can never reach outside the store.
pub fn is_component_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A component name reaches card source as `comp.<ns>.<name>`, so it
/// has to be a JavaScript identifier — which also keeps it safe as a
/// filename (no separators, no traversal).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let first_ok =
        matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$');
    first_ok
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

// Components named by sha256, from the builds before blake3

/// A `<stem>.js` in a namespace, with both hashes of its bytes.
#[derive(Debug, Clone)]
pub struct FoundComponent {
    pub stem: String,
    pub sha256: String,
    pub blake3: String,
}

/// What the rename does to one namespace.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ComponentRekey {
    /// `(sha256, blake3)` for each component written by a build that named
    /// components by sha256.
    pub renamed: Vec<(String, String)>,
    /// The `<name>.json` files whose `component_hash` names one of them.
    pub metas: Vec<String>,
}

/// `metas` is each `<name>.json` and the `component_hash` it names, if
/// any. A `.js` whose name is neither of its hashes is left for the scan
/// to report.
pub fn plan_rekey(js: &[FoundComponent], metas: &[(String, Option<String>)]) -> ComponentRekey {
    let mut renamed: Vec<(String, String)> = js
        .iter()
        .filter(|c| c.stem == c.sha256 && c.stem != c.blake3)
        .map(|c| (c.sha256.clone(), c.blake3.clone()))
        .collect();
    renamed.sort();
    let old: BTreeSet<&str> = renamed.iter().map(|(o, _)| o.as_str()).collect();
    let mut metas: Vec<String> = metas
        .iter()
        .filter(|(_, hash)| hash.as_deref().is_some_and(|h| old.contains(h)))
        .map(|(name, _)| name.clone())
        .collect();
    metas.sort();
    ComponentRekey { renamed, metas }
}

/// At boot, before anything scans the store: in every namespace, each
/// component a build before blake3 named by its sha256 is written again
/// under its blake3, each `<name>.json` naming it is rewritten to the new
/// hash, and then the old file goes. A crash before the last step leaves
/// the old file, which the next boot renames again and removes; a store
/// with none is left as it is.
pub fn rekey_by_blake3(data_root: &Path) {
    let Ok(rd) = std::fs::read_dir(frontend_dir(data_root)) else {
        return;
    };
    for ent in rd.flatten() {
        let dir = ent.path();
        if !dir.is_dir() {
            continue;
        }
        if let Err(e) = rekey_namespace(&dir) {
            tracing::error!(
                "frontend: could not rename the components in {} to their blake3: {e:#}",
                dir.display()
            );
        }
    }
}

#[allow(clippy::disallowed_types)] // reads the names a build before blake3 wrote
fn rekey_namespace(dir: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    use sha2::{Digest, Sha256};
    let mut js: Vec<FoundComponent> = Vec::new();
    let mut metas: Vec<(String, Option<String>)> = Vec::new();
    for ent in std::fs::read_dir(dir).with_context(|| format!("list {}", dir.display()))? {
        let path = ent?.path();
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if let Some(stem) = fname.strip_suffix(".js") {
            if !is_component_hash(stem) {
                continue;
            }
            let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            js.push(FoundComponent {
                stem: stem.to_string(),
                sha256: Sha256::digest(&bytes)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect(),
                blake3: component_hash(&bytes),
            });
        } else if let Some(name) = fname.strip_suffix(".json") {
            let hash = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("component_hash")?.as_str().map(str::to_string));
            metas.push((name.to_string(), hash));
        }
    }
    let plan = plan_rekey(&js, &metas);
    if plan.renamed.is_empty() {
        return Ok(());
    }
    for (old, new) in &plan.renamed {
        let bytes = std::fs::read(dir.join(format!("{old}.js")))?;
        datalib_runtime::atomic::write(&dir.join(format!("{new}.js")), &bytes)
            .with_context(|| format!("write {new}.js"))?;
    }
    let new_of: BTreeMap<&str, &str> = plan
        .renamed
        .iter()
        .map(|(o, n)| (o.as_str(), n.as_str()))
        .collect();
    for name in &plan.metas {
        let path = dir.join(format!("{name}.json"));
        let mut meta: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)
            .with_context(|| format!("read {}", path.display()))?;
        let old = meta["component_hash"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        meta["component_hash"] = serde_json::Value::from(new_of[old.as_str()]);
        datalib_runtime::atomic::write(&path, serde_json::to_string_pretty(&meta)?.as_bytes())
            .with_context(|| format!("write {}", path.display()))?;
    }
    for (old, _) in &plan.renamed {
        std::fs::remove_file(dir.join(format!("{old}.js")))
            .with_context(|| format!("remove {old}.js"))?;
    }
    tracing::warn!(
        "frontend: renamed {} components in {} from their sha256 to their blake3, \
         and rewrote {} that named them: {}",
        plan.renamed.len(),
        dir.display(),
        plan.metas.len(),
        plan.metas.join(", ")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), body).unwrap();
    }

    /// A component and its metadata, the ordinary case.
    #[test]
    fn reads_a_namespace() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        let body = "export default () => () => {};";
        let hash = component_hash(body.as_bytes());
        write(&ns, &format!("{hash}.js"), body);
        write(
            &ns,
            "tetris.json",
            &format!(
                r#"{{"title":"Tetris","description":"A game.","component_hash":"{hash}","component_args":[],"icon":"game","dev_tool":true}}"#
            ),
        );

        let store = FrontendStore::scan(tmp.path());
        let user = &store.namespaces["user"];
        assert!(user.problems.is_empty(), "{:?}", user.problems);
        match &user.entries["tetris"] {
            Meta::Component {
                title,
                component_hash,
                component_args,
                icon,
                dev_tool,
                ..
            } => {
                assert!(*dev_tool, "dev_tool is read from the file");
                assert_eq!(title, "Tetris");
                assert_eq!(component_hash, &hash);
                assert!(component_args.is_empty());
                assert_eq!(icon.as_deref(), Some("game"));
            }
            other => panic!("expected a component, got {other:?}"),
        }
        assert_eq!(store.read_component(&hash).unwrap(), body.as_bytes());
    }

    /// The rename arm has to win for a document that carries only
    /// `renamed_to`, even though the component arm is tried first.
    #[test]
    fn reads_a_rename_tombstone() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        write(&ns, "old.json", r#"{"renamed_to":"new"}"#);
        let store = FrontendStore::scan(tmp.path());
        match &store.namespaces["user"].entries["old"] {
            Meta::Renamed { renamed_to } => assert_eq!(renamed_to, "new"),
            other => panic!("expected a rename, got {other:?}"),
        }
    }

    /// The filename is a claim about the bytes; an unchecked claim
    /// would serve stale code from a URL that promises immutability.
    #[test]
    fn skips_a_file_whose_name_lies_about_its_contents() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        let lie = "0".repeat(64);
        write(&ns, &format!("{lie}.js"), "export default 1;");
        write(
            &ns,
            "x.json",
            &format!(r#"{{"title":"X","component_hash":"{lie}"}}"#),
        );

        let store = FrontendStore::scan(tmp.path());
        let user = &store.namespaces["user"];
        assert!(store.read_component(&lie).is_none());
        // Both the bad file and the now-dangling metadata are reported.
        assert_eq!(user.problems.len(), 2, "{:?}", user.problems);
        assert!(user.entries.is_empty());
    }

    #[test]
    fn skips_a_js_file_not_named_by_a_digest() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        write(&ns, "tetris.js", "export default 1;");
        let store = FrontendStore::scan(tmp.path());
        let p = &store.namespaces["user"].problems;
        assert_eq!(p.len(), 1);
        assert!(p[0].contains("blake3"), "{p:?}");
    }

    /// Metadata pointing at code that isn't there is a problem, not a
    /// half-registered component.
    #[test]
    fn reports_metadata_with_no_component() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        write(
            &ns,
            "ghost.json",
            &format!(
                r#"{{"title":"Ghost","component_hash":"{}"}}"#,
                "a".repeat(64)
            ),
        );
        let store = FrontendStore::scan(tmp.path());
        let user = &store.namespaces["user"];
        assert!(user.entries.is_empty());
        assert_eq!(user.problems.len(), 1, "{:?}", user.problems);
    }

    #[test]
    fn reports_unparseable_metadata() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join("user");
        write(&ns, "bad.json", "{not json");
        let store = FrontendStore::scan(tmp.path());
        assert_eq!(store.namespaces["user"].problems.len(), 1);
    }

    /// Byte-identical components in two namespaces share one content
    /// entry, which is what makes them share one URL — and therefore
    /// one evaluated module — in the browser.
    #[test]
    fn identical_components_across_namespaces_share_one_address() {
        let tmp = tempfile::tempdir().unwrap();
        let body = "export default (id) => () => {};";
        let hash = component_hash(body.as_bytes());
        for ns in ["slack_work", "slack_personal"] {
            let dir = frontend_dir(tmp.path()).join(ns);
            write(&dir, &format!("{hash}.js"), body);
            write(
                &dir,
                "channels.json",
                &format!(
                    r#"{{"title":"Channels","component_hash":"{hash}","component_args":["{ns}"]}}"#
                ),
            );
        }
        let store = FrontendStore::scan(tmp.path());
        assert_eq!(store.content.len(), 1, "one address for identical bytes");
        // …and each namespace still carries its own arguments.
        for ns in ["slack_work", "slack_personal"] {
            match &store.namespaces[ns].entries["channels"] {
                Meta::Component { component_args, .. } => {
                    assert_eq!(component_args[0], serde_json::json!(ns));
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_missing_store_is_empty_not_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(FrontendStore::scan(tmp.path()).namespaces.is_empty());
    }

    #[test]
    fn component_paths_cannot_escape_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FrontendStore::scan(tmp.path());
        for bad in ["../../etc/passwd", "not-a-hash", &"A".repeat(64)] {
            assert!(store.read_component(bad).is_none(), "{bad}");
        }
    }

    #[allow(clippy::disallowed_types)] // writes a name a build before blake3 wrote
    fn sha256_of(body: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(body.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A saved component from a build that named components by sha256 is
    /// not served by this one until the boot rename moves it; after it,
    /// the component, its metadata and a tombstone pointing at it all
    /// read cleanly, the old file is gone, and a second rename does
    /// nothing.
    #[test]
    fn a_component_named_by_sha256_is_renamed_to_its_blake3_at_boot() {
        let tmp = tempfile::tempdir().unwrap();
        let ns = frontend_dir(tmp.path()).join(USER_NAMESPACE);
        let body = "export default () => () => {};";
        let old = sha256_of(body);
        let new = blake3::hash(body.as_bytes()).to_hex().to_string();
        write(&ns, &format!("{old}.js"), body);
        write(
            &ns,
            "tetris.json",
            &format!(r#"{{"title":"Tetris","component_hash":"{old}","component_args":[]}}"#),
        );
        write(&ns, "blocks.json", r#"{"renamed_to":"tetris"}"#);

        let before = FrontendStore::scan(tmp.path());
        assert!(
            !before.namespaces["user"].entries.contains_key("tetris"),
            "a sha256 name is not served: {:?}",
            before.namespaces["user"].problems
        );

        rekey_by_blake3(tmp.path());
        let store = FrontendStore::scan(tmp.path());
        let user = &store.namespaces["user"];
        assert!(user.problems.is_empty(), "{:?}", user.problems);
        match &user.entries["tetris"] {
            Meta::Component { component_hash, .. } => assert_eq!(component_hash, &new),
            other => panic!("expected a component, got {other:?}"),
        }
        assert!(matches!(&user.entries["blocks"], Meta::Renamed { .. }));
        assert_eq!(store.read_component(&new).unwrap(), body.as_bytes());
        assert!(!ns.join(format!("{old}.js")).exists());

        let names = |dir: &Path| {
            let mut n: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            n.sort();
            n
        };
        let after = names(&ns);
        rekey_by_blake3(tmp.path());
        assert_eq!(names(&ns), after);
    }

    /// Only a file named by the sha256 of its bytes moves, and only the
    /// metadata naming one of those is rewritten.
    #[test]
    fn the_rename_plan_moves_only_what_a_sha256_build_wrote() {
        let found = |stem: &str, sha256: &str, blake3: &str| FoundComponent {
            stem: stem.into(),
            sha256: sha256.into(),
            blake3: blake3.into(),
        };
        let js = [
            found("s1", "s1", "b1"),
            found("b2", "s2", "b2"),
            found("xx", "s3", "b3"),
        ];
        let metas = [
            ("one".to_string(), Some("s1".to_string())),
            ("two".to_string(), Some("b2".to_string())),
            ("gone".to_string(), None),
        ];
        assert_eq!(
            plan_rekey(&js, &metas),
            ComponentRekey {
                renamed: vec![("s1".into(), "b1".into())],
                metas: vec!["one".into()],
            }
        );
    }
}
