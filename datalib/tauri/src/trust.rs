//! Which libraries the person trusts to run their programs, and what a
//! library would run, for the dialog that asks. A library's `config.toml`
//! names programs, and opening the library runs them as the person, so one
//! that came from anywhere else opens only once the person says so.
//!
//! Trust is for a library at its real path, with the id in its
//! `system/library-id`: a copy anywhere else, or another library put at a
//! trusted path, is not trusted.
//!
//! Nothing here may reference `tauri`: `//datalib/tauri:trust_test`
//! compiles this file on its own.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// The programs Datalib ships that a config runs by name. A command whose
/// program is one of these runs only Datalib's own code, though what it
/// reads and fetches is up to its params.
pub const DATALIBS_OWN: [&str; 2] = ["datalib-step", "datalib-applet"];

/// Where the list is kept: in `~/.datalib`, or once the person has a
/// protected folder, in that folder's container. Any program can write
/// `~/.datalib`, and a library it listed there could then open without a
/// question and read the protected libraries.
///
/// A debug build is not signed by Imbue, so macOS can refuse it the
/// container. It keeps a list of its own in `~/.datalib`, under a name
/// that a release build never reads.
pub fn trust_file(home: &Path, protected_container: Option<&Path>, debug_build: bool) -> PathBuf {
    if debug_build {
        return home.join(".datalib").join("trusted-libraries-debug.json");
    }
    match protected_container {
        Some(container) => container.join("trusted-libraries.json"),
        None => home.join(".datalib").join("trusted-libraries.json"),
    }
}

/// The id the server writes into a library the first time it opens it.
/// `None` for a library never opened, and for an encrypted library's own
/// folder, whose `system/` is inside the locked volume.
pub fn library_id(library: &Path) -> Option<String> {
    let text = std::fs::read_to_string(library.join("system").join("library-id")).ok()?;
    let id = text.trim();
    (!id.is_empty()).then(|| id.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    path: PathBuf,
    library_id: Option<String>,
}

fn read(file: &Path) -> Vec<Record> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            Some(Record {
                path: PathBuf::from(item.get("path")?.as_str()?),
                library_id: item
                    .get("library_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
        })
        .collect()
}

/// Written in place, as the recent list is: the shell cannot link
/// `datalib_runtime::atomic`, and a file cut short reads as empty, which
/// trusts nothing and asks again.
fn write(file: &Path, records: &[Record]) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let items: Vec<Value> = records
        .iter()
        .map(|r| json!({ "path": r.path.to_string_lossy(), "library_id": r.library_id }))
        .collect();
    std::fs::write(file, serde_json::to_string_pretty(&items)? + "\n")
}

/// Whether the person trusts `library`. A record made before the library
/// first opened has no id yet, and matches whatever id it now has; the
/// app records it again once it has opened ([`record`]).
pub fn is_trusted(file: &Path, library: &Path) -> bool {
    let Ok(path) = library.canonicalize() else {
        return false;
    };
    let id = library_id(&path);
    read(file)
        .iter()
        .any(|r| r.path == path && (r.library_id.is_none() || r.library_id == id))
}

/// Trust `library` where it is now, with the id it has now, in place of
/// any earlier record for that path.
pub fn record(file: &Path, library: &Path) -> std::io::Result<()> {
    let path = library.canonicalize()?;
    let mut records: Vec<Record> = read(file).into_iter().filter(|r| r.path != path).collect();
    records.push(Record {
        library_id: library_id(&path),
        path,
    });
    write(file, &records)
}

/// Stop trusting whatever is at `library`'s path. A path that is gone is
/// matched as written.
pub fn forget(file: &Path, library: &Path) -> std::io::Result<()> {
    let path = library
        .canonicalize()
        .unwrap_or_else(|_| library.to_path_buf());
    let records = read(file);
    if !records.iter().any(|r| r.path == path) {
        return Ok(());
    }
    let kept: Vec<Record> = records.into_iter().filter(|r| r.path != path).collect();
    write(file, &kept)
}

