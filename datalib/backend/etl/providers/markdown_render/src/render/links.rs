//! The links inside a note, pointed at what they name in the library: a
//! note or a heading by its node (`datalib:node/<uuid>`), an image at its
//! key in the blob store
//! (`/data/<group>/ingest/ref/markdown_attachments/<path>`).
//! Both are made from paths under the folder, so a page does not change
//! when the folder or the library moves. How a link is resolved is in
//! `TRANSLATE.md` §"Links".

use std::collections::{BTreeSet, HashMap};

use datalib_etl_markdown::ingest::schema_raw::MARKDOWN_ATTACHMENTS;
use datalib_etl_render::html::{closes_fence, code_span_parts, opens_fence};

use super::headings::{self, HeadingKey, NoteKey};
use super::ids::NoteIds;
use super::note::note_id;

/// Every note and image the store holds, by the forms a link may name
/// them in.
#[derive(Debug, Default)]
pub struct Vault {
    source_id: String,
    /// The step whose blob store holds the images: `<group>/<function>`.
    blob_step: String,
    /// Each path, by its ASCII-lowercase form, and whether it is a note.
    by_path: HashMap<String, (String, bool)>,
    /// Each image's path, and the BLAKE3 its bytes are kept under where
    /// they are.
    image_blobs: HashMap<String, Option<String>>,
    /// Each path, by the ASCII-lowercase name of its file, and a note's
    /// by that name without its extension too.
    by_name: HashMap<String, Vec<String>>,
    /// The ids of each note that gives any, by its path.
    ids: HashMap<String, NoteIds>,
    /// The note each `id:` is the id of: the first by path of the notes
    /// that give it.
    holders: HashMap<String, String>,
}

static NO_IDS: std::sync::LazyLock<NoteIds> = std::sync::LazyLock::new(NoteIds::default);

