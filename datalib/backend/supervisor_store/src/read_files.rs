//! The files a step read beside its inputs, each with a stamp of how it
//! stood: a step is due again once one of them moves. The loop stamps
//! them; whoever changes such a file asks here whose run that calls for.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::record::LoopState;

/// No file's stamp, so the step it is recorded for is due.
const MOVED_MEANWHILE: &str = "changed while the step ran";

/// Path under the data root → its stamp.
pub type ReadFiles = BTreeMap<String, String>;

fn stamp(root: &Path, path: &str) -> (String, Option<SystemTime>) {
    match std::fs::metadata(root.join(path)) {
        Ok(meta) => {
            let modified = meta.modified().ok();
            let since = modified.and_then(|m| m.duration_since(UNIX_EPOCH).ok());
            let nanos = since.unwrap_or_default().as_nanos();
            (format!("{} bytes, {nanos}", meta.len()), modified)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ("absent".into(), None),
        Err(e) => (format!("unreadable: {}", e.kind()), None),
    }
}

/// `paths` as they stand after a run that started at `started`. One
/// written since then may not be what the run read.
pub fn after_a_run<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a str>,
    started: SystemTime,
) -> ReadFiles {
    let stamped = paths.into_iter().map(|path| {
        let (stamp, modified) = stamp(root, path);
        let meanwhile = modified.is_some_and(|m| m >= started);
        let stamp = if meanwhile {
            MOVED_MEANWHILE.to_string()
        } else {
            stamp
        };
        (path.to_string(), stamp)
    });
    stamped.collect()
}

pub fn moved(root: &Path, read: &ReadFiles) -> bool {
    read.iter().any(|(path, was)| stamp(root, path).0 != *was)
}

/// The steps a file has moved under since their last success, but for the
/// ones turned off.
pub fn readers_to_run(root: &Path, state: &LoopState) -> Vec<String> {
    let due = |s: &crate::record::StepRow| s.turned_off_by.is_none() && moved(root, &s.read_files);
    let steps = state.steps.iter().filter(|(_, s)| due(s));
    steps.map(|(id, _)| id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_file_that_changes_comes_to_be_or_goes_has_moved() {
        let td = tempfile::tempdir().unwrap();
        let root = td.path();
        let write = |text: &str, at: SystemTime| {
            let file = std::fs::File::create(root.join("f")).unwrap();
            std::io::Write::write_all(&mut &file, text.as_bytes()).unwrap();
            file.set_modified(at).unwrap();
        };
        let run = SystemTime::now();
        let before = run - Duration::from_secs(60);

        let absent = after_a_run(root, ["f"], run);
        assert!(!moved(root, &absent));
        write("one", before);
        assert!(moved(root, &absent), "it came to be");

        let read = after_a_run(root, ["f"], run);
        assert!(!moved(root, &read));
        write("two", before + Duration::from_nanos(1000));
        assert!(moved(root, &read), "the same size, written later");
        write("one", before);
        assert!(!moved(root, &read));
        std::fs::remove_file(root.join("f")).unwrap();
        assert!(moved(root, &read), "it is gone");
    }

    /// The run may have read it before the write.
    #[test]
    fn a_file_written_while_the_step_ran_counts_as_moved() {
        let td = tempfile::tempdir().unwrap();
        std::fs::write(td.path().join("f"), "x").unwrap();
        let started = SystemTime::now() - Duration::from_secs(60);
        assert!(moved(td.path(), &after_a_run(td.path(), ["f"], started)));
    }
}
