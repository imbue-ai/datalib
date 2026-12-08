//! Provider-owned config schema for the `apple_photos` source.
//! Schema-only (serde + anyhow), so `datalib-step` can name
//! [`ApplePhotosConfig`] without linking the provider.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use datalib_source_common::{glob_match, LocalPath, SourceCommon};
use serde::{Deserialize, Serialize};

/// This source's config stanzas, for `datalib-step help`.
pub const EXAMPLES: &[datalib_source_common::ConfigExample] = &[
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Minimal,
        method: "library",
        toml: include_str!("../examples/minimal_library.toml"),
    },
    datalib_source_common::ConfigExample {
        kind: datalib_source_common::ExampleKind::Complete,
        method: "library",
        toml: include_str!("../examples/complete_library.toml"),
    },
];

/// Tables folded out by [`ApplePhotosConfig::skip_history`]. Core Data's
/// persistent history (`ACHANGE`, `ATRANSACTION`, `ATRANSACTIONSTRING`)
/// is a change log that grows on every write and that the mirror's own
/// `dolt_log` supersedes; the rest is the Photos daemons' work queue and
/// Core Data's per-entity counters and model cache. None of it says
/// anything about a photo, and together they are most of what moves
/// between two runs.
pub const HISTORY_TABLE_PATTERNS: &[&str] = &[
    "ACHANGE",
    "ATRANSACTION",
    "ATRANSACTIONSTRING",
    "ZBACKGROUNDJOBWORKITEM",
    "Z_PRIMARYKEY",
    "Z_METADATA",
    "Z_MODELCACHE",
];

/// Columns folded out by [`ApplePhotosConfig::skip_history`]: `Z_OPT` is
/// Core Data's optimistic-locking version counter, bumped on every save
/// of the row. It moves whenever anything else in the row does, so
/// dropping it loses nothing a diff would show.
pub const HISTORY_COLUMN_PATTERNS: &[&str] = &["*.Z_OPT"];

/// Inside a `.photoslibrary` bundle, where the database is.
pub const DATABASE_IN_BUNDLE: &str = "database/Photos.sqlite";

/// The apple_photos-owned slice of an `apple_photos` source. The library
/// is `library.path`; the doltlite mirror lands in the ingest step's
/// tree.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ApplePhotosConfig {
    /// The options every source takes: an attachment size limit, when to
    /// give up on failing requests, and the debugging event tape.
    pub common: SourceCommon,

    /// The `.photoslibrary` bundle to mirror (or its
    /// `database/Photos.sqlite` directly).
    pub library: Option<LocalPath>,

    /// Table-name globs to mirror. Default `["*"]` — every table in the
    /// library. Matched against the bare table name; `*` and `?` are the
    /// only wildcards.
    pub include_tables: Vec<String>,

    /// Table-name globs to skip, applied after `include_tables`.
    pub exclude_tables: Vec<String>,

    /// `Table.column` globs to drop from the mirror. The column is absent
    /// from the mirrored table entirely — not blanked — so it costs
    /// nothing in the store and never shows up in a diff.
    pub exclude_columns: Vec<String>,

    /// Also leave out Core Data's change log (`ACHANGE`, `ATRANSACTION`,
    /// …), the daemons' work queue and counters, and every row's `Z_OPT`
    /// version counter. On by default, unlike lightroom's
    /// `skip_xmp`: with it off, a library nobody touched still produces
    /// a commit on every run, because the daemons never stop writing
    /// their bookkeeping.
    pub skip_history: bool,

    /// Column names that, when present on a source table, are preferred
    /// over that table's declared primary key as the mirror's primary
    /// key. Photos never declares `ZUUID` UNIQUE, so the engine checks
    /// each run that it is, and keeps the declared key (with a warning)
    /// for any table where it is not.
    pub stable_key_columns: Vec<String>,

    /// Per-table primary-key override, `table -> [columns]`. Beats both
    /// `stable_key_columns` and the declared key. An empty column
    /// list forces the table to be mirrored keyless.
    pub primary_keys: BTreeMap<String, Vec<String>>,

    /// Take a consistent snapshot (`VACUUM INTO`) of the library before
    /// reading it, instead of reading the live file. Photos' daemons
    /// hold the file open at all times, so this is the normal path.
    pub snapshot: bool,

    /// Collect unreachable chunks (`dolt_gc()`) at the start of each run.
    pub gc: bool,
}

impl Default for ApplePhotosConfig {
    fn default() -> Self {
        Self {
            common: SourceCommon::default(),
            library: None,
            include_tables: vec!["*".to_string()],
            exclude_tables: Vec::new(),
            exclude_columns: Vec::new(),
            skip_history: true,
            stable_key_columns: vec!["ZUUID".to_string()],
            primary_keys: BTreeMap::new(),
            snapshot: true,
            gc: false,
        }
    }
}

