//! Shared "section anchor" helpers for provider renderers, and the
//! [`Section`] a renderer hands over so a document can be read section by
//! section without parsing its markdown.

use datalib_schema::folds::FoldRow;
use datalib_schema::providers::Provider;
use datalib_schema::sections::SectionRow;

use std::collections::{HashMap, HashSet};

use crate::blocks::Block;
use crate::item::{Item, RowFacts};
use crate::order_key::OrderKey;

/// One section of a rendered document, in document order. `uuid` is the
/// section's `data-section-uuid` — a message, a contact — so a row of the
/// grid names the section it came from; `None` for a section that belongs
/// to no row: a page's text between its items. `says` is what the piece
/// says ([`crate::blocks`]): the box it is drawn in and the fold it opens
/// are facts beside it
/// (`class`, `fold`), drawn only when the document is read
/// ([`Section::draw`], [`crate::layout`]), so nothing reads them back out
/// of the text. A chat hands over only its messages: what is drawn between
/// them is its reader's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub uuid: Option<String>,
    pub says: Vec<Block>,
    /// What the render store keeps of it (`sections`).
    pub kept: Kept,
    /// The class of the box `md` is drawn in ([`Section::in_box`]); `None`
    /// for a section in no box.
    pub class: Option<String>,
    /// The fold it opens or closes ([`Section::fold_open`]); `None` for a
    /// section that does neither.
    pub fold: Option<Fold>,
    /// What a chat's reader lays it out by, where it is a chat's message.
    pub chat: ChatFacts,
    /// Where it sits among its document's pieces ([`Section::at`]); `None`
    /// for a piece kept at its position.
    pub order_key: Option<OrderKey>,
}

/// What a chat's layout reads of one of its messages
/// ([`crate::layout`]). The default for every piece that is no chat's
/// message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatFacts {
    /// A tool call or its result: each run of them is folded.
    pub aside: bool,
    /// The versions of the conversation it sits in where the account
    /// edited or regenerated it, outermost first, each named by its first
    /// message's id: each run on a version the account left is folded.
    /// Empty on the version the account last saw.
    pub branch: Vec<String>,
    /// The account has not read it.
    pub unread: bool,
    /// Its row's `author` names who wrote it, rather than standing in for
    /// an author the source does not name; only a named author's messages
    /// are drawn under one header.
    pub author_named: bool,
}

/// A `<details>` a renderer opens around a run of sections, or closes,
/// drawn when the document is read ([`draw_fold_open`], [`FOLD_CLOSE`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fold {
    /// Opens a fold drawn with `class` and `summary`, plain text.
    Open { class: String, summary: String },
    /// Closes the fold it is in.
    Close,
}

/// What of a section the render store keeps in `sections`, for whatever
/// draws it again: the viewer, an export, the search index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The piece as what it says: from a renderer that has not handed
    /// its items over as facts, or a piece of no item's that still says
    /// something (a PDF's text).
    Whole,
    /// An item, as the facts its piece is drawn from.
    Item(Box<Item>),
}

impl Section {
    /// A piece saying `says`, the item `uuid` names where it is one's.
    pub fn says(uuid: Option<&str>, says: Vec<Block>) -> Self {
        Self {
            uuid: uuid.map(str::to_string),
            says,
            kept: Kept::Whole,
            class: None,
            fold: None,
            chat: ChatFacts::default(),
            order_key: None,
        }
    }

    /// An item's section in its box: the `<div>` naming the item, with
    /// `class`, drawn around what it says when it is read.
    pub fn in_box(uuid: &str, class: String, says: Vec<Block>) -> Self {
        Self {
            class: Some(class),
            ..Self::says(Some(uuid), says)
        }
    }

    /// An item in its box, kept as its facts and drawn from them as
    /// whatever reads it back draws it ([`Item::draw`]).
    pub fn item(uuid: &str, class: String, item: Item) -> Self {
        Self {
            kept: Kept::Item(Box::new(item)),
            ..Self::in_box(uuid, class, Vec::new())
        }
    }

