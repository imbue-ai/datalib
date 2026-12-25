//! An email's text as blocks: its HTML as markdown, its plain text as
//! typed, and the reply history it quotes folded.

use std::collections::HashMap;

use datalib_blob_store::ref_address;
use datalib_etl::remote_media::{self, Text};
use datalib_etl_email::ingest::schema_raw::REMOTE_MEDIA;
use datalib_etl_render::blocks::{self, Block};
use datalib_etl_render::html::{code_span_parts, md_code_block};
use datalib_etl_render::words::of_markdown;
use datalib_schema::problems::Problem;

use crate::eml::{BodyPart, Eml};
use crate::padding::without_padding;

// Quoted-text folding (the Gmail-style trimmed-quote view)

/// One text part of a body: as its sender typed it, or the markdown its
/// HTML became.
pub enum Said {
    Typed(String),
    Markdown(String),
}

impl Said {
    pub fn written(&self) -> &str {
        match self {
            Said::Typed(s) | Said::Markdown(s) => s,
        }
    }

    /// Cut in two at the byte `at`.
    fn split(self, at: usize) -> (Self, Self) {
        let halves = |s: String| (s[..at].to_string(), s[at..].to_string());
        match self {
            Said::Typed(s) => {
                let (before, after) = halves(s);
                (Said::Typed(before), Said::Typed(after))
            }
            Said::Markdown(s) => {
                let (before, after) = halves(s);
                (Said::Markdown(before), Said::Markdown(after))
            }
        }
    }

    pub fn blocks(&self) -> Vec<Block> {
        match self {
            Said::Typed(text) => typed(text, 0),
            Said::Markdown(md) => blocks::markdown(md),
        }
    }
}

/// A `text/plain` body, the lines a `>` marks as blocks of the quote they
/// are. Marks deeper than anyone reads are left as typed.
fn typed(text: &str, depth: usize) -> Vec<Block> {
    const MAX_DEPTH: usize = 16;
    let lines: Vec<&str> = text.lines().collect();
    let marked = |line: &str| depth < MAX_DEPTH && line.starts_with('>');
    let mut out = Vec::new();
    for run in lines.chunk_by(|a, b| marked(a) == marked(b)) {
        if !marked(run[0]) {
            out.extend(blocks::typed(&run.join("\n")));
            continue;
        }
        let inside = run.iter().map(|line| {
            let inside = &line[1..];
            inside.strip_prefix(' ').unwrap_or(inside)
        });
        let inside = typed(&inside.collect::<Vec<_>>().join("\n"), depth + 1);
        out.extend((!inside.is_empty()).then_some(Block::Quote(inside)));
    }
    out
}

/// What an email says: its HTML where it holds a real `text/html` part,
/// else its plain text. `linked` is where each part its HTML links by
/// Content-ID is found.
pub fn said(
    eml: &Eml,
    linked: &HashMap<&str, String>,
    files_in: &str,
    problems: &mut Vec<Problem>,
) -> Vec<Said> {
    let is_html = |p: &BodyPart| matches!(p, BodyPart::Html(_));
    if eml.html_body.iter().any(is_html) {
        let said = body_list(&eml.html_body, linked, files_in, problems);
        if !said.is_empty() {
            return said;
        }
    }
    body_list(&eml.text_body, linked, files_in, problems)
}

/// Each part by its own kind: HTML as markdown through htmd, after its
/// `cid:` srcs point at the parts' addresses and its remote images at
/// their keys, plain text as typed; either without its preheader padding.
/// An HTML part nested too deep to convert is reported and left out, so
/// the email falls back to its plain text, if it has any.
fn body_list(
    parts: &[BodyPart],
    linked: &HashMap<&str, String>,
    files_in: &str,
    problems: &mut Vec<Problem>,
) -> Vec<Said> {
    parts
        .iter()
        .map(|part| match part {
            BodyPart::Html(html) => {
                let html =
                    remote_media::rewrite(Text::Html, &rewrite_cid_srcs(html, linked), |url| {
                        Some(ref_address(files_in, REMOTE_MEDIA, url))
                    });
                match html_markdown(&html) {
                    Ok(md) => Said::Markdown(without_padding(&md)),
                    Err(too_deep) => {
                        problems.push(Problem::lossy_explained(
                            datalib_etl_chat_common::html::RULE,
                            Some("text/html".to_string()),
                            &too_deep.to_string(),
                        ));
                        Said::Markdown(String::new())
                    }
                }
            }
            BodyPart::Plain(text) => Said::Typed(without_padding(&text.replace("\r\n", "\n"))),
        })
        .filter(|part| !part.written().trim().is_empty())
        .collect()
}