/// On the first launch of a build that asks, trust the libraries the
/// person already had, so that none of them asks the day they upgrade.
/// Does nothing once the file exists, even empty. True if it wrote it.
pub fn seed(file: &Path, libraries: &[PathBuf]) -> std::io::Result<bool> {
    if file.exists() {
        return Ok(false);
    }
    let records: Vec<Record> = libraries
        .iter()
        .filter_map(|l| {
            let path = l.canonicalize().ok()?;
            Some(Record {
                library_id: library_id(&path),
                path,
            })
        })
        .collect();
    write(file, &records)?;
    Ok(true)
}

/// The program a command runs: its first word, as the runner splits it.
pub fn program(command: &str) -> &str {
    let command = command.trim_start();
    for quote in ['"', '\''] {
        if let Some(rest) = command.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or("");
        }
    }
    command.split_whitespace().next().unwrap_or("")
}

/// One place in a config that runs a program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runs {
    /// Which entry: "step a/ingest", "applet photos", "program".
    pub entry: String,
    pub command: String,
    /// Its program is one Datalib ships, found where Datalib's programs are.
    pub datalibs_own: bool,
}

/// What opening a library would run, read from its files and never run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Review {
    /// `config.toml` as it is, when it could be read.
    pub config: Option<String>,
    /// Why the commands below could not be read from it.
    pub unreadable: Option<String>,
    pub runs: Vec<Runs>,
    /// Variables the config hands its programs: `[env]` and each entry's
    /// own. A variable can change which program runs (`PATH`) or load code
    /// into one (`NODE_OPTIONS`, `LD_PRELOAD`).
    pub env: Vec<(String, String, String)>,
    /// `binary_dir`, which changes where every program is looked up.
    pub binary_dir: Option<String>,
    /// Each `[[packages]]` entry's `source`: code fetched from the web.
    pub packages: Vec<String>,
    /// Programs the library carries: every file under `system/bin/` and
    /// `system/packages/`, relative to the library.
    pub carried: Vec<String>,
}

/// What `config_dir`'s `config.toml` would run. `config_dir` is the folder
/// the server runs against, which for an encrypted library is inside its
/// volume.
pub fn review(config_dir: &Path) -> Review {
    let mut out = Review {
        carried: carried(config_dir),
        ..Review::default()
    };
    let text = match std::fs::read_to_string(config_dir.join("config.toml")) {
        Ok(text) => text,
        Err(e) => {
            out.unreadable = Some(format!("config.toml could not be read: {e}"));
            return out;
        }
    };
    out.config = Some(text.clone());
    let table = match text.parse::<toml::Table>() {
        Ok(t) => t,
        Err(e) => {
            out.unreadable = Some(format!("config.toml is not valid TOML: {e}"));
            return out;
        }
    };
    out.binary_dir = table
        .get("binary_dir")
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string));
    let str_of =
        |v: &toml::Value, key: &str| v.get(key).and_then(|x| x.as_str()).map(str::to_string);
    let add_env = |out: &mut Review, entry: &str, v: Option<&toml::Value>| {
        if let Some(env) = v.and_then(|v| v.as_table()) {
            for (name, value) in env {
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string);
                out.env.push((entry.to_string(), name.clone(), value));
            }
        }
    };
    add_env(&mut out, "[env]", table.get("env"));
    for (key, kind) in [
        ("steps", "step"),
        ("applets", "applet"),
        ("programs", "program"),
    ] {
        for entry in table
            .get(key)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
        {
            let name = match str_of(entry, "id") {
                Some(id) => format!("{kind} {id}"),
                None => kind.to_string(),
            };
            if let Some(command) = str_of(entry, "command") {
                out.runs.push(Runs {
                    entry: name.clone(),
                    command,
                    datalibs_own: false,
                });
            }
            add_env(&mut out, &name, entry.get("env"));
        }
    }
    for entry in table
        .get("packages")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        let source = str_of(entry, "source")
            .or_else(|| str_of(entry, "url"))
            .unwrap_or_else(|| entry.to_string());
        out.packages.push(source);
    }
    let moves_programs =
        out.binary_dir.is_some() || out.env.iter().any(|(_, name, _)| name == "PATH");
    for runs in &mut out.runs {
        runs.datalibs_own = !moves_programs && DATALIBS_OWN.contains(&program(&runs.command));
    }
    out
}

