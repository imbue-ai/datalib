//! What a message draws as, by its type and by which of msgstore's tables
//! say more of it.

use anyhow::Result;
use datalib_etl_chat_common::organize::Who;
use datalib_etl_chat_common::{ItemKind, SharedPlace};
use datalib_etl_organize::Row;
use datalib_etl_render::blocks::{self, typed, Block, Inline};
use datalib_schema::problems::{Problem, Reason};

// WhatsApp for Android's `message.message_type` codes. WhatsApp publishes
// none of them. 0-3, 5, 7, 9 and 16 are from The Binary Hick, "New
// msgstore, Who Dis?" (2022), and 4 and 15 from Belkasoft, "Android
// WhatsApp Forensics. Part II". The rest, and 15 and 16 again, are from
// which side tables a real backup's rows of each type join: 13 and 20
// only `message_media`, 15 `message_revoked`, 16 `message_location`, 90
// `message_call_log` (every one), 99 `message_album`. A call or a place is
// drawn from its own table's row whatever its type.
const TEXT: i64 = 0;
const IMAGE: i64 = 1;
const AUDIO: i64 = 2;
const VIDEO: i64 = 3;
const CONTACT_CARD: i64 = 4;
const LOCATION: i64 = 5;
const DOCUMENT: i64 = 9;
const GIF: i64 = 13;
/// "This message was deleted": the row stays, its content gone.
const DELETED: i64 = 15;
const LIVE_LOCATION: i64 = 16;
const STICKER: i64 = 20;
const CALL: i64 = 90;
/// An album: a row that groups the media messages after it, with nothing
/// of its own to show.
const ALBUM: i64 = 99;
/// Types from here up are system events in older backups (a chat renamed,
/// a member added); one that carries text is drawn as a system line.
const FIRST_SYSTEM_EVENT: i64 = 50;

/// "Messages are end-to-end encrypted", "you added …", its text most often
/// empty.
pub const SYSTEM_NOTICE: i64 = 7;

/// What a message is besides its `message` row, from its own table.
#[derive(Debug, Clone, PartialEq)]
pub enum Detail {
    Call(Call),
    Location(Location),
}

/// A row of `call_log`.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub video: bool,
    pub duration_s: i64,
}

/// A row of `message_location`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Location {
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub final_latitude: Option<f64>,
    pub final_longitude: Option<f64>,
    pub place_name: Option<String>,
    pub place_address: Option<String>,
    pub url: Option<String>,
}

impl Call {
    pub fn read(row: &Row) -> Result<Self> {
        Ok(Call {
            video: row.number::<i64>("video_call")?.unwrap_or(0) != 0,
            duration_s: row.number("duration")?.unwrap_or(0),
        })
    }
}

impl Location {
    pub fn read(row: &Row) -> Result<Self> {
        let own = |column| row.get(column).map(String::from);
        Ok(Location {
            latitude: row.number("latitude")?,
            longitude: row.number("longitude")?,
            final_latitude: row.number("live_location_final_latitude")?,
            final_longitude: row.number("live_location_final_longitude")?,
            place_name: own("place_name"),
            place_address: own("place_address"),
            url: own("url"),
        })
    }
}

/// Who a line about a message names: its author, and the other side of a
/// call the account made.
pub struct Between {
    pub author: Who,
    pub peer: Who,
}

impl Between {
    fn is_mine(&self) -> bool {
        self.author == Who::Account
    }
}

/// How a message draws: its kind, what it says, and the problem
/// when render cannot show it.
#[derive(Debug, PartialEq)]
pub struct Body {
    pub kind: ItemKind,
    pub text: Vec<Block>,
    pub place: Option<SharedPlace>,
    pub problem: Option<Problem>,
}

impl Body {
    fn text(text: String) -> Self {
        Body {
            kind: ItemKind::Text,
            text: typed(&text),
            place: None,
            problem: None,
        }
    }

    fn system(line: Vec<Inline>) -> Self {
        Body {
            kind: ItemKind::System,
            text: vec![Block::Para(line)],
            place: None,
            problem: None,
        }
    }
}

