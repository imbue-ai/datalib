//! The render half of the `perseus` provider: TEI files -> nodes. The
//! download half is [`datalib_etl_perseus`].

pub mod ids;
pub mod kinds;
pub mod nodes;
pub mod organize;
pub mod processor;
pub mod render;
pub mod tei;

/// Bump when what this crate makes of the same files changes.
pub const RENDER_VERSION: u32 = 22;
