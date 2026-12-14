//! A note cut at its headings, one section and one row each, so a link
//! can name a heading (`datalib:node/<heading>`) and its note opens there.
//! A heading's uuid is minted from what its note is known by (its path,
//! or the `id:` it gives itself) and what the heading is known by (its
//! text, or the id its line gives it: `src/render/ids.rs`).

use datalib_etl_render::html::{closes_fence, opens_fence};
use datalib_id::{composite_key, IdNamespace, Identity};

use super::ids;

/// The `entity_kind` of a heading's section uuid, one for each way its
/// note and it are known ([`section_id`]).
pub const ENTITY_KIND_HEADING: &str = "heading";
pub const ENTITY_KIND_HEADING_IN_NOTE_ID: &str = "heading_in_note_id";
pub const ENTITY_KIND_HEADING_ID: &str = "heading_id";
pub const ENTITY_KIND_HEADING_ID_IN_NOTE_ID: &str = "heading_id_in_note_id";

/// What a note is known by: its path under the folder, or the `id:` its
/// properties give it, which a move keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKey<'a> {
    Path(&'a str),
    Id(&'a str),
}

/// What a heading is known by within its note: the `nth` heading whose
/// text has `key`, counting from 1, or the key of the id its line gives
/// it, which a rename keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadingKey<'a> {
    Text { key: &'a str, nth: usize },
    Id(&'a str),
}

/// What a heading is known by, as every source's are. The text as
/// written (`Captain's log, stardate 41153.7`) and the slug a markdown
/// link writes for it (`captains-log-stardate-411537`) are known by the
/// same key.
pub use datalib_etl_doc_common::outline::key;

/// The section uuid of a heading. A link names the first heading with
/// a text.
pub fn section_id(source_id: &str, note: NoteKey<'_>, heading: HeadingKey<'_>) -> Identity {
    let (note, note_by_id) = match note {
        NoteKey::Path(path) => (path, false),
        NoteKey::Id(id) => (id, true),
    };
    let (kind, parts): (_, Vec<String>) = match heading {
        HeadingKey::Text { key, nth } => {
            let kind = if note_by_id {
                ENTITY_KIND_HEADING_IN_NOTE_ID
            } else {
                ENTITY_KIND_HEADING
            };
            let mut parts = vec![note.to_string(), key.to_string()];
            if nth != 1 {
                parts.push(nth.to_string());
            }
            (kind, parts)
        }
        HeadingKey::Id(id) => {
            let kind = if note_by_id {
                ENTITY_KIND_HEADING_ID_IN_NOTE_ID
            } else {
                ENTITY_KIND_HEADING_ID
            };
            (kind, vec![note.to_string(), id.to_string()])
        }
    };
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    Identity::mint(
        IdNamespace::Markdown,
        source_id,
        None,
        kind,
        composite_key(&parts),
        None,
    )
}

/// The heading a piece [`cut`] made opens with: its level, 1 for `#` to 6
/// for `######`, and its [`key`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heading {
    pub level: usize,
    pub key: String,
}

/// `body` cut before each ATX heading (`#` to `######`) outside a fenced
/// code block, each piece with its heading: `None` for the text before
/// the first heading. Joined in order, the pieces are `body`.
pub fn cut(body: &str) -> Vec<(Option<Heading>, &str)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    let mut heading: Option<Heading> = None;
    let mut fence: Option<String> = None;
    let mut at = 0;
    for line in body.split_inclusive('\n') {
        let indent = line.len() - line.trim_start_matches(' ').len();
        let trimmed = line[indent..].trim_end_matches(['\n', '\r']);
        match &fence {
            Some(open) => {
                if indent <= 3 && closes_fence(trimmed, open) {
                    fence = None;
                }
            }
            None if indent > 3 => {}
            None => {
                if let Some((level, text)) = atx_heading(trimmed) {
                    let text = ids::of_heading(text).0;
                    if at > start || heading.is_some() {
                        pieces.push((heading.take(), &body[start..at]));
                    }
                    start = at;
                    heading = Some(Heading {
                        level,
                        key: key(text),
                    });
                } else {
                    fence = opens_fence(trimmed);
                }
            }
        }
        at += line.len();
    }
    if at > start || heading.is_some() {
        pieces.push((heading, &body[start..]));
    }
    pieces
}

