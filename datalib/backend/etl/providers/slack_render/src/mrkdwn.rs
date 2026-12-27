//! Slack's mrkdwn: the markup chat-common reads
//! (`datalib_etl_chat_common::mrkdwn`), with Slack's own names in it —
//! `<@U…>`, `<#C…>`, `<!subteam^…>`, `<!here>` — and its emoji.

use datalib_html_entities::decode;
use std::sync::LazyLock;

use datalib_etl_chat_common::mrkdwn::{self, Dialect};
use datalib_etl_render::blocks::{self, Block, Inline};
use datalib_handle::Handle;
use regex::{Captures, Regex};

use crate::emoji::{self, emojize};
use crate::raw::Names;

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

impl Dialect for Names<'_> {
    fn named(&self, inner: &str) -> Option<Vec<Inline>> {
        let named = |shown: String| Some(vec![blocks::name(shown)]);
        if let Some(caps) = USER_REF.captures(inner) {
            return Some(self.mention(&caps[1], label(&caps)));
        }
        if let Some(caps) = CHANNEL_REF.captures(inner) {
            let label = label(&caps).or_else(|| self.channel(&caps[1]));
            let label = label.unwrap_or_else(|| caps[1].to_string());
            return named(format!("#{}", emojize(&label)));
        }
        if let Some(caps) = SUBTEAM_REF.captures(inner) {
            let name = decode(caps.get(1).map_or("group", |m| m.as_str()));
            return named(format!("@{}", emojize(&name)));
        }
        let caps = SPECIAL_REF.captures(inner)?;
        Some(vec![blocks::text(format!("@{}", &caps[1]))])
    }

    fn called(&self, handle: &str) -> String {
        let id = handle.rsplit('/').next().unwrap_or(handle);
        emojize(&self.user(id).unwrap_or_else(|| id.to_string()))
    }

    fn text(&self, text: &str) -> Vec<Inline> {
        emoji::shown(text, Some(*self))
    }
}

impl Names<'_> {
    /// Someone mentioned: by what the message calls them, else by their
    /// card, else by their id.
    fn mention(&self, id: &str, label: Option<String>) -> Vec<Inline> {
        let card = self.card_of(id).filter(|_| !self.spelled);
        if let (None, Some(card)) = (&label, card) {
            return vec![blocks::text("@"), blocks::by_handle(&card)];
        }
        let shown = label.or_else(|| self.user(id).filter(|_| self.spelled));
        let shown = format!("@{}", emojize(shown.as_deref().unwrap_or(id)));
        vec![blocks::person(&shown, self.handle(id).as_ref())]
    }
}

/// The label inside a `<@U…|label>` or a `<#C…|label>`, which is message
/// text, entities and all.
fn label(caps: &Captures<'_>) -> Option<String> {
    let label = caps.get(2).map(|m| m.as_str()).filter(|l| !l.is_empty());
    label.map(|l| decode(l).into_owned())
}

/// What Slack mrkdwn `text` says.
pub fn read(text: &str, names: Names<'_>) -> Vec<Block> {
    mrkdwn::read(text, &names)
}

