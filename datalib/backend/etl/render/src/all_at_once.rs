//! A source outside `etl/organize`: it reads files where they lie, keeps
//! no raw store, and makes every node it has on every run. Perseus is the
//! one, there to show it can be done. A source whose data grows can't
//! afford it.

use anyhow::Result;
use datalib_etl::progress::Progress;

use crate::node_parts::NodeParts;

pub trait AllAtOnce: Send + Sync {
    /// Raise it when [`Self::make`] would answer otherwise for the same
    /// files.
    fn version(&self) -> u32;

    /// The settings [`Self::make`] uses.
    fn params(&self) -> String;

    /// Every node there is: one the store holds and this leaves out goes.
    /// Called on a thread that may block.
    fn make(&self, progress: &Progress) -> Result<Vec<NodeParts>>;
}