impl Vault {
    pub fn new<'a>(
        source_id: &str,
        blob_step: &str,
        notes: impl IntoIterator<Item = &'a str>,
        images: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let images: HashMap<String, Option<String>> = images
            .into_iter()
            .map(|(path, blake3)| (path.to_string(), blake3.map(str::to_string)))
            .collect();
        let mut vault = Self {
            source_id: source_id.to_string(),
            blob_step: blob_step.to_string(),
            ..Self::default()
        };
        let all = notes
            .into_iter()
            .map(|p| (p, true))
            .chain(images.keys().map(|p| (p.as_str(), false)));
        for (path, is_note) in all {
            let lower = path.to_ascii_lowercase();
            let name = file_name(&lower).to_string();
            if is_note {
                if let Some(stem) = note_stem(&name) {
                    vault
                        .by_name
                        .entry(stem.to_string())
                        .or_default()
                        .push(path.to_string());
                }
            }
            vault
                .by_name
                .entry(name)
                .or_default()
                .push(path.to_string());
            vault.by_path.insert(lower, (path.to_string(), is_note));
        }
        vault.image_blobs = images;
        vault
    }

    /// This vault, knowing the ids each note in `ids` gives, by its path.
    pub fn with_ids(mut self, ids: impl IntoIterator<Item = (String, NoteIds)>) -> Self {
        self.ids = ids.into_iter().collect();
        let mut paths: Vec<&String> = self.ids.keys().collect();
        paths.sort();
        for path in paths {
            if let Some(id) = &self.ids[path].note {
                self.holders
                    .entry(id.clone())
                    .or_insert_with(|| path.clone());
            }
        }
        self
    }

    /// The ids the note at `path` gives.
    pub fn ids_of(&self, path: &str) -> &NoteIds {
        self.ids.get(path).unwrap_or(&NO_IDS)
    }

    /// The note `id:` is the id of.
    pub fn holder_of(&self, id: &str) -> Option<&str> {
        self.holders.get(id).map(String::as_str)
    }

    /// The notes that give `id:`, the one it is the id of first.
    pub fn giving(&self, id: &str) -> Vec<&str> {
        let mut out: Vec<&str> = self
            .ids
            .iter()
            .filter(|(_, ids)| ids.note.as_deref() == Some(id))
            .map(|(path, _)| path.as_str())
            .collect();
        out.sort();
        out
    }

    /// What the note at `path` is known by: the `id:` it gives, unless a
    /// note before it by path gives it too, else its path.
    pub fn note_key<'a>(&'a self, path: &'a str) -> NoteKey<'a> {
        match self.ids_of(path).note.as_deref() {
            Some(id) if self.holder_of(id) == Some(path) => NoteKey::Id(id),
            _ => NoteKey::Path(path),
        }
    }

    pub fn blob_step(&self) -> &str {
        &self.blob_step
    }

    /// The path `target` names, written in a note at `from`, and whether
    /// it is a note: the path under the note's folder, then under the top
    /// folder, then a file of that name (or ending in that path) anywhere,
    /// with or without `.md`, letters in either case.
    pub fn resolve(&self, target: &str, from: &str) -> Option<(&str, bool)> {
        let target = target.trim();
        if target.is_empty() {
            return None;
        }
        let here = folder_of(from);
        let rooted = target.strip_prefix('/');
        let tries = [
            rooted.is_none().then(|| join(here, target)).flatten(),
            normalize(rooted.unwrap_or(target)),
        ];
        for path in tries.into_iter().flatten() {
            for candidate in [path.clone(), format!("{path}.md")] {
                if let Some((p, is_note)) = self.by_path.get(&candidate.to_ascii_lowercase()) {
                    return Some((p, *is_note));
                }
            }
        }
        let wanted = normalize(rooted.unwrap_or(target))?.to_ascii_lowercase();
        let names = self.by_name.get(file_name(&wanted))?;
        let ends_with = |p: &str| {
            let p = p.to_ascii_lowercase();
            [
                wanted.clone(),
                format!("{wanted}.md"),
                format!("{wanted}.markdown"),
            ]
            .iter()
            .any(|w| p == *w || p.ends_with(&format!("/{w}")))
        };
        let best = names
            .iter()
            .filter(|p| ends_with(p))
            .min_by_key(|p| (folder_of(p) != here, p.matches('/').count(), p.as_str()))?;
        self.by_path
            .get(&best.to_ascii_lowercase())
            .map(|(p, is_note)| (p.as_str(), *is_note))
    }

    /// Where a link to `target` (`Note`, `Note#Heading`, `#Heading`),
    /// written in the note at `from`, goes, and what it names. A heading
    /// of a note names its section; `None` when the link names nothing
    /// the store holds.
    pub fn link(&self, target: &str, from: &str) -> Option<(String, Named<'_>)> {
        let (path_part, fragment) = match target.split_once('#') {
            Some((path, fragment)) => (path, Fragment::of(fragment)),
            None => (target, None),
        };
        let (path, is_note) = if path_part.trim().is_empty() {
            fragment.as_ref()?;
            (from, true)
        } else {
            self.resolve(path_part, from)?
        };
        let fragment = fragment.filter(|_| is_note);
        let heading = fragment.as_ref().and_then(|f| self.heading_named(path, f));
        let href = match heading {
            Some(heading) => datalib_uri::Name::node(
                &headings::section_id(&self.source_id, self.note_key(path), heading).uuid,
            )
            .write(),
            None => self.href(path, is_note),
        };
        let named = match self.image_blobs.get(path) {
            Some(blake3) if !is_note => Named::Image {
                blake3: blake3.as_deref(),
            },
            _ => Named::Note,
        };
        Some((href, named))
    }

    /// The heading of the note at `path` a link's `#…` names. A heading
    /// is named by its id or its text, a block (`#^id`) only by its id:
    /// `None` for a block no heading has, which names the note.
    fn heading_named<'a>(&'a self, path: &str, fragment: &'a Fragment) -> Option<HeadingKey<'a>> {
        let ids = self.ids_of(path);
        match fragment {
            Fragment::Block(id) => Some(HeadingKey::Id(ids.with_id(id)?.id.as_deref()?)),
            Fragment::Heading { written, key } => {
                Some(match ids.named(written).and_then(|h| h.id.as_deref()) {
                    Some(id) => HeadingKey::Id(id),
                    None => HeadingKey::Text { key, nth: 1 },
                })
            }
        }
    }

    /// Where a link to `path` goes.
    pub fn href(&self, path: &str, is_note: bool) -> String {
        if is_note {
            datalib_uri::Name::node(&note_id(&self.source_id, self.note_key(path)).uuid).write()
        } else {
            datalib_blob_store::ref_address(&self.blob_step, MARKDOWN_ATTACHMENTS, path)
        }
    }
}