    /// Opens a fold around the sections after it, up to the
    /// [`Section::fold_close`] that ends it: a `<details>` of `class`, its
    /// `<summary>` saying `summary`, plain text. What [`Section::then`]
    /// adds is the fold's first piece.
    pub fn fold_open(class: &str, summary: &str) -> Self {
        Self {
            fold: Some(Fold::Open {
                class: class.to_string(),
                summary: summary.to_string(),
            }),
            ..Self::says(None, Vec::new())
        }
    }

    /// Closes the fold it is in.
    pub fn fold_close() -> Self {
        Self {
            fold: Some(Fold::Close),
            ..Self::says(None, Vec::new())
        }
    }

    /// What the piece says drawn as markdown, inside its box: an item's
    /// from its facts.
    pub fn md(&self) -> String {
        match &self.kept {
            Kept::Item(item) => item.draw(false),
            Kept::Whole => crate::blocks::draw(&self.says),
        }
    }

    /// What the piece says, without what is drawn around it: an item's
    /// body.
    pub fn body(&self) -> &[Block] {
        match &self.kept {
            Kept::Item(item) => &item.body,
            Kept::Whole => &self.says,
        }
    }

    /// The section as markdown, its box and its fold drawn as its reader
    /// draws them.
    pub fn draw(&self, out: &mut String) {
        match &self.fold {
            Some(Fold::Open { class, summary }) => out.push_str(&draw_fold_open(class, summary)),
            Some(Fold::Close) => {
                out.push_str(&self.md());
                out.push_str(FOLD_CLOSE);
                return;
            }
            None => {}
        }
        match (&self.uuid, &self.class) {
            (Some(uuid), Some(class)) => out.push_str(&draw_box(uuid, class, &self.md())),
            _ => out.push_str(&self.md()),
        }
    }

    /// The section as a chat's message, which its reader lays out by
    /// `facts`.
    pub fn in_chat(self, facts: ChatFacts) -> Self {
        Self {
            chat: facts,
            ..self
        }
    }

    /// The section kept at `key` among its document's pieces rather than at
    /// its position, so it keeps its key when a piece is put before it.
    pub fn at(self, key: OrderKey) -> Self {
        Self {
            order_key: Some(key),
            ..self
        }
    }

    /// The section saying `more` after what it says: inside its box, or
    /// after a fold's summary as the fold's first piece.
    pub fn then(mut self, more: Vec<Block>) -> Self {
        self.says.extend(more);
        self
    }
}

/// The key each of `sections` is kept at: the ones the renderer named, in
/// the order it handed them, or each one's position where it named none.
/// Fails where it named some but not all, or names them out of order.
pub fn order_keys(document_uuid: &str, sections: &[Section]) -> anyhow::Result<Vec<String>> {
    let named = sections.iter().filter(|s| s.order_key.is_some()).count();
    if named == 0 {
        return Ok((0..sections.len())
            .map(|i| OrderKey::position(i).into_string())
            .collect());
    }
    anyhow::ensure!(
        named == sections.len(),
        "{named} of the {} pieces of {document_uuid} name an order key; a document's pieces name all or none",
        sections.len()
    );
    let keys: Vec<String> = sections
        .iter()
        .filter_map(|s| s.order_key.clone().map(OrderKey::into_string))
        .collect();
    if let Some(w) = keys.windows(2).find(|w| w[0] >= w[1]) {
        anyhow::bail!(
            "a piece of {document_uuid} keyed {} is handed after one keyed {}; pieces are handed in their keys' order",
            w[1],
            w[0]
        );
    }
    Ok(keys)
}

