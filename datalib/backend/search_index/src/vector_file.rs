//! The vectors file beside the inference cache: every embedded chunk's
//! unit vector in half precision, `dim` values each, little-endian, laid
//! end to end with no header. Slot `n` is the `n`-th vector. The cache's
//! `vector_file` row says which file is current (its generation), how
//! many values a vector has, and how many slots are committed; a byte
//! past the committed end is one an interrupted writer left, which the
//! next writer cuts off. A committed byte never changes and the file
//! never shrinks below its committed length, which is what makes mapping
//! it safe (README.md §"The vectors file").

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_sql::sql;
use sqlx::SqliteConnection;

#[cfg(not(target_endian = "little"))]
compile_error!("the vectors file is little-endian and is read in place");

pub(crate) const DDL: &str = "CREATE TABLE IF NOT EXISTS vector_file (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        generation INTEGER NOT NULL,
        dim INTEGER NOT NULL,
        committed_slots INTEGER NOT NULL
    )";

/// Bytes a value takes in the file.
const VALUE_BYTES: u64 = 2;

/// The file a cache names, and how much of it is committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Committed {
    pub generation: i64,
    pub dim: usize,
    pub slots: u64,
}

impl Committed {
    fn bytes(&self) -> u64 {
        self.slots * self.dim as u64 * VALUE_BYTES
    }
}

/// The file of `generation` beside the cache at `cache`.
pub fn path(cache: &Path, generation: i64) -> PathBuf {
    cache.with_file_name(format!("vectors.{generation}.f16"))
}

/// The generation a file beside the cache is, by its name.
fn generation_of(name: &str) -> Option<i64> {
    name.strip_prefix("vectors.")?
        .strip_suffix(".f16")?
        .parse()
        .ok()
}

pub(crate) async fn read(conn: &mut SqliteConnection) -> Result<Option<Committed>> {
    let row: Option<(i64, i64, i64)> = sql!(
        "search_index.vector_file.read_committed",
        "SELECT generation, dim, committed_slots FROM vector_file WHERE id = 1"
    )
    .query_as()
    .fetch_optional(&mut *conn)
    .await
    .context("read which vectors file is committed")?;
    row.map(|(generation, dim, slots)| {
        Ok(Committed {
            generation,
            dim: usize::try_from(dim)?,
            slots: u64::try_from(slots)?,
        })
    })
    .transpose()
}

pub(crate) async fn write(conn: &mut SqliteConnection, at: &Committed) -> Result<()> {
    sql!(
        "search_index.vector_file.write_committed",
        "INSERT INTO vector_file (id, generation, dim, committed_slots) VALUES (1, ?, ?, ?) \
         ON CONFLICT (id) DO UPDATE SET generation = excluded.generation, \
           dim = excluded.dim, committed_slots = excluded.committed_slots"
    )
    .query()
    .bind(at.generation)
    .bind(i64::try_from(at.dim)?)
    .bind(i64::try_from(at.slots)?)
    .execute(&mut *conn)
    .await
    .context("record the committed vectors")?;
    Ok(())
}

/// Cuts the file `at` names to its committed length, which drops what an
/// interrupted writer left past it, then appends `values` and syncs them
/// to disk. The caller commits the new length after this returns.
pub(crate) fn append(cache: &Path, at: &Committed, values: &[u16]) -> Result<()> {
    let path = path(cache, at.generation);
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    let have = file.metadata()?.len();
    if have < at.bytes() {
        bail!(
            "{} is {have} bytes, and the inference cache has {} of it committed",
            path.display(),
            at.bytes()
        );
    }
    file.set_len(at.bytes())
        .with_context(|| format!("cut {} to its committed length", path.display()))?;
    let mut out = BufWriter::new(&file);
    std::io::Seek::seek(&mut out, std::io::SeekFrom::End(0))?;
    for value in values {
        out.write_all(&value.to_le_bytes())?;
    }
    out.flush()
        .with_context(|| format!("append to {}", path.display()))?;
    drop(out);
    file.sync_data()
        .with_context(|| format!("sync {}", path.display()))
}

