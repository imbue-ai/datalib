//! What someone typed in Discord, read into blocks: Discord's own
//! markdown, where a typed line break is one, `__x__` is an underline and
//! a table, raw HTML or a fourth-level heading is text. TRANSLATE.md §"A
//! message's text" has the rules.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use datalib_etl_chat_common::marks::{Emphasis, Runs};
use datalib_etl_render::blocks::{self, chip, joined, link, name, tagged, text, Block, Inline};
use datalib_etl_render::html::code_span_parts;
use datalib_etl_render::inputs::Lookup;
use datalib_handle::Handle;
use regex::{Captures, Regex};

/// What a mention resolves to, each lookup declared as an input of the
/// conversation being rendered.
#[derive(Clone, Copy)]
pub struct Labels<'a> {
    pub users: Lookup<'a, BTreeMap<String, String>>,
    pub channels: Lookup<'a, BTreeMap<String, String>>,
    pub roles: Lookup<'a, BTreeMap<String, String>>,
}

/// Everything in a line that is not plain typing, in the order it is
/// looked for.
static CONSTRUCT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"<@!?(?P<user>\d+)>",
        r"|<@&(?P<role>\d+)>",
        r"|<#(?P<channel>\d+)>",
        r"|<a?:(?P<emoji>\w+):\d+>",
        r"|<t:(?P<time>-?\d{1,13})(?::[a-zA-Z])?>",
        r"|</(?P<command>[^:<>\n]+):\d+>",
        r"|<id:(?P<guide>\w+)>",
        r"|(?P<image>!?)\[(?P<label>[^\[\]\n]+)\]\(<?(?P<dest>https?://[^\s<>()]*(?:\([^\s<>()]*\)[^\s<>()]*)*)>?\)",
        r"|<(?P<angle>https?://[^\s<>]+)>",
        r"|(?P<url>https?://[^\s<>]+)",
        r"|\\(?P<escaped>[[:punct:]])",
    ))
    .unwrap()
});
static EMPHASIS: LazyLock<[Emphasis; 5]> = LazyLock::new(|| {
    let marked = |found: &str| Regex::new(found).unwrap();
    [
        (
            marked(r"(?P<m>\*\*(?P<in>.+?)\*\*)(?:[^*]|$)"),
            Inline::Strong,
        ),
        (
            marked(r"(?:^|[^*])(?P<m>\*(?P<in>[^\s*](?:.*?[^\s*])?)\*)(?:[^*]|$)"),
            Inline::Em,
        ),
        (
            marked(r"(?:^|[^\w])(?P<m>_(?P<in>[^\s_](?:.*?[^\s_])?)_)(?:[^\w]|$)"),
            Inline::Em,
        ),
        (marked(r"(?P<m>__(?P<in>[^_](?:.*?[^_])?)__)"), |text| {
            tagged("u", text)
        }),
        (marked(r"(?P<m>~~(?P<in>[^~]+?)~~)"), |text| {
            tagged("s", text)
        }),
    ]
});
static FENCE_LANG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w+#.-]+\n").unwrap());
static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#{1,3}\s+(.*)$").unwrap());
static LIST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(\s*)(?:[-*]|(\d{1,9})\.)\s+(\S.*)$").unwrap());

/// A line of a message: typing, or a code block that stands on lines of
/// its own.
#[derive(Clone)]
enum Line {
    Typed(String),
    Code(Block),
}

impl Line {
    fn typed(&self) -> Option<&str> {
        match self {
            Line::Typed(line) => Some(line),
            Line::Code(_) => None,
        }
    }
}

/// What `message` says.
pub fn read(message: &str, labels: Labels<'_>) -> Vec<Block> {
    let message = Runs::clean(message).replace('\r', "");
    let mut runs = Runs::default();
    let mut lines: Vec<Line> = Vec::new();
    let mut typed = String::new();
    let typed_lines = |typed: &str| -> Vec<Line> {
        typed
            .split('\n')
            .map(|l| Line::Typed(l.to_string()))
            .collect()
    };
    for (part, is_code) in code_span_parts(&message) {
        if !is_code {
            typed.push_str(&hold_constructs(part, labels, &mut runs));
        } else if let Some(block) = code_block(part) {
            lines.extend(typed_lines(&std::mem::take(&mut typed)));
            lines.push(Line::Code(block));
        } else {
            let ticks = part.len() - part.trim_start_matches('`').len();
            let inner = part.get(ticks..part.len() - ticks).unwrap_or(part);
            typed.push_str(&runs.hold(Inline::Code(inner.trim().to_string())));
        }
    }
    lines.extend(typed_lines(&typed));
    blocks_of(&lines, true, &runs)
}