/// What in `sections` is not the body of one of the document's nodes,
/// `nodes` being their uuids: a piece names a node of its document, no
/// node has two pieces, and a piece names the document itself only where
/// it is the document's first piece, its own text above its parts. A
/// fold's opening or close that says nothing and names no node is a mark
/// of where the fold is, not a piece.
pub fn not_node_bodies(document_uuid: &str, sections: &[Section], nodes: &[&str]) -> Vec<String> {
    let nodes: HashSet<&str> = nodes.iter().copied().collect();
    let is_mark = |s: &Section| s.fold.is_some() && s.uuid.is_none() && s.says.is_empty();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut out = Vec::new();
    if let Some(i) = sections
        .iter()
        .enumerate()
        .filter(|(_, s)| !is_mark(s))
        .skip(1)
        .find(|(_, s)| s.uuid.as_deref() == Some(document_uuid))
        .map(|(i, _)| i)
    {
        out.push(format!(
            "the piece at {i} names the document, which only its first piece may"
        ));
    }
    for (i, s) in sections.iter().enumerate() {
        if is_mark(s) {
            continue;
        }
        let what = match (&s.fold, &s.uuid) {
            (Some(Fold::Open { .. }), _) => "a fold's opening",
            (Some(Fold::Close), _) => "a fold's close",
            _ => "a piece",
        };
        match s.uuid.as_deref() {
            None => out.push(format!("{what} at {i} names no node: {:?}", s.md())),
            Some(uuid) if !nodes.contains(uuid) => out.push(format!(
                "{what} at {i} names {uuid}, no node of the document"
            )),
            Some(uuid) => {
                if let Some(first) = seen.insert(uuid, i) {
                    out.push(format!(
                        "{what} at {i} names {uuid}, as the piece at {first} does"
                    ));
                }
            }
        }
    }
    out
}

/// The rows the render store keeps of a document's sections, each at its
/// key in `keys` ([`order_keys`]).
pub fn stored(document_uuid: &str, sections: &[Section], keys: &[String]) -> Vec<SectionRow> {
    sections
        .iter()
        .zip(keys)
        .map(|(s, key)| {
            let row = match &s.kept {
                Kept::Whole => {
                    let (form, text) = crate::blocks::stored(&s.says);
                    SectionRow {
                        document_uuid: document_uuid.to_string(),
                        order_key: key.clone(),
                        uuid: s.uuid.clone(),
                        text,
                        text_form: form.to_string(),
                        ..SectionRow::default()
                    }
                }
                Kept::Item(item) => item.row(document_uuid, key.clone(), s.uuid.clone()),
            };
            SectionRow {
                class: s.class.clone(),
                aside: s.chat.aside,
                branch: (!s.chat.branch.is_empty())
                    .then(|| serde_json::to_string(&s.chat.branch).expect("a list of strings")),
                unread: s.chat.unread,
                author_named: s.chat.author_named,
                ..row
            }
        })
        .collect()
}

/// The folds the store keeps of a document's sections, each at the key in
/// `keys` of the piece it marks.
pub fn folds(document_uuid: &str, sections: &[Section], keys: &[String]) -> Vec<FoldRow> {
    sections
        .iter()
        .zip(keys)
        .filter_map(|(s, key)| {
            let (class, summary) = match s.fold.as_ref()? {
                Fold::Open { class, summary } => (Some(class.clone()), Some(summary.clone())),
                Fold::Close => (None, None),
            };
            Some(FoldRow {
                document_uuid: document_uuid.to_string(),
                order_key: key.clone(),
                class,
                summary,
            })
        })
        .collect()
}

/// The `.md` a list of sections spells, each drawn ([`Section::draw`]).
pub fn join(sections: &[Section]) -> String {
    let mut out = String::new();
    for s in sections {
        s.draw(&mut out);
    }
    out
}