/// Writes the file of `to` holding the vectors of `from`'s `slots`, in
/// that order, and syncs it to disk.
pub(crate) fn copy_slots(from: &Mapped, cache: &Path, to: i64, slots: &[u32]) -> Result<()> {
    let path = path(cache, to);
    let file = File::create(&path).with_context(|| format!("create {}", path.display()))?;
    let mut out = BufWriter::new(&file);
    for slot in slots {
        for value in from.slot(*slot)? {
            out.write_all(&value.to_le_bytes())?;
        }
    }
    out.flush()
        .with_context(|| format!("write {}", path.display()))?;
    drop(out);
    file.sync_data()
        .with_context(|| format!("sync {}", path.display()))
}

/// Deletes every vectors file beside `cache` but the one of `keep`: an
/// older generation a compaction stopped before deleting, or a newer one
/// it stopped before committing. Only while holding the cache's write
/// lock: a compaction holds it from before it writes the next generation
/// until it commits it, so without the lock a file being written is
/// deleted, and the compaction commits a file that is gone.
pub(crate) fn remove_others(cache: &Path, keep: Option<i64>) {
    remove_where(cache, |generation| Some(generation) != keep);
}

/// Deletes every vectors file beside `cache` of a generation below
/// `than`. Safe without the write lock: a generation once replaced is
/// never written again, since a compaction writes the one above the
/// generation committed.
pub(crate) fn remove_older(cache: &Path, than: i64) {
    remove_where(cache, |generation| generation < than);
}

fn remove_where(cache: &Path, gone: impl Fn(i64) -> bool) {
    let Some(dir) = cache.parent() else {
        return;
    };
    let Ok(listing) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name();
        let Some(generation) = name.to_str().and_then(generation_of) else {
            continue;
        };
        if !gone(generation) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => tracing::info!(
                file = %entry.path().display(),
                "deleted a vectors file the inference cache does not name"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(
                file = %entry.path().display(),
                error = %e,
                "could not delete a vectors file the inference cache does not name"
            ),
        }
    }
}

/// Copies the inference cache at `from` to `to` with its vectors files,
/// each writable: what a test or a fixture does to hand a cache over.
pub fn copy_cache(from: &Path, to: &Path) -> Result<()> {
    let copy = |from: &Path, to: &Path| -> Result<()> {
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // `fs::copy` keeps the mode, and a Bazel input is read-only.
        std::fs::write(to, std::fs::read(from)?)
            .with_context(|| format!("copy {} to {}", from.display(), to.display()))
    };
    copy(from, to)?;
    let dir = from.parent().context("a cache in no folder")?;
    for entry in std::fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        if let Some(generation) = name.to_str().and_then(generation_of) {
            copy(&entry.path(), &path(to, generation))?;
        }
    }
    Ok(())
}

/// The file a reader asked for is gone: a compaction committed a new
/// generation, and deleted this one, between the reader reading the
/// generation and opening its file. Reading again finds the new one.
#[derive(Debug)]
pub struct GenerationGone(pub PathBuf);

impl std::fmt::Display for GenerationGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} is gone: the inference cache names it, and it was deleted or replaced",
            self.0.display()
        )
    }
}

impl std::error::Error for GenerationGone {}

/// The committed part of a vectors file, mapped read-only.
pub struct Mapped {
    pub at: Committed,
    map: Option<memmap2::Mmap>,
}

impl std::fmt::Debug for Mapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mapped").field("at", &self.at).finish()
    }
}

