//! Shared "section anchor" helpers for provider renderers, and the
//! [`Section`] a renderer hands over so a document can be read section by
//! section without parsing its markdown.

use datalib_schema::folds::FoldRow;
use datalib_schema::providers::Provider;
use datalib_schema::sections::SectionRow;

use std::collections::HashMap;

use crate::item::{Item, RowFacts};

/// One section of a rendered document, in document order. `uuid` is the
/// section's `data-section-uuid` — a message, a contact — so a row of the
/// grid names the section it came from; `None` for a section that belongs
/// to no row: a page's text between its items. A chat hands over only its
/// messages: what is drawn between them is its reader's
/// ([`crate::layout`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub uuid: Option<String>,
    pub md: String,
    /// What the render store keeps of it (`sections`).
    pub kept: Kept,
    /// The class of the box `md` is drawn in ([`Section::boxed`]); `None`
    /// for a section in no box.
    pub class: Option<String>,
    /// The fold it opens or closes ([`Section::fold_open`]); `None` for a
    /// section that does neither.
    pub fold: Option<Fold>,
    /// What a chat's reader lays it out by, where it is a chat's message.
    pub chat: ChatFacts,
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

/// A `<details>` a renderer opens around a run of sections, or closes.
/// Every fold is drawn one way ([`draw_fold_open`], [`FOLD_CLOSE`]), so
/// what reads it back knows it from its class and summary alone and the
/// viewer can draw it around the pieces it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fold {
    /// Opens a fold drawn with `class` and `summary`, HTML the renderer
    /// escaped.
    Open { class: String, summary: String },
    /// Closes the fold it is in.
    Close,
}

/// What of a section the render store keeps in `sections`, for whatever
/// draws it again: the viewer, an export, the search index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    /// The piece whole, as drawn, marked framed: from a renderer that has
    /// not handed its items over as facts, or a piece of no item's that
    /// still says something (a PDF's text).
    Whole,
    /// An item, as the facts its piece is drawn from.
    Item(Box<Item>),
}

impl Section {
    pub fn keyed(uuid: &str, md: String) -> Self {
        Self {
            uuid: Some(uuid.to_string()),
            md,
            kept: Kept::Whole,
            class: None,
            fold: None,
            chat: ChatFacts::default(),
        }
    }

    /// An item's section drawn in its box: the `<div>` naming the item,
    /// with `class`, around `inside`. Every box is drawn this one way, so
    /// what reads it back knows the box from the uuid and the class alone
    /// ([`inside_box`]) and the viewer can draw the box itself.
    pub fn boxed(uuid: &str, class: String, inside: &str) -> Self {
        Self {
            md: draw_box(uuid, &class, inside),
            class: Some(class),
            ..Self::keyed(uuid, String::new())
        }
    }

    /// An item in its box, drawn from its facts as whatever reads it back
    /// draws it ([`Item::draw`]), and kept as those facts.
    pub fn item(uuid: &str, class: String, item: Item) -> Self {
        Self {
            kept: Kept::Item(Box::new(item.clone())),
            ..Self::boxed(uuid, class, &item.draw())
        }
    }

    pub fn unkeyed(md: String) -> Self {
        Self {
            uuid: None,
            md,
            kept: Kept::Whole,
            class: None,
            fold: None,
            chat: ChatFacts::default(),
        }
    }

    /// Opens a fold around the sections after it, up to the
    /// [`Section::fold_close`] that ends it: a `<details>` of `class`, its
    /// `<summary>` saying `summary`, HTML the caller escaped. Kept as text
    /// search reads, as a page's comment thread says what it is about.
    pub fn fold_open(class: &str, summary: &str) -> Self {
        Self {
            fold: Some(Fold::Open {
                class: class.to_string(),
                summary: summary.to_string(),
            }),
            ..Self::unkeyed(draw_fold_open(class, summary))
        }
    }

