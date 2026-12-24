//! An item's piece of a document as facts, and the one drawing of them.
//!
//! A renderer hands an item over as an [`Item`]; the render store keeps in
//! `sections` the facts its node does not hold, and whatever reads the
//! document draws the piece from those and the rows ([`Item::of_row`])
//! with [`Item::draw`], the function render drew it with. So nothing drawn
//! around a body is stored, and what is read is what was rendered.

use std::collections::HashMap;

use datalib_handle::Handle;
use datalib_schema::sections::{
    addressed_json, labels_json, parse_addressed, parse_labels, parse_reactions, reactions_json,
    AddressRole, Addressee, ItemForm, Reaction, SectionRow,
};

use crate::blocks::{self, Block, Inline};
use crate::html::escape_md_inline;
use crate::message::{chip_link, labels_run, message_stamp, timestamp, MessageHeader};

/// What an item's piece says and shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub form: ItemForm,
    /// What the item says ([`crate::blocks`]).
    pub body: Vec<Block>,
    /// Who it was addressed to, where it says so itself.
    pub addressed: Vec<Addressee>,
    /// Where it is filed upstream.
    pub labels: Vec<String>,
    /// Who wrote it, as shown, and as its node's `author` says; `None`
    /// for nobody.
    pub author: Option<String>,
    /// Who wrote it, as a handle (`Handle::as_str`).
    pub author_handle: Option<String>,
    /// When: an RFC 3339 instant, `Z` for an unknown clock, or a day.
    pub at: Option<String>,
    /// What the header shows where an author would be, for an item no one
    /// wrote: "Description", a file's name.
    pub heading: Option<String>,
    /// The item's own page at its source.
    pub link: Option<String>,
    /// In the order they are drawn.
    pub reactions: Vec<Reaction>,
    pub replies: Option<Replies>,
}

/// How many replies a thread has upstream, and how many of them the
/// mirror holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Replies {
    pub upstream: u64,
    pub held: u64,
}

impl Item {
    /// An item of `form` saying `body`, with no other facts yet.
    pub fn new(form: ItemForm, body: Vec<Block>) -> Self {
        Self {
            form,
            body,
            addressed: Vec::new(),
            labels: Vec::new(),
            author: None,
            author_handle: None,
            at: None,
            heading: None,
            link: None,
            reactions: Vec::new(),
            replies: None,
        }
    }

    /// What is inside the item's box. Each part is a block of markdown
    /// with a blank line after it. A chat message that `continues` its
    /// author's run, as its reader works out ([`crate::layout`]), is drawn
    /// with no header, under the first message's.
    pub fn draw(&self, continues: bool) -> String {
        match self.form {
            ItemForm::Event => format!(
                "*<small>{ts} — system: {body}</small>*\n\n",
                ts = blocks::inline(&[self.stamp()]),
                body = crate::blocks::draw(&self.body).trim_end(),
            ),
            ItemForm::Message | ItemForm::Chat => {
                let chat = self.form == ItemForm::Chat;
                let blocks = [
                    Some(if chat && continues {
                        self.continued()
                    } else {
                        self.header()
                    }),
                    recipients_line(&self.addressed),
                    Some(crate::blocks::draw(&self.body).trim_end().to_string())
                        .filter(|b| !b.is_empty()),
                    if chat {
                        reaction_pills(&self.reactions)
                    } else {
                        reactions_list(&self.reactions)
                    },
                    self.replies.and_then(replies_line),
                ];
                blocks.into_iter().flatten().map(|b| b + "\n\n").collect()
            }
        }
    }

    /// What it says under who said it and when.
    pub fn headed(&self) -> Vec<Block> {
        let handle = self.author_handle.as_deref().and_then(Handle::parse);
        let who = match (self.author.as_deref().or(self.heading.as_deref()), handle) {
            (None, Some(handle)) => blocks::by_handle(&handle),
            (who, _) => blocks::name(who.unwrap_or_default()),
        };
        let mut out = vec![Block::Para(vec![who, blocks::text(" "), self.stamp()])];
        out.extend(self.body.iter().cloned());
        out
    }

    /// What a message that continues a run shows in place of its header:
    /// its time and its link, small, and no `##`, so the viewer finds no
    /// header in it.
    fn continued(&self) -> String {
        let parts = std::iter::once(self.stamp())
            .chain(labels_run(&self.labels()))
            .chain(self.link.as_deref().map(blocks::source_link));
        let parts = blocks::joined(parts.map(|run| vec![run]), blocks::text(" "));
        blocks::inline(&[blocks::span("msg-cont", parts)])
    }

