//! Google Chat provider for [`datalib_etl`]: the download half, which
//! mirrors the spaces the signed-in Workspace account is in from
//! `chat.googleapis.com` into raw JSON tables. The render half is
//! `datalib_etl_google_chat_render`; INGEST.md has the full description.

pub mod ingest;
pub mod probe;
pub mod processor;
pub mod synthesize;
