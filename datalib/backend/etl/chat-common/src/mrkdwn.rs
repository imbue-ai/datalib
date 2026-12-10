//! The markup Slack's mrkdwn and Google Chat's formatted text share, to
//! CommonMark: `*bold*`, `_italic_`, `~strike~`, code, `&gt;` quotes,
//! `<url|label>` links and the `<…>` that name a person or a channel.
//! What such a `<…>` names, and which `:shortcode:` draws an emoji, is
//! each source's own: its [`Dialect`].

use std::sync::LazyLock;

use datalib_etl_render::html::{
    code_span_parts, escape_md_syntax, md_code_block, md_code_span, md_link_dest,
};
use datalib_html_entities::decode;
use regex::{Captures, Regex};

/// What one source makes of the `<…>` it names things with, and of the
/// emoji shortcodes in its text.
pub trait Dialect {
    /// What the `<…>` whose inside is `inner` names, or `None` for a link
    /// or anything else the source does not name with it.
    fn named(&self, inner: &str) -> Option<Named>;
    /// Markdown `text` with each emoji shortcode the source draws drawn.
    fn emojize(&self, text: &str) -> String;
}

/// A person, a channel or a group a `<…>` names, as it shows: markdown in
/// running text, plain text in code.
pub struct Named {
    pub markdown: String,
    pub text: String,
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
// Bold/strike use look-around-style boundary checks but Rust's `regex`
// crate has no look-around. We compensate by including the boundary
// char in the match and re-emitting it.
static BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\w*])\*([^\s*][^*\n]*?[^\s*]|[^\s*])\*([^\w*]|$)").unwrap());
static STRIKE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\w~])~([^\s~][^~\n]*?[^\s~]|[^\s~])~([^\w~]|$)").unwrap());

/// `text` in the markup, as CommonMark.
///
/// Markdown's own syntax in what someone typed — a `[x](url)`, a `# `,
/// a `|` — is escaped, since the source shows it as typed. Code is
/// written as markdown where it is found, and it and each name stand in
/// as a placeholder until the end, so none of the passes that read the
/// markup can read into them.
pub fn to_commonmark(text: &str, dialect: &dyn Dialect) -> String {
    let text = text.replace([HELD_OPEN, HELD_CLOSE, CONSTRUCT_OPEN, CONSTRUCT_CLOSE], "");
    let mut held: Vec<String> = Vec::new();
    let mut out = String::with_capacity(text.len() + 8);
    for piece in code_and_text(&text) {
        let code = match piece {
            Piece::Text(typed) => {
                let starts_line = out.is_empty() || out.ends_with('\n');
                out.push_str(&escape_typed_markdown(&typed, starts_line));
                continue;
            }
            Piece::Block(body) => md_code_block("", &code_text(&body, dialect)),
            Piece::Span(inner) => md_code_span(&code_text(&span_text(&inner), dialect)),
        };
        held.push(code);
        out.push_str(&held_mark(held.len() - 1));
    }

    out = CONSTRUCT
        .replace_all(&out, |caps: &Captures<'_>| match dialect.named(&caps[1]) {
            Some(named) => {
                held.push(named.markdown);
                held_mark(held.len() - 1)
            }
            None => link(&caps[1]).unwrap_or_else(|| caps[0].to_string()),
        })
        .into_owned();

    out = BOLD
        .replace_all(&out, |caps: &Captures<'_>| {
            format!("{}**{}**{}", &caps[1], &caps[2], &caps[3])
        })
        .into_owned();

    out = STRIKE
        .replace_all(&out, |caps: &Captures<'_>| {
            format!("{}~~{}~~{}", &caps[1], &caps[2], &caps[3])
        })
        .into_owned();

    out = terminate_blockquotes(&quote_marks(&out));
    out = dialect.emojize(&out);
    HELD.replace_all(&out, |caps: &Captures<'_>| {
        caps[1]
            .parse::<usize>()
            .ok()
            .and_then(|n| held.get(n).cloned())
            .unwrap_or_default()
    })
    .into_owned()
}

/// A `<url>` or `<url|label>` as a markdown link; `None` for any other
/// `<…>`.
fn link(inner: &str) -> Option<String> {
    let caps = LINK.captures(inner)?;
    let url = decode(&caps[1]);
    Some(match caps.get(2).map(|m| m.as_str()) {
        Some(label) if !label.is_empty() && label != &caps[1] => format!(
            "[{}]({})",
            escape_backticks(&escape_md_syntax(&label.replace(['\r', '\n'], " "), false)),
            md_link_dest(&url)
        ),
        _ => format!(
            "<{}>",
            url.replace('<', "%3C")
                .replace('>', "%3E")
                .replace('`', "%60")
        ),
    })
}

