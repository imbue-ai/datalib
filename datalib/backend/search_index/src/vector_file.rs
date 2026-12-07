//! The vectors files beside the inference cache, one per model: every
//! vector the model made, as a unit vector in half precision, `dim`
//! values each, little-endian, laid end to end with no header. Slot `n`
//! is the `n`-th vector. The cache's `vector_file` row of the model says
//! which file is current (its generation), how many values a vector has,
//! and how many slots are committed; a byte past the committed end is one
//! an interrupted writer left, which the next writer cuts off. A committed
//! byte never changes and the file never shrinks below its committed
//! length, which is what makes mapping it safe (README.md §"The vectors
//! files").

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use datalib_sql::sql;
use sqlx::SqliteConnection;

#[cfg(not(target_endian = "little"))]
compile_error!("the vectors file is little-endian and is read in place");

pub(crate) const DDL: &str = "CREATE TABLE IF NOT EXISTS vector_file (
        model TEXT PRIMARY KEY,
        generation INTEGER NOT NULL,
        dim INTEGER NOT NULL,
        committed_slots INTEGER NOT NULL
    ) WITHOUT ROWID";

/// The table as builds with one vectors file for every model made it: one
/// row, naming no model ([`crate::cache::key_by_model`]).
pub(crate) const DDL_BEFORE_KEYS: &str = "CREATE TABLE IF NOT EXISTS vector_file (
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

/// What the files of `model` are named for: the stem of the model's file
/// (the part of the key before `@`, less its extension), made safe for a
/// file name, and the first 8 hex digits of the key's BLAKE3, so two keys
/// with one model file (another pin of it, or another way of reading it)
/// are two names.
pub fn name_of(model: &str) -> String {
    let file = model.split_once('@').map_or(model, |(file, _)| file);
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let safe: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = blake3::hash(model.as_bytes()).to_hex();
    format!("{safe}.{}", &hash[..8])
}

/// The file of `model`'s vectors in `generation`, beside the cache at
/// `cache`: `vectors.<name_of(model)>.<generation>.f16`.
pub fn path(cache: &Path, model: &str, generation: i64) -> PathBuf {
    cache.with_file_name(format!("vectors.{}.{generation}.f16", name_of(model)))
}

/// The file of `generation` a build with one vectors file for every model
/// kept beside the cache.
pub(crate) fn path_before_keys(cache: &Path, generation: i64) -> PathBuf {
    cache.with_file_name(format!("vectors.{generation}.f16"))
}

/// Whether `name` is a vectors file's, of any build: `vectors.<…>.f16`.
fn is_vectors_file(name: &str) -> bool {
    name.strip_prefix("vectors.")
        .and_then(|rest| rest.strip_suffix(".f16"))
        .is_some_and(|middle| !middle.is_empty())
}

/// Every model's committed file, by model.
pub(crate) async fn read_all(conn: &mut SqliteConnection) -> Result<Vec<(String, Committed)>> {
    let rows: Vec<(String, i64, i64, i64)> = sql!(
        "search_index.vector_file.list_committed",
        "SELECT model, generation, dim, committed_slots FROM vector_file ORDER BY model"
    )
    .query_as()
    .fetch_all(&mut *conn)
    .await
    .context("read which vectors files are committed")?;
    rows.into_iter()
        .map(|(model, generation, dim, slots)| Ok((model, committed(generation, dim, slots)?)))
        .collect()
}

pub(crate) async fn read(conn: &mut SqliteConnection, model: &str) -> Result<Option<Committed>> {
    let row: Option<(i64, i64, i64)> = sql!(
        "search_index.vector_file.read_committed",
        "SELECT generation, dim, committed_slots FROM vector_file WHERE model = ?"
    )
    .query_as()
    .bind(model)
    .fetch_optional(&mut *conn)
    .await
    .context("read which vectors file is committed")?;
    row.map(|(generation, dim, slots)| committed(generation, dim, slots))
        .transpose()
}

fn committed(generation: i64, dim: i64, slots: i64) -> Result<Committed> {
    Ok(Committed {
        generation,
        dim: usize::try_from(dim)?,
        slots: u64::try_from(slots)?,
    })
}

pub(crate) async fn write(conn: &mut SqliteConnection, model: &str, at: &Committed) -> Result<()> {
    sql!(
        "search_index.vector_file.write_committed",
        "INSERT INTO vector_file (model, generation, dim, committed_slots) VALUES (?, ?, ?, ?) \
         ON CONFLICT (model) DO UPDATE SET generation = excluded.generation, \
           dim = excluded.dim, committed_slots = excluded.committed_slots"
    )
    .query()
    .bind(model)
    .bind(at.generation)
    .bind(i64::try_from(at.dim)?)
    .bind(i64::try_from(at.slots)?)
    .execute(&mut *conn)
    .await
    .context("record the committed vectors")?;
    Ok(())
}

