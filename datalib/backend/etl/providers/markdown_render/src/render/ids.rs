//! The ids an author writes into a note so that a rename or a move keeps
//! what they name: `id:` in the note's properties, and at the end of a
//! heading's line `{#engines}` (Pandoc, kramdown, Hugo, MkDocs,
//! Docusaurus) or Obsidian's block id `^engines`. Each keys a row in
//! place of the note's path or the heading's text (`TRANSLATE.md` §"Ids").

use super::headings;
use super::note::split_properties;

/// What a text holds if it holds any id: every spelling above holds one
/// of these. The raw store's `markdown.list_notes_with_ids` reads only the
/// notes that hold one, so a spelling added here is added there too.
pub const MARKERS: [&str; 3] = ["{", "^", "id:"];

/// A heading's text without the id its line ends with, and that id:
/// `Warp core {#engines .wide}` and `Warp core ^engines` are `Warp core`
/// and `engines`. An attribute block with no `#id` (`{.unnumbered}`) is
/// taken off too, as Pandoc does, and gives none.
pub fn of_heading(text: &str) -> (&str, Option<&str>) {
    if let Some((before, id)) = block_id(text) {
        return (before, Some(id));
    }
    match attributes(text) {
        Some((before, id)) => (before, id),
        None => (text, None),
    }
}

/// Obsidian's `^id` at the end of a line: letters, digits and dashes,
/// after a space.
fn block_id(text: &str) -> Option<(&str, &str)> {
    let (before, id) = text.rsplit_once('^')?;
    let ok = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    (ok && before.ends_with([' ', '\t'])).then(|| (before.trim_end(), id))
}

/// A Pandoc attribute block ending the text, after a space: `{#id .class
/// key=value -}`, each word one of those. `None` when the braces hold
/// anything else, which is text.
fn attributes(text: &str) -> Option<(&str, Option<&str>)> {
    let inner = text.strip_suffix('}')?;
    let open = inner.rfind('{')?;
    let (before, inner) = (&inner[..open], &inner[open + 1..]);
    if !before.ends_with([' ', '\t']) {
        return None;
    }
    let mut id = None;
    for word in inner.split_whitespace() {
        if let Some(name) = word.strip_prefix('#').filter(|n| !n.is_empty()) {
            id.get_or_insert(name);
        } else if !(word == "-"
            || word.strip_prefix('.').is_some_and(|c| !c.is_empty())
            || word.split_once('=').is_some_and(|(k, _)| !k.is_empty()))
        {
            return None;
        }
    }
    Some((before.trim_end(), id))
}

/// The `id:` a note's properties give it: a top-level key, its value
/// unquoted. `None` for an empty one.
pub fn of_properties(properties: &str) -> Option<&str> {
    properties.lines().find_map(|line| {
        let value = line.strip_prefix("id:")?.trim();
        let value = ['"', '\'']
            .iter()
            .find_map(|q| value.strip_prefix(*q)?.strip_suffix(*q))
            .unwrap_or(value);
        (!value.is_empty()).then_some(value)
    })
}

/// One heading of a note, by its piece in [`headings::cut`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteHeading {
    pub at: usize,
    /// Its text's [`headings::key`].
    pub text_key: String,
    /// The id its line gives it, as written, unless an earlier heading
    /// has that id. Ids are told apart as written, as Pandoc and Obsidian
    /// tell them: `scene-1-22` is not `scene-12-2`.
    pub id: Option<String>,
}

/// A heading whose id an earlier heading of its note has, so it is known
/// by its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repeated {
    pub at: usize,
    pub id: String,
    /// The text of the heading that has it.
    pub first: String,
}

/// The ids a note gives itself and its headings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoteIds {
    pub note: Option<String>,
    pub headings: Vec<NoteHeading>,
    pub repeated: Vec<Repeated>,
}

impl NoteIds {
    /// The heading a link's `#written` names: the one whose id is
    /// `written`, else the first whose text has `written`'s key.
    pub fn named(&self, written: &str) -> Option<&NoteHeading> {
        let key = headings::key(written);
        self.with_id(written)
            .or_else(|| self.headings.iter().find(|h| h.text_key == key))
    }

    /// The heading whose id is `id`: what a link's `#^id` names.
    pub fn with_id(&self, id: &str) -> Option<&NoteHeading> {
        self.headings.iter().find(|h| h.id.as_deref() == Some(id))
    }

    /// The heading cut piece `at` starts.
    pub fn at(&self, at: usize) -> Option<&NoteHeading> {
        self.headings.iter().find(|h| h.at == at)
    }

