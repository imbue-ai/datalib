//! A document laid out as it is read. The render store keeps what each
//! piece says, and of a chat the facts its layout reads of each message
//! (`sections.aside`, `branch`, `unread`, `author_named`) and the heading
//! drawn over it (`node_renders.heading`). What is drawn between a chat's
//! messages is worked out here each time it is read: its heading, a fold
//! around each run of tool steps and around each version of the
//! conversation the account left, and a message drawn under its author's
//! header before it. So a new message changes no other message's piece. A
//! page's folds are kept as marks on its pieces (`folds`). Either way the
//! reader is handed a tree ([`Node`]): nothing reads a box or a fold back
//! out of drawn text.

use std::collections::HashMap;

use anyhow::Context as _;
use datalib_schema::folds::FoldRow;
use datalib_schema::sections::{ItemForm, SectionRow};

use crate::item::{Item, RowFacts};
use crate::section::{draw_box, draw_fold_open, ChatFacts, Fold, Section, FOLD_CLOSE};
use crate::title::Title;

/// The longest gap after a message at which its author's next one is
/// still drawn under its header.
pub const RUN_GAP_MS: i64 = 5 * 60 * 1000;

/// The `<h1>` drawn over a chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub text: String,
    pub document_uuid: String,
    /// The chat's own page at its source, the heading's `↗`.
    pub source_url: Option<String>,
}

impl Heading {
    /// The heading, and under it a line saying so when the chat has no
    /// messages.
    fn draw(&self, empty: bool) -> String {
        let mut md = Title {
            text: &self.text,
            suffix: None,
            document_uuid: Some(&self.document_uuid),
            source_url: self.source_url.as_deref(),
        }
        .render();
        if empty {
            md.push_str("_(no messages)_\n");
        }
        md
    }
}

/// What the layout reads of one stored piece.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub order_key: String,
    pub chat: ChatFacts,
    /// The fold a page drew into it, where it opens or closes one.
    pub fold: Option<Fold>,
}

impl Placed {
    /// The piece `row` keeps, with the fold `folds` marks on it.
    pub fn of(row: &SectionRow, folds: &HashMap<String, Fold>) -> Self {
        Self {
            order_key: row.order_key.clone(),
            chat: chat_facts(row),
            fold: folds.get(&row.order_key).cloned(),
        }
    }
}

/// What `row` keeps for a chat's layout. A version list this build cannot
/// read is no version: the message is drawn on the one shown.
pub fn chat_facts(row: &SectionRow) -> ChatFacts {
    ChatFacts {
        aside: row.aside,
        branch: row
            .branch
            .as_deref()
            .and_then(|b| serde_json::from_str(b).ok())
            .unwrap_or_default(),
        unread: row.unread,
        author_named: row.author_named,
    }
}

/// The folds `folds` marks, by the key of the piece each marks.
pub fn folds_at(folds: &[FoldRow]) -> HashMap<String, Fold> {
    folds
        .iter()
        .map(|f| {
            let fold = match &f.class {
                Some(class) => Fold::Open {
                    class: class.clone(),
                    summary: f.summary.clone().unwrap_or_default(),
                },
                None => Fold::Close,
            };
            (f.order_key.clone(), fold)
        })
        .collect()
}

/// A document's body as its reader is sent it: each piece as what it
/// says, with the class of the box it is drawn in, and each fold as a
/// node around the pieces it holds. Drawn ([`Node::draw`]), the nodes are
/// the document's markdown.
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
        /// The class of its box, where it is in one.
        #[serde(skip_serializing_if = "Option::is_none")]
        class: Option<String>,
        md: String,
    },
}

impl Node {
    /// The node as markdown, each box and fold drawn.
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

/// `nodes` drawn, end to end.
pub fn joined(nodes: &[Node]) -> String {
    let mut out = String::new();
    for n in nodes {
        n.draw(&mut out);
    }
    out
}

/// One thing a laid-out document holds: a stored piece, or a fold around
/// some.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Laid {
    Fold {
        class: String,
        summary: String,
        inside: Vec<Laid>,
    },
    /// The stored piece at `order_key`. `after` is the piece just before
    /// it, by whose author's header it is drawn where it continues their
    /// run.
    Piece {
        order_key: String,
        first_unread: bool,
        after: Option<String>,
    },
}

impl Laid {
    /// The key of its first piece.
    fn first(&self) -> Option<&str> {
        match self {
            Laid::Piece { order_key, .. } => Some(order_key),
            Laid::Fold { inside, .. } => inside.iter().find_map(Laid::first),
        }
    }

    /// The key of its last piece.
    fn last(&self) -> Option<&str> {
        match self {
            Laid::Piece { order_key, .. } => Some(order_key),
            Laid::Fold { inside, .. } => inside.iter().rev().find_map(Laid::last),
        }
    }

