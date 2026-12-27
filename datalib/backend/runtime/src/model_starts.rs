//! How long the search model took to start on a mac's GPU, the last few
//! times in this library, and whether every one was slow. Metal compiles
//! the model's shaders at a start and keeps them (`com.apple.metal` in the
//! user's cache folder), so one slow start is usual after an update and
//! several in a row mean they are not being kept: a sandbox refused the
//! folder for months, at five seconds a start, and nobody noticed.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A start slower than this compiled its shaders. On an M-series Mac one
/// that did took 5.1 to 5.8 s and one that did not 0.3 to 0.6 s.
const SLOW: Duration = Duration::from_secs(2);

/// How many starts in a row must be slow, and how many are kept.
const IN_A_ROW: usize = 3;

/// Under `system/`: the milliseconds each start took, one a line, the
/// newest last.
pub const FILE: &str = "model-start-ms";

fn file(data_root: &Path) -> PathBuf {
    data_root.join(crate::layout::SYSTEM_DIR).join(FILE)
}

/// Keeps how long a start on `device` took. Only Metal's are kept: it is
/// the one that compiles as it starts. Two processes at once may lose one
/// of the two, which only puts the warning off.
pub fn record(data_root: &Path, device: &str, took: Duration) -> io::Result<()> {
    if !device.starts_with("MTL") {
        return Ok(());
    }
    let file = file(data_root);
    let mut starts = read(&file)?;
    starts.push(took);
    let kept = &starts[starts.len().saturating_sub(IN_A_ROW)..];
    let text: String = kept
        .iter()
        .map(|t| format!("{}\n", t.as_millis()))
        .collect();
    crate::atomic::write(&file, text.as_bytes())
}

/// How long the latest start took, when it and the ones before it were all
/// slow.
pub fn always_slow(data_root: &Path) -> io::Result<Option<Duration>> {
    Ok(slow_in_a_row(&read(&file(data_root))?))
}

fn slow_in_a_row(starts: &[Duration]) -> Option<Duration> {
    let latest = &starts[starts.len().checked_sub(IN_A_ROW)?..];
    latest
        .iter()
        .all(|t| *t > SLOW)
        .then(|| latest.last().copied())?
}

fn read(file: &Path) -> io::Result<Vec<Duration>> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    text.lines()
        .map(|line| {
            line.parse().map(Duration::from_millis).map_err(|_| {
                let said = format!("{}: {line:?} is not a number of ms", file.display());
                io::Error::new(io::ErrorKind::InvalidData, said)
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(starts: &[(&str, u64)]) -> Option<Duration> {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("system")).unwrap();
        for (device, ms) in starts {
            record(root.path(), device, Duration::from_millis(*ms)).unwrap();
        }
        always_slow(root.path()).unwrap()
    }

    #[test]
    fn only_slow_starts_in_a_row_are_said() {
        assert_eq!(after(&[]), None);
        // An update compiles once.
        assert_eq!(after(&[("MTL0", 5_600), ("MTL0", 330)]), None);
        assert_eq!(after(&[("MTL0", 5_600), ("MTL0", 5_200)]), None);
        let slow = [("MTL0", 5_600), ("MTL0", 5_200), ("MTL0", 5_100)];
        assert_eq!(after(&slow), Some(Duration::from_millis(5_100)));
        // Fixed: the first quick one says so.
        let fixed = [&slow[..], &[("MTL0", 330)]].concat();
        assert_eq!(after(&fixed), None);
    }

    /// A slow CPU or CUDA start has compiled nothing.
    #[test]
    fn only_metals_starts_are_kept() {
        assert_eq!(after(&[("CPU", 9_000); 3]), None);
        assert_eq!(after(&[("CUDA0", 9_000); 3]), None);
    }
}