/// `body` cut where the reply history it quotes begins, to be folded.
/// Conservative: only at a recognizable quote marker, and never where
/// nothing would be left before it (don't hide the whole message).
pub fn split_quoted(mut body: Vec<Said>) -> (Vec<Said>, Vec<Said>) {
    let attributed = |part: &Said| line_start(part.written(), is_attribution);
    let found = body
        .iter()
        .enumerate()
        .find_map(|(n, part)| Some((n, attributed(part)?)))
        .or_else(|| {
            let last = body.len().checked_sub(1)?;
            Some((last, trailing_quote(body[last].written())?))
        });
    let blank = |s: &str| s.trim().is_empty();
    let Some((n, at)) = found.filter(|&(n, at)| {
        !blank(&body[n].written()[..at]) || body[..n].iter().any(|p| !blank(p.written()))
    }) else {
        return (body, Vec::new());
    };
    let mut quoted = body.split_off(n);
    let (before, after) = quoted.remove(0).split(at);
    body.push(before);
    quoted.insert(0, after);
    (body, quoted)
}

fn is_attribution(line: &str) -> bool {
    let l = line.trim();
    (l.starts_with("On ") && l.ends_with("wrote:"))
        || (l.starts_with("Le ") && l.ends_with("a écrit :"))
        || l.contains("-----Original Message-----")
        || l.starts_with("> On ") && l.ends_with("wrote:")
}

/// Where the first line `is` true of starts.
fn line_start(text: &str, is: impl Fn(&str) -> bool) -> Option<usize> {
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if is(line) {
            return Some(at);
        }
        at += line.len();
    }
    None
}

/// Where the quoted lines `text` ends with start, when there is more than
/// one of them.
fn trailing_quote(text: &str) -> Option<usize> {
    let is_quote = |line: &str| line.trim_start().starts_with('>');
    let mut end = text.len();
    let mut start = None;
    let mut quoted_lines = 0;
    for line in text.split_inclusive('\n').rev() {
        end -= line.len();
        if is_quote(line) {
            start = Some(end);
            quoted_lines += 1;
        } else if !line.trim().is_empty() {
            break;
        }
    }
    start.filter(|_| quoted_lines >= 2)
}

/// The reply history a message quotes, folded under the line it opens
/// with: who wrote what it quotes.
pub fn folded(quoted: &[Said]) -> Option<Block> {
    let first = quoted.first()?;
    let line = first.written().lines().next().unwrap_or("").trim();
    let line = line.trim_start_matches('>').trim();
    let summary = match first {
        Said::Typed(_) => line.to_string(),
        Said::Markdown(_) => of_markdown(line).text,
    };
    let summary = summary.split_whitespace().collect::<Vec<_>>().join(" ");
    let summary = match summary.len() {
        1..=120 => summary,
        _ => "Quoted text".to_string(),
    };
    let inside = quoted.iter().flat_map(Said::blocks).collect();
    Some(blocks::fold(vec![blocks::text(summary)], inside))
}

/// An HTML body as markdown, its text reading as the sender wrote it.
/// Three of htmd's outputs need help: a link around blocks (see
/// [`link_on_one_line`]); a `<pre>` with no `<code>` comes out
/// as its decoded text, so a `&lt;div&gt;` in it became a tag, and text
/// holding `&amp;lt;` comes out as `&lt;`, which markdown reads as `<`.
pub fn html_markdown(html: &str) -> Result<String, datalib_etl_chat_common::html::TooDeep> {
    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec!["script", "style", "head"])
        .add_handler(vec!["pre"], pre_as_code_block)
        .add_handler(vec!["a"], link_on_one_line)
        .build();
    let md = datalib_etl_chat_common::html::markdown(&converter, html)?;
    Ok(entity_ampersands_escaped(&md))
}

