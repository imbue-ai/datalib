//! The render half of the `slack` provider: raw store -> nodes. The
//! download half is [`datalib_etl_slack`]. TRANSLATE.md has the rules.

mod cards;
pub mod emoji;
pub mod ids;
pub mod kinds;
pub mod mrkdwn;
pub mod organize;
pub mod processor;
pub mod raw;
pub mod render;