/// Brackets the index of markdown held aside until the end: code, or a
/// name. Private-use characters, which are taken out of the text first.
const HELD_OPEN: char = '\u{E000}';
const HELD_CLOSE: char = '\u{E001}';
static HELD: LazyLock<Regex> = LazyLock::new(|| Regex::new("\u{E000}([0-9]+)\u{E001}").unwrap());

fn held_mark(n: usize) -> String {
    format!("{HELD_OPEN}{n}{HELD_CLOSE}")
}

/// A piece of the text: what someone typed, or the code in it.
enum Piece {
    Text(String),
    /// A ``` block's content.
    Block(String),
    /// Inline code's content, between its backticks.
    Span(String),
}

/// `text` cut into its code and the text around it. A ``` block may
/// hold blank lines; inline code, as in markdown, never crosses one.
/// The markup lets a block start and end mid-line, and a fence needs
/// lines of its own, so the text beside a block is moved off its lines.
/// A `<…>` stays whole in one piece: a mention's label may hold a
/// backtick, which must not open code that cuts the mention in two.
fn code_and_text(text: &str) -> Vec<Piece> {
    let masked = Masked::new(text);
    let mut pieces = Vec::new();
    let mut run = String::new();
    let mut after_block = false;
    for (part, is_code) in code_span_parts(&masked.text) {
        let Some(body) = is_code.then(|| block_body(part)).flatten() else {
            if after_block && !part.starts_with('\n') {
                run.push('\n');
                run.push_str(part.trim_start_matches([' ', '\t']));
            } else {
                run.push_str(part);
            }
            after_block = false;
            continue;
        };
        run.truncate(run.trim_end_matches([' ', '\t']).len());
        if (!run.is_empty() || !pieces.is_empty()) && !run.ends_with('\n') {
            run.push('\n');
        }
        cut_spans(&run, &masked, &mut pieces);
        run.clear();
        let body = body.strip_prefix('\n').unwrap_or(body);
        let body = body.strip_suffix('\n').unwrap_or(body);
        pieces.push(Piece::Block(masked.unmask(body)));
        after_block = true;
    }
    cut_spans(&run, &masked, &mut pieces);
    pieces
}

/// The content of a ``` block, if `part` is one.
fn block_body(part: &str) -> Option<&str> {
    part.strip_prefix("```")?
        .strip_suffix("```")
        .filter(|code| !code.starts_with('`') && !code.ends_with('`'))
}

/// The inline code in `run`, found a paragraph at a time.
fn cut_spans(run: &str, masked: &Masked, pieces: &mut Vec<Piece>) {
    let mut paragraph = 0;
    let mut at = 0;
    for line in run.split_inclusive('\n') {
        let next = at + line.len();
        if is_blank(line) {
            cut_paragraph(&run[paragraph..at], masked, pieces);
            push_text(pieces, masked.unmask(line));
            paragraph = next;
        }
        at = next;
    }
    cut_paragraph(&run[paragraph..], masked, pieces);
}

/// A blank line, to markdown: spaces and tabs at most.
fn is_blank(line: &str) -> bool {
    line.trim_end_matches(['\n', '\r'])
        .trim_matches([' ', '\t'])
        .is_empty()
}

fn cut_paragraph(paragraph: &str, masked: &Masked, pieces: &mut Vec<Piece>) {
    for (part, is_code) in code_span_parts(paragraph) {
        if is_code {
            let ticks = part.len() - part.trim_start_matches('`').len();
            let inner = &part[ticks..part.len() - ticks];
            pieces.push(Piece::Span(masked.unmask(inner)));
        } else {
            push_text(pieces, masked.unmask(part));
        }
    }
}

fn push_text(pieces: &mut Vec<Piece>, text: String) {
    match pieces.last_mut() {
        Some(Piece::Text(before)) => before.push_str(&text),
        _ => pieces.push(Piece::Text(text)),
    }
}

/// What markdown shows of a code span's content: each line end as a
/// space, and one space off each end when both ends have one.
fn span_text(inner: &str) -> String {
    let line = inner.replace("\r\n", " ").replace(['\r', '\n'], " ");
    match line.strip_prefix(' ').and_then(|l| l.strip_suffix(' ')) {
        Some(core) if !line.trim_matches(' ').is_empty() => core.to_string(),
        _ => line,
    }
}

