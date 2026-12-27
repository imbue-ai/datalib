//! Each source type's page, `docs/user/sources/<type>.md`, and the one
//! shape every page has. `parse` is the only reader of that shape:
//! `datalib-step help <type>`, the raw-store column test and the README's
//! source grid test all take a page's parts from it, and it refuses a page
//! that strays, naming every way it does.

use crate::{Doc, Kind};

pub const RAW_STORE: &str = "The raw store";
pub const LIMITATIONS: &str = "Limitations";
pub const READING_THE_COPY: &str = "Reading the copy";
pub const IS_THE_COPY_COMPLETE: &str = "Is the copy complete?";

macro_rules! sources {
    ($($t:literal),* $(,)?) => {
        &[$(Doc {
            topic: $t,
            path: concat!("docs/user/sources/", $t, ".md"),
            kind: Kind::Guide,
            about: "one source's page: its ways in, what it misses, its raw store",
            text: include_str!(concat!("../../../../docs/user/sources/", $t, ".md")),
        }),*]
    };
}

/// One page per source type, the type its topic, in the types' order.
/// `datalib_step`'s tests hold this list to its source types.
pub const SOURCES: &[Doc] = sources![
    "airvisual",
    "apple_messages",
    "apple_photos",
    "baby_connect",
    "beeper",
    "calendar",
    "chatgpt",
    "claude",
    "claude_code",
    "codex",
    "contacts",
    "discord",
    "email",
    "facebook",
    "file_inventory",
    "garmin",
    "github",
    "gitlab",
    "google_chat",
    "google_drive",
    "google_takeout",
    "gpx",
    "granola",
    "lightroom",
    "linear",
    "linkedin",
    "markdown",
    "media",
    "notion",
    "pdf",
    "perseus",
    "signal",
    "slack",
    "sms_backup_restore",
    "todoist",
    "whatsapp",
    "yolink",
];

pub fn source(source_type: &str) -> Option<&'static Doc> {
    SOURCES.iter().find(|d| d.topic == source_type)
}

/// A source's page, in its parts. Each part keeps its own heading line.
#[derive(Debug)]
pub struct Page {
    /// The `#` heading without its `` (`<type>`) ``.
    pub title: &'static str,
    /// One `##` section per way into the source, in alphabetical order.
    pub ways_in: Vec<&'static str>,
    /// The last `##` section, "The raw store".
    pub raw_store: &'static str,
}

/// The page's parts, or every way it strays from this shape:
///
/// - `# <title> (`<type>`)`, naming the page's own type, and nothing
///   else before the first `##`;
/// - one or more ways in: a `##` section with a `` `type = "<type>"` ``
///   line and one `### Limitations`, in alphabetical order, one of them
///   with the page's one `### Reading the copy`;
/// - `## The raw store` last, with at most one `### Is the copy complete?`.
pub fn parse(doc: &'static Doc) -> Result<Page, Vec<String>> {
    let mut wrong = Vec::new();
    let suffix = format!(" (`{}`)", doc.topic);
    let (first, _) = doc.text.split_once('\n').unwrap_or((doc.text, ""));
    let title = match first
        .strip_prefix("# ")
        .and_then(|t| t.strip_suffix(&suffix))
    {
        Some(t) => t,
        None => {
            wrong.push(format!("opens with {first:?}, not `# <title>{suffix}`"));
            ""
        }
    };
    let (intro, sections) = split(doc.text, 2);
    if intro.lines().skip(1).any(|l| !l.trim().is_empty()) {
        wrong.push("has text between its title and its first `##` section".into());
    }
    let Some((&raw_store, ways_in)) = sections.split_last() else {
        wrong.push(format!("has no `## {RAW_STORE}`"));
        return Err(located(doc, wrong));
    };
    if heading(raw_store) != RAW_STORE {
        wrong.push(format!(
            "ends with `## {}`, not `## {RAW_STORE}`",
            heading(raw_store)
        ));
    }
    if ways_in.is_empty() {
        wrong.push("has no way in: a `##` section before the raw store".into());
    }
    let declaration = format!("`type = \"{}\"`", doc.topic);
    let mut reading = 0;
    for way in ways_in {
        let name = heading(way);
        if name == RAW_STORE {
            wrong.push(format!("has `## {RAW_STORE}` before its last section"));
            continue;
        }
        let declared: Vec<&str> = way
            .lines()
            .filter(|l| l.starts_with("`type = \""))
            .collect();
        if declared.is_empty() || declared.iter().any(|l| !l.starts_with(&declaration)) {
            wrong.push(format!(
                "`## {name}` declares {declared:?}, not {declaration} alone"
            ));
        }
        let (_, subs) = subsections(way);
        let count = |want: &str| subs.iter().filter(|s| heading(s) == want).count();
        if count(LIMITATIONS) != 1 {
            wrong.push(format!("`## {name}` has no one `### {LIMITATIONS}`"));
        }
        reading += count(READING_THE_COPY);
    }
    if reading != 1 {
        wrong.push(format!(
            "has {reading} `### {READING_THE_COPY}`; one of its ways in, and only one, has it"
        ));
    }
    let names: Vec<String> = ways_in.iter().map(|w| heading(w).to_lowercase()).collect();
    if names.windows(2).any(|w| w[0] >= w[1]) {
        wrong.push(format!(
            "ways in are not in alphabetical order: {:?}",
            ways_in.iter().map(|w| heading(w)).collect::<Vec<_>>()
        ));
    }
    let (_, raw_subs) = subsections(raw_store);
    if raw_subs
        .iter()
        .filter(|s| heading(s) == IS_THE_COPY_COMPLETE)
        .count()
        > 1
    {
        wrong.push(format!(
            "`## {RAW_STORE}` has more than one `### {IS_THE_COPY_COMPLETE}`"
        ));
    }
    if !wrong.is_empty() {
        return Err(located(doc, wrong));
    }
    Ok(Page {
        title,
        ways_in: ways_in.to_vec(),
        raw_store,
    })
}