    fn stamp(&self) -> Inline {
        match &self.at {
            Some(at) => message_stamp(at),
            None => timestamp(None, None),
        }
    }

    fn labels(&self) -> Vec<&str> {
        self.labels.iter().map(String::as_str).collect()
    }

    fn header(&self) -> String {
        let handle = self.author_handle.as_deref().and_then(Handle::parse);
        MessageHeader {
            author: self
                .author
                .as_deref()
                .or(self.heading.as_deref())
                .unwrap_or(""),
            handle: handle.as_ref(),
            stamp: self.at.as_deref(),
            labels: &self.labels(),
            source_url: self.link.as_deref(),
            ..Default::default()
        }
        .render()
    }

    /// The item as the render store keeps it, at `order_key` of
    /// `document_uuid`: what its node does not hold.
    pub fn row(&self, document_uuid: &str, order_key: String, uuid: Option<String>) -> SectionRow {
        let count = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let (text_form, text) = crate::blocks::stored(&self.body);
        SectionRow {
            document_uuid: document_uuid.to_string(),
            order_key,
            uuid,
            text,
            text_form: text_form.as_str().to_string(),
            form: Some(self.form.as_str().to_string()),
            heading: self.heading.clone(),
            link: self.link.clone(),
            reactions: reactions_json(&self.reactions),
            replies: self.replies.map(|r| count(r.upstream)),
            replies_held: self.replies.map(|r| count(r.held)),
            addressed: addressed_json(&self.addressed),
            labels: labels_json(&self.labels),
            ..SectionRow::default()
        }
    }

    /// The item a row keeps, with who wrote it and when from its node
    /// in `rows`, and each reaction from its own. `None` for a row that
    /// keeps a piece whole, or one in a form this build does not know,
    /// or whose body it cannot read. A reaction whose row is not in `rows`
    /// is not drawn.
    pub fn of_row(row: &SectionRow, rows: &HashMap<String, RowFacts>) -> Option<Self> {
        let form = ItemForm::parse(row.form.as_deref()?)?;
        let body = crate::blocks::read(&row.text_form, &row.text, row.uuid.as_deref()).ok()?;
        let count = |n: Option<i64>| u64::try_from(n.unwrap_or(0)).unwrap_or(0);
        let own = row.uuid.as_ref().and_then(|uuid| rows.get(uuid));
        let reactions = row
            .reactions
            .as_deref()
            .and_then(parse_reactions)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| {
                let facts = rows.get(&r.uuid)?;
                Some(Reaction {
                    emoji: r.emoji,
                    name: facts.author.clone(),
                    handle: facts.author_handle.clone(),
                    count: facts
                        .item_count
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(1),
                    uuid: r.uuid,
                    shown: r.shown,
                    image: r.image,
                })
            })
            .collect();
        Some(Self {
            form,
            body,
            addressed: row
                .addressed
                .as_deref()
                .and_then(parse_addressed)
                .unwrap_or_default(),
            labels: row
                .labels
                .as_deref()
                .and_then(parse_labels)
                .unwrap_or_default(),
            author: own.and_then(|r| r.author.clone()),
            author_handle: own.and_then(|r| r.author_handle.clone()),
            at: own.and_then(|r| r.created_at.clone()),
            heading: row.heading.clone(),
            link: row.link.clone(),
            reactions,
            replies: row.replies.map(|upstream| Replies {
                upstream: count(Some(upstream)),
                held: count(row.replies_held),
            }),
        })
    }
}

/// What an item's node, or a reaction's, says that its piece draws.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct RowFacts {
    pub uuid: String,
    pub author: Option<String>,
    pub author_handle: Option<String>,
    pub created_at: Option<String>,
    /// How many reacted, on a reaction's row that names nobody.
    pub item_count: Option<i64>,
}

/// A person named in an item: a chip where there is a handle this build
/// reads, else their name as text in `class`.
fn named(name: &str, handle: Option<&str>, class: &str) -> String {
    match handle.and_then(Handle::parse) {
        Some(h) => chip_link(name, &h),
        None => format!("<span class=\"{class}\">{}</span>", escape_md_inline(name)),
    }
}

