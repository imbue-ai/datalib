//! Two builds of one document, subtracted node by node, and a modified
//! node's text word by word. What a diff group writes is the `to` side with
//! the result marked on it — `diff_status` on every row, `diff-*` wrappers
//! and `<ins>`/`<del>` in the markdown — so a diff tree is an ordinary
//! render tree that happens to say how it differs from another.

use std::collections::{HashMap, HashSet};

use datalib_schema::datalib_nodes::DatalibNode;
use datalib_schema::diff_status::{DiffStatus, CHANGED_COLUMNS_SEPARATOR};
use similar::{capture_diff_slices, Algorithm, DiffOp};

use crate::blocks::Block;
use crate::html::{closes_fence, opens_fence};
use crate::node_parts::{DocumentFacts, NodeParts};
use crate::order_key::OrderKey;
use crate::section::{Kept, Section};

/// How many nodes fell on each side of the comparison.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    pub unchanged: usize,
}

impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        self.added += other.added;
        self.removed += other.removed;
        self.modified += other.modified;
        self.unchanged += other.unchanged;
    }
}

/// The nodes of one document at two commits, subtracted: `to`'s with their
/// `diff_status`, then those of `from` that are gone. A side with none is a
/// document that did not exist then. `None` where a reader would see the same.
pub fn diff_document(from: &[NodeParts], to: &[NodeParts]) -> Option<(Vec<NodeParts>, Counts)> {
    let (from_says, to_says) = (in_order(from), in_order(to));
    let before: HashMap<&str, &NodeParts> = from.iter().map(|n| (n.uuid(), n)).collect();
    let kept: HashSet<&str> = to.iter().map(NodeParts::uuid).collect();
    let mut counts = Counts::default();
    let mut nodes: Vec<NodeParts> = Vec::with_capacity(from.len() + to.len());
    for node in to {
        let changed = before.get(node.uuid()).map(|was| changes(was, node));
        let (status, count) = match &changed {
            None => (DiffStatus::Added, &mut counts.added),
            Some(changed) if changed.is_empty() => (DiffStatus::Unchanged, &mut counts.unchanged),
            Some(_) => (DiffStatus::Modified, &mut counts.modified),
        };
        *count += 1;
        let changed = changed.filter(|c| !c.is_empty());
        let changed = changed.map(|c| c.join(&CHANGED_COLUMNS_SEPARATOR.to_string()));
        nodes.push(marked(node, status, changed));
    }
    for node in from.iter().filter(|n| !kept.contains(n.uuid())) {
        counts.removed += 1;
        nodes.push(marked(node, DiffStatus::Removed, None));
    }
    let moved = || {
        from_says
            .iter()
            .map(|s| &s.uuid)
            .ne(to_says.iter().map(|s| &s.uuid))
    };
    if counts.unchanged == nodes.len() && !moved() {
        return None;
    }
    let mut says: HashMap<String, Section> = diff_sections(&from_says, &to_says)
        .into_iter()
        .filter_map(|s| Some((s.uuid.clone()?, s)))
        .collect();
    for node in &mut nodes {
        node.section = says.remove(node.uuid());
    }
    Some((nodes, counts))
}

/// What `nodes` say, in the order their document has it.
fn in_order(nodes: &[NodeParts]) -> Vec<&Section> {
    let mut says: Vec<&Section> = nodes.iter().filter_map(|n| n.section.as_ref()).collect();
    says.sort_by(|a, b| a.order_key.cmp(&b.order_key));
    says
}

/// What of a node differs, by name and in order: the columns of its row, and
/// [`TEXT_CHANGED`].
fn changes(was: &NodeParts, is: &NodeParts) -> Vec<String> {
    let mut changed = changed_columns(&was.row, &is.row);
    let says = |n: &NodeParts| n.section.as_ref().map(|s| s.body().into_owned());
    if says(was) != says(is) {
        changed.push(TEXT_CHANGED.to_string());
        changed.sort();
    }
    changed
}

/// The name a modified row's changed columns give what its node says:
/// `sections.text`, which holds it.
pub const TEXT_CHANGED: &str = "text";

