//! A message's `formattedText`, Google's text with its formatting, in
//! the markup chat-common reads
//! (`datalib_etl_chat_common::mrkdwn`): Slack's, which Google's is but
//! for its backslash escapes and the three things [`as_mrkdwn`] rewrites.

use std::sync::LazyLock;

use datalib_etl_chat_common::mrkdwn::{self, encode, is_link, replace_constructs, Dialect};
use datalib_etl_render::blocks::Block;
use regex::{Captures, Regex};

static MD_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^\[\]<>|\n]*)\]\(((?:https?|mailto):[^\s()<>|]+)\)").unwrap()
});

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

/// The first of the private-use characters that hold an escaped ASCII
/// character, one each, through the translation.
const HELD_BASE: u32 = 0xE100;

/// What `formatted` says. Google escapes a character it shows as typed
/// the way CommonMark does, `\*` outside code; the markup has no
/// escapes, so each is held aside while it is read, and [`typed`] puts it
/// back.
pub fn read(formatted: &str, plain: &str, dialect: &dyn Dialect) -> Vec<Block> {
    mrkdwn::read(&as_mrkdwn(&hold_escapes(formatted), plain), dialect)
}

/// `text` with each escaped character [`read`] held aside as it was typed.
pub fn typed(text: &str) -> String {
    text.chars().map(|c| held(c).unwrap_or(c)).collect()
}

fn held(c: char) -> Option<char> {
    let typed = char::from_u32((c as u32).checked_sub(HELD_BASE)?)?;
    typed.is_ascii_punctuation().then_some(typed)
}

/// Each `\` and the ASCII punctuation after it, outside code, as the one
/// character that holds it; a holding character already there is dropped.
fn hold_escapes(formatted: &str) -> String {
    let mut out = String::with_capacity(formatted.len());
    let mut chars = formatted.chars().peekable();
    let (mut in_block, mut in_span) = (false, false);
    while let Some(c) = chars.next() {
        match c {
            '\\' if !in_block && !in_span => match chars.next_if(char::is_ascii_punctuation) {
                Some(typed) => out.extend(char::from_u32(HELD_BASE + typed as u32)),
                None => out.push(c),
            },
            '`' => {
                let mut run = 1;
                while chars.next_if_eq(&'`').is_some() {
                    run += 1;
                }
                match run {
                    1 if !in_block => in_span = !in_span,
                    3.. if !in_span => in_block = !in_block,
                    _ => {}
                }
                out.extend(std::iter::repeat_n('`', run));
            }
            c if held(c).is_some() => {}
            c => out.push(c),
        }
    }
    out
}

/// `formatted` as Slack's markup:
///
/// 1. An app's link is written `[label](url)`, which Google draws as a
///    link; it becomes `<url|label>`. Where `plain`, the message's
///    `text`, holds the same characters, someone typed them, and they
///    stay as typed.
/// 2. A `* ` that opens a line outside code is a bullet Google draws.
/// 3. A `<…>` that names no one and is no link is text someone typed,
///    and is written as text.
pub fn as_mrkdwn(formatted: &str, plain: &str) -> String {
    let linked = MD_LINK.replace_all(formatted, |caps: &Captures<'_>| {
        match plain.contains(&caps[0]) {
            true => caps[0].to_string(),
            false => format!("<{}|{}>", typed(&caps[2]), &caps[1]),
        }
    });
    let bulleted = bullets(&linked);
    replace_constructs(&bulleted, |inner| {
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
    use datalib_etl_render::blocks::{self, Inline};

    /// An app's `[label](url)` showed as typed, brackets and address and
    /// all, where Google draws a link.
    #[test]
    fn an_apps_link_is_a_link_and_a_typed_one_is_text() {
        assert_eq!(
            as_mrkdwn("See [the log](https://e.test/log?a=1&b=2).", "See the log."),
            "See <https://e.test/log?a=1&b=2|the log>."
        );
        assert_eq!(
            as_mrkdwn("[x](https://e.test)", "[x](https://e.test)"),
            "[x](https://e.test)",
            "typed, it is in the plain text too"
        );
    }

    #[test]
    fn a_bullet_is_drawn_and_code_is_left_alone() {
        assert_eq!(
            as_mrkdwn("Duty:\n* Bridge\n* Sickbay\n```\n* not\n```", ""),
            "Duty:\n• Bridge\n• Sickbay\n```\n* not\n```"
        );
    }

    struct NoOne;

    impl Dialect for NoOne {
        fn named(&self, _: &str) -> Option<Inline> {
            None
        }
        fn text(&self, text: &str) -> Vec<Inline> {
            vec![blocks::text(typed(text))]
        }
    }

    fn md(formatted: &str) -> String {
        blocks::draw(&read(formatted, "", &NoOne))
            .trim_end()
            .to_string()
    }

    /// Google escapes a `!` it shows as typed, `\!`, and the backslash
    /// was kept as typed too, so every such message read "Engage\!".
    #[test]
    fn googles_escape_shows_the_character_alone() {
        assert_eq!(md(r"Engage\! Make it so\!\!"), "Engage! Make it so!!");
        assert_eq!(md(r"a typed backslash: \\"), r"a typed backslash: \\");
    }

    /// An escaped character is the character typed, never the markup it
    /// would otherwise open: no bold, no bullet, no link, no mention.
    #[test]
    fn an_escaped_character_opens_no_markup() {
        assert_eq!(md(r"\*not bold\* but *bold*"), r"\*not bold\* but **bold**");
        assert_eq!(md("\\* not a bullet"), r"\* not a bullet");
        assert_eq!(md(r"\<users/1701\>"), "&lt;users/1701&gt;");
        assert_eq!(md(r"\[x\](https://e.test)"), r"\[x\](https://e.test)");
    }

    /// In code a backslash is the character typed.
    #[test]
    fn a_backslash_in_code_is_kept() {
        assert_eq!(md(r"run `ls \*` now"), r"run `ls \*` now");
    }

    #[test]
    fn a_construct_naming_no_one_is_text() {
        assert_eq!(
            as_mrkdwn("<users/1701> <https://e.test|log> <b>", ""),
            "<users/1701> <https://e.test|log> &lt;b&gt;"
        );
    }
}
