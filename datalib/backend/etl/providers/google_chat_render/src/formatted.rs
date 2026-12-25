//! What a message's `formattedText`, Google's text with its formatting,
//! says. Google writes it in one of two syntaxes and the message's
//! `markupSyntax` says which: markdown, with a few tags of Google's own,
//! or Chat's markup, which is Slack's but for what [`as_mrkdwn`] rewrites
//! (`datalib_etl_chat_common::mrkdwn`).

use std::sync::LazyLock;

use datalib_etl_chat_common::mrkdwn::{self, encode, is_link, replace_constructs, Dialect};
use datalib_etl_render::blocks::{self, Block, Inline};
use pulldown_cmark::{Event, Options, Parser};
use regex::{Captures, Regex};

/// The `markupSyntax` of a message in markdown.
const MARKDOWN: &str = "MARKUP_SYNTAX_MARKDOWN";

/// Each tag in HTML, and each `<` that opens none.
static TAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<(?:(/?[a-z-]+)((?:\s[^<>]*)?)>)?").unwrap());
static ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\s(data-[a-z-]+)="([^"]*)""#).unwrap());

static USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"users/[A-Za-z0-9_-]+").unwrap());

/// The user the `<…>` whose inside is `inner` names: `<users/{id}>`,
/// or `<users/all>` for everyone in the space.
pub fn mentioned_user(inner: &str) -> Option<&str> {
    let id = inner.strip_prefix("users/")?;
    let plain = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    plain.then_some(inner)
}

/// Every user `formatted` may name, in either syntax.
pub fn users_in(formatted: &str) -> impl Iterator<Item = &str> {
    USER.find_iter(formatted).map(|m| m.as_str())
}

/// What `formatted` says, in the syntax its message's `markupSyntax`
/// names.
pub fn read(formatted: &str, syntax: Option<&str>, dialect: &dyn Dialect) -> Vec<Block> {
    match syntax {
        Some(MARKDOWN) => blocks::markdown(&with_tags_drawn(formatted, dialect)),
        _ => mrkdwn::read(&as_mrkdwn(formatted), dialect),
    }
}

/// Google's markdown as it wrote it, its own tags drawn and any other
/// tag as text.
fn with_tags_drawn(markdown: &str, dialect: &dyn Dialect) -> String {
    let extensions = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let mut out = String::with_capacity(markdown.len());
    let mut copied = 0;
    for (event, at) in Parser::new_ext(markdown, extensions).into_offset_iter() {
        if matches!(event, Event::Html(_) | Event::InlineHtml(_)) {
            out.push_str(&markdown[copied..at.start]);
            out.push_str(
                &TAG.replace_all(&markdown[at.clone()], |tag: &Captures<'_>| {
                    drawn(tag, dialect).unwrap_or_else(|| tag[0].replace('<', "&lt;"))
                }),
            );
            copied = at.end;
        }
    }
    out.push_str(&markdown[copied..]);
    out
}

/// What one of the tags Google documents shows as; `None` for any other.
/// A citation's sources are not in the text, so it is its text alone.
fn drawn(tag: &Captures<'_>, dialect: &dyn Dialect) -> Option<String> {
    let attrs = tag.get(2).map_or("", |m| m.as_str());
    let attr = |name: &str| {
        let found = ATTR.captures_iter(attrs).find(|a| &a[1] == name)?;
        Some(found[2].to_string())
    };
    match tag.get(1)?.as_str() {
        "u" if attrs.is_empty() => Some("<u>".to_string()),
        "/u" => Some("</u>".to_string()),
        "chat-user" => Some(markdown(dialect.named(&attr("data-user")?)?)),
        "chat-emoji" => Some(markdown(vec![Inline::Text(attr("data-emoji-name")?)])),
        "chat-citation" | "/chat-user" | "/chat-emoji" | "/chat-citation" => Some(String::new()),
        _ => None,
    }
}

fn markdown(line: Vec<Inline>) -> String {
    blocks::draw(&[Block::Para(line)]).trim_end().to_string()
}

/// Chat's markup as Slack's:
///
/// 1. A `* ` that opens a line outside code is a bullet Google draws.
/// 2. A `<…>` that names no one and is no link is text someone typed,
///    and is written as text.
fn as_mrkdwn(formatted: &str) -> String {
    replace_constructs(&bullets(formatted), |inner| {
        let known = mentioned_user(inner).is_some() || is_link(inner);
        (!known).then(|| encode(&format!("<{inner}>")))
    })
}