/// Code as it shows: a name is the name it shows, a link its URL, an
/// entity the character it stands for. No emoji is drawn in code.
fn code_text(code: &str, dialect: &dyn Dialect) -> String {
    let text = replace_constructs(code, |inner| match dialect.named(inner) {
        Some(named) => Some(encode(&named.text)),
        None => LINK.captures(inner).map(|caps| caps[1].to_string()),
    });
    decode(&text).into_owned()
}

/// What someone typed, with markdown's syntax escaped: not inside a
/// `<…>`, which is the markup's own (a typed `<` arrives as `&lt;`).
fn escape_typed_markdown(text: &str, starts_line: bool) -> String {
    let masked = Masked::new(text);
    // A `!` typed straight before a construct that becomes a link would
    // make that link an image.
    let escaped = escape_md_syntax(&masked.text, starts_line).replace(
        &format!("!{CONSTRUCT_OPEN}"),
        &format!("\\!{CONSTRUCT_OPEN}"),
    );
    masked.unmask(&escape_backticks(&escaped))
}

/// Every backtick outside code escaped, so the only backticks markdown
/// reads are the fences of the code written here. One left as it is
/// pairs with such a fence and shows the code's content as markdown.
fn escape_backticks(text: &str) -> String {
    text.replace('`', "\\`")
}

/// Text with each `<…>` held aside as a placeholder.
struct Masked {
    text: String,
    constructs: Vec<String>,
}

impl Masked {
    fn new(text: &str) -> Self {
        let mut constructs: Vec<String> = Vec::new();
        let text = CONSTRUCT
            .replace_all(text, |caps: &Captures<'_>| {
                constructs.push(caps[0].to_string());
                format!("{CONSTRUCT_OPEN}{}{CONSTRUCT_CLOSE}", constructs.len() - 1)
            })
            .into_owned();
        Self { text, constructs }
    }

    fn unmask(&self, text: &str) -> String {
        CONSTRUCT_HELD
            .replace_all(text, |caps: &Captures<'_>| {
                caps[1]
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| self.constructs.get(n).cloned())
                    .unwrap_or_default()
            })
            .into_owned()
    }
}

const CONSTRUCT_OPEN: char = '\u{E002}';
const CONSTRUCT_CLOSE: char = '\u{E003}';
static CONSTRUCT_HELD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\u{E002}([0-9]+)\u{E003}").unwrap());

/// Entities stay entities in what someone typed, so a `<b>` shows as
/// typed rather than being read as HTML; the markup's own `&gt;` quote
/// mark opening a line becomes markdown's.
fn quote_marks(text: &str) -> String {
    text.split('\n')
        .map(|line| match line.strip_prefix("&gt;") {
            Some(rest) => format!(">{rest}"),
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A `>` quotes only the lines it opens; CommonMark would lazily absorb
/// the following non-blank line into the same blockquote. A blank line
/// after each `>`-block ends the quote where the source ends it.
fn terminate_blockquotes(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        out.push((*line).to_string());
        if !line.starts_with('>') {
            continue;
        }
        let nxt = lines.get(i + 1).copied().unwrap_or("");
        if !nxt.is_empty() && !nxt.starts_with('>') {
            out.push(String::new());
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source that names nothing and draws no emoji.
    struct Plain;

    impl Dialect for Plain {
        fn named(&self, _: &str) -> Option<Named> {
            None
        }
        fn emojize(&self, text: &str) -> String {
            text.to_string()
        }
    }

    #[test]
    fn emphasis_links_and_code() {
        assert_eq!(to_commonmark("*a* _b_ ~c~", &Plain), "**a** _b_ ~~c~~");
        assert_eq!(
            to_commonmark("<https://e.test|see> <https://e.test>", &Plain),
            "[see](https://e.test) <https://e.test>"
        );
        assert_eq!(
            to_commonmark("`*a*` and ```\n<https://e.test|b>\n```", &Plain),
            "`*a*` and\n```\nhttps://e.test\n```"
        );
    }

    /// A `<…>` the dialect does not name and that is no link is left as
    /// it is: it is the dialect's to make safe.
    #[test]
    fn a_construct_no_one_names_is_left_alone() {
        assert_eq!(to_commonmark("<!date^1|x>", &Plain), "<!date^1|x>");
    }
}
