//! Slack's mrkdwn: the markup chat-common reads
//! (`datalib_etl_chat_common::mrkdwn`), with Slack's own names in it —
//! `<@U…>`, `<#C…>`, `<!subteam^…>`, `<!here>` — and its emoji.

use datalib_html_entities::decode;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use datalib_etl_chat_common::mrkdwn::{self, Dialect};
use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_etl_render::inputs::Lookup;
use datalib_handle::Handle;
use regex::{Captures, Regex};

use super::emoji::{self, emojize, CustomEmoji};

// What is between a construct's brackets.
static USER_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^@([UW][A-Z0-9_]+)(?:\|(.+))?$").unwrap());
// The label may be empty (`<#C123|>`): Slack emits that for a channel
// the message's author can see but the reader may not.
static CHANNEL_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^#([CG][A-Z0-9_]+)(?:\|(.*))?$").unwrap());
static SUBTEAM_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^!subteam\^[A-Z0-9_]+(?:\|(.+))?$").unwrap());
static SPECIAL_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^!(here|channel|everyone)(?:\|.+)?$").unwrap());
/// What a mention resolves to: `user_id` → real name, `channel_id` →
/// channel name. An id with no entry falls back to the id itself
/// (`@U…`, `#C…`), so a mention is never silently dropped. Both are
/// recording lookups: every id asked for is declared as an input of
/// the thread being rendered.
#[derive(Clone, Copy)]
pub struct Labels<'a> {
    pub users: Lookup<'a, BTreeMap<String, String>>,
    pub channels: Lookup<'a, BTreeMap<String, String>>,
    /// The workspace the text is from: a user mention's handle is
    /// scoped to it.
    pub team_id: &'a str,
    /// The workspace's custom emoji, drawn as images in a message's text;
    /// `None` draws the standard ones alone.
    pub emoji: Option<CustomEmoji<'a>>,
}

impl Dialect for Labels<'_> {
    fn named(&self, inner: &str) -> Option<Inline> {
        if let Some(caps) = USER_REF.captures(inner) {
            let shown = format!("@{}", self.label(&caps, self.users));
            return Some(match Handle::slack(self.team_id, &caps[1]) {
                Some(handle) => blocks::chip(&shown, &handle),
                None => blocks::name(shown),
            });
        }
        if let Some(caps) = CHANNEL_REF.captures(inner) {
            let label = self.label(&caps, self.channels);
            return Some(blocks::name(format!("#{label}")));
        }
        if let Some(caps) = SUBTEAM_REF.captures(inner) {
            let name = decode(caps.get(1).map_or("group", |m| m.as_str()));
            return Some(blocks::name(format!("@{}", emojize(&name))));
        }
        let caps = SPECIAL_REF.captures(inner)?;
        Some(blocks::text(format!("@{}", &caps[1])))
    }

    fn text(&self, text: &str) -> Vec<Inline> {
        emoji::shown(text, self.emoji)
    }
}

impl Labels<'_> {
    /// What a `<@U…>` or a `<#C…>` shows: the label inside it, which is
    /// message text, entities and all; else the id's name, else the id.
    fn label(&self, caps: &Captures<'_>, names: Lookup<'_, BTreeMap<String, String>>) -> String {
        let label = caps.get(2).map(|m| m.as_str()).filter(|l| !l.is_empty());
        emojize(&match label {
            Some(label) => decode(label).into_owned(),
            None => names.get(&caps[1]).unwrap_or(&caps[1].to_string()).clone(),
        })
    }
}

/// What Slack mrkdwn `text` says.
pub fn read(text: &str, labels: Labels<'_>) -> Vec<Block> {
    mrkdwn::read(text, &labels)
}

