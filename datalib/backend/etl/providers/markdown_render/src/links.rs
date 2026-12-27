//! The links inside a note's text, pointed at what they name in the
//! library: a note or a heading at its node (`datalib:node/<uuid>`), an
//! image at its key in the blob store. What each names is
//! [`Vault::link`](crate::vault::Vault::link)'s to say; which text is a
//! link is said here.

use std::collections::BTreeSet;

use datalib_etl_render::html::{closes_fence, code_span_parts, opens_fence};

use crate::vault::Link;

/// What a link to a target goes to, asked once for each.
type Links<'l> = &'l mut dyn FnMut(&str) -> Option<Link>;

/// What the links in `body` name, as each is written: all that
/// [`rewrite`] may ask for.
pub fn targets(body: &str) -> BTreeSet<String> {
    let mut asked = BTreeSet::new();
    rewrite(body, &mut |target| {
        asked.insert(target.to_string());
        None
    });
    asked
}

/// The note's text with every link that names a note or an image the
/// store holds pointed at it. A link that names neither, or names
/// something outside the folder, is left as written; nothing inside a
/// code block or a code span is touched.
pub fn rewrite(body: &str, links: Links) -> String {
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
                        out.push_str(&rewrite_text(part, links));
                    }
                }
            }
        }
    }
    out
}

/// One run of text with no code in it: `[[…]]` and `![[…]]`, and the
/// destination of `[…](…)` and `![…](…)`.
fn rewrite_text(text: &str, links: Links) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some((done, after)) = wiki_link(rest, links) {
            out.push_str(&done);
            rest = after;
        } else if let Some((done, after)) = inline_destination(rest, links) {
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
fn wiki_link<'t>(text: &'t str, links: Links) -> Option<(String, &'t str)> {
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
    let Link { href, image } = links(target)?;
    let shows = embed && image.is_some();
    // `![[picture.png|300]]` sizes the picture; it does not name it.
    let shown = shown.filter(|s| !(shows && is_size(s)));
    let label = escape_label(&shown.map_or_else(|| shown_target(target), str::to_string));
    let link = if shows {
        format!("![{label}](<{href}>)")
    } else {
        format!("[{label}](<{href}>)")
    };
    Some((link, &text[close + 2..]))
}