fn carried(config_dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for rel in ["system/bin", "system/packages"] {
        let mut stack = vec![config_dir.join(rel)];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                if is_dir {
                    stack.push(path);
                } else if let Ok(rel) = path.strip_prefix(config_dir) {
                    found.push(rel.to_string_lossy().into_owned());
                }
            }
        }
    }
    found.sort();
    found
}

impl Review {
    /// Nothing it runs is from outside Datalib, as far as its files say.
    pub fn only_datalibs_own(&self) -> bool {
        self.unreadable.is_none()
            && self.env.is_empty()
            && self.packages.is_empty()
            && self.carried.is_empty()
            && self.runs.iter().all(|r| r.datalibs_own)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "config": self.config,
            "unreadable": self.unreadable,
            "runs": self.runs.iter().map(|r| json!({
                "entry": r.entry,
                "command": r.command,
                "datalibs_own": r.datalibs_own,
            })).collect::<Vec<_>>(),
            "env": self.env.iter().map(|(entry, name, value)| json!({
                "entry": entry, "name": name, "value": value,
            })).collect::<Vec<_>>(),
            "binary_dir": self.binary_dir,
            "packages": self.packages,
            "carried": self.carried,
            "only_datalibs_own": self.only_datalibs_own(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library(dir: &Path, config: &str, id: Option<&str>) {
        std::fs::create_dir_all(dir.join("system")).unwrap();
        std::fs::write(dir.join("config.toml"), config).unwrap();
        if let Some(id) = id {
            std::fs::write(dir.join("system").join("library-id"), format!("{id}\n")).unwrap();
        }
    }

    /// A library is trusted where it was trusted. A copy of it anywhere
    /// else is not, however alike, and nor is another library put at the
    /// trusted path.
    #[test]
    fn trust_is_for_one_library_at_one_path() {
        let tmp = tempfile::tempdir().unwrap();
        let f = trust_file(tmp.path(), None, false);
        let mine = tmp.path().join("Mine.datalib");
        let copy = tmp.path().join("Copy.datalib");
        library(&mine, "", Some("aaaa"));
        library(&copy, "", Some("aaaa"));

        assert!(!is_trusted(&f, &mine));
        record(&f, &mine).unwrap();
        assert!(is_trusted(&f, &mine));
        assert!(is_trusted(&f, &tmp.path().join(".").join("Mine.datalib")));
        assert!(!is_trusted(&f, &copy));

        std::fs::write(mine.join("system").join("library-id"), "bbbb").unwrap();
        assert!(
            !is_trusted(&f, &mine),
            "another library at the trusted path"
        );

        forget(&f, &mine).unwrap();
        assert!(!is_trusted(&f, &mine));
    }

    /// A library the app has just made has no id until its server first
    /// runs; its record matches until the app records it again.
    #[test]
    fn a_record_made_before_the_first_open_takes_the_id_it_gets() {
        let tmp = tempfile::tempdir().unwrap();
        let f = trust_file(tmp.path(), None, false);
        let new = tmp.path().join("New.datalib");
        library(&new, "", None);
        record(&f, &new).unwrap();
        std::fs::write(new.join("system").join("library-id"), "cccc").unwrap();
        assert!(is_trusted(&f, &new));
        record(&f, &new).unwrap();
        std::fs::write(new.join("system").join("library-id"), "dddd").unwrap();
        assert!(!is_trusted(&f, &new));
    }

    /// The libraries a person had before this build are trusted once, and
    /// a file that exists, even an empty one, is never filled again.
    #[test]
    fn the_libraries_already_there_are_trusted_once() {
        let tmp = tempfile::tempdir().unwrap();
        let f = trust_file(tmp.path(), None, false);
        let old = tmp.path().join("Old.datalib");
        library(&old, "", Some("eeee"));
        assert!(seed(&f, std::slice::from_ref(&old)).unwrap());
        assert!(is_trusted(&f, &old));
        forget(&f, &old).unwrap();
        assert!(!seed(&f, std::slice::from_ref(&old)).unwrap());
        assert!(!is_trusted(&f, &old));
    }

    #[test]
    fn with_a_protected_folder_the_list_is_kept_inside_it() {
        let home = Path::new("/Users/a");
        let container = home.join("Library/Group Containers/x");
        assert_eq!(
            trust_file(home, None, false),
            home.join(".datalib/trusted-libraries.json")
        );
        assert_eq!(
            trust_file(home, Some(&container), false),
            container.join("trusted-libraries.json")
        );
    }

    /// Any program can write a debug build's list, so a release build must
    /// never read it, with or without a protected folder.
    #[test]
    fn a_debug_build_keeps_a_list_no_release_build_reads() {
        let home = Path::new("/Users/a");
        let container = home.join("Library/Group Containers/x");
        for container in [None, Some(container.as_path())] {
            let debug = trust_file(home, container, true);
            assert_eq!(debug, home.join(".datalib/trusted-libraries-debug.json"));
            assert_ne!(debug, trust_file(home, container, false));
        }
    }

    #[test]
    fn a_commands_program_is_its_first_word() {
        assert_eq!(program("datalib-step run x"), "datalib-step");
        assert_eq!(program("  scripts/sync.sh --all"), "scripts/sync.sh");
        assert_eq!(program("\"my tool\" --x"), "my tool");
        assert_eq!(program("'a b'"), "a b");
        assert_eq!(program(""), "");
    }

    /// The dialog marks a command as Datalib's own only when its program
    /// is, and nothing in the config moves where programs are found.
    #[test]
    fn a_review_names_every_program_and_what_can_change_it() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Got.datalib");
        library(
            &root,
            r#"
[env]
NODE_OPTIONS = "--require ./x.js"

[[steps]]
id = "a/ingest"
command = "datalib-step run a ingest"

[[steps]]
id = "b/ingest"
command = "scripts/sync.sh"
env = { LD_PRELOAD = "./y.so" }

[[applets]]
id = "photos"
command = "datalib-applet photos"

[[programs]]
command = "python3 tools/prep.py"

[[packages]]
source = "github:someone/thing"
"#,
            None,
        );
        std::fs::create_dir_all(root.join("system/bin")).unwrap();
        std::fs::write(root.join("system/bin/helper"), "#!/bin/sh\n").unwrap();
        let r = review(&root);
        assert_eq!(r.unreadable, None);
        let runs: Vec<(&str, bool)> = r
            .runs
            .iter()
            .map(|x| (x.entry.as_str(), x.datalibs_own))
            .collect();
        assert_eq!(
            runs,
            [
                ("step a/ingest", true),
                ("step b/ingest", false),
                ("applet photos", true),
                ("program", false),
            ]
        );
        assert_eq!(
            r.env,
            [
                (
                    "[env]".into(),
                    "NODE_OPTIONS".into(),
                    "--require ./x.js".into()
                ),
                ("step b/ingest".into(), "LD_PRELOAD".into(), "./y.so".into()),
            ]
        );
        assert_eq!(r.packages, ["github:someone/thing"]);
        assert_eq!(r.carried, ["system/bin/helper"]);
        assert!(!r.only_datalibs_own());
    }

    #[test]
    fn a_config_that_moves_where_programs_are_found_has_nothing_of_datalibs_own() {
        let tmp = tempfile::tempdir().unwrap();
        for (i, top) in ["binary_dir = \"system/x\"\n", "[env]\nPATH = \"/tmp\"\n"]
            .iter()
            .enumerate()
        {
            let root = tmp.path().join(format!("L{i}"));
            library(
                &root,
                &format!("{top}\n[[steps]]\nid = \"a/ingest\"\ncommand = \"datalib-step run\"\n"),
                None,
            );
            assert!(!review(&root).runs[0].datalibs_own, "{top}");
        }
    }

    #[test]
    fn a_library_of_datalibs_own_programs_says_so() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Sample.datalib");
        library(
            &root,
            "[[steps]]\nid = \"a/ingest\"\ncommand = \"datalib-step run a\"\n\n[[applets]]\nid = \"s\"\ncommand = \"datalib-applet s\"\n",
            None,
        );
        assert!(review(&root).only_datalibs_own());
    }

    #[test]
    fn a_config_that_cannot_be_read_says_why() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Bad.datalib");
        library(&root, "[[steps]\n", None);
        let r = review(&root);
        assert!(r.unreadable.unwrap().contains("not valid TOML"));
        assert_eq!(r.config.as_deref(), Some("[[steps]\n"));
        assert!(!review(&tmp.path().join("gone")).only_datalibs_own());
    }
}
