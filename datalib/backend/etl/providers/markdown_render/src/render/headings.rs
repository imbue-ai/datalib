//! A note cut at its headings, one section and one row each, so a link
//! can name a heading (`datalib:node/<heading>`) and its note opens there.
//! A heading's uuid is minted from the note's path and the heading's text
//! alone, so a link is pointed at it without reading the note it names.

use datalib_etl_render::html::{closes_fence, opens_fence};
use datalib_id::{composite_key, IdNamespace, Identity};

/// The `entity_kind` of a heading's section uuid.
pub const ENTITY_KIND_HEADING: &str = "heading";

/// What a heading is known by: its letters and digits, lowercased. The
/// text as written (`Captain's log, stardate 41153.7`) and the slug a
/// markdown link writes for it (`captains-log-stardate-411537`) are known
/// by the same key.
pub fn key(heading: &str) -> String {
    heading
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The section uuid of the `nth` heading known by `key` in the note at
/// `rel_path`, counting from 1. A link names the first.
pub fn section_id(source_id: &str, rel_path: &str, key: &str, nth: usize) -> Identity {
    let nth = nth.to_string();
    let parts: &[&str] = if nth == "1" {
        &[rel_path, key]
    } else {
        &[rel_path, key, &nth]
    };
    Identity::mint(
        IdNamespace::Markdown,
        source_id,
        None,
        ENTITY_KIND_HEADING,
        composite_key(parts),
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

/// The text of the heading a piece [`cut`] made opens with.
pub fn title(piece: &str) -> Option<&str> {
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
        let first = section_id("notes", "log.md", "entry", 1).uuid;
        let second = section_id("notes", "log.md", "entry", 2).uuid;
        let elsewhere = section_id("notes", "other.md", "entry", 1).uuid;
        assert_ne!(first, second);
        assert_ne!(first, elsewhere);
    }
}