/// blake3 of what a renderer handed of a document, as hex:
/// `node_renders.text_hash_blake3`. The heading its reader draws, where it
/// has one, then each section: the node it is the body of, and what it
/// draws. The search index puts a document again only when this changes,
/// and it keeps each piece's node beside its text, so a piece handed to
/// another node with the same text must change it.
pub fn text_hash_blake3(heading: Option<&str>, sections: &[Section]) -> String {
    let mut hasher = blake3::Hasher::new();
    if let Some(heading) = heading {
        hasher.update(heading.as_bytes());
        hasher.update(b"\0");
    }
    let mut drawn = String::new();
    for s in sections {
        drawn.clear();
        s.draw(&mut drawn);
        hasher.update(s.uuid.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"\0");
        hasher.update(&(drawn.len() as u64).to_le_bytes());
        hasher.update(drawn.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// HTML attribute fragment that anchors a navigable section.
/// Identical shape across providers: `id="m-{uuid}"` for in-page
/// `#anchor` links and `data-section-uuid="{uuid}"` for the frontend's
/// row→preview lookup.
pub fn section_attrs(uuid: &str) -> String {
    format!(r#"id="m-{uuid}" data-section-uuid="{uuid}""#)
}

/// A message's box class: `msg`, `msg--{provider}` so per-provider CSS can
/// apply without each renderer inventing its own scheme, then `more`.
/// The class that marks a box as a part of a page (a PDF's page, a
/// device on a time-series page) rather than a message: the viewer draws
/// it flat and whole, with no card around it and no "Show more".
pub const PAGE_PART: &str = "msg--page";

pub fn msg_class(provider: Provider, more: &[&str]) -> String {
    let mut class = format!("msg msg--{provider}");
    for c in more {
        class.push(' ');
        class.push_str(c);
    }
    class
}

/// The opening tag of an item's box ([`Section::in_box`]).
pub fn box_open(uuid: &str, class: &str) -> String {
    format!(
        r#"<div {attrs} class="{class}">"#,
        attrs = section_attrs(uuid)
    )
}

/// What ends an item's box, the blank line after it included.
const BOX_CLOSE: &str = "</div>\n\n";

/// `inside` drawn in the box of `uuid` and `class`.
pub fn draw_box(uuid: &str, class: &str, inside: &str) -> String {
    format!("{}\n\n{inside}{BOX_CLOSE}", box_open(uuid, class))
}

/// How a fold opens ([`Section::fold_open`]).
pub fn draw_fold_open(class: &str, summary: &str) -> String {
    format!(
        "<details class=\"{class}\">\n<summary>{}</summary>\n\n",
        crate::html::escape_text(summary)
    )
}

/// How a fold closes, the blank line after it included.
pub const FOLD_CLOSE: &str = "</details>\n\n";

/// The nodes an item in `sections` reads, by uuid: its own and its
/// reactions', as the item holds them.
pub(crate) fn rows_of(sections: &[Section]) -> HashMap<String, RowFacts> {
    sections
        .iter()
        .filter_map(|s| match (&s.kept, &s.uuid) {
            (Kept::Item(item), Some(uuid)) => Some(item.rows(uuid)),
            _ => None,
        })
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored_here(document_uuid: &str, sections: &[Section]) -> Vec<SectionRow> {
        stored(
            document_uuid,
            sections,
            &order_keys(document_uuid, sections).unwrap(),
        )
    }

    fn folds_here(document_uuid: &str, sections: &[Section]) -> Vec<FoldRow> {
        folds(
            document_uuid,
            sections,
            &order_keys(document_uuid, sections).unwrap(),
        )
    }
    use crate::blocks::markdown;
    use crate::layout::Node;

    #[test]
    fn each_piece_is_one_node_of_its_documents_body() {
        let says = |u: Option<&str>, t: &str| Section::says(u, markdown(t));
        let nodes = ["d", "m1", "m2"];
        let check = |sections: &[Section]| not_node_bodies("d", sections, &nodes);

        assert!(check(&[says(Some("d"), "the whole page\n")]).is_empty());
        assert!(check(&[
            says(Some("d"), "# Ten Forward\n"),
            Section::fold_open("tool-group", "2 steps"),
            Section::in_box("m1", "msg".into(), markdown("Tea\n")),
            Section::fold_close(),
            Section::in_box("m2", "msg".into(), markdown("Earl Grey\n")),
        ])
        .is_empty());
        // Fold marks are not pieces: the document's first piece may name it.
        assert!(check(&[
            Section::fold_open("tool-group", "1 step"),
            says(Some("d"), "the whole page\n"),
            Section::fold_close(),
        ])
        .is_empty());

        let refused = |sections: &[Section], why: &str| {
            let got = check(sections);
            assert!(got.iter().any(|g| g.contains(why)), "{why}: {got:?}");
        };
        refused(&[says(None, "stray\n")], "names no node");
        refused(&[says(Some("m9"), "x\n")], "m9, no node of the document");
        refused(
            &[says(Some("m1"), "a\n"), says(Some("m1"), "b\n")],
            "as the piece at 0 does",
        );
        refused(
            &[says(Some("m1"), "a\n"), says(Some("d"), "b\n")],
            "the piece at 1 names the document",
        );
        refused(
            &[says(Some("d"), "a\n"), says(Some("d"), "b\n")],
            "the piece at 1 names the document",
        );
        refused(
            &[Section::fold_open("tool-group", "2 steps").then(markdown("more\n"))],
            "a fold's opening at 0 names no node",
        );
    }

    /// What the store keeps of a page spells it back byte for byte: an
    /// item drawn from its facts, a whole piece from its text.
    #[test]
    fn the_stored_pieces_spell_the_document() {
        use datalib_schema::sections::ItemForm;
        let riker = Item {
            author: Some("Riker".into()),
            labels: vec!["Bridge".into()],
            ..Item::new(ItemForm::Message, vec![Block::Plain("Engage.".into())])
        };
        let sections = vec![
            Section::item("m1", "msg".into(), riker),
            Section::item(
                "m2",
                "msg unread".into(),
                Item::new(ItemForm::Event, vec![Block::Plain("Worf joined".into())]),
            ),
            Section::says(Some("p"), markdown("A page's own words.\n")),
        ];
        assert_eq!(stored_here("doc", &sections)[0].text, "Engage.");
        let nodes = kept(&sections);
        assert_eq!(crate::layout::joined(&nodes), join(&sections));
        let uuids: Vec<Option<&str>> = nodes
            .iter()
            .map(|n| match n {
                Node::Piece { uuid, .. } => uuid.as_deref(),
                Node::Fold { .. } => panic!("{n:?}"),
            })
            .collect();
        assert_eq!(uuids, [Some("m1"), Some("m2"), Some("p")]);
    }

    #[test]
    fn joined_sections_are_the_document() {
        let sections = vec![
            Section::says(None, markdown("# Log")),
            Section::says(Some("a"), markdown("<div>a</div>\n")),
            Section::says(Some("b"), markdown("<div>b</div>\n")),
        ];
        assert_eq!(join(&sections), "# Log\n\n<div>a</div>\n\n<div>b</div>\n\n");
        assert_eq!(sections[0].uuid, None);
        assert_eq!(sections[1].uuid.as_deref(), Some("a"));
    }

    /// A piece is kept by its place among all of them: an item as its
    /// facts, any other piece as written.
    #[test]
    fn the_store_keeps_items_as_facts_and_other_pieces_whole() {
        use datalib_schema::sections::{AddressRole, Addressee, ItemForm};
        let item = Item {
            addressed: vec![Addressee {
                role: AddressRole::To,
                name: "Picard".into(),
                handle: None,
            }],
            labels: vec!["Bridge".into()],
            ..Item::new(ItemForm::Message, vec![Block::Plain("hi".into())])
        };
        let sections = vec![
            Section::item("a", "msg".into(), item.clone()),
            Section::says(Some("b"), markdown("<div>Data: yes</div>\n")),
            Section::says(None, markdown("Page 2 text\n")),
        ];
        let at = |i: usize| OrderKey::position(i).into_string();
        let whole = |i: usize, uuid: Option<&str>, text: &str| SectionRow {
            document_uuid: "doc".into(),
            order_key: at(i),
            uuid: uuid.map(String::from),
            text: text.into(),
            text_form: "markdown".into(),
            ..SectionRow::default()
        };
        let keys = order_keys("doc", &sections).unwrap();
        assert_eq!(
            stored("doc", &sections, &keys),
            vec![
                SectionRow {
                    class: Some("msg".into()),
                    ..item.row("doc", at(0), Some("a".into()))
                },
                whole(1, Some("b"), "<div>Data: yes</div>\n"),
                whole(2, None, "Page 2 text\n"),
            ]
        );
    }

    #[test]
    fn a_piece_keeps_the_key_its_renderer_named() {
        let key = |n: i64| OrderKey::default().number(n);
        let keyed = vec![
            Section::says(Some("a"), markdown("a")).at(key(10)),
            Section::says(Some("b"), markdown("b")).at(key(20)),
        ];
        assert_eq!(
            order_keys("doc", &keyed).unwrap(),
            [key(10).into_string(), key(20).into_string()]
        );
        let backwards = vec![keyed[1].clone(), keyed[0].clone()];
        assert!(order_keys("doc", &backwards).is_err());
        let some = vec![keyed[0].clone(), Section::says(Some("c"), markdown("c"))];
        assert!(order_keys("doc", &some).is_err());
    }

    #[test]
    fn attrs_shape() {
        assert_eq!(
            section_attrs("abc-123"),
            r#"id="m-abc-123" data-section-uuid="abc-123""#
        );
    }

    #[test]
    fn box_open_shape() {
        assert_eq!(
            box_open("abc", &msg_class(Provider::Slack, &["unread"])),
            r#"<div id="m-abc" data-section-uuid="abc" class="msg msg--slack unread">"#
        );
    }

    /// A box is kept as what is inside it, and drawn around it only when
    /// the document is read.
    #[test]
    fn a_box_is_kept_as_what_is_inside_it() {
        let inside = "## Riker\n\n<div>Engage.</div>\n\n";
        let s = Section::in_box("m1", msg_class(Provider::Slack, &[]), markdown(inside));
        assert_eq!(s.md(), inside);
        assert_eq!(stored_here("doc", std::slice::from_ref(&s))[0].text, inside);
        assert_eq!(
            join(&[s]),
            "<div id=\"m-m1\" data-section-uuid=\"m1\" class=\"msg msg--slack\">\n\n\
             ## Riker\n\n<div>Engage.</div>\n\n</div>\n\n"
        );
    }

    /// The store keeps a box's class with its section, and gives it back.
    #[test]
    fn the_store_keeps_the_box() {
        use datalib_schema::sections::ItemForm;
        let sections = vec![
            Section::says(None, markdown("# Title\n")),
            Section::item(
                "a",
                "msg".into(),
                Item::new(ItemForm::Message, vec![Block::Plain("hi".into())]),
            ),
            Section::in_box("b", "msg".into(), markdown("yes\n")),
        ];
        let rows = stored_here("doc", &sections);
        assert_eq!(
            rows.iter().map(|r| r.class.as_deref()).collect::<Vec<_>>(),
            [None, Some("msg"), Some("msg")]
        );
        let nodes = kept(&sections);
        assert_eq!(
            nodes
                .iter()
                .map(|n| match n {
                    Node::Piece { class, .. } => class.as_deref(),
                    Node::Fold { .. } => panic!("{n:?}"),
                })
                .collect::<Vec<_>>(),
            [None, Some("msg"), Some("msg")]
        );
        assert_eq!(crate::layout::joined(&nodes), join(&sections));
    }

    /// A fold is kept as its marks, not as text: what search reads of it
    /// is its summary, from the fold, and what follows it.
    #[test]
    fn a_fold_is_kept_as_its_marks() {
        let sections = vec![
            Section::fold_open("comment-thread", "💬 2 comments")
                .then(markdown("> Captain&#39;s log\n\n")),
            Section::in_box("a", "msg".into(), markdown("Noted.\n")),
            Section::fold_close(),
        ];
        let rows = stored_here("doc", &sections);
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["> Captain&#39;s log\n\n", "Noted.\n", ""]);
        assert_eq!(folds_here("doc", &sections).len(), 2);
    }

    /// A page of `sections` as its reader lays it out from what the store
    /// keeps.
    fn kept(sections: &[Section]) -> Vec<Node> {
        crate::layout::lay_out("doc", None, sections).unwrap()
    }
}
