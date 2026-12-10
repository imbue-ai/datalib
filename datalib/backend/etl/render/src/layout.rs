//! A document laid out as it is read. The render store keeps what each
//! piece says, and of a chat the facts its layout reads of each message
//! (`sections.aside`, `branch`, `unread`, `author_named`) and the heading
//! drawn over it (`node_renders.heading`). What is drawn between a chat's
//! messages is worked out here each time it is read: its heading, a fold
//! around each run of tool steps and around each version of the
//! conversation the account left, and a message drawn under its author's
//! header before it. So a new message changes no other message's piece. A
//! page draws its own layout into its pieces and is read as it was kept.

use std::collections::HashMap;

use datalib_schema::folds::FoldRow;
use datalib_schema::sections::{ItemForm, SectionRow};

use crate::document_window::Span;
use crate::item::{Item, RowFacts};
use crate::section::{
    draw_box, draw_fold_open, ChatFacts, Fold, Section, SpelledSection, FOLD_CLOSE,
};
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
    pub seq: i64,
    pub chat: ChatFacts,
    /// The fold a page drew into it, where it opens or closes one.
    pub fold: Option<Fold>,
}

impl Placed {
    /// The piece `row` keeps, with the fold `folds` marks on it.
    pub fn of(row: &SectionRow, folds: &HashMap<i64, Fold>) -> Self {
        Self {
            seq: row.seq,
            chat: chat_facts(row),
            fold: folds.get(&row.seq).cloned(),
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

/// The folds `folds` marks, by the place of the piece each marks.
pub fn folds_at(folds: &[FoldRow]) -> HashMap<i64, Fold> {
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
            (f.seq, fold)
        })
        .collect()
}

/// One thing a laid-out document draws, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A chat's heading; `empty` when the chat has no messages.
    Heading { empty: bool },
    /// A fold the layout opens.
    Open {
        class: &'static str,
        summary: String,
    },
    /// The stored piece at `seq`. `after` is the piece just before it, by
    /// whose author's header it is drawn where it continues their run.
    Piece {
        seq: i64,
        fold: Option<Fold>,
        first_unread: bool,
        after: Option<i64>,
    },
    /// Closes the fold the layout opened last.
    Close,
}

/// A document's entries, grouped into its top-level nodes: a piece alone,
/// or a fold with everything inside it. A chat's heading goes with the
/// node after it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outline {
    entries: Vec<Entry>,
    /// Each node's pieces, as the places of its first and last, and where
    /// its entries end.
    nodes: Vec<(Span, usize)>,
}

impl Outline {
    /// The outline of a document whose stored pieces are `pieces`, in
    /// order: a chat's, laid out, when it has a heading; a page's as kept.
    pub fn new(chat: bool, pieces: &[Placed]) -> Self {
        let entries = if chat {
            chat_entries(pieces)
        } else {
            pieces
                .iter()
                .map(|p| Entry::Piece {
                    seq: p.seq,
                    fold: p.fold.clone(),
                    first_unread: false,
                    after: None,
                })
                .collect()
        };
        let nodes = nodes(&entries);
        Self { entries, nodes }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Each top-level node's span.
    pub fn spans(&self) -> Vec<Span> {
        self.nodes.iter().map(|(span, _)| *span).collect()
    }

    /// The entries of the nodes from the one starting at `first` to the
    /// one ending at `last`, the heading with the first node.
    pub fn between(&self, first: i64, last: i64) -> &[Entry] {
        let start = self
            .nodes
            .iter()
            .position(|(span, _)| span.first == first)
            .map_or(self.entries.len(), |i| match i {
                0 => 0,
                i => self.nodes[i - 1].1,
            });
        let end = self
            .nodes
            .iter()
            .find(|(span, _)| span.last == last)
            .map_or(start, |(_, end)| *end);
        &self.entries[start..end.max(start)]
    }
}

/// The places of the pieces `entries` draw, and of the pieces before them
/// they are drawn after: what to read to draw them. `None` for none.
pub fn reads(entries: &[Entry]) -> Option<(i64, i64)> {
    entries
        .iter()
        .flat_map(|e| match e {
            Entry::Piece { seq, after, .. } => vec![Some(*seq), *after],
            _ => vec![],
        })
        .flatten()
        .fold(None, |span, seq| match span {
            None => Some((seq, seq)),
            Some((lo, hi)) => Some((lo.min(seq), hi.max(seq))),
        })
}

/// A chat's entries: its heading, then each message, a run of tool steps
/// and each run on a version the account left folded.
fn chat_entries(pieces: &[Placed]) -> Vec<Entry> {
    let mut out = vec![Entry::Heading {
        empty: pieces.is_empty(),
    }];
    let first_unread = pieces.iter().position(|p| p.chat.unread);
    let piece = |p: &Placed, i: usize, after: Option<i64>| Entry::Piece {
        seq: p.seq,
        fold: p.fold.clone(),
        first_unread: first_unread == Some(i),
        after,
    };
    let mut open: Vec<&str> = Vec::new();
    // The piece drawn just before, where nothing came between them.
    let mut before: Option<i64> = None;
    let mut i = 0;
    while i < pieces.len() {
        let p = &pieces[i];
        let branch = &p.chat.branch;
        let shared = open
            .iter()
            .zip(branch)
            .take_while(|(open, b)| **open == b.as_str())
            .count();
        if open.len() != shared || open.len() < branch.len() {
            before = None;
        }
        while open.len() > shared {
            open.pop();
            out.push(Entry::Close);
        }
        while open.len() < branch.len() {
            let depth = open.len();
            let inside = pieces[i..]
                .iter()
                .take_while(|q| q.chat.branch.get(..=depth) == branch.get(..=depth))
                .count();
            out.push(Entry::Open {
                class: "branch",
                summary: format!("✎ Another version · {inside} message{}", plural(inside)),
            });
            open.push(&branch[depth]);
        }
        let run_end = pieces[i..]
            .iter()
            .position(|q| !q.chat.aside || q.chat.branch != *branch)
            .map_or(pieces.len(), |n| i + n);
        if run_end > i {
            let n = run_end - i;
            out.push(Entry::Open {
                class: "tool-group",
                summary: format!("🛠 {n} tool step{}", plural(n)),
            });
            for (j, q) in pieces.iter().enumerate().take(run_end).skip(i) {
                out.push(piece(q, j, None));
            }
            out.push(Entry::Close);
            before = None;
            i = run_end;
        } else {
            let after = before.filter(|_| first_unread != Some(i));
            out.push(piece(p, i, after));
            before = Some(p.seq);
            i += 1;
        }
    }
    out.extend(open.iter().map(|_| Entry::Close));
    out
}

fn plural(n: usize) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The top-level nodes of `entries`. A close with nothing open is a piece
/// of its own, a fold left open runs to the end, and entries with no
/// piece go with the node after them.
fn nodes(entries: &[Entry]) -> Vec<(Span, usize)> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut span: Option<Span> = None;
    for (i, e) in entries.iter().enumerate() {
        let (seq, opens, closes) = match e {
            Entry::Heading { .. } => (None, false, false),
            Entry::Open { .. } => (None, true, false),
            Entry::Close => (None, false, true),
            Entry::Piece { seq, fold, .. } => (
                Some(*seq),
                matches!(fold, Some(Fold::Open { .. })),
                matches!(fold, Some(Fold::Close)),
            ),
        };
        if let Some(seq) = seq {
            span = Some(match span {
                None => Span {
                    first: seq,
                    last: seq,
                },
                Some(s) => Span { last: seq, ..s },
            });
        }
        if opens {
            depth += 1;
        } else if closes && depth > 0 {
            depth -= 1;
        }
        if depth == 0 {
            if let Some(s) = span.take() {
                out.push((s, i + 1));
            }
        }
    }
    if let Some(s) = span {
        out.push((s, entries.len()));
    }
    out
}

