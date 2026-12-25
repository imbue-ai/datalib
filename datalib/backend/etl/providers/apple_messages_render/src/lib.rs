//! The render half of the `apple_messages` provider: the mirrored
//! `chat.db` → markdown and `datalib_nodes`, through chat-common. The ingest
//! half is `datalib_etl_apple_messages`.

pub mod kinds;
pub mod organize;
pub mod processor;
pub mod raw;
pub mod render;
pub mod typedstream;
