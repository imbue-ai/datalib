//! The places a document of the export can be in: a Messenger inbox, a
//! group, a folder of the export.

use datalib_id::Identity;
use datalib_schema::data_nodes::DataNodeRow;

use crate::facts::in_words;
use crate::{ids, kinds};

/// A place, as `organize_chats.place` spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    /// By the folder the export files its conversations in.
    Inbox(&'a str),
    /// By its name, all the export gives of a group a post is in.
    Group(&'a str),
    /// By its name in the export.
    Folder(&'a str),
}

impl<'a> Place<'a> {
    pub fn parse(said: &'a str) -> Option<Self> {
        let (kind, name) = said.split_once(':')?;
        match kind {
            ids::KIND_INBOX => Some(Place::Inbox(name)),
            ids::KIND_GROUP => Some(Place::Group(name)),
            ids::KIND_FOLDER => Some(Place::Folder(name)),
            _ => None,
        }
    }

    pub fn id(self, source_id: &str) -> Identity {
        match self {
            Place::Inbox(folder) => ids::inbox(source_id, folder),
            Place::Group(name) => ids::group(source_id, name),
            Place::Folder(name) => ids::folder(source_id, name),
        }
    }

    pub fn node(self, source_id: &str) -> DataNodeRow {
        let id = self.id(source_id);
        let (kind, name) = match self {
            Place::Inbox(folder) => (kinds::FACEBOOK_INBOX, inbox_label(folder)),
            Place::Group(name) => (kinds::FACEBOOK_GROUP, name.to_string()),
            Place::Folder(name) => (kinds::FACEBOOK_EXPORT_FOLDER, in_words(name)),
        };
        DataNodeRow::new(id.uuid, source_id, kind)
            .named(Some(name))
            .upstream(id.entity_kind, id.natural_key, None)
            .place()
    }
}

impl std::fmt::Display for Place<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Place::Inbox(folder) => write!(f, "{}:{folder}", ids::KIND_INBOX),
            Place::Group(name) => write!(f, "{}:{name}", ids::KIND_GROUP),
            Place::Folder(name) => write!(f, "{}:{name}", ids::KIND_FOLDER),
        }
    }
}

fn inbox_label(folder: &str) -> String {
    match folder {
        "inbox" => "Messenger",
        "filtered_threads" => "Messenger · filtered",
        "message_requests" => "Messenger · requests",
        "e2ee_cutover" => "Messenger · end-to-end encrypted",
        "archived_threads" => "Messenger · archived",
        other => return format!("Messenger · {other}"),
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_reads_back_as_it_is_spelled() {
        for place in [
            Place::Inbox("message_requests"),
            Place::Group("Ten Forward: Regulars"),
            Place::Folder("logged_information"),
        ] {
            assert_eq!(Place::parse(&place.to_string()), Some(place));
        }
        assert_eq!(Place::parse("elsewhere:Risa"), None);
    }
}
