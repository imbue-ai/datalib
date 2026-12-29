// What each piece of a rendered document says, in order, kept apart from
// how it is drawn, so the viewer, an export and the search index can each
// draw it their own way (docs/dev/plans/documents_to_blocks.md,
// "Store the body, format on read"). An item's piece keeps what its box
// shows that its node does not hold; who wrote it, when, and who
// reacted are read from the rows when it is drawn. No layout is kept: what
// is drawn between items (a chat's heading, its folds) is worked out from
// these facts whenever the document is read. Held by the render store
// alone; the grid index never copies it.

use datalib_etl_macros::PortableTable;
use serde::{Deserialize, Serialize};

/// What a document says, piece by piece: one row for each node with text of
/// its own, and for each piece that is no node's.
#[derive(
    Debug, Clone, Default, PartialEq, Serialize, Deserialize, PortableTable, sqlx::FromRow,
)]
#[portable_table(table = "sections", primary_key = "document_uuid, order_key")]
pub struct SectionRow {
    /// The document, a `datalib_nodes.uuid`.
    #[col(sql = "TEXT")]
    pub document_uuid: String,
    /// Where the piece sits in its document: sort by this, as text. Numbers
    /// and words written so that they sort as themselves; it says nothing
    /// else.
    ///
    /// `datalib_etl_render::order_key`.
    #[col(sql = "TEXT")]
    pub order_key: String,
    /// The node whose words these are, a `datalib_nodes.uuid`; null for a
    /// piece that is no node's.
    ///
    /// An item's `data-section-uuid`.
    #[col(sql = "TEXT")]
    pub uuid: Option<String>,
    /// What the piece says, in the form `text_form` names.
    #[col(sql = "TEXT")]
    pub text: String,
    /// How `text` holds it: `plain`, `markdown`, `blocks` (a JSON list of
    /// paragraphs, quotes, lists and the like) or `event` (a calendar event's
    /// facts as JSON).
    ///
    /// [`TextForm`]. Drawn as markdown, and read for its words, only when the
    /// document is read.
    #[col(sql = "TEXT")]
    pub text_form: String,
    /// How the piece is drawn: `message` under a header with who and when,
    /// `chat` the same in a run of messages, `event` as one small line. Null
    /// for a piece drawn just as `text` has it.
    ///
    /// [`ItemForm`]. Null is the piece of a renderer that has not split an
    /// item's body off its header, or of no item. Its box and its fold are
    /// drawn around it from `class` and `folds`; `text` never holds either.
    #[col(sql = "TEXT")]
    pub form: Option<String>,
    /// What the header shows in place of an author, for a piece no one wrote:
    /// "Description", a file's name. Null where the header names the node's
    /// `author`.
    #[col(sql = "TEXT")]
    pub heading: Option<String>,
    /// The piece's own page at its source.
    ///
    /// Its header's `↗`.
    #[col(sql = "TEXT")]
    pub link: Option<String>,
    /// The reactions to it, in the order they are drawn: a JSON list, each
    /// with its emoji and the `uuid` of its own node, which says who reacted
    /// or how many. Null for none.
    ///
    /// A list of [`ReactionRef`].
    #[col(sql = "TEXT")]
    pub reactions: Option<String>,
    /// How many replies the thread this item opens has upstream; null
    /// where the source does not say. Those held are the document's other
    /// pieces.
    #[col(sql = "INTEGER")]
    pub replies: Option<i64>,
    /// A message that is machinery rather than conversation, an
    /// assistant's tool call or its result: a chat folds each run of them.
    #[col(sql = "INTEGER")]
    pub aside: bool,
    /// The versions of the conversation the message sits in where the
    /// account edited or regenerated it, outermost first, as a JSON list
    /// of each version's first message id: a chat folds each run of
    /// messages on a version it left. Null on the version the account
    /// last saw.
    #[col(sql = "TEXT")]
    pub branch: Option<String>,
    /// The source itself says of this message that the account has not read
    /// it.
    #[col(sql = "INTEGER")]
    pub unread: bool,
    /// Where the source instead keeps how far the account has read: whose
    /// `node_renders.read_through` says so for this message, its `document`'s
    /// or that of the `place` the document is in. It is unread where its
    /// `order_key` is past that. Null for the account's own message, and
    /// where the source keeps no such mark.
    ///
    /// [`ReadWith`].
    #[col(sql = "TEXT")]
    pub read_with: Option<String>,
    /// The item's node's `author` names who wrote it: a person, or the
    /// account. False where it stands in for an author the source does not
    /// name ("Unknown", one of several deleted accounts), whom no two
    /// messages are known to share.
    #[col(sql = "INTEGER")]
    pub author_named: bool,
    /// Who it was addressed to where it says so itself, as an email's To and
    /// Cc do: a JSON list of `role`, `name` and `handle`. Null for none.
    ///
    /// A list of [`Addressee`].
    #[col(sql = "TEXT")]
    pub addressed: Option<String>,
    /// Where the item is filed upstream, as it names them: an email's
    /// labels and mailboxes. A JSON list of strings; null for none.
    #[col(sql = "TEXT")]
    pub labels: Option<String>,
    /// How the box around the piece is styled, where it has one.
    ///
    /// A `<div>` naming the item, around what the piece says
    /// (`Section::in_box`).
    #[col(sql = "TEXT")]
    pub class: Option<String>,
}

