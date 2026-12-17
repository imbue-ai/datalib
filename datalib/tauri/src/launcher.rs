//! The libraries screen's decisions, with no Tauri in them: which
//! libraries it lists, and where a new one goes.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// How many recent roots the libraries screen remembers. Enough to cover
/// a real rotation (work root, personal root, a scratch root or two)
/// and short enough to stay a list rather than a history.
pub const MAX_RECENTS: usize = 8;

/// The name a person's first library gets, inside [`libraries_dir`].
pub const DEFAULT_NAME: &str = "Default";

/// The extension a library's folder gets, so that Finder shows it as one
/// item and opens it with Datalib (`fileAssociations` in
/// `tauri.conf.json`). A library made before it is a folder like any
/// other and still opens.
pub const EXTENSION: &str = "datalib";

pub fn has_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(EXTENSION))
}

/// The folder a new library named `path` goes in: `path` with the
/// extension, unless it has it already or is a library as it is, which
/// a name typed for one made before the extension still finds.
pub fn with_extension(path: PathBuf) -> PathBuf {
    if has_extension(&path) || is_library(&path) {
        return path;
    }
    let Some(name) = path.file_name() else {
        return path;
    };
    let mut name = name.to_os_string();
    name.push(".");
    name.push(EXTENSION);
    path.with_file_name(name)
}

pub fn recents_file(home: &Path) -> PathBuf {
    home.join(".datalib").join("recent-roots.json")
}

/// Where a library given by name lives: `Datalib` in the home
/// directory. Not in Documents, Desktop or Downloads: macOS asks the
/// person for permission before an app reads those.
pub fn libraries_dir(home: &Path) -> PathBuf {
    home.join("Datalib")
}

pub fn record_recent(file: &Path, root: &Path) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(file).unwrap_or_default();
    let mut roots = vec![root.to_path_buf()];
    for p in parse_recents(&existing) {
        if p != root && roots.len() < MAX_RECENTS {
            roots.push(p);
        }
    }
    write_recents(file, &roots)
}

/// Whether the screen offers to forget `root`, which takes it off the
/// recent list. A library in one of the app's libraries folders
/// (`~/Datalib`, and the protected one) is listed because it is there,
/// not because it was opened, so it stays while it is there; one
/// elsewhere is listed only from the recent list, and so is one whose
/// folder is gone.
pub fn forgettable(root: &Path, libraries_dirs: &[PathBuf]) -> bool {
    !deletable(root, libraries_dirs)
}

/// Whether the screen offers to delete `root`. Only a library in one of
/// the app's libraries folders: the app made that folder, and such a row
/// has no Forget, so nothing else takes it off the list. A library
/// elsewhere sits among a person's own folders and is theirs to delete.
pub fn deletable(root: &Path, libraries_dirs: &[PathBuf]) -> bool {
    libraries_dirs.iter().any(|dir| directly_inside(root, dir)) && is_library(root)
}

/// `root` is a folder of its own one level inside `dir`, judged on the
/// disk and not only on the path's text: `<dir>/..` names `dir`'s parent
/// and a symlink names wherever it points, and a delete must reach
/// neither.
fn directly_inside(root: &Path, dir: &Path) -> bool {
    let named_plainly = matches!(root.components().next_back(), Some(Component::Normal(_)))
        && root.parent() == Some(dir);
    let is_symlink = std::fs::symlink_metadata(root)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(true);
    let on_disk = match (std::fs::canonicalize(root), std::fs::canonicalize(dir)) {
        (Ok(root), Ok(dir)) => root.parent() == Some(dir.as_path()),
        _ => false,
    };
    named_plainly && !is_symlink && on_disk
}

/// Create a new library's folder readable by its owner only, and the
/// libraries folder the same way when it is the one that holds it.
/// Other missing parents are a person's own folders and keep the
/// default mode. The server tightens an existing root when it opens it
/// (`datalib_runtime::layout::restrict_data_root`).
pub fn create_library_dir(root: &Path, libraries_dir: &Path) -> std::io::Result<()> {
    if root.parent() == Some(libraries_dir) {
        create_owner_only_dir(libraries_dir)?;
    }
    create_owner_only_dir(root)
}

fn create_owner_only_dir(dir: &Path) -> std::io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// The claims a process working on a library holds for its life, relative
/// to the library: the app server's and the runner's
/// (`datalib/backend/dag/README.md`, "Two locks, two files").
const HELD_WHILE_OPEN: [&str; 2] = ["system/lock", "system/runner-lock"];

/// Whether some process has `root` open: a server or a sync run started
/// outside this window. A lock file that cannot be asked counts as held,
/// since the answer decides whether the library is deleted.
pub fn in_use(root: &Path) -> bool {
    HELD_WHILE_OPEN
        .iter()
        .any(|rel| match std::fs::File::open(root.join(rel)) {
            Ok(file) => file.try_lock().is_err(),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        })
}

// TODO(after 2026-12-09): remove the move of libraries out of the
// Documents folder (`libraries_in_documents`, `move_from_documents`,
// `drop_own_data_root`, `replace_recent`, the launcher's
// `launcher_move_from_documents` and the screen's `#moved` line). By
// then the libraries made while they went in Documents will have been
// moved.

/// The folder libraries went in before [`libraries_dir`]: `Datalib` in
/// the platform's Documents directory, which the caller resolves.
pub fn documents_libraries_dir(documents: &Path) -> PathBuf {
    documents.join("Datalib")
}