/// `lines` as blocks, a quote being blocks of its own.
fn blocks_of(lines: &[Line], quotes: bool, runs: &Runs) -> Vec<Block> {
    let mut out = Vec::new();
    let mut paragraph: Vec<Vec<Inline>> = Vec::new();
    let end = |paragraph: &mut Vec<Vec<Inline>>, out: &mut Vec<Block>| {
        let lines = std::mem::take(paragraph);
        if !lines.is_empty() {
            out.push(Block::Para(joined(lines, Inline::Break)));
        }
    };
    let mut at = 0;
    while let Some(line) = lines.get(at) {
        if let Some(inside) = quotes.then(|| quoted(&lines[at..])).flatten() {
            end(&mut paragraph, &mut out);
            at += inside.len();
            let inside = blocks_of(&inside, false, runs);
            out.extend((!inside.is_empty()).then_some(Block::Quote(inside)));
            continue;
        }
        let items: Vec<Item> = lines[at..].iter().map_while(|l| item(l, runs)).collect();
        if !items.is_empty() {
            end(&mut paragraph, &mut out);
            at += items.len();
            out.push(list(&items));
            continue;
        }
        at += 1;
        match line {
            Line::Code(code) => {
                end(&mut paragraph, &mut out);
                out.push(code.clone());
            }
            Line::Typed(line) if line.trim().is_empty() => end(&mut paragraph, &mut out),
            Line::Typed(line) => paragraph.push(one_line(line, runs)),
        }
    }
    end(&mut paragraph, &mut out);
    out
}

/// What the quote `lines` open with quotes: `> ` a line, `>>> ` the rest
/// of the message.
fn quoted(lines: &[Line]) -> Option<Vec<Line>> {
    let typed = |line: &str| Line::Typed(line.to_string());
    let (first, rest) = lines.split_first()?;
    if let Some(first) = first.typed()?.strip_prefix(">>> ") {
        return Some(
            std::iter::once(typed(first))
                .chain(rest.iter().cloned())
                .collect(),
        );
    }
    let inner = lines.iter().map_while(|l| l.typed()?.strip_prefix("> "));
    let inner: Vec<Line> = inner.map(typed).collect();
    (!inner.is_empty()).then_some(inner)
}

/// One line of a list: how far in it is, its number where it has one, and
/// what it says.
struct Item {
    indent: usize,
    number: Option<u64>,
    says: Vec<Inline>,
}

fn item(line: &Line, runs: &Runs) -> Option<Item> {
    let caps = LIST.captures(line.typed()?)?;
    Some(Item {
        indent: caps[1].len(),
        number: caps.get(2).and_then(|n| n.as_str().parse().ok()),
        says: typed(&caps[3], runs),
    })
}

/// `items` as a list, those further in than the one above them nested
/// in it.
fn list(items: &[Item]) -> Block {
    let mut out: Vec<Vec<Block>> = Vec::new();
    let mut rest = items;
    while let Some((item, after)) = rest.split_first() {
        let within = after.iter().take_while(|i| i.indent > item.indent).count();
        let (inner, after) = after.split_at(within);
        let mut says = vec![Block::Para(item.says.clone())];
        says.extend((!inner.is_empty()).then(|| list(inner)));
        out.push(says);
        rest = after;
    }
    Block::List {
        start: items.first().and_then(|i| i.number),
        items: out,
    }
}

fn one_line(line: &str, runs: &Runs) -> Vec<Inline> {
    // A heading in a message would be read as the message's own header.
    if let Some(c) = HEADING.captures(line) {
        return vec![Inline::Strong(typed(c[1].trim(), runs))];
    }
    match line.strip_prefix("-# ") {
        Some(small) => vec![tagged("small", typed(small, runs))],
        None => typed(line.trim_end(), runs),
    }
}

fn typed(line: &str, runs: &Runs) -> Vec<Inline> {
    runs.line(line, &*EMPHASIS, &|typed| vec![text(typed)])
}