    /// What a link into the note may resolve by: its id, and each heading
    /// that has an id with whether it is the first of its text. Two notes
    /// that agree on this resolve every link the same way.
    pub fn linked_by(&self) -> (Option<&str>, Vec<(&str, &str, bool)>) {
        let headings = self
            .headings
            .iter()
            .filter_map(|h| {
                let id = h.id.as_deref()?;
                let first = self.headings.iter().find(|o| o.text_key == h.text_key);
                Some((id, h.text_key.as_str(), first.is_some_and(|o| o.at == h.at)))
            })
            .collect();
        (self.note.as_deref(), headings)
    }
}

/// The ids `text`, a whole note as stored, gives itself and its headings.
pub fn of_note(text: &str) -> NoteIds {
    let (properties, body) = split_properties(text);
    let mut ids = NoteIds {
        note: properties.and_then(of_properties).map(str::to_string),
        ..NoteIds::default()
    };
    let mut names: Vec<(usize, &str)> = Vec::new();
    for (at, (heading, piece)) in headings::cut(body.trim_end()).into_iter().enumerate() {
        let (Some(heading), Some(written)) = (heading, headings::written(piece)) else {
            continue;
        };
        let (name, id) = of_heading(written);
        names.push((at, name));
        let mut id = id.map(str::to_string);
        if let Some(key) = &id {
            if let Some(first) = ids.with_id(key).map(|h| h.at) {
                let first = names
                    .iter()
                    .find(|(a, _)| *a == first)
                    .map_or("", |(_, n)| n);
                ids.repeated.push(Repeated {
                    at,
                    id: key.clone(),
                    first: first.to_string(),
                });
                id = None;
            }
        }
        ids.headings.push(NoteHeading {
            at,
            text_key: heading.key,
            id,
        });
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_headings_line_ends_with_its_id() {
        assert_eq!(
            of_heading("Warp core {#engines}"),
            ("Warp core", Some("engines"))
        );
        assert_eq!(
            of_heading("Warp core {.wide #engines key=v -}"),
            ("Warp core", Some("engines"))
        );
        assert_eq!(
            of_heading("Warp core ^engines-1"),
            ("Warp core", Some("engines-1"))
        );
        assert_eq!(of_heading("Appendix {.unnumbered}"), ("Appendix", None));
    }

    #[test]
    fn text_that_only_looks_like_an_id_is_text() {
        for text in [
            "Warp core",
            "Sets {a, b}",
            "Warp core{#engines}",
            "Ratio 2^10",
            "Footnote[^1]",
            "Power ^ two",
            "{#engines}",
        ] {
            let (name, id) = of_heading(text);
            assert_eq!(id, None, "{text}");
            if text != "{#engines}" {
                assert_eq!(name, text);
            }
        }
    }

    #[test]
    fn a_notes_properties_give_it_an_id() {
        assert_eq!(
            of_properties("title: Log\nid: 20241105-warp"),
            Some("20241105-warp")
        );
        assert_eq!(of_properties("id: \"x y\""), Some("x y"));
        assert_eq!(of_properties("aliases:\n  id: nested"), None);
        assert_eq!(of_properties("id:"), None);
        assert_eq!(of_properties("uid: other"), None);
    }

    #[test]
    fn a_repeated_id_names_the_heading_that_has_it() {
        let text = "---\nid: log\n---\n# Log\n## Warp core {#engines}\n## Nacelles ^engines\n## Deck ^deck\n## Hull ^Deck\n";
        let ids = of_note(text);
        assert_eq!(ids.note.as_deref(), Some("log"));
        let keyed: Vec<_> = ids
            .headings
            .iter()
            .map(|h| (h.text_key.as_str(), h.id.as_deref()))
            .collect();
        assert_eq!(
            keyed,
            [
                ("log", None),
                ("warpcore", Some("engines")),
                ("nacelles", None),
                ("deck", Some("deck")),
                ("hull", Some("Deck"))
            ]
        );
        assert_eq!(
            ids.repeated,
            [Repeated {
                at: 2,
                id: "engines".into(),
                first: "Warp core".into()
            }]
        );
        assert_eq!(ids.named("engines").map(|h| h.at), Some(1));
        assert_eq!(ids.named("nacelles").map(|h| h.at), Some(2));
    }

    #[test]
    fn every_spelling_holds_a_marker() {
        for text in ["---\nid: x\n---\n", "# A {#x}\n", "# A ^x\n"] {
            assert_ne!(of_note(text), NoteIds::default(), "{text}");
            assert!(MARKERS.iter().any(|m| text.contains(m)), "{text}");
        }
    }
}
