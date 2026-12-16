//! The search's hits, how they land on nodes, and the query syntax and
//! arithmetic search by words and by meaning share.

pub mod index_state;
pub mod lex;
pub mod mapping;
pub mod telling;
pub mod vectors;

pub use index_state::IndexSummary;
pub use mapping::{DatalibNodeRef, GridIndex, Landed, Quote, SearchHit, WordsTier};
pub use telling::telling;
