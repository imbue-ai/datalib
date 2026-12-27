//! The files a step reads that no step writes, told by what they hold, so
//! that neither a clock nor a copy of the library makes one look changed.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::Path;

/// Path under the data root → [`file_hash`] as it was before the read.
pub type ReadFiles = BTreeMap<String, Option<String>>;

/// The BLAKE3 of a file, in lowercase hex; `None` where there is no file.
pub fn file_hash(path: &Path) -> std::io::Result<Option<String>> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let hash = blake3::Hasher::new().update_reader(file)?.finalize();
    Ok(Some(hash.to_hex().to_string()))
}

/// Whether a file no longer holds what the step read. One that cannot be
/// read counts: the step will say what is wrong with it.
pub fn any_moved(root: &Path, read: &ReadFiles) -> bool {
    read.iter()
        .any(|(path, was)| !file_hash(&root.join(path)).is_ok_and(|now| now == *was))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_moved_once_it_holds_something_else() {
        let td = tempfile::tempdir().unwrap();
        let (root, f) = (td.path(), td.path().join("f"));
        let read_now = || ReadFiles::from([("f".into(), file_hash(&f).unwrap())]);

        let absent = read_now();
        assert!(!any_moved(root, &absent));
        std::fs::write(&f, "one").unwrap();
        assert!(any_moved(root, &absent), "it came to be");
        let one = read_now();
        std::fs::write(&f, "two").unwrap();
        assert!(any_moved(root, &one));
        std::fs::remove_file(&f).unwrap();
        assert!(any_moved(root, &one), "it is gone");
        std::fs::write(&f, "one").unwrap();
        assert!(!any_moved(root, &one), "written again as it was");
    }
}