/// The people a message's text mentions (`<@U…>`), each once, in the
/// order first mentioned.
pub fn mentioned_users(text: &str, names: Names<'_>) -> Vec<Handle> {
    let mut out: Vec<Handle> = Vec::new();
    for inner in mrkdwn::constructs(text) {
        let Some(caps) = USER_REF.captures(inner) else {
            continue;
        };
        if let Some(handle) = names.handle(&caps[1]) {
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

    use crate::raw::{CHANNELS, USERS};
    use datalib_etl_chat_common::organize::PEOPLE;
    use datalib_etl_organize::{Known, Row};

    fn user(id: &str, name: &str) -> [Row; 2] {
        let said = serde_json::json!({ "real_name": name }).to_string();
        let handle = Handle::slack("T01", id).unwrap();
        [
            USERS
                .row(id)
                .set("team_id", "T01".to_string())
                .set("payload", said),
            PEOPLE.row(id).set("handle", handle.as_str().to_string()),
        ]
    }

    static KNOWN: LazyLock<Known> = LazyLock::new(|| {
        let picard = user("U_PICARD", "Jean-Luc Picard");
        let data = user("U_DATA", "Lt. Cmdr. Data");
        let bridge = CHANNELS.row("C_BRIDGE").set("name", "bridge".to_string());
        Known::holding(picard.into_iter().chain(data).chain([bridge]))
    });
    static NOTHING: LazyLock<Known> = LazyLock::new(Known::default);

    /// As a thread's name says who someone is.
    fn spelled(known: &'static Known) -> Names<'static> {
        Names {
            known,
            team_id: "T01",
            files_in: "slack/ingest",
            spelled: true,
        }
    }

    fn labels() -> Names<'static> {
        spelled(&KNOWN)
    }

    fn no_labels() -> Names<'static> {
        spelled(&NOTHING)
    }

    /// A message names someone by the handle their card has, in whichever
    /// workspace they are of, so that renaming them builds no message
    /// again; in code, which holds no chip, by what they are called.
    #[test]
    fn a_message_mentions_someone_by_their_card() {
        let [tomalak, card] = user("U_TOMALAK", "Tomalak");
        let card = card.set("handle", "slack:T_ROMULAN/U_TOMALAK".to_string());
        let known = Known::holding([tomalak, card]);
        let names = Names {
            known: &known,
            team_id: "T01",
            files_in: "slack/ingest",
            spelled: false,
        };
        let tomalak = Handle::slack("T_ROMULAN", "U_TOMALAK").unwrap();
        let line = vec![
            blocks::text("hail "),
            blocks::text("@"),
            blocks::by_handle(&tomalak),
        ];
        assert_eq!(read("hail <@U_TOMALAK>", names), [Block::Para(line)]);
        assert_eq!(mentioned_users("<@U_TOMALAK>", names), [tomalak]);
        assert_eq!(
            blocks::draw(&read("`<@U_TOMALAK>`", names)).trim_end(),
            "`@Tomalak`"
        );
    }

    fn md(text: &str, labels: Names<'_>) -> String {
        blocks::draw(&read(text, labels)).trim_end().to_string()
    }

    fn said(text: &str, labels: Names<'_>) -> String {
        blocks::words(&read(text, labels)).text
    }

    #[test]
    fn bold_strike_user_url() {
        let lbl = labels();
        assert_eq!(md("hello *world*", lbl), "hello **world**");
        assert_eq!(md("~old~ news", lbl), "<s>old</s> news");
        assert_eq!(
            md("hi <@U_PICARD>!", lbl),
            "hi [@Jean-Luc Picard](slack://user?team=T01&id=U_PICARD \
             \"@Jean-Luc Picard (slack:T01/U_PICARD)\")!"
        );
        assert_eq!(
            md("<https://slack.com|Slack>", lbl),
            "[Slack](https://slack.com)"
        );
        assert_eq!(
            md("<https://slack.com>", lbl),
            "[https://slack.com](https://slack.com)"
        );
    }

    #[test]
    fn channel_subteam_special() {
        let lbl = no_labels();
        assert_eq!(md("see <#C_BRIDGE|bridge>", lbl), "see #bridge");
        assert_eq!(
            md("<!subteam^S_OPS|ops-team> deploy", lbl),
            "@ops-team deploy"
        );
        assert_eq!(md("<!here> heads up", lbl), "@here heads up");
    }

    /// Slack emits `<#C…|>` — an empty label — for a channel the reader
    /// may not see, and a bare `<#C…>` from older clients. Both used to
    /// reach the page as-is: the regex required a non-empty label, so the
    /// first was left verbatim in the body and HTML-escaped into the
    /// thread title.
    #[test]
    fn unlabelled_channel_mentions_resolve_through_the_channel_table() {
        let lbl = labels();
        assert_eq!(md("lunch in <#C_BRIDGE|>", lbl), "lunch in #bridge");
        assert_eq!(md("lunch in <#C_BRIDGE>", lbl), "lunch in #bridge");
        assert_eq!(said("<#C_BRIDGE|> now", lbl), "#bridge now");
        // An id the table does not have still shows as a channel, not as
        // raw mrkdwn.
        assert_eq!(md("<#C_UNKNOWN|>", lbl), "#C_UNKNOWN");
    }

    #[test]
    fn html_entities_and_emoji() {
        let lbl = no_labels();
        // Entities stay entities in running text: markdown-it shows them
        // as the characters, and never reads them as HTML.
        assert_eq!(
            md("a &amp; b &lt;3 &gt;_&lt;", lbl),
            "a &amp; b &lt;3 &gt;\\_&lt;"
        );
        assert!(md(":thumbsup:", lbl).contains('👍'));
        // Unknown shortcode passes through.
        assert_eq!(md(":notarealemoji:", lbl), ":notarealemoji:");
    }

    /// The regression: `Foo::new::bar` in code showed as `Foo:🆕:bar`.
    #[test]
    fn code_keeps_its_shortcodes() {
        let lbl = no_labels();
        assert_eq!(
            md("`Foo::new::bar` is :new::skin-tone-2:", lbl),
            "`Foo::new::bar` is 🆕🏻"
        );
        assert_eq!(
            md("```\nlet x = a::new::b;\n```\n:+1::skin-tone-3:", lbl),
            "```\nlet x = a::new::b;\n```\n\n👍🏼"
        );
    }

    /// Someone typing markup into Slack sees it as they typed it, in
    /// running text and in code alike, and Slack's own quote still quotes.
    #[test]
    fn markup_typed_into_slack_renders_as_typed() {
        let lbl = no_labels();
        assert_eq!(
            md("&lt;script&gt;x&lt;/script&gt; &amp; co", lbl),
            "&lt;script&gt;x&lt;/script&gt; &amp; co"
        );
        assert_eq!(
            md("run `a &lt; b &amp;&amp; c`\n```\n&lt;div&gt;\n```", lbl),
            "run `a < b && c`\n\n```\n<div>\n```"
        );
        assert_eq!(
            md("&gt; quoted &lt;b&gt;\nplain", lbl),
            "> quoted &lt;b&gt;\n\nplain"
        );
        assert_eq!(
            md("<https://e.invalid/?a=1&amp;b=2|see [this]>", lbl),
            "[see \\[this\\]](https://e.invalid/?a=1&b=2)"
        );
        assert_eq!(
            said("&lt;b&gt; &amp; co", lbl),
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
            md("[x](https://e.test) ![](https://t.test/i.png) a|b", lbl),
            "\\[x\\](https://e.test) !\\[\\](https://t.test/i.png) a\\|b"
        );
        assert_eq!(
            md("# not a heading\n---\n- item *bold*", lbl),
            "\\# not a heading<br>\\---<br>\\- item **bold**"
        );
        assert_eq!(
            md("`[x](y)` and <https://x.test/[a]|[b]>", lbl),
            "`[x](y)` and [\\[b\\]](https://x.test/[a])"
        );
    }

    /// A name from the users or channels table, or a mention's own label,
    /// is text on a markdown line (#992).
    #[test]
    fn a_name_in_markdown_renders_as_typed() {
        static ODD: LazyLock<Known> =
            LazyLock::new(|| Known::holding(user("U_Q", "[Q](https://e.test) *")));
        let lbl = spelled(&ODD);
        assert_eq!(
            md("hi <@U_Q> and <@U_X|`b`&lt;i&gt;>", lbl),
            "hi [@\\[Q\\](https://e.test) \\*](slack://user?team=T01&id=U_Q \
             \"@[Q](https://e.test) * (slack:T01/U_Q)\") \
             and [@\\`b\\`&lt;i&gt;](slack://user?team=T01&id=U_X \
             \"@`b`<i> (slack:T01/U_X)\")",
            "a name in markdown is text in the link, and the title is the name as shown"
        );
        assert_eq!(
            said("hi <@U_Q> and <@U_X|a&amp;b>", lbl),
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
            labels(),
        )
        .iter()
        .map(|h| h.as_str().to_string())
        .collect();
        assert_eq!(named, ["slack:T01/U_DATA", "slack:T01/W_WORF"]);
        let no_team = Names {
            team_id: "",
            ..no_labels()
        };
        assert!(
            mentioned_users("<@U_DATA>", no_team).is_empty(),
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
            md("<@U_DATA|Data>, report", lbl),
            "[@Data](slack://user?team=T01&id=U_DATA \"@Data (slack:T01/U_DATA)\"), report"
        );
        assert_eq!(
            md("<@U_NOBODY> there?", lbl),
            "[@U_NOBODY](slack://user?team=T01&id=U_NOBODY \"@U_NOBODY (slack:T01/U_NOBODY)\") there?",
            "an id with no profile is still the person"
        );
        assert_eq!(said("<@U_DATA>, report", lbl), "@Lt. Cmdr. Data, report");
        let no_team = Names {
            team_id: "",
            ..no_labels()
        };
        assert_eq!(
            md("<@U_DATA> there?", no_team),
            "@U_DATA there?",
            "no workspace, no handle: plain text"
        );
    }

    /// Code shows what it holds, so a mention there is `@Name`, not the
    /// markdown of a link; outside the code beside it, it is still a chip.
    #[test]
    fn a_mention_in_code_is_its_name_as_text() {
        let lbl = labels();
        assert_eq!(
            md("ask `<@U_DATA>` or <@U_DATA>", lbl),
            "ask `@Lt. Cmdr. Data` or [@Lt. Cmdr. Data](slack://user?team=T01&id=U_DATA \
             \"@Lt. Cmdr. Data (slack:T01/U_DATA)\")"
        );
        assert_eq!(
            md("```\n<@U_DATA>, <@U_X|a&amp;b>\n```", lbl),
            "```\n@Lt. Cmdr. Data, @a&b\n```"
        );
        assert_eq!(
            md("`<#C_BRIDGE> <!here> <https://x.test/a|b>`", lbl),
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
            md("wow!<@U_DATA>", lbl),
            "wow\\![@Lt. Cmdr. Data](slack://user?team=T01&id=U_DATA \
             \"@Lt. Cmdr. Data (slack:T01/U_DATA)\")"
        );
        assert_eq!(
            md("!<https://x.test/i.png|pic>", lbl),
            "\\![pic](https://x.test/i.png)"
        );
        assert_eq!(
            md("hi! there", lbl),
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
            md("```Kitchen\nPassword: a1```\nafter", lbl),
            "```\nKitchen\nPassword: a1\n```\n\nafter"
        );
        assert_eq!(
            md("see ```x = 1``` then *this*", lbl),
            "see \n\n```\nx = 1\n```\n\n then **this**"
        );
        assert_eq!(
            md("```a ```` b```", lbl),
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
            md("`x\n\n&lt;img src=x&gt;\n\n`", lbl),
            "\\`x\n\n&lt;img src=x&gt;\n\n\\`"
        );
        assert_eq!(
            md("`x\n\n## [Picard](tel:+15550100)\n\n`", lbl),
            "\\`x\n\n\\## \\[Picard\\](tel:+15550100)\n\n\\`"
        );
        assert_eq!(
            md("`a\n\nb` `[c](tel:+1)`", lbl),
            "\\`a\n\nb` `\\[c\\](tel:+1)\\`",
            "a backtick left alone by the blank line pairs with the next one"
        );
        assert_eq!(
            md("```\nfirst\n\nsecond\n```", lbl),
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
        assert_eq!(md("`a\n## [b](tel:+1)`", lbl), "`a ## [b](tel:+1)`");
        assert_eq!(md("`a\n&lt;div&gt;`", lbl), "`a <div>`");
    }

    /// A backtick outside code is escaped. Left as it is, it paired with
    /// the fence of the code after it, which markdown then showed as
    /// markdown: here, a link's label pairing with the code's fence.
    #[test]
    fn a_backtick_outside_code_pairs_with_nothing() {
        let lbl = no_labels();
        assert_eq!(
            md("<https://e.test|a`b> `&lt;img src=x&gt;`", lbl),
            "[a\\`b](https://e.test) `<img src=x>`"
        );
        assert_eq!(
            md("` x ``&lt;img src=x&gt;``", lbl),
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
            md("<https://a.test/`> &lt;img src=x&gt; `y`", lbl),
            "[https://a.test/\\`](<https://a.test/%60>) &lt;img src=x&gt; `y`"
        );
    }

    #[test]
    fn blockquote_terminator() {
        let lbl = no_labels();
        let out = md("> quoted\nplain follow", lbl);
        assert_eq!(out, "> quoted\n\nplain follow");
    }
}