/// `node` as a diff has it, but for what it says: a diff compares documents,
/// and the people, photos and filings are the source's.
fn marked(node: &NodeParts, status: DiffStatus, changed: Option<String>) -> NodeParts {
    let facts = node.document.as_ref();
    NodeParts {
        edges: node.edges.clone(),
        document: facts.map(|facts| DocumentFacts {
            front: facts.front.clone(),
            heading: facts.heading.clone(),
            ..DocumentFacts::default()
        }),
        ..NodeParts::of(DatalibNode {
            diff_status: Some(status.as_str().to_string()),
            diff_changed_columns: changed,
            ..node.row.clone()
        })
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

/// What `to` says with every piece marked against `from`: one only in `to`
/// is wrapped as added, one only in `from` is put back where it was and
/// wrapped as removed, one whose bytes differ is wrapped as modified with the
/// words that changed marked inside. A marked piece keeps what a chat's reader
/// lays it out by, so a diff of a chat is laid out as the chat is. Each is
/// kept at its position: the two sides' order keys may tie where they
/// interleave.
fn diff_sections(from: &[&Section], to: &[&Section]) -> Vec<Section> {
    let uuids = |side: &[&Section]| side.iter().map(|s| s.uuid.clone()).collect::<Vec<_>>();
    let mut out = Vec::with_capacity(to.len() + from.len());
    for op in capture_diff_slices(Algorithm::Myers, &uuids(from), &uuids(to)) {
        let (_, was, is) = op.as_tag_tuple();
        if let DiffOp::Equal { .. } = op {
            for (before, after) in from[was].iter().zip(&to[is]) {
                let (old, new) = (before.md(), after.md());
                out.push(match old == new {
                    true => (*after).clone(),
                    false => mark_section(after, MODIFIED_OPEN, inline_diff(&old, &new)),
                });
            }
            continue;
        }
        let removed = from[was]
            .iter()
            .map(|s| mark_section(s, REMOVED_OPEN, s.md()));
        out.extend(removed);
        out.extend(to[is].iter().map(|s| mark_section(s, ADDED_OPEN, s.md())));
    }
    let keyed = out.into_iter().enumerate();
    keyed.map(|(i, s)| s.at(OrderKey::position(i))).collect()
}

/// The section `like` drawn as `drawn` inside the mark `open` starts, in the
/// box it is drawn in, saying what it says, under its author where it is an
/// item's, and laid out as it is.
fn mark_section(like: &Section, open: &str, drawn: String) -> Section {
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
        ..Section::says(like.uuid.as_deref(), vec![marked])
    }
    .in_chat(like.chat.clone())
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

    /// A node saying `says`, the `nth` in its document.
    fn at(nth: usize, row: DatalibNode, says: Section) -> NodeParts {
        NodeParts {
            section: Some(says.at(OrderKey::position(nth))),
            ..NodeParts::of(row)
        }
    }

    /// Nodes `(uuid, text, author)`, each saying its text.
    fn side(nodes: &[(&str, &str, &str)]) -> Vec<NodeParts> {
        let nodes = nodes.iter().enumerate();
        nodes
            .map(|(i, (u, t, a))| at(i, row(u, t, a), Section::says(Some(u), markdown(t))))
            .collect()
    }

    fn drawn(uuid: &str, section: Section) -> Vec<NodeParts> {
        vec![at(0, row(uuid, "x", "A"), section)]
    }

    /// Each node's uuid, status and changed columns.
    fn fates(nodes: &[NodeParts]) -> Vec<(&str, &str, Option<&str>)> {
        nodes
            .iter()
            .map(|n| {
                let r = &n.row;
                let status = r.diff_status.as_deref().unwrap();
                (r.uuid.as_str(), status, r.diff_changed_columns.as_deref())
            })
            .collect()
    }

    /// What the nodes say, in order.
    fn said(nodes: &[NodeParts]) -> Vec<Section> {
        in_order(nodes).into_iter().cloned().collect()
    }

    #[test]
    fn nodes_fall_on_every_side_of_the_table() {
        let from = [
            ("kept", "same", "Picard"),
            ("edited", "before", "Riker"),
            ("gone", "bye", "Data"),
        ];
        let to = [
            ("kept", "same", "Picard"),
            ("edited", "after", "Riker"),
            ("new", "hi", "Worf"),
        ];
        let (nodes, counts) = diff_document(&side(&from), &side(&to)).unwrap();
        assert_eq!(
            fates(&nodes),
            [
                ("kept", "unchanged", None),
                ("edited", "modified", Some("preview|text")),
                ("new", "added", None),
                ("gone", "removed", None),
            ]
        );
        assert_eq!(
            counts,
            Counts {
                added: 1,
                removed: 1,
                modified: 1,
                unchanged: 1
            }
        );
        assert_eq!(
            nodes[3].row.preview, "bye",
            "a removed node is the from side's"
        );
        assert!(diff_document(&side(&to), &side(&to)).is_none());
    }

    #[test]
    fn several_changed_columns_are_named_sorted() {
        let (from, to) = (
            side(&[("m", "before", "Riker")]),
            side(&[("m", "after", "Will")]),
        );
        let (nodes, _) = diff_document(&from, &to).unwrap();
        assert_eq!(
            fates(&nodes),
            [("m", "modified", Some("author|preview|text"))]
        );
    }

    /// A change past what the preview shows still marks the row: what the
    /// node says is compared, not its row alone. A chat's message is kept as
    /// an item, what it says in its body, and that is compared too.
    #[test]
    fn an_edit_past_the_preview_is_a_change_of_text() {
        let head = "Make it so. ".repeat(40);
        let whole = |said: &str| Section::says(Some("m"), markdown(said));
        let item = |said: &str| {
            let item = crate::item::Item::new(ItemForm::Message, markdown(said));
            Section::item("m", "msg".into(), item)
        };
        let forms: [&dyn Fn(&str) -> Section; 2] = [&whole, &item];
        for form in forms {
            let side = |tail: &str| {
                let said = format!("{head}{tail}");
                vec![at(0, row("m", &said, "Picard"), form(&said))]
            };
            let (nodes, _) = diff_document(&side("Engage."), &side("Belay that.")).unwrap();
            assert_eq!(fates(&nodes), [("m", "modified", Some("text"))]);
        }
    }

    /// A message marked added, removed or changed is still drawn in its
    /// box, the mark inside it.
    #[test]
    fn a_marked_message_keeps_its_box() {
        let boxed = |said: &str| {
            drawn(
                "m",
                Section::in_box("m", "msg msg--slack".into(), markdown(said)),
            )
        };
        let (changed, _) = diff_document(&boxed("2 replies\n\n"), &boxed("3 replies\n\n")).unwrap();
        let (added, _) = diff_document(&[], &boxed("hi\n\n")).unwrap();
        for node in changed.iter().chain(&added) {
            let class = node.section.as_ref().unwrap().class.as_deref();
            assert_eq!(class, Some("msg msg--slack"));
        }
        assert!(join(&said(&changed)).starts_with(&format!(
            "{}\n\n{MODIFIED_OPEN}",
            crate::section::box_open("m", "msg msg--slack")
        )));
    }

    #[test]
    fn a_missing_side_is_all_added_or_all_removed() {
        let only = side(&[("a", "Tea.", "A")]);
        let (nodes, _) = diff_document(&[], &only).unwrap();
        assert_eq!(fates(&nodes), [("a", "added", None)]);
        assert!(join(&said(&nodes)).starts_with(ADDED_OPEN));
        let (nodes, _) = diff_document(&only, &[]).unwrap();
        assert_eq!(fates(&nodes), [("a", "removed", None)]);
        assert!(join(&said(&nodes)).starts_with(REMOVED_OPEN));
    }

    /// The two sides' keys tie where they interleave, so a diff's own say
    /// where each piece goes.
    #[test]
    fn a_removed_piece_keeps_its_place() {
        let from = side(&[
            ("a", "first", "A"),
            ("b", "second", "A"),
            ("c", "third", "A"),
        ]);
        let to = side(&[("b", "second, edited", "A"), ("c", "third", "A")]);
        let (nodes, _) = diff_document(&from, &to).unwrap();
        let out = said(&nodes);
        let uuids: Vec<&str> = out.iter().filter_map(|s| s.uuid.as_deref()).collect();
        assert_eq!(uuids, ["a", "b", "c"]);
        let first = from[0].section.as_ref().unwrap().md();
        assert_eq!(out[0].md(), format!("{REMOVED_OPEN}{first}{WRAP_CLOSE}"));
        let second = out[1].md();
        assert!(second.starts_with(MODIFIED_OPEN), "{second}");
        assert!(
            second.contains("<del>second</del><ins>second, edited</ins>"),
            "{second}"
        );
        assert_eq!(
            out[2].md(),
            to[1].section.as_ref().unwrap().md(),
            "verbatim"
        );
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
