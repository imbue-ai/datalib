//! Two renders of one document, subtracted: the rows by uuid, the
//! sections by uuid, and a modified section's text word by word. What a
//! diff group writes is the `to` side with the result marked on it —
//! `diff_status` on every row, `diff-*` wrappers and `<ins>`/`<del>`
//! in the markdown — so a diff tree is an ordinary render tree that
//! happens to say how it differs from another.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::{DiffStatus, CHANGED_COLUMNS_SEPARATOR};
use similar::{capture_diff_slices, Algorithm, DiffOp};

use crate::blocks::Block;
use crate::html::{closes_fence, opens_fence};
use crate::section::{Kept, Section};

/// One document's two sides subtracted.
#[derive(Debug, Clone, Default)]
pub struct DocumentDiff {
    /// The `to` side's rows with `diff_status` set, then the `from`
    /// side's rows that are gone, marked `removed`.
    pub rows: Vec<DatalibNode>,
    /// The `to` side's document with the changes marked; joined, it is
    /// the `.md` to write.
    pub sections: Vec<Section>,
    pub counts: Counts,
}

/// How many rows fell on each side of the comparison.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub unchanged: usize,
}

impl Counts {
    pub fn changed(&self) -> usize {
        self.added + self.removed + self.modified
    }
}

/// A side that is absent is a document that does not exist at that
/// commit: everything on the other side is added, or removed.
pub fn diff_document(
    from: Option<(&[DatalibNode], &[Section])>,
    to: Option<(&[DatalibNode], &[Section])>,
) -> DocumentDiff {
    let (from_rows, from_sections) = from.unwrap_or((&[], &[]));
    let (to_rows, to_sections) = to.unwrap_or((&[], &[]));
    let (rows, counts) = diff_rows(
        (from_rows, &pieces_by_node(from_sections)),
        (to_rows, &pieces_by_node(to_sections)),
    );
    DocumentDiff {
        rows,
        sections: diff_sections(from_sections, to_sections),
        counts,
    }
}

/// What each node says, by its uuid: its piece's blocks.
fn pieces_by_node(sections: &[Section]) -> HashMap<&str, Cow<'_, [Block]>> {
    sections
        .iter()
        .filter_map(|s| Some((s.uuid.as_deref()?, s.body())))
        .collect()
}

/// One side of a diff: its rows, and what each of their nodes says.
type Side<'a> = (&'a [DatalibNode], &'a HashMap<&'a str, Cow<'a, [Block]>>);

/// Rows keyed by `uuid`: in `to` only is added, in `from` only is
/// removed, in both with any cell different or what the node says
/// different (`text`) is modified, the differing columns named; otherwise
/// unchanged. The result keeps `to`'s order, then the removed rows in
/// `from`'s.
fn diff_rows((from, from_says): Side<'_>, (to, to_says): Side<'_>) -> (Vec<DatalibNode>, Counts) {
    let mut counts = Counts::default();
    let from_by_uuid: HashMap<&str, &DatalibNode> =
        from.iter().map(|r| (r.uuid.as_str(), r)).collect();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut out = Vec::with_capacity(from.len() + to.len());
    for row in to {
        seen.insert(row.uuid.as_str());
        let (status, changed) = match from_by_uuid.get(row.uuid.as_str()) {
            None => {
                counts.added += 1;
                (DiffStatus::Added, None)
            }
            Some(before) => {
                let mut changed = changed_columns(before, row);
                let uuid = row.uuid.as_str();
                if from_says.get(uuid) != to_says.get(uuid) {
                    changed.push(TEXT_CHANGED.to_string());
                    changed.sort();
                }
                if changed.is_empty() {
                    counts.unchanged += 1;
                    (DiffStatus::Unchanged, None)
                } else {
                    counts.modified += 1;
                    let joined = changed
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(&CHANGED_COLUMNS_SEPARATOR.to_string());
                    (DiffStatus::Modified, Some(joined))
                }
            }
        };
        out.push(marked(row, status, changed));
    }
    for row in from {
        if !seen.contains(row.uuid.as_str()) {
            counts.removed += 1;
            out.push(marked(row, DiffStatus::Removed, None));
        }
    }
    (out, counts)
}

