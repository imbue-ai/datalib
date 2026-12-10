//! A message's `formattedText`, Google's text with its formatting, in
//! the markup chat-common turns into markdown
//! (`datalib_etl_chat_common::mrkdwn`): Slack's, which Google's is but
//! for the three things [`as_mrkdwn`] rewrites.

use std::sync::LazyLock;

use datalib_etl_chat_common::mrkdwn::{encode, is_link, replace_constructs};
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
            false => format!("<{}|{}>", &caps[2], &caps[1]),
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

    #[test]
    fn a_construct_naming_no_one_is_text() {
        assert_eq!(
            as_mrkdwn("<users/1701> <https://e.test|log> <b>", ""),
            "<users/1701> <https://e.test|log> &lt;b&gt;"
        );
    }
}
