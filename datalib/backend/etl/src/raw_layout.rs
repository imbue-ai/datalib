//! The on-disk shape of a per-source raw store directory.

use std::path::{Path, PathBuf};

pub use datalib_runtime::layout::{BLOBS_DB, ENTITIES_DB};

pub fn entities_db(raw_dir: &Path) -> PathBuf {
    raw_dir.join(ENTITIES_DB)
}

pub fn blobs_db(raw_dir: &Path) -> PathBuf {
    raw_dir.join(BLOBS_DB)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_join_inside_the_raw_dir() {
        let dir = Path::new("/tmp/raw/slack");
        assert_eq!(
            entities_db(dir),
            PathBuf::from("/tmp/raw/slack/entities.doltlite_db")
        );
        assert_eq!(blobs_db(dir), PathBuf::from("/tmp/raw/slack/blobs.sqlite"));
    }
}
