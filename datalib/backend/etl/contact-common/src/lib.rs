//! `datalib-etl-contact-common` — the one place a `NormalizedContact` becomes
//! a document: its markdown page and node, for every source about
//! people (vCards, LinkedIn connections, Facebook friends).

pub mod directory;
pub mod kinds;
pub mod render;
pub mod samples;
pub mod types;

pub use directory::{account_directory, emit_directory, Account, AccountIds};
pub use render::{
    card_node, chip_handle, directory_parts, field_rows, people_node, render_all, render_into,
    ContactRenderProfile, FieldRow, RenderSummary, PEOPLE_RENDER_UNIT,
};
pub use types::ContactDoc;