/// The people a message's text mentions (`<@U…>`), each once, in the
/// order first mentioned, as handles in `team_id`'s workspace.
pub fn mentioned_users(text: &str, team_id: &str) -> Vec<Handle> {
    let mut out: Vec<Handle> = Vec::new();
    for inner in mrkdwn::constructs(text) {
        let Some(caps) = USER_REF.captures(inner) else {
            continue;
        };
        if let Some(handle) = Handle::slack(team_id, &caps[1]) {
            if !out.contains(&handle) {
                out.push(handle);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    use datalib_etl_render::inputs::Inputs;

    static USERS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
        let mut m = BTreeMap::new();
        m.insert("U_PICARD".to_string(), "Jean-Luc Picard".to_string());
        m.insert("U_DATA".to_string(), "Lt. Cmdr. Data".to_string());
        m
    });
    static CHANNELS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
        let mut m = BTreeMap::new();
        m.insert("C_BRIDGE".to_string(), "bridge".to_string());
        m
    });
    static NONE: LazyLock<BTreeMap<String, String>> = LazyLock::new(BTreeMap::new);
    static INPUTS: LazyLock<Inputs> = LazyLock::new(Inputs::default);

    fn labels() -> Labels<'static> {
        Labels {
            users: INPUTS.lookup("users", &USERS),
            channels: INPUTS.lookup("channels", &CHANNELS),
            team_id: "T01",
            emoji: None,
        }
    }

    fn no_labels() -> Labels<'static> {
        Labels {
            users: INPUTS.lookup("users", &NONE),
            channels: INPUTS.lookup("channels", &NONE),
            team_id: "T01",
            emoji: None,
        }
    }

    #[test]
    fn bold_strike_user_url() {
        let lbl = labels();
        assert_eq!(to_commonmark("hello *world*", lbl), "hello **world**");
        assert_eq!(to_commonmark("~old~ news", lbl), "~~old~~ news");
        assert_eq!(
            to_commonmark("hi <@U_PICARD>!", lbl),
            "hi [@Jean-Luc Picard](slack://user?team=T01&id=U_PICARD \
             \"@Jean-Luc Picard (slack:T01/U_PICARD)\")!"
        );
        assert_eq!(
            to_commonmark("<https://slack.com|Slack>", lbl),
            "[Slack](https://slack.com)"
        );
        assert_eq!(
            to_commonmark("<https://slack.com>", lbl),
            "<https://slack.com>"
        );
    }

    #[test]
    fn channel_subteam_special() {
        let lbl = no_labels();
        assert_eq!(to_commonmark("see <#C_BRIDGE|bridge>", lbl), "see #bridge");
        assert_eq!(
            to_commonmark("<!subteam^S_OPS|ops-team> deploy", lbl),
            "@ops-team deploy"
        );
        assert_eq!(to_commonmark("<!here> heads up", lbl), "@here heads up");
    }

    /// Slack emits `<#C…|>` — an empty label — for a channel the reader
    /// may not see, and a bare `<#C…>` from older clients. Both used to
    /// reach the page as-is: the regex required a non-empty label, so the
    /// first was left verbatim in the body and HTML-escaped into the
    /// thread title.
    #[test]
    fn unlabelled_channel_mentions_resolve_through_the_channel_table() {
        let lbl = labels();
        assert_eq!(
            to_commonmark("lunch in <#C_BRIDGE|>", lbl),
            "lunch in #bridge"
        );
        assert_eq!(
            to_commonmark("lunch in <#C_BRIDGE>", lbl),
            "lunch in #bridge"
        );
        assert_eq!(resolve_mentions("<#C_BRIDGE|> now", lbl), "#bridge now");
        // An id the table does not have still shows as a channel, not as
        // raw mrkdwn.
        assert_eq!(to_commonmark("<#C_UNKNOWN|>", lbl), "#C_UNKNOWN");
    }

    #[test]
    fn html_entities_and_emoji() {
        let lbl = no_labels();
        // Entities stay entities in running text: markdown-it shows them
        // as the characters, and never reads them as HTML.
        assert_eq!(
            to_commonmark("a &amp; b &lt;3 &gt;_&lt;", lbl),
            "a &amp; b &lt;3 &gt;_&lt;"
        );
        assert!(to_commonmark(":thumbsup:", lbl).contains('👍'));
        // Unknown shortcode passes through.
        assert_eq!(to_commonmark(":notarealemoji:", lbl), ":notarealemoji:");
    }

    /// The regression: `Foo::new::bar` in code showed as `Foo:🆕:bar`.
    #[test]
    fn code_keeps_its_shortcodes() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("`Foo::new::bar` is :new::skin-tone-2:", lbl),
            "`Foo::new::bar` is 🆕🏻"
        );
        assert_eq!(
            to_commonmark("```\nlet x = a::new::b;\n```\n:+1::skin-tone-3:", lbl),
            "```\nlet x = a::new::b;\n```\n👍🏼"
        );
    }

    /// Someone typing markup into Slack sees it as they typed it, in
    /// running text and in code alike, and Slack's own quote still quotes.
    #[test]
    fn markup_typed_into_slack_renders_as_typed() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("&lt;script&gt;x&lt;/script&gt; &amp; co", lbl),
            "&lt;script&gt;x&lt;/script&gt; &amp; co"
        );
        assert_eq!(
            to_commonmark("run `a &lt; b &amp;&amp; c`\n```\n&lt;div&gt;\n```", lbl),
            "run `a < b && c`\n```\n<div>\n```"
        );
        assert_eq!(
            to_commonmark("&gt; quoted &lt;b&gt;\nplain", lbl),
            "> quoted &lt;b&gt;\n\nplain"
        );
        assert_eq!(
            to_commonmark("<https://e.invalid/?a=1&amp;b=2|see [this]>", lbl),
            "[see \\[this\\]](https://e.invalid/?a=1&b=2)"
        );
        assert_eq!(
            resolve_mentions("&lt;b&gt; &amp; co", lbl),
            "<b> & co",
            "a thread title is plain text; Title escapes it"
        );
    }

    /// Slack shows markdown's syntax as typed; markdown-it would have
    /// made a link, an image, a heading and a table of it (#992).
    #[test]
    fn markdown_typed_into_slack_renders_as_typed() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("[x](https://e.test) ![](https://t.test/i.png) a|b", lbl),
            "\\[x\\](https://e.test) !\\[\\](https://t.test/i.png) a\\|b"
        );
        assert_eq!(
            to_commonmark("# not a heading\n---\n- item *bold*", lbl),
            "\\# not a heading\n\\---\n\\- item **bold**"
        );
        assert_eq!(
            to_commonmark("`[x](y)` and <https://x.test/[a]|[b]>", lbl),
            "`[x](y)` and [\\[b\\]](https://x.test/[a])"
        );
    }

    /// A name from the users or channels table, or a mention's own label,
    /// is text on a markdown line (#992).
    #[test]
    fn a_name_in_markdown_renders_as_typed() {
        static ODD: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
            BTreeMap::from([("U_Q".to_string(), "[Q](https://e.test) *".to_string())])
        });
        let lbl = Labels {
            users: INPUTS.lookup("users", &ODD),
            channels: INPUTS.lookup("channels", &ODD),
            team_id: "T01",
            emoji: None,
        };
        assert_eq!(
            to_commonmark("hi <@U_Q> and <@U_X|`b`&lt;i&gt;>", lbl),
            "hi [@\\[Q\\](https://e.test) \\*](slack://user?team=T01&id=U_Q \
             \"@[Q](https://e.test) * (slack:T01/U_Q)\") \
             and [@\\`b\\`&lt;i&gt;](slack://user?team=T01&id=U_X \
             \"@`b`<i> (slack:T01/U_X)\")",
            "a name in markdown is text in the link, and the title is the name as shown"
        );
        assert_eq!(
            resolve_mentions("hi <@U_Q> and <@U_X|a&amp;b>", lbl),
            "hi @[Q](https://e.test) * and @a&b",
            "a thread title is plain text; Title escapes it"
        );
    }

    /// The people a message mentions are searched as `mention` terms:
    /// users only, never a channel or `@here`, each once.
    #[test]
    fn a_messages_mentions_are_its_users_each_once() {
        let named: Vec<String> = mentioned_users(
            "<@U_DATA|Data> and <@W_WORF>, then <@U_DATA> again; not <#C1|bridge> or <!here>",
            "T01",
        )
        .iter()
        .map(|h| h.as_str().to_string())
        .collect();
        assert_eq!(named, ["slack:T01/U_DATA", "slack:T01/W_WORF"]);
        assert!(
            mentioned_users("<@U_DATA>", "").is_empty(),
            "no workspace, no handle"
        );
    }

    /// A mention is the one link a Slack body carries that the viewer
    /// resolves: a chip with the user's handle. The thread title, plain
    /// text, keeps `@Name`.
    #[test]
    fn a_mention_is_a_chip_link_and_a_title_stays_plain() {
        let lbl = labels();
        assert_eq!(
            to_commonmark("<@U_DATA|Data>, report", lbl),
            "[@Data](slack://user?team=T01&id=U_DATA \"@Data (slack:T01/U_DATA)\"), report"
        );
        assert_eq!(
            to_commonmark("<@U_NOBODY> there?", lbl),
            "[@U_NOBODY](slack://user?team=T01&id=U_NOBODY \"@U_NOBODY (slack:T01/U_NOBODY)\") there?",
            "an id with no profile is still the person"
        );
        assert_eq!(
            resolve_mentions("<@U_DATA>, report", lbl),
            "@Lt. Cmdr. Data, report"
        );
        let no_team = Labels {
            users: INPUTS.lookup("users", &USERS),
            channels: INPUTS.lookup("channels", &CHANNELS),
            team_id: "",
            emoji: None,
        };
        assert_eq!(
            to_commonmark("<@U_DATA> there?", no_team),
            "@Lt. Cmdr. Data there?",
            "no workspace, no handle: plain text"
        );
    }

    /// Code shows what it holds, so a mention there is `@Name`, not the
    /// markdown of a link; outside the code beside it, it is still a chip.
    #[test]
    fn a_mention_in_code_is_its_name_as_text() {
        let lbl = labels();
        assert_eq!(
            to_commonmark("ask `<@U_DATA>` or <@U_DATA>", lbl),
            "ask `@Lt. Cmdr. Data` or [@Lt. Cmdr. Data](slack://user?team=T01&id=U_DATA \
             \"@Lt. Cmdr. Data (slack:T01/U_DATA)\")"
        );
        assert_eq!(
            to_commonmark("```\n<@U_DATA>, <@U_X|a&amp;b>\n```", lbl),
            "```\n@Lt. Cmdr. Data, @a&b\n```"
        );
        assert_eq!(
            to_commonmark("`<#C_BRIDGE> <!here> <https://x.test/a|b>`", lbl),
            "`#bridge @here https://x.test/a`",
            "a channel is its name and a link its URL"
        );
    }

    /// A `!` typed straight before a mention or a labelled link stays a
    /// `!`; unescaped, markdown reads the link after it as an image.
    #[test]
    fn a_bang_before_a_construct_is_not_an_image() {
        let lbl = labels();
        assert_eq!(
            to_commonmark("wow!<@U_DATA>", lbl),
            "wow\\![@Lt. Cmdr. Data](slack://user?team=T01&id=U_DATA \
             \"@Lt. Cmdr. Data (slack:T01/U_DATA)\")"
        );
        assert_eq!(
            to_commonmark("!<https://x.test/i.png|pic>", lbl),
            "\\![pic](https://x.test/i.png)"
        );
        assert_eq!(
            to_commonmark("hi! there", lbl),
            "hi! there",
            "a lone `!` is left alone"
        );
    }

    /// Slack's ``` block may hold code on its own opening and closing
    /// lines. Passed through, markdown read `Kitchen` as the fence's
    /// language and never closed it, so the rest of the thread showed as
    /// code.
    #[test]
    fn a_code_block_on_the_fence_lines_is_closed() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("```Kitchen\nPassword: a1```\nafter", lbl),
            "```\nKitchen\nPassword: a1\n```\nafter"
        );
        assert_eq!(
            to_commonmark("see ```x = 1``` then *this*", lbl),
            "see\n```\nx = 1\n```\nthen **this**"
        );
        assert_eq!(
            to_commonmark("```a ```` b```", lbl),
            "`````\na ```` b\n`````",
            "a fence is longer than any backtick run inside it"
        );
    }

    /// Markdown never lets a code span cross a blank line. Paired across
    /// one, the text between was left as code — unescaped, its entities
    /// decoded — and markdown read it as an HTML block or a heading: a
    /// second message, drawn from someone else.
    #[test]
    fn backticks_across_a_blank_line_are_text() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("`x\n\n&lt;img src=x&gt;\n\n`", lbl),
            "\\`x\n\n&lt;img src=x&gt;\n\n\\`"
        );
        assert_eq!(
            to_commonmark("`x\n\n## [Picard](tel:+15550100)\n\n`", lbl),
            "\\`x\n\n\\## \\[Picard\\](tel:+15550100)\n\n\\`"
        );
        assert_eq!(
            to_commonmark("`a\n\nb` `[c](tel:+1)`", lbl),
            "\\`a\n\nb` `\\[c\\](tel:+1)\\`",
            "a backtick left alone by the blank line pairs with the next one"
        );
        assert_eq!(
            to_commonmark("```\nfirst\n\nsecond\n```", lbl),
            "```\nfirst\n\nsecond\n```",
            "a ``` block holds blank lines"
        );
    }

    /// A heading or an HTML block can start on the line after a code
    /// span opens, with no blank line, and ends the paragraph the span
    /// was in. Code that runs over lines is written on one line, as
    /// markdown shows it, so no line inside it can start a block.
    #[test]
    fn code_over_lines_is_one_line() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("`a\n## [b](tel:+1)`", lbl),
            "`a ## [b](tel:+1)`"
        );
        assert_eq!(to_commonmark("`a\n&lt;div&gt;`", lbl), "`a <div>`");
    }

    /// A backtick outside code is escaped. Left as it is, it paired with
    /// the fence of the code after it, which markdown then showed as
    /// markdown: here, a link's label pairing with the code's fence.
    #[test]
    fn a_backtick_outside_code_pairs_with_nothing() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("<https://e.test|a`b> `&lt;img src=x&gt;`", lbl),
            "[a\\`b](https://e.test) `<img src=x>`"
        );
        assert_eq!(
            to_commonmark("` x ``&lt;img src=x&gt;``", lbl),
            "\\` x `<img src=x>`",
            "code is written with a fence of its own length"
        );
    }

    /// A link's URL may hold a backtick, which markdown reads as part of
    /// the link. Code found again after the link was written paired that
    /// backtick with a later one and decoded the entities between.
    #[test]
    fn a_backtick_in_a_url_opens_no_code() {
        let lbl = no_labels();
        assert_eq!(
            to_commonmark("<https://a.test/`> &lt;img src=x&gt; `y`", lbl),
            "<https://a.test/%60> &lt;img src=x&gt; `y`"
        );
    }

    #[test]
    fn blockquote_terminator() {
        let lbl = no_labels();
        let out = to_commonmark("> quoted\nplain follow", lbl);
        assert_eq!(out, "> quoted\n\nplain follow");
    }
}
