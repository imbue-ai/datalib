//! Google Drive entity ids. A file id is Drive's, unique across Drive; a
//! comment's id is unique within its file, so its natural key carries the
//! file's, as the raw store's keys do.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::{record_stamp_ms, RecordStampPrecision};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::GoogleDrive;

pub const KIND_FILE: &str = "file";
pub const KIND_COMMENT: &str = "comment";
pub const KIND_REPLY: &str = "reply";
pub const KIND_FOLDER: &str = "folder";
pub const KIND_DRIVE: &str = "drive";
pub const KIND_USER: &str = "user";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_HEADING: &str = "heading";
pub const KIND_SLIDE: &str = "slide";
pub const KIND_PART: &str = "part";

const IDS: Minter = Minter::new(ID_NAMESPACE, RecordStampPrecision::Millis);

/// No stamp: a fetch problem names the file by its id alone, and has to
/// find the same document.
pub fn file(source_id: &str, file_id: &str) -> Identity {
    IDS.mint(source_id, KIND_FILE, file_id.to_string(), None)
}

/// No stamp: a folder is a container, and its files carry the times.
pub fn folder(source_id: &str, folder_id: &str) -> Identity {
    IDS.mint(source_id, KIND_FOLDER, folder_id.to_string(), None)
}

/// A shared drive, by its id. Its root folder has the same id, so the
/// kind is what keeps the two apart.
pub fn drive(source_id: &str, drive_id: &str) -> Identity {
    IDS.mint(source_id, KIND_DRIVE, drive_id.to_string(), None)
}

/// The account's card, by the handle it goes by. No stamp: a person
/// carries no time of their own.
pub fn user(source_id: &str, handle: &str) -> Identity {
    IDS.mint(source_id, KIND_USER, handle.to_string(), None)
}

/// The source's one `People` place.
pub fn people(source_id: &str) -> Identity {
    IDS.mint(source_id, KIND_PEOPLE, String::new(), None)
}

/// A heading in the Doc `file_id`, by its id within the Doc: its tab's
/// `tabId` and its own `headingId`, which Docs keeps through edits to the
/// heading's text. No stamp: a heading has no time of its own.
pub fn heading(source_id: &str, file_id: &str, in_doc: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_HEADING,
        composite_key(&[file_id, in_doc]),
        None,
    )
}

/// A slide in the deck `file_id`, by its `objectId`, which Slides keeps
/// when slides are added, moved or edited around it. No stamp, as for a
/// heading.
pub fn slide(source_id: &str, file_id: &str, object_id: &str) -> Identity {
    IDS.mint(
        source_id,
        KIND_SLIDE,
        composite_key(&[file_id, object_id]),
        None,
    )
}

/// A part of the file `file_id`'s document Datalib composes, by what it
/// is: `["opening"]`, `["unplaced"]`, or `["after", comment_id]` for the
/// text that goes on after a comment thread. No stamp: a part has no
/// time of its own.
pub fn part(source_id: &str, file_id: &str, what: &[&str]) -> Identity {
    let mut key = vec![file_id];
    key.extend_from_slice(what);
    IDS.mint(source_id, KIND_PART, composite_key(&key), None)
}

/// `comment_key` is the raw store's, `{file}#{comment}`.
pub fn comment(source_id: &str, comment_key: &str, created_time: Option<&str>) -> Identity {
    IDS.mint(
        source_id,
        KIND_COMMENT,
        comment_key.to_string(),
        created_time.and_then(record_stamp_ms),
    )
}

/// `{file}#{comment}#{reply}`.
pub fn reply(source_id: &str, reply_key: &str, created_time: Option<&str>) -> Identity {
    IDS.mint(
        source_id,
        KIND_REPLY,
        reply_key.to_string(),
        created_time.and_then(record_stamp_ms),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::entity_id_str;

    #[test]
    fn natural_key_regenerates_the_uuid() {
        let at = Some("2364-03-02T09:00:00.000Z");
        for got in [
            file("src", "1Log"),
            folder("src", "0Logs"),
            drive("src", "0Eng"),
            user("src", "email:picard@enterprise.test"),
            people("src"),
            comment("src", "1Log#AAA", at),
            reply("src", "1Log#AAA#BBB", at),
            part("src", "1Log", &["after", "AAA"]),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    None,
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
        assert_ne!(
            comment("src", "x", at).uuid,
            reply("src", "x", at).uuid,
            "the kind separates one key"
        );
    }
}