/// How a piece's `text` holds what it says.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum TextForm {
    /// Text as a person typed it.
    Plain,
    /// Markdown someone else wrote.
    Markdown,
    /// A JSON list of blocks built from a record's fields
    /// (`datalib_etl_render::blocks`).
    Blocks,
    /// A calendar event's facts, as JSON (`datalib_etl_render::event`).
    Event,
}

impl TextForm {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// How an item's piece is drawn around its body.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ItemForm {
    /// A header naming who and when, then who it was addressed to, its
    /// labels, its body, its reactions and its replies.
    Message,
    /// A message in a chat: as a message, but its reactions are one pill
    /// per emoji, and one that continues its author's run has no header.
    Chat,
    /// One small line: when, and the body, which says what happened (a
    /// member joined, a chat was renamed).
    Event,
}

impl ItemForm {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// What the account reads a message with: how far it has read there says
/// whether it has read the message.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ReadWith {
    Document,
    /// Where the document is: a channel, for a thread in it.
    Place,
}

impl ReadWith {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// One reaction on an item, as its item draws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    /// The reaction's own uuid: its node, and its anchor in the item.
    pub uuid: String,
    pub emoji: String,
    /// Who reacted, as the source shows them; `None` for nobody named.
    pub name: Option<String>,
    pub handle: Option<String>,
    /// What is shown in place of a reactor where nobody is named ("3
    /// people").
    pub shown: Option<String>,
    /// How many reacted, where the source counts them and names nobody;
    /// one where `name` is who did.
    pub count: u32,
    /// The address of the picture the emoji is, where it is one the
    /// source keeps a copy of (a Slack workspace's own emoji); `emoji`
    /// then names it in text.
    pub image: Option<String>,
}

/// A reaction as `sections.reactions` keeps it: its node, and what
/// that row cannot say. The row keeps its emoji only as a plain-text
/// preview, which may not spell it as drawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionRef {
    pub uuid: String,
    pub emoji: String,
    /// [`Reaction::shown`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<String>,
    /// [`Reaction::image`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// One person an item was addressed to, as the item names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Addressee {
    pub role: AddressRole,
    pub name: String,
    /// The handle the item names them by (`email:…`, `tel:…`), where it
    /// names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum AddressRole {
    To,
    Cc,
    Bcc,
}

impl AddressRole {
    pub fn as_str(self) -> &'static str {
        self.into()
    }
    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

/// `addressed` as stored: `None` for nobody.
pub fn addressed_json(to: &[Addressee]) -> Option<String> {
    (!to.is_empty()).then(|| serde_json::to_string(to).expect("an addressee always serializes"))
}

/// `labels` as stored: `None` for none.
pub fn labels_json(labels: &[String]) -> Option<String> {
    (!labels.is_empty()).then(|| serde_json::to_string(labels).expect("strings serialize"))
}

/// `reactions` as stored: `None` for none.
pub fn reactions_json(reactions: &[Reaction]) -> Option<String> {
    let refs: Vec<ReactionRef> = reactions
        .iter()
        .map(|r| ReactionRef {
            uuid: r.uuid.clone(),
            emoji: r.emoji.clone(),
            shown: r.shown.clone(),
            image: r.image.clone(),
        })
        .collect();
    (!refs.is_empty()).then(|| serde_json::to_string(&refs).expect("a reaction always serializes"))
}

