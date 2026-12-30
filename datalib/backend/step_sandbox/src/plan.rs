//! Which file and folder Windows gives what, for one library's held
//! processes: `windows.rs` puts it on them. On a mac a profile names paths
//! and the last rule wins; Windows keeps permissions on the files, with
//! nothing that takes back what a folder above gives, so a folder holding
//! something refused is given nothing whole, and each thing in it its own.

use std::path::{Path, PathBuf};

use crate::Writes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Give {
    /// The folder and everything in it, now and later, or the file.
    Write,
    /// The same, read only.
    Read,
    /// The folder's own list of names, and the files directly in it.
    List,
    /// The folder's own list of names, and nothing in it.
    Names,
    /// Nothing: not to be read.
    Nothing,
}

/// What is at a path, as the plan needs to know it.
pub(crate) trait Tree {
    /// The paths directly in `dir`.
    fn children(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>>;
}

pub(crate) fn plan(
    writes: &Writes,
    readable: &[PathBuf],
    tree: &dyn Tree,
) -> std::io::Result<Vec<(PathBuf, Give)>> {
    let mut out = Vec::new();
    for dir in readable {
        out.push((dir.clone(), Give::Read));
    }
    for dir in &writes.allowed {
        give(writes, dir, tree, &mut out)?;
    }
    Ok(out)
}

fn give(
    writes: &Writes,
    path: &Path,
    tree: &dyn Tree,
    out: &mut Vec<(PathBuf, Give)>,
) -> std::io::Result<()> {
    if writes.unreadable.iter().any(|p| p == path) {
        out.push((path.to_path_buf(), Give::Nothing));
        return Ok(());
    }
    if writes.refused.iter().any(|p| p == path) {
        out.push((path.to_path_buf(), Give::Read));
        return Ok(());
    }
    let within = |held: &[PathBuf]| held.iter().any(|p| p.starts_with(path));
    if !within(&writes.refused) && !within(&writes.unreadable) {
        out.push((path.to_path_buf(), Give::Write));
        return Ok(());
    }
    let hides_a_file = writes.unreadable.iter().any(|p| p.parent() == Some(path));
    let own = if hides_a_file {
        Give::Names
    } else {
        Give::List
    };
    out.push((path.to_path_buf(), own));
    for child in tree.children(path)? {
        give(writes, &child, tree, out)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    struct Fake(Vec<&'static str>);

    impl Tree for Fake {
        fn children(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
            let paths = self.0.iter().map(PathBuf::from);
            Ok(paths.filter(|p| p.parent() == Some(dir)).collect())
        }
    }

    fn planned(tree: Vec<&'static str>) -> BTreeMap<String, Give> {
        let writes = Writes {
            allowed: vec!["/lib".into(), "/cache".into()],
            refused: vec![
                "/lib/config.toml".into(),
                "/lib/config.toml.bak".into(),
                "/lib/system/bin".into(),
                "/lib/system/api-token".into(),
            ],
            unreadable: vec!["/lib/system/api-token".into()],
            ..Writes::default()
        };
        plan(&writes, &["/programs".into()], &Fake(tree))
            .unwrap()
            .into_iter()
            .map(|(p, g)| (p.to_str().unwrap().to_string(), g))
            .collect()
    }

    /// A source's folder is written whole. The library's own folder and
    /// `system` are not, since what is given whole reaches what a program
    /// puts there later, a new `config.toml` or token included.
    #[test]
    fn a_folder_that_holds_something_refused_is_never_given_whole() {
        let got = planned(vec![
            "/lib/config.toml",
            "/lib/contacts",
            "/lib/system",
            "/lib/system/bin",
            "/lib/system/api-token",
            "/lib/system/frontend",
        ]);
        let want = BTreeMap::from(
            [
                ("/programs", Give::Read),
                ("/cache", Give::Write),
                ("/lib", Give::List),
                ("/lib/config.toml", Give::Read),
                ("/lib/contacts", Give::Write),
                ("/lib/system", Give::Names),
                ("/lib/system/bin", Give::Read),
                ("/lib/system/api-token", Give::Nothing),
                ("/lib/system/frontend", Give::Write),
            ]
            .map(|(p, g)| (p.to_string(), g)),
        );
        assert_eq!(got, want);
    }

    /// A refused file that is not there yet still keeps its folder from
    /// being given whole.
    #[test]
    fn a_refused_file_not_there_yet_holds_its_folder_back() {
        let got = planned(vec!["/lib/contacts"]);
        assert_eq!(got["/lib"], Give::List);
        assert_eq!(got["/lib/contacts"], Give::Write);
    }
}