thread_local! {
    /// Whether the `<a>` being walked has written a link inside it.
    static LINK_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A mail's button is often a table or paragraphs inside an `<a>`, some
/// inside a tracking `<a>` too. htmd writes such a link across several
/// lines, and markdown ends a link's text at a blank line, so the page
/// showed the brackets and both addresses. A link around another link
/// gives way to it; a link around blocks is written on one line.
fn link_on_one_line(
    handlers: &dyn htmd::element_handler::Handlers,
    element: htmd::Element,
) -> Option<htmd::element_handler::HandlerResult> {
    let is_link = element.attrs.iter().any(|a| &*a.name.local == "href");
    let outer = LINK_INSIDE.replace(false);
    let children = handlers.walk_children(element.node);
    let wraps_a_link = LINK_INSIDE.get();
    LINK_INSIDE.set(outer || wraps_a_link || is_link);
    if wraps_a_link {
        return Some(children);
    }
    let mut link = handlers.fallback(element)?;
    let body = link.content.trim();
    if body.contains('\n') {
        let start = link.content.len() - link.content.trim_start().len();
        let on_one_line = newline_runs_as_spaces(body);
        link.content = format!(
            "{}{on_one_line}{}",
            &link.content[..start],
            &link.content[start + body.len()..]
        );
    }
    Some(link)
}

/// Each run of whitespace holding a line break as one space.
fn newline_runs_as_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars() {
        if c.is_whitespace() {
            run.push(c);
            continue;
        }
        if run.contains('\n') {
            out.push(' ');
        } else {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    out.push_str(&run);
    out
}

/// A `<pre>` as a code block. One holding a `<code>` already comes out
/// fenced; one without is fenced here. htmd's one escape inside, a `\`
/// before a leading backtick or tilde, is taken off: a code block would
/// show it.
fn pre_as_code_block(
    handlers: &dyn htmd::element_handler::Handlers,
    element: htmd::Element,
) -> Option<htmd::element_handler::HandlerResult> {
    let inner = handlers.walk_children(element.node).content;
    let inner = inner.trim_matches('\n');
    if inner.starts_with("```") || inner.starts_with("~~~") {
        return Some(format!("\n\n{inner}\n\n").into());
    }
    let text = inner
        .strip_prefix('\\')
        .filter(|t| t.starts_with(['`', '~']))
        .unwrap_or(inner);
    Some(format!("\n\n{}\n\n", md_code_block("", text)).into())
}

/// htmd writes no character reference of its own, so one in its output
/// outside code is text the sender wrote (`&amp;lt;` in the HTML). Its
/// `&` is escaped, or markdown would read the reference as the character.
fn entity_ampersands_escaped(md: &str) -> String {
    let mut out = String::with_capacity(md.len());
    let mut fence: Option<(char, usize)> = None;
    for line in md.split_inclusive('\n') {
        let trimmed = line.trim();
        let marker = ['`', '~']
            .into_iter()
            .map(|c| (c, trimmed.chars().take_while(|&x| x == c).count()))
            .find(|&(_, n)| n >= 3);
        match (fence, marker) {
            (Some((c, n)), Some((m, k))) if m == c && k >= n && trimmed.len() == k => {
                fence = None;
                out.push_str(line);
            }
            (Some(_), _) => out.push_str(line),
            (None, Some(open)) => {
                fence = Some(open);
                out.push_str(line);
            }
            (None, None) => {
                for (part, is_code) in code_span_parts(line) {
                    if is_code {
                        out.push_str(part);
                    } else {
                        push_entity_ampersands_escaped(&mut out, part);
                    }
                }
            }
        }
    }
    out
}

fn push_entity_ampersands_escaped(out: &mut String, text: &str) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let name_len = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '#'))
            .unwrap_or(after.len());
        let is_reference = name_len > 0 && after[name_len..].starts_with(';');
        out.push_str(if is_reference { "&amp;" } else { "&" });
        rest = after;
    }
    out.push_str(rest);
}

