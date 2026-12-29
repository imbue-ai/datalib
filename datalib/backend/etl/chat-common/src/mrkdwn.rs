//! The markup Slack's mrkdwn and Google Chat's formatted text share, read
//! into blocks: `*bold*`, `_italic_`, `~strike~`, code, `&gt;` quotes,
//! `<url|label>` links and the `<…>` that name a person or a channel.
//! What such a `<…>` names, and which `:shortcode:` draws an emoji, is
//! each source's own: its [`Dialect`].

use std::sync::LazyLock;

use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_etl_render::html::code_span_parts;
use datalib_html_entities::decode;
use regex::{Captures, Regex};

use crate::marks::{Emphasis, Runs};

/// What one source makes of the `<…>` it names things with, and of the
/// emoji shortcodes in its text.
pub trait Dialect {
    /// What the `<…>` whose inside is `inner` names, or `None` for a link
    /// or anything else the source does not name with it.
    fn named(&self, inner: &str) -> Option<Vec<Inline>>;
    /// What to call someone named by `handle` alone inside code, which
    /// holds no chip.
    fn called(&self, handle: &str) -> String {
        handle.to_string()
    }
    /// What a run of text outside code shows, its entities decoded.
    fn text(&self, text: &str) -> Vec<Inline>;
}

/// The inside of each `<…>` in `text`, in order.
pub fn constructs(text: &str) -> impl Iterator<Item = &str> {
    CONSTRUCT
        .captures_iter(text)
        .filter_map(|caps| caps.get(1).map(|m| m.as_str()))
}

/// `text` with each `<…>` for which `with` gives a replacement replaced,
/// by what is between its brackets.
pub fn replace_constructs(text: &str, mut with: impl FnMut(&str) -> Option<String>) -> String {
    CONSTRUCT
        .replace_all(text, |caps: &Captures<'_>| {
            with(&caps[1]).unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned()
}

/// Whether the `<…>` whose inside is `inner` is a link: `<url>` or
/// `<url|label>`, to a web or mail address.
pub fn is_link(inner: &str) -> bool {
    LINK.is_match(inner)
}

/// Plain text as the markup writes it, escaping the three characters
/// Slack's Formatting reference names; every other `&` it writes is
/// `&amp;`, so `datalib_html_entities::decode` reads it back exactly.
pub fn encode(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

static CONSTRUCT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<([^<>]*)>").unwrap());
static LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^((?:https?|mailto):[^|>\s]+)(?:\|(.*))?$").unwrap());

/// Rust's `regex` has no look-around, so the character before a marker and
/// the one after it are matched too, outside the group that is drawn.
static EMPHASIS: LazyLock<[Emphasis; 3]> = LazyLock::new(|| {
    let marked = |m: &str| {
        let inside = format!(r"(?P<in>[^\s{m}](?:[^\n]*?[^\s{m}])?)");
        let whole = format!(r"(?:^|[^\w{m}])(?P<m>{m}{inside}{m})(?:[^\w{m}]|$)");
        Regex::new(&whole).unwrap()
    };
    [
        (marked(r"\*"), Inline::Strong),
        (marked("_"), Inline::Em),
        (marked("~"), |text| blocks::tagged("s", text)),
    ]
});

/// What `text` in the markup says. Markdown's own syntax in it is text,
/// since the source shows it as typed.
pub fn read(text: &str, dialect: &dyn Dialect) -> Vec<Block> {
    let mut reader = Reader {
        dialect,
        runs: Runs::default(),
    };
    let text = reader.constructs(&Runs::clean(text));
    let mut out = Vec::new();
    let mut run = String::new();
    for (part, is_code) in code_span_parts(&text) {
        let Some(body) = is_code.then(|| block_body(part)).flatten() else {
            run.push_str(part);
            continue;
        };
        reader.paragraphs(&std::mem::take(&mut run), &mut out);
        let body = body.strip_prefix('\n').unwrap_or(body);
        out.push(Block::Code {
            lang: String::new(),
            text: reader.code(body.strip_suffix('\n').unwrap_or(body)),
        });
    }
    reader.paragraphs(&run, &mut out);
    out
}

/// The content of a ``` block, if `part` is one.
fn block_body(part: &str) -> Option<&str> {
    part.strip_prefix("```")?
        .strip_suffix("```")
        .filter(|code| !code.starts_with('`') && !code.ends_with('`'))
}

struct Reader<'a> {
    dialect: &'a dyn Dialect,
    runs: Runs,
}

impl Reader<'_> {
    fn constructs(&mut self, text: &str) -> String {
        CONSTRUCT
            .replace_all(text, |caps: &Captures<'_>| {
                let runs = self.construct(&caps[1]);
                runs.into_iter()
                    .map(|r| self.runs.hold(r))
                    .collect::<String>()
            })
            .into_owned()
    }

    /// A `<…>`: what the source names with it, a link, or else its label,
    /// as `<!date^…|2:00 PM>` has one.
    fn construct(&self, inner: &str) -> Vec<Inline> {
        if let Some(named) = self.dialect.named(inner) {
            return named;
        }
        let Some(caps) = LINK.captures(inner) else {
            let label = inner.rsplit_once('|').map(|(_, label)| label.to_string());
            return vec![blocks::text(decode(
                &label.unwrap_or_else(|| format!("<{inner}>")),
            ))];
        };
        let url = decode(&caps[1]);
        vec![match caps.get(2).map(|m| m.as_str()) {
            Some(label) if !label.is_empty() && label != &caps[1] => {
                let label = label.replace(['\r', '\n'], " ");
                blocks::link(&url, self.dialect.text(&decode(&label)))
            }
            _ => blocks::url(&url),
        }]
    }

    /// Code as it shows: a name is the name it shows, a link its URL, an
    /// entity the character it stands for.
    fn code(&self, code: &str) -> String {
        self.runs.put_back(&decode(code), |run| match run {
            Inline::Link { href, .. } => href.clone(),
            Inline::Chip {
                shown: None,
                handle,
            } => self.dialect.called(handle),
            run => blocks::words(&[Block::Para(vec![run.clone()])]).text,
        })
    }

    /// `text`, which holds no ``` block, a paragraph at a time: inline
    /// code, as in markdown, never crosses a blank line. The lines one
    /// after another that open with a `>` are one quote.
    fn paragraphs(&mut self, text: &str, out: &mut Vec<Block>) {
        let lines: Vec<&str> = text.lines().collect();
        for paragraph in lines.split(|l| l.trim().is_empty()) {
            let held = self.spans(&paragraph.join("\n"));
            let lines: Vec<&str> = held.lines().collect();
            for group in lines.chunk_by(|a, b| quoted(a).is_some() == quoted(b).is_some()) {
                match group.iter().map(|l| quoted(l)).collect::<Option<Vec<_>>>() {
                    Some(inside) => {
                        let parts = inside.split(|l| l.trim().is_empty());
                        let quote: Vec<Block> = parts.filter_map(|p| self.lines(p)).collect();
                        out.extend((!quote.is_empty()).then_some(Block::Quote(quote)));
                    }
                    None => out.extend(self.lines(group)),
                }
            }
        }
    }

    /// Each code span of a paragraph held aside.
    fn spans(&mut self, paragraph: &str) -> String {
        let mut out = String::with_capacity(paragraph.len());
        for (part, is_code) in code_span_parts(paragraph) {
            if !is_code {
                out.push_str(part);
                continue;
            }
            let ticks = part.len() - part.trim_start_matches('`').len();
            let code = self.code(&span_text(&part[ticks..part.len() - ticks]));
            out.push_str(&self.runs.hold(Inline::Code(code)));
        }
        out
    }

    fn lines(&self, lines: &[&str]) -> Option<Block> {
        let typed = |text: &str| self.dialect.text(&decode(text));
        let lines = lines.iter().map(|l| self.runs.line(l, &*EMPHASIS, &typed));
        let line = blocks::joined(lines, Inline::Break);
        (!line.is_empty()).then_some(Block::Para(line))
    }
}