/// `None` for a column this build cannot read.
pub fn parse_reactions(json: &str) -> Option<Vec<ReactionRef>> {
    serde_json::from_str(json).ok()
}

/// `None` for a column this build cannot read.
pub fn parse_labels(json: &str) -> Option<Vec<String>> {
    serde_json::from_str(json).ok()
}

/// `None` for a column this build cannot read, which the caller treats as
/// nobody named.
pub fn parse_addressed(json: &str) -> Option<Vec<Addressee>> {
    serde_json::from_str(json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use strum::VariantArray;

    #[test]
    fn strum_and_serde_spell_a_role_alike() {
        for role in AddressRole::VARIANTS {
            let json = serde_json::to_string(role).unwrap();
            assert_eq!(json, format!("\"{}\"", role.as_str()));
            assert_eq!(AddressRole::parse(role.as_str()), Some(*role));
        }
        assert_eq!(AddressRole::parse("reply_to"), None);
    }

    #[test]
    fn strum_and_serde_spell_a_form_alike() {
        for form in ItemForm::VARIANTS {
            let json = serde_json::to_string(form).unwrap();
            assert_eq!(json, format!("\"{}\"", form.as_str()));
            assert_eq!(ItemForm::parse(form.as_str()), Some(*form));
        }
        assert_eq!(ItemForm::parse("page"), None);
        for form in TextForm::VARIANTS {
            let json = serde_json::to_string(form).unwrap();
            assert_eq!(json, format!("\"{}\"", form.as_str()));
            assert_eq!(TextForm::parse(form.as_str()), Some(*form));
        }
        assert_eq!(TextForm::parse("html"), None);
        for with in ReadWith::VARIANTS {
            let json = serde_json::to_string(with).unwrap();
            assert_eq!(json, format!("\"{}\"", with.as_str()));
            assert_eq!(ReadWith::parse(with.as_str()), Some(*with));
        }
        assert_eq!(ReadWith::parse("message"), None);
    }

    /// A reaction is kept as its node's uuid, its emoji, and what is
    /// shown in place of a reactor no one is named; the rest is its row's.
    #[test]
    fn a_reaction_is_kept_as_its_row_and_none_is_null() {
        let spock = Reaction {
            uuid: "r1".into(),
            emoji: "🖖".into(),
            name: Some("Spock".into()),
            handle: Some("email:spock@vulcan.test".into()),
            shown: None,
            count: 1,
            image: None,
        };
        let crowd = Reaction {
            uuid: "r2".into(),
            name: None,
            handle: None,
            shown: Some("3 people".into()),
            count: 3,
            ..spock.clone()
        };
        let json = reactions_json(&[spock, crowd]).unwrap();
        assert_eq!(
            json,
            r#"[{"uuid":"r1","emoji":"🖖"},{"uuid":"r2","emoji":"🖖","shown":"3 people"}]"#
        );
        assert_eq!(
            parse_reactions(&json),
            Some(vec![
                ReactionRef {
                    uuid: "r1".into(),
                    emoji: "🖖".into(),
                    shown: None,
                    image: None,
                },
                ReactionRef {
                    uuid: "r2".into(),
                    emoji: "🖖".into(),
                    shown: Some("3 people".into()),
                    image: None,
                },
            ])
        );
        assert_eq!(reactions_json(&[]), None);
    }

    #[test]
    fn addressees_round_trip_and_nobody_is_null() {
        let to = vec![
            Addressee {
                role: AddressRole::Cc,
                name: "Deanna Troi".into(),
                handle: None,
            },
            Addressee {
                role: AddressRole::To,
                name: "Data".into(),
                handle: Some("email:data@enterprise.starfleet".into()),
            },
        ];
        let json = addressed_json(&to).unwrap();
        assert_eq!(
            json,
            r#"[{"role":"cc","name":"Deanna Troi"},{"role":"to","name":"Data","handle":"email:data@enterprise.starfleet"}]"#
        );
        assert_eq!(parse_addressed(&json), Some(to));
        assert_eq!(addressed_json(&[]), None);
        let labels = vec!["Patrol routes".to_string()];
        assert_eq!(parse_labels(&labels_json(&labels).unwrap()), Some(labels));
        assert_eq!(labels_json(&[]), None);
    }
}