fn rewrite_cid_srcs(html: &str, linked: &HashMap<&str, String>) -> String {
    if linked.is_empty() {
        return html.to_string();
    }
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < html.len() {
        let Some(rel) = lower[i..].find("cid:") else {
            out.push_str(&html[i..]);
            break;
        };
        let pos = i + rel;
        let prev_char = html[..pos].chars().last();
        if !matches!(prev_char, Some('"') | Some('\'')) {
            out.push_str(&html[i..pos + 4]);
            i = pos + 4;
            continue;
        }
        let quote = prev_char.unwrap();
        let after = &html[pos + 4..];
        let Some(end_rel) = after.find(quote) else {
            out.push_str(&html[i..]);
            break;
        };
        let cid = &after[..end_rel];
        out.push_str(&html[i..pos]);
        if let Some(path) = linked.get(cid) {
            out.push_str(path);
        } else {
            out.push_str("cid:");
            out.push_str(cid);
        }
        i = pos + 4 + end_rel;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_schema::problems::Reason;

    fn drawn(said: &[Said]) -> String {
        let blocks: Vec<Block> = said.iter().flat_map(Said::blocks).collect();
        blocks::draw(&blocks).trim_end().to_string()
    }

    fn markdown_of(html: &str) -> String {
        html_markdown(html).expect("nested within the limit")
    }

    fn fold(quoted: &[Said]) -> String {
        blocks::draw(&Vec::from_iter(folded(quoted)))
    }

    /// The page holds a remote image back until it is held only when its
    /// edge's name says it is a third party's.
    #[test]
    fn a_remote_image_is_keyed_under_a_third_partys_edge() {
        assert!(REMOTE_MEDIA.ends_with(datalib_blob_store::REMOTE_EDGE_SUFFIX));
    }

    /// A `text/plain` email is what the sender typed: a `<b>` in it is
    /// those three characters, not bold, and a URL in it is still a link.
    #[test]
    fn a_plain_text_body_reads_as_typed() {
        let typed = "<script>x</script> & co\n\
                     # not a heading\n\
                     see https://e.invalid/log?a=1&b=2.\n\
                     \n\
                     On Tue, Apr 14, Data <data@enterprise.invalid> wrote:\n\
                     > The warp core is at <99.7%>.\n\
                     > Proceed?";
        assert_eq!(
            drawn(&[Said::Typed(typed.to_string())]),
            "&lt;script&gt;x&lt;/script&gt; &amp; co\n\
             \\# not a heading\n\
             see <https://e.invalid/log?a=1&b=2>.\n\
             \n\
             On Tue, Apr 14, Data &lt;data@enterprise.invalid&gt; wrote:\n\
             \n\
             > The warp core is at &lt;99.7%&gt;.\n\
             > Proceed?"
        );
        let (fresh, quoted) = split_quoted(vec![Said::Typed(typed.to_string())]);
        assert!(
            drawn(&fresh).ends_with("see <https://e.invalid/log?a=1&b=2>."),
            "the reply history still folds"
        );
        assert!(
            drawn(&quoted).contains("> The warp core is at &lt;99.7%&gt;."),
            "{}",
            drawn(&quoted)
        );
    }

    #[test]
    fn split_quoted_folds_attribution_and_keeps_fresh() {
        let body = "Sounds good, let's do it.\n\nOn Tue, Apr 14, Data wrote:\n> The warp core is at 99.7%.\n> Proceed?";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(drawn(&fresh), "Sounds good, let's do it.");
        assert_eq!(
            fold(&quoted),
            "<details>\n\n<summary>On Tue, Apr 14, Data wrote:</summary>\n\n\
             On Tue, Apr 14, Data wrote:\n\n\
             > The warp core is at 99.7%.\n> Proceed?\n\n</details>\n\n"
        );
    }

    /// The attribution line becomes the fold's `<summary>`, raw HTML: a
    /// tag in it hid everything after it on the page. It shows as the
    /// text it reads as, less the tag.
    #[test]
    fn a_tag_in_the_attribution_line_shows_as_typed() {
        let body = "ok\n\nOn Tue, \\*Q\\* <div style=\"display:none\"> wrote:\n> a\n> b";
        let (_, quoted) = split_quoted(vec![Said::Markdown(body.to_string())]);
        assert!(
            fold(&quoted).starts_with("<details>\n\n<summary>On Tue, *Q* wrote:</summary>"),
            "{}",
            fold(&quoted)
        );
        let typed = "ok\n\nOn Tue, Data <data@e.invalid> wrote:\n> a\n> b";
        let (_, quoted) = split_quoted(vec![Said::Typed(typed.to_string())]);
        assert!(fold(&quoted).starts_with(
            "<details>\n\n<summary>On Tue, Data &lt;data@e.invalid&gt; wrote:</summary>"
        ));
    }

    /// htmd wrote a `<pre>` without a `<code>` as its decoded text, so an
    /// escaped tag in it became a tag, and `&amp;lt;` as `&lt;`, which the
    /// page shows as `<`.
    #[test]
    fn an_html_body_reads_as_the_sender_wrote_it() {
        assert_eq!(
            markdown_of(
                "<p>Hi</p><a href=\"https://risa.tourism/t?u=1\"><table><tr><td><a href=\"https://risa.tourism/follow\"><p>Risa</p><p>Follow</p></a></td></tr></table></a><p>Bye</p>"
            ),
            "Hi\n\n[Risa Follow](https://risa.tourism/follow)\n\nBye",
            "a button: a tracking link around a link around paragraphs"
        );
        assert_eq!(
            markdown_of(
                "<p>See <a href=\"https://e.invalid/a\" title=\"A\">the  <b>log</b></a>.</p>"
            ),
            "See [the **log**](https://e.invalid/a \"A\").",
            "a link on one line is htmd's"
        );
        assert_eq!(
            markdown_of("<a name=\"top\"><p>Top</p></a>"),
            "Top",
            "an anchor with no href is its text"
        );
        assert_eq!(
            markdown_of(
                "<p>The console printed:</p><pre>&lt;div style=&quot;display:none&quot;&gt;phaser&lt;/div&gt;</pre>"
            ),
            "The console printed:\n\n```\n<div style=\"display:none\">phaser</div>\n```"
        );
        assert_eq!(
            markdown_of("<pre><code class=\"language-rust\">a &lt; b</code></pre>"),
            "```rust\na < b\n```"
        );
        assert_eq!(
            markdown_of("<p>Type &amp;lt; or &amp;#60; for it. Tea &amp; biscuits.</p>"),
            "Type &amp;lt; or &amp;#60; for it. Tea & biscuits."
        );
        assert_eq!(
            markdown_of("<p><code>&amp;lt;</code></p>"),
            "`&lt;`",
            "code keeps its text"
        );
    }

    /// One email whose HTML nested a few thousand `<div>`s overflowed the
    /// stack inside htmd, which aborted every render of its source.
    #[test]
    fn an_html_body_nested_too_deep_falls_back_to_its_plain_text_and_says_so() {
        let html = format!("{}Hailing{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
        let eml = format!(
            "From: q@continuum.invalid\r\n\
             To: picard@enterprise.invalid\r\n\
             Subject: Hello\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\nHailing frequencies open.\r\n\
             --b\r\nContent-Type: text/html\r\n\r\n{html}\r\n\
             --b--\r\n"
        );
        let parsed = Eml::parse(eml.as_bytes());
        let mut problems = Vec::new();
        let said = said(&parsed, &HashMap::new(), "mail/ingest", &mut problems);
        assert_eq!(drawn(&said), "Hailing frequencies open.");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].reason, Reason::DeliberateLoss);
        assert_eq!(
            problems[0].rule.as_deref(),
            Some(datalib_etl_chat_common::html::RULE)
        );
        assert_eq!(problems[0].field.as_deref(), Some("text/html"));
    }

    #[test]
    fn split_quoted_no_marker_leaves_body_whole() {
        let body = "Just a plain message with no quoting.";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(fresh.iter().map(Said::written).collect::<String>(), body);
        assert!(quoted.is_empty());
    }

    #[test]
    fn split_quoted_all_quoted_is_not_hidden() {
        let body = "On Mon, X wrote:\n> everything is quoted";
        let (fresh, quoted) = split_quoted(vec![Said::Typed(body.to_string())]);
        assert_eq!(fresh.iter().map(Said::written).collect::<String>(), body);
        assert!(quoted.is_empty());
    }
}