/// Forgets the file of every model but `kept`. Its file is deleted after
/// the commit ([`remove_others`]).
pub(crate) async fn forget_others(conn: &mut SqliteConnection, kept: &[String]) -> Result<u64> {
    Ok(sql!(
        "search_index.vector_file.delete_unkept_models",
        "DELETE FROM vector_file WHERE model NOT IN (SELECT value FROM json_each(?))"
    )
    .query()
    .bind(serde_json::to_string(kept)?)
    .execute(&mut *conn)
    .await
    .context("forget the vectors files of models no longer kept")?
    .rows_affected())
}

/// Cuts `model`'s file `at` names to its committed length, which drops
/// what an interrupted writer left past it, then appends `values` and
/// syncs them to disk. The caller commits the new length after this
/// returns.
pub(crate) fn append(cache: &Path, model: &str, at: &Committed, values: &[u16]) -> Result<()> {
    let path = path(cache, model, at.generation);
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

/// Writes `model`'s file of generation `to` holding the vectors of
/// `from`'s `slots`, in that order, and syncs it to disk.
pub(crate) fn copy_slots(
    from: &Mapped,
    cache: &Path,
    model: &str,
    to: i64,
    slots: &[u32],
) -> Result<()> {
    let path = path(cache, model, to);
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

/// Deletes every vectors file beside `cache` but the committed ones
/// `keep` names, `(model, generation)`: an older generation a compaction
/// stopped before deleting, a newer one it stopped before committing, the
/// file of a model no longer kept, or one an earlier build named. Only
/// while holding the cache's write lock: a compaction holds it from
/// before it writes the next generation until it commits it, so without
/// the lock a file being written is deleted, and the compaction commits a
/// file that is gone.
pub(crate) fn remove_others(cache: &Path, keep: &[(String, i64)]) {
    let kept: Vec<PathBuf> = keep
        .iter()
        .map(|(model, generation)| path(cache, model, *generation))
        .collect();
    remove_where(cache, |file| !kept.iter().any(|k| k == file));
}

/// Deletes `model`'s vectors files beside `cache` of a generation below
/// `than`. Safe without the write lock: a generation once replaced is
/// never written again, since a compaction writes the one above the
/// generation committed.
pub(crate) fn remove_older(cache: &Path, model: &str, than: i64) {
    let name = name_of(model);
    remove_where(cache, |file| {
        file.file_name()
            .and_then(|f| f.to_str())
            .and_then(|f| generation_of(f, &name))
            .is_some_and(|generation| generation < than)
    });
}

/// The generation a file beside the cache is of the model named `name`
/// ([`name_of`]), by the file's name.
fn generation_of(file: &str, name: &str) -> Option<i64> {
    file.strip_prefix("vectors.")?
        .strip_prefix(name)?
        .strip_prefix('.')?
        .strip_suffix(".f16")?
        .parse()
        .ok()
}

fn remove_where(cache: &Path, gone: impl Fn(&Path) -> bool) {
    let Some(dir) = cache.parent() else {
        return;
    };
    let Ok(listing) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in listing.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_vectors_file) {
            continue;
        }
        if !gone(&cache.with_file_name(&name)) {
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
        if name.to_str().is_some_and(is_vectors_file) {
            copy(&entry.path(), &to.with_file_name(&name))?;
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
    path: PathBuf,
    map: Option<memmap2::Mmap>,
}

impl std::fmt::Debug for Mapped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mapped")
            .field("at", &self.at)
            .field("path", &self.path)
            .finish()
    }
}

impl Mapped {
    pub fn open(cache: &Path, model: &str, at: &Committed) -> Result<Mapped> {
        let path = path(cache, model, at.generation);
        let none = |path: PathBuf| Mapped {
            at: *at,
            path,
            map: None,
        };
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && at.slots > 0 => {
                return Err(anyhow::Error::new(GenerationGone(path)));
            }
            Err(_) if at.slots == 0 => return Ok(none(path)),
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
            return Ok(none(path));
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
            path,
            map: Some(map),
        })
    }

    /// Every committed value, slot after slot.
    pub fn values(&self) -> &[u16] {
        let Some(map) = &self.map else {
            return &[];
        };
        // A map starts on a page boundary, so the values are aligned.
        bytemuck::cast_slice(&map[..map.len() & !1])
    }

    /// The vector in `slot`.
    pub fn slot(&self, slot: u32) -> Result<&[u16]> {
        let dim = self.at.dim;
        let from = slot as usize * dim;
        match self.values().get(from..from + dim) {
            Some(v) => Ok(v),
            None => bail!(
                "slot {slot} is past the {} committed in {}",
                self.at.slots,
                self.path.display()
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = "gemma.gguf@1234";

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
        append(&cache, M, &at(0), &[1, 2]).unwrap();
        append(&cache, M, &at(1), &[9, 9, 9, 9]).unwrap();
        append(&cache, M, &at(1), &[3, 4]).unwrap();
        let mapped = Mapped::open(&cache, M, &at(2)).unwrap();
        assert_eq!(mapped.values(), [1, 2, 3, 4]);
        assert_eq!(mapped.slot(1).unwrap(), [3, 4]);
        assert!(mapped.slot(2).is_err());
        assert_eq!(Mapped::open(&cache, M, &at(1)).unwrap().values(), [1, 2]);
    }

    /// A file shorter than what is committed is refused, never mapped: a
    /// read past its end would end the process.
    #[test]
    fn a_file_shorter_than_committed_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        append(&cache, M, &at(0), &[1, 2]).unwrap();
        let e = Mapped::open(&cache, M, &at(2)).unwrap_err();
        assert!(format!("{e:#}").contains("committed"), "{e:#}");
        assert!(append(&cache, M, &at(2), &[3, 4]).is_err());
    }

    /// A reader that mapped a file keeps reading it after the file is
    /// deleted, as a compaction deletes the generation it replaced.
    #[test]
    fn a_mapped_file_is_still_read_after_it_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        append(&cache, M, &at(0), &[1, 2, 3, 4]).unwrap();
        let mapped = Mapped::open(&cache, M, &at(2)).unwrap();
        copy_slots(&mapped, &cache, M, 2, &[1]).unwrap();
        remove_older(&cache, M, 2);
        assert!(!path(&cache, M, 1).exists());
        assert_eq!(mapped.values(), [1, 2, 3, 4]);
        let next = Committed {
            generation: 2,
            ..at(1)
        };
        assert_eq!(Mapped::open(&cache, M, &next).unwrap().values(), [3, 4]);
        let gone = Mapped::open(&cache, M, &at(2)).unwrap_err();
        assert!(gone.downcast_ref::<GenerationGone>().is_some(), "{gone:#}");
    }

    /// A compaction that has just committed deletes only the generations
    /// below its own: a newer file is one another writer may be writing.
    #[test]
    fn only_older_generations_go_after_a_compaction() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        for g in 1..=3 {
            std::fs::write(path(&cache, M, g), b"").unwrap();
        }
        remove_older(&cache, M, 2);
        let left: Vec<bool> = (1..=3).map(|g| path(&cache, M, g).exists()).collect();
        assert_eq!(left, [false, true, true]);
    }

    /// A compaction of one model's file deletes none of another's, nor a
    /// file an earlier build named.
    #[test]
    fn a_compaction_deletes_only_its_own_models_older_files() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        let other = "other.gguf@1234";
        for file in [
            path(&cache, M, 1),
            path(&cache, other, 1),
            path_before_keys(&cache, 1),
        ] {
            std::fs::write(file, b"").unwrap();
        }
        remove_older(&cache, M, 2);
        assert!(!path(&cache, M, 1).exists());
        assert!(path(&cache, other, 1).exists());
        assert!(path_before_keys(&cache, 1).exists());
    }

    /// The files kept are the committed ones named; every other vectors
    /// file goes, one an earlier build named included, and nothing else.
    #[test]
    fn only_the_committed_files_named_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache.sqlite");
        let other = "other.gguf@1234";
        let kept = [path(&cache, M, 2), path(&cache, other, 1)];
        let gone = [
            path(&cache, M, 1),
            path(&cache, M, 3),
            path(&cache, "gone.gguf@1", 1),
            path_before_keys(&cache, 1),
        ];
        for file in kept.iter().chain(&gone) {
            std::fs::write(file, b"").unwrap();
        }
        std::fs::write(&cache, b"").unwrap();
        remove_others(&cache, &[(M.to_string(), 2), (other.to_string(), 1)]);
        for file in &kept {
            assert!(file.exists(), "{}", file.display());
        }
        for file in &gone {
            assert!(!file.exists(), "{}", file.display());
        }
        assert!(cache.exists());
    }

    /// A file is named for its model's file and its key, so a person sees
    /// which model it holds, and two pins of one file are two names.
    #[test]
    fn a_file_is_named_for_its_model() {
        let name = name_of("embeddinggemma-300M-Q8_0.gguf@b5ce");
        assert!(name.starts_with("embeddinggemma-300M-Q8_0."), "{name}");
        assert_eq!(name.len(), "embeddinggemma-300M-Q8_0.".len() + 8);
        assert_ne!(name, name_of("embeddinggemma-300M-Q8_0.gguf@b5cf"));
        assert_eq!(name_of("a/b c.gguf@1").split('.').next(), Some("a_b_c"));
    }

    #[test]
    fn only_a_vectors_file_of_the_model_has_a_generation() {
        let name = name_of(M);
        assert_eq!(
            generation_of(&format!("vectors.{name}.12.f16"), &name),
            Some(12)
        );
        for file in [
            "vectors.12.f16".to_string(),
            format!("vectors.{name}.x.f16"),
            format!("vectors.{}.1.f16", name_of("other.gguf@1234")),
            format!("vectors.{name}.1.f32"),
            "cache.sqlite".to_string(),
        ] {
            assert_eq!(generation_of(&file, &name), None, "{file}");
        }
        assert!(is_vectors_file("vectors.12.f16"));
        assert!(!is_vectors_file("vectors..f16"));
        assert!(!is_vectors_file("cache.sqlite"));
    }
}
