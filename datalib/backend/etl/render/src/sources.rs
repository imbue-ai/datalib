//! The sources an answer cited, drawn as one numbered list after it.
//! Each provider reads its own citation shapes into [`Source`]s; how the
//! list looks is decided here, once.

use crate::blocks::{link, name, strong, text, Block, Inline};

/// One cited page. `title` falls back to the url in the link text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Source<'a> {
    pub url: &'a str,
    pub title: Option<&'a str>,
    pub site: Option<&'a str>,
}

/// "Sources" and a numbered list, each url once in order of first
/// citation; nothing when nothing was cited.
pub fn sources_list<'a>(sources: impl IntoIterator<Item = Source<'a>>) -> Vec<Block> {
    let mut seen = std::collections::HashSet::new();
    let items: Vec<Vec<Block>> = sources
        .into_iter()
        .filter(|s| !s.url.is_empty() && seen.insert(s.url))
        .map(|s| vec![Block::Para(s.cited())])
        .collect();
    if items.is_empty() {
        return Vec::new();
    }
    let start = Some(1);
    vec![
        Block::Para(vec![strong("Sources")]),
        Block::List { start, items },
    ]
}

impl Source<'_> {
    /// The page's title, linked, and its site.
    pub fn cited(&self) -> Vec<Inline> {
        let title = self.title.filter(|t| !t.is_empty()).unwrap_or(self.url);
        let mut line = vec![link(self.url, vec![name(title)])];
        if let Some(site) = self.site.filter(|t| !t.is_empty()) {
            line.extend([text(" — "), name(site)]);
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::draw;

    #[test]
    fn each_url_is_listed_once_with_its_title_and_site() {
        let a = Source {
            url: "https://memory-alpha.example/Risa",
            title: Some("Risa"),
            site: Some("Memory Alpha"),
        };
        let bare = Source {
            url: "https://example.com/[x]",
            title: None,
            site: None,
        };
        assert_eq!(
            draw(&sources_list([a, bare, a])).trim_end(),
            "**Sources**\n\n\
             1. [Risa](https://memory-alpha.example/Risa) — Memory Alpha\n\
             2. [https://example.com/\\[x\\]](https://example.com/[x])"
        );
        assert!(sources_list([]).is_empty());
    }
}