/// `sections`, as a renderer handed them, laid out as the store's reader
/// lays them out: what the store spells back of them.
pub fn lay_out(
    document_uuid: &str,
    heading: Option<&Heading>,
    sections: &[Section],
) -> Vec<SpelledSection> {
    let kept = crate::section::stored(document_uuid, sections);
    let folds = folds_at(&crate::section::folds(document_uuid, sections));
    let pieces: Vec<Placed> = kept.iter().map(|row| Placed::of(row, &folds)).collect();
    let outline = Outline::new(heading.is_some(), &pieces);
    let rows = crate::section::rows_of(sections);
    let kept = kept.into_iter().map(|row| (row.seq, row)).collect();
    draw(outline.entries(), heading, &kept, &rows)
}

/// `entries` drawn from the pieces in `sections`, by place, and the grid
/// rows they read in `rows` (each item's own and its reactions'); a chat's
/// heading as `heading` says.
pub fn draw(
    entries: &[Entry],
    heading: Option<&Heading>,
    sections: &HashMap<i64, SectionRow>,
    rows: &HashMap<String, RowFacts>,
) -> Vec<SpelledSection> {
    entries
        .iter()
        .filter_map(|e| match e {
            Entry::Heading { empty } => heading.map(|h| SpelledSection {
                uuid: None,
                md: h.draw(*empty),
                class: None,
                fold: None,
            }),
            Entry::Open { class, summary } => Some(SpelledSection {
                uuid: None,
                md: draw_fold_open(class, summary),
                class: None,
                fold: Some(Fold::Open {
                    class: class.to_string(),
                    summary: summary.clone(),
                }),
            }),
            Entry::Close => Some(SpelledSection {
                uuid: None,
                md: FOLD_CLOSE.to_string(),
                class: None,
                fold: Some(Fold::Close),
            }),
            Entry::Piece {
                seq,
                fold,
                first_unread,
                after,
            } => {
                let row = sections.get(seq)?;
                let before = after.and_then(|a| sections.get(&a));
                Some(SpelledSection {
                    fold: fold.clone(),
                    ..draw_piece(row, before, *first_unread, rows)
                })
            }
        })
        .collect()
}

/// A piece as kept, drawn: an item from its facts in its box, anything
/// else as its text.
fn draw_piece(
    row: &SectionRow,
    before: Option<&SectionRow>,
    first_unread: bool,
    rows: &HashMap<String, RowFacts>,
) -> SpelledSection {
    let Some(mut item) = Item::of_row(row, rows) else {
        if let Some(form) = &row.form {
            tracing::warn!(%form, seq = row.seq, "an item in a form this build does not know; drawn as its body");
        }
        return SpelledSection {
            uuid: row.uuid.clone(),
            md: row.text.clone(),
            class: row.class.clone(),
            fold: None,
        };
    };
    item.continues = before.is_some_and(|b| continues_run(b, row, rows));
    let class = row
        .class
        .as_deref()
        .map(|c| class_drawn(c, item.continues, first_unread));
    let inside = item.draw();
    let md = match (&row.uuid, &class) {
        (Some(uuid), Some(class)) => draw_box(uuid, class, &inside),
        _ => inside,
    };
    SpelledSection {
        uuid: row.uuid.clone(),
        md,
        class,
        fold: None,
    }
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
