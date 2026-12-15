//! Emphasis in a chat service's own markup, read into runs: what a source
//! finds whole (a mention, a link, inline code) is held aside, so nothing
//! that looks for a marker reads into it, and then put back.

use std::sync::LazyLock;

use datalib_etl_render::blocks::Inline;
use regex::{Captures, Regex};

/// One kind of emphasis: where it is, the group `m` with its markers and
/// the group `in` between them, and what it draws.
pub type Emphasis = (Regex, fn(Vec<Inline>) -> Inline);

/// Bracket the index of a run held aside: private-use characters, which
/// [`Runs::clean`] takes out of the text first.
const OPEN: char = '\u{E000}';
const CLOSE: char = '\u{E001}';
static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new("\u{E000}([0-9]+)\u{E001}").unwrap());

#[derive(Default)]
pub struct Runs(Vec<Inline>);

impl Runs {
    pub fn clean(text: &str) -> String {
        text.replace([OPEN, CLOSE], "")
    }

    /// What stands for `run` in the text until it is put back.
    pub fn hold(&mut self, run: Inline) -> String {
        self.0.push(run);
        format!("{OPEN}{}{CLOSE}", self.0.len() - 1)
    }

    fn at(&self, mark: &Captures<'_>) -> Option<&Inline> {
        self.0.get(mark[1].parse::<usize>().ok()?)
    }

    /// `text` with each held run as the text `shown` gives for it.
    pub fn put_back(&self, text: &str, shown: impl Fn(&Inline) -> String) -> String {
        MARK.replace_all(text, |mark: &Captures<'_>| {
            self.at(mark).map(&shown).unwrap_or_default()
        })
        .into_owned()
    }

    /// One line: its emphasis, its held runs, and what `typed` makes of
    /// the rest. The first marker that opens is read first, and what is
    /// inside it is read the same way.
    pub fn line(
        &self,
        line: &str,
        emphasis: &[Emphasis],
        typed: &dyn Fn(&str) -> Vec<Inline>,
    ) -> Vec<Inline> {
        let mut out = Vec::new();
        let mut rest = line;
        while let Some((marked, inside, draw)) = emphasis
            .iter()
            .filter_map(|(found, draw)| {
                let caps = found.captures(rest)?;
                Some((caps.name("m")?, caps.name("in")?, draw))
            })
            .min_by_key(|(marked, _, _)| marked.start())
        {
            self.text(&rest[..marked.start()], typed, &mut out);
            out.push(draw(self.line(inside.as_str(), emphasis, typed)));
            rest = &rest[marked.end()..];
        }
        self.text(rest, typed, &mut out);
        out
    }

    fn text(&self, text: &str, typed: &dyn Fn(&str) -> Vec<Inline>, out: &mut Vec<Inline>) {
        let mut from = 0;
        let mut put = |part: &str| match part.is_empty() {
            true => Vec::new(),
            false => typed(part),
        };
        for mark in MARK.captures_iter(text) {
            let whole = mark.get(0).expect("a match has a whole");
            out.extend(put(&text[from..whole.start()]));
            out.extend(self.at(&mark).cloned());
            from = whole.end();
        }
        out.extend(put(&text[from..]));
    }
}