/// The name a modified row's changed columns give what its node says:
/// `sections.text`, which holds it.
pub const TEXT_CHANGED: &str = "text";

fn marked(row: &DatalibNode, status: DiffStatus, changed: Option<String>) -> DatalibNode {
    DatalibNode {
        diff_status: Some(status.as_str().to_string()),
        diff_changed_columns: changed,
        ..row.clone()
    }
}

/// The columns whose value differs, by name, sorted. Compared through
/// the row's serialized form so a column added to `DatalibNode` is compared
/// without anyone remembering to list it here; the two diff columns
/// themselves are left out, since they are what this writes.
fn changed_columns(before: &DatalibNode, after: &DatalibNode) -> Vec<String> {
    let before = serde_json::to_value(before).expect("DatalibNode serializes");
    let after = serde_json::to_value(after).expect("DatalibNode serializes");
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Vec::new();
    };
    before
        .iter()
        .filter(|(k, _)| k.as_str() != "diff_status" && k.as_str() != "diff_changed_columns")
        .filter(|(k, v)| after.get(*k) != Some(v))
        .map(|(k, _)| k.clone())
        .collect()
}

const ADDED_OPEN: &str = "<div class=\"diff-added\">\n\n";
const REMOVED_OPEN: &str = "<div class=\"diff-removed\">\n\n";
const MODIFIED_OPEN: &str = "<div class=\"diff-modified\">\n\n";
const WRAP_CLOSE: &str = "</div>\n\n";

/// The `to` document with every keyed section marked against `from`:
/// one only in `to` is wrapped as added, one only in `from` is put
/// back where it was and wrapped as removed, one on both sides whose
/// bytes differ is wrapped as modified with the words that changed
/// marked inside. An unkeyed section — a page's text between its items —
/// is structure rather than content and comes through from `to` as it
/// is. A marked section keeps what a chat's reader lays it out by, so a
/// diff of a chat is laid out as the chat is. Each is kept at its
/// position: the two sides' order keys may tie where they interleave.
pub fn diff_sections(from: &[Section], to: &[Section]) -> Vec<Section> {
    marked_sections(from, to)
        .into_iter()
        .map(|s| Section {
            order_key: None,
            ..s
        })
        .collect()
}

fn marked_sections(from: &[Section], to: &[Section]) -> Vec<Section> {
    if to.is_empty() {
        // No `to` side at all: the document is gone, and what is shown
        // is `from`'s, its structure included, every section removed.
        return from
            .iter()
            .map(|s| removed(s).unwrap_or_else(|| s.clone()))
            .collect();
    }
    let from_keys: Vec<Key> = from.iter().map(Key::of).collect();
    let to_keys: Vec<Key> = to.iter().map(Key::of).collect();
    let mut out = Vec::with_capacity(to.len() + from.len());
    for op in capture_diff_slices(Algorithm::Myers, &from_keys, &to_keys) {
        match op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                for i in 0..len {
                    let (before, after) = (&from[old_index + i], &to[new_index + i]);
                    out.push(match &after.uuid {
                        Some(uuid) if before.md() != after.md() => mark_section(
                            uuid,
                            after,
                            MODIFIED_OPEN,
                            inline_diff(&before.md(), &after.md()),
                        ),
                        _ => after.clone(),
                    });
                }
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                out.extend(
                    from[old_index..old_index + old_len]
                        .iter()
                        .filter_map(removed),
                );
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                out.extend(to[new_index..new_index + new_len].iter().map(added));
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                out.extend(
                    from[old_index..old_index + old_len]
                        .iter()
                        .filter_map(removed),
                );
                out.extend(to[new_index..new_index + new_len].iter().map(added));
            }
        }
    }
    out
}