/// The text of the heading a piece [`cut`] made opens with, without the
/// id its line may end with.
pub fn title(piece: &str) -> Option<&str> {
    written(piece).map(|text| ids::of_heading(text).0)
}

/// The text of the heading a piece [`cut`] made opens with, as written.
pub fn written(piece: &str) -> Option<&str> {
    atx_heading(piece.lines().next()?.trim_start_matches(' ')).map(|(_, text)| text)
}

/// The level and the text of the ATX heading `line` is, without its
/// marks: `# Text`, `## Text ##`. `None` for a line that is no heading
/// (`#tag`, `####### x`).
fn atx_heading(line: &str) -> Option<(usize, &str)> {
    let marks = line.len() - line.trim_start_matches('#').len();
    if !(1..=6).contains(&marks) {
        return None;
    }
    let rest = &line[marks..];
    if !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    let closed = text.trim_end_matches('#');
    let text = if closed.is_empty() || closed.ends_with([' ', '\t']) {
        closed.trim_end()
    } else {
        text
    };
    Some((marks, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_heading_and_its_slug_have_one_key() {
        assert_eq!(
            key("Captain's log, stardate 41153.7"),
            "captainslogstardate411537"
        );
        assert_eq!(
            key("captains-log-stardate-411537"),
            "captainslogstardate411537"
        );
        assert_eq!(key("Ärztin **Crusher**"), "ärztincrusher");
    }

    fn h(level: usize, key: &str) -> Option<Heading> {
        Some(Heading {
            level,
            key: key.to_string(),
        })
    }

    #[test]
    fn a_note_is_cut_before_each_heading_outside_code() {
        let body =
            "intro\n# One\ntext\n```\n# not a heading\n```\n## Two ##\n#tag\n    # indented code\n";
        let pieces = cut(body);
        assert_eq!(
            pieces,
            vec![
                (None, "intro\n"),
                (h(1, "one"), "# One\ntext\n```\n# not a heading\n```\n"),
                (h(2, "two"), "## Two ##\n#tag\n    # indented code\n"),
            ]
        );
        assert_eq!(pieces.iter().map(|(_, p)| *p).collect::<String>(), body);
    }

    #[test]
    fn a_note_that_opens_with_a_heading_has_no_piece_before_it() {
        assert_eq!(
            cut("# Spot\n\nData's cat."),
            vec![(h(1, "spot"), "# Spot\n\nData's cat.")]
        );
        assert_eq!(cut("no headings"), vec![(None, "no headings")]);
        assert_eq!(cut("###### Six\n")[0].0, h(6, "six"));
        assert_eq!(cut(""), Vec::<(Option<Heading>, &str)>::new());
    }

    #[test]
    fn a_repeated_heading_has_a_section_of_its_own() {
        let id = |note, key, nth| {
            section_id("notes", NoteKey::Path(note), HeadingKey::Text { key, nth }).uuid
        };
        let first = id("log.md", "entry", 1);
        assert_ne!(first, id("log.md", "entry", 2));
        assert_ne!(first, id("other.md", "entry", 1));
    }

    /// A heading's uuid from before ids came is still its uuid, and each
    /// way a note and a heading are known mints apart from the others.
    #[test]
    fn each_way_a_heading_is_known_mints_its_own_uuid() {
        let old = Identity::mint(
            IdNamespace::Markdown,
            "notes",
            None,
            "heading",
            composite_key(&["log.md", "entry"]),
            None,
        );
        let text = HeadingKey::Text {
            key: "entry",
            nth: 1,
        };
        assert_eq!(
            section_id("notes", NoteKey::Path("log.md"), text).uuid,
            old.uuid
        );
        let all = [
            section_id("notes", NoteKey::Path("log.md"), text).uuid,
            section_id("notes", NoteKey::Id("log.md"), text).uuid,
            section_id("notes", NoteKey::Path("log.md"), HeadingKey::Id("entry")).uuid,
            section_id("notes", NoteKey::Id("log.md"), HeadingKey::Id("entry")).uuid,
        ];
        let distinct: std::collections::BTreeSet<_> = all.iter().collect();
        assert_eq!(distinct.len(), all.len());
    }
}
