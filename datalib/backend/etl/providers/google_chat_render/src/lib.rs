//! Google Chat's render half: a raw store's spaces as documents, each
//! message built on its own, and a card for each person under `People`.

pub mod formatted;
pub mod ids;
pub mod organize;
pub mod processor;
mod raw;
pub mod render;
