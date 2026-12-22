//! The kinds of row and data node this crate writes
//! (`datalib_schema::kinds`).

use datalib_schema::kinds::{Kind, NodeKey};

/// One of Google's products the export has a folder for: Gemini, YouTube.
pub const GOOGLE_PRODUCT: Kind = Kind::new("Google Product").found_by(NodeKey::Project);

pub use datalib_etl_chat_common::kinds::{
    GOOGLE_CHAT, GOOGLE_CHAT_MESSAGE, GOOGLE_CHAT_REACTION, GOOGLE_CHAT_SPACE,
};
pub const GOOGLE_CHAT_MESSAGE_VERSION: Kind = Kind::new("Google Chat Message Version");
pub const GOOGLE_VOICE_CONVERSATION: Kind = Kind::new("Google Voice Conversation");
pub const GOOGLE_VOICE_MESSAGE: Kind = Kind::new("Google Voice Message");
pub const GOOGLE_VOICE_REACTION: Kind = Kind::new("Google Voice Reaction");

pub const GEMINI_ACTIVITY: Kind = Kind::new("Gemini Activity");
pub const GEMINI_PROMPT: Kind = Kind::new("Gemini Prompt");
pub const GEMINI_REACTION: Kind = Kind::new("Gemini Reaction");
pub const YOUTUBE_HISTORY: Kind = Kind::new("YouTube History");
pub const YOUTUBE_WATCH: Kind = Kind::new("YouTube Watch");
pub const YOUTUBE_REACTION: Kind = Kind::new("YouTube Reaction");
pub const YOUTUBE_SUBSCRIPTIONS: Kind = Kind::new("YouTube Subscriptions");
pub const YOUTUBE_SUBSCRIPTION: Kind = Kind::new("YouTube Subscription");
pub const GOOGLE_MAPS_LIST: Kind = Kind::new("Google Maps List");
pub const GOOGLE_MAPS_SAVED_ITEM: Kind = Kind::new("Google Maps Saved Item");
pub const GOOGLE_MAPS_REACTION: Kind = Kind::new("Google Maps Reaction");
pub const MY_MAPS_MAP: Kind = Kind::new("My Maps Map");
pub const MY_MAPS_PLACEMARK: Kind = Kind::new("My Maps Placemark");
pub const MY_MAPS_REACTION: Kind = Kind::new("My Maps Reaction");
pub const PLAY_BOOKS_BOOK: Kind = Kind::new("Play Books Book");
pub const PLAY_BOOKS_ENTRY: Kind = Kind::new("Play Books Entry");
pub const PLAY_BOOKS_REACTION: Kind = Kind::new("Play Books Reaction");
pub const GOOGLE_MAPS_PHOTOS: Kind = Kind::new("Google Maps Photos");
pub const DESCRIPTION: Kind = Kind::new("Description");
pub const GEMINI_RESPONSE: Kind = Kind::new("Gemini Response");
pub const GOOGLE_MAPS_PHOTO: Kind = Kind::new("Google Maps Photo");
pub const NOTE: Kind = Kind::new("Note");
pub const MY_MAPS_PIN: Kind = Kind::new("My Maps Pin");
pub const MY_MAPS_LINE: Kind = Kind::new("My Maps Line");
pub const MY_MAPS_SHAPE: Kind = Kind::new("My Maps Shape");
pub const PLAY_BOOKS_NOTE: Kind = Kind::new("Play Books Note");
pub const PLAY_BOOKS_HIGHLIGHT: Kind = Kind::new("Play Books Highlight");
pub const PLAY_BOOKS_BOOKMARK: Kind = Kind::new("Play Books Bookmark");
pub const PLAY_BOOKS_LISTENING_POSITION: Kind = Kind::new("Play Books Listening Position");

pub const GOOGLE_KEEP_NOTE: Kind = Kind::new("Google Keep Note");
pub const GOOGLE_TASK_LIST: Kind = Kind::new("Google Task List");
pub const GOOGLE_TASK: Kind = Kind::new("Google Task");
pub const GOOGLE_ACTIVITY: Kind = Kind::new("Google Activity");
pub const GOOGLE_ACTIVITY_ENTRY: Kind = Kind::new("Google Activity Entry");
pub const NOTEBOOKLM_NOTEBOOK: Kind = Kind::new("NotebookLM Notebook");
pub const NOTEBOOKLM_SOURCE: Kind = Kind::new("NotebookLM Source");
pub const NOTEBOOKLM_SOURCE_SEARCH: Kind = Kind::new("NotebookLM Source Search");
pub const NOTEBOOKLM_QUESTION: Kind = Kind::new("NotebookLM Question");
pub const NOTEBOOKLM_ANSWER: Kind = Kind::new("NotebookLM Answer");
pub const GOOGLE_PLAY_LIST: Kind = Kind::new("Google Play List");
pub const GOOGLE_PLAY_ITEM: Kind = Kind::new("Google Play Item");
pub const GOOGLE_MEET_HISTORY: Kind = Kind::new("Google Meet History");
pub const GOOGLE_MEET_CALL: Kind = Kind::new("Google Meet Call");

pub const GOOGLE_MAPS_REVIEW: Kind = Kind::new("Google Maps Review");
pub const GOOGLE_MAPS_SAVED_PLACE: Kind = Kind::new("Google Maps Saved Place");
