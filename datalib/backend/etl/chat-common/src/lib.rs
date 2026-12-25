//! `datalib-etl-chat-common` — shared markdown and node rendering
//! for chat-style providers (Signal, WhatsApp, Beeper, …).

pub mod account;
pub mod branches;
pub mod findings;
pub mod html;
pub mod kinds;
pub mod marks;
pub mod mrkdwn;
pub mod normalize;
pub mod organize;
pub mod people;
pub mod render;
pub mod samples;
pub mod types;
pub mod whole;

pub use account::account_label;
pub use render::{Layout, RenderProfile, LAYOUT_VERSION};
// Re-exported so a provider can name its `created_at` precision without
// taking a dependency on `datalib-time` just for the enum.
pub use datalib_time::RecordStampPrecision;
pub use types::{
    own_stamp_ms, AuthorKind, FileKey, ItemKind, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedReaction, SharedPlace,
};