/// The recent libraries that are in `old_dir`, or are `old_dir` itself
/// (the one library made before libraries each got a folder). Only the
/// recent list is consulted, never a listing of `old_dir`: macOS asks
/// the person for permission when an app reads Documents, and the
/// recent ones are read anyway to list them.
pub fn libraries_in_documents(recents_file: &Path, old_dir: &Path) -> Vec<PathBuf> {
    let recents = parse_recents(&std::fs::read_to_string(recents_file).unwrap_or_default());
    let mut found: Vec<PathBuf> = recents
        .into_iter()
        .filter(|p| p == old_dir || p.parent() == Some(old_dir))
        .filter(|p| is_data_root(p))
        .collect();
    found.sort();
    found
}

/// Move every library [`libraries_in_documents`] names into
/// `libraries_dir` under its own name, and point the recent list at
/// the new places. A library that is `old_dir` itself goes to
/// `Default`. One whose name is taken stays where it is. Returns the
/// new folders. The caller makes sure no library is open.
pub fn move_from_documents(
    recents_file: &Path,
    old_dir: &Path,
    libraries_dir: &Path,
) -> std::io::Result<Vec<PathBuf>> {
    let mut moved = Vec::new();
    for from in libraries_in_documents(recents_file, old_dir) {
        let to = if from == old_dir {
            libraries_dir.join(DEFAULT_NAME)
        } else {
            libraries_dir.join(from.file_name().expect("a library's folder has a name"))
        };
        // A library at `old_dir` takes the folders inside it along.
        if to.exists() || !from.exists() {
            continue;
        }
        create_owner_only_dir(libraries_dir)?;
        std::fs::rename(&from, &to)?;
        drop_own_data_root(&to.join("config.toml"), &from)?;
        replace_recent(recents_file, &from, &to)?;
        moved.push(to);
    }
    Ok(moved)
}

/// A config's top-level `data_root` defaults to the config's own folder,
/// which moves with it; one written out as the old folder would keep
/// pointing there. Drop that line, and only that line: any other value
/// was chosen on purpose.
fn drop_own_data_root(config: &Path, old_root: &Path) -> std::io::Result<()> {
    let Ok(text) = std::fs::read_to_string(config) else {
        return Ok(());
    };
    let old = old_root.to_string_lossy();
    let names_old = |line: &str| {
        let Some(value) = line.trim().strip_prefix("data_root") else {
            return false;
        };
        let value = value.trim_start().strip_prefix('=').map(str::trim);
        value
            .and_then(|v| v.strip_prefix('"')?.strip_suffix('"'))
            .is_some_and(|v| v.trim_end_matches('/') == old.trim_end_matches('/'))
    };
    // Top-level keys come before the first `[` table header.
    let mut top = true;
    let mut changed = false;
    let mut kept = Vec::new();
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('[') {
            top = false;
        }
        if top && names_old(line) {
            changed = true;
            continue;
        }
        kept.push(line);
    }
    if changed {
        std::fs::write(config, kept.concat())?;
    }
    Ok(())
}

fn replace_recent(file: &Path, from: &Path, to: &Path) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(file).unwrap_or_default();
    let roots: Vec<PathBuf> = parse_recents(&existing)
        .into_iter()
        .map(|p| if p == from { to.to_path_buf() } else { p })
        .collect();
    write_recents(file, &roots)
}

/// Take `root` off the recent list. Only the list changes: the library's
/// folder and everything in it stay where they are, and opening it again
/// lists it again.
pub fn forget_recent(file: &Path, root: &Path) -> std::io::Result<()> {
    let existing = std::fs::read_to_string(file).unwrap_or_default();
    let roots: Vec<PathBuf> = parse_recents(&existing)
        .into_iter()
        .filter(|p| p != root)
        .collect();
    write_recents(file, &roots)
}

fn write_recents(file: &Path, roots: &[PathBuf]) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json: Vec<String> = roots
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let text = serde_json::to_string_pretty(&json).map_err(std::io::Error::other)?;
    std::fs::write(file, text)
}

fn parse_recents(text: &str) -> Vec<PathBuf> {
    serde_json::from_str::<Vec<String>>(text)
        .unwrap_or_default()
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

pub fn is_data_root(dir: &Path) -> bool {
    dir.is_dir() && (dir.join("config.toml").is_file() || dir.join("system").is_dir())
}

/// An encrypted library's folder holds its encrypted volume and the file
/// that unlocks it. While it is unlocked the volume is attached at
/// [`ENCRYPTED_DATA`], which is then its data root (`src/encrypted.rs`).
pub const ENCRYPTED_VOLUME: &str = "library.sparsebundle";
pub const UNLOCK_FILE: &str = "unlock.json";
pub const ENCRYPTED_DATA: &str = "data";

/// Known by its files whether it is locked or open, so the screen lists
/// it either way.
pub fn is_encrypted_library(dir: &Path) -> bool {
    dir.join(ENCRYPTED_VOLUME).is_dir() && dir.join(UNLOCK_FILE).is_file()
}

/// A library the screen offers: a data root, or an encrypted library.
pub fn is_library(dir: &Path) -> bool {
    is_data_root(dir) || is_encrypted_library(dir)
}

/// The folder a library's server runs against: an encrypted library's
/// attached volume, or the library's own folder.
pub fn server_root(library: &Path) -> PathBuf {
    if is_encrypted_library(library) {
        library.join(ENCRYPTED_DATA)
    } else {
        library.to_path_buf()
    }
}

/// The library a server root belongs to, the other way round from
/// [`server_root`].
pub fn library_of(server_root: &Path) -> PathBuf {
    match server_root.parent() {
        Some(library)
            if server_root.file_name() == Some(ENCRYPTED_DATA.as_ref())
                && is_encrypted_library(library) =>
        {
            library.to_path_buf()
        }
        _ => server_root.to_path_buf(),
    }
}

/// A library the screen lists. `found` is false for a recent one whose
/// folder is gone — a drive not plugged in, say — which stays listed so
/// it comes back on its own when the folder does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub path: PathBuf,
    pub found: bool,
}