impl ApplePhotosConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.include_tables.is_empty() {
            anyhow::bail!("include_tables is empty: nothing would be mirrored");
        }
        Ok(())
    }

    pub fn effective_excluded_tables(&self) -> Vec<String> {
        let mut out = self.exclude_tables.clone();
        if self.skip_history {
            out.extend(HISTORY_TABLE_PATTERNS.iter().map(|s| s.to_string()));
        }
        out
    }

    pub fn effective_excluded_columns(&self) -> Vec<String> {
        let mut out = self.exclude_columns.clone();
        if self.skip_history {
            out.extend(HISTORY_COLUMN_PATTERNS.iter().map(|s| s.to_string()));
        }
        out
    }

    pub fn wants_table(&self, table: &str) -> bool {
        let excluded = self.effective_excluded_tables();
        self.include_tables.iter().any(|p| glob_match(p, table))
            && !excluded.iter().any(|p| glob_match(p, table))
    }
}

/// The SQLite file for a configured library path: the bundle's
/// `database/Photos.sqlite` when handed the `.photoslibrary` (what the
/// file picker returns), the path itself when handed the database
/// directly. Pure — nothing is stat'ed — so a config can be checked
/// without the library present.
pub fn photos_sqlite_path(library: &Path) -> PathBuf {
    let is_bundle = library
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("photoslibrary"));
    if is_bundle {
        library.join(DATABASE_IN_BUNDLE)
    } else {
        library.to_path_buf()
    }
}

/// The bundle for a configured library path, which may name the bundle or
/// the database inside it, with `~` expanded.
pub fn bundle_path(library: &Path) -> PathBuf {
    let library = datalib_source_common::expand_tilde(library);
    match library
        .to_str()
        .and_then(|s| s.strip_suffix(DATABASE_IN_BUNDLE))
    {
        Some(bundle) => PathBuf::from(bundle.trim_end_matches('/')),
        None => library,
    }
}

/// Params for the render step, which makes a grid row per photo and video
/// (`datalib_etl_apple_photos_render`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplePhotosRenderConfig {
    #[serde(default)]
    pub common: datalib_source_common::RenderCommon,
    /// The `.photoslibrary` bundle, as the download step's `library.path`
    /// names it: where the photos applet finds each photo's pictures,
    /// and `embed_images` the ones it embeds. The database records no
    /// path of its own. Unset, the photos are listed with nothing to draw
    /// them from, and none is searched by its picture.
    #[serde(default)]
    pub library_path: Option<String>,
}

impl datalib_source_common::IngestMethods for ApplePhotosConfig {
    const METHODS: &'static [datalib_source_common::IngestMethod] =
        &[datalib_source_common::IngestMethod::local("library")];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_skip_history_and_key_on_zuuid() {
        let c = ApplePhotosConfig::default();
        assert!(c.wants_table("ZASSET"));
        assert!(c.wants_table("ZGENERICALBUM"));
        assert!(!c.wants_table("ACHANGE"));
        assert!(!c.wants_table("ZBACKGROUNDJOBWORKITEM"));
        assert_eq!(c.effective_excluded_columns(), vec!["*.Z_OPT".to_string()]);
        assert_eq!(c.stable_key_columns, vec!["ZUUID".to_string()]);
    }

    #[test]
    fn skip_history_off_is_a_faithful_mirror() {
        let c = ApplePhotosConfig {
            skip_history: false,
            ..Default::default()
        };
        assert!(c.wants_table("ACHANGE"));
        assert!(c.effective_excluded_columns().is_empty());
    }

    #[test]
    fn bundle_or_database_path_both_name_the_bundle() {
        let bundle = Path::new("/Users/picard/Pictures/Enterprise.photoslibrary");
        assert_eq!(bundle_path(bundle), bundle);
        assert_eq!(bundle_path(&bundle.join(DATABASE_IN_BUNDLE)), bundle);
    }

    #[test]
    fn bundle_or_database_path_both_resolve_to_the_database() {
        let bundle = Path::new("/Users/x/Pictures/Photos Library.photoslibrary");
        assert_eq!(
            photos_sqlite_path(bundle),
            bundle.join("database/Photos.sqlite")
        );
        let db = Path::new("/tmp/copy/Photos.sqlite");
        assert_eq!(photos_sqlite_path(db), db);
    }

    #[test]
    fn empty_include_list_is_rejected() {
        let c = ApplePhotosConfig {
            include_tables: Vec::new(),
            ..Default::default()
        };
        assert!(c.validate().is_err());
    }
}
