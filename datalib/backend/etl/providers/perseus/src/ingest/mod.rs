//! The `perseus` download side: TEI files from GitHub, or from a folder,
//! into the raw store, each whole.

pub mod db;
pub mod folder;
pub mod github;
pub mod schema_raw;

pub use db::RawDb;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FetchSummary {
    pub fetched: usize,
    /// Larger than a download takes.
    pub skipped: usize,
    pub failed: usize,
    pub bytes: u64,
}