    /// Each key it reads to be drawn: its pieces, and the pieces they are
    /// drawn after.
    fn reads<'a>(&'a self, out: &mut Vec<&'a str>) {
        match self {
            Laid::Piece {
                order_key, after, ..
            } => out.extend(std::iter::once(order_key.as_str()).chain(after.as_deref())),
            Laid::Fold { inside, .. } => inside.iter().for_each(|l| l.reads(out)),
        }
    }
}

/// Where a page of a document starts. A cursor is a piece's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// The first page.
    Start,
    /// The page around the node holding the piece at this key.
    Around(String),
    /// The page from this cursor on.
    After(String),
    /// The page that ends just before this cursor.
    Before(String),
}

/// A document laid out: whether a chat's heading is drawn over it, and its
/// top-level nodes, each a piece alone or a fold with everything inside
/// it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outline {
    chat: bool,
    nodes: Vec<Laid>,
}

/// A run of a document's top-level nodes, and the cursors either side of
/// it: the key of the first piece of the run (`before`), and of the node
/// after it (`after`). `None` where the run reaches that end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<'a> {
    /// Whether the chat's heading is drawn over it: the page starts the
    /// chat.
    pub heading: bool,
    pub nodes: &'a [Laid],
    pub before: Option<String>,
    pub after: Option<String>,
}

impl Page<'_> {
    /// The keys of the pieces it draws, and of the pieces before them they
    /// are drawn after: what to read to draw it, as the first and last.
    /// `None` for none.
    pub fn reads(&self) -> Option<(&str, &str)> {
        let mut keys = Vec::new();
        self.nodes.iter().for_each(|n| n.reads(&mut keys));
        Some((*keys.iter().min()?, *keys.iter().max()?))
    }
}

impl Outline {
    /// The outline of a document whose stored pieces are `pieces`, in
    /// order: a chat's, laid out, when it has a heading; a page's as kept.
    pub fn new(chat: bool, pieces: &[Placed]) -> Self {
        let nodes = if chat {
            chat_nodes(pieces)
        } else {
            page_nodes(pieces)
        };
        Self { chat, nodes }
    }

    pub fn nodes(&self) -> &[Laid] {
        &self.nodes
    }

    /// The whole document as one page.
    pub fn whole(&self) -> Page<'_> {
        Page {
            heading: self.chat,
            nodes: &self.nodes,
            before: None,
            after: None,
        }
    }

    /// At most `limit` top-level nodes where `ask` says, so a page never
    /// ends inside a fold. `None` when `ask` names none: a cursor past
    /// either end. A chat with no messages is its heading alone.
    pub fn page(&self, ask: &Ask, limit: usize) -> Option<Page<'_>> {
        let nodes = &self.nodes;
        let n = nodes.len();
        let limit = limit.max(1);
        let (lo, hi) = match ask {
            Ask::Start if n == 0 => return Some(self.whole()),
            Ask::Start => (0, limit.min(n) - 1),
            Ask::Around(key) => {
                let key = key.as_str();
                let at = nodes.iter().position(|l| {
                    l.first().is_some_and(|f| f <= key) && l.last().is_some_and(|l| key <= l)
                })?;
                let lo = at.saturating_sub(limit / 2);
                let hi = (lo + limit - 1).min(n - 1);
                (hi.saturating_sub(limit - 1).min(lo), hi)
            }
            Ask::After(cursor) => {
                let lo = nodes
                    .iter()
                    .position(|l| l.first().is_some_and(|f| f >= cursor.as_str()))?;
                (lo, (lo + limit - 1).min(n - 1))
            }
            Ask::Before(cursor) => {
                let hi = nodes
                    .iter()
                    .rposition(|l| l.last().is_some_and(|l| l < cursor.as_str()))?;
                (hi.saturating_sub(limit - 1), hi)
            }
        };
        Some(Page {
            heading: self.chat && lo == 0,
            nodes: &nodes[lo..=hi],
            before: if lo > 0 {
                nodes[lo].first().map(str::to_string)
            } else {
                None
            },
            after: nodes.get(hi + 1).and_then(Laid::first).map(str::to_string),
        })
    }
}

/// A fold being filled while its nodes are laid out.
struct Opened<'a> {
    /// The version of the conversation it holds, for a chat's.
    branch: &'a str,
    class: String,
    summary: String,
    inside: Vec<Laid>,
}