/// What a quoted line says: after the `&gt;` the markup opens it with, or
/// the `>` an app wrote unescaped.
fn quoted(line: &str) -> Option<&str> {
    let inside = line
        .strip_prefix("&gt;")
        .or_else(|| line.strip_prefix('>'))?;
    Some(inside.strip_prefix(' ').unwrap_or(inside))
}

/// What a code span shows of its content: each line end as a space, and
/// one space off each end when both ends have one.
fn span_text(inner: &str) -> String {
    let line = inner.replace("\r\n", " ").replace(['\r', '\n'], " ");
    match line.strip_prefix(' ').and_then(|l| l.strip_suffix(' ')) {
        Some(core) if !line.trim_matches(' ').is_empty() => core.to_string(),
        _ => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::blocks::{draw, words};

    /// A source that names nothing and draws no emoji.
    struct Plain;

    impl Dialect for Plain {
        fn named(&self, _: &str) -> Option<Vec<Inline>> {
            None
        }
        fn text(&self, text: &str) -> Vec<Inline> {
            vec![blocks::text(text)]
        }
    }

    fn md(text: &str) -> String {
        draw(&read(text, &Plain)).trim_end().to_string()
    }

    #[test]
    fn emphasis_links_and_code() {
        assert_eq!(md("*a* _b_ ~c~"), "**a** *b* <s>c</s>");
        assert_eq!(md("*_a_* *b* c*d*e"), "***a*** **b** c\\*d\\*e");
        assert_eq!(
            md("<https://e.test|see> <https://e.test>"),
            "[see](https://e.test) [https://e.test](https://e.test)"
        );
        assert_eq!(
            md("`*a*` and ```\n<https://e.test|b>\n```"),
            "`*a*` and \n\n```\nhttps://e.test\n```"
        );
    }

    #[test]
    fn a_name_with_underscores_is_no_emphasis() {
        assert_eq!(
            words(&read("see snake_case_name", &Plain)).text,
            "see snake_case_name"
        );
        assert_eq!(
            words(&read("_snake_case_ it is", &Plain)).text,
            "snake_case it is"
        );
    }

    /// A typed line break shows, and a blank line parts two paragraphs.
    #[test]
    fn lines_and_quotes() {
        assert_eq!(md("a\nb\n\nc"), "a<br>b\n\nc");
        assert_eq!(
            md("&gt; *a*\n&gt; b\n&gt;\n&gt; c\nd"),
            "> **a**<br>b\n>\n> c\n\nd"
        );
    }

    /// A `<…>` the dialect does not name and that is no link shows its
    /// label, else what was written: never as HTML.
    #[test]
    fn a_construct_no_one_names_shows_its_label() {
        assert_eq!(md("<!date^1^{time}|2:00 PM>"), "2:00 PM");
        assert_eq!(md("<!odd^1>"), "&lt;!odd^1&gt;");
    }
}