/// Who an item was addressed to, one paragraph straight under its header:
/// `To [Will Riker](mailto:…), …; Cc …`. A paragraph with inline HTML, not
/// an HTML block, because markdown is not parsed inside a block and the
/// chips have to be.
pub fn recipients_line(addressed: &[Addressee]) -> Option<String> {
    let groups: Vec<String> = [
        (AddressRole::To, "To"),
        (AddressRole::Cc, "Cc"),
        (AddressRole::Bcc, "Bcc"),
    ]
    .into_iter()
    .filter_map(|(role, label)| {
        let names: Vec<String> = addressed
            .iter()
            .filter(|a| a.role == role)
            .map(|a| named(&a.name, a.handle.as_deref(), "msg-recipient"))
            .collect();
        (!names.is_empty()).then(|| {
            format!(
                "<span class=\"msg-recipients-role\">{label}</span> {}",
                names.join(", ")
            )
        })
    })
    .collect();
    (!groups.is_empty()).then(|| {
        format!(
            "<span class=\"msg-recipients\">{}</span>",
            groups.join("; ")
        )
    })
}

/// One bullet per reaction, each anchored by its own uuid so its grid
/// row's click lands on it.
fn reactions_list(reactions: &[Reaction]) -> Option<String> {
    let bullets: Vec<String> = reactions
        .iter()
        .map(|r| {
            format!(
                "- <span id=\"m-{uuid}\" data-section-uuid=\"{uuid}\">{emoji} {who}</span>",
                uuid = r.uuid,
                emoji = drawn_emoji(r),
                who = reactor(r),
            )
        })
        .collect();
    (!bullets.is_empty()).then(|| bullets.join("\n"))
}

/// One pill per emoji, saying how many reacted with it, in the order the
/// reactions are drawn. Each reactor is in the pill, anchored by the
/// reaction's own uuid so its node's click lands on it; the viewer
/// shows them on hover.
fn reaction_pills(reactions: &[Reaction]) -> Option<String> {
    let mut emojis: Vec<(&str, Vec<&Reaction>)> = Vec::new();
    for r in reactions {
        match emojis.iter_mut().find(|(e, _)| *e == r.emoji) {
            Some((_, rs)) => rs.push(r),
            None => emojis.push((&r.emoji, vec![r])),
        }
    }
    let pills: Vec<String> = emojis
        .into_iter()
        .map(|(_, rs)| {
            let who: Vec<String> = rs
                .iter()
                .map(|r| {
                    format!(
                        "<span id=\"m-{uuid}\" data-section-uuid=\"{uuid}\">{}</span>",
                        reactor(r),
                        uuid = r.uuid,
                    )
                })
                .collect();
            format!(
                "<span class=\"msg-reaction\">{emoji} {n}<span class=\"msg-reactors\"> {who}</span></span>",
                emoji = drawn_emoji(rs[0]),
                n = rs.iter().map(|r| r.count).sum::<u32>(),
                who = who.join(", "),
            )
        })
        .collect();
    (!pills.is_empty()).then(|| pills.join(" "))
}

/// A reaction's emoji as text, or the picture it is.
fn drawn_emoji(r: &Reaction) -> String {
    match &r.image {
        Some(address) => crate::html::emoji_image(address, &r.emoji),
        None => escape_md_inline(&r.emoji),
    }
}

fn reactor(r: &Reaction) -> String {
    let name = r.name.as_deref().or(r.shown.as_deref()).unwrap_or("");
    match r.handle.as_deref().and_then(Handle::parse) {
        Some(h) => chip_link(name, &h),
        None => escape_md_inline(name),
    }
}

fn replies_line(replies: Replies) -> Option<String> {
    let noun = match replies.upstream {
        0 => return None,
        1 => "reply",
        _ => "replies",
    };
    let missing = match replies.upstream.saturating_sub(replies.held) {
        0 => String::new(),
        n => format!(" · {n} not mirrored yet"),
    };
    Some(format!(
        "<span class=\"msg-replies\">{} {noun}{missing}</span>",
        replies.upstream
    ))
}

