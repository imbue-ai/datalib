//! `datalib-etl-chat-common` — shared markdown and node rendering
//! for chat-style providers (Signal, WhatsApp, Beeper, …).

pub mod account;
pub mod blobs;
pub mod branches;
pub mod changed;
pub mod findings;
pub mod html;
pub mod kinds;
pub mod marks;
pub mod mrkdwn;
pub mod normalize;
pub mod organize;
pub mod paged;
pub mod people;
pub mod render;
pub mod samples;
pub mod types;
pub mod unread;

pub use account::account_label;
pub use blobs::{render_batched, render_batched_at, render_changed_batched, BlobsAt, ChatBlobs};
pub use changed::{changed_chats, ChangedChats, RenderOutcome, RenderTarget};
pub use paged::{render_paged, Page, PageEnd, PagedChats};
pub use render::{render_all, Layout, RenderProfile, RenderSummary, LAYOUT_VERSION};
// Re-exported so a provider can name its `created_at` precision without
// taking a dependency on `datalib-time` just for the enum.
pub use datalib_time::RecordStampPrecision;
pub use types::{
    own_stamp_ms, AuthorKind, FileKey, ItemKind, NormalizedAttachment, NormalizedChat,
    NormalizedChatItem, NormalizedDoc, NormalizedReaction, Replies, SharedPlace,
};