/// What aligns the two section lists: a keyed section by its uuid, so
/// the same message on both sides lines up whatever its bytes; an
/// unkeyed one by its bytes, so an unchanged wrapper lines up and a
/// changed one is replaced by `to`'s.
#[derive(PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Key {
    Uuid(String),
    Bytes(String),
}

impl Key {
    fn of(s: &Section) -> Self {
        match &s.uuid {
            Some(uuid) => Key::Uuid(uuid.clone()),
            None => Key::Bytes(s.md()),
        }
    }
}

/// The section of `uuid` drawn as `drawn` inside the mark `open` starts,
/// in the box `like` is drawn in, saying what `like` says, under its
/// author where it is an item's, and laid out as it is.
fn mark_section(uuid: &str, like: &Section, open: &str, drawn: String) -> Section {
    let marked = Block::Marked {
        md: format!("{open}{drawn}{WRAP_CLOSE}"),
        draws: match &like.kept {
            Kept::Item(item) => item.headed(),
            Kept::Whole | Kept::Event(_) => like.body().into_owned(),
        },
    };
    Section {
        class: like.class.clone(),
        fold: like.fold.clone(),
        ..Section::says(Some(uuid), vec![marked])
    }
    .in_chat(like.chat.clone())
}

fn added(s: &Section) -> Section {
    match &s.uuid {
        Some(uuid) => mark_section(uuid, s, ADDED_OPEN, s.md()),
        None => s.clone(),
    }
}

/// `None` for an unkeyed section: structure `from` had and `to` does
/// not is not shown, `to`'s own structure is.
fn removed(s: &Section) -> Option<Section> {
    s.uuid
        .as_ref()
        .map(|uuid| mark_section(uuid, s, REMOVED_OPEN, s.md()))
}