/// `node` into the fold open innermost, or at the top.
fn place(open: &mut [Opened<'_>], top: &mut Vec<Laid>, node: Laid) {
    match open.last_mut() {
        Some(o) => o.inside.push(node),
        None => top.push(node),
    }
}

/// Closes the fold open innermost.
fn close(open: &mut Vec<Opened<'_>>, top: &mut Vec<Laid>) {
    if let Some(o) = open.pop() {
        let fold = Laid::Fold {
            class: o.class,
            summary: o.summary,
            inside: o.inside,
        };
        place(open, top, fold);
    }
}

/// A page's nodes, each fold around the pieces its marks open and close
/// it on, both inside it. A close with nothing open closes nothing, and a
/// fold left open runs to the end.
fn page_nodes(pieces: &[Placed]) -> Vec<Laid> {
    let mut top = Vec::new();
    let mut open: Vec<Opened> = Vec::new();
    for p in pieces {
        let piece = Laid::Piece {
            order_key: p.order_key.clone(),
            first_unread: false,
            after: None,
        };
        match &p.fold {
            Some(Fold::Open { class, summary }) => open.push(Opened {
                branch: "",
                class: class.clone(),
                summary: summary.clone(),
                inside: vec![piece],
            }),
            Some(Fold::Close) if !open.is_empty() => {
                place(&mut open, &mut top, piece);
                close(&mut open, &mut top);
            }
            _ => place(&mut open, &mut top, piece),
        }
    }
    while !open.is_empty() {
        close(&mut open, &mut top);
    }
    top
}

/// A chat's nodes: each message, a run of tool steps and each run on a
/// version the account left folded.
fn chat_nodes(pieces: &[Placed]) -> Vec<Laid> {
    let first_unread = pieces.iter().position(|p| p.chat.unread);
    let piece = |p: &Placed, i: usize, after: Option<String>| Laid::Piece {
        order_key: p.order_key.clone(),
        first_unread: first_unread == Some(i),
        after,
    };
    let mut top = Vec::new();
    let mut open: Vec<Opened> = Vec::new();
    // The piece drawn just before, where nothing came between them.
    let mut before: Option<String> = None;
    let mut i = 0;
    while i < pieces.len() {
        let p = &pieces[i];
        let branch = &p.chat.branch;
        let shared = open
            .iter()
            .zip(branch)
            .take_while(|(o, b)| o.branch == b.as_str())
            .count();
        if open.len() != shared || open.len() < branch.len() {
            before = None;
        }
        while open.len() > shared {
            close(&mut open, &mut top);
        }
        while open.len() < branch.len() {
            let depth = open.len();
            let inside = pieces[i..]
                .iter()
                .take_while(|q| q.chat.branch.get(..=depth) == branch.get(..=depth))
                .count();
            open.push(Opened {
                branch: &branch[depth],
                class: "branch".into(),
                summary: format!("✎ Another version · {inside} message{}", plural(inside)),
                inside: Vec::new(),
            });
        }
        let run_end = pieces[i..]
            .iter()
            .position(|q| !q.chat.aside || q.chat.branch != *branch)
            .map_or(pieces.len(), |n| i + n);
        if run_end > i {
            let n = run_end - i;
            let fold = Laid::Fold {
                class: "tool-group".into(),
                summary: format!("🛠 {n} tool step{}", plural(n)),
                inside: (i..run_end).map(|j| piece(&pieces[j], j, None)).collect(),
            };
            place(&mut open, &mut top, fold);
            before = None;
            i = run_end;
        } else {
            let after = before.take().filter(|_| first_unread != Some(i));
            place(&mut open, &mut top, piece(p, i, after));
            before = Some(p.order_key.clone());
            i += 1;
        }
    }
    while !open.is_empty() {
        close(&mut open, &mut top);
    }
    top
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// `sections`, as a renderer handed them, laid out as the store's reader
/// lays them out: what the store gives back of them.
pub fn lay_out(
    document_uuid: &str,
    heading: Option<&Heading>,
    sections: &[Section],
) -> anyhow::Result<Vec<Node>> {
    let keys = crate::section::order_keys(document_uuid, sections)?;
    let kept = crate::section::stored(document_uuid, sections, &keys);
    let folds = folds_at(&crate::section::folds(document_uuid, sections, &keys));
    let pieces: Vec<Placed> = kept.iter().map(|row| Placed::of(row, &folds)).collect();
    let outline = Outline::new(heading.is_some(), &pieces);
    let rows = crate::section::rows_of(sections);
    let kept = kept
        .into_iter()
        .map(|row| (row.order_key.clone(), row))
        .collect();
    draw(&outline.whole(), heading, &kept, &rows)
}

/// `page` drawn from the pieces in `sections`, by key, and the nodes
/// they read in `rows` (each item's own and its reactions'); a chat's
/// heading as `heading` says. A piece that says nothing and is no item's
/// (the mark a page's fold closes on) is left out. Fails on a piece kept
/// in a form this build cannot read.
pub fn draw(
    page: &Page,
    heading: Option<&Heading>,
    sections: &HashMap<String, SectionRow>,
    rows: &HashMap<String, RowFacts>,
) -> anyhow::Result<Vec<Node>> {
    let heading = heading.filter(|_| page.heading).map(|h| Node::Piece {
        uuid: None,
        class: None,
        md: h.draw(page.nodes.is_empty()),
    });
    let drawn = page
        .nodes
        .iter()
        .filter_map(|l| draw_laid(l, sections, rows).transpose());
    heading.into_iter().map(Ok).chain(drawn).collect()
}

fn draw_laid(
    laid: &Laid,
    sections: &HashMap<String, SectionRow>,
    rows: &HashMap<String, RowFacts>,
) -> anyhow::Result<Option<Node>> {
    match laid {
        Laid::Fold {
            class,
            summary,
            inside,
        } => Ok(Some(Node::Fold {
            fold: class.clone(),
            summary: summary.clone(),
            pieces: inside
                .iter()
                .filter_map(|l| draw_laid(l, sections, rows).transpose())
                .collect::<anyhow::Result<_>>()?,
        })),
        Laid::Piece {
            order_key,
            first_unread,
            after,
        } => {
            let Some(row) = sections.get(order_key) else {
                return Ok(None);
            };
            if row.uuid.is_none() && row.form.is_none() && row.text.is_empty() {
                return Ok(None);
            }
            let before = after.as_ref().and_then(|a| sections.get(a));
            draw_piece(row, before, *first_unread, rows).map(Some)
        }
    }
}

/// A piece as kept, drawn: an item from its facts, anything else as its
/// text, in the box its class names.
fn draw_piece(
    row: &SectionRow,
    before: Option<&SectionRow>,
    first_unread: bool,
    rows: &HashMap<String, RowFacts>,
) -> anyhow::Result<Node> {
    let Some(item) = Item::of_row(row, rows) else {
        if let Some(form) = &row.form {
            tracing::warn!(%form, order_key = row.order_key, "an item in a form this build does not know; drawn as its body");
        }
        let says = crate::blocks::read(&row.text_form, &row.text)
            .with_context(|| format!("piece {} of a document", row.order_key))?;
        return Ok(Node::Piece {
            uuid: row.uuid.clone(),
            class: row.class.clone(),
            md: crate::blocks::draw(&says),
        });
    };
    let continues = before.is_some_and(|b| continues_run(b, row, rows));
    Ok(Node::Piece {
        uuid: row.uuid.clone(),
        class: row
            .class
            .as_deref()
            .map(|c| class_drawn(c, continues, first_unread)),
        md: item.draw(continues),
    })
}

/// An item's box class with what its place in the chat adds: `msg--cont`
/// after `msg--chat` where it continues a run, `first-unread` last on the
/// first message the account has not read.
fn class_drawn(class: &str, continues: bool, first_unread: bool) -> String {
    let mut parts: Vec<&str> = class.split(' ').collect();
    if continues {
        let at = parts
            .iter()
            .position(|c| *c == "msg--chat")
            .map_or(parts.len(), |i| i + 1);
        parts.insert(at, "msg--cont");
    }
    if first_unread {
        parts.push("first-unread");
    }
    parts.join(" ")
}

/// Whether `item`, drawn straight after `before`, goes under its header:
/// two chat messages by the same person, the second within
/// [`RUN_GAP_MS`]. With no handle, the same name says so only where it is
/// a name: two stand-ins ("Unknown", one of several deleted accounts) may
/// be two people.
fn continues_run(before: &SectionRow, item: &SectionRow, rows: &HashMap<String, RowFacts>) -> bool {
    let chat = |r: &SectionRow| r.form.as_deref() == Some(ItemForm::Chat.as_str());
    let facts = |r: &SectionRow| r.uuid.as_ref().and_then(|u| rows.get(u));
    let (Some(a), Some(b)) = (facts(before), facts(item)) else {
        return false;
    };
    let same_author = match (&a.author_handle, &b.author_handle) {
        (Some(x), Some(y)) => x == y,
        (None, None) => {
            before.author_named && item.author_named && b.author.is_some() && a.author == b.author
        }
        _ => false,
    };
    let ms = |f: &RowFacts| {
        f.created_at
            .as_deref()
            .and_then(datalib_time::record_stamp_ms)
    };
    let soon = match (ms(a), ms(b)) {
        (Some(x), Some(y)) => (0..=RUN_GAP_MS).contains(&(y - x)),
        _ => false,
    };
    chat(before) && chat(item) && same_author && soon
}

#[cfg(test)]
mod tests;