fn code_block(part: &str) -> Option<Block> {
    let body = part
        .strip_prefix("```")?
        .strip_suffix("```")
        .filter(|body| !body.trim().is_empty() && !body.starts_with('`'))?;
    let lang = FENCE_LANG.find(body).map_or("", |m| m.as_str().trim_end());
    let body = match lang {
        "" => body.strip_prefix('\n').unwrap_or(body),
        lang => &body[lang.len() + 1..],
    };
    Some(Block::Code {
        lang: lang.to_string(),
        text: body.strip_suffix('\n').unwrap_or(body).to_string(),
    })
}

fn hold_constructs(typed: &str, labels: Labels<'_>, runs: &mut Runs) -> String {
    CONSTRUCT
        .replace_all(typed, |c: &Captures<'_>| {
            let get = |name: &str| c.name(name).map(|m| m.as_str());
            if let (Some(label), Some(dest)) = (get("label"), get("dest")) {
                // Discord draws no picture from a link, and shows its `!`.
                let bang = get("image").unwrap_or_default();
                return format!("{bang}{}", runs.hold(link(dest, vec![text(label)])));
            }
            if let Some(url) = get("url") {
                let (url, after) = url_end(url);
                return format!("{}{after}", runs.hold(blocks::url(url)));
            }
            let run = if let Some(id) = get("user") {
                user_mention(id, labels)
            } else if let Some(id) = get("role") {
                name(format!(
                    "@{}",
                    labels.roles.get(id).map_or(id, String::as_str)
                ))
            } else if let Some(id) = get("channel") {
                name(format!(
                    "#{}",
                    labels.channels.get(id).map_or(id, String::as_str)
                ))
            } else if let Some(emoji) = get("emoji") {
                text(format!(":{emoji}:"))
            } else if let Some(at) = get("time").and_then(stamp) {
                Inline::Time(at)
            } else if let Some(command) = get("command") {
                text(format!("/{command}"))
            } else if let Some(url) = get("angle") {
                blocks::url(url)
            } else {
                text(get("guide").or(get("escaped")).unwrap_or(&c[0]))
            };
            runs.hold(run)
        })
        .into_owned()
}

fn stamp(secs: &str) -> Option<String> {
    let ms = secs.parse::<i64>().ok()?.checked_mul(1000)?;
    Some(datalib_time::IsoOffsetTimestamp::from_unix_millis(ms)?.to_rfc9557_secs())
}

/// A bare link cut off from the punctuation typed after it.
fn url_end(url: &str) -> (&str, &str) {
    let mut end = url.len();
    while let Some(last) = url[..end].chars().next_back() {
        let unmatched =
            last == ')' && url[..end].matches(')').count() > url[..end].matches('(').count();
        if unmatched
            || matches!(
                last,
                '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '*' | '|' | '~' | ']'
            )
        {
            end -= last.len_utf8();
        } else {
            break;
        }
    }
    url.split_at(end)
}

fn user_mention(id: &str, labels: Labels<'_>) -> Inline {
    let shown = format!("@{}", labels.users.get(id).map_or(id, String::as_str));
    match Handle::discord(id) {
        Some(handle) => chip(&shown, &handle),
        None => name(shown),
    }
}

static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<@!?(\d+)>").unwrap());