/// `to` with what differs from `from` marked: lines first, then the
/// words inside a line that changed. A whole inserted line has its
/// content wrapped in `<ins>`, a whole deleted line is put back with its
/// content in `<del>`, and a line that changed gets the words that did
/// marked. A marker never crosses a table cell boundary or a line end,
/// never contains an HTML tag, and leaves a line's markdown prefix
/// (`## `, `- `, `> `) and a table's delimiter row alone, so a diff of a
/// heading is still a heading and a diff of a table is still a table.
///
/// Code is left as `to` has it: a marker on a fence line would end the
/// fence, and the code after it — a `<div>` someone pasted — would be
/// read as HTML. A deleted line from `from`'s code goes back with its
/// tags escaped, and one that would land inside `to`'s code is left out.
pub fn inline_diff(from: &str, to: &str) -> String {
    let from_lines: Vec<&str> = from.split_inclusive('\n').collect();
    let to_lines: Vec<&str> = to.split_inclusive('\n').collect();
    let from_code = code_lines(&from_lines);
    let to_code = code_lines(&to_lines);
    // Whether a line put back before `to`'s line `i` would sit in code.
    let inside_code_at = |i: usize| i > 0 && to_code[i - 1].open_after;
    let push_deleted = |out: &mut String, from_at: usize, to_at: usize| {
        if inside_code_at(to_at) {
            return;
        }
        let line = from_lines[from_at];
        if from_code[from_at].is_code {
            mark_line(out, "del", &escape_tags(line));
        } else {
            mark_line(out, "del", line);
        }
    };
    let push_inserted = |out: &mut String, to_at: usize| {
        let line = to_lines[to_at];
        if to_code[to_at].is_code {
            out.push_str(line);
        } else {
            mark_line(out, "ins", line);
        }
    };
    let mut out = String::with_capacity(to.len() + from.len() / 4);
    for op in capture_diff_slices(Algorithm::Myers, &from_lines, &to_lines) {
        match op {
            DiffOp::Equal { new_index, len, .. } => {
                out.extend(to_lines[new_index..new_index + len].iter().copied())
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for i in new_index..new_index + new_len {
                    push_inserted(&mut out, i);
                }
            }
            DiffOp::Delete {
                old_index,
                old_len,
                new_index,
            } => {
                for i in old_index..old_index + old_len {
                    push_deleted(&mut out, i, new_index);
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                let paired = old_len.min(new_len);
                for k in 0..paired {
                    let (o, n) = (old_index + k, new_index + k);
                    if from_code[o].is_code || to_code[n].is_code {
                        push_inserted(&mut out, n);
                    } else {
                        word_diff(&mut out, from_lines[o], to_lines[n]);
                    }
                }
                for i in old_index + paired..old_index + old_len {
                    push_deleted(&mut out, i, new_index + paired);
                }
                for i in new_index + paired..new_index + new_len {
                    push_inserted(&mut out, i);
                }
            }
        }
    }
    out
}

/// Where a line stands with markdown's fenced code: `is_code` for a
/// fence line or one inside a fence, `open_after` while a fence is open
/// after it.
#[derive(Clone, Copy)]
struct CodeLine {
    is_code: bool,
    open_after: bool,
}

fn code_lines(lines: &[&str]) -> Vec<CodeLine> {
    let mut open: Option<String> = None;
    lines
        .iter()
        .map(|line| {
            let line = line.trim_end_matches(['\n', '\r']);
            let indent = line.len() - line.trim_start_matches(' ').len();
            let trimmed = &line[indent..];
            let was_open = open.is_some();
            open = match open.take() {
                Some(fence) => (!(indent <= 3 && closes_fence(trimmed, &fence))).then_some(fence),
                None if indent <= 3 => opens_fence(trimmed),
                None => None,
            };
            CodeLine {
                is_code: was_open || open.is_some(),
                open_after: open.is_some(),
            }
        })
        .collect()
}

fn escape_tags(line: &str) -> String {
    line.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// One line, its every cell's content marked.
fn mark_line(out: &mut String, tag: &str, line: &str) {
    mark(out, tag, &tokens(line));
}

/// A changed line: the tokens that differ, marked.
fn word_diff(out: &mut String, from: &str, to: &str) {
    let from_tokens = tokens(from);
    let to_tokens = tokens(to);
    for op in capture_diff_slices(Algorithm::Myers, &from_tokens, &to_tokens) {
        match op {
            DiffOp::Equal { new_index, len, .. } => {
                out.extend(to_tokens[new_index..new_index + len].iter().copied())
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => mark(out, "del", &from_tokens[old_index..old_index + old_len]),
            DiffOp::Insert {
                new_index, new_len, ..
            } => mark(out, "ins", &to_tokens[new_index..new_index + new_len]),
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                mark(out, "del", &from_tokens[old_index..old_index + old_len]);
                mark(out, "ins", &to_tokens[new_index..new_index + new_len]);
            }
        }
    }
}

/// Emit `run` with its content inside `<tag>`, closing the marker
/// before anything a marker may not contain — a cell boundary, a line
/// end, an HTML tag, a markdown prefix, a table delimiter — and
/// reopening it after. Whitespace rides along inside an open marker
/// and outside a closed one.
fn mark(out: &mut String, tag: &str, run: &[&str]) {
    let mut open = false;
    let mut at_line_start = out.is_empty() || out.ends_with('\n');
    // Whitespace after marked content is held until the next token says
    // whether it sits inside the marker (more content follows) or after
    // it (a boundary follows).
    let mut held = String::new();
    let close = |out: &mut String, open: &mut bool, held: &mut String| {
        if *open {
            out.push_str(&format!("</{tag}>"));
            *open = false;
        }
        out.push_str(held);
        held.clear();
    };
    for token in run {
        let structural = *token == "|"
            || token.starts_with('<')
            || is_table_rule(token)
            || (at_line_start && is_markdown_prefix(token));
        if token.contains('\n') || structural {
            close(out, &mut open, &mut held);
            out.push_str(token);
            at_line_start = token.ends_with('\n');
            continue;
        }
        if token.trim().is_empty() {
            if open {
                held.push_str(token);
            } else {
                out.push_str(token);
            }
            continue;
        }
        if !open {
            out.push_str(&format!("<{tag}>"));
            open = true;
        }
        out.push_str(&held);
        held.clear();
        out.push_str(token);
        at_line_start = false;
    }
    close(out, &mut open, &mut held);
}

/// `---`, `:---:` — a cell of a table's delimiter row.
fn is_table_rule(token: &str) -> bool {
    token.len() >= 3 && token.chars().all(|c| c == '-' || c == ':')
}

/// What a line may start with and still be what it is — a heading, a
/// list item, a quote.
fn is_markdown_prefix(token: &str) -> bool {
    matches!(
        token,
        "#" | "##" | "###" | "####" | "#####" | "######" | "-" | "*" | "+" | ">"
    ) || (token.ends_with('.') && token[..token.len() - 1].chars().all(|c| c.is_ascii_digit()))
}

/// HTML tags whole, `|` alone, words whole, whitespace runs whole.
fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        let end = if c == b'<' {
            match s[i..].find('>') {
                Some(n) => i + n + 1,
                None => i + 1,
            }
        } else if c == b'|' {
            i + 1
        } else if c.is_ascii_whitespace() {
            i + s[i..]
                .find(|ch: char| !ch.is_ascii_whitespace())
                .unwrap_or(s.len() - i)
        } else {
            i + s[i..]
                .find(|ch: char| ch.is_ascii_whitespace() || ch == '<' || ch == '|')
                .unwrap_or(s.len() - i)
        };
        out.push(&s[start..end]);
        start = end;
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::markdown;
    use crate::section::join;
    use datalib_schema::providers::Provider;
    use datalib_schema::sections::ItemForm;

    fn row(uuid: &str, text: &str, author: &str) -> DatalibNode {
        DatalibNode::builder()
            .uuid(uuid)
            .provider(Provider::Test)
            .kind(datalib_schema::kinds::Kind::new("Message"))
            .source_label("Test")
            .words(text)
            .author(Some(author.to_string()))
            .build()
            .unwrap()
    }

    fn status(r: &DatalibNode) -> &str {
        r.diff_status.as_deref().unwrap()
    }

    /// `rows` as a renderer hands them, `(uuid, text, author)`, each
    /// node's piece saying its text.
    fn side(rows: &[(&str, &str, &str)]) -> (Vec<DatalibNode>, Vec<Section>) {
        let nodes = rows.iter().map(|(u, t, a)| row(u, t, a)).collect();
        let pieces = rows
            .iter()
            .map(|(u, t, _)| Section::says(Some(u), markdown(t)))
            .collect();
        (nodes, pieces)
    }

    fn diffed(from: &[(&str, &str, &str)], to: &[(&str, &str, &str)]) -> DocumentDiff {
        let (from_rows, from_pieces) = side(from);
        let (to_rows, to_pieces) = side(to);
        diff_document(
            Some((&from_rows, &from_pieces)),
            Some((&to_rows, &to_pieces)),
        )
    }

    #[test]
    fn rows_fall_on_every_side_of_the_table() {
        let diff = diffed(
            &[
                ("kept", "same", "Picard"),
                ("edited", "before", "Riker"),
                ("gone", "bye", "Data"),
            ],
            &[
                ("kept", "same", "Picard"),
                ("edited", "after", "Riker"),
                ("new", "hi", "Worf"),
            ],
        );
        let got: Vec<(&str, &str, Option<&str>)> = diff
            .rows
            .iter()
            .map(|r| {
                (
                    r.uuid.as_str(),
                    status(r),
                    r.diff_changed_columns.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("kept", "unchanged", None),
                ("edited", "modified", Some("preview|text")),
                ("new", "added", None),
                ("gone", "removed", None),
            ]
        );
        assert_eq!(
            diff.counts,
            Counts {
                added: 1,
                removed: 1,
                modified: 1,
                unchanged: 1
            }
        );
        assert_eq!(
            diff.rows[3].preview, "bye",
            "a removed row is the from side's"
        );
    }

    #[test]
    fn several_changed_columns_are_named_sorted() {
        let diff = diffed(
            &[("m", "before", "Riker")],
            &[("m", "after", "William Riker")],
        );
        assert_eq!(
            diff.rows[0].diff_changed_columns.as_deref(),
            Some("author|preview|text")
        );
    }

    /// A change past what the preview shows still marks the row: what the
    /// node says is compared, not its row alone.
    #[test]
    fn an_edit_past_the_preview_is_a_change_of_text() {
        let head = "Make it so. ".repeat(40);
        let (before, after) = (format!("{head}Engage."), format!("{head}Belay that."));
        let diff = diffed(&[("m", &before, "Picard")], &[("m", &after, "Picard")]);
        assert_eq!(diff.rows[0].preview, row("m", &before, "Picard").preview);
        assert_eq!(status(&diff.rows[0]), "modified");
        assert_eq!(diff.rows[0].diff_changed_columns.as_deref(), Some("text"));
    }

    /// A chat's message is kept as an item, what it says in its body, and
    /// an edit to that body is a change of its text too.
    #[test]
    fn an_edit_to_an_items_body_is_a_change_of_text() {
        let head = "Make it so. ".repeat(40);
        let side = |said: &str| {
            let item = crate::item::Item::new(ItemForm::Message, markdown(said));
            (
                vec![row("m", said, "Picard")],
                vec![Section::item("m", "msg".into(), item)],
            )
        };
        let (from_rows, from_pieces) = side(&format!("{head}Engage."));
        let (to_rows, to_pieces) = side(&format!("{head}Belay that."));
        let diff = diff_document(
            Some((&from_rows, &from_pieces)),
            Some((&to_rows, &to_pieces)),
        );
        assert_eq!(diff.rows[0].diff_changed_columns.as_deref(), Some("text"));
    }

    /// A message marked added, removed or changed is still drawn in its
    /// box, the mark inside it.
    #[test]
    fn a_marked_message_keeps_its_box() {
        let boxed = |said: &str| Section::in_box("m", "msg msg--slack".into(), markdown(said));
        let changed = diff_sections(&[boxed("2 replies\n\n")], &[boxed("3 replies\n\n")]);
        let added = diff_sections(&[], &[boxed("hi\n\n")]);
        for s in changed.iter().chain(&added) {
            assert_eq!(s.class.as_deref(), Some("msg msg--slack"), "{s:?}");
        }
        assert!(join(&changed).starts_with(&format!(
            "{}\n\n{MODIFIED_OPEN}",
            crate::section::box_open("m", "msg msg--slack")
        )));
    }

    /// A message gone from before one that stays: the two sides' keys tie
    /// where they interleave, so the diff is kept in its own order.
    #[test]
    fn a_diff_of_keyed_pieces_is_kept_in_its_own_order() {
        let key = |n| crate::order_key::OrderKey::default().number(5).number(n);
        let boxed =
            |uuid: &str, n| Section::in_box(uuid, "msg".into(), markdown("hi\n\n")).at(key(n));
        let d = diff_sections(&[boxed("a", 0), boxed("b", 1)], &[boxed("b", 0)]);
        assert_eq!(d.len(), 2);
        crate::section::order_keys("doc", &d).unwrap();
    }

    #[test]
    fn a_missing_side_is_all_added_or_all_removed() {
        let rows = vec![row("a", "x", "A")];
        let sections = vec![Section::says(Some("a"), markdown("<div>a</div>\n\n"))];
        let d = diff_document(None, Some((&rows, &sections)));
        assert_eq!(status(&d.rows[0]), "added");
        assert!(join(&d.sections).starts_with(ADDED_OPEN));
        let d = diff_document(Some((&rows, &sections)), None);
        assert_eq!(status(&d.rows[0]), "removed");
        assert!(join(&d.sections).starts_with(REMOVED_OPEN));
    }

    #[test]
    fn sections_are_wrapped_by_fate_and_a_removed_one_keeps_its_place() {
        let front = Section::says(None, markdown("---\nname: t\n---\n\n"));
        let a = Section::says(
            Some("a"),
            markdown("<div id=\"m-a\">\n\nfirst\n\n</div>\n\n"),
        );
        let b = Section::says(
            Some("b"),
            markdown("<div id=\"m-b\">\n\nsecond\n\n</div>\n\n"),
        );
        let b2 = Section::says(
            Some("b"),
            markdown("<div id=\"m-b\">\n\nsecond, edited\n\n</div>\n\n"),
        );
        let c = Section::says(
            Some("c"),
            markdown("<div id=\"m-c\">\n\nthird\n\n</div>\n\n"),
        );
        let from = vec![front.clone(), a.clone(), b, c.clone()];
        let to = vec![front.clone(), b2, c.clone()];
        let out = diff_sections(&from, &to);
        let keys: Vec<Option<&str>> = out.iter().map(|s| s.uuid.as_deref()).collect();
        assert_eq!(keys, vec![None, Some("a"), Some("b"), Some("c")]);
        assert_eq!(out[0], front, "frontmatter passes through");
        assert_eq!(out[1].md(), format!("{REMOVED_OPEN}{}{WRAP_CLOSE}", a.md()));
        assert!(out[2].md().starts_with(MODIFIED_OPEN), "{}", out[2].md());
        assert!(
            out[2]
                .md()
                .contains("<del>second</del><ins>second, edited</ins>"),
            "{}",
            out[2].md()
        );
        assert_eq!(out[3], c, "an unchanged section is verbatim");
    }

    #[test]
    fn an_added_section_is_wrapped_and_changed_structure_is_the_to_sides() {
        let open_2 = Section::says(
            None,
            markdown("<details>\n<summary>2 tool steps</summary>\n\n"),
        );
        let open_3 = Section::says(
            None,
            markdown("<details>\n<summary>3 tool steps</summary>\n\n"),
        );
        let close = Section::says(None, markdown("</details>\n\n"));
        let t1 = Section::says(
            Some("t1"),
            markdown("<div id=\"m-t1\">\n\none\n\n</div>\n\n"),
        );
        let t2 = Section::says(
            Some("t2"),
            markdown("<div id=\"m-t2\">\n\ntwo\n\n</div>\n\n"),
        );
        let t3 = Section::says(
            Some("t3"),
            markdown("<div id=\"m-t3\">\n\nthree\n\n</div>\n\n"),
        );
        let from = vec![open_2, t1.clone(), t2.clone(), close.clone()];
        let to = vec![
            open_3.clone(),
            t1.clone(),
            t2.clone(),
            t3.clone(),
            close.clone(),
        ];
        let out = diff_sections(&from, &to);
        assert_eq!(
            out.iter().map(|s| s.uuid.as_deref()).collect::<Vec<_>>(),
            vec![None, Some("t1"), Some("t2"), Some("t3"), None]
        );
        assert_eq!(out[0], open_3, "the to side's wrapper, unmarked");
        assert_eq!(out[1], t1);
        assert_eq!(out[3].md(), format!("{ADDED_OPEN}{}{WRAP_CLOSE}", t3.md()));
        assert_eq!(out[4], close);
    }

    #[test]
    fn inline_diff_marks_words_and_never_splits_a_tag() {
        let from =
            "## <span class=\"a\">Picard</span> <time datetime=\"1\">then</time>\n\nMake it so.\n";
        let to = "## <span class=\"a\">Picard</span> <time datetime=\"2\">now</time>\n\nMake it so, Number One.\n";
        let out = inline_diff(from, to);
        assert_eq!(
            out,
            "## <span class=\"a\">Picard</span> <time datetime=\"1\"><del>then</del><time datetime=\"2\"><ins>now</ins></time>\n\n\
             Make it <del>so.</del><ins>so, Number One.</ins>\n"
        );
    }

    #[test]
    fn whole_lines_are_marked_in_place_and_a_heading_stays_a_heading() {
        assert_eq!(
            inline_diff("a\n", "a\nb c\n## d\n"),
            "a\n<ins>b c</ins>\n## <ins>d</ins>\n"
        );
        assert_eq!(
            inline_diff("a\n- b\nc\n", "a\n"),
            "a\n- <del>b</del>\n<del>c</del>\n"
        );
    }

    #[test]
    fn a_table_stays_a_table() {
        let from = "| Field | Value |\n| --- | --- |\n| Org | NCC-1701-D |\n| Phone | 1 |\n";
        let to =
            "| Field | Value |\n| --- | --- |\n| Org | NCC-1701-E |\n| Phone | 1 |\n| Home | 2 |\n";
        assert_eq!(
            inline_diff(from, to),
            "| Field | Value |\n| --- | --- |\n| Org | <del>NCC-1701-D</del><ins>NCC-1701-E</ins> |\n\
             | Phone | 1 |\n| <ins>Home</ins> | <ins>2</ins> |\n"
        );
        let gone = inline_diff(to, from);
        assert!(
            gone.ends_with("| <del>Home</del> | <del>2</del> |\n"),
            "{gone}"
        );
        // A delimiter row that appears whole is left as it is.
        let fresh = inline_diff("x\n", "x\n| A |\n| --- |\n| b |\n");
        assert_eq!(fresh, "x\n| <ins>A</ins> |\n| --- |\n| <ins>b</ins> |\n");
    }

    /// A marker on a fence line ended the fence, and a tag in the code
    /// after it reached the page live.
    #[test]
    fn code_stays_code_and_its_tags_stay_text() {
        let code = "```\n<div style=\"display:none\">\n```\n";
        let added = inline_diff("a\n", &format!("a\n{code}b\n"));
        assert_eq!(added, format!("a\n{code}<ins>b</ins>\n"));
        let changed = inline_diff("```\nx\n```\n", code);
        assert_eq!(changed, code);
        let gone = inline_diff(&format!("a\n{code}b\n"), "a\nb\n");
        assert!(!gone.contains("<div"), "{gone}");
        assert!(
            gone.contains("<del>&lt;div style=\"display:none\"&gt;</del>"),
            "{gone}"
        );
        let into_code = inline_diff("```\nx\n<b>\n```\n", "```\nx\n```\n");
        assert_eq!(into_code, "```\nx\n```\n", "nothing put back inside code");
    }

    #[test]
    fn identical_text_is_returned_untouched() {
        let s = "<div id=\"m-x\">\n\n## hi\n\nthere\n\n</div>\n\n";
        assert_eq!(inline_diff(s, s), s);
    }

    #[test]
    fn a_document_gone_keeps_its_frontmatter() {
        let front = Section::says(None, markdown("---\nname: t\n---\n\n"));
        let a = Section::says(Some("a"), markdown("<div>a</div>\n\n"));
        let out = diff_sections(&[front.clone(), a.clone()], &[]);
        assert_eq!(out[0], front);
        assert_eq!(out[1].md(), format!("{REMOVED_OPEN}{}{WRAP_CLOSE}", a.md()));
    }

    #[test]
    fn tokens_keep_tags_words_and_whitespace_whole() {
        assert_eq!(
            tokens("<a href=\"x y\">hi</a>  there|x\n"),
            vec![
                "<a href=\"x y\">",
                "hi",
                "</a>",
                "  ",
                "there",
                "|",
                "x",
                "\n"
            ]
        );
    }
}