/// `](destination` at the start of `text`, with the destination pointed
/// at what it names, and what follows it.
fn inline_destination<'t>(text: &'t str, links: Links) -> Option<(String, &'t str)> {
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
    let Link { href, .. } = links(&decoded)?;
    Some((format!("](<{href}>"), after))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::headings::{section_id, HeadingKey, NoteKey};
    use crate::ids::NoteIds;
    use crate::note::note_id;
    use crate::vault::{note as file, tests::vault, Vault};

    const LOG: &str = "Captain's log.md";
    const CORE: &str = "Bridge/Warp core.md";
    const SPOT: &str = "Crew/Data/Spot.md";

    fn ship(core: &str) -> Vault {
        let images = [
            ("Attachments/spot.png", Some("5907")),
            ("Attachments/earth from orbit.jpg", Some("e4c7")),
        ];
        vault(&[(LOG, ""), (CORE, core), (SPOT, "")], &images)
    }

    fn drawn(text: &str, from: &str) -> String {
        let (ship, own) = (ship(""), file(from, &NoteIds::default()));
        rewrite(text, &mut |target| ship.link(target, &own))
    }

    fn note(path: &str) -> String {
        format!(
            "datalib:node/{}",
            note_id("notes", NoteKey::Path(path)).uuid
        )
    }

    fn heading(note: NoteKey<'_>, heading: HeadingKey<'_>) -> String {
        format!("datalib:node/{}", section_id("notes", note, heading).uuid)
    }

    const PICTURE: &str = "/data/notes/ingest/ref/markdown_attachments/Attachments%2Fspot.png";

    #[test]
    fn wiki_links_and_embeds_become_markdown_links_and_images() {
        let earth =
            "/data/notes/ingest/ref/markdown_attachments/Attachments%2Fearth%20from%20orbit.jpg";
        assert_eq!(
            drawn(
                "See [[Warp core|the core]] and [[Spot]].\n![[spot.png|300]] ![[earth from orbit.jpg]]",
                LOG
            ),
            format!(
                "See [the core](<{}>) and [Spot](<{}>).\n![spot.png](<{PICTURE}>) ![earth from orbit.jpg](<{earth}>)",
                note(CORE),
                note(SPOT),
            )
        );
    }

    #[test]
    fn a_relative_destination_is_pointed_at_what_it_names() {
        assert_eq!(
            drawn(
                "[core](../../Bridge/Warp%20core.md \"title\") ![Spot](<../../Attachments/spot.png>)",
                SPOT
            ),
            format!("[core](<{}> \"title\") ![Spot](<{PICTURE}>)", note(CORE))
        );
    }

    #[test]
    fn what_names_nothing_held_or_sits_in_code_is_left_as_written() {
        let text = "[[Deneb IV]] [web](https://example.com/Spot.md) [q](?a=1) [here](#) \
                    [gone](Gone.md) [[Gone#Heading]] `[[Spot]]`\n```\n[[Spot]]\n```\n~~~~\n![x](../spot.png)\n~~~~";
        assert_eq!(drawn(text, LOG), text);
        let asked = targets(text);
        let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
        assert_eq!(asked, ["#", "Deneb IV", "Gone#Heading", "Gone.md"]);
    }

    #[test]
    fn a_link_to_a_heading_goes_to_its_section() {
        let text = |path, key| heading(NoteKey::Path(path), HeadingKey::Text { key, nth: 1 });
        let breach = text(CORE, "containmentbreach");
        let team = text(SPOT, "awayteam");
        assert_eq!(
            drawn(
                "[[Warp core#Containment breach]] [[Warp core#Engines#Containment breach|the breach]] \
                 [[#Away team]] [breach](../../Bridge/Warp%20core.md#containment-breach) [team](#away-team)",
                SPOT
            ),
            format!(
                "[Warp core > Containment breach](<{breach}>) [the breach](<{breach}>) \
                 [Away team](<{team}>) [breach](<{breach}>) [team](<{team}>)"
            )
        );
    }

    #[test]
    fn a_link_to_a_block_or_an_image_heading_goes_to_the_file() {
        assert_eq!(
            drawn("[[Spot#^b1c2]] ![x](spot.png#top)", LOG),
            format!("[Spot > ^b1c2](<{}>) ![x](<{PICTURE}>)", note(SPOT))
        );
    }

    #[test]
    fn a_label_cannot_break_out_of_its_link() {
        let not_one = "[[Spot|a ]b[c]]";
        assert_eq!(drawn(not_one, LOG), not_one, "a `[` inside is no wiki link");
        let out = drawn("[[Spot|*bold* ]x]]", LOG);
        assert!(out.starts_with("[\\*bold\\* \\]x]("), "{out}");
    }

    /// A link names a heading by the id its line gives it or by its text,
    /// and a block link (`#^id`) by its id, so each finds the heading's
    /// row whatever its text; a note that gives itself an `id:` is named
    /// by it.
    #[test]
    fn a_link_finds_a_heading_and_a_note_by_their_ids() {
        let ship = ship("---\nid: warp-core\n---\n## Containment breach {#breach}\n");
        let own = file(LOG, &NoteIds::default());
        let out = rewrite(
            "[[Warp core#Containment breach]] [[Warp core#^breach]] [b](Bridge/Warp%20core.md#breach) [[Warp core]] [[Warp core#^gone]]",
            &mut |target| ship.link(target, &own),
        );
        let core = NoteKey::Id("warp-core");
        let breach = heading(core, HeadingKey::Id("breach"));
        let note = format!("datalib:node/{}", note_id("notes", core).uuid);
        assert_eq!(
            out,
            format!(
                "[Warp core > Containment breach](<{breach}>) [Warp core > ^breach](<{breach}>) [b](<{breach}>) \
                 [Warp core](<{note}>) [Warp core > ^gone](<{note}>)"
            )
        );
    }
}