/// The page of a source type `datalib_step` knows, which the tests have
/// held to its shape.
pub fn page_of(source_type: &str) -> Page {
    let doc = source(source_type)
        .unwrap_or_else(|| panic!("no docs/user/sources/{source_type}.md is compiled in"));
    parse(doc).unwrap_or_else(|wrong| panic!("{}", wrong.join("\n")))
}

/// How to sign a source in, as a person copies it: for each way in, its
/// heading and each fenced block in its opening text whose first line
/// runs `latchkey` (other than `latchkey curl`). A hint after a refused
/// credential prints these, so the page is the one copy.
pub fn sign_in(source_type: &str) -> Vec<(&'static str, String)> {
    page_of(source_type)
        .ways_in
        .iter()
        .flat_map(|way| {
            let (opening, _) = subsections(way);
            crate::fenced_blocks(opening)
                .into_iter()
                .filter(|b| {
                    let first = b.body.lines().next().unwrap_or_default();
                    first.starts_with("latchkey ") && !first.starts_with("latchkey curl")
                })
                .map(|b| (heading(way), b.body))
        })
        .collect()
}

fn located(doc: &Doc, wrong: Vec<String>) -> Vec<String> {
    wrong
        .into_iter()
        .map(|w| format!("{}: {w}", doc.path))
        .collect()
}

/// A section split at its `###` headings outside code blocks: the text
/// before the first, then each subsection with its heading line.
pub fn subsections(section: &str) -> (&str, Vec<&str>) {
    split(section, 3)
}

/// A section's heading, without its `#`s.
pub fn heading(section: &str) -> &str {
    section
        .lines()
        .next()
        .unwrap_or_default()
        .trim_start_matches('#')
        .trim()
}

/// `text` split before each heading of exactly `level` outside code
/// blocks: the text before the first, then each piece.
fn split(text: &str, level: usize) -> (&str, Vec<&str>) {
    let fences = crate::markdown::fence_ranges(text);
    let marker = format!("{} ", "#".repeat(level));
    let mut starts = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with(&marker) && !fences.iter().any(|r| r.contains(&offset)) {
            starts.push(offset);
        }
        offset += line.len();
    }
    let intro = &text[..starts.first().copied().unwrap_or(text.len())];
    let pieces = starts
        .iter()
        .enumerate()
        .map(|(n, &s)| &text[s..starts.get(n + 1).copied().unwrap_or(text.len())])
        .collect();
    (intro, pieces)
}

#[cfg(test)]
mod tests;