/// A message with a `message_media` row is an attachment whatever its
/// type. Without one, each type draws as what it is; a type with nothing
/// to show is never an empty message.
pub fn body_of(
    message_type: i64,
    text: Option<Vec<Block>>,
    has_attachments: bool,
    detail: Option<&Detail>,
    who: Between,
) -> Body {
    let has_text = text.is_some();
    let as_is = |kind| Body {
        kind,
        text: text.unwrap_or_default(),
        place: None,
        problem: None,
    };
    if has_attachments {
        return as_is(ItemKind::Attachment);
    }
    // A call or a place is known by its own table's row, whatever its type.
    match detail {
        Some(Detail::Call(call)) => return Body::system(call_line(call, who)),
        Some(Detail::Location(at)) => return location_body(message_type == LIVE_LOCATION, at),
        None => {}
    }
    match message_type {
        TEXT => as_is(ItemKind::Text),
        SYSTEM_NOTICE => as_is(ItemKind::System),
        CALL if who.is_mine() => Body::system(vec![blocks::text("Call to "), who.peer.drawn()]),
        CALL => Body::system(vec![blocks::text("Call from "), who.author.drawn()]),
        ALBUM if who.is_mine() => Body::system(vec![blocks::text("You sent an album")]),
        ALBUM => Body::system(vec![who.author.drawn(), blocks::text(" sent an album")]),
        DELETED if who.is_mine() => Body::system(vec![blocks::text("You deleted a message")]),
        DELETED => Body::system(vec![who.author.drawn(), blocks::text(" deleted a message")]),
        IMAGE | AUDIO | VIDEO | CONTACT_CARD | DOCUMENT | GIF | STICKER | LOCATION
        | LIVE_LOCATION
            if !has_text =>
        {
            Body::text(format!("{}, not in this backup", media_label(message_type)))
        }
        mt if has_text && mt >= FIRST_SYSTEM_EVENT => as_is(ItemKind::System),
        _ if has_text => as_is(ItemKind::Text),
        mt => Body {
            problem: Some(Problem::explained(
                Reason::UncoveredType,
                Some("message_type".to_string()),
                &format!("message_type {mt} with no text, which render does not know how to draw"),
            )),
            ..Body::system(vec![blocks::text(format!(
                "A WhatsApp message of a kind Datalib cannot show yet (type {mt})"
            ))])
        },
    }
}

fn media_label(message_type: i64) -> &'static str {
    match message_type {
        IMAGE => "Photo",
        AUDIO => "Audio",
        VIDEO => "Video",
        CONTACT_CARD => "Contact card",
        DOCUMENT => "Document",
        GIF => "GIF",
        STICKER => "Sticker",
        LOCATION => "Location",
        LIVE_LOCATION => "Live location",
        _ => "Message",
    }
}

/// "Missed voice call from Riker", "Video call to Riker, 4:12". A call
/// with no duration was not picked up.
fn call_line(call: &Call, who: Between) -> Vec<Inline> {
    let (medium, cap) = if call.video {
        ("video", "Video")
    } else {
        ("voice", "Voice")
    };
    let length = (call.duration_s > 0).then(|| clock(call.duration_s));
    let (before, person, after) = match (who.is_mine(), length) {
        (false, None) => (
            format!("Missed {medium} call from "),
            who.author.drawn(),
            None,
        ),
        (false, Some(l)) => (format!("{cap} call from "), who.author.drawn(), Some(l)),
        (true, None) => (
            format!("{cap} call to "),
            who.peer.drawn(),
            Some("not answered".to_string()),
        ),
        (true, Some(l)) => (format!("{cap} call to "), who.peer.drawn(), Some(l)),
    };
    let after = after.map(|a| blocks::text(format!(", {a}")));
    [blocks::text(before), person]
        .into_iter()
        .chain(after)
        .collect()
}

/// `m:ss`, or `h:mm:ss` from an hour.
fn clock(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// A place sent: its name and address, and where it is; a live
/// location where its sharing ended, where the backup has that. A link
/// the place came with is the message's text. A place the backup holds no
/// coordinates for is said in words, as WhatsApp shows it.
fn location_body(live: bool, at: &Location) -> Body {
    let named: Vec<&str> = [at.place_name.as_deref(), at.place_address.as_deref()]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let name = (!named.is_empty()).then(|| named.join(", "));
    let (lat, lon) = match (at.final_latitude, at.final_longitude) {
        (Some(lat), Some(lon)) if live => (Some(lat), Some(lon)),
        _ => (at.latitude, at.longitude),
    };
    let url = at.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    let (Some(lat), Some(lon)) = (lat, lon) else {
        let what = if live { "Live location" } else { "Location" };
        let said: Vec<String> = [name, url.map(str::to_string)]
            .into_iter()
            .flatten()
            .collect();
        return Body::text(if said.is_empty() {
            what.to_string()
        } else {
            format!("{what}: {}", said.join(" "))
        });
    };
    Body {
        kind: ItemKind::Text,
        text: url.map(typed).unwrap_or_default(),
        place: Some(SharedPlace {
            name,
            lat,
            lon,
            live,
        }),
        problem: None,
    }
}