/// What a link names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named<'v> {
    Note,
    /// An image, by the BLAKE3 its bytes are kept under where they are.
    Image {
        blake3: Option<&'v str>,
    },
}

/// A note's text as drawn, and the images its links name, by the BLAKE3
/// each one's bytes are kept under.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drawn {
    pub text: String,
    pub images: BTreeSet<String>,
}

/// The note's text with every link that names a note or an image the
/// store holds pointed at it. A link that names neither, or names
/// something outside the folder, is left as written; nothing inside a
/// code block or a code span is touched.
pub fn rewrite(body: &str, from: &str, vault: &Vault) -> Drawn {
    let mut images = BTreeSet::new();
    let mut out = String::with_capacity(body.len());
    let mut fence: Option<String> = None;
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let trimmed = &line[indent..];
        match &fence {
            Some(open) => {
                if indent <= 3 && closes_fence(trimmed, open) {
                    fence = None;
                }
                out.push_str(line);
            }
            None if indent <= 3 && opens_fence(trimmed).is_some() => {
                fence = opens_fence(trimmed);
                out.push_str(line);
            }
            None => {
                for (part, is_code) in code_span_parts(line) {
                    if is_code {
                        out.push_str(part);
                    } else {
                        out.push_str(&rewrite_text(part, from, vault, &mut images));
                    }
                }
            }
        }
    }
    Drawn { text: out, images }
}

/// One run of text with no code in it: `[[…]]` and `![[…]]`, and the
/// destination of `[…](…)` and `![…](…)`.
fn rewrite_text(text: &str, from: &str, vault: &Vault, images: &mut BTreeSet<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some((done, after)) = wiki_link(rest, from, vault, images) {
            out.push_str(&done);
            rest = after;
        } else if let Some((done, after)) = inline_destination(rest, from, vault, images) {
            out.push_str(&done);
            rest = after;
        } else {
            let c = rest.chars().next().expect("rest is not empty");
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

/// `[[target#heading|shown]]` or `![[…]]` at the start of `text`, as a
/// markdown link or image, and what follows it.
fn wiki_link<'t>(
    text: &'t str,
    from: &str,
    vault: &Vault,
    images: &mut BTreeSet<String>,
) -> Option<(String, &'t str)> {
    let embed = text.starts_with("![[");
    let inner_at = if embed { 3 } else { 2 };
    if !embed && !text.starts_with("[[") {
        return None;
    }
    let close = text[inner_at..].find("]]")? + inner_at;
    let inner = &text[inner_at..close];
    if inner.contains('[') {
        return None;
    }
    let (target, shown) = match inner.split_once('|') {
        Some((t, s)) => (t, Some(s.trim())),
        None => (inner, None),
    };
    let (href, named) = vault.link(target, from)?;
    note_image(named, images);
    let is_note = named == Named::Note;
    // `![[picture.png|300]]` sizes the picture; it does not name it.
    let shown = shown.filter(|s| !(embed && !is_note && is_size(s)));
    let label = escape_label(&shown.map_or_else(|| shown_target(target), str::to_string));
    let link = if embed && !is_note {
        format!("![{label}](<{href}>)")
    } else {
        format!("[{label}](<{href}>)")
    };
    Some((link, &text[close + 2..]))
}

/// `](destination` at the start of `text`, with the destination pointed
/// at what it names, and what follows it.
fn inline_destination<'t>(
    text: &'t str,
    from: &str,
    vault: &Vault,
    images: &mut BTreeSet<String>,
) -> Option<(String, &'t str)> {
    let rest = text.strip_prefix("](")?;
    let (dest, after) = match rest.strip_prefix('<') {
        Some(angled) => {
            let end = angled.find(['>', '\n'])?;
            (&angled[..end], &angled[end + 1..])
        }
        None => {
            let end = bare_destination_end(rest);
            (&rest[..end], &rest[end..])
        }
    };
    if dest.is_empty() || has_scheme(dest) || dest.starts_with('?') {
        return None;
    }
    let decoded = urlencoding::decode(dest).ok()?;
    let (href, named) = vault.link(&decoded, from)?;
    note_image(named, images);
    Some((format!("](<{href}>"), after))
}

