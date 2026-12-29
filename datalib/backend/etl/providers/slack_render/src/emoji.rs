//! Slack's emoji by the names Slack gives them: the standard ones from
//! the table in `third-party/emoji-data` (its README says where it comes
//! from), and a workspace's custom ones as the images its download holds
//! (`custom_emoji`, `custom_emoji_images`). A name in neither, or whose
//! image is not held, stays `:name:`.

use std::collections::HashMap;
use std::sync::LazyLock;

use datalib_etl_render::blocks::{self, Inline};
use regex::{Captures, Regex};

use crate::raw::{Listed, Names};

static TABLE: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    include_str!(env!("SLACK_SHORTCODES_TSV"))
        .lines()
        .filter_map(|line| {
            let (name, codepoints) = line.split_once('\t')?;
            Some((name, decode(codepoints)?))
        })
        .collect()
});

fn decode(codepoints: &str) -> Option<String> {
    codepoints
        .split('-')
        .map(|hex| char::from_u32(u32::from_str_radix(hex, 16).ok()?))
        .collect()
}

/// The emoji a shortcode names, without its colons: `thinking_face`, or
/// a skin tone as Slack appends it to a reaction's name,
/// `+1::skin-tone-2`. An emoji with no such tone shows untoned, followed
/// by the tone's swatch, which is what those codepoints are.
pub fn lookup(name: &str) -> Option<String> {
    if let Some(e) = TABLE.get(name) {
        return Some(e.clone());
    }
    let (base, tone) = name.split_once("::")?;
    Some(format!("{}{}", TABLE.get(base)?, TABLE.get(tone)?))
}

// A tone follows its emoji as a second shortcode, `:+1::skin-tone-2:`.
static SHORTCODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":([a-z0-9_+\-]+(?:::skin-tone-[2-6](?:-[2-6])?)?):").unwrap());

