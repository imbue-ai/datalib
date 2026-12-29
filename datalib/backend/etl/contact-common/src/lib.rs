//! `datalib-etl-contact-common` — the one place a `NormalizedContact` becomes
//! a document: its markdown page and node, for every source about
//! people (vCards, LinkedIn connections, Facebook friends).

pub mod directory;
pub mod kinds;
pub mod render;
pub mod samples;
pub mod types;

pub use directory::{account_directory, Account, AccountIds};
pub use render::{
    card, card_node, chip_handle, directory_parts, field_rows, head_handle, people_node,
    ContactRenderProfile, FieldRow,
};
pub use types::ContactDoc;
