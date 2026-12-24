//! The files a step read beside its inputs, each by the hash it reported:
//! the step is due again once one holds something else.

use std::path::Path;

use datalib_step_protocol::{file_hash, ReadFiles};

/// The files that no longer hold what the step read. One that cannot be
/// read counts: the step will say what is wrong with it.
pub fn moved(root: &Path, read: &ReadFiles) -> Vec<String> {
    let as_read = |path: &String, was: &Option<String>| {
        file_hash(&root.join(path)).is_ok_and(|now| now == *was)
    };
    let moved = read.iter().filter(|(path, was)| !as_read(path, was));
    moved.map(|(path, _)| path.clone()).collect()
}

/// A file whose reported hash cannot be its own: it had `moved` before the
/// run, and the run still reports the hash it had `before`. Such a step
/// would be due for ever.
pub fn misreported<'a>(
    root: &Path,
    before: &ReadFiles,
    moved_before_the_run: &'a [String],
    reported: &ReadFiles,
) -> Option<&'a str> {
    let still = moved(root, reported);
    let wrong = |path: &&String| {
        still.contains(path)
            && before.contains_key(*path)
            && before.get(*path) == reported.get(*path)
    };
    moved_before_the_run.iter().find(wrong).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_now(root: &Path) -> ReadFiles {
        [("f".to_string(), file_hash(&root.join("f")).unwrap())].into()
    }

    #[test]
    fn a_file_has_moved_once_it_holds_something_else() {
        let td = tempfile::tempdir().unwrap();
        let (root, f) = (td.path(), td.path().join("f"));

        let absent = read_now(root);
        assert!(moved(root, &absent).is_empty());
        std::fs::write(&f, "one").unwrap();
        assert_eq!(moved(root, &absent), ["f"], "it came to be");

        let read = read_now(root);
        let written = std::fs::metadata(&f).unwrap().modified().unwrap();
        std::fs::write(&f, "two").unwrap();
        let file = std::fs::File::options().write(true).open(&f).unwrap();
        file.set_modified(written).unwrap();
        assert_eq!(moved(root, &read), ["f"], "the same size, at the same time");

        std::fs::remove_file(&f).unwrap();
        assert_eq!(moved(root, &read), ["f"], "it is gone");
        std::fs::write(&f, "one").unwrap();
        assert!(moved(root, &read).is_empty(), "written again as it was");
    }

    #[test]
    fn a_hash_the_file_cannot_have_had_is_misreported() {
        let td = tempfile::tempdir().unwrap();
        let (root, f) = (td.path(), td.path().join("f"));
        std::fs::write(&f, "one").unwrap();
        let one = read_now(root);
        std::fs::write(&f, "two").unwrap();
        let two = read_now(root);
        let was_moved = moved(root, &one);

        assert_eq!(misreported(root, &one, &was_moved, &one), Some("f"));
        assert_eq!(misreported(root, &one, &was_moved, &two), None);
        std::fs::write(&f, "an edit as it ran").unwrap();
        assert_eq!(misreported(root, &one, &was_moved, &two), None);
        assert_eq!(
            misreported(root, &two, &[], &two),
            None,
            "it moved as it ran"
        );
    }
}