fn bullets(text: &str) -> String {
    let mut in_code = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        lines.push(match line.strip_prefix("* ").filter(|_| !in_code) {
            Some(item) => format!("• {item}"),
            None => line.to_string(),
        });
        if line.matches("```").count() % 2 == 1 {
            in_code = !in_code;
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Knows one person, Riker.
    struct Riker;

    impl Dialect for Riker {
        fn named(&self, inner: &str) -> Option<Vec<Inline>> {
            (mentioned_user(inner)? == "users/1702").then(|| vec![blocks::text("@William Riker")])
        }
        fn text(&self, text: &str) -> Vec<Inline> {
            vec![blocks::text(text)]
        }
    }

    fn drawn_in(formatted: &str, syntax: Option<&str>) -> String {
        blocks::draw(&read(formatted, syntax, &Riker))
            .trim_end()
            .to_string()
    }

    fn md(formatted: &str) -> String {
        drawn_in(formatted, Some(MARKDOWN))
    }

    fn chat(formatted: &str) -> String {
        drawn_in(formatted, Some("MARKUP_SYNTAX_CHAT"))
    }

    /// The same characters mean different things in the two: `*x*` is
    /// bold in one and italic in the other. A message that names no
    /// syntax is in Chat's.
    #[test]
    fn a_message_is_read_in_the_syntax_it_names() {
        assert_eq!(chat("*a* _b_ ~c~"), "**a** *b* <s>c</s>");
        assert_eq!(drawn_in("*a*", None), "**a**");
        assert_eq!(md("*a* **b** ~~c~~"), "*a* **b** ~~c~~");
    }

    /// Google wraps markdown at 80 columns, inside a link's label too. A
    /// label so wrapped was not seen as a link, and showed its brackets
    /// and its address.
    #[test]
    fn a_link_google_wrapped_is_still_a_link() {
        let wrapped = "Riker shared [Away team\nrotations](https://e.test/d?a=1&b=2).";
        assert_eq!(md(wrapped), wrapped);
    }

    /// What someone typed arrives escaped, and opens nothing.
    #[test]
    fn what_google_escaped_stays_as_typed() {
        for typed in [
            r"Engage\!",
            r"\*not bold\*",
            r"\[x\](https://e.test)",
            r"\<users/1702>",
            r"\<chat-user data-user=x>",
        ] {
            assert_eq!(md(typed), typed);
        }
    }

    #[test]
    fn googles_own_tags_are_drawn() {
        assert_eq!(
            md("(<chat-user data-user=\"users/1702\"></chat-user>) engage"),
            "(@William Riker) engage"
        );
        assert_eq!(
            md("<chat-emoji data-emoji-name=\":red_alert:\"></chat-emoji> <u>now</u>"),
            r":red_alert: <u>now</u>"
        );
        assert_eq!(
            md("Shields <chat-citation data-id=\"1\">hold</chat-citation>."),
            "Shields hold."
        );
    }

    /// Any other tag is text, a block of them too: only Google's own are
    /// markup here.
    #[test]
    fn a_tag_google_does_not_document_is_text() {
        assert_eq!(md("a <b onclick=x>b</b>"), "a &lt;b onclick=x>b&lt;/b>");
        assert_eq!(
            md("<details>\n<chat-user data-user=\"users/9\">"),
            "&lt;details>\n&lt;chat-user data-user=\"users/9\">"
        );
        assert_eq!(md("<!-- x"), "&lt;!-- x");
    }

    #[test]
    fn code_is_left_alone() {
        for code in [
            "`<chat-user data-user=\"users/1702\">`",
            "```\n<u>\n\\!\n```",
        ] {
            assert_eq!(md(code), code);
        }
    }

    /// Chat's own markup has no escapes: a backslash is one typed, and
    /// markdown typed there is text.
    #[test]
    fn chat_markup_has_no_escapes_and_no_markdown() {
        assert_eq!(chat(r"a typed \!"), r"a typed \\!");
        assert_eq!(chat("[x](https://e.test)"), r"\[x\](https://e.test)");
        assert_eq!(chat("<https://e.test|log>"), "[log](https://e.test)");
    }

    #[test]
    fn a_bullet_is_drawn_and_code_is_left_alone() {
        assert_eq!(
            as_mrkdwn("Duty:\n* Bridge\n* Sickbay\n```\n* not\n```"),
            "Duty:\n• Bridge\n• Sickbay\n```\n* not\n```"
        );
    }

    #[test]
    fn a_construct_naming_no_one_is_text() {
        assert_eq!(
            as_mrkdwn("<users/1701> <https://e.test|log> <b>"),
            "<users/1701> <https://e.test|log> &lt;b&gt;"
        );
    }
}