impl Mapped {
    pub fn open(cache: &Path, at: &Committed) -> Result<Mapped> {
        let path = path(cache, at.generation);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && at.slots > 0 => {
                return Err(anyhow::Error::new(GenerationGone(path)));
            }
            Err(_) if at.slots == 0 => return Ok(Mapped { at: *at, map: None }),
            Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
        };
        let have = file.metadata()?.len();
        if have < at.bytes() {
            bail!(
                "{} is {have} bytes, and the inference cache has {} of it committed",
                path.display(),
                at.bytes()
            );
        }
        if at.bytes() == 0 {
            return Ok(Mapped { at: *at, map: None });
        }
        let len = usize::try_from(at.bytes())?;
        // SAFETY: only the committed bytes are mapped, and the cache's
        // writer never changes a committed byte or cuts the file below
        // them (this file's header). Something outside Datalib cutting
        // the file would end the process with SIGBUS on the next read.
        let map = unsafe { memmap2::MmapOptions::new().len(len).map(&file) }
            .with_context(|| format!("map {}", path.display()))?;
        Ok(Mapped {
            at: *at,
            map: Some(map),
        })
    }

    /// Every committed value, slot after slot.
    pub fn values(&self) -> &[u16] {
        let Some(map) = &self.map else {
            return &[];
        };
        // SAFETY: every bit pattern is a `u16`, and a map starts on a page
        // boundary, so nothing is split off before the values.
        let (before, values, _) = unsafe { map.align_to::<u16>() };
        debug_assert!(before.is_empty());
        values
    }

    /// The vector in `slot`.
    pub fn slot(&self, slot: u32) -> Result<&[u16]> {
        let dim = self.at.dim;
        let from = slot as usize * dim;
        match self.values().get(from..from + dim) {
            Some(v) => Ok(v),
            None => bail!(
                "slot {slot} is past the {} committed in vectors.{}.f16",
                self.at.slots,
                self.at.generation
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(slots: u64) -> Committed {
        Committed {
            generation: 1,
            dim: 2,
            slots,
        }
    }

    /// What an interrupted append left past the committed end is cut off
    /// by the next one, and a reader maps only the committed part.
    #[test]
    fn an_append_cuts_what_was_left_past_the_committed_end() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        append(&cache, &at(0), &[1, 2]).unwrap();
        append(&cache, &at(1), &[9, 9, 9, 9]).unwrap();
        append(&cache, &at(1), &[3, 4]).unwrap();
        let mapped = Mapped::open(&cache, &at(2)).unwrap();
        assert_eq!(mapped.values(), [1, 2, 3, 4]);
        assert_eq!(mapped.slot(1).unwrap(), [3, 4]);
        assert!(mapped.slot(2).is_err());
        assert_eq!(Mapped::open(&cache, &at(1)).unwrap().values(), [1, 2]);
    }

    /// A file shorter than what is committed is refused, never mapped: a
    /// read past its end would end the process.
    #[test]
    fn a_file_shorter_than_committed_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        append(&cache, &at(0), &[1, 2]).unwrap();
        let e = Mapped::open(&cache, &at(2)).unwrap_err();
        assert!(format!("{e:#}").contains("committed"), "{e:#}");
        assert!(append(&cache, &at(2), &[3, 4]).is_err());
    }

    /// A reader that mapped a file keeps reading it after the file is
    /// deleted, as a compaction deletes the generation it replaced.
    #[test]
    fn a_mapped_file_is_still_read_after_it_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        append(&cache, &at(0), &[1, 2, 3, 4]).unwrap();
        let mapped = Mapped::open(&cache, &at(2)).unwrap();
        copy_slots(&mapped, &cache, 2, &[1]).unwrap();
        remove_older(&cache, 2);
        assert!(!path(&cache, 1).exists());
        assert_eq!(mapped.values(), [1, 2, 3, 4]);
        let next = Committed {
            generation: 2,
            ..at(1)
        };
        assert_eq!(Mapped::open(&cache, &next).unwrap().values(), [3, 4]);
        let gone = Mapped::open(&cache, &at(2)).unwrap_err();
        assert!(gone.downcast_ref::<GenerationGone>().is_some(), "{gone:#}");
    }

    /// A compaction that has just committed deletes only the generations
    /// below its own: a newer file is one another writer may be writing.
    #[test]
    fn only_older_generations_go_after_a_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        for g in 1..=3 {
            std::fs::write(path(&cache, g), b"").unwrap();
        }
        remove_older(&cache, 2);
        let left: Vec<bool> = (1..=3).map(|g| path(&cache, g).exists()).collect();
        assert_eq!(left, [false, true, true]);
    }

    #[test]
    fn only_a_vectors_file_has_a_generation() {
        assert_eq!(generation_of("vectors.12.f16"), Some(12));
        for name in [
            "vectors.f16",
            "vectors.x.f16",
            "cache.sqlite",
            "vectors.1.f32",
        ] {
            assert_eq!(generation_of(name), None, "{name}");
        }
    }
}