    /// Closes the fold it is in.
    pub fn fold_close() -> Self {
        Self {
            fold: Some(Fold::Close),
            ..Self::unkeyed(FOLD_CLOSE.to_string())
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

    /// `more` drawn after the section, in the same piece.
    pub fn then(mut self, more: &str) -> Self {
        self.md.push_str(more);
        self
    }
}

/// The rows the render store keeps of a document's sections, each at its
/// place among all of them.
pub fn stored(document_uuid: &str, sections: &[Section]) -> Vec<SectionRow> {
    sections
        .iter()
        .enumerate()
        .map(|(seq, s)| {
            let row = match &s.kept {
                Kept::Whole => SectionRow {
                    document_uuid: document_uuid.to_string(),
                    seq: seq as i64,
                    uuid: s.uuid.clone(),
                    text: s.md.clone(),
                    framed: true,
                    ..SectionRow::default()
                },
                Kept::Item(item) => item.row(document_uuid, seq as i64, s.uuid.clone()),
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

/// The folds the store keeps of a document's sections, each at its place
/// among all of them.
pub fn folds(document_uuid: &str, sections: &[Section]) -> Vec<FoldRow> {
    sections
        .iter()
        .enumerate()
        .filter_map(|(seq, s)| {
            let (class, summary) = match s.fold.as_ref()? {
                Fold::Open { class, summary } => (Some(class.clone()), Some(summary.clone())),
                Fold::Close => (None, None),
            };
            Some(FoldRow {
                document_uuid: document_uuid.to_string(),
                seq: seq as i64,
                class,
                summary,
            })
        })
        .collect()
}

/// One section of a document as the store spells it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpelledSection {
    /// The item it is; `None` for a section that is no item's.
    pub uuid: Option<String>,
    pub md: String,
    /// The class of the box `md` is drawn in, where it is in one.
    pub class: Option<String>,
    /// The fold it opens or closes, where it does.
    pub fold: Option<Fold>,
}

impl SpelledSection {
    /// A section as the store would spell it back, for what has the
    /// section in hand.
    pub fn of(s: &Section) -> Self {
        Self {
            uuid: s.uuid.clone(),
            md: s.md.clone(),
            class: s.class.clone(),
            fold: s.fold.clone(),
        }
    }
}

/// A document's body as the viewer is sent it: each message in its box as
/// what is inside the box, each other piece as written, and each fold as a
/// node around the pieces it holds. Drawn back ([`Node::draw`]), the
/// nodes are the sections they came from, joined.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(untagged)]
pub enum Node {
    Fold {
        /// Its class.
        fold: String,
        summary: String,
        pieces: Vec<Node>,
    },
    Piece {
        uuid: Option<String>,
        /// The class of its box, where it is in one; `md` is then what is
        /// inside the box.
        #[serde(skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        md: String,
    },
}

impl Node {
    /// The node as markdown, each box and fold drawn as render draws it.
    pub fn draw(&self, out: &mut String) {
        match self {
            Node::Fold {
                fold,
                summary,
                pieces,
            } => {
                out.push_str(&draw_fold_open(fold, summary));
                for p in pieces {
                    p.draw(out);
                }
                out.push_str(FOLD_CLOSE);
            }
            Node::Piece {
                uuid: Some(uuid),
                class: Some(class),
                md,
            } => out.push_str(&draw_box(uuid, class, md)),
            Node::Piece { md, .. } => out.push_str(md),
        }
    }
}

/// The nodes `spelled` makes ([`Node`]). A fold whose drawing is not the
/// one its class and summary make, or a close with no fold open, is kept
/// as the piece it is, and a box likewise; neither happens to a document
/// this build rendered.
pub fn nodes(spelled: Vec<SpelledSection>) -> Vec<Node> {
    let mut top: Vec<Node> = Vec::new();
    let mut open: Vec<(String, String, Vec<Node>)> = Vec::new();
    let place =
        |open: &mut Vec<(String, String, Vec<Node>)>, top: &mut Vec<Node>, n: Node| match open
            .last_mut()
        {
            Some((_, _, pieces)) => pieces.push(n),
            None => top.push(n),
        };
    for s in spelled {
        match &s.fold {
            Some(Fold::Open { class, summary }) => {
                if let Some(tail) = s.md.strip_prefix(&draw_fold_open(class, summary)) {
                    let mut pieces = Vec::new();
                    if !tail.is_empty() {
                        pieces.push(Node::Piece {
                            uuid: None,
                            class: None,
                            md: tail.to_string(),
                        });
                    }
                    open.push((class.clone(), summary.clone(), pieces));
                    continue;
                }
                tracing::warn!(%class, "a fold is not drawn the way its class and summary say; sent as a piece");
            }
            Some(Fold::Close) if s.md == FOLD_CLOSE => {
                if let Some((fold, summary, pieces)) = open.pop() {
                    let n = Node::Fold {
                        fold,
                        summary,
                        pieces,
                    };
                    place(&mut open, &mut top, n);
                    continue;
                }
            }
            _ => {}
        }
        let n = piece(s);
        place(&mut open, &mut top, n);
    }
    while let Some((fold, summary, pieces)) = open.pop() {
        let n = Node::Fold {
            fold,
            summary,
            pieces,
        };
        place(&mut open, &mut top, n);
    }
    top
}

/// A section as a piece: a message in its box as what is inside it.
fn piece(s: SpelledSection) -> Node {
    if let (Some(uuid), Some(class)) = (&s.uuid, &s.class) {
        if let Some(inside) = inside_box(uuid, class, &s.md) {
            return Node::Piece {
                md: inside.to_string(),
                uuid: s.uuid,
                class: s.class,
            };
        }
        tracing::warn!(%uuid, %class, "a piece is not in the box it names; sent whole");
    }
    Node::Piece {
        uuid: s.uuid,
        class: None,
        md: s.md,
    }
}

/// The `.md` a list of sections spells.
pub fn join(sections: &[Section]) -> String {
    let mut out = String::with_capacity(sections.iter().map(|s| s.md.len()).sum());
    for s in sections {
        out.push_str(&s.md);
    }
    out
}

/// blake3 of what a renderer handed of a document, as hex:
/// `node_renders.text_hash_blake3`. The heading its reader draws, where it
/// has one, then each section's markdown.
pub fn text_hash_blake3(heading: Option<&str>, sections: &[Section]) -> String {
    let mut hasher = blake3::Hasher::new();
    if let Some(heading) = heading {
        hasher.update(heading.as_bytes());
        hasher.update(b"\0");
    }
    for s in sections {
        hasher.update(s.md.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// A document written top to bottom as text, with the pieces that wrap a
/// row's `data-section-uuid` handed over keyed and the text between them
/// unkeyed: the [`Section`]s a page made this way is.
#[derive(Debug, Default)]
pub struct Pieces {
    done: Vec<Section>,
    open: String,
}

impl Pieces {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push_str(&mut self, s: &str) {
        self.open.push_str(s);
    }

    pub fn push(&mut self, c: char) {
        self.open.push(c);
    }

    pub fn keyed(&mut self, uuid: &str, md: String) {
        self.flush();
        self.done.push(Section::keyed(uuid, md));
    }

    /// A keyed piece in its box ([`Section::boxed`]).
    pub fn boxed(&mut self, uuid: &str, class: String, inside: &str) {
        self.flush();
        self.done.push(Section::boxed(uuid, class, inside));
    }

    pub fn into_sections(mut self) -> Vec<Section> {
        self.flush();
        self.done
    }

    fn flush(&mut self) {
        if !self.open.is_empty() {
            self.done
                .push(Section::unkeyed(std::mem::take(&mut self.open)));
        }
    }
}

impl std::fmt::Write for Pieces {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.open.push_str(s);
        Ok(())
    }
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

/// The opening tag of an item's box ([`Section::boxed`]).
pub fn box_open(uuid: &str, class: &str) -> String {
    format!(
        r#"<div {attrs} class="{class}">"#,
        attrs = section_attrs(uuid)
    )
}

/// What ends an item's box, the blank line after it included.
const BOX_CLOSE: &str = "</div>\n\n";

/// What `md`, a section of `uuid` drawn in a box of `class` by
/// [`Section::boxed`], holds inside its box. `None` when `md` is not that
/// box: the drawing came from somewhere else.
pub fn inside_box<'a>(uuid: &str, class: &str, md: &'a str) -> Option<&'a str> {
    md.strip_prefix(box_open(uuid, class).as_str())?
        .strip_prefix("\n\n")?
        .strip_suffix(BOX_CLOSE)
}

/// `inside` drawn in the box of `uuid` and `class`: [`Section::boxed`]'s
/// markdown, for what has only the box's facts and what is inside it.
pub fn draw_box(uuid: &str, class: &str, inside: &str) -> String {
    format!("{}\n\n{inside}{BOX_CLOSE}", box_open(uuid, class))
}

/// How a fold opens ([`Section::fold_open`]).
pub fn draw_fold_open(class: &str, summary: &str) -> String {
    format!("<details class=\"{class}\">\n<summary>{summary}</summary>\n\n")
}

/// How a fold closes, the blank line after it included.
pub const FOLD_CLOSE: &str = "</details>\n\n";

/// The grid rows an item in `sections` reads, by uuid: its own and its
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

    /// What the store keeps of a page spells it back byte for byte: an
    /// item drawn from its facts, a whole piece from its text.
    #[test]
    fn the_stored_pieces_spell_the_document() {
        use datalib_schema::sections::ItemForm;
        let riker = Item {
            author: Some("Riker".into()),
            labels: vec!["Bridge".into()],
            ..Item::new(ItemForm::Message, "Engage.".into())
        };
        let sections = vec![
            Section::item("m1", "msg".into(), riker),
            Section::item(
                "m2",
                "msg unread".into(),
                Item::new(ItemForm::Event, "Worf joined".into()),
            ),
            Section::keyed("p", "A page's own words.\n".into()),
        ];
        assert_eq!(stored("doc", &sections)[0].text, "Engage.");
        let spelled = kept(&sections);
        let joined: String = spelled.iter().map(|p| p.md.as_str()).collect();
        assert_eq!(joined, join(&sections));
        let uuids: Vec<Option<&str>> = spelled.iter().map(|p| p.uuid.as_deref()).collect();
        assert_eq!(uuids, [Some("m1"), Some("m2"), Some("p")]);
    }

    #[test]
    fn joined_sections_are_the_document() {
        let sections = vec![
            Section::unkeyed("---\n---\n\n".into()),
            Section::keyed("a", "<div>a</div>\n".into()),
            Section::keyed("b", "<div>b</div>\n".into()),
        ];
        assert_eq!(join(&sections), "---\n---\n\n<div>a</div>\n<div>b</div>\n");
        assert_eq!(sections[0].uuid, None);
        assert_eq!(sections[1].uuid.as_deref(), Some("a"));
    }

    /// A piece is kept by its place among all of them: an item as its
    /// facts, any other piece whole and framed.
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
            ..Item::new(ItemForm::Message, "hi".into())
        };
        let sections = vec![
            Section::item("a", "msg".into(), item.clone()),
            Section::keyed("b", "<div>Data: yes</div>\n".into()),
            Section::unkeyed("Page 2 text\n".into()),
        ];
        let whole = |seq: i64, uuid: Option<&str>, text: &str| SectionRow {
            document_uuid: "doc".into(),
            seq,
            uuid: uuid.map(String::from),
            text: text.into(),
            framed: true,
            ..SectionRow::default()
        };
        assert_eq!(
            stored("doc", &sections),
            vec![
                SectionRow {
                    class: Some("msg".into()),
                    ..item.row("doc", 0, Some("a".into()))
                },
                whole(1, Some("b"), "<div>Data: yes</div>\n"),
                whole(2, None, "Page 2 text\n"),
            ]
        );
    }

    #[test]
    fn keyed_pieces_split_the_text_around_them() {
        use std::fmt::Write as _;
        let mut p = Pieces::new();
        p.push_str("head\n");
        p.keyed("a", "<div>a</div>\n".into());
        p.keyed("b", "<div>b</div>\n".into());
        let _ = writeln!(p, "tail");
        let sections = p.into_sections();
        let uuids: Vec<_> = sections.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(uuids, [None, Some("a"), Some("b"), None]);
        assert_eq!(join(&sections), "head\n<div>a</div>\n<div>b</div>\ntail\n");
        assert!(Pieces::new().into_sections().is_empty());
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

    /// A box is drawn one way, so its inside comes back out of the drawing
    /// from the uuid and class alone, and only from that box.
    #[test]
    fn a_box_gives_back_what_is_inside_it() {
        let inside = "## Riker\n\n<div>Engage.</div>\n";
        let s = Section::boxed("m1", msg_class(Provider::Slack, &[]), inside);
        assert_eq!(
            s.md,
            "<div id=\"m-m1\" data-section-uuid=\"m1\" class=\"msg msg--slack\">\n\n\
             ## Riker\n\n<div>Engage.</div>\n</div>\n\n"
        );
        let class = s.class.as_deref().unwrap();
        assert_eq!(inside_box("m1", class, &s.md), Some(inside));
        assert_eq!(draw_box("m1", class, inside), s.md);
        assert_eq!(inside_box("m2", class, &s.md), None, "another item's box");
        assert_eq!(inside_box("m1", "msg", &s.md), None, "another class");
        assert_eq!(inside_box("m1", class, "Engage.\n"), None, "no box");
    }

    /// The store keeps a box's class with its section, and spells it back.
    #[test]
    fn the_store_keeps_the_box() {
        use datalib_schema::sections::ItemForm;
        let sections = vec![
            Section::unkeyed("# Title\n".into()),
            Section::item("a", "msg".into(), Item::new(ItemForm::Message, "hi".into())),
            Section::boxed("b", "msg".into(), "yes\n"),
        ];
        let rows = stored("doc", &sections);
        assert_eq!(
            rows.iter().map(|r| r.class.as_deref()).collect::<Vec<_>>(),
            [None, Some("msg"), Some("msg")]
        );
        let spelled = kept(&sections);
        assert_eq!(
            spelled
                .iter()
                .map(|s| s.class.as_deref())
                .collect::<Vec<_>>(),
            [None, Some("msg"), Some("msg")]
        );
        assert_eq!(
            spelled.iter().map(|s| s.md.as_str()).collect::<String>(),
            join(&sections)
        );
    }

    /// A page of `sections` as the store keeps and spells it back.
    fn kept(sections: &[Section]) -> Vec<SpelledSection> {
        crate::layout::lay_out("doc", None, sections)
    }

    /// Folds come back as nodes around the pieces they hold, nested as
    /// they nest, a message as what is inside its box; drawn back, the
    /// nodes are the document as rendered, byte for byte.
    #[test]
    fn folds_are_nodes_around_their_pieces() {
        let sections = vec![
            Section::unkeyed("# Bridge\n\n".into()),
            Section::fold_open("branch", "✎ Another version · 2 messages"),
            Section::boxed("a", "msg".into(), "Engage.\n"),
            Section::fold_open("tool-group", "🛠 1 tool step"),
            Section::boxed("b", "msg".into(), "ls\n"),
            Section::fold_close(),
            Section::fold_close(),
            Section::boxed("c", "msg".into(), "Make it so.\n"),
        ];
        let nodes = nodes(kept(&sections));
        let box_of = |uuid: &str, md: &str| Node::Piece {
            uuid: Some(uuid.into()),
            class: Some("msg".into()),
            md: md.into(),
        };
        assert_eq!(
            nodes,
            vec![
                Node::Piece {
                    uuid: None,
                    class: None,
                    md: "# Bridge\n\n".into()
                },
                Node::Fold {
                    fold: "branch".into(),
                    summary: "✎ Another version · 2 messages".into(),
                    pieces: vec![
                        box_of("a", "Engage.\n"),
                        Node::Fold {
                            fold: "tool-group".into(),
                            summary: "🛠 1 tool step".into(),
                            pieces: vec![box_of("b", "ls\n")],
                        },
                    ],
                },
                box_of("c", "Make it so.\n"),
            ]
        );
        let mut drawn = String::new();
        nodes.iter().for_each(|n| n.draw(&mut drawn));
        assert_eq!(drawn, join(&sections));
    }

    /// A fold kept as text search reads, with more written after its
    /// opening inside it (Drive's quote of what a thread is on), keeps that
    /// as the fold's first piece.
    #[test]
    fn what_a_fold_opening_says_after_its_summary_is_its_first_piece() {
        let sections = vec![
            Section::fold_open("comment-thread", "💬 2 comments").then("> Captain&#39;s log\n\n"),
            Section::boxed("a", "msg".into(), "Noted.\n"),
            Section::fold_close(),
        ];
        assert_eq!(
            stored("doc", &sections).len(),
            3,
            "kept as text search reads"
        );
        let nodes = nodes(kept(&sections));
        let Node::Fold { pieces, .. } = &nodes[0] else {
            panic!("{nodes:?}")
        };
        assert_eq!(
            pieces[0],
            Node::Piece {
                uuid: None,
                class: None,
                md: "> Captain&#39;s log\n\n".into()
            }
        );
        let mut drawn = String::new();
        nodes.iter().for_each(|n| n.draw(&mut drawn));
        assert_eq!(drawn, join(&sections));
    }

    /// A close with no fold open is the piece it is, not a fold.
    #[test]
    fn a_close_with_nothing_open_is_a_piece() {
        let nodes = nodes(kept(&[
            Section::fold_close(),
            Section::boxed("a", "msg".into(), "x\n"),
        ]));
        assert!(matches!(&nodes[0], Node::Piece { md, .. } if md == FOLD_CLOSE));
    }
}