impl Item {
    /// The nodes this item's piece reads when it is drawn back, as
    /// render writes them: its own as `uuid`, and each reaction's.
    pub(crate) fn rows(&self, uuid: &str) -> HashMap<String, RowFacts> {
        let own = RowFacts {
            uuid: uuid.into(),
            author: self.author.clone(),
            author_handle: self.author_handle.clone(),
            created_at: self.at.clone(),
            ..RowFacts::default()
        };
        let reactions = self.reactions.iter().map(|r| RowFacts {
            uuid: r.uuid.clone(),
            author: r.name.clone(),
            author_handle: r.handle.clone(),
            item_count: r.name.is_none().then_some(i64::from(r.count)),
            ..RowFacts::default()
        });
        std::iter::once(own)
            .chain(reactions)
            .map(|r| (r.uuid.clone(), r))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(item: &Item, uuid: &str) -> HashMap<String, RowFacts> {
        item.rows(uuid)
    }

    fn read_back(item: &Item) -> Option<Item> {
        Item::of_row(
            &item.row(
                "doc",
                crate::order_key::OrderKey::position(0).into_string(),
                Some("m1".into()),
            ),
            &rows_of(item, "m1"),
        )
    }

    fn spock(uuid: &str, emoji: &str, name: &str) -> Reaction {
        Reaction {
            count: 1,
            uuid: uuid.into(),
            emoji: emoji.into(),
            name: Some(name.into()),
            handle: None,
            shown: None,
            image: None,
        }
    }

    fn riker() -> Item {
        Item {
            addressed: vec![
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
            ],
            labels: vec!["Bridge <crew>".into(), "Inbox".into()],
            author: Some("Will Riker".into()),
            author_handle: Some("email:riker@enterprise.starfleet".into()),
            at: Some("2364-04-11T09:00:00+01:00".into()),
            link: Some("https://example.invalid/m/1".into()),
            reactions: vec![spock("r1", "🖖", "Spock")],
            replies: Some(Replies {
                upstream: 3,
                held: 1,
            }),
            ..Item::new(ItemForm::Message, vec![Block::Plain("Engage.".into())])
        }
    }

    /// Every part of a message is drawn from its facts, in order, a blank
    /// line after each.
    #[test]
    fn a_message_is_drawn_from_its_facts() {
        let drawn = riker().draw(false);
        let blocks: Vec<&str> = drawn.split("\n\n").collect();
        assert_eq!(blocks.len(), 6, "{drawn}");
        assert!(blocks[0].starts_with("## [Will Riker](mailto:riker@enterprise.starfleet "));
        assert!(blocks[0].contains("datetime=\"2364-04-11T09:00:00+01:00\""));
        assert!(blocks[0].contains(
            "</time> <span class=\"msg-labels\"><span class=\"msg-label\">Bridge &lt;crew&gt;</span> \
             <span class=\"msg-label\">Inbox</span></span> <a class=\"source-link\""
        ));
        assert!(blocks[0].ends_with("noreferrer\">↗</a>"));
        assert_eq!(
            blocks[1],
            "<span class=\"msg-recipients\"><span class=\"msg-recipients-role\">To</span> \
             [Data](mailto:data@enterprise.starfleet \"Data <data@enterprise.starfleet>\"); \
             <span class=\"msg-recipients-role\">Cc</span> \
             <span class=\"msg-recipient\">Deanna Troi</span></span>"
        );
        assert_eq!(blocks[2], "Engage.");
        assert_eq!(
            blocks[3],
            "- <span id=\"m-r1\" data-section-uuid=\"r1\">🖖 Spock</span>"
        );
        assert_eq!(
            blocks[4],
            "<span class=\"msg-replies\">3 replies · 2 not mirrored yet</span>"
        );
        assert_eq!(blocks[5], "");
    }

    /// In a chat, a run's later message has no header but its time and
    /// link, and reactions are one pill per emoji naming who reacted.
    #[test]
    fn a_chat_message_continues_a_run_and_counts_its_reactions() {
        let item = Item {
            form: ItemForm::Chat,
            reactions: vec![
                spock("r1", "👍", "Picard"),
                spock("r2", "👍", "Riker"),
                spock("r3", "🖖", "Spock"),
            ],
            ..riker()
        };
        let drawn = item.draw(true);
        let blocks: Vec<&str> = drawn.split("\n\n").collect();
        assert!(!drawn.contains("## "), "{drawn}");
        assert!(
            blocks[0].starts_with("<span class=\"msg-cont\"><time class=\"msg-ts\""),
            "{drawn}"
        );
        assert!(blocks[0].ends_with("noreferrer\">↗</a></span>"), "{drawn}");
        assert!(
            blocks[0].contains("<span class=\"msg-label\">Inbox</span>"),
            "{drawn}"
        );
        assert_eq!(
            blocks[3],
            "<span class=\"msg-reaction\">👍 2<span class=\"msg-reactors\"> \
             <span id=\"m-r1\" data-section-uuid=\"r1\">Picard</span>, \
             <span id=\"m-r2\" data-section-uuid=\"r2\">Riker</span></span></span> \
             <span class=\"msg-reaction\">🖖 1<span class=\"msg-reactors\"> \
             <span id=\"m-r3\" data-section-uuid=\"r3\">Spock</span></span></span>"
        );
        assert!(item.draw(false).starts_with("## [Will Riker]"));
        assert_eq!(read_back(&item), Some(item));
    }

    /// An item no one wrote shows its heading where an author would be,
    /// and a reaction no one is named for shows how many reacted; both
    /// are kept, since no row says them.
    #[test]
    fn a_heading_and_a_count_stand_where_no_one_is_named() {
        let crowd = Reaction {
            name: None,
            shown: Some("3 people".into()),
            count: 3,
            ..spock("r2", "🖖", "")
        };
        let item = Item {
            heading: Some("Custom instructions".into()),
            reactions: vec![spock("r1", "🖖", "Spock"), crowd],
            form: ItemForm::Chat,
            ..Item::new(ItemForm::Message, vec![Block::Plain("Engage.".into())])
        };
        let drawn = item.draw(false);
        assert!(
            drawn.starts_with("## <span class=\"msg-author\">Custom instructions</span>"),
            "{drawn}"
        );
        assert!(drawn.contains("🖖 4<span"), "{drawn}");
        assert!(drawn.contains("\">3 people</span>"), "{drawn}");
        let row = item.row(
            "doc",
            crate::order_key::OrderKey::position(0).into_string(),
            Some("m1".into()),
        );
        assert_eq!(row.heading.as_deref(), Some("Custom instructions"));
        assert_eq!(
            row.reactions.as_deref(),
            Some(r#"[{"uuid":"r1","emoji":"🖖"},{"uuid":"r2","emoji":"🖖","shown":"3 people"}]"#)
        );
        assert_eq!(read_back(&item), Some(item));
    }

    /// A reaction whose row the store does not hold is not drawn, rather
    /// than drawn with nobody and nothing.
    #[test]
    fn a_reaction_without_its_row_is_not_drawn() {
        let item = riker();
        let mut rows = rows_of(&item, "m1");
        rows.remove("r1");
        let back = Item::of_row(
            &item.row(
                "doc",
                crate::order_key::OrderKey::position(0).into_string(),
                Some("m1".into()),
            ),
            &rows,
        )
        .unwrap();
        assert!(back.reactions.is_empty());
    }

    /// A message with nothing but a header is its header; one with no
    /// author or time says so rather than inventing either.
    #[test]
    fn a_bare_message_is_its_header() {
        let item = Item::new(ItemForm::Message, Vec::new());
        assert_eq!(
            item.draw(false),
            "## <span class=\"msg-ts\">(no timestamp)</span>\n\n"
        );
    }

    #[test]
    fn an_event_is_one_small_line() {
        let item = Item {
            at: Some("2364-04-11T09:00:00Z".into()),
            ..Item::new(ItemForm::Event, vec![Block::Plain("Worf joined".into())])
        };
        assert_eq!(
            item.draw(false),
            "*<small><time class=\"msg-ts\" datetime=\"2364-04-11T09:00:00Z\" \
             title=\"2364-04-11 09:00:00 UTC\">Sat Apr 11th, 2364 at 09:00</time> \
             — system: Worf joined</small>*\n\n"
        );
    }

    /// What the store keeps of an item, with its rows, is the item: read
    /// back, it draws the same piece. Who wrote it and when are its row's,
    /// not kept twice.
    #[test]
    fn an_item_round_trips_through_its_row() {
        let item = riker();
        let row = item.row(
            "doc",
            crate::order_key::OrderKey::position(3).into_string(),
            Some("m1".into()),
        );
        assert_eq!(row.form.as_deref(), Some("message"));
        assert_eq!(row.heading, None);
        assert_eq!(read_back(&item), Some(item.clone()));
        let event = Item::new(ItemForm::Event, vec![Block::Plain("Worf joined".into())]);
        assert_eq!(read_back(&event), Some(event));
    }

    /// A row kept whole, or in a form a newer build wrote, is no item.
    #[test]
    fn a_whole_piece_or_an_unknown_form_is_no_item() {
        let mut row = riker().row(
            "doc",
            crate::order_key::OrderKey::position(0).into_string(),
            None,
        );
        row.form = None;
        assert_eq!(Item::of_row(&row, &HashMap::new()), None);
        row.form = Some("page".into());
        assert_eq!(Item::of_row(&row, &HashMap::new()), None);
    }

    #[test]
    fn replies_say_how_many_are_not_mirrored() {
        let line = |upstream, held| replies_line(Replies { upstream, held });
        assert_eq!(line(0, 0), None);
        assert_eq!(
            line(1, 1).as_deref(),
            Some("<span class=\"msg-replies\">1 reply</span>")
        );
        assert_eq!(
            line(2, 5).as_deref(),
            Some("<span class=\"msg-replies\">2 replies</span>"),
            "a reply held after upstream deleted it is none missing"
        );
    }
}