fn note_image(named: Named<'_>, images: &mut BTreeSet<String>) {
    if let Named::Image {
        blake3: Some(blake3),
    } = named
    {
        images.insert(blake3.to_string());
    }
}

/// What a link's `#…` names, by its key: a heading, the last of
/// Obsidian's `Heading#Subheading`, or a block (`#^id`).
enum Fragment {
    /// The text after `#` as written, and its key.
    Heading { written: String, key: String },
    /// The id after `#^`, as written.
    Block(String),
}

impl Fragment {
    fn of(fragment: &str) -> Option<Self> {
        let last = fragment.rsplit('#').find(|h| !h.trim().is_empty())?.trim();
        if let Some(id) = last.strip_prefix('^') {
            return (!id.is_empty()).then(|| Self::Block(id.to_string()));
        }
        let key = headings::key(last);
        (!key.is_empty()).then(|| Self::Heading {
            written: last.to_string(),
            key,
        })
    }
}

/// A wiki link's target as Obsidian shows it: `Note > Heading`, or
/// `Heading` for one in the same note.
fn shown_target(target: &str) -> String {
    let target = target.trim();
    target
        .strip_prefix('#')
        .unwrap_or(target)
        .replace('#', " > ")
}

/// Where a destination written without `<…>` ends: at a space, or at a
/// `)` that closes no `(` inside it.
fn bare_destination_end(s: &str) -> usize {
    let mut depth = 0usize;
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => return i,
            ')' => depth -= 1,
            c if c.is_whitespace() => return i,
            _ => {}
        }
    }
    s.len()
}

fn has_scheme(dest: &str) -> bool {
    dest.starts_with("//")
        || dest.split_once(':').is_some_and(|(scheme, _)| {
            scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        })
}

/// `300` or `300x200`: an embed's size.
fn is_size(s: &str) -> bool {
    let mut parts = s.split('x');
    let all_digits = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit());
    parts.next().is_some_and(all_digits)
        && parts.next().is_none_or(all_digits)
        && parts.next().is_none()
}

/// Text that cannot end or nest a link's label.
fn escape_label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '[' | ']' | '\\' | '`' | '*' | '<') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// A note's file name without `.md` or `.markdown`.
fn note_stem(name: &str) -> Option<&str> {
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".markdown"))
}

/// `rel` under `folder`, `.` and `..` taken out; `None` if it climbs out
/// of the top folder.
fn join(folder: &str, rel: &str) -> Option<String> {
    if folder.is_empty() {
        normalize(rel)
    } else {
        normalize(&format!("{folder}/{rel}"))
    }
}