/// The recent libraries, newest first, then any other library in the
/// app's libraries folders, by name whichever folder it is in: one made
/// there and never opened again is still the person's.
pub fn libraries(recents_file: &Path, libraries_dirs: &[PathBuf]) -> Vec<Library> {
    let recents = parse_recents(&std::fs::read_to_string(recents_file).unwrap_or_default());
    let mut out: Vec<Library> = recents
        .into_iter()
        .take(MAX_RECENTS)
        .map(|path| Library {
            found: is_library(&path),
            path,
        })
        .collect();
    let mut beside: Vec<PathBuf> = libraries_dirs
        .iter()
        .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| is_library(p) && !out.iter().any(|l| &l.path == p))
        .collect();
    beside.sort_by(|a, b| (a.file_name(), a).cmp(&(b.file_name(), b)));
    out.extend(beside.into_iter().map(|path| Library { path, found: true }));
    out
}

/// What the new-library field starts with: the default library's name
/// until there is one, then nothing.
pub fn suggested_name(libraries_dir: &Path) -> &'static str {
    if with_extension(libraries_dir.join(DEFAULT_NAME)).exists() {
        ""
    } else {
        DEFAULT_NAME
    }
}

/// The folder a new-library field names. A plain name is a library in
/// `libraries_dir`; `/…` and `~/…` are taken as they are. Either gets
/// the extension ([`with_extension`]). `None` for an empty field.
pub fn resolve_new(input: &str, home: &Path, libraries_dir: &Path) -> Option<PathBuf> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    if t == "~" {
        return Some(home.to_path_buf());
    }
    let p = match t.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if Path::new(t).is_absolute() => PathBuf::from(t),
        None => libraries_dir.join(t),
    };
    Some(with_extension(p))
}

/// The library "Create elsewhere…" puts in the folder it picked: named as
/// the field names it, or [`DEFAULT_NAME`] when the field names nothing.
pub fn library_in(folder: &Path, input: &str) -> PathBuf {
    let typed = Path::new(input.trim())
        .file_name()
        .filter(|n| *n != "~")
        .map(Path::new);
    let name = typed.map_or(OsStr::new(DEFAULT_NAME), |n| match has_extension(n) {
        true => n.file_stem().unwrap_or(n.as_os_str()),
        false => n.as_os_str(),
    });
    with_extension(folder.join(name))
}

/// What opening `folder` from another app does: a library double-clicked
/// in Finder, or named to `open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    /// It is the library open now.
    AlreadyOpen,
    /// Open it, as the screen's "Open…" would: an empty folder gets the
    /// app's first-run screen.
    Open,
    /// Not a folder, or not there.
    NotAFolder,
}

pub fn opening(folder: &Path, open: Option<&Path>) -> Opening {
    if !folder.is_dir() {
        return Opening::NotAFolder;
    }
    let same = |open: &Path| match (open.canonicalize(), folder.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => open == folder,
    };
    if open.is_some_and(same) {
        Opening::AlreadyOpen
    } else {
        Opening::Open
    }
}

/// Whether `folder`, which another app asked Datalib to open, may open
/// without a question. A library runs the programs its `config.toml`
/// names, so a folder from a download or from another program must not
/// start them unasked. One already listed on the libraries screen may.
/// Once there is a protected folder (`protected_libraries`), only a
/// library in it may: any program can write the recent list and the
/// folders outside it, and whatever the app starts can read the
/// protected folder.
pub fn opens_unasked(
    folder: &Path,
    recents_file: &Path,
    libraries_dirs: &[PathBuf],
    protected_libraries: Option<&Path>,
) -> bool {
    if let Some(protected) = protected_libraries {
        return directly_inside(folder, protected) && is_library(folder);
    }
    let Ok(folder) = folder.canonicalize() else {
        return false;
    };
    libraries(recents_file, libraries_dirs)
        .iter()
        .filter(|l| l.found)
        .any(|l| l.path.canonicalize().is_ok_and(|p| p == folder))
}

/// What is at the folder a new library would go in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Nothing there, or an empty folder: a library can go here.
    New,
    /// Already a library: open it instead of making a second one.
    Library,
    /// A folder with other things in it. Not written into: it is
    /// somebody's, and a library's stores would land among their files.
    Occupied,
    /// A file, not a folder.
    NotAFolder,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::New => "new",
            Target::Library => "library",
            Target::Occupied => "occupied",
            Target::NotAFolder => "not_a_folder",
        }
    }
}

pub fn classify(dir: &Path) -> Target {
    if is_library(dir) {
        return Target::Library;
    }
    if !dir.exists() {
        return Target::New;
    }
    if !dir.is_dir() {
        return Target::NotAFolder;
    }
    let empty = std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty {
        Target::New
    } else {
        Target::Occupied
    }
}

/// A path as the screen shows it: under the home directory, from `~`.
pub fn tilde(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.to_string_lossy()),
        Err(_) => path.to_string_lossy().into_owned(),
    }
}