/// The people `text` names, each once, in the order first named. Not the
/// message's own `mentions`, which also holds who it answers.
pub fn mentioned(text: &str) -> Vec<Handle> {
    let mut out: Vec<Handle> = Vec::new();
    for c in MENTION.captures_iter(text) {
        if let Some(handle) = Handle::discord(&c[1]).filter(|h| !out.contains(h)) {
            out.push(handle);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::inputs::Inputs;

    fn convert(text: &str) -> String {
        let inputs = Inputs::default();
        let users: BTreeMap<String, String> =
            [("1702".to_string(), "Will *Riker*".to_string())].into();
        let channels: BTreeMap<String, String> = [("71".to_string(), "bridge".to_string())].into();
        let roles: BTreeMap<String, String> = [("81".to_string(), "officers".to_string())].into();
        let labels = Labels {
            users: inputs.lookup("users", &users),
            channels: inputs.lookup("channels", &channels),
            roles: inputs.lookup("roles", &roles),
        };
        datalib_etl_render::blocks::draw(&read(text, labels))
            .trim_end()
            .to_string()
    }

    #[test]
    fn mentions_read_as_names_and_a_person_is_a_chip() {
        assert_eq!(
            convert("<@1702> and <@!9> to <#71>, <@&81>"),
            "[@Will \\*Riker\\*](datalib:handle/discord/1702 \"@Will *Riker* (discord:1702)\") and \
             [@9](datalib:handle/discord/9 \"@9 (discord:9)\") to #bridge, @officers"
        );
        assert_eq!(convert("<#404> </warp:5> <:borg:6>"), "#404 /warp :borg:");
        let handles: Vec<String> = mentioned("<@1702> <@!1702> <@&81> <@9>")
            .iter()
            .map(|h| h.as_str().to_string())
            .collect();
        assert_eq!(handles, ["discord:1702", "discord:9"]);
    }

    /// Discord breaks a line where one was typed.
    #[test]
    fn a_line_break_stays_one() {
        assert_eq!(convert("Make it so.\nEngage."), "Make it so.<br>Engage.");
        assert_eq!(convert("One.\n\n\nTwo."), "One.\n\nTwo.");
    }

    #[test]
    fn emphasis_stays_and_an_underline_and_a_strike_are_discords() {
        assert_eq!(convert("**bold** *it* _it_"), "**bold** *it* *it*");
        assert_eq!(convert("__under__ ~~gone~~"), "<u>under</u> <s>gone</s>");
        assert_eq!(convert("\\*not\\* so"), "\\*not\\* so");
    }

    /// A `##` line in a body would be styled as a message's own header.
    #[test]
    fn a_heading_is_bold_and_never_a_heading() {
        assert_eq!(convert("## Orders\nEngage."), "**Orders**<br>Engage.");
        assert!(convert("#### four").starts_with("\\#### four"));
        assert_eq!(convert("-# by the way"), "<small>by the way</small>");
    }

    #[test]
    fn quotes_and_lists_end_where_they_end() {
        assert_eq!(convert("> one\n> two\nthree"), "> one<br>two\n\nthree");
        assert_eq!(convert(">>> one\ntwo"), "> one<br>two");
        assert_eq!(convert("- a\n- b\nc"), "- a\n- b\n\nc");
        assert_eq!(
            convert(">>> # Tea\n- hot\n  - very"),
            "> **Tea**\n>\n> - hot\n>     - very"
        );
        assert_eq!(convert("> - hot\nnow"), "> - hot\n\nnow");
        // A block inside a quote stays in it.
        assert_eq!(
            convert(">>> so\n```\na\nb\n```"),
            "> so\n>\n> ```\n> a\n> b\n> ```"
        );
    }

    #[test]
    fn code_is_shown_as_typed() {
        assert_eq!(
            convert("run `<@1702> **x**` now"),
            "run `<@1702> **x**` now"
        );
        assert_eq!(
            convert("see ```rust\nlet x = \"*\";\n``` done"),
            "see\n\n```rust\nlet x = \"*\";\n```\n\n done"
        );
        assert_eq!(convert("```one line```"), "```\none line\n```");
    }

    #[test]
    fn links_keep_their_punctuation_outside() {
        assert_eq!(
            convert("see https://a.test/x_y_z. And (https://b.test/w(1))"),
            "see [https://a.test/x_y_z](https://a.test/x_y_z). And ([https://b.test/w(1)](<https://b.test/w(1)>))"
        );
        assert_eq!(
            convert("[the *log*](https://a.test/1)"),
            "[the \\*log\\*](https://a.test/1)"
        );
        assert_eq!(
            convert("<https://a.test/>"),
            "[https://a.test/](https://a.test/)"
        );
        assert_eq!(
            convert("[x](javascript:alert)"),
            "\\[x\\](javascript:alert)"
        );
    }

    /// What Discord shows as typed is never markup here.
    #[test]
    fn markup_discord_does_not_read_shows_as_typed() {
        assert_eq!(convert("<b>x</b> & y"), "&lt;b&gt;x&lt;/b&gt; &amp; y");
        assert_eq!(convert("a | b"), "a \\| b");
        assert_eq!(convert("![x](y)"), "!\\[x\\](y)");
        // Discord draws no picture here; a page that did would tell its
        // host that the message was read.
        assert_eq!(
            convert("![x](https://a.test/x.png)"),
            "\\![x](https://a.test/x.png)"
        );
        assert_eq!(convert("\u{E000}0\u{E001}"), "0");
    }

    #[test]
    fn a_time_is_written_as_every_stamp_is() {
        let got = convert("at <t:1714521600:R>");
        assert!(got.contains("datetime=\"2024-05-01T00:00:00"), "{got}");
    }
}
