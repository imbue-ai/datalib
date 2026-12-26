//! What every source's ingest shares: raw stores and the doltlite pools
//! that open them, the blob store, bulk writes, progress and problems
//! (README.md). Each source's own code is in `providers/`.

// `#[derive(RawStoreHandle)]` names `::datalib_etl::…` so provider crates
// can use it. This makes that path resolve inside this crate too, which is
// what lets the derive's own test live next to the trait it implements.
extern crate self as datalib_etl;

pub mod account;
pub mod blob_cas;
pub mod bulk;
pub mod checkpointer;
pub mod content_line;
pub mod control;
pub mod doltlite_raw;
pub mod download_metrics;
pub mod download_problems;
pub mod download_run;
pub mod draft;
pub mod entity_store;
pub mod event_store;
pub mod event_tape;
pub mod events;
pub mod expansion;
pub mod ids;
pub mod indicatif_progress;
pub mod key_range;
pub mod layout;
pub mod pin;
pub mod processor;
pub mod progress;
pub mod prune;
pub mod raw_index;
pub mod raw_layout;
pub mod raw_store;
pub mod read_marks;
pub mod remote_media;
pub mod run_problems;
pub mod scope_state;
pub mod sniff;
pub mod stop;
pub mod store_handle;
pub mod sweep;
pub mod upstream;
pub mod xml;