/// Every `:shortcode:` in `text` Slack would draw as a standard emoji,
/// as that emoji; anything else as written.
pub fn emojize(text: &str) -> String {
    SHORTCODE
        .replace_all(text, |caps: &Captures<'_>| {
            lookup(&caps[1]).unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned()
}

/// The address of the image the custom emoji `name` shows, where the
/// workspace lists it and its image is held. An alias is followed once.
fn image(name: &str, names: Names<'_>) -> Option<String> {
    match names.emoji(name)? {
        Listed::Image(url) => names.emoji_image(name, &url),
        Listed::Alias(target) => match names.emoji(&target)? {
            Listed::Image(url) => names.emoji_image(&target, &url),
            Listed::Alias(_) => None,
        },
    }
}

/// The standard emoji a custom alias names, as [`lookup`] gives it.
fn aliased_standard(name: &str, names: Names<'_>) -> Option<String> {
    let (base, tone) = match name.split_once("::") {
        Some((base, tone)) => (base, Some(tone)),
        None => (name, None),
    };
    let Listed::Alias(target) = names.emoji(base)? else {
        return None;
    };
    lookup(&match tone {
        Some(tone) => format!("{target}::{tone}"),
        None => target,
    })
}

/// How one shortcode is drawn.
enum Drawn {
    /// Text: a standard emoji, or the shortcode as written.
    Text(String),
    /// A custom emoji, then any skin tone's swatch.
    Image {
        name: String,
        src: String,
        tone: &'static str,
    },
}

fn draw(name: &str, written: &str, names: Option<Names<'_>>) -> Drawn {
    if let Some(e) = lookup(name) {
        return Drawn::Text(e);
    }
    let Some(names) = names else {
        return Drawn::Text(written.to_string());
    };
    if let Some(e) = aliased_standard(name, names) {
        return Drawn::Text(e);
    }
    let (base, tone) = match name.split_once("::") {
        Some((base, tone)) => (base, TABLE.get(tone).map(String::as_str)),
        None => (name, None),
    };
    match image(base, names) {
        Some(src) => Drawn::Image {
            name: format!(":{base}:"),
            src,
            tone: tone.unwrap_or_default(),
        },
        None => Drawn::Text(written.to_string()),
    }
}

/// `text` with its emoji drawn: [`emojize`], and with `names` each of
/// the workspace's emoji whose image is held as that image.
pub fn shown(text: &str, names: Option<Names<'_>>) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut pending = String::new();
    let said = |t: String| (!t.is_empty()).then(|| blocks::text(t));
    let mut last = 0;
    for caps in SHORTCODE.captures_iter(text) {
        let whole = caps.get(0).expect("a match has a whole");
        pending.push_str(&text[last..whole.start()]);
        match draw(&caps[1], whole.as_str(), names) {
            Drawn::Text(t) => pending.push_str(&t),
            Drawn::Image { name, src, tone } => {
                out.extend(said(std::mem::replace(&mut pending, tone.to_string())));
                out.push(Inline::Emoji { name, src });
            }
        }
        last = whole.end();
    }
    pending.push_str(&text[last..]);
    out.extend(said(pending));
    out
}

/// A reaction's emoji: what it shows as text, and the address of its
/// image when it is one of the workspace's own and held.
pub fn reaction(name: &str, names: Option<Names<'_>>) -> (String, Option<String>) {
    let written = format!(":{name}:");
    match draw(name, &written, names) {
        Drawn::Text(t) => (t, None),
        Drawn::Image { name, src, .. } => (name, Some(src)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raw::{CUSTOM_EMOJI, CUSTOM_EMOJI_IMAGES};
    use datalib_etl::blob_cas::CasEdgeRow;
    use datalib_etl_organize::Known;
    use datalib_etl_slack::ingest::schema_raw::CustomEmojiImageRow;

    /// The regression: these are Slack's names, and GitHub's table
    /// (the `emojis` crate we used) knows none of them.
    #[test]
    fn slack_names_that_github_does_not_use() {
        assert_eq!(emojize(":thinking_face:"), "🤔");
        assert_eq!(emojize(":rolling_on_the_floor_laughing:"), "🤣");
        assert_eq!(emojize(":star-struck:"), "🤩");
        assert_eq!(emojize(":flag-ca:"), "🇨🇦");
        assert_eq!(emojize(":woman-facepalming:"), "🤦\u{200d}♀\u{fe0f}");
        assert_eq!(emojize(":+1: :thumbsup: :tada:"), "👍 👍 🎉");
    }

    /// The regression: a toned emoji showed as `👍:skin-tone-2:`.
    #[test]
    fn a_skin_tone_joins_its_emoji() {
        assert_eq!(emojize(":+1::skin-tone-2:"), "👍🏻");
        assert_eq!(lookup("+1::skin-tone-6").as_deref(), Some("👍🏿"));
        assert_eq!(
            emojize(":woman-facepalming::skin-tone-4:"),
            "🤦🏽\u{200d}♀\u{fe0f}"
        );
        assert_eq!(
            lookup("handshake::skin-tone-2-3").as_deref(),
            Some("🫱🏻\u{200d}🫲🏼")
        );
        // An emoji that takes no tone keeps the swatch Slack drew.
        assert_eq!(emojize(":tada::skin-tone-3:"), "🎉🏼");
        assert_eq!(emojize(":skin-tone-3:"), "🏼");
    }

    #[test]
    fn a_name_slack_does_not_know_is_left_as_written() {
        for text in [
            ":notarealemoji:",
            ":my-team-parrot:",
            ":my-team-parrot::skin-tone-2:",
            ":Thinking_Face:",
            "at 10:30:00",
        ] {
            assert_eq!(emojize(text), text);
        }
        assert_eq!(lookup("my-team-parrot::skin-tone-2"), None);
    }

    const DANCE: &str = "https://emoji.example.com/ferengi-dance.gif";

    /// The workspace's emoji: one held, one whose image is not, one
    /// alias to each kind.
    fn workspace() -> Known {
        let listed = |name: &str| CUSTOM_EMOJI.row(name);
        let image = |name: &str, url: &str| listed(name).set("url", url.to_string());
        let alias = |name: &str, of: &str| listed(name).set("alias_for", of.to_string());
        let edge = CustomEmojiImageRow::pk_recipe("ferengi-dance", DANCE);
        Known::holding([
            image("ferengi-dance", DANCE),
            image("tribble", "https://emoji.example.com/tribble.png"),
            alias("latinum", "ferengi-dance"),
            alias("qapla", "muscle"),
            CUSTOM_EMOJI_IMAGES.row(edge).set("blake3", "ab".repeat(32)),
        ])
    }

    fn names(known: &Known) -> Option<Names<'_>> {
        Some(Names {
            known,
            team_id: "T1",
            files_in: "slack/ingest",
            spelled: false,
        })
    }

    /// The held image, labelled with the name a message wrote.
    fn dance_img(written: &str) -> String {
        format!(
            "<img class=\"emoji\" src=\"/data/slack/ingest/ref/custom_emoji_images/{}\" \
             alt=\":{written}:\" title=\":{written}:\">",
            urlencoding::encode(DANCE)
        )
    }

    /// The regression (#2317): a workspace's own emoji showed as its
    /// `:name:` where Slack shows its image.
    #[test]
    fn a_held_custom_emoji_is_its_image_and_one_not_held_its_name() {
        let known = workspace();
        let drawn = blocks::inline(&shown(
            ":ferengi-dance: :latinum: :tribble: :qapla: :nog: :+1:",
            names(&known),
        ));
        let (dance, latinum) = (dance_img("ferengi-dance"), dance_img("latinum"));
        assert_eq!(drawn, format!("{dance} {latinum} :tribble: 💪 :nog: 👍"));
    }

    /// Plain text is escaped around an image, never inside it, and a
    /// tone after a custom emoji keeps its swatch.
    #[test]
    fn escaping_skips_the_image() {
        let known = workspace();
        let custom = names(&known);
        let drawn = blocks::inline(&shown("*a* :ferengi-dance::skin-tone-2: _b_", custom));
        assert_eq!(
            drawn,
            format!("\\*a\\* {}🏻 \\_b\\_", dance_img("ferengi-dance"))
        );
    }

    #[test]
    fn a_reaction_names_its_image() {
        let known = workspace();
        let custom = names(&known);
        let address = format!(
            "/data/slack/ingest/ref/custom_emoji_images/{}",
            urlencoding::encode(DANCE)
        );
        assert_eq!(
            reaction("latinum", custom),
            (":latinum:".to_string(), Some(address))
        );
        assert_eq!(reaction("tribble", custom), (":tribble:".to_string(), None));
        assert_eq!(reaction("qapla", custom), ("💪".to_string(), None));
        assert_eq!(reaction("tada", None), ("🎉".to_string(), None));
    }

    #[test]
    fn the_table_is_whole() {
        assert!(TABLE.len() > 3900, "{} shortcodes", TABLE.len());
        let lines = include_str!(env!("SLACK_SHORTCODES_TSV")).lines().count();
        assert_eq!(TABLE.len(), lines, "a line the table could not read");
    }
}