fn normalize(path: &str) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vault() -> Vault {
        Vault::new(
            "notes",
            "notes/ingest",
            [
                "Captain's log.md",
                "Bridge/Warp core.md",
                "Crew/Data/Spot.md",
                "Crew/Riker/Log.md",
                "Crew/Troi/Log.md",
            ],
            [
                ("Attachments/spot.png", Some(SPOT)),
                ("Attachments/earth from orbit.jpg", Some(EARTH)),
            ],
        )
    }

    const SPOT: &str = "5907";
    const EARTH: &str = "e4c7";

    fn images(hashes: &[&str]) -> BTreeSet<String> {
        hashes.iter().map(|h| h.to_string()).collect()
    }

    fn note(path: &str) -> String {
        format!(
            "datalib:node/{}",
            note_id("notes", NoteKey::Path(path)).uuid
        )
    }

    #[test]
    fn a_link_finds_its_file_beside_the_note_then_from_the_top_then_by_name() {
        let v = vault();
        let from = "Crew/Data/Spot.md";
        assert_eq!(
            v.resolve("../../Bridge/Warp core.md", from),
            Some(("Bridge/Warp core.md", true))
        );
        assert_eq!(
            v.resolve("Bridge/Warp core", from),
            Some(("Bridge/Warp core.md", true))
        );
        assert_eq!(
            v.resolve("/Captain's log.md", from),
            Some(("Captain's log.md", true))
        );
        assert_eq!(
            v.resolve("warp CORE", from),
            Some(("Bridge/Warp core.md", true))
        );
        assert_eq!(
            v.resolve("spot.png", from),
            Some(("Attachments/spot.png", false))
        );
        assert_eq!(
            v.resolve("Troi/Log", from),
            Some(("Crew/Troi/Log.md", true))
        );
        assert_eq!(v.resolve("Deneb IV", from), None);
        assert_eq!(
            v.resolve("../../../Bridge/Warp core.md", "Crew/Data/Spot.md"),
            None
        );
    }

    /// Two files of one name: the one beside the note wins, then the one
    /// nearest the top, then the first by path.
    #[test]
    fn a_name_two_files_share_goes_to_the_nearest() {
        let v = vault();
        assert_eq!(
            v.resolve("Log", "Crew/Troi/Notes.md"),
            Some(("Crew/Troi/Log.md", true))
        );
        assert_eq!(
            v.resolve("Log", "Captain's log.md"),
            Some(("Crew/Riker/Log.md", true))
        );
    }

    #[test]
    fn wiki_links_and_embeds_become_markdown_links_and_images() {
        let v = vault();
        let out = rewrite(
            "See [[Warp core|the core]] and [[Spot]].\n![[spot.png|300]] ![[earth from orbit.jpg]]",
            "Captain's log.md",
            &v,
        );
        assert_eq!(out.images, images(&[SPOT, EARTH]));
        let spot = "/data/notes/ingest/ref/markdown_attachments/Attachments%2Fspot.png";
        let earth =
            "/data/notes/ingest/ref/markdown_attachments/Attachments%2Fearth%20from%20orbit.jpg";
        assert_eq!(
            out.text,
            format!(
                "See [the core](<{}>) and [Spot](<{}>).\n![spot.png](<{spot}>) ![earth from orbit.jpg](<{earth}>)",
                note("Bridge/Warp core.md"),
                note("Crew/Data/Spot.md"),
            )
        );
    }

    #[test]
    fn a_relative_destination_is_pointed_at_what_it_names() {
        let v = vault();
        let out = rewrite(
            "[core](../../Bridge/Warp%20core.md \"title\") ![Spot](<../../Attachments/spot.png>)",
            "Crew/Data/Spot.md",
            &v,
        );
        assert_eq!(out.images, images(&[SPOT]));
        assert_eq!(
            out.text,
            format!(
                "[core](<{}> \"title\") ![Spot](</data/notes/ingest/ref/markdown_attachments/Attachments%2Fspot.png>)",
                note("Bridge/Warp core.md")
            )
        );
    }

    #[test]
    fn what_names_nothing_held_or_sits_in_code_is_left_as_written() {
        let v = vault();
        let text = "[[Deneb IV]] [web](https://example.com/Spot.md) [q](?a=1) [here](#) \
                    [gone](Gone.md) [[Gone#Heading]] `[[Spot]]`\n```\n[[Spot]]\n```\n~~~~\n![x](../spot.png)\n~~~~";
        assert_eq!(
            rewrite(text, "Captain's log.md", &v),
            Drawn {
                text: text.to_string(),
                images: BTreeSet::new(),
            }
        );
    }

    fn section(path: &str, heading: &str) -> String {
        format!(
            "datalib:node/{}",
            headings::section_id(
                "notes",
                NoteKey::Path(path),
                HeadingKey::Text {
                    key: heading,
                    nth: 1
                }
            )
            .uuid
        )
    }

    #[test]
    fn a_link_to_a_heading_goes_to_its_section() {
        let v = vault();
        let out = rewrite(
            "[[Warp core#Containment breach]] [[Warp core#Engines#Containment breach|the breach]] \
             [[#Away team]] [breach](../../Bridge/Warp%20core.md#containment-breach) [team](#away-team)",
            "Crew/Data/Spot.md",
            &v,
        );
        let breach = section("Bridge/Warp core.md", "containmentbreach");
        let team = section("Crew/Data/Spot.md", "awayteam");
        assert_eq!(
            out.text,
            format!(
                "[Warp core > Containment breach](<{breach}>) [the breach](<{breach}>) \
                 [Away team](<{team}>) [breach](<{breach}>) [team](<{team}>)"
            )
        );
    }

    #[test]
    fn a_link_to_a_block_or_an_image_heading_goes_to_the_file() {
        let v = vault();
        let out = rewrite("[[Spot#^b1c2]] ![x](spot.png#top)", "Captain's log.md", &v);
        assert_eq!(
            out.text,
            format!(
                "[Spot > ^b1c2](<{}>) ![x](</data/notes/ingest/ref/markdown_attachments/Attachments%2Fspot.png>)",
                note("Crew/Data/Spot.md")
            )
        );
    }

    #[test]
    fn a_label_cannot_break_out_of_its_link() {
        let v = vault();
        let out = rewrite("[[Spot|a ]b[c]]", "Captain's log.md", &v).text;
        assert_eq!(out, "[[Spot|a ]b[c]]", "a `[` inside is not a wiki link");
        let out = rewrite("[[Spot|*bold* ]x]]", "Captain's log.md", &v).text;
        assert!(out.starts_with("[\\*bold\\* \\]x]("), "{out}");
    }

    /// A link names a heading by the id its line gives it or by its text,
    /// and a block link (`#^id`) by its id, so each finds the heading's
    /// row whatever its text; a note that gives itself an `id:` is named
    /// by it.
    #[test]
    fn a_link_finds_a_heading_and_a_note_by_their_ids() {
        let core = "---\nid: warp-core\n---\n## Containment breach {#breach}\n";
        let v = vault().with_ids([(
            "Bridge/Warp core.md".to_string(),
            crate::render::ids::of_note(core),
        )]);
        let breach = format!(
            "datalib:node/{}",
            headings::section_id("notes", NoteKey::Id("warp-core"), HeadingKey::Id("breach")).uuid
        );
        let out = rewrite(
            "[[Warp core#Containment breach]] [[Warp core#^breach]] [b](Bridge/Warp%20core.md#breach) [[Warp core]] [[Warp core#^gone]]",
            "Captain's log.md",
            &v,
        )
        .text;
        let note = format!(
            "datalib:node/{}",
            note_id("notes", NoteKey::Id("warp-core")).uuid
        );
        assert_eq!(
            out,
            format!(
                "[Warp core > Containment breach](<{breach}>) [Warp core > ^breach](<{breach}>) [b](<{breach}>) \
                 [Warp core](<{note}>) [Warp core > ^gone](<{note}>)"
            )
        );
    }
}