/// What `datalib-http` last wrote down about a library: its source
/// count, bytes on disk and when it last synced
/// (`http/src/manage/summary.rs`). `None` for a library that server
/// has not answered the manage rows for since that file existed.
pub fn summary(root: &Path) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(root.join("system").join("library-summary.json")).ok()?;
    serde_json::from_str(&text).ok()
}

/// What to call a root in a list: its own folder name without the
/// extension, falling back to the whole path for a root at a
/// filesystem's top level.
pub fn display_name(root: &Path) -> String {
    let name = match has_extension(root) {
        true => root.file_stem(),
        false => root.file_name(),
    };
    name.map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_root(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("config.toml"), "steps = []\n").unwrap();
    }

    fn paths(libs: &[Library]) -> Vec<PathBuf> {
        libs.iter().map(|l| l.path.clone()).collect()
    }

    #[test]
    fn recents_file_lives_under_the_app_dir() {
        let f = recents_file(Path::new("/home/x"));
        assert_eq!(f, PathBuf::from("/home/x/.datalib/recent-roots.json"));
    }

    #[test]
    fn a_missing_recents_file_lists_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let none = tmp.path().join("none");
        assert!(libraries(&tmp.path().join("nope.json"), std::slice::from_ref(&none)).is_empty());
    }

    /// The recents file is not a format anyone should have to repair by
    /// hand; garbage in it must not stop the app from launching.
    #[test]
    fn a_corrupt_recents_file_lists_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        std::fs::write(&f, "{not json at all").unwrap();
        assert!(libraries(&f, &[tmp.path().join("none")]).is_empty());
    }

    #[test]
    fn recording_puts_the_newest_first_and_dedupes() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join(".datalib/recent-roots.json");
        let none = tmp.path().join("none");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        make_root(&a);
        make_root(&b);

        record_recent(&f, &a).unwrap();
        record_recent(&f, &b).unwrap();
        assert_eq!(
            paths(&libraries(&f, std::slice::from_ref(&none))),
            vec![b.clone(), a.clone()]
        );

        // Re-opening `a` moves it up; it does not appear twice.
        record_recent(&f, &a).unwrap();
        assert_eq!(
            paths(&libraries(&f, std::slice::from_ref(&none))),
            vec![a, b]
        );
    }

    #[test]
    fn recents_are_capped() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        for i in 0..(MAX_RECENTS + 4) {
            let d = tmp.path().join(format!("root{i}"));
            make_root(&d);
            record_recent(&f, &d).unwrap();
        }
        let got = libraries(&f, &[tmp.path().join("none")]);
        assert_eq!(got.len(), MAX_RECENTS);
        assert_eq!(
            got[0].path,
            tmp.path().join(format!("root{}", MAX_RECENTS + 3)),
            "newest first"
        );
    }

    /// A recent whose folder is gone stays listed as not found, so a
    /// remounted volume or a restored folder comes back on its own, and
    /// forgetting it is what takes it off.
    #[test]
    fn a_vanished_root_is_listed_as_not_found_until_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let none = tmp.path().join("none");
        let gone = tmp.path().join("gone");
        let kept = tmp.path().join("kept");
        make_root(&gone);
        make_root(&kept);
        record_recent(&f, &gone).unwrap();
        record_recent(&f, &kept).unwrap();
        std::fs::remove_dir_all(&gone).unwrap();

        assert_eq!(
            libraries(&f, std::slice::from_ref(&none)),
            vec![
                Library {
                    path: kept.clone(),
                    found: true
                },
                Library {
                    path: gone.clone(),
                    found: false
                },
            ]
        );
        forget_recent(&f, &gone).unwrap();
        assert_eq!(
            paths(&libraries(&f, std::slice::from_ref(&none))),
            vec![kept]
        );
    }

    /// Paths are round-tripped, not reconstructed. A line-oriented
    /// format would split this one in half and silently lose it.
    #[test]
    fn an_awkward_path_survives_the_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let weird = tmp.path().join("two\nlines \"quoted\"");
        make_root(&weird);
        record_recent(&f, &weird).unwrap();
        assert_eq!(
            paths(&libraries(&f, &[tmp.path().join("none")])),
            vec![weird]
        );
    }

    /// A library made in the libraries folder and never opened again is
    /// listed after the recent ones; one that is both is listed once.
    #[test]
    fn libraries_in_the_libraries_folder_are_listed_after_the_recent_ones() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let dir = libraries_dir(&tmp.path().join("home"));
        let work = dir.join("Work");
        let default = dir.join(DEFAULT_NAME);
        let elsewhere = tmp.path().join("elsewhere");
        make_root(&work);
        make_root(&default);
        make_root(&elsewhere);
        std::fs::create_dir_all(dir.join("not a library")).unwrap();
        record_recent(&f, &work).unwrap();
        record_recent(&f, &elsewhere).unwrap();

        assert_eq!(
            paths(&libraries(&f, std::slice::from_ref(&dir))),
            vec![elsewhere, work, default]
        );
    }

    /// The protected folder is a second libraries folder: what is in it
    /// is listed whether or not it was opened, and can be deleted rather
    /// than forgotten.
    #[test]
    fn a_second_libraries_folder_is_listed_and_deletable_like_the_first() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let dir = libraries_dir(&tmp.path().join("home"));
        let protected = tmp.path().join("container").join("Libraries");
        let work = dir.join("Work");
        let mail = protected.join("Mail");
        make_root(&work);
        make_root(&mail);
        let dirs = [dir.clone(), protected.clone()];

        assert_eq!(
            paths(&libraries(&f, &dirs)),
            vec![mail.clone(), work.clone()],
            "by name, not by folder"
        );
        assert!(deletable(&mail, &dirs));
        assert!(!forgettable(&mail, &dirs));
        assert!(
            !deletable(&mail, std::slice::from_ref(&dir)),
            "only where it is"
        );
    }

    /// The libraries folder's libraries are always listed, so forgetting
    /// one would not stick; one whose folder is gone can be, or it would
    /// sit on the list for good.
    #[test]
    fn only_a_library_outside_the_libraries_folder_or_gone_can_be_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = libraries_dir(&tmp.path().join("home"));
        let default = dir.join(DEFAULT_NAME);
        let nested = dir.join("nested").join("lib");
        let elsewhere = tmp.path().join("elsewhere");
        make_root(&default);
        make_root(&nested);
        make_root(&elsewhere);

        assert!(!forgettable(&default, std::slice::from_ref(&dir)));
        assert!(forgettable(&elsewhere, std::slice::from_ref(&dir)));
        assert!(forgettable(&nested, std::slice::from_ref(&dir)));
        assert!(forgettable(
            &dir.join("Deleted"),
            std::slice::from_ref(&dir)
        ));
    }

    /// Delete is offered for exactly the libraries Forget is not: the ones
    /// in the libraries folder. One elsewhere is never deleted from here.
    #[test]
    fn only_a_library_in_the_libraries_folder_can_be_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = libraries_dir(&tmp.path().join("home"));
        let default = dir.join(DEFAULT_NAME);
        let nested = dir.join("nested").join("lib");
        let elsewhere = tmp.path().join("elsewhere");
        make_root(&default);
        make_root(&nested);
        make_root(&elsewhere);
        std::fs::create_dir_all(dir.join("not a library")).unwrap();

        assert!(deletable(&default, std::slice::from_ref(&dir)));
        assert!(!deletable(&elsewhere, std::slice::from_ref(&dir)));
        assert!(!deletable(&nested, std::slice::from_ref(&dir)));
        assert!(!deletable(
            &dir.join("not a library"),
            std::slice::from_ref(&dir)
        ));
        assert!(!deletable(&dir.join("Deleted"), std::slice::from_ref(&dir)));
        assert!(!deletable(&dir, std::slice::from_ref(&dir)));
        for root in [&default, &nested, &elsewhere] {
            assert_ne!(
                deletable(root, std::slice::from_ref(&dir)),
                forgettable(root, std::slice::from_ref(&dir))
            );
        }
    }

    /// A library a server or a runner holds is in use for as long as the
    /// claim is held, and a lock file left behind by one that exited is
    /// not a claim.
    #[test]
    fn a_library_is_in_use_while_either_claim_is_held() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("lib");
        make_root(&root);
        assert!(!in_use(&root), "no lock files at all");

        std::fs::create_dir_all(root.join("system")).unwrap();
        for rel in HELD_WHILE_OPEN {
            std::fs::write(root.join(rel), "held by pid 1").unwrap();
        }
        assert!(!in_use(&root), "lock files nobody holds");

        for rel in HELD_WHILE_OPEN {
            let holder = std::fs::File::open(root.join(rel)).unwrap();
            holder.lock().unwrap();
            assert!(in_use(&root), "{rel} held");
            drop(holder);
            assert!(!in_use(&root), "{rel} let go");
        }
    }

    /// Only a library on the recent list moves. Each keeps its name, and
    /// the recent list keeps its order and names the new places.
    #[test]
    fn moving_from_documents_brings_each_library_and_repoints_the_recent_list() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let old = documents_libraries_dir(&tmp.path().join("Documents"));
        let dir = libraries_dir(&tmp.path().join("home"));
        let elsewhere = tmp.path().join("elsewhere");
        make_root(&old.join("Work"));
        make_root(&old.join(DEFAULT_NAME));
        make_root(&old.join("Never opened"));
        make_root(&old.join("Gone"));
        make_root(&elsewhere);
        for root in ["Work", "Gone", DEFAULT_NAME] {
            record_recent(&f, &old.join(root)).unwrap();
        }
        record_recent(&f, &elsewhere).unwrap();
        std::fs::remove_dir_all(old.join("Gone")).unwrap();
        assert_eq!(
            libraries_in_documents(&f, &old),
            vec![old.join(DEFAULT_NAME), old.join("Work")]
        );

        let moved = move_from_documents(&f, &old, &dir).unwrap();
        assert_eq!(moved, vec![dir.join(DEFAULT_NAME), dir.join("Work")]);
        assert!(dir.join("Work/config.toml").is_file());
        assert!(!old.join("Work").exists());
        assert!(old.join("Never opened").is_dir());
        assert_eq!(
            paths(&libraries(&f, std::slice::from_ref(&dir))),
            vec![
                elsewhere,
                dir.join(DEFAULT_NAME),
                old.join("Gone"),
                dir.join("Work")
            ]
        );
        assert!(libraries_in_documents(&f, &old).is_empty());
    }

    /// Before libraries each had a folder, the Datalib folder was the
    /// library; it becomes `Default`.
    #[test]
    fn a_library_at_the_old_folder_itself_moves_to_default() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let old = documents_libraries_dir(&tmp.path().join("Documents"));
        let dir = libraries_dir(&tmp.path().join("home"));
        make_root(&old);
        std::fs::create_dir_all(old.join("system")).unwrap();
        std::fs::write(old.join("system/api-token"), "t").unwrap();
        record_recent(&f, &old).unwrap();

        let moved = move_from_documents(&f, &old, &dir).unwrap();
        assert_eq!(moved, vec![dir.join(DEFAULT_NAME)]);
        assert!(dir.join(DEFAULT_NAME).join("system/api-token").is_file());
        assert!(!old.exists());
    }

    /// A config that spelled out its own folder as `data_root` would
    /// keep pointing at the old place after the move; that line goes.
    #[test]
    fn moving_drops_a_data_root_naming_the_old_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let old = documents_libraries_dir(&tmp.path().join("Documents"));
        let dir = libraries_dir(&tmp.path().join("home"));
        let work = old.join("Work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            work.join("config.toml"),
            format!(
                "data_root = \"{}\"\n\n[[groups]]\nid = \"x\"\ndata_root = \"{}\"\n",
                work.display(),
                work.display()
            ),
        )
        .unwrap();
        record_recent(&f, &work).unwrap();
        move_from_documents(&f, &old, &dir).unwrap();
        let text = std::fs::read_to_string(dir.join("Work/config.toml")).unwrap();
        assert_eq!(
            text,
            format!(
                "\n[[groups]]\nid = \"x\"\ndata_root = \"{}\"\n",
                work.display()
            ),
            "only the top-level line naming the old folder goes"
        );
    }

    /// A name already taken in the libraries folder is never merged
    /// into; that library stays in Documents.
    #[test]
    fn moving_leaves_a_library_whose_name_is_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let old = documents_libraries_dir(&tmp.path().join("Documents"));
        let dir = libraries_dir(&tmp.path().join("home"));
        make_root(&old.join("Work"));
        record_recent(&f, &old.join("Work")).unwrap();
        std::fs::create_dir_all(dir.join("Work")).unwrap();
        assert!(move_from_documents(&f, &old, &dir).unwrap().is_empty());
        assert!(old.join("Work/config.toml").is_file());
    }

    #[test]
    fn no_recent_library_in_documents_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let dir = libraries_dir(&tmp.path().join("home"));
        let moved = move_from_documents(&f, &tmp.path().join("Documents/Datalib"), &dir);
        assert!(moved.unwrap().is_empty());
    }

    #[test]
    fn an_empty_folder_is_not_a_data_root() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!is_data_root(tmp.path()));
        assert!(!is_data_root(&tmp.path().join("missing")));

        make_root(&tmp.path().join("with_toml"));
        assert!(is_data_root(&tmp.path().join("with_toml")));
    }

    /// A root whose config was deleted still holds the app's stores
    /// under `system/`, so it is not an empty folder.
    #[test]
    fn a_config_less_root_with_stores_still_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("stores_only");
        std::fs::create_dir_all(dir.join("system")).unwrap();
        assert!(is_data_root(&dir));
    }

    fn make_encrypted(dir: &Path) {
        std::fs::create_dir_all(dir.join(ENCRYPTED_VOLUME)).unwrap();
        std::fs::create_dir_all(dir.join(ENCRYPTED_DATA)).unwrap();
        std::fs::write(dir.join(UNLOCK_FILE), "{}").unwrap();
    }

    /// A locked encrypted library has no config and no `system/` to be
    /// known by, and is listed anyway, under its own name, with its
    /// server pointed at the volume's folder.
    #[test]
    fn a_locked_encrypted_library_is_listed_and_served_from_its_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = libraries_dir(tmp.path());
        let secret = dir.join("Secret");
        make_encrypted(&secret);
        make_root(&dir.join("Plain"));

        assert!(!is_data_root(&secret));
        assert!(is_library(&secret));
        let listed = libraries(&tmp.path().join("none.json"), std::slice::from_ref(&dir));
        assert_eq!(paths(&listed), vec![dir.join("Plain"), secret.clone()]);
        assert!(listed.iter().all(|l| l.found));
        assert!(deletable(&secret, std::slice::from_ref(&dir)));
        assert_eq!(classify(&secret), Target::Library);

        assert_eq!(server_root(&secret), secret.join("data"));
        assert_eq!(library_of(&secret.join("data")), secret);
        assert_eq!(server_root(&dir.join("Plain")), dir.join("Plain"));
        assert_eq!(library_of(&dir.join("Plain")), dir.join("Plain"));
    }

    /// An encrypted library made today: its volume, its unlock file and the
    /// folder the volume is attached at, all inside the `.datalib` folder.
    #[test]
    fn an_encrypted_library_goes_in_a_folder_with_the_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = libraries_dir(&home);
        let secret = resolve_new("Secret", &home, &dir).unwrap();
        assert_eq!(secret, dir.join("Secret.datalib"));
        make_encrypted(&secret);
        assert!(is_library(&secret));
        assert_eq!(display_name(&secret), "Secret");
        assert_eq!(server_root(&secret), secret.join("data"));
        assert_eq!(library_of(&secret.join("data")), secret);
        assert_eq!(resolve_new("Secret", &home, &dir), Some(secret.clone()));
        assert_eq!(
            paths(&libraries(
                &tmp.path().join("none.json"),
                std::slice::from_ref(&dir)
            )),
            vec![secret]
        );
    }

    /// Only both files make one: a folder holding a disk image of its own
    /// is somebody's, not a library.
    #[test]
    fn a_volume_without_its_unlock_file_is_not_a_library() {
        let tmp = tempfile::tempdir().unwrap();
        let half = tmp.path().join("Half");
        std::fs::create_dir_all(half.join(ENCRYPTED_VOLUME)).unwrap();
        assert!(!is_library(&half));
        assert_eq!(classify(&half), Target::Occupied);
        let data = half.join(ENCRYPTED_DATA);
        assert_eq!(
            library_of(&data),
            data,
            "a folder named data elsewhere is its own root"
        );
    }

    #[test]
    fn default_is_suggested_while_no_library_has_that_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = libraries_dir(&tmp.path().join("home"));
        assert_eq!(suggested_name(&dir), DEFAULT_NAME);
        make_root(&dir.join(DEFAULT_NAME));
        assert_eq!(suggested_name(&dir), "");
        std::fs::remove_dir_all(dir.join(DEFAULT_NAME)).unwrap();
        assert_eq!(
            suggested_name(&dir),
            DEFAULT_NAME,
            "deleted, so offered again"
        );
        make_root(&dir.join("Default.datalib"));
        assert_eq!(suggested_name(&dir), "");
    }

    #[test]
    fn a_name_goes_in_the_libraries_folder_and_a_path_is_taken_as_it_is() {
        let home = Path::new("/Users/x");
        let dir = Path::new("/Users/x/Datalib");
        assert_eq!(resolve_new("  ", home, dir), None);
        assert_eq!(
            resolve_new("Work", home, dir),
            Some(dir.join("Work.datalib"))
        );
        assert_eq!(
            resolve_new(" Photo archive ", home, dir),
            Some(dir.join("Photo archive.datalib"))
        );
        assert_eq!(
            resolve_new("Work.datalib", home, dir),
            Some(dir.join("Work.datalib")),
            "typed with the extension, it gets no second one"
        );
        assert_eq!(
            resolve_new("Work.Datalib", home, dir),
            Some(dir.join("Work.Datalib"))
        );
        assert_eq!(
            resolve_new("~/Work/datalib", home, dir),
            Some(home.join("Work/datalib.datalib"))
        );
        assert_eq!(resolve_new("~", home, dir), Some(home.to_path_buf()));
        assert_eq!(
            resolve_new("/Volumes/Archive/lib", home, dir),
            Some(PathBuf::from("/Volumes/Archive/lib.datalib"))
        );
    }

    /// A library made before the extension is found by the name it has,
    /// not offered a second folder beside it.
    #[test]
    fn a_name_finds_a_library_made_without_the_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = libraries_dir(&home);
        make_root(&dir.join("Work"));
        assert_eq!(resolve_new("Work", &home, &dir), Some(dir.join("Work")));
        assert_eq!(classify(&dir.join("Work")), Target::Library);
        assert_eq!(
            resolve_new("Play", &home, &dir),
            Some(dir.join("Play.datalib"))
        );
        let elsewhere = tmp.path().join("old");
        make_root(&elsewhere);
        assert_eq!(
            resolve_new(&elsewhere.to_string_lossy(), &home, &dir),
            Some(elsewhere)
        );
    }

    #[test]
    fn create_elsewhere_puts_the_named_library_in_the_folder_picked() {
        let picked = Path::new("/Volumes/Archive");
        for (field, made) in [
            ("", "Default.datalib"),
            ("  ", "Default.datalib"),
            ("~", "Default.datalib"),
            ("Work", "Work.datalib"),
            ("Work.datalib", "Work.datalib"),
            ("~/Datalib/Photos", "Photos.datalib"),
            ("/Users/x/Mail.datalib", "Mail.datalib"),
        ] {
            assert_eq!(library_in(picked, field), picked.join(made), "{field:?}");
        }
    }

    /// A library opened from Finder: the open one only comes to the
    /// front, however its path is spelled.
    #[test]
    fn opening_a_folder_from_another_app() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("Work.datalib");
        make_root(&lib);
        let other = tmp.path().join("Play.datalib");
        std::fs::create_dir_all(&other).unwrap();
        let file = tmp.path().join("notes.datalib");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(opening(&lib, None), Opening::Open);
        assert_eq!(opening(&lib, Some(&lib)), Opening::AlreadyOpen);
        assert_eq!(
            opening(&tmp.path().join(".").join("Work.datalib"), Some(&lib)),
            Opening::AlreadyOpen
        );
        assert_eq!(opening(&other, Some(&lib)), Opening::Open);
        assert_eq!(opening(&file, None), Opening::NotAFolder);
        assert_eq!(
            opening(&tmp.path().join("gone.datalib"), None),
            Opening::NotAFolder
        );
    }

    /// A `.datalib` folder from a download, double-clicked in Finder or
    /// named to `open` by another program, starts the programs its config
    /// names. It opens without a question only when the libraries screen
    /// already lists it.
    #[test]
    fn only_a_listed_library_opens_unasked() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let dir = libraries_dir(&tmp.path().join("home"));
        let in_dir = dir.join("Work.datalib");
        let recent = tmp.path().join("elsewhere").join("Old.datalib");
        let downloaded = tmp.path().join("Downloads").join("Notes.datalib");
        let empty = tmp.path().join("Empty.datalib");
        make_root(&in_dir);
        make_root(&recent);
        make_root(&downloaded);
        std::fs::create_dir_all(&empty).unwrap();
        record_recent(&f, &recent).unwrap();
        let dirs = std::slice::from_ref(&dir);

        assert!(opens_unasked(&in_dir, &f, dirs, None));
        assert!(opens_unasked(&recent, &f, dirs, None));
        assert!(opens_unasked(
            &recent.parent().unwrap().join(".").join("Old.datalib"),
            &f,
            dirs,
            None
        ));
        assert!(!opens_unasked(&downloaded, &f, dirs, None));
        assert!(!opens_unasked(&empty, &f, dirs, None));
        assert!(!opens_unasked(&tmp.path().join("gone"), &f, dirs, None));
    }

    /// Any program can write the recent list and `~/Datalib`, so once
    /// there is a protected folder only a library inside it opens
    /// unasked: the app's children can read that folder.
    #[test]
    fn with_a_protected_folder_only_its_libraries_open_unasked() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("recent-roots.json");
        let dir = libraries_dir(&tmp.path().join("home"));
        let protected = tmp.path().join("container").join("Libraries");
        let mine = protected.join("Mine.datalib");
        let listed = dir.join("Work.datalib");
        let nested = protected.join("Mine.datalib").join("inner.datalib");
        make_root(&mine);
        make_root(&listed);
        make_root(&nested);
        record_recent(&f, &listed).unwrap();
        let dirs = [dir.clone(), protected.clone()];

        assert!(opens_unasked(&mine, &f, &dirs, Some(&protected)));
        assert!(!opens_unasked(&listed, &f, &dirs, Some(&protected)));
        assert!(!opens_unasked(&nested, &f, &dirs, Some(&protected)));
        assert!(!opens_unasked(
            &protected.join("..").join("Libraries").join("Mine.datalib"),
            &f,
            &dirs,
            Some(&protected)
        ));
        #[cfg(unix)]
        {
            let link = protected.join("Link.datalib");
            std::os::unix::fs::symlink(&listed, &link).unwrap();
            assert!(!opens_unasked(&link, &f, &dirs, Some(&protected)));
        }
    }

    /// A folder holding somebody's files is never adopted and written
    /// into; an empty one, or one not there yet, is where a library goes.
    #[test]
    fn classify_tells_a_new_folder_from_a_library_and_from_someone_elses() {
        let tmp = tempfile::tempdir().unwrap();
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let notes = tmp.path().join("notes");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join("todo.txt"), "mine").unwrap();
        let lib = tmp.path().join("lib");
        make_root(&lib);
        let file = tmp.path().join("file");
        std::fs::write(&file, "x").unwrap();

        assert_eq!(classify(&tmp.path().join("missing")), Target::New);
        assert_eq!(classify(&empty), Target::New);
        assert_eq!(classify(&lib), Target::Library);
        assert_eq!(classify(&notes), Target::Occupied);
        assert_eq!(classify(&file), Target::NotAFolder);
    }

    #[test]
    fn paths_under_home_are_shown_from_the_tilde() {
        let home = Path::new("/Users/x");
        assert_eq!(tilde(Path::new("/Users/x/Work/lib"), home), "~/Work/lib");
        assert_eq!(tilde(home, home), "~");
        assert_eq!(tilde(Path::new("/Volumes/A"), home), "/Volumes/A");
    }

    #[test]
    fn a_root_is_listed_under_its_folder_name() {
        assert_eq!(display_name(Path::new("/a/b/Work Library")), "Work Library");
        assert_eq!(display_name(Path::new("/a/b/Work.datalib")), "Work");
        assert_eq!(display_name(Path::new("/a/b/v1.2.datalib")), "v1.2");
        assert_eq!(display_name(Path::new("/a/b/v1.2")), "v1.2");
        assert_eq!(display_name(Path::new("/")), "/");
    }

    #[test]
    fn the_summary_is_read_from_the_server_file() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(summary(tmp.path()), None);
        std::fs::create_dir_all(tmp.path().join("system")).unwrap();
        std::fs::write(
            tmp.path().join("system/library-summary.json"),
            r#"{"sources": 4, "bytes": 1024, "last_synced_at": null}"#,
        )
        .unwrap();
        assert_eq!(summary(tmp.path()).unwrap()["sources"], 4);
    }

    /// A path naming the libraries folder's parent, or a symlink into
    /// someone else's folder, must not be offered for deletion: a
    /// delete moves whatever it names to the Trash.
    #[test]
    fn only_a_plain_folder_inside_the_libraries_folder_is_deletable() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let dir = libraries_dir(&home);
        make_root(&home);
        make_root(&dir.join("Default"));
        let up = dir.join("..");
        assert_eq!(
            up.parent(),
            Some(dir.as_path()),
            "the text test alone passes"
        );
        assert!(is_data_root(&up));
        assert!(!deletable(&up, std::slice::from_ref(&dir)));
        assert!(forgettable(&up, std::slice::from_ref(&dir)));

        let outside = tmp.path().join("elsewhere");
        make_root(&outside);
        #[cfg(unix)]
        {
            let link = dir.join("Linked");
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            assert!(is_data_root(&link));
            assert!(!deletable(&link, std::slice::from_ref(&dir)));
            assert!(forgettable(&link, std::slice::from_ref(&dir)));
        }
        assert!(deletable(&dir.join("Default"), std::slice::from_ref(&dir)));
    }

    #[cfg(unix)]
    #[test]
    fn a_new_library_and_the_libraries_folder_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let dir = libraries_dir(&home);

        let named = dir.join(DEFAULT_NAME);
        create_library_dir(&named, &dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&named), 0o700);

        let typed = tmp.path().join("projects").join("lib");
        create_library_dir(&typed, &dir).unwrap();
        assert_eq!(mode(&typed), 0o700);
        let plain = tmp.path().join("plain");
        std::fs::create_dir(&plain).unwrap();
        assert_eq!(
            mode(&tmp.path().join("projects")),
            mode(&plain),
            "a person's own folder keeps the default mode"
        );

        create_library_dir(&named, &dir).unwrap();
        assert_eq!(mode(&named), 0o700, "creating it again is a no-op");
    }
}
